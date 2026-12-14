// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Sequential, bounded voter frames over authenticated TLS connections.
//! Addresses route packets; the committed identity and incarnation identify
//! the peer. Neither EOF nor TLS success is a Raft reply.
pub(crate) mod wire;
use crate::{block_learner::{LEARNER, MAX_LEAF}, tls::{self, ServerRole::Consensus}, BlockLearner, BlockRoster, Domain, LearnerFrontier, LogNode, Types, Vote, Voter};
use openraft::{
    errors::{RPCError, ReplicationClosed, StreamingError, Timeout, Unreachable},
    network::{NetSnapshot, RPCOption, RaftNetworkV2, RaftNetworkFactory},
    type_config::alias::SnapshotOf,
    raft::*,
    OptionalSend, RPCTypes,
};
use std::{
    future::Future, io,
    net::SocketAddr,
    num::NonZeroU64,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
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
        client::{danger::ServerCertVerifier, WebPkiServerVerifier},
        pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime},
        RootCertStore,
    },
    TlsAcceptor, TlsConnector,
};
use wire::{Sender, Stamp};
// Different connection framing from the unreleased one-call transport.
pub const ALPN: &[u8] = b"tidefs-voter/4";
const CALL_LIMIT: Duration = Duration::from_secs(2);
const INGRESS: usize = 24;
// Cache for less than the server's idle deadline. Idle expiry grants no
// authority; every RPC still needs a fresh authenticated correlated reply.
const REUSE_IDLE: Duration = Duration::from_secs(1);
// Do not accept earlier offers that assumed unlimited reclaimable space.
// Both directions reject a mismatched request before genesis.
const RESERVED_SEAT: &[u8] = b"TFSRSV03";
const HEARTBEAT_FLIGHTS: usize = 2;
#[derive(Clone, Copy)]
enum Lane {
    Heartbeat = 0,
    Replication = 1,
    Election = 2,
}
struct IdleConnection {
    tls: TlsStream<TcpStream>,
    not_after: Option<u64>,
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
/// A canonical block transport supplies the exact seal of its admission roster.
pub trait CanonicalNetwork: RaftNetworkFactory<Types, Network: NetSnapshot<Types, SnapshotData = ()>> {
    fn roster_for(&self, domain: &Domain, slot: u64) -> io::Result<[u8; 32]>;
    fn genesis_seal(&self) -> Option<[u8; 32]> { None }
    fn learner_identity(&self) -> Option<&BlockLearner> { None }
    fn learner_consensus_reissued(&self) -> bool { false }
    fn promoted_consensus_original_pin(&self) -> Option<[u8; 32]> { None }

    /// Learner replication may not disclose payload from an effective but
    /// uncommitted membership. No observer means no learner traffic.
    fn observe_learners(&self, _gate: LearnerGate, _voting: CandidateVoting) -> io::Result<()> { Ok(()) }
}

pub type CandidateVoting = Arc<dyn Fn() -> bool + Send + Sync>;
pub type LearnerGate = Arc<dyn Fn(&BlockLearner) -> Option<LearnerPhase> + Send + Sync>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LearnerPhase {
    Admitted,
    Promoted,
}

struct PromotedOriginal {
    leaf: CertificateDer<'static>,
    pin: [u8; 32],
}

impl PromotedOriginal {
    fn new(leaf: CertificateDer<'static>) -> io::Result<Self> {
        if !(1..=MAX_LEAF).contains(&leaf.len()) { return Err(denied()); }
        let pin = *blake3::hash(leaf.as_ref()).as_bytes();
        Ok(Self { leaf, pin })
    }

