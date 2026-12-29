// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Drain one finite list of admitted buffers before taking the selector.
//! No second list, collection delay, or speculative close. The final
//! prepare pass still validates the live closure and all intent obligations.
use super::*;
use tidefs_local_object_store::pool::{FileBodyWait, PendingHostBody, transactions::{EditTurn, FileAssembly}};
use tidefs_pool_runtime::{FileVersion, PayloadSeal};

type Reply<T> = std::result::Result<T, Errno>;

enum Target {
    File(InodeId, bool),
    Namespace(Option<InodeId>),
    Rename(Arc<tidefs_vfs_engine::LocalRename>),
    Metadata(Arc<HostedMetadata>),
}

impl Target {
    fn needs_root(&self, owner: &PoolDatasetOwner) -> Result<bool> {
        Ok(match *self {
            Self::File(inode, datasync) => {
                // An evicted clean record is still a valid open handle.
                // Leave authoritative lookup and errors to the sync itself.
                if !owner.inode_id_is_allocated(inode) { return Ok(false); }
                owner.has_buffered_file_state(inode) || if datasync {
                    owner.filesystem.state.dirty_content.contains(&inode)
                } else { owner.inode_has_pending_sync_work(inode) }
            }
            Self::Namespace(Some(inode)) => owner.directory_has_pending_sync_work(
                owner.resolve_open_directory_sync(inode)?),
            Self::Namespace(None) | Self::Rename(_) | Self::Metadata(_) => true,
        })
    }

    /// Both initial dispatch and resumed drains hold a live publication
    /// turn and the selected dataset. Do not release and reacquire the owner
    /// between checking the dependency set and applying the operation.
    fn select(&self, carrier: &SharedPoolDatasetOwner, mut owner: PoolOwnerTurn<'_>,
        turn: CheckpointTurn, mut drain: Option<&mut FileDrain>) -> Reply<HostedStep<Selection>>
    {
        carrier.host_io().filter(|host| turn.belongs_to(host)).ok_or(Errno::EIO)?;
        let step = match *self {
            Self::Rename(ref edit) => carrier.select_rename(&mut owner, edit, &turn, drain.as_deref_mut())?,
            Self::Metadata(ref edit) => carrier.select_metadata(&mut owner, edit, &turn, drain.as_deref_mut())?,
            Self::File(inode, datasync) => carrier.select_file_sync(owner, inode, datasync, &turn, drain.as_deref_mut())?,
            Self::Namespace(directory) => carrier.select_namespace_sync(&mut owner, directory, &turn, drain.as_deref_mut())?,
        };
        Ok(match step {
            HostedStep::Complete => HostedStep::Complete,
            HostedStep::Busy => HostedStep::Busy,
            HostedStep::Pending(flight) => {
                let group = flight.cut.schedule.current_commit_group().0;
                let selection = Selection { owner: carrier.clone(), flight: Some(flight), _turn: turn };
                if let Some(drain) = drain {
                    // After issue exactly this flight owns completion or
                    // fencing. Even a failed handoff drops it through revoke.
                    if !drain.handoff(carrier.dataset, FileDrainHandoff::Publishing(group)) {
                        return Err(Errno::EIO);
                    }
                }
                HostedStep::Pending(selection)
            }
        })
    }
}

#[must_use = "a sync must retain both member and publication custody"]
pub struct HostedSync(Progress);

enum Progress {
    Drain(Box<Drain>),
    Selecting(Selection),
    Terminal,
}

pub(crate) struct Drain {
    // Settle or fence the provider before opening successor admission.
    pending: Option<Body>,
    awaiting_group_port: Option<(FileBodyWait, PreparedGroup)>,
    owner: SharedPoolDatasetOwner,
    target: Target,
    stamp: DrainStamp,
    waiters: SyncGate,
    files: tidefs_pool_runtime::FileDrain,
    next: usize,
}

#[derive(PartialEq, Eq)]
pub(crate) struct DrainStamp {
    dataset: [u8; 16],
    predecessor: Option<DatasetRootRef>,
    group: u64,
    generation: u64,
    intent: Option<([u8; 32], [u8; 32])>,
    intent_entries: usize,
}

impl DrainStamp {
    pub(crate) fn current(owner: &PoolDatasetOwner) -> Self {
        let fs = &owner.filesystem;
        let dataset = fs.mounted_dataset_id;
        Self {
            dataset, predecessor: owner.store.dataset_root(DatasetId::from_bytes(dataset)),
            group: fs.commit_group.current_commit_group().0, generation: fs.state.generation,
            intent: owner.store.pool().raw_primary_store().filesystem_intent_authority(dataset),
            intent_entries: fs.intent_log.len(),
        }
    }

