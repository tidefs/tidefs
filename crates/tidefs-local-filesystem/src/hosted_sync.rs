// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One sealed metadata cut and one open dirty group. An outstanding member
//! write owns no live state guard. Only the original runtime may join it.
use super::*;
use crate::vfs_engine_impl::map_errno;
use std::os::fd::BorrowedFd;
use std::mem::{swap, take};
use tidefs_local_object_store::pool::transactions::CheckpointTurn;
use tidefs_pool_runtime::FilesystemCut;
use tidefs_types_vfs_core::Errno;

#[path = "hosted_drain.rs"]
mod drain;
#[path = "hosted_ready.rs"]
mod ready;
pub(super) use drain::{Drain, DrainStamp, ready_for_join};
#[cfg(test)]
pub(crate) use drain::ProjectionRetry;
pub use drain::{FileBoundary, FileRequirement, HostedSync};

#[derive(Debug)]
pub(super) struct Selecting {
    dataset: [u8; 16],
    // Capture only a posted pressure barrier, never a request, a parked
    // waiter, or a disjoint FSYNC that happens to own the same Host turn.
    forced: Option<u64>,
    inode: Option<InodeId>,
    // A group can include more than the inode named by FSYNC. No member
    // of that group can become a successor's independent base.
    frozen: BTreeSet<InodeId>,
    // Covered repeats can consume zero dirty growth. Account for each
    // successful admission separately from the retained byte grant.
    pub(super) admitted_writes: u64,
    // An access is immediately visible but belongs to neither the sealed
    // publisher nor the undo log of a speculative overwrite. Transfer its
    // dirty bit when the selector hands over the open group.
    accessed: BTreeSet<InodeId>,
    pub(super) admitting: bool,
}

// Move only the rollback and dirty indices. Inode records, overlays, extent
// allocator, admission counters and the selected recovery base stay live.
// A second permit for an inode still in the first group pays independently.
struct Epoch {
    schedule: CommitGroupStateMachine,
    inodes: BTreeSet<InodeId>,
    dirs: BTreeSet<InodeId>,
    content: BTreeSet<InodeId>,
    maps: BTreeSet<InodeId>,
    dirty: DirtySet,
    permits: BTreeMap<InodeId, LocalAdmissionPermit>,
    delta: Option<MutationDelta>,
    mutations: u64,
    recorded: bool,
}

impl Epoch {
    fn open(fs: &mut FilesystemDatasetEngine) -> Self {
        // The lower post has already funded the entire selecting closure.
        // The replacing() guard restored this placeholder on return; it is
        // not another outstanding publication. A lost post fences the Pool.
        drop(fs.staged_checkpoint.take());
        let group = &fs.commit_group;
        let next = CommitGroupStateMachine::with_starting_commit_group(
            group.config.clone(), group.current_commit_group.next(),
        );
        Self {
            schedule: std::mem::replace(&mut fs.commit_group, next),
            inodes: take(&mut fs.state.dirty_inodes), dirs: take(&mut fs.state.dirty_dirs),
            content: take(&mut fs.state.dirty_content), maps: take(&mut fs.state.dirty_extent_maps),
            dirty: take(&mut fs.dirty_set), permits: take(&mut fs.pending_permits),
            delta: fs.mutation_delta.take(),
            mutations: take(&mut fs.uncommitted_mutation_count),
            recorded: take(&mut fs.mutation_recorded_commit_group_write),
        }
    }

    fn exchange(&mut self, fs: &mut FilesystemDatasetEngine) {
        swap(&mut fs.commit_group, &mut self.schedule);
        swap(&mut fs.state.dirty_inodes, &mut self.inodes);
        swap(&mut fs.state.dirty_dirs, &mut self.dirs);
        swap(&mut fs.state.dirty_content, &mut self.content);
        swap(&mut fs.state.dirty_extent_maps, &mut self.maps);
        swap(&mut fs.dirty_set, &mut self.dirty);
        swap(&mut fs.pending_permits, &mut self.permits);
        swap(&mut fs.mutation_delta, &mut self.delta);
        swap(&mut fs.uncommitted_mutation_count, &mut self.mutations);
        swap(&mut fs.mutation_recorded_commit_group_write, &mut self.recorded);
    }
}

/// A short owner turn taken only for an already authorized native READ.
/// Dropping it before successful data completion has no timestamp effect.
/// Updating atime changes no content identity, so it must not evict other
/// open read views or involve an explicit setattr/ctime mutation.
pub struct HostedAccess<'a> {
    owner: PoolOwnerTurn<'a>,
    draining: bool,
    inode: InodeId,
    policy: tidefs_inode_attributes::timestamp::TimestampPolicy,
}

impl SharedPoolDatasetOwner {
    pub fn try_hosted_access(&self, inode: InodeId, policy: tidefs_inode_attributes::timestamp::TimestampPolicy)
        -> std::result::Result<HostedAccess<'_>, Errno>
    {
        let owner = self.try_borrow_checked()?.owner;
        owner.ensure_mounted_fence("deliver hosted file access").map_err(|error| map_errno(&error))?;
        if owner.filesystem.state.corrupted_inodes.contains(&inode) { return Err(Errno::EIO); }
        if let Some(cut) = &owner.selecting {
            if cut.dataset == self.dataset && !cut.accessed.contains(&inode)
                && cut.accessed.len() as u64 >= owner.filesystem.max_uncommitted_mutations.max(1)
            { return Err(Errno::EBUSY); }
        }
        Ok(HostedAccess { owner, inode, policy, draining: self.dependencies.materializing(self.dataset) })
    }
}

impl HostedAccess<'_> {
    /// A refusal by the ordinary automatic-timestamp policy is not a read
    /// error. In particular it must not consume a later forced relatime.
    pub fn finish(mut self) -> bool {
        use tidefs_inode_attributes::timestamp::{apply_timestamp_rules, TimestampUpdate};
        // Deliver data without changing the open group captured by the
        // drain. Keep any forced relatime hint armed for the successor.
        if self.draining { return false; }
        let inode = self.inode;
        // This touches no capacity counter, topology, or content view.
        let owner: &mut PoolDatasetOwner = &mut self.owner.owner;
        if owner.ensure_seal_authority("record hosted file access").is_err()
            || owner.filesystem.recovery_policy == RecoveryPolicy::ReadOnly
            || owner.check_write_admission(0).is_err()
        { return false; }
        let Some(record) = owner.filesystem.state.inodes.get(&inode) else { return false; };
        let mut posix = record.to_inode_attr().posix;
        if !apply_timestamp_rules(TimestampUpdate::Read, &mut posix, self.policy) { return false; }
        let dataset = owner.filesystem.mounted_dataset_id;
        if let Some(cut) = owner.selecting.as_mut().filter(|cut| cut.dataset == dataset) {
            cut.accessed.insert(inode);
            // A later first edit will capture the updated live row itself.
            // If one was captured earlier, retain just this newer field.
            if let Some(base) = owner.filesystem.mutation_delta.as_mut()
                .and_then(|delta| delta.old_inodes.get_mut(&inode))
            {
                base.posix_time.atime_ns = posix.atime_ns;
            }
        } else {
            owner.mark_inode_metadata_dirty(inode);
        }
        let fs = &mut *owner.filesystem;
        let updated = Arc::make_mut(&mut fs.state.inodes).get_mut(&inode).expect("resident read inode");
        updated.posix_time = crate::types::PosixTimeRecord::new(
            posix.atime_ns, posix.mtime_ns, posix.ctime_ns, posix.btime_ns,
        );
        updated.metadata_version = updated.metadata_version.max(fs.state.generation);
        fs.inode_cache.borrow_mut().invalidate(inode);
        true
    }
}

