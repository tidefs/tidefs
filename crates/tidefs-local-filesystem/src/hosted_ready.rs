// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disjoint paid overwrites are independent of admission order. The
//! publisher excludes any change of predecessor throughout projection.
use super::*;
use crate::writeback::InodeWork;
use tidefs_pool_runtime::{FileBatch, FileEdit, FilePartition, FileVersion};

#[cfg(all(test, not(feature = "policy-observation"), not(feature = "data-policy")))]
#[path = "hosted_forced_tests.rs"]
mod tests;

struct DeferredEdit {
    inode: InodeId,
    pending: InodeRecord,
    work: InodeWork,
    permit: LocalAdmissionPermit,
}

/// Move the existing buffer trees, not their data. The owned key plan is
/// shared by both preflights and both moves; work scales with dirty rows.
struct DeferredFiles {
    first: DeferredEdit,
    other: Vec<DeferredEdit>,
    buffer: BTreeMap<InodeId, WriteBuffer>,
    bases: BTreeMap<InodeId, InodeRecord>,
    space: BTreeMap<InodeId, write_buffer_space::BufferedClaim>,
    plan: FilePartition,
    accounting: SpaceAccounting,
    latest: u64,
    start: Instant,
    phase_start: Instant,
    recorded: bool,
    installed_ops: u64,
    installed_bytes: u64,
    original_count: u64,
    epoch: u64,
    forced: Option<u64>,
}

#[derive(Clone, Copy)]
pub(super) enum Obligation {
    File(InodeId),
    // Every materialized row, not just the first close that triggered
    // the group. A forced close never attaches to a different epoch.
    Forced(u64),
}

impl Obligation {
    fn forced_group(self) -> Option<u64> {
        match self { Self::File(_) => None, Self::Forced(epoch) => Some(epoch) }
    }

    fn includes_obligation(self, fs: &FilesystemDatasetEngine) -> bool {
        fs.forced_group == self.forced_group() && match self {
            Self::File(ready) => fs.dirty_set.dirty_inodes.contains_key(&ready)
                && !fs.write_buffers.contains_key(&ready),
            Self::Forced(epoch) => fs.commit_group.current_commit_group().0 == epoch,
        }
    }
}

impl FilesystemDatasetEngine {
    /// Both handing a row forward and sharing an early install require
    /// the same independence proof. A mere byte count proves neither.
    fn independent_edit(&self, id: InodeId, work: &InodeWork,
        tracker: &crate::dirty_page_tracker::DirtyPageTracker,
    ) -> Option<FileEdit<'_>> {
        let fs = self;
        let d = fs.mutation_delta.as_ref()?;
        let state = &fs.state;
        let buffered = &fs.write_buffers;
        let history = d.old_inodes.get(&id)?;
        if history.inserted_marker || history.queued_check { return None; }
        let old = history.before.as_ref()?;
        let live = state.inodes.get(&id)?;
        if !state.dirty_inodes.contains(&id) || !state.dirty_content.contains(&id)
            || !state.dirty_extent_maps.contains(&id) || !fs.pending_permits.contains_key(&id)
            || !state.committed_inode_keys.contains_key(&id) || old.kind() != NodeKind::File
            || old.nlink != 1 || old.mode & 0o6000 != 0 || live.generation != old.generation
            || live.size != old.size || live.metadata_version != live.data_version
            || work.metadata != work.buffered || work.base_version != old.data_version
            || work.base_size != old.size || work.last_version != live.data_version
            || old.metadata_version > d.old_generation || old.metadata_version >= work.first_version
            || live.posix_time.atime_ns != old.posix_time.atime_ns || work.bytes > old.size
        { return None; }
        let pending = if let Some(buffer) = buffered.get(&id) {
            // A re-buffered file could still owe a prior close tick.
            // Only an untouched buffer has no such debt to transfer.
            if work.materialized_version.is_some() { return None; }
            let [range] = tracker.dirty_ranges(id)? else { return None; };
            if range.offset != 0 || range.length != old.size || range.writeback_error.is_some()
                || range.lifecycle != crate::dirty_page_tracker::DirtyLifecycleState::Dirty
            { return None; }
            if old != fs.buffered_write_base_records.get(&id)?
                || !buffer.contains_range(0, old.size) || work.bytes != old.size
            { return None; }
            Some(&fs.buffered_space.get(&id)?.claim)
        } else {
            if work.materialized_version?.get() != live.data_version { return None; }
            None
        };
        Some(FileEdit {
            file: FileVersion { inode: id.get(), birth: live.generation.get(),
                version: live.data_version, base: old.data_version },
            first: work.first_version, writes: work.buffered, inherited: work.inherited,
            bytes: work.bytes, pending,
        })
    }

    pub(super) fn complete_overwrites(&self, required: InodeId) -> bool {
        let group = &self.commit_group;
        let rows = &self.dirty_set.dirty_inodes;
        if !FileDrain::fits_group(rows.len()) || rows.len() != self.write_buffers.len()
            || !rows.contains_key(&required) || group.phase != CommitGroupPhase::Open
            || group.inflight_writes != 0 || group.backpressure_active || group.staged_roots.is_some()
            || self.forced_group.is_some() || self.dirty_set.catalog_dirty || !self.dirty_set.dirty_dirs.is_empty()
            || !self.state.dirty_dirs.is_empty() || self.staged_checkpoint.as_ref().is_some_and(|s| s.funds_metadata_group())
        { return false; }
        let Ok(tracker) = self.writeback_range_tracker.lock() else { return false; };
        tracker.dirty_inode_count() == rows.len() && rows.iter().all(|(&id, work)| {
            self.independent_edit(id, work, &tracker).is_some_and(|edit| edit.pending.is_some() && edit.bytes != 0)
        })
    }
}