    pub(crate) fn matches(&self, owner: &PoolDatasetOwner, files: &tidefs_pool_runtime::FileDrain) -> bool {
        let mut live = Self::current(owner);
        if live.generation != files.generation(self.generation) { return false; }
        live.generation = self.generation;
        self == &live
    }
}

impl PoolDatasetOwner {
    pub(crate) fn file_version(&self, id: InodeId) -> Option<FileVersion> {
        let fs = &self.filesystem;
        let live = fs.state.inodes.get(&id)?;
        Some(FileVersion { inode: id.get(), birth: live.generation.get(), version: live.data_version,
            base: fs.buffered_write_base_records.get(&id).map_or(live.data_version, |base| base.data_version) })
    }
}

impl Drain {
    pub(crate) fn matches_head(&self, owner: &PoolDatasetOwner, inode: InodeId) -> bool {
        self.stamp.matches(owner, &self.files) && self.matches_row(owner, inode)
    }

    fn matches_row(&self, owner: &PoolDatasetOwner, inode: InodeId) -> bool {
        let Some(file) = owner.file_version(inode) else { return false; };
        owner.filesystem.buffered_space.get(&inode).is_some_and(|row| {
            self.files.matches_row(&owner.store, file, &row.claim)
        })
    }

    pub(crate) fn body_turn(&self) -> (&DrainStamp, &tidefs_pool_runtime::FileDrain) {
        (&self.stamp, &self.files)
    }

    pub(crate) fn bind_body(&self, owner: &mut PoolOwnerTurn<'_>, inode: InodeId) -> Reply<()> {
        if !self.matches_head(owner, inode) { return Err(Errno::EIO); }
        self.bind_ticket(owner)
    }

    pub(super) fn bind_selection(&self, owner: &mut PoolOwnerTurn<'_>) -> Reply<()> {
        self.validate(owner)?;
        self.bind_ticket(owner)
    }

    fn bind_ticket(&self, owner: &mut PoolOwnerTurn<'_>) -> Reply<()> {
        let ticket = self.files.ticket(&owner.store, owner.filesystem.mounted_dataset_id).ok_or(Errno::EIO)?;
        owner.file_drain_ticket = Some(crate::FileDrainAccess::Materialize(ticket));
        Ok(())
    }

    fn validate(&self, owner: &PoolDatasetOwner) -> Reply<()> {
        let fs = &owner.filesystem;
        if !self.stamp.matches(owner, &self.files)
            || !owner.buffered_keys_match()
            || !self.files.covers(&owner.store, self.stamp.dataset, fs.buffered_space.len(), |id| {
                let inode = InodeId::new(id);
                Some((owner.file_version(inode)?, fs.buffered_space.get(&inode).map(|row| &row.claim)))
            })
        { return Err(Errno::EIO); }
        Ok(())
    }
}

enum Body {
    One(Box<HostedClose>),
    Group(Box<Group>),
}

struct PreparedGroup {
    group: SmallFileGroup,
    assembly: FileAssembly,
}

struct Group {
    // Drop provider custody before the grant, including on unwind.
    body: PendingHostBody,
    group: SmallFileGroup,
    bindings: SmallFileBindings,
    pins: Vec<(PayloadSeal, DetachedFileImage)>,
    assembly: tidefs_local_object_store::pool::transactions::FileAssembly,
}