/// Only fresh regular creates and explicit, changing timestamps enter
/// this cut. The last field records eligibility for ordinary writeback,
/// not permission to skip any publication. The result cell binds one
/// newly assigned inode to this request. It is not a receipt.
pub enum HostedMetadata {
    Create(tidefs_vfs_engine::LocalCreate, std::sync::OnceLock<InodeId>, bool),
    Attributes(tidefs_vfs_engine::RenameParent, tidefs_vfs_engine::SetAttr, tidefs_vfs_engine::RequestCtx, bool),
}

impl HostedMetadata {
    fn stamp(&self) -> tidefs_vfs_engine::RenameParent {
        match self {
            Self::Create(plan, ..) => plan.parent,
            Self::Attributes(inode, ..) => *inode,
        }
    }

    pub fn affects(&self, ino: u64) -> bool {
        self.stamp().inode.get() == ino || matches!(self, Self::Create(plan, id, _)
            if plan.requested_parent.get() == ino || id.get().is_some_and(|id| id.get() == ino))
    }
}

enum Boundary {
    File { inode: InodeId, started: Instant, prior: Option<LocalFileSyncStart>, datasync: bool },
    Directory { inode: InodeId, started: Instant },
    Mount,
    Forced,
    Metadata(Option<Vec<InodeId>>),
    Rename,
}

impl Boundary {
    fn inode(&self) -> Option<InodeId> {
        match self {
            Self::File { inode, .. } | Self::Directory { inode, .. } => Some(*inode),
            Self::Mount | Self::Forced | Self::Rename | Self::Metadata(_) => None,
        }
    }

    fn finish(self, owner: &mut PoolDatasetOwner, sync: Option<tidefs_pool_runtime::PostedFilesystemSync<'_>>,
        post_only: bool) -> Result<()> {
        if let Self::Metadata(ancestors) = self {
            // Same post-commit quota update and no extra member sync,
            // just as for create_empty_regular_file and force_commit.
            owner.after_forced_commit();
            if let Some(ancestors) = ancestors {
                crate::vfs_engine_impl::VfsLocalFileSystem::charge_empty_regular_file(owner, &ancestors);
            }
            return Ok(());
        }
        if matches!(self, Self::Forced | Self::Rename) { owner.after_forced_commit(); }
        // Unlike explicit fsync and rename, this is the commit group's
        // own publication boundary. Do not manufacture a second sync.
        if matches!(self, Self::Forced) { return Ok(()); }
        // The orphan pair joined before the service turn. Any subsequent
        // reclaim publication needs a new member barrier, not its witness.
        if let Some(sync) = sync {
            if owner.store.try_finish_posted_filesystem_sync(sync)? {
                match self {
                    Self::File { inode, started, datasync: true, .. } => owner.ack_inode_datasync(inode, started),
                    Self::File { inode, started, .. } => return owner.record_inode_sync_result(inode, started, Ok(())),
                    Self::Directory { inode, started } => owner.ack_directory_sync(inode, started),
                    Self::Mount | Self::Forced | Self::Rename => (),
                    Self::Metadata(_) => unreachable!(),
                }
                return Ok(());
            }
        }
        if post_only {
            return Err(FileSystemError::CorruptState { reason: "lost prepared file barrier at acknowledgement" });
        }
        match self {
            Self::File { inode, started, datasync: true, .. } => owner.finish_inode_datasync(inode, started),
            Self::File { inode, started, prior, .. } => owner.finish_inode_sync(inode, started, prior),
            Self::Directory { inode, started } => owner.finish_directory_sync(inode, started),
            Self::Mount | Self::Forced | Self::Rename => owner.finish_mounted_sync(),
            Self::Metadata(_) => unreachable!(),
        }
    }

    fn file(&self) -> Option<InodeId> {
        if let Self::File { inode, .. } = self { Some(*inode) } else { None }
    }
}

struct Flight {
    job: Box<persistence::PostedState>,
    waiters: SyncGate,
    post_only: bool,
    cut: Epoch,
    attempt: MountedCommitAttempt,
    boundary: Boundary,
    pending: u64,
    reserved: u64,
}

/// Only an unacquired owner lock yields Busy. An error from the barrier
/// itself is a terminal result, even if a member happens to report EBUSY.
pub enum HostedStep<T = ()> {
    Busy,
    Pending(T),
    Complete,
}

#[must_use = "a lost checkpoint requires a fresh import"]
pub(super) struct Selection {
    owner: SharedPoolDatasetOwner,
    flight: Option<Box<Flight>>,
    // Last to drop, after any abandonment fence and provider custody.
    _turn: CheckpointTurn,
}

impl Selection {
    pub fn readiness(&self) -> BorrowedFd<'_> {
        self.flight.as_ref().expect("outstanding checkpoint").job.readiness()
    }

    pub fn collect(&mut self) -> std::result::Result<HostedStep, Errno> {
        let mut guard = match self.owner.try_borrow_checked() {
            Ok(guard) => guard,
            Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
            Err(errno) => {
                // No usable owner: revoke the exact flight without
                // waiting for an owner or selecting another attachment.
                Self::revoke(&self.owner.dependencies, &mut self.flight);
                return Err(errno);
            }
        };
        let owner: &mut PoolDatasetOwner = &mut guard.owner;
        let flight = self.flight.as_mut().ok_or(Errno::EIO)?;
        if !owner.selecting.as_ref().is_some_and(|cut| {
            cut.dataset == owner.filesystem.mounted_dataset_id && cut.dataset == self.owner.dataset
                && cut.inode == flight.boundary.inode() && !cut.admitting
                && cut.forced == matches!(&flight.boundary, Boundary::Forced).then_some(flight.cut.schedule.current_commit_group().0)
                && cut.forced.is_none_or(|group| owner.filesystem.forced_group == Some(group))
        }) {
            flight.job.abort(&mut owner.store);
            owner.abandon_hosted_checkpoint();
            self.flight.take();
            return Err(Errno::EIO);
        }
        let proposed = flight.cut.delta.as_ref().and_then(|d| d.rename_orphan);
        let result = flight.job.collect(owner, proposed);
        let publication = match result {
            Ok(None) => return Ok(HostedStep::Pending(())),
            Err(error) => {
                owner.abandon_hosted_checkpoint();
                self.flight.take();
                return Err(map_errno(&error));
            }
            Ok(Some(publication)) => publication,
        };
        let flight = self.flight.take().expect("selected checkpoint");
        let accessed = owner.selecting.take().expect("validated selecting cut").accessed;
        match owner.join_hosted_checkpoint(*flight, publication, accessed) {
            Ok(Some(file)) => guard.service_synced_file(Some(file)),
            Ok(None) => (),
            Err(error) => {
                // Every engine and volume shares the same selected physical
                // root. A post-selection failure cannot be dataset-local.
                owner.abandon_hosted_checkpoint();
                self.owner.open_file_reads.lock().unwrap().fill(None);
                return Err(map_errno(&error));
            }
        }
        Ok(HostedStep::Complete)
    }
}

