// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Sequential, bounded voter frames over authenticated TLS connections.
//! Addresses route packets; only the pinned leaf and locally enrolled voter
//! incarnation identify the peer. Neither EOF nor TLS success is a Raft reply.
pub(crate) mod wire;
use crate::{Domain, Types, Voter};
use openraft::{
    error::{InstallSnapshotError, RPCError, RaftError, Timeout, Unreachable},
    network::{RPCOption, RaftNetwork, RaftNetworkFactory},
    raft::*,
    BasicNode, RPCTypes,
};
use std::{
    io,
    net::SocketAddr,
    num::NonZeroU64,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    task::JoinSet,
    time::{timeout, Instant},
};
use tokio_rustls::{
    client::TlsStream,
    rustls::{
        pki_types::{CertificateDer, PrivateKeyDer, ServerName},
        RootCertStore,
    },
    TlsAcceptor, TlsConnector,
};
use wire::{Sender, Stamp};
// Different connection framing from the unreleased one-call transport.
pub const ALPN: &[u8] = b"tidefs-voter/3";
const CALL_LIMIT: Duration = Duration::from_secs(2);
const INGRESS: usize = 24;
// Cache for less than the server's idle deadline. Idle expiry grants no
// authority; every RPC still needs a fresh authenticated correlated reply.
const REUSE_IDLE: Duration = Duration::from_secs(1);
const HEARTBEAT_FLIGHTS: usize = 2;
#[derive(Clone, Copy)]
enum Lane {
    Heartbeat = 0,
    Replication = 1,
    Election = 2,
}
struct IdleConnection {
    tls: TlsStream<TcpStream>,
    returned: Instant,
}
struct IdleConnections {
    heartbeat: Mutex<[Option<IdleConnection>; HEARTBEAT_FLIGHTS]>,
    replication: Mutex<[Option<IdleConnection>; 1]>,
}
impl IdleConnections {
    fn new() -> Self {
        Self {
            heartbeat: Mutex::new(Default::default()),
            replication: Mutex::new(Default::default()),
        }
    }

    fn with_lane<T>(
        &self,
        lane: Lane,
        f: impl FnOnce(&mut [Option<IdleConnection>]) -> T,
    ) -> Option<T> {
        match lane {
            Lane::Heartbeat => Some(f(&mut *self.heartbeat.lock().ok()?)),
            Lane::Replication => Some(f(&mut *self.replication.lock().ok()?)),
            Lane::Election => None,
        }
    }

    fn take(&self, lane: Lane) -> Option<IdleConnection> {
        self.with_lane(lane, |slots| {
            for slot in slots {
                if let Some(conn) = slot.take() {
                    if conn.returned.elapsed() < REUSE_IDLE {
                        return Some(conn);
                    }
                }
            }
            None
        })?
    }

    fn put(&self, lane: Lane, conn: IdleConnection) {
        self.with_lane(lane, |slots| {
            // Return before releasing the corresponding egress credit.
            // A full cache needs no eviction or replay.
            if let Some(slot) = slots.iter_mut().find(|slot| slot.is_none()) {
                *slot = Some(conn);
            }
        });
    }
}
#[derive(Clone)]
pub struct Peer {
    pub addr: SocketAddr,
    pub name: ServerName<'static>,
    pub incarnation: NonZeroU64,
    pub leaf: CertificateDer<'static>,
}
/// A canonical block transport supplies the fixed roster of the connections
/// on which it counts votes. The socket implementation derives this directly
/// from the TLS pins and member incarnations, never from a caller's digest.
pub trait CanonicalNetwork: RaftNetworkFactory<Types> {
    fn roster_for(&self, domain: &Domain, slot: u64) -> io::Result<[u8; 32]>;
}

/// Identity sealed in a canonical block journal. Use consensus peers in slot
/// order, not holder-service routes. Changing only an address does not re-enroll.
pub fn roster_digest(peers: &[Peer; 3]) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("TideFS fixed block voter roster");
    for (i, p) in peers.iter().enumerate() {
        h.update(&(i as u64 + 1).to_le_bytes());
        h.update(&p.incarnation.get().to_le_bytes());
        h.update(blake3::hash(p.leaf.as_ref()).as_bytes());
    }
    *h.finalize().as_bytes()
}