/// Keep the same semantic cut while waiting for an independent install.
/// The sampled progress permits another *quote*, never another issue of
/// a posted root or a wider cut.
#[derive(Default)]
pub(crate) struct ProjectionRetry {
    cut: Option<ProjectionCut>,
    prior: Option<([u8; 16], InodeId)>,
    declined: Option<ProjectionProgress>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ProjectionCut {
    inode: InodeId,
    version: u64,
    generation: u64,
    group: u64,
    selected: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ProjectionProgress {
    buffered: usize,
    reclaim_bytes: usize,
    barrier: (usize, u64),
    member_write: (usize, u64),
}

pub struct FileRequirement {
    datasync: bool,
    projection: ProjectionRetry,
    carrier_prepared: bool,
}

#[derive(Clone, Copy)]
pub enum FileBoundary {
    BeforeClose(InodeId),
    Materialized,
    Guarded,
}

impl FileRequirement {
    pub fn new(datasync: bool) -> Self { Self { datasync, projection: ProjectionRetry::default(), carrier_prepared: false } }
    pub fn datasync(&self) -> bool { self.datasync }
    pub fn may_propose(&self) -> bool { !self.datasync }

    /// Before placing a local file individually, offer the complete
    /// dependency set. Refusal owns no provider work and creates no wait.
    /// A caller already projecting around an install keeps that exact cut.
    pub fn offer(&self, carrier: &SharedPoolDatasetOwner, inode: InodeId) -> Reply<Option<HostedSync>> {
        if self.carrier_prepared || self.projection.cut.is_some() { return Ok(None); }
        let host = carrier.host_io().filter(|h| !h.lost()).ok_or(Errno::EIO)?;
        let mut owner = match carrier.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(None),
            Err(errno) => return Err(errno),
        };
        let fs = &owner.filesystem;
        if !FileDrain::fits_group(fs.write_buffers.len()) || !fs.write_buffers.contains_key(&inode)
            || carrier.dependencies.materializing(carrier.dataset) || host.transactions().quiescing()
        { return Ok(None); }
        let Some(turn) = host.transactions().try_guarded_edit() else { return Ok(None); };
        if !turn.current(host) { return Err(Errno::EIO); }
        owner.ensure_mounted_fence("offer complete file group").map_err(|error| map_errno(&error))?;
        if !owner.store.pool().host_file_prefix_layout_supported() || !owner.isolatable_file_group()
            || !fs.complete_overwrites(inode) { return Ok(None); }
        let mut ids = [InodeId::new(0); FileDrain::WIDTH];
        let ids = &mut ids[..fs.write_buffers.len()];
        for (slot, &id) in ids.iter_mut().zip(fs.write_buffers.keys()) { *slot = id; }
        if owner.group_width(ids, Group::BYTES) != ids.len() { return Ok(None); }
        let version = owner.file_version(inode).ok_or(Errno::EIO)?;
        let target = Target::File(inode, self.datasync);
        let Some(mut drain) = carrier.capture_drain(&owner, target, self.may_propose(), Some(version))?
            else { return Ok(None); };
        // The ticket now protects all versions. A physical post needs
        // its own turn, never the temporary reservation used above.
        drop(turn);
        if host.transactions().quiescing() { return Ok(None); }
        match drain.post_group(&mut owner, host, ids, true)? {
            HostedStep::Pending(()) => Ok(Some(HostedSync(Progress::Drain(Box::new(drain))))),
            HostedStep::Busy | HostedStep::Complete => Ok(None),
        }
    }

    /// Only the ordinary turn may enter the carrier's writeback hook. A
    /// hook that already completed the barrier returns false. Never run
    /// it on a declined proposal, or after any member transfer.
    pub fn post(&mut self, owner: &SharedPoolDatasetOwner, inode: InodeId,
        state: FileBoundary, independent: bool, prepare: impl FnOnce() -> Reply<bool>,
    ) -> Reply<HostedStep<HostedSync>> {
        let host = owner.host_io().ok_or(Errno::EIO)?;
        if host.lost() { return Err(Errno::EIO); }
        let transactions = host.transactions();
        let prior = match state {
            FileBoundary::BeforeClose(held) => Some(held),
            FileBoundary::Materialized | FileBoundary::Guarded => {
                if let Some(turn) = transactions.try_guarded_edit() {
                    if !self.carrier_prepared {
                        match owner.try_borrow_checked() {
                            Ok(guard) => guard.owner.ensure_mounted_fence("prepare mounted file requirement")
                                .map_err(|error| map_errno(&error))?,
                            Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
                            Err(errno) => return Err(errno),
                        }
                        if owner.dependencies.materializing(owner.dataset) { return Ok(HostedStep::Busy); }
                        if !prepare()? { return Ok(HostedStep::Complete); }
                        self.carrier_prepared = true;
                    }
                    return owner.begin_sync(Target::File(inode, self.datasync), turn,
                        independent && matches!(state, FileBoundary::Materialized) && self.may_propose());
                }
                if host.lost() { return Err(Errno::EIO); }
                if matches!(state, FileBoundary::Guarded) || !transactions.installing()
                    || transactions.checkpoint_active() { return Ok(HostedStep::Busy); }
                None
            }
        };
        if independent && self.may_propose() && !self.carrier_prepared {
            if let Some(step) = owner.post_before_install(inode, prior, &mut self.projection)? { return Ok(step); }
        }
        Ok(HostedStep::Busy)
    }
}

impl SharedPoolDatasetOwner {
    pub(crate) fn post_before_install(&self, inode: InodeId, held: Option<InodeId>, retry: &mut ProjectionRetry)
        -> Reply<Option<HostedStep<HostedSync>>>
    {
        let host = self.host_io().ok_or(Errno::EIO)?;
        let owner = match self.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(Some(HostedStep::Busy)),
            Err(errno) => return Err(errno),
        };
        if host.lost() || owner.mutation_requires_reopen() { return Err(Errno::EIO); }
        let fs = &owner.filesystem;
        let cut = ProjectionCut {
            inode, version: owner.inode(inode).map_err(|error| map_errno(&error))?.data_version,
            generation: fs.state.generation, group: fs.commit_group.current_commit_group().0,
            selected: owner.store.generation(),
        };
        if *retry.cut.get_or_insert(cut) != cut { return Ok(None); }
        if self.dependencies.materializing(self.dataset) { return Ok(Some(HostedStep::Busy)); }
        if owner.store.pool().host_selector_busy() { return Ok(Some(HostedStep::Busy)); }
        if owner.has_buffered_file_state(inode) || !owner.inode_has_pending_sync_work(inode) || !owner.is_state_dirty()
            || held.is_none() && !owner.isolated_file_checkpoint()
        { return Ok(None); }
        let Some((dataset, installing, key)) = owner.preparing_file.as_ref() else { return Ok(None); };
        if (*dataset == self.dataset).then_some(*installing) != held
            || held.is_some_and(|id| !fs.write_buffers.contains_key(&id))
        { return Ok(None); }
        let prior = (*dataset, *installing);
        if *retry.prior.get_or_insert(prior) != prior { return Ok(None); }
        let mut barrier = (0, 0);
        let mut member_write = (0, 0);
        for (lane, capacity, busy, terminal) in host.activity() {
            match lane {
                "barrier" if busy == capacity => return Ok(Some(HostedStep::Busy)),
                "barrier" => barrier = (busy, terminal),
                "write" => member_write = (busy, terminal),
                _ => (),
            }
        }
        let progress = ProjectionProgress {
            buffered: fs.write_buffers.len(),
            reclaim_bytes: fs.reclaim_queue.lock().unwrap().encoded_len(), barrier, member_write,
        };
        if retry.declined == Some(progress) { return Ok(None); }
        let Some(turn) = owner.store.pool().try_host_checkpoint(host, Some(key))
            else { return Ok(Some(HostedStep::Busy)); };
        let flight = self.try_ready_file(owner, &turn, inode)?;
        if flight.is_none() { retry.declined = Some(progress); }
        Ok(flight.map(|flight| self.posted_sync(flight, turn)))
    }