impl Selection {
    fn revoke(dependencies: &tidefs_pool_runtime::FileDependencies, flight: &mut Option<Box<Flight>>) {
        if let Some(flight) = flight.take() {
            // Revoke the import and this flight's exact waiters without
            // borrowing whichever attachment happens to be selected.
            dependencies.fence();
            flight.waiters.fence();
            drop(flight);
        }
    }
}

impl Drop for Selection {
    fn drop(&mut self) { Self::revoke(&self.owner.dependencies, &mut self.flight); }
}

impl SharedPoolDatasetOwner {
    /// Materialization is over. A pressure or automatic commit has the
    /// same publication obligation as force_commit, but cannot undo the
    /// previously accepted dirty group just because a sibling is busy.
    pub(super) fn post_forced_commit(&self, demand: &mut tidefs_local_object_store::pool::transactions::FileAssembly, group: u64)
        -> std::result::Result<HostedStep<Selection>, Errno>
    {
        let mut guard = match self.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
            Err(errno) => return Err(errno),
        };
        let host = self.host_io().filter(|host| !host.lost()).ok_or(Errno::EIO)?;
        guard.ensure_mounted_fence("retry forced close").map_err(|error| map_errno(&error))?;
        if guard.filesystem.commit_group.last_commit_log.as_ref().is_some_and(|log| log.commit_group.0 >= group) {
            // Another waiter already paid this exact obligation. Do not
            // take another turn or let an unrelated install delay its reply.
            return Ok(HostedStep::Complete);
        }
        if guard.selecting.is_some() || self.dependencies.materializing(self.dataset) {
            return Ok(HostedStep::Busy);
        }
        if guard.filesystem.forced_group != Some(group) || guard.filesystem.commit_group.current_commit_group().0 != group {
            guard.arm_mutation_reopen_fence();
            return Err(Errno::EIO);
        }
        let Some(turn) = demand.await_forced_commit() else { return Ok(HostedStep::Busy); };
        if !turn.belongs_to(host) { return Err(Errno::EIO); }
        self.open_file_reads.lock().unwrap().fill(None);
        let flight = guard.post_forced_prefix(&turn, group).map_err(|error| map_errno(&error))?;
        Ok(match flight {
            Some(flight) => HostedStep::Pending(Selection { owner: self.clone(), flight: Some(flight), _turn: turn }),
            None => HostedStep::Complete,
        })
    }

    /// A clean or guarded barrier is Complete. Never post twice: a
    /// successful issue transfers both checkpoint custody and the final reply.
    fn select_file_sync(&self, inode: InodeId, datasync: bool, turn: CheckpointTurn, drain: Option<&Drain>)
        -> std::result::Result<HostedStep<Selection>, Errno>
    {
        self.host_io().filter(|host| turn.belongs_to(host)).ok_or(Errno::EIO)?;
        let mut owner = match self.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
            Err(errno) => return Err(errno),
        };
        if let Some(drain) = drain { drain.bind_selection(&mut owner)?; }
        else if self.dependencies.materializing(self.dataset) { return Ok(HostedStep::Busy); }
        let preserve = !owner.has_buffered_file_state(inode) && !owner.inode_has_pending_sync_work(inode);
        let flight = self.scoped_file_change_locked(owner, Some(inode), true, preserve, |owner| {
            if !datasync {
                if let Some(held) = drain.and_then(|cut| cut.ready_tail(owner)) {
                    match owner.post_ready_prefix(&turn, inode, Some(held)) {
                        Ok(Some(flight)) => return Ok(Some(flight)),
                        // No post; the predecessor and every younger
                        // permit have been restored. With the turn still
                        // held the finite validated union is now closed.
                        Err(FileSystemError::DirtyAdmissionDeferred) => (),
                        Err(error) => return Err(error),
                        Ok(None) => return Err(FileSystemError::CorruptState { reason: "empty ready prefix" }),
                    }
                }
            }
            let (started, prior) = if datasync {
                let Some(started) = owner.prepare_inode_datasync(inode, true)? else { return Ok(None); };
                (started, None)
            } else {
                let Some((started, prior)) = owner.prepare_inode_sync(inode)? else { return Ok(None); };
                // A quiet raw selector covers the whole coupled closure,
                // including a named filesystem's row. Keep the final
                // barrier when publication or its tail advances anything else.
                let prior = prior.or_else(|| owner.store.scoped_local_file_sync_start(owner.object_keyspace().dataset_id()));
                (started, prior)
            };
            let flight = owner.issue_local_barrier(FilesystemCut::live(&turn), Boundary::File { inode, started, prior, datasync })?;
            if let (None, Some(drain)) = (&flight, drain) { drain.observe_guarded_barrier(owner); }
            Ok(flight)
        }).map_err(|error| map_errno(&error))?;
        Ok(match flight {
            Some(flight) => HostedStep::Pending(Selection { owner: self.clone(), flight: Some(flight), _turn: turn }),
            None => HostedStep::Complete,
        })
    }

    /// Draining before the edit must not cause the request to run on a
    /// different inode or adopt a different permission decision. The last
    /// retryable point is taking the owner, before the edit is applied.
    fn select_metadata(&self, edit: &HostedMetadata, turn: CheckpointTurn, drain: Option<&Drain>)
        -> std::result::Result<HostedStep<Selection>, Errno>
    {
        use crate::vfs_engine_impl::VfsLocalFileSystem as Vfs;
        let host = self.host_io().filter(|host| turn.belongs_to(host)).ok_or(Errno::EIO)?;
        let mut guard = match self.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
            Err(errno) => return Err(errno),
        };
        if let Some(drain) = drain { drain.bind_selection(&mut guard)?; }
        else if self.dependencies.materializing(self.dataset) { return Ok(HostedStep::Busy); }
        let owner: &mut PoolDatasetOwner = &mut guard;
        owner.ensure_mutation_allowed("select mounted metadata").map_err(|error| map_errno(&error))?;
        if !turn.permits_follower() { return Err(Errno::EIO); }
        if owner.installing_member_batch() { return Ok(HostedStep::Busy); }
        // The drain can consume free space. Recheck the live mutation
        // watermark and target under the same guard that applies the edit.
        owner.check_write_admission(0).map_err(|e| map_errno(&FileSystemError::from(e)))?;
        let stamp = edit.stamp();
        if !owner.store.pool().has_single_raw_filesystem_intent_lane()
            || !owner.inode_id_is_allocated(stamp.inode)
        { return Err(Errno::ESTALE); }
        let current = owner.filesystem.state.inodes.get(&stamp.inode).ok_or(Errno::ESTALE)?;
        let current = owner.inode_attr(current);
        if stamp != tidefs_vfs_engine::RenameParent::from(&current) { return Err(Errno::ESTALE); }
        self.open_file_reads.lock().unwrap().fill(None);
        // Yield before even a provisional root purchase. The manager
        // needs a clean cut, and a funded empty name can still strand
        // its first write. Retry checks the original parent and price.
        if matches!(edit, HostedMetadata::Create(_, _, true))
            && owner.filesystem.staged_checkpoint.is_none() && owner.offer_create_pressure(host)
        {
            return Ok(HostedStep::Busy);
        }
        // A provisional first purchase stays local until a successful
        // mutation. Failure drops it without touching an earlier epoch.
        let funding = owner.metadata_schedule(edit, &current).map_err(|error| map_errno(&error))?;
        let (intent, ancestors) = match edit {
            HostedMetadata::Attributes(_, update, ..) => {
                if !Vfs::explicit_time_edit(&current, update) { return Err(Errno::ESTALE); }
                let Some(intent) = Vfs::stage_metadata_setattr(owner, stamp.inode, update)?
                    else { return Ok(HostedStep::Complete); };
                (intent, None)
            }
            HostedMetadata::Create(plan, created, _) => {
                if created.get().is_some() { return Err(Errno::ESTALE); }
                let (inode, ancestors, intent) = Vfs::stage_local_create(owner, plan)?;
                if created.set(inode).is_err() {
                    owner.abandon_hosted_checkpoint();
                    return Err(Errno::EIO);
                }
                (intent, Some(ancestors))
            }
        };
        // Refused means that no raw intent was issued. It is never by
        // itself a reason to answer. A different result is a protocol
        // change, not a way to acquire this schedule.
        if intent != IntentLogReplyState::Refused {
            owner.abandon_hosted_checkpoint();
            return Err(Errno::EIO);
        }
        if let MetadataSchedule::Group(first) = funding {
            if !owner.mutation_needs_publication() {
                if let Some(first) = first {
                    owner.filesystem.staged_checkpoint = Some(first);
                }
                if let Some(ancestors) = ancestors {
                    Vfs::charge_empty_regular_file(owner, &ancestors);
                }
                return Ok(HostedStep::Complete);
            }
            // A timer crossed during mutation. The first grant is still
            // private and must not compete with this very publication.
            drop(first);
        }
        let flight = owner.issue_local_barrier(FilesystemCut::live(&turn), Boundary::Metadata(ancestors)).map_err(|error| {
            // The edit is already applied. Losing exclusive custody now
            // cannot be treated as a pre-effect admission refusal.
            if matches!(error, FileSystemError::DirtyAdmissionDeferred) {
                owner.abandon_hosted_checkpoint();
                return Errno::EIO;
            }
            owner.filesystem.uncommitted_mutation_count = 0;
            if !owner.mutation_requires_reopen() && !error.keeps_live_state_on_error() {
                owner.rollback_mutation_delta();
            }
            map_errno(&error)
        })?;
        Ok(match flight {
            Some(flight) => HostedStep::Pending(Selection { owner: self.clone(), flight: Some(flight), _turn: turn }),
            None => HostedStep::Complete,
        })
    }

    /// One authoritative mutation and publication turn. Only acquiring
    /// the owner can return Busy; a started rename is never reapplied.
    fn select_rename(&self, edit: &tidefs_vfs_engine::LocalRename, turn: CheckpointTurn, drain: Option<&Drain>)
        -> std::result::Result<HostedStep<Selection>, Errno>
    {
        self.host_io().filter(|host| turn.belongs_to(host)).ok_or(Errno::EIO)?;
        let mut guard = match self.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
            Err(errno) => return Err(errno),
        };
        if let Some(drain) = drain { drain.bind_selection(&mut guard)?; }
        else if self.dependencies.materializing(self.dataset) { return Ok(HostedStep::Busy); }
        let owner: &mut PoolDatasetOwner = &mut guard;
        let flags = crate::vfs_engine_impl::rename_flags(edit.flags)?;
        self.open_file_reads.lock().unwrap().fill(None);
        let mut undo = None;
        owner.apply_rename(&edit.old_path, &edit.new_path, flags, edit.retain, Some(edit), Some(&mut undo))
            .map_err(|error| map_errno(&error))?;
        // As in force_commit_with_snapshot_admission, restore the original
        // namespace on a clean refusal only. An attempted selection is
        // resolved by the publisher or fenced; never replay a rename.
        owner.filesystem.uncommitted_mutation_count = 0;
        let flight = owner.issue_local_barrier(FilesystemCut::live(&turn), Boundary::Rename).map_err(|error| {
            if !owner.mutation_requires_reopen() && !error.keeps_live_state_on_error() {
                if let Some(undo) = undo {
                    if undo.restore(&mut owner.filesystem, edit).is_none() {
                        owner.arm_mutation_reopen_fence();
                        return Errno::EIO;
                    }
                } else if edit.target.is_none_or(|row| row.inode_id != edit.source.inode_id) {
                    owner.rollback_mutation_delta();
                }
            }
            map_errno(&error)
        })?;
        if let (None, Some(drain)) = (&flight, drain) { drain.observe_guarded_barrier(owner); }
        Ok(match flight {
            Some(flight) => HostedStep::Pending(Selection { owner: self.clone(), flight: Some(flight), _turn: turn }),
            None => HostedStep::Complete,
        })
    }

    /// VFS has already validated the real directory handle, or the mount
    /// when no directory is supplied. No invented inode or file handle.
    fn select_namespace_sync(&self, directory: Option<InodeId>, turn: CheckpointTurn, drain: Option<&Drain>)
        -> std::result::Result<HostedStep<Selection>, Errno>
    {
        self.host_io().filter(|host| turn.belongs_to(host)).ok_or(Errno::EIO)?;
        let mut guard = match self.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
            Err(errno) => return Err(errno),
        };
        if let Some(drain) = drain { drain.bind_selection(&mut guard)?; }
        else if self.dependencies.materializing(self.dataset) { return Ok(HostedStep::Busy); }
        let owner: &mut PoolDatasetOwner = &mut guard;
        let withdraw = || self.open_file_reads.lock().unwrap().fill(None);
        let flight = (|| -> Result<Option<Box<Flight>>> {
            let boundary = match directory {
                Some(id) => {
                    let Some((inode, started)) = owner.prepare_directory_sync(
                        |owner| owner.resolve_open_directory_sync(id), &withdraw,
                    )? else { return Ok(None); };
                    Boundary::Directory { inode, started }
                }
                None => {
                    withdraw();
                    if !owner.prepare_mount_sync()? { return Ok(None); }
                    Boundary::Mount
                }
            };
            let flight = owner.issue_local_barrier(FilesystemCut::live(&turn), boundary)?;
            if let (None, Some(drain)) = (&flight, drain) { drain.observe_guarded_barrier(owner); }
            Ok(flight)
        })().map_err(|error| { withdraw(); map_errno(&error) })?;
        Ok(match flight {
            Some(flight) => HostedStep::Pending(Selection { owner: self.clone(), flight: Some(flight), _turn: turn }),
            None => HostedStep::Complete,
        })
    }
}

