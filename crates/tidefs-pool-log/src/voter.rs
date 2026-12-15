// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use openraft::{
    async_runtime::watch::WatchReceiver,
    network::{NetSnapshot, RaftNetworkFactory},
    raft::{AppendEntriesRequest, AppendResult, ReadPolicy, VoteRequest, VoteResponse},
    storage::{RaftLogStorage, RaftStateMachine},
    Config, Membership, Precondition, Raft, RaftLogReader, RaftMetrics, SnapshotPolicy,
};
use std::num::NonZeroU64 as Nz;
use std::{collections::BTreeSet, io, path::Path, sync::Arc, time::Duration};
use tidefs_delegation_rpc::authority::Reservations;
use tidefs_membership_epoch::block_cutover::BlockVoting;
use crate::block_replacement::Replacement;
use tokio::{
    sync::{Mutex, Semaphore},
    time::{timeout_at, Instant},
};

// A fresh read check fans out to both remote voters. Do not let a burst of
// reads launch more probes than the transport can service alongside regular
// replication and election heartbeats. Keep admission for control questions
// (including recalls) distinct from admission for data reads.
#[derive(Clone, Copy)]
enum ReadCheck {
    Control,
    Data,
    FilesystemEdit,
}
struct ReadChecks {
    data: Semaphore,
    control: Semaphore,
    in_flight: Mutex<()>,
}
impl ReadChecks {
    fn new() -> Self {
        Self {
            data: Semaphore::new(4),
            control: Semaphore::new(4),
            in_flight: Mutex::new(()),
        }
    }
}
const READ_CHECK_LIMIT: Duration = Duration::from_secs(2);
const READ_RECHECK_PAUSE: Duration = Duration::from_millis(50);
const WITNESS_IO_SLOTS: u32 = 2;