impl DeferredFiles {
    /// A complete decomposition is a precondition to changing any table.
    /// The caller holds the selector turn and has ruled out live intents,
    /// mixed checkpoint work, snapshots and shared policy changes.
    fn capture(owner: &PoolDatasetOwner) -> Option<FilePartition> {
        let fs = &owner.filesystem;
        let d = fs.mutation_delta.as_ref()?;
        let state = &fs.state;
        let group = &fs.commit_group;
        let dirty = &fs.dirty_set;
        let rows = &dirty.dirty_inodes;
        let buffered = &fs.write_buffers;
        let n = rows.len();
        if cfg!(feature = "policy-observation") || fs.staged_checkpoint.as_ref()?.funds_metadata_group()
            || d.old_inode_authority != state.inode_authority || d.old_lifecycle.state() != fs.lifecycle.state()
            || d.old_lifecycle.is_frozen() != fs.lifecycle.is_frozen()
            || group.phase != CommitGroupPhase::Open || group.inflight_writes != 0 || group.backpressure_active
            || group.staged_roots.is_some() || group.current_commit_group.0 == u64::MAX
            || !fs.mutation_recorded_commit_group_write || dirty.catalog_dirty || !dirty.dirty_dirs.is_empty()
            || !state.dirty_dirs.is_empty() || state.dirty_inodes.len() != n || state.dirty_content.len() != n
            || state.dirty_extent_maps.len() != n || fs.pending_permits.len() != n || d.old_inodes.len() != n
            || buffered.len() != fs.buffered_space.len() || buffered.len() != fs.buffered_write_base_records.len()
            || buffered.len() >= n || fs.dataset_capacity.pending_bytes() != 0 || fs.dataset_capacity.reserved_bytes() != 0
            || d.old_quota_table != state.quota_table || !d.old_snapshots.is_empty()
            || !d.old_directories.is_empty() || !d.removed_bindings.is_empty()
            || d.rename_orphan.is_some() || d.rename_release.is_some() || !d.old_dirty_pages.is_empty()
            || !d.old_buffered_write_base_records.is_empty() || !d.old_write_buffers.as_ref()?.is_empty()
            || !d.old_dirty_extent_maps.is_empty() || d.old_reclaim.is_none()
            || !d.old_extent_allocator.covers_edits(rows.keys().map(|id| id.get()))
            || d.old_space_accounting.has_pending_delta() || state.space_accounting.has_pending_delta()
        { return None; }
        // A pure overwrite registers exactly one metadata tick per write.
        // Forgetting a row cannot erase older, unassigned operation debt.
        if dirty.data_bytes != group.dirty_bytes || dirty.metadata_ops != group.dirty_ops
            || dirty.metadata_ops.checked_add(group.dirty_ops)? != dirty.dirty_op_count
        { return None; }
        let batch = FileBatch {
            selected: d.old_generation, issued: d.successor_issued.unwrap_or(d.old_generation),
            live: state.generation, writes: group.dirty_ops, bytes: group.dirty_bytes,
            pending: buffered.len(), close_ticks: fs.uncommitted_mutation_count,
            successor_limit: fs.max_uncommitted_mutations,
        };
        let tracker = fs.writeback_range_tracker.lock().ok()?;
        if tracker.dirty_inode_count() != buffered.len() {
            return None;
        }
        let edits = rows.iter().map(|(&id, work)| fs.independent_edit(id, work, &tracker));
        let plan = owner.store.partition_files(owner.object_keyspace().dataset_id(), batch, edits)?;
        drop(tracker);
        let from = CommitGroupId(group.current_commit_group.0);
        if !d.old_extent_allocator.can_retain_successors(plan.deferred())
            || !fs.sync_gate.can_defer_dirty(plan.deferred(), from, CommitGroupId(from.0.checked_add(1)?))
        { return None; }
        // Only the unspent physical charges distinguish the two images.
        let mut accounting = d.old_space_accounting.clone();
        accounting.counters().physical_used_bytes.checked_add(plan.pending_bytes())?;
        accounting.track_physical_write(plan.pending_bytes());
        (accounting == state.space_accounting).then_some(plan)
    }