// Keep this opportunity with the import, not a FUSE request. Repeating
// the same failed create must not force another inventory walk.
#[derive(Clone, Copy, Debug)]
pub(super) enum CreatePressure {
    Offered { generation: u64, remaining: u8 },
    Spent(u64),
}

impl PoolDatasetOwner {
    fn create_reclaim_eligible(&self) -> bool {
        self.filesystem.mounted_dataset_id == ROOT_DATASET_ID
            && self.parked_filesystems.is_empty() && self.store.dataset_catalog().len() == 1
            && self.store.has_quiescent_raw_singleton_without_file_grants()
            && self.reclaim_queue_depth() != 0
            && self.has_idle_reclaim_work() && !self.mutation_requires_reopen()
    }

    // The ordered queue turn must run before the next inventory even
    // when it can't append its own update. It can only advance once
    // at a fixed depth. Compare the pair, without packing a counter.
    fn create_reclaim_debt(&self) -> (usize, bool) {
        (self.reclaim_queue_depth(), self.filesystem.idle_reclaim_turn_owed)
    }

    fn offer_create_pressure(&mut self, host: &tidefs_local_object_store::host_io::HostIo) -> bool {
        use CreatePressure::{Offered, Spent};
        let pool = self.store.pool();
        // The manager can itself hold a read pin across a detached
        // protection walk. Notice demand even then. Its next turn must
        // still pass the real file attempt and read-loan checks.
        if host.transactions().maintenance_paused()
            || !(pool.raw_singleton_checkpoint_needed() || pool.has_raw_checkpoint_work_for_files())
            || !self.create_reclaim_eligible()
        {
            return false;
        }
        let generation = self.store.generation();
        match self.create_pressure {
            // The short preference is not an acknowledgement. Only this
            // request waits through deferral, under its normal deadline.
            Some(Offered { generation: g, .. }) if g == generation => return host.transactions().refill_pending(),
            Some(Spent(g)) if g == generation => return false,
            _ => (),
        }
        host.transactions().request_refill();
        if !host.transactions().refill_pending() { return false; }
        // Two inventory and two alternating queue handoffs, in either
        // order. The first is already scheduled. No new budget on retry.
        self.create_pressure = Some(Offered { generation, remaining: 3 });
        true
    }
}