    fn try_ready_file(&self, owner: PoolOwnerTurn<'_>, turn: &CheckpointTurn,
        inode: InodeId) -> Reply<Option<Box<Flight>>>
    {
        let post = self.scoped_file_change_locked(owner, Some(inode), false, false,
            |owner| owner.post_ready(turn, Obligation::File(inode)));
        match post {
            Ok(Some(flight)) => Ok(Some(flight)),
            Err(FileSystemError::DirtyAdmissionDeferred) => Ok(None),
            Err(error) => Err(map_errno(&error)),
            Ok(None) => Err(Errno::EIO),
        }
    }

    fn posted_sync(&self, flight: Box<Flight>, turn: CheckpointTurn) -> HostedStep<HostedSync> {
        HostedStep::Pending(HostedSync(Progress::Selecting(Selection {
            owner: self.clone(), flight: Some(flight), _turn: turn,
        })))
    }

    pub fn post_rename(&self, edit: Arc<tidefs_vfs_engine::LocalRename>, guard: EditTurn)
        -> Reply<HostedStep<HostedSync>>
    {
        self.begin_sync(Target::Rename(edit), guard, false)
    }

    pub fn post_metadata(&self, edit: Arc<HostedMetadata>, guard: EditTurn)
        -> Reply<HostedStep<HostedSync>>
    {
        self.begin_sync(Target::Metadata(edit), guard, false)
    }

    pub fn post_namespace_sync(&self, directory: Option<InodeId>, guard: EditTurn)
        -> Reply<HostedStep<HostedSync>>
    {
        self.begin_sync(Target::Namespace(directory), guard, false)
    }