struct Inner {
    domain: Domain,
    roster: Option<[u8; 32]>,
    wire_root: [u8; 32],
    me: Sender,
    peers: [Peer; 3],
    accept: TlsAcceptor,
    connect: TlsConnector,
    round: AtomicU64,
    // An unreachable peer may keep OpenRaft's probe task alive even after
    // a different peer has answered the read. It must not consume the live
    // peer's slots. Reserve elections and catch-up independently, too.
    egress: [[Semaphore; 3]; 3],
    // Shared by transient Raft Links for this peer. In-flight RPCs never
    // queue behind a cache slot or reuse a stream before decoding the reply.
    idle: [IdleConnections; 3],
}
#[derive(Clone)]
pub struct VoterNet(Arc<Inner>);
fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}
fn peer_index(id: u64) -> io::Result<usize> {
    if (1..=3).contains(&id) {
        Ok(id as usize - 1)
    } else {
        Err(denied())
    }
}
impl VoterNet {
    /// `peers` is trusted configuration in voter-ID order (1,2,3). Each leaf
    /// is exclusive to this voter and valid for both client and server usage.
    pub fn new(
        domain: Domain,
        me: u64,
        peers: [Peer; 3],
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        let local = &peers[peer_index(me)?];
        if chain.first() != Some(&local.leaf)
            || peers.iter().enumerate().any(|(i, p)| {
                p.leaf.is_empty()
                    || peers[..i]
                        .iter()
                        .any(|q| q.leaf == p.leaf || q.addr == p.addr)
            })
        {
            return Err(denied());
        }
        let me = Sender {
            id: me,
            incarnation: local.incarnation.get(),
        };
        let accept = crate::tls::server(&[ALPN], roots.clone(), chain.clone(), key.clone_key())?;
        let connect = crate::tls::client(ALPN, roots, chain, key)?;
        let roster = domain.canonical_volume().then(|| roster_digest(&peers));
        let wire_root = wire::peer_root(&domain, roster);
        Ok(Self(Arc::new(Inner {
            domain,
            roster,
            wire_root,
            me,
            peers,
            accept,
            connect,
            round: AtomicU64::new(1),
            egress: std::array::from_fn(|_| {
                [Semaphore::new(HEARTBEAT_FLIGHTS), Semaphore::new(1), Semaphore::new(1)]
            }),
            idle: std::array::from_fn(|_| IdleConnections::new()),
        })))
    }
    /// Aborting this future also aborts its connection workers. An already
    /// submitted append may still finish; disconnect does not roll it back.
    pub async fn serve(&self, l: TcpListener, v: Voter) -> io::Result<()> {
        if !v.matches_peer_transport(self.0.me.id, &self.0.domain, self.0.roster) {
            return Err(denied());
        }
        let mut work = JoinSet::new();
        loop {
            let (tcp, _) = l.accept().await?;
            while work.try_join_next().is_some() {}
            if work.len() >= INGRESS {
                drop(tcp);
                continue;
            }
            let net = self.clone();
            let v = v.clone();
            work.spawn(async move {
                let _ = net.receive(tcp, &v).await;
            });
        }
    }
    async fn receive(&self, tcp: TcpStream, v: &Voter) -> io::Result<()> {
        tcp.set_nodelay(true)?;
        let mut tls = timeout(CALL_LIMIT, self.0.accept.accept(tcp))
            .await
            .map_err(|_| io::ErrorKind::TimedOut)??;
        let conn = tls.get_ref().1;
        if conn.alpn_protocol() != Some(ALPN) {
            return Err(denied());
        }
        let leaf = conn
            .peer_certificates()
            .and_then(|c| c.first())
            .ok_or_else(denied)?;
        let i = self
            .0
            .peers
            .iter()
            .position(|p| &p.leaf == leaf)
            .ok_or_else(denied)?;
        let from = Sender {
            id: i as u64 + 1,
            incarnation: self.0.peers[i].incarnation.get(),
        };
        if from.id == self.0.me.id {
            return Err(denied());
        }
        let d = &self.0.domain;
        let mut previous_round = 0;
        loop {
            timeout(CALL_LIMIT, async {
                let (stamp, body) = wire::read(&mut tls, d, &self.0.wire_root, from, None).await?;
                if stamp.round <= previous_round {
                    return Err(wire::bad());
                }
                previous_round = stamp.round;
                let result = match stamp.kind {
                    wire::VOTE => {
                        wire::vote_resp(&v.vote(from.id, wire::get_vote(&body, stamp.term)?).await?)
                    }
                    wire::APPEND => wire::app_resp(
                        v.append(from.id, wire::get_append(d, &body, stamp.term)?)
                            .await?,
                    ),
                    _ => return Err(wire::bad()),
                };
                wire::write(
                    &mut tls,
                    d,
                    &self.0.wire_root,
                    self.0.me,
                    Stamp {
                        kind: stamp.kind + 1,
                        ..stamp
                    },
                    &result,
                )
                .await?;
                Ok::<_, io::Error>(())
            })
            .await
            .map_err(|_| io::ErrorKind::TimedOut)??;
        }
    }
}
impl CanonicalNetwork for VoterNet {
    fn roster_for(&self, domain: &Domain, slot: u64) -> io::Result<[u8; 32]> {
        let n = &self.0;
        if &n.domain != domain || n.me.id != slot {
            return Err(denied());
        }
        n.roster.ok_or_else(denied)
    }
}

