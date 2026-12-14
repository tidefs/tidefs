// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Authenticated one-call streams. No client-supplied WAL bytes or claimed
//! credential fingerprint reach the state machine. A missing reply is unknown.
mod acquire;
mod block_queue;
mod reader_queue;
pub use block_queue::BlockQueue;
pub use reader_queue::ReaderQueue;
#[cfg(feature = "delegated-frame-sink")]
mod frame_sink;
#[cfg(feature = "delegated-frame-sink")]
pub use frame_sink::{FrameSink, PeerSource};
#[cfg(feature = "delegated-frame-source")]
mod frame_source;
#[cfg(feature = "delegated-frame-source")]
pub use frame_source::{CanonicalFrameSource, FrameSourceError, PostedFrame};
mod ingress;
pub use ingress::SplitLimits;
mod recall_worker;
pub use recall_worker::{RecallWorker, ReleaseReceipt};
mod release;
pub const CLOSE_ALPN: &[u8] = b"tidefs-self-close/1";
use tidefs_delegation_rpc::authority::{pairing, ReadPair};
mod block_witness;
mod range_stream;
mod filesystem_queue;
pub use filesystem_queue::FilesystemQueue;
mod filesystem_read;
pub use filesystem_read::{FilesystemObservation, FilesystemResult};
mod filesystem_rename;
mod write_receipt;
mod writer_read;
pub const WRITE_RECEIPT_ALPN: &[u8] = b"tidefs-write-receipt/1";
pub const WRITER_READ_ALPN: &[u8] = b"tidefs-writer-read/1";
pub use acquire::{Enrollment, LearnerAdmission, MaintenanceOp, MaintenanceReply, QueueResult, ReplacementStatus, Retirement, TryGrant, VolumeReservations};
pub use release::RecallPoll;
pub const ACQUIRE_ALPN: &[u8] = b"tidefs-acquire/1";
mod wire;
pub const READ_ALPN: &[u8] = b"tidefs-read/1";
use crate::{tls, transport::{Peer, VoterNet}, BlockLearner, BlockRoster, Domain, LearnerFrontier, Voter, WriteReply, WriteRequest};
use std::{
    io,
    num::NonZeroU64 as Nz,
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
        pki_types::{CertificateDer, PrivateKeyDer},
        RootCertStore,
    },
    TlsAcceptor, TlsConnector,
};
pub const ALPN: &[u8] = b"tidefs-write/1";
const LIMIT: Duration = Duration::from_secs(3);
fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}
fn index(id: u64) -> io::Result<usize> {
    if (1..=3).contains(&id) {
        Ok(id as usize - 1)
    } else {
        Err(denied())
    }
}
// The order is shared; what is safe to do at the next slot depends on the RPC.
fn voter_slots(first: u64) -> io::Result<[u64; 3]> {
    let start = index(first)?;
    Ok(std::array::from_fn(|n| ((start + n) % 3 + 1) as u64))
}
fn interrupted(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(
        e.kind(),
        ConnectionRefused
            | ConnectionAborted
            | ConnectionReset
            | NotConnected
            | UnexpectedEof
            | TimedOut
            | BrokenPipe
            | HostUnreachable
            | NetworkUnreachable
    )
}
struct ReadPin<'a>(Option<tidefs_delegation_rpc::Use<'a>>);
impl Drop for ReadPin<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = p.complete();
        }
    }
}
/// The trusted roster (slot 1, 2, 3) is for this domain and this RPC role,
/// not voter transport credentials. The caller chooses which slot to try.
pub struct Client {
    domain: Domain,
    peers: [Peer; 3],
    recall_peers: Option<[Peer; 3]>,
    saved_successor: Option<crate::SavedBlockRoute>,
    replacement_service: std::sync::OnceLock<Peer>,
    tls: TlsConnector,
    read_tls: TlsConnector,
    range_tls: Option<TlsConnector>,
    pair_tls: TlsConnector,
    writer_read_tls: TlsConnector,
    receipt_tls: TlsConnector,
    acquire_tls: TlsConnector,
    close_tls: TlsConnector,
    return_tls: TlsConnector,
    leaf: CertificateDer<'static>,
    round: AtomicU64,
    calls: Semaphore,
    recall_calls: Semaphore,
    filesystem_idle: [filesystem_read::IdleSlot; 3],
    filesystem_edit_idle: [filesystem_rename::IdleSlot; 3],
}
impl Client {
    /// Capacity bound into the authenticated voter domain.
    pub fn volume_bytes(&self) -> u64 {
        self.domain.volume_bytes
    }