// Cancellation can only happen during the consensus barrier. No buffers or
// publication are handed to an asynchronous worker by this read path.
struct LocalRead<'a>(Option<tidefs_delegation_rpc::Use<'a>>);
impl Drop for LocalRead<'_> {
    fn drop(&mut self) {
        if let Some(pin) = self.0.take() {
            let _ = pin.complete();
        }
    }
}
/// The deployment supplies an authenticated transport binding the three peer
/// IDs to this pool. No raw membership/snapshot/initialize API for clients.
#[derive(Clone)]
pub struct Voter {
    node: u64,
    fresh: bool,
    domain: Domain,
    roster: Option<[u8; 32]>,
    genesis_seal: Option<[u8; 32]>,
    volume_journal_id: Option<[u8; 32]>,
    core: Raft<Types, Machine>,
    applied: Machine,
    read_checks: Arc<ReadChecks>,
    witness_io: Arc<Semaphore>,
    filesystem_edit: Arc<Mutex<()>>,
    filesystem_bootstrap: Option<transport::VoterNet>,
    filesystem_origin: Option<FilesystemSeat>,
    block_replacement: Arc<Mutex<()>>,
    replacement_service: Option<crate::write_rpc::LocalReplacementService>,
}
impl Voter {
    pub async fn create(
        dir: &Path,
        domain: Domain,
        node: u64,
        network: impl RaftNetworkFactory<Types, Network: NetSnapshot<Types, SnapshotData = ()>>,
    ) -> io::Result<Self> {
        if domain.filesystem || domain.canonical_volume() || !domain.valid_mode() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let store = LogStore::create_node(dir, domain.clone(), node)?;
        Self::start(
            domain.clone(),
            node,
            network,
            store,
            Machine::from_genesis(domain),
            true,
        )
        .await
    }
    pub async fn reopen(
        dir: &Path,
        domain: Domain,
        node: u64,
        network: impl RaftNetworkFactory<Types, Network: NetSnapshot<Types, SnapshotData = ()>>,
    ) -> io::Result<Self> {
        if domain.filesystem || domain.canonical_volume() || !domain.valid_mode() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let store = LogStore::reopen_node(dir, &domain, node)?;
        Self::start(
            domain.clone(),
            node,
            network,
            store,
            Machine::from_genesis(domain),
            false,
        )
        .await
    }
    /// Open a named canonical member. The caller holds Pool custody across
    /// both opens; `open_member(true)` must only inspect the member.
    #[allow(clippy::too_many_arguments)]
    pub async fn open_canonical(
        dir: &Path,
        domain: Domain,
        node: u64,
        network: impl transport::CanonicalNetwork,
        open_member: impl FnMut(bool) -> io::Result<tidefs_pool_runtime::PoolRuntime>,
        path: String,
        create: bool,
        replacement_server: Option<&crate::write_rpc::Server>,
    ) -> io::Result<Self> {
        if !domain.canonical_volume() || !(1..=block_learner::LEARNER).contains(&node) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let roster = network.roster_for(&domain, node)?;
        let mode = if create {
            canonical::OpenMode::Create
        } else {
            canonical::OpenMode::Reopen
        };
        let (canonical, mut store) =
            canonical::Canonical::open(open_member, path, &domain, dir, node, roster, mode)?;
        let mut applied = Machine::new(domain.clone(), Some(volume::Volume::canonical(canonical)));
        replay_canonical(&mut store, &mut applied).await?;
        let replacement_service = replacement_server.and_then(|server| server.replacement_service());
        applied.check_learner_consensus(node, network.learner_identity(), network.learner_consensus_reissued(),
            network.promoted_consensus_original_pin())?;
        if node == block_learner::LEARNER {
            applied.check_candidate_service(replacement_service)?;
        }
        let membership = applied.clone();
        let voting = applied.clone();
        network.observe_learners(
            Arc::new(move |candidate| membership.learner_phase(candidate)),
            Arc::new(move || voting.candidate_can_lead()),
        )?;
        let genesis_seal = network.genesis_seal();
        let mut v = Self::start(domain, node, network, store, applied, create).await?;
        v.genesis_seal = genesis_seal;
        v.replacement_service = replacement_service.cloned();
        Ok(v)
    }
    /// Rebuild the member from its verified seed or resume replay after a cut.
    /// Use only the original surviving journal of this stopped slot, not a
    /// backup. This takes local custody and cannot start Raft or mutate the log.
    pub async fn rebuild_canonical_member(
        dir: &Path,
        enrolled: BlockMemberRebuild,
        open_member: impl FnMut(bool) -> io::Result<tidefs_pool_runtime::PoolRuntime>,
        path: String,
        expected_journal: [u8; 32],
    ) -> io::Result<u64> {
        let (canonical, mut store) = canonical::Canonical::open(
            open_member,
            path,
            &enrolled.domain,
            dir,
            enrolled.slot,
            enrolled.seal,
            canonical::OpenMode::Rebuild(expected_journal),
        )?;
        let mut applied = Machine::new(enrolled.domain, Some(volume::Volume::canonical(canonical)));
        replay_canonical(&mut store, &mut applied).await?;
        store.committed_id()?.map(|id| id.index).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    /// Local enrollment ID to retain separately for member rebuild. This
    /// identifies a journal; it does not attest its freshness or quorum.
    pub fn volume_journal_id(&self) -> Option<[u8; 32]> {
        self.volume_journal_id
    }

    /// Reopen an enrolled filesystem voter and replay before starting Raft.
    pub async fn open_filesystem(
        dir: &Path,
        domain: Domain,
        node: u64,
        network: transport::VoterNet,
        member_path: &Path,
        member_id: [u8; 16],
        bootstrap: bool,
    ) -> io::Result<Self> {
        network.check_filesystem(&domain, node)?;
        let member = tidefs_local_member::MemberIdentity {
            pool: domain.pool,
            member: member_id,
        };
        let (mut store, mut applied) =
            recover_filesystem(dir, &domain, node, member_path, member, bootstrap)?;
        replay_canonical(&mut store, &mut applied).await?;
        let origin = if store.has_entries()? {
            None
        } else {
            Some(applied.filesystem_seat()?)
        };
        let net = bootstrap.then(|| network.clone());
        let mut v = Self::start(domain, node, network, store, applied, bootstrap).await?;
        v.filesystem_origin = origin;
        v.filesystem_bootstrap = net;
        Ok(v)
    }
    async fn start(
        domain: Domain,
        node: u64,
        network: impl RaftNetworkFactory<Types, Network: NetSnapshot<Types, SnapshotData = ()>>,
        store: LogStore,
        applied: Machine,
        fresh: bool,
    ) -> io::Result<Self> {
        // Keep the existing per-seat election and heartbeat settings.
        let (heartbeat_interval, election_timeout_min) = match (domain.filesystem, node) {
            (true, 2) => (138, 660),
            (true, 3) => (150, 500),
            _ => ([100, 120, 140, 140][node as usize - 1], 420),
        };
        let config = Config {
            // Also the deadline for a TLS AppendEntries and durable sync.
            heartbeat_interval,
            enable_elect: node != block_learner::LEARNER || applied.candidate_can_lead(),
            enable_pre_vote: Some(true),
            enable_leader_restore: Some(false),
            election_timeout_min,
            election_timeout_max: 720,
            max_payload_entries: crate::MAX_BATCH as u64,
            // This log retains every prefix; no snapshot is available to send.
            replication_lag_threshold: u64::MAX,
            snapshot_policy: SnapshotPolicy::Never,
            ..Config::default()
        }
        .validate()
        .map_err(io::Error::other)?;
        let roster = store.roster()?;
        let volume_journal_id = store.volume_journal_id()?;
        let core = Raft::new(node, Arc::new(config), network, store, applied.clone())
            .await
            .map_err(io::Error::other)?;
        Ok(Self {
            node,
            fresh,
            domain,
            roster,
            genesis_seal: None,
            volume_journal_id,
            core,
            applied,
            read_checks: Arc::new(ReadChecks::new()),
            witness_io: Arc::new(Semaphore::new(WITNESS_IO_SLOTS as usize)),
            filesystem_edit: Arc::new(Mutex::new(())),
            filesystem_bootstrap: None,
            filesystem_origin: None,
            block_replacement: Arc::new(Mutex::new(())),
            replacement_service: None,
        })
    }
    pub(crate) fn initial_filesystem_seat(&self) -> io::Result<FilesystemSeat> {
        let metrics = self.metrics();
        self.filesystem_origin
            .filter(|_| metrics.last_log_index.is_none() && metrics.vote.leader_id.term == 0)
            .ok_or_else(|| io::ErrorKind::PermissionDenied.into())
    }

    /// Genesis once, from node 1 under operator custody. This is not a recovery path.
    pub async fn bootstrap(&self) -> io::Result<()> {
        if !self.fresh || self.node != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if let Some(net) = &self.filesystem_bootstrap {
            let a = self.initial_filesystem_seat()?;
            let (b, c) = tokio::try_join!(net.filesystem_seat(2), net.filesystem_seat(3))?;
            if a.journal == b.journal || a.journal == c.journal || b.journal == c.journal {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let nodes = std::collections::BTreeMap::from([
                (1, LogNode::Filesystem(a)),
                (2, LogNode::Filesystem(b)),
                (3, LogNode::Filesystem(c)),
            ]);
            return self.core.initialize(Membership::new(vec![BTreeSet::from([1, 2, 3])], nodes).map_err(io::Error::other)?).await.map_err(io::Error::other);
        }
        self.core
            .initialize(Membership::new_with_defaults(vec![BTreeSet::from([1, 2, 3])], []))
            .await
            .map_err(io::Error::other)
    }
    pub fn inspect<T>(&self, f: impl FnOnce(&Reservations) -> T) -> T {
        self.applied.inspect(f)
    }
    pub fn metrics(&self) -> RaftMetrics<Types> {
        self.core.metrics().borrow_watched().clone()
    }
    pub async fn barrier(&self) -> io::Result<()> {
        self.run_read_check(ReadCheck::Control).await
    }

    pub(crate) async fn admit_block_learner(
        &self, seal: [u8; 32], candidate: BlockLearner,
    ) -> io::Result<Option<Nz>> {
        if !self.domain.canonical_volume() || self.roster != Some(seal) || self.node == block_learner::LEARNER {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.barrier().await?;
        if self.applied.learner_admission().is_none() {
            // AddNodes never overwrites an existing node. A returned response
            // means only membership was applied, not that the learner caught up.
            self.core.add_learner(block_learner::LEARNER, LogNode::Learner(candidate.clone()), false)
                .await.map_err(io::Error::other)?;
        }
        let (id, admitted) = self.applied.learner_admission().ok_or(io::ErrorKind::WouldBlock)?;
        Ok((admitted == candidate).then(|| Nz::new(id.index).expect("learner was not in genesis")))
    }

    pub(crate) async fn confirm_block_learner(
        &self, seal: [u8; 32], hold: Nz, net: &transport::VoterNet,
    ) -> io::Result<Option<LearnerFrontier>> {
        if !self.domain.canonical_volume() || self.roster != Some(seal) || self.node == block_learner::LEARNER {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.barrier().await?;
        let Some((candidate, expected)) = self.learner_frontier(hold) else { return Ok(None) };
        if net.probe_learner(candidate.clone(), expected).await?.0 != expected {
            return Ok(None);
        }
        // The probe is neither a quorum vote nor a lock on the hold. Confirm
        // that the applied frontier and the exact hold did not change during it.
        self.barrier().await?;
        Ok((self.learner_frontier(hold) == Some((candidate, expected))).then_some(expected))
    }

    pub(crate) fn learner_frontier(&self, hold: Nz) -> Option<(BlockLearner, LearnerFrontier)> {
        self.applied.learner_frontier(hold)
    }

    pub(crate) fn admitted_block_candidate(&self) -> Option<BlockLearner> {
        self.applied.learner_admission().map(|(_, c)| c)
    }

    pub(crate) fn published_replacement(&self) -> Option<(Nz, Replacement)> {
        self.applied.published_replacement()
    }

    pub(crate) async fn replace_block_voter(
        &self, seal: [u8; 32], intent: Replacement, net: &transport::VoterNet,
        roster: &crate::BlockRoster, roots: Arc<tokio_rustls::rustls::RootCertStore>,
    ) -> io::Result<Option<Nz>> {
        if !self.domain.canonical_volume() || self.node == block_learner::LEARNER
            || self.roster != Some(seal)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let _one = self.block_replacement.try_lock().map_err(|_| io::ErrorKind::WouldBlock)?;
        let (phase, saved) = self.applied.replacement();
        if let Some((index, old)) = saved {
            if old != intent { return Ok(None); }
            // Durable historical receipt. This does not claim a current quorum.
            if matches!(phase, BlockVoting::Successor(_)) { return Ok(Some(index)); }
            self.barrier().await?;
        } else {
            self.barrier().await?;
            let candidate = self.admitted_block_candidate().ok_or(io::ErrorKind::PermissionDenied)?;
            if !intent.matches_candidate(&candidate) { return Ok(None); }
            if self.learner_frontier(intent.ready.hold) != Some((candidate.clone(), intent.ready)) {
                return Ok(None);
            }
            // Only a new intent needs current leaves and live proof of both
            // keys. Replay cannot change the pins, readiness or retiring slot.
            intent.verify_new_service(roster, roots.clone())?;
            let ((ready, leaf), ()) = tokio::try_join!(
                net.probe_learner(candidate.clone(), intent.ready), net.probe_replacement_service(&intent),
            )?;
            let verified = BlockLearner::verified(candidate.addr, candidate.name.clone(), &leaf, roster, roots)?;
            if candidate != verified || ready != intent.ready
                || crate::public_key_pin(&leaf)? == crate::public_key_pin(&intent.service().leaf)?
            {
                return Ok(None);
            }
            let response = self.core.client_write(Record {
                domain: self.domain.clone(), payload: intent.encode(),
            }).await.map_err(io::Error::other)?;
            if !matches!(response.data, Decision::MaintenanceHeld(_)) {
                return Ok(None);
            }
        }
        // The maintenance contract always requires an applied joint entry.
        // Do not let an intersecting-quorum optimization skip it.
        loop {
            let (phase, saved) = self.applied.replacement();
            if saved.as_ref().is_none_or(|(_, plan)| plan != &intent) {
                return Ok(None);
            }
            let next = match phase {
                BlockVoting::Original => BlockVoting::Joint(intent.seat),
                BlockVoting::Joint(seat) if seat == intent.seat => BlockVoting::Successor(seat),
                BlockVoting::Successor(seat) if seat == intent.seat => break,
                _ => return Err(io::ErrorKind::InvalidData.into()),
            };
            let candidate = self.admitted_block_candidate().ok_or(io::ErrorKind::InvalidData)?;
            let (phase_at_frontier, last_membership_log_id) = self.applied.voting_frontier();
            if phase_at_frontier != phase {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            self.core.append_membership(
                block_replacement::member_record(next, candidate),
                openraft::EntryPayload::Blank,
                [Precondition::LastMembershipLogId { last_membership_log_id }],
            ).await.map_err(io::Error::other)?;
        }
        Ok(self.published_replacement().and_then(|(index, saved)| (saved == intent).then_some(index)))
    }

    pub(crate) async fn volume_reservation_status(
        &self,
        roster: [u8; 32],
        writer: Option<&tidefs_delegation_rpc::authority::EnrolledHolder>,
    ) -> io::Result<crate::write_rpc::VolumeReservations> {
        if !self.domain.canonical_volume() || self.block_genesis_seal() != Some(roster) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.barrier().await?;
        self.applied.volume_reservation_status(writer)
    }

    pub(crate) async fn retire_block_holder(
        &self, holder: &tidefs_delegation_rpc::authority::EnrolledHolder, roster: [u8; 32],
    ) -> io::Result<Decision> {
        if !self.domain.canonical_volume() || self.block_genesis_seal() != Some(roster) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.barrier().await?;
        if let Some(first) = self.inspect(|t| t.retirement_receipt(holder)) {
            return Ok(Decision::HolderRetired(first));
        }
        let cmd = self.inspect(|t| t.retire_holder(holder))
            .map_err(|_| io::ErrorKind::PermissionDenied)?;
        Ok(self.propose(&cmd).await?.1)
    }

    pub(crate) async fn volume_maintenance(
        &self,
        roster: [u8; 32],
        op: crate::write_rpc::MaintenanceOp,
    ) -> io::Result<crate::write_rpc::MaintenanceReply> {
        use crate::write_rpc::{MaintenanceOp, MaintenanceReply};
        if !self.domain.canonical_volume() || self.block_genesis_seal() != Some(roster) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.barrier().await?;
        let cmd = match op {
            MaintenanceOp::Status => {
                return self.applied.volume_maintenance_status();
            }
            MaintenanceOp::Enter(revision) => self.inspect(|t| t.hold_volume(revision)),
            MaintenanceOp::Resume(hold) => self.inspect(|t| t.resume_volume(hold)),
        };
        Ok(match self.propose(&cmd).await?.1 {
            Decision::MaintenanceHeld(index) => MaintenanceReply::Held(index),
            Decision::MaintenanceResumed(index) => MaintenanceReply::Resumed(index),
            Decision::Busy => MaintenanceReply::Busy,
            Decision::Stale => MaintenanceReply::Stale,
            _ => return Err(io::ErrorKind::InvalidData.into()),
        })
    }

    async fn data_barrier(&self) -> io::Result<()> {
        self.run_read_check(ReadCheck::Data).await
    }

    async fn run_read_check(&self, check: ReadCheck) -> io::Result<()> {
        use openraft::errors::{LinearizableReadError, RaftError};
        let admission = match check {
            ReadCheck::Control => &self.read_checks.control,
            ReadCheck::Data | ReadCheck::FilesystemEdit => &self.read_checks.data,
        };
        let _credit = admission
            .try_acquire()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let deadline = Instant::now() + READ_CHECK_LIMIT;
        let canonical = self.domain.canonical_volume();
        let (max_rechecks, paced) = match check {
            ReadCheck::FilesystemEdit => (Some(3), true),
            _ if canonical => (None, true),
            _ => (Some(1), false),
        };
        timeout_at(deadline, async {
            // Before an edit we can still recheck without replaying a write.
            // Bound those checks so replication retains most of the route.
            let mut flight = self.read_checks.in_flight.lock().await;
            let mut rechecks = 0;
            loop {
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let result = self.core.ensure_linearizable(ReadPolicy::ReadIndex).await;
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                match result {
                    Ok(_) => return Ok(()),
                    Err(RaftError::APIError(LinearizableReadError::QuorumNotEnough(e))) => {
                        if max_rechecks.is_some_and(|maximum| rechecks >= maximum) {
                            return Err(io::Error::new(io::ErrorKind::WouldBlock, e));
                        }
                        rechecks += 1;
                        if paced {
                            // No usable quorum. Keep admission but leave
                            // space for other checks, including recall.
                            drop(flight);
                            tokio::time::sleep(READ_RECHECK_PAUSE).await;
                            flight = self.read_checks.in_flight.lock().await;
                        }
                    }
                    Err(e) => return Err(io::Error::other(e)),
                }
            }
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
    /// Take a linearizable lookup before dispatch; a delayed result is still
    /// only the exact old grant/recall, never a new right or proof of return.
    pub async fn callback(
        &self,
        scope: tidefs_delegation_rpc::Scope,
        serial: std::num::NonZeroU64,
    ) -> io::Result<tidefs_delegation_rpc::control::Delivery> {
        self.barrier().await?;
        self.inspect(|t| t.callback(scope, serial))
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }
    /// Only a committed and applied entry yields a decision. A transport/IO
    /// error or timeout is an unknown outcome, never an authorization.
    pub async fn propose(&self, cmd: &ReservationCommand) -> io::Result<(u64, Decision)> {
        if !cmd.belongs_to(self.domain.pool, self.domain.dataset)
            || (cmd.requires_block() && !self.domain.canonical_volume())
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let r = self
            .core
            .client_write(self.domain.record(cmd))
            .await
            .map_err(io::Error::other)?;
        Ok((r.log_id.index, r.data))
    }
    /// Submit the same immutable request on retry. Only a committed response
    /// is evidence for resolving the holder pin. A lost response is unknown.
    pub async fn write(&self, request: &WriteRequest) -> io::Result<WriteReply> {
        if !self.domain.canonical_volume()
            || volume::Entry::decode(&self.domain, &request.payload).is_none()
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let r = self
            .core
            .client_write(Record {
                domain: self.domain.clone(),
                payload: request.payload.clone(),
            })
            .await
            .map_err(io::Error::other)?;
        let Decision::Write(outcome) = r.data else {
            return Err(io::Error::other("missing write decision"));
        };
        Ok(WriteReply {
            digest: *blake3::hash(&request.payload).as_bytes(),
            outcome,
        })
    }
    pub(crate) async fn filesystem_read<T>(
        &self,
        scope: tidefs_delegation_rpc::Scope,
        grant: Nz,
        leaf: &[u8],
        root: [u8; 32],
        read: impl FnOnce(
            &tidefs_local_member::FilesystemVoterMember,
        ) -> Result<T, tidefs_local_member::Error>,
    ) -> Result<T, (&'static str, io::Error)> {
        self.data_barrier().await.map_err(|error| ("quorum", error))?;
        self.applied
            .filesystem_read(scope, grant, leaf, root, read)
            .map_err(|error| ("local view", error))
    }

    pub(crate) async fn edit_filesystem(
        &self,
        request: filesystem_apply::EditRequest<'_>,
    ) -> io::Result<tidefs_delegation_rpc::authority::WriteOutcome> {
        use filesystem_apply::EditAdmission;
        // Keep local admission and apply in order, even when two writes
        // leave the same logical root or the caller drops the RPC.
        let admission = Arc::clone(&self.filesystem_edit).lock_owned().await;
        // Applies to historical receipts too. A former leader must not
        // choose an outcome from its stale projection.
        self.run_read_check(ReadCheck::FilesystemEdit).await?;
        let payload = match self.applied.admit_filesystem_edit(request)? {
            EditAdmission::Prior(outcome) => return Ok(outcome),
            EditAdmission::Propose(payload) => payload,
        };
        let core = self.core.clone();
        let record = Record {
            domain: self.domain.clone(),
            payload,
        };
        let reply = tokio::spawn(async move {
            let _admission = admission;
            core.client_write(record).await
        })
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?;
        if let Decision::Write(outcome) = reply.data {
            Ok(outcome)
        } else {
            Err(io::Error::other("missing filesystem edit outcome"))
        }
    }
    pub(crate) fn write_receipt(
        &self,
        s: tidefs_delegation_rpc::Scope,
        grant: Nz,
        op: Nz,
        leaf: &[u8],
        digest: [u8; 32],
    ) -> io::Result<Option<WriteReply>> {
        self.applied.write_receipt(s, grant, op, leaf, digest)
    }
    pub(crate) async fn peer_write(
        &self,
        req: &WriteRequest,
        leaf: &[u8],
    ) -> io::Result<WriteReply> {
        if let Some(reply) = self.applied.ingress(req, leaf)? {
            return Ok(reply);
        }
        self.write(req).await
    }
    /// Snapshot two compatible open readers after the authority barrier. The
    /// RDMA peers independently recheck and pin their actual holder gates.
    pub async fn read_pair(
        &self,
        source: tidefs_delegation_rpc::GrantOffer,
        sink: tidefs_delegation_rpc::GrantOffer,
    ) -> io::Result<tidefs_delegation_rpc::authority::ReadPair> {
        self.barrier().await?;
        self.inspect(|t| t.read_pair(source, sink))
            .ok_or_else(|| io::ErrorKind::PermissionDenied.into())
    }
    pub(crate) async fn read_writer(
        &self,
        scope: tidefs_delegation_rpc::Scope,
        grant: std::num::NonZeroU64,
        leaf: &[u8],
        root: [u8; 32],
        at: u64,
        len: usize,
    ) -> Result<Vec<u8>, (&'static str, io::Error)> {
        self.data_barrier().await.map_err(|e| ("quorum", e))?;
        self.applied.read_writer(scope, grant, leaf, root, at, len)
    }
    pub(crate) async fn canonical_block_for(
        &self,
        offer: tidefs_delegation_rpc::GrantOffer,
        at: u64,
        leaf: tokio_rustls::rustls::pki_types::CertificateDer<'static>,
    ) -> io::Result<[u8; tidefs_delegation_rpc::VOLUME_BLOCK_BYTES]> {
        // Wait within the holder service's existing deadline, before spending
        // the fresh quorum check. Only bounded work reaches the I/O executor.
        let credit = Arc::clone(&self.witness_io)
            .acquire_owned()
            .await
            .map_err(|_| io::ErrorKind::NotConnected)?;
        self.data_barrier().await?;
        let applied = self.applied.clone();
        tokio::task::spawn_blocking(move || {
            // Socket cancellation doesn't stop a member read. Own the slot
            // until the operation (including its locked fallback) returns.
            let _credit = credit;
            applied.canonical_block_for(offer, at, leaf.as_ref())
        })
        .await
        .map_err(io::Error::other)?
    }
    /// A local projection, not an authority check. The RDMA source first
    /// obtains the exact live pair and block witness from a current majority.
    /// Read the row, applied root and bytes together under the same Pool owner.
    #[cfg(all(target_os = "linux", feature = "delegated-frame-source"))]
    pub(crate) fn stage_canonical_block(
        &self,
        domain: &Domain,
        offer: tidefs_delegation_rpc::GrantOffer,
        at: u64,
        leaf: &[u8],
    ) -> io::Result<[u8; tidefs_delegation_rpc::VOLUME_BLOCK_BYTES]> {
        if &self.domain != domain {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.applied.canonical_block_for(offer, at, leaf)
    }
    /// A mediated read: no unmanaged caller may observe a writer's current
    /// state or ignore its pending operation. Take the pin before the barrier so
    /// a writer cannot slip in between consensus validation and observation.
    pub async fn read_volume(
        &self,
        h: &tidefs_delegation_rpc::Holder,
        grant: std::num::NonZeroU64,
        at: u64,
        dst: &mut [u8],
    ) -> io::Result<[u8; 32]> {
        // Unlike a failed barrier, a locally invalid operand is not a use of
        // the grant. In particular it must leave an unused writer attachable.
        if !self.domain.contains_scope(h.principal().0) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if !self.domain.canonical_volume() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        if !self.domain.io_range(at, dst.len()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let pin = h
            .begin(grant, tidefs_delegation_rpc::Access::Read)
            .map_err(|e| io::Error::other(format!("holder read: {e:?}")))?;
        let mut held = LocalRead(Some(pin));
        self.data_barrier().await?;
        let pin = held.0.as_ref().unwrap();
        let out = self
            .applied
            .read(pin, grant, at, dst.len())
            .and_then(|(root, b)| {
                pin.publish_committed(root, &b, dst)
                    .map_err(|e| io::Error::other(format!("read publication: {e:?}")))?;
                Ok(root)
            });
        held.0
            .take()
            .unwrap()
            .complete()
            .map_err(|_| io::Error::other("holder gate"))?;
        out
    }
    pub(crate) fn matches(&self, id: u64, domain: &Domain) -> bool {
        self.node == id && &self.domain == domain
    }
    pub(crate) fn matches_peer_transport(
        &self,
        id: u64,
        domain: &Domain,
        roster: Option<[u8; 32]>,
    ) -> bool {
        self.matches(id, domain) && self.roster == roster
    }
    pub(crate) fn block_genesis_seal(&self) -> Option<[u8; 32]> {
        if self.node == block_learner::LEARNER {
            // The wire seal and slot-local journal seal are distinct.
            self.genesis_seal
        } else {
            self.roster
        }
    }

    pub(crate) fn candidate_consensus(&self) -> Option<(BlockLearner, transport::LearnerPhase)> {
        self.applied.candidate_consensus()
    }

    pub(crate) fn holds_service(&self) -> bool {
        self.applied.holds_service(self.node)
    }

    fn peer(&self, id: u64, vote: Vote) -> io::Result<()> {
        if id == self.node || vote.leader_id.voted_for != id
            || !(1..=block_learner::LEARNER).contains(&id)
            || (id == block_learner::LEARNER && !self.applied.admits_candidate_sender())
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
    fn admit_election(&self, from: u64, msg: &VoteRequest<Types>) -> io::Result<()> {
        if self.applied.retired_voter(self.node) || self.applied.retired_voter(from)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.peer(from, msg.vote)?;
        if self.domain.canonical_volume() {
            let metrics = self.metrics();
            let effective = metrics.membership_config.membership();
            if (self.node == block_learner::LEARNER || from == block_learner::LEARNER)
                && !self.applied.admits_replacement_election(self.node, &metrics.membership_config,
                    msg.last_log_id, self.replacement_service.as_ref())
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            // A pristine original replica may receive the authenticated
            // genesis election before it receives the first log entry.
            if metrics.membership_config.log_id().is_some()
                && !effective.voter_ids().any(|id| id == from)
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        } else if from == block_learner::LEARNER {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
    /// `from` is authenticated by the transport, never copied from the body.
    pub async fn vote(&self, from: u64, msg: VoteRequest<Types>) -> io::Result<VoteResponse<Types>> {
        self.admit_election(from, &msg)?;
        self.core.vote(msg).await.map_err(io::Error::other)
    }
    /// A pre-vote asks about eligibility and does not change the durable vote.
    pub async fn pre_vote(&self, from: u64, msg: VoteRequest<Types>) -> io::Result<VoteResponse<Types>> {
        self.admit_election(from, &msg)?;
        self.core.pre_vote(msg).await.map_err(io::Error::other)
    }
    pub async fn append(
        &self,
        from: u64,
        msg: AppendEntriesRequest<Types>,
    ) -> io::Result<AppendResult<Types>> {
        self.peer(from, msg.vote)?;
        for entry in &msg.entries {
            if !self.domain.valid_entry(entry) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if let (Some(local), openraft::EntryPayload::Membership(m)) =
                (self.filesystem_origin, &entry.payload)
            {
                if m.get_node(&self.node) != Some(&LogNode::Filesystem(local)) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
        }
        // A filesystem has fixed seats. Do not take the member publication
        // lock for a block retirement check, even on a data append.
        if !self.domain.filesystem && self.applied.retired_voter(from) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let floor = match (
            self.domain.filesystem,
            msg.entries.last(),
            msg.leader_commit,
        ) {
            (true, Some(last), Some(commit)) => {
                let through = last.log_id.index.min(commit.index);
                through.checked_sub(MAX_BATCH as u64)
            }
            _ => None,
        };
        let reply = self
            .core
            .append_entries(msg)
            .await
            .map_err(io::Error::other)?;
        // Bound follower lag without waiting for entries that need this
        // reply to commit. Let Raft reconcile conflicts and advance commit
        // first. The transport deadline can abandon the wait, not the log.
        if let (Some(index), Ok(_)) = (floor, &reply) {
            self.core
                .wait(None)
                .applied_index_at_least(Some(index), "filesystem follower apply floor")
                .await
                .map_err(io::Error::other)?;
        }
        Ok(reply)
    }
    pub fn enable_replacement_election(&self) -> io::Result<()> {
        if self.node == block_learner::LEARNER
            && self.applied.check_candidate_service(self.replacement_service.as_ref())?
        {
            self.core.runtime_config().elect(true);
        }
        Ok(())
    }

    pub async fn stop(&self) -> io::Result<()> {
        let result = self.core.shutdown().await.map_err(io::Error::other);
        // A closed semaphore means a previous stop already owned all slots.
        // Keep the drain guard held while closing so nothing enters afterward.
        if let Ok(_drained) = self.witness_io.acquire_many(WITNESS_IO_SLOTS).await {
            self.witness_io.close();
        }
        result
    }
}

fn recover_filesystem(
    dir: &Path,
    domain: &Domain,
    node: u64,
    member_path: &Path,
    member: tidefs_local_member::MemberIdentity,
    bootstrap: bool,
) -> io::Result<(LogStore, Machine)> {
    let (store, binding) = filesystem_enrollment::open_journal(member, dir, domain, node)?;
    if bootstrap && (node != 1 || !store.pristine()?) {
        return Err(io::Error::other(
            "filesystem bootstrap requires a pristine enrolled slot 1",
        ));
    }
    let mut verified_prefix = None;
    let reader =
        tidefs_local_member::FilesystemVoterMember::open(member_path, member, binding, |count| {
            let projected = store.project_filesystem_prefix(domain, count)?;
            let cursor = projected.filesystem_cursor();
            verified_prefix = Some(projected);
            Ok(cursor)
        })
        .map_err(io::Error::other)?;
    let applied = verified_prefix.ok_or(io::ErrorKind::InvalidData)?;
    applied.bind_filesystem(reader);
    Ok((store, applied))
}

async fn replay_canonical(store: &mut LogStore, applied: &mut Machine) -> io::Result<()> {
    let (last, _) = applied.applied_state().await.map_err(io::Error::other)?;
    let committed = store.read_committed().await.map_err(io::Error::other)?;
    if last.is_some_and(|last| {
        committed.is_none_or(|end| {
            last.index > end.index || (last.index == end.index && last != end)
        })
    }) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let end = committed.map_or(0, |id| id.index + 1);
    let first = last.map_or(0, |id| id.index + 1);
    let deferred = applied.defer_tight_suffix(end - first)?;
    let mut start = first;
    while start < end {
        let entries = replay_batch(store, start, end).await?;
        start += entries.len() as u64;
        for entry in entries {
            applied.project(entry)?;
        }
    }
    if let Some((mut member, prefix_charge)) = deferred {
        let frames = applied.suffix_charge(prefix_charge)?;
        if frames != 0 {
            member.check_edit_space(frames).map_err(io::Error::other)?;
            start = first;
            while start < end {
                let entries = replay_batch(store, start, end).await?;
                applied.publish_suffix_batch(&mut member, &entries)?;
                start += entries.len() as u64;
            }
        }
        applied.bind_filesystem(member);
    }
    applied.after_replay()
}

async fn replay_batch(store: &mut LogStore, start: u64, end: u64) -> io::Result<Vec<E>> {
    let stop = end.min(start.saturating_add(crate::MAX_BATCH as u64));
    let entries = store
        .try_get_log_entries(start..stop)
        .await
        .map_err(io::Error::other)?;
    if entries.len() as u64 != stop - start {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(entries)
}

#[cfg(test)]
#[path = "voter_filesystem_test.rs"]
mod filesystem_tests;