    fn begin_sync(&self, target: Target, guard: EditTurn, projected: bool) -> Reply<HostedStep<HostedSync>> {
        let host = self.host_io().filter(|host| guard.current(host)).ok_or(Errno::EIO)?;
        let mut owner = match self.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
            Err(errno) => return Err(errno),
        };
        if host.lost() || owner.mutation_requires_reopen() { return Err(Errno::EIO); }
        if self.dependencies.materializing(self.dataset) { return Ok(HostedStep::Busy); }
        // Only a publication requirement creates a drain. In particular a
        // new name does not first seal every open handle on the mount.
        if let Target::Metadata(edit) = &target {
            match self.admit_metadata(&mut owner, edit, host)? {
                MetadataAdmission::Private => return Ok(HostedStep::Complete),
                MetadataAdmission::Retry => return Ok(HostedStep::Busy),
                MetadataAdmission::Publish => (),
            }
        }
        if !owner.filesystem.write_buffers.is_empty() && owner.store.pool().host_file_prefix_layout_supported()
            && owner.allows_detached_file_encoding()
            && target.needs_root(&owner).map_err(|error| map_errno(&error))?
        {
            // The close can have joined without its peer ever posting a
            // WRITE. Decide by versions, not by whether that peer is running.
            let turn;
            if let (true, Target::File(inode, false)) = (projected, &target) {
                if !owner.has_buffered_file_state(*inode) && owner.inode_has_pending_sync_work(*inode) {
                    turn = guard.into_checkpoint(host).ok_or(Errno::EIO)?;
                    if let Some(flight) = self.try_ready_file(owner, &turn, *inode)? {
                        return Ok(self.posted_sync(flight, turn));
                    }
                    // The projection has been restored in full. There is
                    // still no post. Capture the ordinary live dependencies
                    // under this same, continuously held admission fence.
                    owner = match self.try_borrow_checked() {
                        Ok(guard) => guard.owner,
                        Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
                        Err(errno) => return Err(errno),
                    };
                    if host.lost() || owner.mutation_requires_reopen() { return Err(Errno::EIO); }
                }
            }
            let Some(drain) = self.capture_drain(&owner, target, projected, None)?
                else { return Ok(HostedStep::Busy); };
            // Return drops the guard (or declined projection's turn).
            // The drain never owns it across a physical installation.
            return Ok(HostedStep::Pending(HostedSync(Progress::Drain(Box::new(drain)))));
        }
        let turn = guard.into_checkpoint(host).ok_or(Errno::EIO)?;
        Ok(match target.select(self, owner, turn, None)? {
            HostedStep::Pending(work) => HostedStep::Pending(HostedSync(Progress::Selecting(work))),
            HostedStep::Busy => HostedStep::Busy,
            HostedStep::Complete => HostedStep::Complete,
        })
    }

    fn capture_drain(&self, owner: &PoolDatasetOwner, target: Target, projected: bool,
        offer: Option<FileVersion>,
    ) -> Reply<Option<Drain>> {
        let fs = &owner.filesystem;
        if !owner.buffered_keys_match() { return Err(Errno::EIO); }
        let stamp = DrainStamp::current(owner);
        // Only disjoint overwrites of previously clean files can enter
        // a successor. Every other dependency remains in the frozen cut.
        let admit = matches!(&target, Target::File(_, false)) && projected
            && owner.isolatable_file_group() && fs.forced_group.is_none()
            && !fs.dirty_set.catalog_dirty && fs.dirty_set.dirty_dirs.is_empty()
            && !cfg!(feature = "policy-observation");
        let tail = admit.then_some(stamp.generation);
        let rows = fs.buffered_space.iter().map(|(id, row)| Some((owner.file_version(*id)?, &row.claim)));
        let files = match offer {
            Some(version) => owner.store.offer_file_group(self.dataset, tail, version, rows),
            None => owner.store.begin_file_drain(self.dataset, tail, rows),
        }.map_err(|error| map_errno(&error.into()))?;
        Ok(files.map(|files| Drain { owner: self.clone(), target, files, stamp, waiters: fs.sync_gate.clone(),
            next: 0, pending: None, awaiting_group_port: None }))
    }
}