    pub fn new(
        domain: Domain,
        peers: [Peer; 3],
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        if !(domain.canonical_volume() || domain.filesystem)
            || !domain.valid_mode()
            || peers.iter().enumerate().any(|(i, p)| {
                p.leaf.is_empty()
                    || Some(&p.leaf) == chain.first()
                    || peers[..i]
                        .iter()
                        .any(|q| q.leaf == p.leaf || q.addr == p.addr)
            })
        {
            return Err(denied());
        }
        let data_alpn = if domain.filesystem {
            filesystem_rename::ALPN
        } else {
            ALPN
        };
        let read_alpn = if domain.filesystem {
            filesystem_read::ALPN
        } else {
            READ_ALPN
        };
        let range_tls = (domain.canonical_volume() && chain.len() == 1)
            .then(|| tls::client(range_stream::ALPN, roots.clone(), chain.clone(), key.clone_key()))
            .transpose()?;
        Ok(Self {
            domain,
            peers,
            recall_peers: None,
            saved_successor: None,
            replacement_service: std::sync::OnceLock::new(),
            leaf: chain.first().ok_or_else(denied)?.clone(),
            close_tls: tls::client(CLOSE_ALPN, roots.clone(), chain.clone(), key.clone_key())?,
            receipt_tls: tls::client(
                WRITE_RECEIPT_ALPN,
                roots.clone(),
                chain.clone(),
                key.clone_key(),
            )?,
            return_tls: tls::client(
                tidefs_delegation_rpc::ALPN,
                roots.clone(),
                chain.clone(),
                key.clone_key(),
            )?,
            acquire_tls: tls::client(ACQUIRE_ALPN, roots.clone(), chain.clone(), key.clone_key())?,
            writer_read_tls: tls::client(
                WRITER_READ_ALPN,
                roots.clone(),
                chain.clone(),
                key.clone_key(),
            )?,
            pair_tls: tls::client(pairing::ALPN, roots.clone(), chain.clone(), key.clone_key())?,
            read_tls: tls::client(read_alpn, roots.clone(), chain.clone(), key.clone_key())?,
            range_tls,
            tls: tls::client(data_alpn, roots, chain, key)?,
            round: AtomicU64::new(1),
            calls: Semaphore::new(12),
            recall_calls: Semaphore::new(2),
            filesystem_idle: Default::default(),
            filesystem_edit_idle: Default::default(),
        })
    }
    /// Optional second address per slot. The name, leaf and incarnation cannot
    /// be changed by this routing option. Never fall back to the data listener.
    pub fn with_recall_addresses(mut self, addrs: [std::net::SocketAddr; 3]) -> io::Result<Self> {
        if addrs.iter().enumerate().any(|(i, a)| {
            a.port() == 0
                || a.ip().is_unspecified()
                || addrs[..i].contains(a)
                || self.peers.iter().any(|p| p.addr == *a)
        }) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "recall routes must be three distinct addresses outside the data roster",
            ));
        }
        self.recall_peers = Some(std::array::from_fn(|i| Peer {
            addr: addrs[i],
            ..self.peers[i].clone()
        }));
        Ok(self)
    }
    // Enrollment is stable for the holder's lifetime. Checking it does not
    // claim a grant or consume a writer's one fresh attachment.
    fn holder_scope(
        &self,
        h: &tidefs_delegation_rpc::Holder,
    ) -> io::Result<tidefs_delegation_rpc::Scope> {
        let (s, leaf) = h.principal();
        if (s.pool, s.dataset, leaf) != (self.domain.pool, self.domain.dataset, &self.leaf) {
            return Err(denied());
        }
        Ok(s)
    }
    fn peer(&self, id: u64) -> io::Result<&Peer> {
        if id == crate::block_learner::LEARNER {
            return self.replacement_service.get().ok_or_else(|| io::ErrorKind::NotConnected.into());
        }
        Ok(&self.peers[index(id)?])
    }

    fn recall_peer(&self, id: u64) -> io::Result<&Peer> {
        if let Some(peers) = &self.recall_peers {
            return Ok(&peers[index(id)?]);
        }
        self.peer(id)
    }

    /// Add a dial target from the deployment's local custody. Do not install
    /// it as an RPC route until it reports the same locally applied final intent.
    pub fn with_saved_block_route(mut self, route: Option<crate::SavedBlockRoute>) -> Self {
        self.saved_successor = route;
        self
    }

    /// Learn the immutable successor route from a pinned original or verify
    /// a target from saved deployment data. This never grants authority.
    pub async fn discover_block_service(&self, scope: tidefs_delegation_rpc::Scope, seal: [u8; 32]) {
        if !self.domain.canonical_volume() || self.replacement_service.get().is_some() {
            return;
        }
        if let Some(saved) = &self.saved_successor {
            let peer = saved.plan.service();
            let id = crate::block_learner::LEARNER;
            if saved.matches_seal(seal) && self.distinct_service(&peer)
                && self.published_block_route(id, &peer, scope, seal).await
                    .is_ok_and(|plan| plan.as_ref() == Some(&saved.plan))
            {
                let _ = self.replacement_service.set(peer);
                return;
            }
        }
        for id in 1..=3 {
            if let Ok(Some(plan)) = self.published_block_route(id, &self.peers[id as usize - 1], scope, seal).await {
                let peer = plan.service();
                if self.distinct_service(&peer) {
                    let _ = self.replacement_service.set(peer);
                    return;
                }
            }
        }
    }

    fn distinct_service(&self, peer: &Peer) -> bool {
        peer.leaf != self.leaf && self.peers.iter().all(|p| p.leaf != peer.leaf && p.addr != peer.addr)
    }

    pub fn route_slots(&self, first: u64) -> io::Result<impl Iterator<Item = u64> + Clone + use<>> {
        let count = if self.replacement_service.get().is_some() { 4 } else { 3 };
        if !(1..=count).contains(&first) { return Err(denied()); }
        Ok((0..count).map(move |n| (first - 1 + n) % count + 1))
    }

    fn credit(&self) -> io::Result<tokio::sync::SemaphorePermit<'_>> {
        self.calls
            .try_acquire()
            .map_err(|_| io::ErrorKind::WouldBlock.into())
    }
    fn admission(&self) -> io::Result<(tokio::sync::SemaphorePermit<'_>, Nz)> {
        let credit = self.credit()?;
        Ok((credit, self.next_round()?))
    }
    fn recall_credit(&self) -> io::Result<tokio::sync::SemaphorePermit<'_>> {
        self.recall_calls
            .try_acquire()
            .map_err(|_| io::ErrorKind::WouldBlock.into())
    }
    fn next_round(&self) -> io::Result<Nz> {
        let n = self
            .round
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |r| r.checked_add(1))
            .map_err(|_| io::Error::other("round exhausted"))?;
        Ok(Nz::new(n).unwrap())
    }
    async fn connect(
        &self,
        id: u64,
        p: &Peer,
        connector: &TlsConnector,
        alpn: &[u8],
    ) -> io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let tcp = TcpStream::connect(p.addr).await?;
        tcp.set_nodelay(true)?;
        // TLS failure ends this block route before any RPC is sent. The
        // next route must independently pass the same checks.
        let route_error = |e| {
            if self.domain.canonical_volume() {
                io::Error::new(io::ErrorKind::NotConnected, e)
            } else {
                e
            }
        };
        let s = connector.connect(p.name.clone(), tcp).await.map_err(route_error)?;
        let conn = s.get_ref().1;
        let pinned = match conn.peer_certificates() {
            Some([leaf, ..]) if leaf == &p.leaf => true,
            // Slot 4's pin comes only from the published or saved final route.
            Some([leaf]) if self.domain.canonical_volume()
                && (id == crate::block_learner::LEARNER
                    || index(id).is_ok_and(|slot| p.leaf == self.peers[slot].leaf)) =>
                tls::matches_server_reissue(&p.leaf, leaf, tls::ServerRole::HolderService),
            _ => false,
        };
        if conn.alpn_protocol() != Some(alpn) || !pinned {
            return Err(if self.domain.canonical_volume() {
                io::Error::new(io::ErrorKind::NotConnected,
                    "voter TLS identity or protocol did not match the configured route")
            } else {
                denied()
            });
        }
        Ok(s)
    }
    /// Discover a reader peer from one quorum-checked snapshot. A plan is not a grant.
    pub async fn read_pair(&self, id: u64, q: pairing::Lookup) -> io::Result<ReadPair> {
        self.read_pair_outcome(id, q).await?.ok_or_else(denied)
    }
    /// A complete, pinned negative reply is `Ok(None)`. A failed read barrier,
    /// bad stream, or unauthenticated refusal is not such a reply.
    pub async fn read_pair_outcome(
        &self,
        id: u64,
        q: pairing::Lookup,
    ) -> io::Result<Option<ReadPair>> {
        if (q.own.scope.pool, q.own.scope.dataset) != (self.domain.pool, self.domain.dataset) {
            return Err(denied());
        }
        let p = self.peer(id)?;
        let (_credit, round) = self.admission()?;
        timeout(LIMIT, async {
            let mut s = self.connect(id, p, &self.pair_tls, pairing::ALPN).await?;
            // The connection has already authenticated the sealed route. Its
            // actual leaf need not be the original DER after a service reissue.
            let authenticated_service = s.get_ref().1.peer_certificates()
                .and_then(|chain| chain.first()).ok_or_else(denied)?.clone();
            q.fetch(&mut s, &authenticated_service, &self.leaf, id, p.incarnation, round)
                .await
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
    /// Look up the same immutable read-pair request across the configured roster.
    /// A transport interruption starts a *new* pinned TLS round at the next slot.
    /// Only a complete quorum-checked answer is returned. Never retries data IO.
    pub async fn locate_read_pair(
        &self,
        preferred: u64,
        q: pairing::Lookup,
    ) -> io::Result<(u64, ReadPair)> {
        let (slot, pair) = self.locate_read_pair_outcome(preferred, q).await?;
        Ok((slot, pair.ok_or_else(denied)?))
    }
    /// Return the slot and decision from one completed lookup. A checked
    /// absence terminates the pass just like a checked pair.
    pub async fn locate_read_pair_outcome(
        &self,
        preferred: u64,
        q: pairing::Lookup,
    ) -> io::Result<(u64, Option<ReadPair>)> {
        self.probe_read_roster(preferred, |slot| self.read_pair_outcome(slot, q))
            .await
    }
    // Each network attempt has its own pinned stream and round. Read-only
    // lookup or read at a fixed root; never pass a post or mutation here.
    async fn probe_read_roster<T>(
        &self,
        preferred: u64,
        mut probe: impl AsyncFnMut(u64) -> io::Result<T>,
    ) -> io::Result<(u64, T)> {
        let mut slots = self.route_slots(preferred)?.peekable();
        while let Some(slot) = slots.next() {
            match probe(slot).await {
                Ok(value) => return Ok((slot, value)),
                Err(e) if slots.peek().is_some() && interrupted(&e) => continue,
                Err(e) => return Err(e),
            }
        }
        unreachable!("nonempty roster")
    }
    pub async fn write(&self, id: u64, req: &WriteRequest) -> io::Result<WriteReply> {
        let p = self.peer(id)?;
        let (_credit, round) = self.admission()?;
        timeout(LIMIT, async {
            let mut s = self.connect(id, p, &self.tls, ALPN).await?;
            let size = wire::send_call(&mut s, &self.domain, req, id, p.incarnation, round).await?;
            wire::recv_reply(
                &mut s,
                &self.domain,
                id,
                p.incarnation,
                round,
                *blake3::hash(&req.payload).as_bytes(),
                size,
            )
            .await
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
}
/// Dedicated endpoint identity provisioned for one fixed voter. The outer TLS
/// verifier admits a CA, not writes: only matching row or history may proceed.
pub struct Server {
    domain: Domain,
    id: u64,
    inc: Nz,
    tls: TlsAcceptor,
    enrollment: Vec<Enrollment>,
    operator: Option<CertificateDer<'static>>,
    service_leaf: CertificateDer<'static>,
    range_slots: Semaphore,
    replacement_service: Option<LocalReplacementService>,
    replacement_probe_net: Option<VoterNet>,
    block_membership: Option<BlockMembership>,
    roster: Option<[u8; 32]>,
}
#[derive(Clone)]
pub(super) struct LocalReplacementService {
    pub(super) original: BlockLearner,
    pub(super) reissued: bool,
}

fn check_service_reissue(
    original: &CertificateDer<'_>, active: &CertificateDer<'_>,
    name: &tokio_rustls::rustls::pki_types::ServerName<'_>, roots: Arc<RootCertStore>,
) -> io::Result<()> {
    use tokio_rustls::rustls::{client::danger::ServerCertVerifier, pki_types::UnixTime};
    if !tls::matches_server_reissue(original, active, tls::ServerRole::HolderService) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied,
            "expected the original service key and subject with server-only authentication"));
    }
    tls::server_verifier(roots)?.verify_server_cert(active, &[], name, &[], UnixTime::now())
        .map_err(io::Error::other)?;
    Ok(())
}

struct BlockMembership {
    net: VoterNet,
    roster: BlockRoster,
    roots: Arc<RootCertStore>,
}
impl Server {
    fn block_return_holder(&self, scope: tidefs_delegation_rpc::Scope) -> Option<&Enrollment> {
        if !self.domain.canonical_volume() {
            return None;
        }
        self.enrollment.iter().find(|row| row.holder.scope == scope)
    }

    fn reissued_block_holder(
        &self,
        scope: tidefs_delegation_rpc::Scope,
        leaf: &CertificateDer<'_>,
    ) -> Option<&Enrollment> {
        self.block_return_holder(scope).filter(|row| {
            &row.holder.leaf != leaf
                && tidefs_delegation_rpc::matches_client_reissue(&row.holder.leaf, leaf)
        })
    }

    pub(super) fn replacement_service(&self) -> Option<&LocalReplacementService> {
        self.replacement_service.as_ref()
    }

    /// End of the active canonical block service certificate, in Unix seconds.
    /// Filesystem services are not part of this block voter lifecycle.
    pub fn block_service_not_after(&self) -> io::Result<Option<u64>> {
        self.domain.canonical_volume().then(|| tls::not_after(&self.service_leaf)).transpose()
    }

    pub fn new(
        domain: Domain,
        id: u64,
        inc: Nz,
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        if !domain.filesystem {
            return Err(denied());
        }
        Self::configure(domain, id, inc, roots, chain, key)
    }

    pub fn for_block(
        roster: BlockRoster,
        net: VoterNet,
        id: u64,
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        use crate::transport::CanonicalNetwork;
        let service = &roster.services()[index(id)?];
        if net.roster_for(roster.domain(), id)? != roster.seal() {
            return Err(denied());
        }
        let trust = Arc::new(roots.clone());
        if chain.first() != Some(&service.leaf) {
            let [leaf] = chain.as_slice() else { return Err(denied()) };
            check_service_reissue(&service.leaf, leaf, &service.name, trust.clone())?;
        }
        let mut server = Self::configure(roster.domain().clone(), id, service.incarnation, roots, chain, key)?;
        server.enrollment = roster.holders().to_vec();
        server.operator = roster.operator().cloned();
        server.roster = Some(roster.seal());
        server.block_membership = Some(BlockMembership { net, roster, roots: trust });
        Ok(server)
    }

    pub fn for_replacement(
        roster: BlockRoster, net: VoterNet, addr: std::net::SocketAddr, name: String,
        roots: RootCertStore, original: CertificateDer<'static>, reissue: Option<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        use crate::transport::CanonicalNetwork;
        let slot = crate::block_learner::LEARNER;
        let local = net.roster_for(roster.domain(), slot)?;
        if net.genesis_seal() != Some(roster.seal()) { return Err(denied()); }
        let trust = Arc::new(roots.clone());
        let reissued = reissue.is_some();
        let (original, active) = if let Some(active) = reissue {
            let dns = tokio_rustls::rustls::pki_types::ServerName::try_from(name.clone()).map_err(io::Error::other)?;
            check_service_reissue(&original, &active, &dns, trust)?;
            (BlockLearner::distinct_identity(addr, name, &original, &roster)?, active)
        } else {
            (BlockLearner::verified_service(addr, name, &original, &roster, trust)?, original)
        };
        let mut server = Self::configure(roster.domain().clone(), slot, Nz::MIN, roots, vec![active], key)?;
        server.enrollment = roster.holders().to_vec();
        server.operator = roster.operator().cloned();
        server.roster = Some(local);
        server.replacement_service = Some(LocalReplacementService { original, reissued });
        // Pre-promotion proof has always required the exact candidate leaf.
        server.replacement_probe_net = (!reissued).then_some(net);
        Ok(server)
    }

    fn configure(
        domain: Domain,
        id: u64,
        inc: Nz,
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        if !(domain.canonical_volume() && id == crate::block_learner::LEARNER) { index(id)?; }
        if !(domain.canonical_volume() || domain.filesystem) || !domain.valid_mode() {
            return Err(denied());
        }
        let protocols: &[&[u8]] = if id == crate::block_learner::LEARNER {
            &[ALPN, READ_ALPN, pairing::ALPN, ACQUIRE_ALPN, WRITER_READ_ALPN, WRITE_RECEIPT_ALPN,
                CLOSE_ALPN, tidefs_delegation_rpc::ALPN, crate::block_replacement::SERVICE_PROBE]
        } else if domain.filesystem {
            &[filesystem_rename::ALPN, filesystem_read::ALPN, ACQUIRE_ALPN, CLOSE_ALPN, tidefs_delegation_rpc::ALPN]
        } else {
            &[
                ALPN,
                READ_ALPN,
                range_stream::ALPN,
                pairing::ALPN,
                ACQUIRE_ALPN,
                WRITER_READ_ALPN,
                WRITE_RECEIPT_ALPN,
                CLOSE_ALPN,
                tidefs_delegation_rpc::ALPN,
            ]
        };
        Ok(Self {
            domain,
            id,
            inc,
            enrollment: vec![],
            operator: None,
            block_membership: None,
            roster: None,
            service_leaf: chain.first().ok_or_else(denied)?.clone(),
            range_slots: Semaphore::new(range_stream::MAX_STREAMS),
            replacement_service: None,
            replacement_probe_net: None,
            tls: tls::server(protocols, roots, chain, key)?,
        })
    }
    async fn receive(&self, tcp: TcpStream, tls: &TlsAcceptor, v: &Voter) -> io::Result<()> {
        tcp.set_nodelay(true)?;
        let mut s = tls.accept(tcp).await?;
        let conn = s.get_ref().1;
        let protocol = conn.alpn_protocol().ok_or_else(denied)?;
        let peer = conn.peer_certificates().ok_or_else(denied)?;
        let leaf = peer.first().ok_or_else(denied)?.clone();
        let direct = peer.len() == 1;
        // TLS already verified client auth and key possession. A reissue must
        // be a direct leaf, not a chain through a delegated issuer.
        let is_operator = protocol == ACQUIRE_ALPN
            && self.operator.as_ref().is_some_and(|enrolled| {
                enrolled == &leaf
                    || (direct
                        && tidefs_delegation_rpc::matches_client_reissue(enrolled, &leaf))
            });
        if protocol == crate::block_replacement::SERVICE_PROBE {
            if !self.replacement_probe_net.as_ref().is_some_and(|net| net.authenticates_original(peer)) {
                return Err(denied());
            }
            use tokio::io::AsyncReadExt;
            let mut query = [0; 40];
            s.read_exact(&mut query).await?;
            let seal = v.block_genesis_seal().ok_or_else(denied)?;
            if s.read(&mut [0]).await? != 0 || query[..32] != crate::transport::wire::peer_root(&self.domain, Some(seal)) {
                return Err(denied());
            }
            let (_, ready) = v.learner_frontier(wire::nz(&query, 32)?).ok_or_else(denied)?;
            use tokio::io::AsyncWriteExt;
            s.write_all(&ready.encode()).await?;
            return s.shutdown().await;
        }
        if self.replacement_service.as_ref().is_some_and(|service| {
            !v.published_replacement().is_some_and(|(_, p)| p.matches_service(&service.original))
        }) { return Err(denied()); }
        if self.domain.filesystem {
            return match protocol {
                filesystem_rename::ALPN => self.filesystem_edits(&mut s, &leaf, v).await,
                filesystem_read::ALPN => self.observe_filesystem(&mut s, &leaf, v).await,
                CLOSE_ALPN => self.self_close(&mut s, &leaf, direct, v).await,
                tidefs_delegation_rpc::ALPN => self.release(&mut s, v).await,
                ACQUIRE_ALPN => self.acquire(&mut s, &leaf, false, false, v).await,
                _ => Err(denied()),
            };
        }
        if protocol != ACQUIRE_ALPN && !v.holds_service() {
            return Err(denied());
        }
        if protocol == pairing::ALPN {
            let local = self
                .enrollment
                .iter()
                .find(|e| e.holder.leaf == leaf)
                .ok_or_else(denied)?;
            let q = pairing::Incoming::receive(&mut s, &local.holder, self.id, self.inc).await?;
            v.barrier().await?;
            let resolved = v.inspect(|t| q.resolve(t));
            return resolved.reply().await;
        }
        if protocol == WRITE_RECEIPT_ALPN {
            return self.serve_write_receipt(&mut s, &leaf, v).await;
        }
        if protocol == CLOSE_ALPN {
            return self.self_close(&mut s, &leaf, direct, v).await;
        }
        if protocol == tidefs_delegation_rpc::ALPN {
            return self.release(&mut s, v).await;
        }
        if protocol == ACQUIRE_ALPN {
            return self.acquire(&mut s, &leaf, is_operator, direct, v).await;
        }
        if protocol == WRITER_READ_ALPN {
            return writer_read::serve(&mut s, &self.domain, self.id, self.inc, &leaf, v).await;
        }
        if protocol == range_stream::ALPN {
            return self.serve_range_stream(&mut s, leaf, direct, v).await;
        }
        if protocol == READ_ALPN {
            return block_witness::serve(&mut s, &self.domain, self.id, self.inc, leaf, v).await;
        }
        if protocol != ALPN {
            return Err(denied());
        }
        let (round, req) = wire::recv_call(&mut s, &self.domain, self.id, self.inc, &leaf).await?;
        let reply = v.peer_write(&req, &leaf).await?;
        wire::send_reply(&mut s, &self.domain, self.id, self.inc, round, &reply).await
    }
}