    fn authenticates(&self, pin: [u8; 32], chain: &[CertificateDer<'_>]) -> bool {
        let [active] = chain else { return false };
        self.pin == pin && tls::matches_server_reissue(&self.leaf, active, Consensus)
    }
}

struct Inner {
    domain: Domain,
    roster: Option<[u8; 32]>,
    wire_root: [u8; 32],
    genesis_seal: Option<[u8; 32]>,
    learner_identity: Option<BlockLearner>,
    learner_consensus_reissued: bool,
    promoted_consensus_original: Option<PromotedOriginal>,
    me: Sender,
    peers: [Peer; 3],
    accept: TlsAcceptor,
    connect: TlsConnector,
    local_not_after: Option<u64>,
    original_verifier: Option<Arc<WebPkiServerVerifier>>,
    service_probe: Option<TlsConnector>,
    round: AtomicU64,
    learner_admitted: OnceLock<LearnerGate>,
    candidate_voting: OnceLock<CandidateVoting>,
    // An unreachable peer may keep OpenRaft's probe task alive even after
    // a different peer has answered the read. It must not consume the live
    // peer's slots. Reserve elections and catch-up independently, too.
    egress: [[Semaphore; 3]; 4],
    // Shared by transient Raft Links for this peer. In-flight RPCs never
    // queue behind a cache slot or reuse a stream before decoding the reply.
    idle: [IdleConnections; 3],
}
#[derive(Clone)]
pub struct VoterNet(Arc<Inner>);
fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

fn check_consensus_reissue(original: &CertificateDer<'_>, active: &CertificateDer<'_>) -> io::Result<()> {
    if !tls::matches_server_reissue(original, active, Consensus) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied,
            "expected the original consensus key and subject with client and server authentication"));
    }
    Ok(())
}

fn exchange_deadline(local: Option<u64>, authenticated_peer: &CertificateDer<'_>) -> io::Result<Option<u64>> {
    local.map(|local| Ok(local.min(crate::tls::not_after(authenticated_peer)?))).transpose()
}