    fn project(owner: &mut PoolDatasetOwner) -> Option<Self> {
        let plan = Self::capture(owner)?;
        let fs = &mut *owner.filesystem;
        let state = &mut fs.state;
        // Never clone an inode table in order to avoid a wait.
        let table = Arc::get_mut(&mut state.inodes)?;
        let d = fs.mutation_delta.as_mut()?;
        let buffer = take(&mut fs.write_buffers);
        let mut other = Vec::with_capacity(buffer.len() - 1);
        let mut detach = |id| {
            let old = d.old_inodes.remove(&id).and_then(|row| row.before).expect("validated preimage");
            let pending = std::mem::replace(table.get_mut(&id).expect("validated edit"), old);
            state.dirty_inodes.remove(&id);
            state.dirty_content.remove(&id);
            state.dirty_extent_maps.remove(&id);
            DeferredEdit { inode: id, pending, work: fs.dirty_set.detach_buffered(id),
                permit: fs.pending_permits.remove(&id).expect("validated permit") }
        };
        let (&first, rest) = plan.deferred().split_first().expect("nonempty deferred set");
        let first = detach(InodeId::new(first));
        other.extend(rest.iter().map(|&id| detach(InodeId::new(id))));
        fs.commit_group.dirty_ops -= plan.pending_writes();
        fs.commit_group.dirty_bytes -= plan.pending_bytes();
        let latest = std::mem::replace(&mut state.generation, plan.selected());
        let accounting = std::mem::replace(&mut state.space_accounting, d.old_space_accounting.clone());
        Some(Self { first, other, buffer, latest, accounting, plan,
            start: fs.commit_group.commit_group_start, phase_start: fs.commit_group.phase_start,
            recorded: fs.mutation_recorded_commit_group_write,
            installed_ops: fs.commit_group.dirty_ops, installed_bytes: fs.commit_group.dirty_bytes,
            original_count: fs.uncommitted_mutation_count,
            epoch: fs.commit_group.current_commit_group().0, forced: fs.forced_group,
            bases: take(&mut fs.buffered_write_base_records), space: take(&mut fs.buffered_space) })
    }