impl SharedPoolOwnerGuard<'_> {
    /// True owes a deferred management turn, never a right to reuse bytes.
    #[must_use]
    pub(super) fn service_create_pressure(&mut self) -> bool {
        use CreatePressure::{Offered, Spent};
        let Some(Offered { generation, remaining }) = self.owner.create_pressure else { return false; };
        self.owner.create_pressure = Some(Spent(generation));
        if self.owner.store.generation() != generation
            || !self.owner.store.pool().has_raw_checkpoint_work_for_files()
            || !self.owner.create_reclaim_eligible()
        {
            return false;
        }
        let before = self.owner.create_reclaim_debt();
        self.serve_raw_file_checkpoint(IdleReclaimTrigger::BeforeCreate);
        let generation = self.owner.store.generation();
        let pool = self.owner.store.pool();
        // A queue handoff may consume the turn without freeing any body
        // space. Allow a fresh turn only on real, bounded progress.
        if remaining != 0 && self.owner.create_reclaim_debt() < before
            && pool.has_raw_checkpoint_work_for_files() && self.owner.create_reclaim_eligible()
            && pool.raw_data_append_credit().ok().flatten()
                .is_some_and(|credit| credit <= super::MOUNTED_RECLAIM_LOW_CREDIT)
        {
            self.owner.create_pressure = Some(Offered { generation, remaining: remaining - 1 });
            return true;
        }
        self.owner.create_pressure = Some(Spent(generation));
        false
    }
}

enum MetadataSchedule {
    Select,
    Group(Option<tidefs_pool_runtime::StagedFileCheckpoint>),
}

impl PoolDatasetOwner {
    fn metadata_schedule(&self, edit: &HostedMetadata, current: &InodeAttr) -> Result<MetadataSchedule> {
        use MetadataSchedule::{Group, Select};
        let fs = &self.filesystem;
        let group = &fs.commit_group;
        // The global throughput profile can run for minutes. Do not
        // charge a single small prepared root for that entire interval.
        // The limit counts intervening data writes as well as names.
        const OPS: u64 = 64;
        if !matches!(edit, HostedMetadata::Create(_, _, true) | HostedMetadata::Attributes(_, _, _, true))
            || current.flags.to_raw_flags() != 0
            || group.phase != CommitGroupPhase::Open || group.should_backpressure()
            || group.dirty_ops.saturating_add(1) >= OPS || group.should_quiesce()
            || fs.uncommitted_mutation_count.saturating_add(1) >= fs.max_uncommitted_mutations
            || !self.parked_filesystems.is_empty() || self.store.dataset_catalog().len() != 1
            || !self.isolated_file_checkpoint() || fs.forced_group.is_some()
        {
            return Ok(Select);
        }
        if let Some(row) = &fs.staged_checkpoint {
            if !row.funds_metadata_group() || fs.mutation_delta.is_none()
                || group.commit_group_elapsed() >= std::time::Duration::from_secs(2)
            {
                return Ok(Select);
            }
            // A timestamp on a previously selected file still requires
            // its old checkpoint. Only a birth in this same undo base
            // can be covered by the new name's grant.
            if let HostedMetadata::Attributes(stamp, ..) = edit {
                if current.kind != NodeKind::File
                    || !fs.mutation_delta.as_ref().and_then(|d| d.old_inodes.get(&stamp.inode))
                        .is_some_and(|before| before.nlink == 0 && before.metadata_version == 0)
                {
                    return Ok(Select);
                }
            }
            return Ok(Group(None));
        }
        if !matches!(edit, HostedMetadata::Create(..)) || self.is_state_dirty()
            || fs.mutation_delta.is_some() || !fs.pending_permits.is_empty()
            || fs.uncommitted_mutation_count != 0 || !fs.state.dirty_extent_maps.is_empty()
            || fs.state.space_accounting.projected_counters_after_pending().reserved_bytes != 0
        {
            return Ok(Select);
        }
        let row = tidefs_pool_runtime::StagedFileCheckpoint::try_metadata_group(&self.store)?;
        Ok(if row.is_some() { Group(row) } else { Select })
    }

    fn isolatable_file_group(&self) -> bool {
        let fs = &self.filesystem;
        !fs.in_transaction && !fs.auto_commit
            && !cfg!(feature = "data-policy") && self.allows_detached_file_encoding()
            && self.selecting.is_none() && self.store.can_project_filesystem(self.object_keyspace().dataset_id())
            && checkpoint_retirement_enabled(self.store.pool()) && canonical_reclaim_evidence_enabled(self.store.pool())
            && fs.intent_log.is_empty()
            && fs.state.snapshots.is_empty() && fs.pending_snapshot_root_rewrites.is_empty()
            && fs.pending_orphan_deletions.lock().unwrap().is_empty()
            && fs.deferred_rewrite_trims.is_empty() && fs.orphan_index.lock().unwrap().is_empty()
            && self.store.pool().raw_primary_store().filesystem_intent_authority(fs.mounted_dataset_id).is_none()
    }