fn check_deadline(deadline: Option<u64>) -> io::Result<()> {
    if deadline.is_some_and(|end| UnixTime::now().as_secs() > end) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "block consensus certificate expired"));
    }
    Ok(())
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
        if domain.canonical_volume() {
            return Err(denied());
        }
        Self::configure(domain, me, peers, roots, chain, key, None, None, None)
    }

    pub fn for_block(
        roster: &BlockRoster,
        me: u64,
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
        promoted_consensus_original: Option<CertificateDer<'static>>,
    ) -> io::Result<Self> {
        let original = promoted_consensus_original.map(PromotedOriginal::new).transpose()?;
        Self::configure(roster.domain().clone(), me, roster.voters().clone(), roots, chain, key, Some(roster.seal()), None, original)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn for_block_learner(
        roster: &BlockRoster,
        addr: SocketAddr,
        name: String,
        roots: RootCertStore,
        original: CertificateDer<'static>,
        reissue: Option<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        let reissued = reissue.is_some();
        let (identity, active) = if let Some(active) = reissue {
            let identity = BlockLearner::distinct_identity(addr, name, &original, roster)?;
            check_consensus_reissue(&original, &active)?;
            let name = ServerName::try_from(identity.name.as_str()).map_err(io::Error::other)?;
            let now = UnixTime::now();
            tls::server_verifier(Arc::new(roots.clone()))?.verify_server_cert(&active, &[], &name, &[], now)
                .map_err(io::Error::other)?;
            tls::client_verifier(roots.clone())?.verify_client_cert(&active, &[], now)
                .map_err(io::Error::other)?;
            (identity, active)
        } else {
            (BlockLearner::verified(addr, name, &original, roster, Arc::new(roots.clone()))?, original)
        };
        Self::configure(roster.domain().clone(), LEARNER, roster.voters().clone(), roots, vec![active], key,
            Some(roster.seal()), Some((identity, reissued)), None)
    }

    #[allow(clippy::too_many_arguments)]
    fn configure(
        domain: Domain,
        me: u64,
        peers: [Peer; 3],
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
        roster: Option<[u8; 32]>,
        learner: Option<(BlockLearner, bool)>,
        promoted_consensus_original: Option<PromotedOriginal>,
    ) -> io::Result<Self> {
        let learner_consensus_reissued = learner.as_ref().is_some_and(|(_, reissued)| *reissued);
        let learner_identity = learner.map(|(identity, _)| identity);
        let original_verifier = roster.map(|_| tls::server_verifier(Arc::new(roots.clone()))).transpose()?;
        let incarnation = if learner_identity.is_some() && me == LEARNER && roster.is_some() {
            1
        } else {
            let local = &peers[peer_index(me)?];
            if chain.first() != Some(&local.leaf) {
                let [leaf] = chain.as_slice() else { return Err(denied()) };
                let verifier = original_verifier.as_ref().ok_or_else(denied)?;
                check_consensus_reissue(&local.leaf, leaf)?;
                let now = UnixTime::now();
                verifier.verify_server_cert(leaf, &[], &local.name, &[], now).map_err(io::Error::other)?;
                tls::client_verifier(roots.clone())?.verify_client_cert(leaf, &[], now).map_err(io::Error::other)?;
            }
            local.incarnation.get()
        };
        if peers.iter().enumerate().any(|(i, p)| {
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
            incarnation,
        };
        let local_not_after = if roster.is_some() { Some(crate::tls::not_after(chain.first().ok_or_else(denied)?)?) } else { None };
        let accept = crate::tls::server(&[ALPN], roots.clone(), chain.clone(), key.clone_key())?;
        let service_probe = if roster.is_some() && me.id != LEARNER {
            Some(crate::tls::client(crate::block_replacement::SERVICE_PROBE, roots.clone(), chain.clone(), key.clone_key())?)
        } else { None };
        let connect = crate::tls::client(ALPN, roots, chain, key)?;
        let wire_root = wire::peer_root(&domain, roster);
        let genesis_seal = roster;
        let roster = roster.map(|seal| match &learner_identity {
            Some(identity) => crate::block_learner::member_seal(seal, identity.pin),
            None => seal,
        });
        Ok(Self(Arc::new(Inner {
            domain,
            roster,
            wire_root,
            genesis_seal,
            learner_identity,
            learner_consensus_reissued,
            promoted_consensus_original,
            me,
            peers,
            accept,
            connect,
            local_not_after,
            original_verifier,
            service_probe,
            round: AtomicU64::new(1),
            learner_admitted: OnceLock::new(),
            candidate_voting: OnceLock::new(),
            egress: std::array::from_fn(|_| {
                [Semaphore::new(HEARTBEAT_FLIGHTS), Semaphore::new(1), Semaphore::new(1)]
            }),
            idle: std::array::from_fn(|_| IdleConnections::new()),
        })))
    }
    /// Call only after TLS verifies client auth and key possession. A
    /// reissue must also serve the original server name. This lookup never
    /// interprets a learner or promoted certificate as a mutable pin.
    fn original_slot(&self, chain: &[CertificateDer<'_>]) -> Option<usize> {
        let leaf = chain.first()?;
        let peers = &self.0.peers;
        if let Some(slot) = peers.iter().position(|p| &p.leaf == leaf) {
            return Some(slot);
        }
        let verifier = self.0.original_verifier.as_ref()?;
        if chain.len() != 1 { return None; }
        let now = UnixTime::now();
        let mut matches = peers.iter().enumerate().filter(|(_, p)| {
            tls::matches_server_reissue(&p.leaf, leaf, Consensus)
                && verifier.verify_server_cert(leaf, &[], &p.name, &[], now).is_ok()
        });
        let (slot, _) = matches.next()?;
        if matches.next().is_some() { return None; }
        Some(slot)
    }

    pub(super) fn authenticates_original(&self, chain: &[CertificateDer<'_>]) -> bool {
        self.original_slot(chain).is_some()
    }

    fn authenticates_candidate(&self, v: &Voter, chain: &[CertificateDer<'_>], leaf: &CertificateDer<'_>) -> bool {
        let Some((candidate, phase)) = v.candidate_consensus() else { return false };
        if blake3::hash(leaf.as_ref()).as_bytes() == &candidate.pin { return true; }
        if phase != LearnerPhase::Promoted || !self.0.promoted_consensus_original.as_ref()
            .is_some_and(|original| original.authenticates(candidate.pin, chain))
        {
            return false;
        }
        // TLS already verified client auth and key possession. Require
        // current direct server trust and the same committed server name too.
        let Ok(name) = ServerName::try_from(candidate.name.as_str()) else { return false };
        self.0.original_verifier.as_ref().is_some_and(|verify| {
            verify.verify_server_cert(leaf, &[], &name, &[], UnixTime::now()).is_ok()
        })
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
        let chain = conn.peer_certificates().ok_or_else(denied)?;
        let leaf = chain.first().ok_or_else(denied)?;
        let from = if let Some(i) = self.original_slot(chain) {
            Sender { id: i as u64 + 1, incarnation: self.0.peers[i].incarnation.get() }
        } else if self.authenticates_candidate(v, chain, leaf) {
            Sender { id: LEARNER, incarnation: 1 }
        } else {
            return Err(denied());
        };
        if from.id == self.0.me.id {
            return Err(denied());
        }
        let deadline = exchange_deadline(self.0.local_not_after, leaf)?;
        let d = &self.0.domain;
        let mut previous_round = 0;
        loop {
            timeout(CALL_LIMIT, async {
                check_deadline(deadline)?;
                let (stamp, body) = wire::read(&mut tls, d, &self.0.wire_root, from, None).await?;
                check_deadline(deadline)?;
                if stamp.round <= previous_round {
                    return Err(wire::bad());
                }
                previous_round = stamp.round;
                let result = match stamp.kind {
                    wire::LEARNER_FRONTIER if self.0.me.id == LEARNER => {
                        let hold = NonZeroU64::new(u64::from_le_bytes(body.as_slice().try_into().map_err(|_| wire::bad())?))
                            .ok_or_else(wire::bad)?;
                        let (_, frontier) = v.learner_frontier(hold).ok_or_else(denied)?;
                        frontier.encode().to_vec()
                    }
                    wire::FILESYSTEM_SEAT
                        if d.filesystem
                            && from.id == 1
                            && stamp.term == 1
                            && body == RESERVED_SEAT =>
                    {
                        v.initial_filesystem_seat()?.encode().to_vec()
                    }
                    wire::VOTE => {
                        wire::vote_resp(&v.vote(from.id, wire::get_vote(&body, stamp.term)?).await?)
                    }
                    wire::PRE_VOTE => {
                        wire::vote_resp(&v.pre_vote(from.id, wire::get_vote(&body, stamp.term)?).await?)
                    }
                    wire::APPEND => wire::app_resp(
                        v.append(from.id, wire::get_append(d, &body, stamp.term)?)
                            .await?,
                    ),
                    _ => return Err(wire::bad()),
                };
                check_deadline(deadline)?;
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
impl VoterNet {
    pub(crate) fn check_filesystem(&self, d: &Domain, slot: u64) -> io::Result<()> {
        if !d.filesystem || &self.0.domain != d || self.0.me.id != slot {
            return Err(denied());
        }
        Ok(())
    }

    pub(crate) async fn filesystem_seat(&self, to: u64) -> io::Result<crate::FilesystemSeat> {
        let link = Link {
            net: self.clone(),
            to,
            learner: None,
        };
        // Startup can race the other two listeners. This read-only probe
        // neither appends nor votes, and is never needed after genesis.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let result = link
                .call(
                    (wire::FILESYSTEM_SEAT, 1),
                    Lane::Election,
                    RESERVED_SEAT.to_vec(),
                    RPCOption::new(CALL_LIMIT),
                    |body, _| crate::FilesystemSeat::decode(body),
                )
                .await;
            if !matches!(&result, Err(e) if e.kind() == io::ErrorKind::ConnectionRefused)
                || Instant::now() >= deadline
            {
                return result;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub(crate) async fn probe_learner(
        &self, candidate: BlockLearner, expected: LearnerFrontier,
    ) -> io::Result<(LearnerFrontier, CertificateDer<'static>)> {
        Link { net: self.clone(), to: LEARNER, learner: Some(candidate) }.call(
            (wire::LEARNER_FRONTIER, expected.term.get()),
            Lane::Heartbeat,
            expected.hold.get().to_le_bytes().to_vec(),
            RPCOption::new(CALL_LIMIT),
            |body, leaf| Ok((LearnerFrontier::decode(body)?, leaf.clone())),
        ).await
    }

    pub(crate) async fn probe_replacement_service(&self, plan: &crate::Replacement) -> io::Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let connector = self.0.service_probe.as_ref().ok_or_else(denied)?;
        let peer = plan.service();
        timeout(CALL_LIMIT, async {
            let tcp = TcpStream::connect(peer.addr).await?;
            let mut s = connector.connect(peer.name, tcp).await?;
            let tls = s.get_ref().1;
            if tls.alpn_protocol() != Some(crate::block_replacement::SERVICE_PROBE)
                || tls.peer_certificates().and_then(|c| c.first()) != Some(&peer.leaf)
            { return Err(denied()); }
            s.write_all(&self.0.wire_root).await?;
            s.write_all(&plan.ready.hold.get().to_le_bytes()).await?;
            s.shutdown().await?;
            let mut ready = [0; LearnerFrontier::LEN];
            s.read_exact(&mut ready).await?;
            if s.read(&mut [0]).await? != 0 || LearnerFrontier::decode(&ready)? != plan.ready { return Err(denied()); }
            Ok(())
        }).await.map_err(|_| io::ErrorKind::TimedOut)?
    }

}

impl CanonicalNetwork for VoterNet {
    fn genesis_seal(&self) -> Option<[u8; 32]> { self.0.genesis_seal }
    fn learner_identity(&self) -> Option<&BlockLearner> { self.0.learner_identity.as_ref() }
    fn learner_consensus_reissued(&self) -> bool { self.0.learner_consensus_reissued }
    fn promoted_consensus_original_pin(&self) -> Option<[u8; 32]> {
        self.0.promoted_consensus_original.as_ref().map(|original| original.pin)
    }

    fn roster_for(&self, domain: &Domain, slot: u64) -> io::Result<[u8; 32]> {
        let n = &self.0;
        if &n.domain != domain || n.me.id != slot {
            return Err(denied());
        }
        n.roster.ok_or_else(denied)
    }

    fn observe_learners(&self, admits: LearnerGate, voting: CandidateVoting) -> io::Result<()> {
        self.0.candidate_voting.set(voting).map_err(|_| denied())?;
        self.0.learner_admitted.set(admits).map_err(|_| denied())
    }
}

pub struct Link {
    net: VoterNet,
    to: u64,
    learner: Option<BlockLearner>,
}
impl RaftNetworkFactory<Types> for VoterNet {
    type Network = Link;
    async fn new_client(&mut self, target: u64, node: &LogNode) -> Link {
        Link {
            net: self.clone(),
            to: target,
            learner: match node {
                LogNode::Learner(candidate) if target == LEARNER => Some(candidate.clone()),
                _ => None,
            },
        }
    }
}
impl Link {
    fn check_returned_vote(&self, vote: Vote) -> io::Result<()> {
        if (self.to == LEARNER || vote.leader_id.voted_for == LEARNER)
            && !self.net.0.candidate_voting.get().is_some_and(|allows| allows())
        { return Err(denied()); }
        Ok(())
    }

    async fn call<T>(
        &self,
        stamp: (u16, u64),
        lane: Lane,
        body: Vec<u8>,
        opt: RPCOption,
        decode: impl FnOnce(&[u8], &CertificateDer<'static>) -> io::Result<T>,
    ) -> io::Result<T> {
        let (kind, term) = stamp;
        let n = &self.net.0;
        check_deadline(n.local_not_after)?;
        if self.to == n.me.id || (n.me.id == LEARNER && !n.candidate_voting.get().is_some_and(|allows| allows())) {
            return Err(denied());
        }
        let i = if self.to == LEARNER && n.roster.is_some() {
            3
        } else {
            peer_index(self.to)?
        };
        let (addr, name, incarnation, leaf, candidate_pin) = if let Some(p) = n.peers.get(i) {
            (p.addr, p.name.clone(), p.incarnation.get(), Some(&p.leaf), None)
        } else {
            let candidate = self.learner.as_ref().ok_or_else(denied)?;
            let phase = n.learner_admitted.get().and_then(|admits| admits(candidate)).ok_or_else(denied)?;
            let may_reissue = phase == LearnerPhase::Promoted && kind != wire::LEARNER_FRONTIER;
            (candidate.addr, ServerName::try_from(candidate.name.clone()).map_err(|_| denied())?, 1, None,
                Some((candidate.pin, may_reissue)))
        };
        let _credit = n.egress[i][lane as usize]
            .try_acquire()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let idle = n.idle.get(i).and_then(|idle| idle.take(lane));
        let round = n
            .round
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |r| r.checked_add(1))
            .map_err(|_| io::Error::other("RPC round exhausted"))?;
        let st = Stamp { kind, term, round };
        timeout(CALL_LIMIT.min(opt.hard_ttl()), async {
            let (mut tls, deadline) = if let Some(idle) = idle {
                (idle.tls, idle.not_after)
            } else {
                let tcp = TcpStream::connect(addr).await?;
                tcp.set_nodelay(true)?;
                let tls = n.connect.connect(name, tcp).await?;
                let conn = tls.get_ref().1;
                let chain = conn.peer_certificates().ok_or_else(denied)?;
                let actual = chain.first().ok_or_else(denied)?;
                if conn.alpn_protocol() != Some(ALPN)
                    || match candidate_pin {
                        Some((expected, may_reissue)) => blake3::hash(actual.as_ref()).as_bytes() != &expected
                            && !(may_reissue && n.promoted_consensus_original.as_ref()
                                .is_some_and(|original| original.authenticates(expected, chain))),
                        None => !leaf.is_some_and(|enrolled| enrolled == actual
                            || (n.roster.is_some() && chain.len() == 1
                                && tls::matches_server_reissue(enrolled, actual, Consensus))),
                    }
                {
                    return Err(denied());
                }
                let deadline = exchange_deadline(n.local_not_after, actual)?;
                (tls, deadline)
            };
            check_deadline(deadline)?;
            wire::write(&mut tls, &n.domain, &n.wire_root, n.me, st, &body).await?;
            let (_, reply) = wire::read(
                &mut tls,
                &n.domain,
                &n.wire_root,
                Sender {
                    id: self.to,
                    incarnation,
                },
                Some(st),
            )
            .await?;
            check_deadline(deadline)?;
            let leaf = tls.get_ref().1.peer_certificates().and_then(|c| c.first()).ok_or_else(denied)?;
            let result = decode(&reply, leaf)?;
            if let Some(idle) = n.idle.get(i) {
                idle.put(lane, IdleConnection { tls, not_after: deadline, returned: Instant::now() });
            }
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
    ) -> RPCError<Types> {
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
fn failed(e: io::Error) -> Unreachable<Types> {
    Unreachable::new(&e)
}
impl RaftNetworkV2<Types> for Link {
    type SnapshotData = ();

    async fn append_entries(
        &mut self,
        msg: AppendEntriesRequest<Types>,
        opt: RPCOption,
    ) -> Result<AppendResult<Types>, RPCError<Types>> {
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
            |reply, _| {
                let result = wire::get_app_resp(reply, &msg)?;
                if let Err(AppendError::HigherVote(vote)) = result {
                    self.check_returned_vote(vote)?;
                }
                Ok(result)
            },
        )
        .await
        .map_err(|e| self.call_error(RPCTypes::AppendEntries, budget, e))
    }
    async fn vote(&mut self, msg: VoteRequest<Types>, opt: RPCOption) -> Result<VoteResponse<Types>, RPCError<Types>> {
        self.send_vote(msg, opt, wire::VOTE, RPCTypes::Vote).await
    }
    async fn pre_vote(&mut self, msg: VoteRequest<Types>, opt: RPCOption) -> Result<VoteResponse<Types>, RPCError<Types>> {
        self.send_vote(msg, opt, wire::PRE_VOTE, RPCTypes::PreVote).await
    }
    async fn full_snapshot(
        &mut self, _: Vote, _: SnapshotOf<Types, ()>,
        _: impl Future<Output = ReplicationClosed> + OptionalSend + 'static, _: RPCOption,
    ) -> Result<SnapshotResponse<Types>, StreamingError<Types>> {
        Err(failed(io::ErrorKind::Unsupported.into()).into())
    }
}
impl Link {
    async fn send_vote(&self, msg: VoteRequest<Types>, opt: RPCOption, kind: u16, action: RPCTypes)
        -> Result<VoteResponse<Types>, RPCError<Types>>
    {
        let budget = CALL_LIMIT.min(opt.hard_ttl());
        self.call(
            (kind, msg.vote.leader_id.term), Lane::Election, wire::vote_req(&msg).map_err(failed)?, opt,
            |reply, _| {
                let reply = wire::get_vote_resp(reply)?;
                if reply.vote > msg.vote { self.check_returned_vote(reply.vote)?; }
                Ok(reply)
            },
        ).await.map_err(|e| self.call_error(action, budget, e))
    }
}
