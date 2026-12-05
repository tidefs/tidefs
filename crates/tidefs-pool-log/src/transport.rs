// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One authenticated request and one correlated reply per TLS connection.
//! Addresses route packets; only the pinned leaf and locally enrolled voter
//! incarnation identify the peer. Neither EOF nor TLS success is a Raft reply.
mod wire;
use crate::{Domain, Types, Voter};
use openraft::{
    error::{InstallSnapshotError, RPCError, RaftError, Unreachable},
    network::{RPCOption, RaftNetwork, RaftNetworkFactory},
    raft::*,
    BasicNode,
};
use std::{
    io,
    net::SocketAddr,
    num::NonZeroU64,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    task::JoinSet,
    time::timeout,
};
use tokio_rustls::{
    rustls::{
        self,
        client::Resumption,
        pki_types::{CertificateDer, PrivateKeyDer, ServerName},
        server::WebPkiClientVerifier,
        ClientConfig, RootCertStore, ServerConfig,
    },
    TlsAcceptor, TlsConnector,
};
use wire::{Sender, Stamp};
pub const ALPN: &[u8] = b"tidefs-voter/1";
const CALL_LIMIT: Duration = Duration::from_secs(2);
const INGRESS: usize = 24;
#[derive(Clone)]
pub struct Peer {
    pub addr: SocketAddr,
    pub name: ServerName<'static>,
    pub incarnation: NonZeroU64,
    pub leaf: CertificateDer<'static>,
}
struct Inner {
    domain: Domain,
    me: Sender,
    peers: [Peer; 3],
    accept: TlsAcceptor,
    connect: TlsConnector,
    round: AtomicU64,
    egress: Semaphore,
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
        let prov = Arc::new(rustls::crypto::ring::default_provider());
        let verify =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots.clone()), prov.clone())
                .build()
                .map_err(io::Error::other)?;
        let mut srv = ServerConfig::builder_with_provider(prov.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(io::Error::other)?
            .with_client_cert_verifier(verify)
            .with_single_cert(chain.clone(), key.clone_key())
            .map_err(io::Error::other)?;
        srv.alpn_protocols = vec![ALPN.to_vec()];
        srv.send_tls13_tickets = 0;
        let mut cli = ClientConfig::builder_with_provider(prov)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(io::Error::other)?
            .with_root_certificates(roots)
            .with_client_auth_cert(chain, key)
            .map_err(io::Error::other)?;
        cli.alpn_protocols = vec![ALPN.to_vec()];
        cli.resumption = Resumption::disabled();
        Ok(Self(Arc::new(Inner {
            domain,
            me,
            peers,
            accept: Arc::new(srv).into(),
            connect: Arc::new(cli).into(),
            round: AtomicU64::new(1),
            egress: Semaphore::new(12),
        })))
    }
    /// Aborting this future also aborts its connection workers. An already
    /// submitted append may still finish; disconnect does not roll it back.
    pub async fn serve(&self, l: TcpListener, v: Voter) -> io::Result<()> {
        if !v.matches(self.0.me.id, &self.0.domain) {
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
                let _ = timeout(CALL_LIMIT, net.receive(tcp, &v)).await;
            });
        }
    }
    async fn receive(&self, tcp: TcpStream, v: &Voter) -> io::Result<()> {
        tcp.set_nodelay(true)?;
        let mut tls = self.0.accept.accept(tcp).await?;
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
        let (stamp, body) = wire::read(&mut tls, d, from, None).await?;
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
            self.0.me,
            Stamp {
                kind: stamp.kind + 1,
                ..stamp
            },
            &result,
        )
        .await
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
    async fn call(
        &self,
        kind: u16,
        term: u64,
        body: Vec<u8>,
        opt: RPCOption,
    ) -> io::Result<Vec<u8>> {
        let n = &self.net.0;
        let p = &n.peers[peer_index(self.to)?];
        if self.to == n.me.id {
            return Err(denied());
        }
        let _credit = n
            .egress
            .try_acquire()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let round = n
            .round
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |r| r.checked_add(1))
            .map_err(|_| io::Error::other("RPC round exhausted"))?;
        let st = Stamp { kind, term, round };
        timeout(CALL_LIMIT.min(opt.hard_ttl()), async {
            let tcp = TcpStream::connect(p.addr).await?;
            tcp.set_nodelay(true)?;
            let mut tls = n.connect.connect(p.name.clone(), tcp).await?;
            let conn = tls.get_ref().1;
            if conn.alpn_protocol() != Some(ALPN)
                || conn.peer_certificates().and_then(|c| c.first()) != Some(&p.leaf)
            {
                return Err(denied());
            }
            wire::write(&mut tls, &n.domain, n.me, st, &body).await?;
            let (_, reply) = wire::read(
                &mut tls,
                &n.domain,
                Sender {
                    id: self.to,
                    incarnation: p.incarnation.get(),
                },
                Some(st),
            )
            .await?;
            Ok(reply)
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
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
        let r = self
            .call(wire::APPEND, msg.vote.leader_id.term, b, opt)
            .await
            .map_err(failed)?;
        Ok(wire::get_app_resp(&r, &msg).map_err(failed)?)
    }
    async fn vote(
        &mut self,
        msg: VoteRequest<u64>,
        opt: RPCOption,
    ) -> Result<VoteResponse<u64>, RPCError<u64, BasicNode, RaftError<u64>>> {
        let r = self
            .call(
                wire::VOTE,
                msg.vote.leader_id.term,
                wire::vote_req(&msg),
                opt,
            )
            .await
            .map_err(failed)?;
        Ok(wire::get_vote_resp(&r).map_err(failed)?)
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