    fn isolated_file_checkpoint(&self) -> bool {
        self.filesystem.write_buffers.is_empty() && self.filesystem.buffered_space.is_empty()
            && self.isolatable_file_group()
    }

    fn issue_local_barrier(&mut self, turn: FilesystemCut<'_>,
        boundary: Boundary) -> Result<Option<Box<Flight>>>
    {
        let mut attempt = self.begin_mounted_commit();
        if !turn.current() {
            self.abandon_hosted_checkpoint();
            return Err(FileSystemError::MutationRequiresReopen { operation: "post mounted barrier" });
        }
        let post_only = turn.post_only();
        let prepare = if post_only {
            // No snapshots, live intents, sweep or file buffers can join
            // this cut. The lower route forbids an inline fallback too.
            if !matches!(boundary, Boundary::File { datasync: false, .. } | Boundary::Forced)
                || !self.isolated_file_checkpoint()
                || self.repair_service_due()
                || matches!(self.mounted_reclaim_service()?, super::MountedReclaimService::Hard(_))
            {
                return Err(FileSystemError::DirtyAdmissionDeferred);
            }
            self.ensure_mutation_allowed("publish prepared filesystem dependencies")?;
            self.prepare_sealed_commit(&mut attempt, false)
        } else {
            self.prepare_mounted_commit(&mut attempt, false)
        };
        let issue = prepare.and_then(|prepared| {
            self.issue_mounted_commit(&mut attempt, prepared, persistence::CheckpointPurpose::Ordinary, Some(turn))
        });
        match issue {
            Ok(MountedIssue::Pending(job)) => {
                let fs = &mut *self.filesystem;
                let cut = Epoch::open(fs);
                let mut frozen = cut.inodes.clone();
                frozen.extend(cut.content.iter().chain(&cut.maps).chain(&cut.dirs).copied());
                frozen.extend(cut.permits.keys().copied());
                if let Some(delta) = &cut.delta { frozen.extend(delta.old_inodes.keys().copied()); }
                let inode = boundary.inode();
                let forced = matches!(&boundary, Boundary::Forced).then_some(cut.schedule.current_commit_group().0);
                let flight = Box::new(Flight { job, waiters: fs.sync_gate.clone(), post_only, cut, attempt, boundary,
                    pending: fs.dataset_capacity.pending_bytes(),
                    reserved: fs.dataset_capacity.reserved_bytes(),
                });
                self.selecting = Some(Selecting { dataset: fs.mounted_dataset_id, forced, inode, frozen, admitted_writes: 0, accessed: BTreeSet::new(), admitting: false });
                Ok(Some(flight))
            }
            result => {
                let selected = attempt.published;
                if let Err(error) = self.settle_mounted_commit(attempt, result.map(drop)) {
                    if selected || self.mutation_requires_reopen() { self.abandon_hosted_checkpoint(); }
                    return Err(error);
                }
                if let Err(error) = boundary.finish(self, None, post_only) {
                    if selected || self.mutation_requires_reopen() { self.abandon_hosted_checkpoint(); }
                    return Err(error);
                }
                Ok(None)
            }
        }
    }

    pub(super) fn abandon_hosted_checkpoint(&mut self) {
        self.store.file_dependencies().fence();
        self.store.fence_hosted_filesystem_checkpoint("lost mounted checkpoint completion");
        self.arm_mutation_reopen_fence();
    }

    // The obligation stays on the old group through verified join. Only
    // the live publisher can stand in for its rescue; a lost publisher
    // leaves a fenced import even if the selecting record is still present.
    pub(super) fn publishing_forced_group(&self, group: u64) -> bool {
        let fs = &self.filesystem;
        self.selecting.as_ref().is_some_and(|cut| {
            cut.dataset == fs.mounted_dataset_id && cut.forced == Some(group) && !cut.admitting
                && fs.forced_group == Some(group)
                && group.checked_add(1) == Some(fs.commit_group.current_commit_group().0)
                && self.store.can_admit_checkpoint_successor()
        })
    }

    /// Placement may precede the end of selection, never an inode edit,
    /// grant conversion, unverified allocation or another root. A file
    /// cut uses its residual credit. A volume cut may only transfer a
    /// file that was already included in its protected peer balance.
    pub(super) fn may_place_successor(&self, inode: InodeId) -> bool {
        let Some(base) = self.filesystem.buffered_write_base_records.get(&inode) else { return false; };
        let Some(space) = self.filesystem.buffered_space.get(&inode) else { return false; };
        let funded = if let Some(cut) = &self.selecting {
            cut.dataset == self.filesystem.mounted_dataset_id && cut.admitted_writes != 0 && !cut.admitting && Some(inode) != cut.inode
                && !cut.frozen.contains(&inode) && self.store.can_admit_checkpoint_successor()
        } else {
            !self.filesystem.in_transaction && !self.filesystem.auto_commit
                && self.store.volume_covers_file(&space.claim)
        };
        funded && self.store.can_project_filesystem(self.object_keyspace().dataset_id())
            && self.filesystem.allocator_policy.content_capacity_bytes == u64::MAX
            && (self.filesystem.authenticated_content_allocation_cache.live_entries(base).is_some()
                || (self.selecting.is_some() && base.size != 0 && base.size <= u64::from(content_chunk_size())))
            && self.filesystem.state.dirty_inodes.contains(&inode)
            && self.filesystem.write_buffers.contains_key(&inode)
    }

    /// Common semantic boundary for both a materializing group and a
    /// posted selector. Repricing an already accepted row is only safe on
    /// the latter, where the old group is fully sealed and off the owner.
    fn overwrite_unchanged(&self, inode: InodeId, offset: u64, append: bool, len: u64) -> Result<bool> {
        if append || len == 0 || self.filesystem.in_transaction || self.filesystem.auto_commit
            || !self.filesystem.state.snapshots.is_empty() || self.filesystem.state.generation == u64::MAX
        { return Ok(false); }
        let Some(record) = self.filesystem.state.inodes.get(&inode) else { return Ok(false); };
        if !SharedPoolDatasetOwner::plain_member_file(self, record) || record.nlink == 0
            || record.size > tidefs_local_object_store::host_io::MAX_IMAGE as u64
            || !offset.checked_add(len).is_some_and(|end| end <= record.size)
            || record.mode & 0o6000 != 0 || self.has_read_only_projection(inode)
            || self.accounted_extent_bytes(inode, 0, record.size) != (record.size, 0)
            || !self.data_write_space_delta(inode, &[(offset, len)])?.is_zero()
        { return Ok(false); }
        Ok(true)
    }