impl HostedSync {
    pub fn readiness(&self) -> Option<BorrowedFd<'_>> {
        match &self.0 {
            Progress::Terminal => None,
            Progress::Selecting(work) => Some(work.readiness()),
            Progress::Drain(drain) => match drain.pending.as_ref()? {
                Body::One(close) => close.readiness(),
                Body::Group(work) => work.body.completion_readiness(),
            },
        }
    }

    #[cfg(all(test, not(feature = "data-policy"), not(feature = "policy-observation")))]
    pub(crate) fn pending_body_is_grouped(&self) -> Option<bool> {
        let Progress::Drain(drain) = &self.0 else { return None; };
        Some(matches!(drain.pending.as_ref()?, Body::Group(_)))
    }

    #[cfg(all(test, not(feature = "data-policy"), not(feature = "policy-observation")))]
    pub(crate) fn group_awaits_execution_port(&self) -> bool {
        matches!(&self.0, Progress::Drain(drain) if drain.awaiting_group_port.is_some())
    }

    /// Only this stage has a sealed, fully priced dependency closure.
    pub fn selecting(&self) -> bool { matches!(&self.0, Progress::Selecting(_)) }

    pub fn collect(&mut self) -> Reply<HostedStep> {
        let step = self.advance();
        if matches!(step, Ok(HostedStep::Complete) | Err(_)) {
            // Neither a spent completion nor its descriptor is reusable.
            // Drop any live custody before returning a terminal error.
            self.0 = Progress::Terminal;
        }
        step
    }

    fn advance(&mut self) -> Reply<HostedStep> {
        let drain = match &mut self.0 {
            Progress::Drain(drain) => drain,
            Progress::Selecting(work) => return work.collect(),
            Progress::Terminal => return Err(Errno::EIO),
        };
        let host = drain.owner.host_io().ok_or(Errno::EIO)?.clone();
        if host.lost() { return Err(Errno::EIO); }
        match drain.advance()? {
            HostedStep::Pending(()) => return Ok(HostedStep::Pending(())),
            HostedStep::Busy => return Ok(HostedStep::Busy),
            HostedStep::Complete => {}
        }
        let Some(turn) = host.transactions().try_checkpoint() else {
            return if host.lost() { Err(Errno::EIO) } else { Ok(HostedStep::Busy) };
        };
        let mut owner = match drain.owner.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
            Err(errno) => return Err(errno),
        };
        drain.bind_selection(&mut owner)?;
        match drain.target.select(&drain.owner, owner, turn, Some(&mut drain.files))? {
            HostedStep::Pending(work) => {
                self.0 = Progress::Selecting(work);
                Ok(HostedStep::Pending(()))
            }
            HostedStep::Busy => Ok(HostedStep::Busy),
            HostedStep::Complete => Ok(HostedStep::Complete),
        }
    }
}

// A terminal may return the port without the owner. Its exact bytes,
// receipts and all debits remain with the posted body until ordered join.
pub(crate) fn ready_for_join(body: &mut PendingHostBody, files: Option<&tidefs_pool_runtime::FileDrain>) -> Reply<bool> {
    if body.install_readiness().is_some() {
        let terminal = body.reap_install();
        if !matches!(terminal, Ok(false)) {
            if let Some(files) = files { files.place(None); }
        }
        if !terminal.map_err(|error| map_errno(&error.into()))? { return Ok(false); }
    }
    Ok(true)
}