pub struct Link {
    net: VoterNet,
    to: u64,
}
impl RaftNetworkFactory<Types> for VoterNet {
    type Network = Link;
    async fn new_client(&mut self, target: u64, _: &BasicNode) -> Link {
        Link {
            net: self.clone(),
            to: target,
        }
    }
}
impl Link {
    async fn call<T>(
        &self,
        stamp: (u16, u64),
        lane: Lane,
        body: Vec<u8>,
        opt: RPCOption,
        decode: impl FnOnce(&[u8]) -> io::Result<T>,
    ) -> io::Result<T> {
        let (kind, term) = stamp;
        let n = &self.net.0;
        let i = peer_index(self.to)?;
        let p = &n.peers[i];
        if self.to == n.me.id {
            return Err(denied());
        }
        let _credit = n.egress[i][lane as usize]
            .try_acquire()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let idle = n.idle[i].take(lane);
        let round = n
            .round
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |r| r.checked_add(1))
            .map_err(|_| io::Error::other("RPC round exhausted"))?;
        let st = Stamp { kind, term, round };
        timeout(CALL_LIMIT.min(opt.hard_ttl()), async {
            let mut tls = if let Some(idle) = idle {
                idle.tls
            } else {
                let tcp = TcpStream::connect(p.addr).await?;
                tcp.set_nodelay(true)?;
                let tls = n.connect.connect(p.name.clone(), tcp).await?;
                let conn = tls.get_ref().1;
                if conn.alpn_protocol() != Some(ALPN)
                    || conn.peer_certificates().and_then(|c| c.first()) != Some(&p.leaf)
                {
                    return Err(denied());
                }
                tls
            };
            wire::write(&mut tls, &n.domain, &n.wire_root, n.me, st, &body).await?;
            let (_, reply) = wire::read(
                &mut tls,
                &n.domain,
                &n.wire_root,
                Sender {
                    id: self.to,
                    incarnation: p.incarnation.get(),
                },
                Some(st),
            )
            .await?;
            let result = decode(&reply)?;
            n.idle[i].put(
                lane,
                IdleConnection {
                    tls,
                    returned: Instant::now(),
                },
            );
            // Errors, deadline or cancellation drop the checked-out stream.
            // Do not replay a possibly submitted append inside the transport.
            Ok(result)
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }

    fn call_error(
        &self,
        action: RPCTypes,
        budget: Duration,
        error: io::Error,
    ) -> RPCError<u64, BasicNode, RaftError<u64>> {
        if error.kind() == io::ErrorKind::TimedOut {
            // Match OpenRaft's outer deadline whichever timer fires first.
            // Unreachable would instead back off subsequent replication.
            RPCError::Timeout(Timeout {
                action,
                id: self.net.0.me.id,
                target: self.to,
                timeout: budget,
            })
        } else {
            RPCError::Unreachable(failed(error))
        }
    }
}
fn failed(e: io::Error) -> Unreachable {
    Unreachable::new(&e)
}
impl RaftNetwork<Types> for Link {
    async fn append_entries(
        &mut self,
        msg: AppendEntriesRequest<Types>,
        opt: RPCOption,
    ) -> Result<AppendEntriesResponse<u64>, RPCError<u64, BasicNode, RaftError<u64>>> {
        let b = wire::append_req(&self.net.0.domain, &msg).map_err(failed)?;
        let lane = if msg.entries.is_empty() {
            Lane::Heartbeat
        } else {
            Lane::Replication
        };
        let budget = CALL_LIMIT.min(opt.hard_ttl());
        self.call(
            (wire::APPEND, msg.vote.leader_id.term),
            lane,
            b,
            opt,
            |reply| wire::get_app_resp(reply, &msg),
        )
        .await
        .map_err(|e| self.call_error(RPCTypes::AppendEntries, budget, e))
    }
    async fn vote(
        &mut self,
        msg: VoteRequest<u64>,
        opt: RPCOption,
    ) -> Result<VoteResponse<u64>, RPCError<u64, BasicNode, RaftError<u64>>> {
        let budget = CALL_LIMIT.min(opt.hard_ttl());
        self.call(
            (wire::VOTE, msg.vote.leader_id.term),
            Lane::Election,
            wire::vote_req(&msg),
            opt,
            wire::get_vote_resp,
        )
        .await
        .map_err(|e| self.call_error(RPCTypes::Vote, budget, e))
    }
    async fn install_snapshot(
        &mut self,
        _: InstallSnapshotRequest<Types>,
        _: RPCOption,
    ) -> Result<
        InstallSnapshotResponse<u64>,
        RPCError<u64, BasicNode, RaftError<u64, InstallSnapshotError>>,
    > {
        Err(failed(io::ErrorKind::Unsupported.into()).into())
    }
}