    pub(crate) fn drain_overwrite(&self, edit: &tidefs_pool_runtime::DrainEdit,
        inode: InodeId, offset: u64, append: bool, len: u64) -> Result<bool>
    {
        let fs = &self.filesystem;
        if self.selecting.is_some() || self.current_group_owes_close() || fs.forced_group.is_some()
            || !edit.permits(fs.state.generation, fs.max_uncommitted_mutations)
            || self.store.hosted_exclusive_writer()
            || self.inode_has_pending_sync_work(inode) || self.has_buffered_file_state(inode)
            || fs.pending_permits.contains_key(&inode) || fs.buffered_space.contains_key(&inode)
            || fs.dirty_set.dirty_inodes.contains_key(&inode)
            || !fs.state.committed_inode_keys.contains_key(&inode)
            || !fs.state.inodes.get(&inode).is_some_and(|row| row.nlink == 1 && row.size == len)
            || offset != 0 || !self.overwrite_unchanged(inode, offset, append, len)?
        { return Ok(false); }
        self.ensure_write_fence("admit disjoint file during writeback")?;
        let price = self.quote_checkpoint_overwrite(inode, len)?;
        let local = fs.state.space_accounting.projected_counters_after_pending().reserved_bytes;
        edit.preview(&self.store, self.object_keyspace().dataset_id(), local,
            Self::dirty_parked_file_reservations(&self.parked_filesystems), price.bytes).map_err(Into::into)
    }