    fn restore(self, owner: &mut PoolDatasetOwner, posted: Option<&mut Flight>) -> bool {
        let Self { first, other, buffer, bases, space, plan, accounting, latest, start, phase_start, recorded,
            installed_ops, installed_bytes, original_count, epoch, forced } = self;
        // Each moved file retains its original debit across both issue
        // and clean refusal. It must not be reconstructed by repricing.
        if !space.values().all(|row| plan.retains(&owner.store, &row.claim)) { return false; }
        let fs = &mut *owner.filesystem;
        if fs.forced_group != forced || fs.state.generation != plan.selected() { return false; }
        let on_successor = posted.is_some();
        if let Some(flight) = posted {
            if flight.cut.schedule.current_commit_group.0 != epoch
                || epoch.checked_add(1) != Some(fs.commit_group.current_commit_group().0)
                || !owner.selecting.as_ref().is_some_and(|selection| selection.forced == forced)
            { return false; }
            let Some(mut delta) = flight.cut.delta.take() else { return false; };
            if !delta.old_extent_allocator.retain_successors(&fs.extent_allocator, plan.deferred())
                || !fs.sync_gate.defer_dirty(plan.deferred(), CommitGroupId(flight.cut.schedule.current_commit_group.0),
                                             CommitGroupId(fs.commit_group.current_commit_group.0))
            { return false; }
            // The selected root must not inherit a rollback into the
            // projected live rows. All deferred rows are rebound below.
            delta.old_inodes.clear();
            delta.old_generation = plan.selected();
            delta.old_reclaim = None;
            delta.successor_issued = Some(plan.successor());
            fs.mutation_delta = Some(delta);
            let Some(selection) = owner.selecting.as_mut() else { return false; };
            selection.admitted_writes = plan.pending_writes();
            // Keep the original open age through selection.
            fs.commit_group.commit_group_start = start;
            fs.commit_group.phase_start = phase_start;
        }
        let Some(delta) = fs.mutation_delta.as_mut() else { return false; };
        let state = &mut fs.state;
        // A refusal is reversible only if the original epoch is intact.
        // Never reconstruct a lost predecessor by adding back deferred totals.
        if !on_successor && (fs.commit_group.phase != CommitGroupPhase::Open
            || fs.commit_group.current_commit_group().0 != epoch
            || fs.mutation_recorded_commit_group_write != recorded
            || fs.commit_group.commit_group_start != start || fs.commit_group.phase_start != phase_start
            || fs.commit_group.dirty_ops != installed_ops || fs.commit_group.dirty_bytes != installed_bytes
            || fs.uncommitted_mutation_count != original_count || fs.staged_checkpoint.is_none()
            || owner.selecting.is_some())
        { return false; }
        let Some(table) = Arc::get_mut(&mut state.inodes) else { return false; };
        if !fs.write_buffers.is_empty() || !fs.buffered_write_base_records.is_empty() || !fs.buffered_space.is_empty()
            || buffer.keys().any(|id| !table.contains_key(id) || delta.old_inodes.contains_key(id)
                || fs.pending_permits.contains_key(id) || fs.dirty_set.dirty_inodes.contains_key(id))
        { return false; }
        for DeferredEdit { inode, pending, mut work, permit } in std::iter::once(first).chain(other) {
            if on_successor { work.inherited = work.buffered; }
            let Some(row) = table.get_mut(&inode) else { return false; };
            let base = std::mem::replace(row, pending);
            if delta.old_inodes.insert(inode, InodeHistory::existing(base)).is_some() || !fs.dirty_set.attach_buffered(inode, work)
                || fs.pending_permits.insert(inode, permit).is_some() { return false; }
            state.dirty_inodes.insert(inode);
            state.dirty_content.insert(inode);
            state.dirty_extent_maps.insert(inode);
            fs.commit_group.dirty_ops += u64::from(work.buffered);
            fs.commit_group.dirty_bytes += work.bytes;
        }
        state.generation = if on_successor { plan.successor() } else { latest };
        state.space_accounting = accounting;
        fs.write_buffers = buffer;
        fs.buffered_write_base_records = bases;
        fs.buffered_space = space;
        // A clean refusal kept the recorded open group. A lost schedule
        // is not a refusal; the owner must fence rather than synthesize it.
        fs.mutation_recorded_commit_group_write = recorded;
        true
    }
}

impl PoolDatasetOwner {
    pub(super) fn post_forced_group(&mut self, turn: &CheckpointTurn, epoch: u64)
        -> Result<Option<Box<Flight>>>
    {
        let duty = Obligation::Forced(epoch);
        if !self.filesystem.write_buffers.is_empty() {
            match self.post_ready(turn, duty) {
                Err(FileSystemError::DirtyAdmissionDeferred) if !self.mutation_requires_reopen() => (),
                result => return result,
            }
        }
        // Only a no-effect refusal permits committing the full original
        // group. Never transfer this obligation to a different epoch.
        if !duty.includes_obligation(&self.filesystem) || self.selecting.is_some() {
            self.abandon_hosted_checkpoint();
            return Err(FileSystemError::MutationRequiresReopen { operation: "restore forced close group" });
        }
        self.issue_local_barrier(FilesystemCut::live(turn), Boundary::Forced, None)
    }

    pub(super) fn post_ready(&mut self, turn: &CheckpointTurn, duty: Obligation)
        -> Result<Option<Box<Flight>>>
    {
        if !duty.includes_obligation(&self.filesystem) || !self.isolatable_file_group() {
            return Err(FileSystemError::DirtyAdmissionDeferred);
        }
        let parked = if self.filesystem.write_buffers.is_empty() { None } else {
            Some(DeferredFiles::project(self).ok_or(FileSystemError::DirtyAdmissionDeferred)?)
        };
        let mut result = (|| {
            let boundary = match duty {
                Obligation::File(inode) => {
                    let Some((started, _)) = self.prepare_inode_sync(inode)? else {
                        return Err(FileSystemError::DirtyAdmissionDeferred);
                    };
                    // This reply requires the posted combined checkpoint.
                    Boundary::File { inode, started, prior: None, datasync: false }
                }
                Obligation::Forced(_) => Boundary::Forced,
            };
            self.issue_local_barrier(FilesystemCut::projected(turn), boundary, None)
        })();
        if let Some(prior) = parked {
            let posted = result.as_mut().ok().and_then(Option::as_deref_mut);
            if !prior.restore(self, posted) || matches!(result, Ok(None)) {
                self.abandon_hosted_checkpoint();
                return Err(FileSystemError::MutationRequiresReopen { operation: "restore open transaction group" });
            }
        }
        result
    }
}