impl Drain {
    fn advance(&mut self) -> Reply<HostedStep> {
        if let Some(work) = &mut self.pending {
            let (count, joined) = match work {
                Body::One(close) => match self.owner.collect_drain_body(close, &self.stamp, &self.files) {
                    Ok(HostedClosePoll::Ready(_)) => (1, true),
                    Ok(HostedClosePoll::Pending) => return Ok(HostedStep::Pending(())),
                    // Only the guarded path may consume a remaining covered
                    // row. A replacement must fail the final membership check.
                    Ok(HostedClosePoll::Retry | HostedClosePoll::Unsupported) => (1, false),
                    Ok(HostedClosePoll::Busy) => return Ok(HostedStep::Busy),
                    Err(errno) => return Err(errno),
                },
                Body::Group(group) => {
                    if !ready_for_join(&mut group.body, Some(&self.files))? { return Ok(HostedStep::Pending(())); }
                    if group.body.waiting_on_selector() { return Ok(HostedStep::Busy); }
                    let mut owner = match self.owner.try_borrow_checked() {
                        Ok(guard) => guard.owner,
                        Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
                        Err(errno) => return Err(errno),
                    };
                    if !self.stamp.matches(&owner, &self.files) { return Err(Errno::EIO); }
                    let ticket = self.files.ticket(&owner.store, self.stamp.dataset).ok_or(Errno::EIO)?;
                    owner.owner.file_drain_ticket = Some(crate::FileDrainAccess::Materialize(ticket));
                    let returned = owner.store.collect_hosted_placements(&mut group.body);
                    // A prefix keeps its own port until this terminal.
                    // A disjoint install may already have returned it.
                    if !matches!(&returned, Ok(None)) { self.files.place(None); }
                    let receipts = match returned {
                        Ok(Some(receipts)) => receipts,
                        Ok(None) if group.body.completion_readiness().is_none() => return Ok(HostedStep::Busy),
                        Ok(None) => return Ok(HostedStep::Pending(())),
                        Err(error) => {
                            if owner.store.publication_requires_reopen() {
                                owner.arm_mutation_reopen_fence();
                            } else {
                                self.pending.take();
                            }
                            return Err(map_errno(&error.into()));
                        }
                    };
                    let Some(Body::Group(group)) = self.pending.take() else { unreachable!() };
                    let count = group.pins.len();
                    self.owner.scoped_file_change_locked(owner, None, false, false, |owner| {
                        if let Err(error) = group.join(owner, receipts) {
                            // The member already spent this placement. A failed
                            // binding cannot start another write on its debit.
                            owner.abandon_hosted_checkpoint();
                            return Err(error);
                        }
                        Ok(())
                    }).map_err(|error| map_errno(&error))?;
                    (count, true)
                }
            };
            self.pending = None;
            if joined {
                self.files.record_join(self.stamp.group, self.next, count);
            }
            self.next += count;
        }
        let (batch, count) = self.files.batch(self.next);
        if count == 0 { return Ok(HostedStep::Complete); }
        let inode = InodeId::new(batch[0]);
        let carrier = self.owner.clone();
        let host = carrier.host_io().ok_or(Errno::EIO)?;
        if host.lost() { return Err(Errno::EIO); }
        if host.transactions().exclusive_active() || host.transactions().installing() || host.transactions().refill_requested() { return Ok(HostedStep::Busy); }
        if let Some((wait, _)) = &self.awaiting_group_port {
            if !wait.ready(host).map_err(|_| Errno::EIO)? { return Ok(HostedStep::Busy); }
        }
        if count >= 2 {
            let ids = batch.map(InodeId::new);
            let mut owner = match carrier.try_borrow_checked() {
                Ok(guard) => guard.owner,
                Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
                Err(errno) => return Err(errno),
            };
            match self.post_group(&mut owner, host, &ids[..count], false)? {
                HostedStep::Complete => (),
                posted => return Ok(posted),
            }
        }
        match self.owner.post_file_body(inode, Some(self)) {
            Ok(HostedClosePost::Posted(close)) => self.pending = Some(Body::One(close)),
            Ok(HostedClosePost::WaitForPublication | HostedClosePost::Busy) => return Ok(HostedStep::Busy),
            Ok(HostedClosePost::Unsupported) => self.next += 1,
            Ok(HostedClosePost::Clean) => return Err(Errno::EIO),
            Err(errno) => return Err(errno),
        }
        Ok(HostedStep::Pending(()))
    }

    /// Complete means no placement; only an already mandatory drain can
    /// park a prepared prefix on a port. A posted body never changes path.
    fn post_group(&mut self, owner: &mut PoolOwnerTurn<'_>, host: &tidefs_local_object_store::host_io::HostIo,
        ids: &[InodeId], whole: bool,
    ) -> Reply<HostedStep> {
        if !self.stamp.matches(owner, &self.files) { return Err(Errno::EIO); }
        self.bind_ticket(owner)?;
        let prepared = if let Some((_, prepared)) = self.awaiting_group_port.take() {
            // A mandatory drain may have parked the graph waiting for a
            // port. Recheck both old placements before spending any credit.
            if !owner.group_current(&prepared.group) { return Ok(HostedStep::Complete); }
            prepared
        } else {
            let Some(work) = Group::prepare(owner, host, self, ids, whole).map_err(|error| map_errno(&error))?
                else { return Ok(HostedStep::Complete); };
            work
        };
        match Group::post(owner, host, self, &prepared) {
            Ok(Some((body, bindings, pins))) => {
                let PreparedGroup { group, assembly } = prepared;
                self.files.place(Some(&body));
                self.pending = Some(Body::Group(Box::new(Group { body, group, bindings, pins, assembly })));
                Ok(HostedStep::Pending(()))
            }
            Ok(None) | Err(FileSystemError::Store(StoreError::ImmutableKeyOccupied { .. })) => Ok(HostedStep::Complete),
            Err(FileSystemError::Store(error)) => {
                let Some(wait) = FileBodyWait::from_error(&error) else { return Err(map_errno(&error.into())); };
                if !whole { self.awaiting_group_port = Some((wait, prepared)); }
                Ok(HostedStep::Busy)
            }
            Err(error) => Err(map_errno(&error)),
        }
    }
}