    pub(crate) fn successor_overwrite(&self, inode: InodeId, offset: u64, append: bool, len: u64) -> Result<bool> {
        match self.ensure_seal_authority("admit hosted file successor") {
            Ok(()) => (),
            Err(FileSystemError::DirtyAdmissionDeferred) => return Ok(false),
            Err(error) => return Err(error),
        }
        if let Some(cut) = &self.selecting {
            if self.filesystem.forced_group.is_some_and(|group| !self.publishing_forced_group(group))
                || cut.dataset != self.filesystem.mounted_dataset_id || Some(inode) == cut.inode
                || cut.frozen.contains(&inode) || cut.admitted_writes >= self.filesystem.max_uncommitted_mutations
            { return Ok(false); }
        } else if self.store.hosted_volume_checkpoint_active() {
            // No filesystem group has been sealed for this owner. An
            // already owed close or impending group drain cannot be paid
            // by the volume's private suffix.
            if self.filesystem.forced_group.is_some() || self.current_group_owes_close()
                || self.filesystem.uncommitted_mutation_count.saturating_add(1) >= self.filesystem.max_uncommitted_mutations
                || self.filesystem.commit_group.should_quiesce() || self.filesystem.commit_group.should_backpressure()
            { return Ok(false); }
        } else { return Ok(true); }
        if !self.store.can_admit_checkpoint_successor() || !self.overwrite_unchanged(inode, offset, append, len)? {
            return Ok(false);
        }
        let Some(record) = self.filesystem.state.inodes.get(&inode) else { return Ok(false); };
        let claim = self.filesystem.buffered_space.get(&inode);
        if claim.is_some() {
            // Each buffer owns its lease. A covered repeat cannot
            // grow its payload, manifest or dirty charge, or move to a
            // different base. An absent grant is never a repeat.
            if !self.filesystem.buffered_write_base_records.get(&inode)
                .is_some_and(|base| base.size == record.size && base.data_version != record.data_version)
                || !self.filesystem.write_buffers.get(&inode)
                .is_some_and(|buffer| buffer.contains_range(offset, len))
            { return Ok(false); }
        } else if self.has_buffered_file_state(inode) || self.inode_has_pending_sync_work(inode) {
            return Ok(false);
        }
        // The pre-killpriv probe and the actual admission must use the
        // same quote, including the price of a deferred predecessor.
        let price = self.quote_checkpoint_overwrite(inode, record.size)?;
        let dataset = self.object_keyspace().dataset_id();
        let local = self.filesystem.state.space_accounting.projected_counters_after_pending().reserved_bytes;
        match self.store.preview_checkpoint_file(dataset, local,
            Self::dirty_parked_file_reservations(&self.parked_filesystems),
            claim.map(|held| &held.claim), price.bytes)
        {
            Ok(()) => Ok(true),
            Err(PoolRuntimeError::FileSuccessorDeferred) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    // The verified root is now authoritative. A failed tail fences, never
    // returns to rollback or splices a second proposal into the same row.
    pub(crate) fn selected_orphan_bytes(&self, key: ObjectKey, len: u64, proposed: Option<InodeId>) -> Result<Vec<u8>> {
        if key != self.object_keyspace().orphan_index() || len > 4096
            || !self.filesystem.pending_orphan_deletions.lock().unwrap().is_empty()
        { return Err(FileSystemError::CorruptState { reason: "selected orphan marker changed shape" }); }
        let mut index = self.filesystem.orphan_index.lock().unwrap();
        if let Some(id) = proposed {
            if !self.filesystem.state.inodes.get(&id).is_some_and(|row| row.nlink == 0) {
                return Err(FileSystemError::CorruptState { reason: "selected orphan still has links" });
            }
            index.insert(id.get());
        }
        if index.has_pending() || index.is_empty() || index.encoded_log_size() != Some(len as usize) {
            return Err(FileSystemError::CorruptState { reason: "selected orphan marker differs from grant" });
        }
        Ok(index.encode_log())
    }

    fn join_hosted_checkpoint(&mut self, flight: Flight, publication: VerifiedFilesystemRoot, accessed: BTreeSet<InodeId>) -> Result<Option<InodeId>> {
        let Flight { mut cut, mut attempt, boundary, pending, reserved, mut job, post_only, .. } = flight;
        let fs = &mut *self.filesystem;
        // Admission uses the same counters while the old permits are in
        // flight. Clearing the whole ledger would spend the younger charge.
        let newer = fs.dataset_capacity.pending_bytes().checked_sub(pending)
            .ok_or(FileSystemError::CorruptState { reason: "checkpoint consumed successor capacity" })?;
        if fs.dataset_capacity.reserved_bytes() != reserved {
            return Err(FileSystemError::CorruptState { reason: "checkpoint reservation changed during selection" });
        }
        if fs.staged_checkpoint.is_some() || fs.commit_group.current_commit_group != cut.schedule.current_commit_group.next()
            || fs.commit_group.phase != CommitGroupPhase::Open || fs.commit_group.inflight_writes != 0
        {
            return Err(FileSystemError::CorruptState { reason: "successor advanced through a hosted checkpoint" });
        }
        cut.exchange(fs);
        // `cut` now holds the new group. Its undo starts at exactly the
        // selecting accounting base, before the first successor write.
        let younger = cut.delta.as_ref().map(|delta| {
            std::mem::replace(&mut fs.state.space_accounting, delta.old_space_accounting.clone())
        });
        let selected_generation = publication.0.root.generation;
        if cut.delta.as_ref().is_some_and(|delta| {
            !delta.hosted_successor || delta.old_reclaim.is_some() || delta.old_generation != selected_generation
        }) {
            return Err(FileSystemError::CorruptState { reason: "successor has a different rollback generation" });
        }
        let live_generation = std::mem::replace(&mut fs.state.generation, selected_generation);
        attempt.published = true;
        // The hosted cut accepts no folded intent, quota rewrite or
        // derivative deletion. The sole fresh marker, when present, just
        // completed both barriers. Do not retry it via the serial writer.
        if let Some(delta) = &mut fs.mutation_delta { delta.rename_orphan = None; }
        let sync = match boundary {
            Boundary::Forced | Boundary::Metadata(_) => None,
            _ => Some(job.begin_sync(&mut self.store)?),
        };
        let result = self.install_verified_filesystem_root(publication, &attempt.replayed_data_inodes)
            .and_then(|_| {
                let quota = self.object_keyspace().scope(quota_table_object_key());
                if !current_filesystem_table(self.store.pool(), quota, &self.filesystem.state.quota_table.encode())?
                    || !self.filesystem.pending_orphan_deletions.lock().unwrap().is_empty()
                    || self.filesystem.orphan_index.lock().unwrap().has_pending()
                    || self.store.pool().raw_primary_store().filesystem_intent_authority(self.filesystem.mounted_dataset_id).is_some()
                {
                    return Err(FileSystemError::CorruptState { reason: "unexpected work after protected checkpoint" });
                }
                self.refresh_selected_space_accounting();
                if attempt.volatile_metadata_end != 0 {
                    if post_only || younger.is_some() || !self.store.pool().has_complete_raw_protection_mirror() {
                        return Err(FileSystemError::CorruptState { reason: "lost exclusive mirror checkpoint" });
                    }
                    self.filesystem.intent_log.finish_volatile_metadata(
                        self.store.pool().raw_primary_store(), attempt.volatile_metadata_end,
                    )?;
                }
                if post_only {
                    // A fixed raw member cannot rotate. With no intent,
                    // replica or derivative debt, all remaining service
                    // belongs to the idle scheduler, not this cut.
                    check_crash_hook(CrashInjectionPoint::CommitGroupBeforeCheckpoint);
                    self.complete_mounted_group();
                    self.filesystem.uncommitted_mutation_count = 0;
                    Ok(())
                } else { self.finish_mounted_tables(true) }
            });
        self.settle_mounted_commit(attempt, result)?;
        let file = boundary.file();
        let synced = !matches!(&boundary, Boundary::Forced | Boundary::Metadata(_));
        let finished = boundary.finish(self, sync, post_only);
        if let Err(error) = finished {
            self.arm_mutation_reopen_fence();
            return Err(error);
        }
        let clean = younger.is_none();
        if let Some(mut accounting) = younger {
            let fs = &mut *self.filesystem;
            if cut.schedule.current_commit_group != fs.commit_group.current_commit_group {
                return Err(FileSystemError::CorruptState { reason: "checkpoint joined a different commit group" });
            }
            cut.schedule.last_commit_log = fs.commit_group.last_commit_log.take();
            let delta = cut.delta.as_mut().expect("successor mutation");
            delta.old_dataset_capacity = fs.dataset_capacity.retain_successor_bytes(newer)
                .ok_or(FileSystemError::CorruptState { reason: "successor capacity does not fit the selected base" })?;
            delta.old_space_accounting = fs.state.space_accounting.clone();
            // Projection verified the quota and range ledgers against its
            // saved base. Fresh successor ingress captured its own preimage.
            // Neither case may rewind allocator identities at the join.
            delta.old_extent_allocator.advance_issuance_floor(&fs.extent_allocator);
            delta.bind_selected_reclaim(fs);
            // Buffered ingress changed only the allocator. A later failed
            // preparation may also have replaced the published extent map.
            // Keep the selected image, including a missing old map.
            {
                let maps = fs.state.extent_maps.lock().unwrap();
                for &id in &cut.maps {
                    delta.old_direct_replacement_maps.entry(id)
                        .or_insert_with(|| (false, maps.get(&id).cloned()));
                }
            }
            let pool = delta.old_dataset_capacity.committed_accounting.pool_counters()
                .ok_or(FileSystemError::CorruptState { reason: "selected checkpoint lacks capacity counters" })?;
            accounting.update_pool_counters(*pool);
            fs.state.space_accounting = accounting;
            fs.state.generation = live_generation;
            cut.exchange(fs);
        } else if newer != 0 || live_generation != selected_generation || !cut.permits.is_empty()
            || !cut.inodes.is_empty() || !cut.dirs.is_empty() || !cut.maps.is_empty() || !cut.content.is_empty()
            || !cut.dirty.is_clean()
        {
            return Err(FileSystemError::CorruptState { reason: "lost successor rollback boundary" });
        }
        // The global fence is a member-sync obligation. Selection alone
        // and a lost join must not release it. The gate retains open rows.
        if synced { self.filesystem.sync_gate.notify_synced(); }
        // Clear only the selected group's dirty rows above. A timestamp
        // that arrived under it was visible before the acknowledgement,
        // but synchronizing it must take a later cut.
        if !accessed.is_empty() {
            for id in accessed {
                if self.filesystem.state.inodes.contains_key(&id) { self.mark_inode_metadata_dirty(id); }
            }
        } else if !post_only && clean {
            return Ok(file);
        }
        Ok(None)
    }
}

impl MutationDelta {
    // The installed queue includes the older checkpoint's new debt;
    // never snapshot its predecessor for the younger group.
    fn bind_selected_reclaim(&mut self, fs: &FilesystemDatasetEngine) {
        debug_assert!(self.hosted_successor && self.old_reclaim.is_none());
        self.old_reclaim = Some(fs.reclaim_undo());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn successor_undo_starts_at_selected_queue_not_posted_predecessor() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = LocalFileSystem::open(dir.path()).unwrap();
        let entry = |n| ReclaimQueueEntry::new(ReclaimObjectKey([n; 32]), -1, ReclaimQueueFamily::Extent);
        let queue = owner.filesystem.reclaim_queue.clone();
        queue.lock().unwrap().insert(entry(1));
        let predecessor = queue.lock().unwrap().encode();
        // Isolate the upper rollback boundary; no media selection is
        // simulated by the queue edits below.
        let mut cut = Epoch::open(&mut owner.filesystem);
        owner.selecting = Some(Selecting {
            dataset: owner.filesystem.mounted_dataset_id, forced: None, inode: None,
            frozen: BTreeSet::new(), admitted_writes: 0, accessed: BTreeSet::new(), admitting: true,
        });
        owner.begin_tracked_mutation("refused successor").unwrap();
        assert!(owner.filesystem.mutation_delta.as_ref().unwrap().old_reclaim.is_none());
        owner.rollback_mutation_delta();
        assert_eq!(queue.lock().unwrap().encode(), predecessor);
        assert!(!owner.mutation_requires_reopen());

        owner.begin_tracked_mutation("accepted successor").unwrap();
        owner.selecting = None;
        cut.exchange(&mut owner.filesystem);
        queue.lock().unwrap().insert(entry(2));
        let selected = queue.lock().unwrap().encode();
        assert_ne!(selected, predecessor);
        cut.delta.as_mut().unwrap().bind_selected_reclaim(&owner.filesystem);
        cut.exchange(&mut owner.filesystem);
        queue.lock().unwrap().insert(entry(3));
        owner.filesystem.deferred_rewrite_trims.push((ObjectKey::from_name(b"old"), ObjectKey::from_name(b"new")));
        owner.rollback_mutation_delta();
        assert_eq!(queue.lock().unwrap().encode(), selected);
        assert!(owner.filesystem.deferred_rewrite_trims.is_empty());
        assert!(!owner.mutation_requires_reopen());
    }
}