impl Drop for Drain {
    fn drop(&mut self) {
        // Never release admission or transfer debt while a member effect
        // is unknown and still owns the original body.
        self.files.place(None);
        let pending = self.pending.take();
        if matches!(&pending, Some(Body::Group(_))) {
            self.owner.dependencies.fence();
            self.waiters.fence();
        }
        drop(pending);
    }
}

impl Group {
    const BYTES: usize = 448 << 10;

    fn prepare(owner: &mut PoolDatasetOwner, host: &tidefs_local_object_store::host_io::HostIo,
        drain: &Drain, inodes: &[InodeId], whole: bool) -> Result<Option<PreparedGroup>>
    {
        // Bound both member-plan bytes and the number of simultaneous seal
        // tickets. The Pool prices actual frames (including zero files).
        if owner.store.pool().config().devices.len() != 1 { return Ok(None); }
        let Some(assembly) = host.transactions().reserve_file_assembly() else { return Ok(None); };
        let available = inodes.iter().take_while(|id| {
            drain.matches_row(owner, **id)
        }).count();
        if available < 2 || whole && available != inodes.len() { return Ok(None); }
        let inodes = &inodes[..available];
        let Some(group) = owner.prepare_small_file_group(inodes, Self::BYTES)? else { return Ok(None); };
        if whole && group.files.len() != inodes.len() { return Ok(None); }
        Ok(Some(PreparedGroup { group, assembly }))
    }

    fn post(owner: &mut PoolDatasetOwner, host: &tidefs_local_object_store::host_io::HostIo,
        drain: &Drain, prepared: &PreparedGroup,
    ) -> Result<Option<(PendingHostBody, SmallFileBindings, Vec<(PayloadSeal, DetachedFileImage)>)>> {
        let mut credits = [0; FileDrain::WIDTH];
        let mut pins = Vec::with_capacity(prepared.group.files.len());
        for (index, file) in prepared.group.files.iter().enumerate() {
            let inode = file.record.inode_id;
            if !drain.matches_row(owner, inode) || owner.detached_file_image_size(inode).is_none() { return Ok(None); }
            let Some(claim) = owner.filesystem.buffered_space.get_mut(&inode) else { return Ok(None); };
            let Some(grant) = claim.claim.pin_file(&owner.store)? else { return Ok(None); };
            let Some(paid) = grant.file_prefix_credit(&claim.claim) else { return Ok(None); };
            credits[index] = paid;
            pins.push((grant, owner.pin_detached_file_extents(inode, None, None)));
        }
        let scope = owner.object_keyspace();
        let Some((body, bindings)) = SmallFileBindings::post(owner.store.pool_mut(), host, scope,
            &prepared.group.files, &credits[..pins.len()])? else { return Ok(None); };
        Ok(Some((body, bindings, pins)))
    }

    fn join(self, owner: &mut PoolDatasetOwner, receipts: Vec<tidefs_local_object_store::pool::PlacementReceipt>) -> Result<()> {
        let Self { body, group, bindings, pins, assembly: _assembly } = self;
        drop(body);
        let current = owner.group_current(&group) && pins.iter().all(|(seal, image)| {
            let inode = image.record.inode_id;
            owner.filesystem.buffered_space.get(&inode).is_some_and(|claim| seal.covers(&claim.claim))
                && owner.detached_file_image_is_current(inode, image)
        });
        drop(pins);
        if !current {
            // Never install a subset or steal the latest writer's debit.
            // A complete image never inherits an old leaf.
            for receipt in receipts { owner.nominate_retired_graph([Some(receipt.object_key), None, None]); }
            return Err(FileSystemError::CorruptState { reason: "drained group lost its exact buffered versions" });
        }
        owner.ensure_mutation_allowed("join immutable file group")?;
        let outcomes = bindings.resolve_graph(owner.object_keyspace(), &group.files, receipts)?;
        let joined = owner.apply_small_file_group(group, outcomes)?;
        for _ in 0..joined { owner.mutation_needs_publication(); }
        Ok(())
    }
}
