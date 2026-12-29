// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A closed set of materialized versions can precede a disjoint funded
//! suffix. The Pool ticket excludes other publishers through projection.
use super::*;
use crate::writeback::InodeWork;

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
struct OpenSuffix {
    first: DeferredEdit,
    other: Vec<DeferredEdit>,
    buffer: BTreeMap<InodeId, WriteBuffer>,
    bases: BTreeMap<InodeId, InodeRecord>,
    space: BTreeMap<InodeId, write_buffer_space::BufferedClaim>,
    funding: tidefs_pool_runtime::PayloadCut,
    accounting: SpaceAccounting,
    through: u64,
    latest: u64,
    writes: u64,
    ids: Vec<u64>,
    start: Instant,
    phase_start: Instant,
    recorded: bool,
    prefix_ops: u64,
    prefix_bytes: u64,
    original_count: u64,
    epoch: u64,
    forced: Option<u64>,
}

struct Partition {
    through: u64,
    writes: u64,
    bytes: u64,
    ids: Vec<u64>,
    funding: tidefs_pool_runtime::PayloadCut,
}

#[derive(Clone, Copy)]
enum Prefix {
    Sync(InodeId),
    // Every materialized row, not just the first close that triggered
    // the group. A forced close never attaches to a different epoch.
    Forced(u64),
}

impl Prefix {
    fn forced_group(self) -> Option<u64> {
        match self { Self::Sync(_) => None, Self::Forced(epoch) => Some(epoch) }
    }

    fn includes_obligation(self, fs: &FilesystemDatasetEngine) -> bool {
        fs.forced_group == self.forced_group() && match self {
            Self::Sync(ready) => fs.dirty_set.dirty_inodes.contains_key(&ready)
                && !fs.write_buffers.contains_key(&ready),
            Self::Forced(epoch) => fs.commit_group.current_commit_group().0 == epoch,
        }
    }
}

impl Partition {
    /// Prove the closure before changing any live table. Every accepted
    /// generation is a buffered write in exactly one dirty row. The last
    /// ready generation closes a contiguous prefix. Both the earliest
    /// deferred admission and the full interval must agree with the cut.
    fn capture(owner: &PoolDatasetOwner, prefix: Prefix, held: InodeId) -> Option<Self> {
        let fs = &owner.filesystem;
        let d = fs.mutation_delta.as_ref()?;
        let state = &fs.state;
        let group = &fs.commit_group;
        let dirty = &fs.dirty_set;
        let rows = &dirty.dirty_inodes;
        let buffered = &fs.write_buffers;
        let n = rows.len();
        if !prefix.includes_obligation(fs) { return None; }
        if !owner.store.pool().has_single_raw_checkpoint_inventory() || cfg!(feature = "policy-observation")
            || fs.auto_commit || fs.in_transaction || !state.snapshots.is_empty()
            || !buffered.contains_key(&held) || fs.staged_checkpoint.as_ref()?.funds_metadata_group()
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
            || !d.old_dirty_extent_maps.is_empty() || d.hosted_successor || d.old_reclaim.is_none()
            || !d.old_extent_allocator.covers_edits(rows.keys().map(|id| id.get()))
            || d.old_space_accounting.has_pending_delta() || state.space_accounting.has_pending_delta()
        { return None; }
        // The same owned sorted keys drive allocator undo and wait coverage.
        // Preflight both before changing a table or handing off a root.
        let ids: Vec<_> = buffered.keys().map(|id| id.get()).collect();
        let from = CommitGroupId(group.current_commit_group.0);
        if !d.old_extent_allocator.can_retain_successors(&ids)
            || !fs.sync_gate.can_defer_dirty(&ids, from, CommitGroupId(from.0.checked_add(1)?))
        { return None; }
        let mut partition = Self { through: d.old_generation, writes: 0, bytes: 0, ids,
            funding: owner.store.payload_cut() };
        let mut total = 0u64;
        let mut writes = 0u64;
        let mut metadata = 0u64;
        let mut deferred = 0;
        let mut materialized = 0u64;
        let mut earliest = u64::MAX;
        let tracker = fs.writeback_range_tracker.lock().ok()?;
        if tracker.dirty_inode_count() != buffered.len() {
            return None;
        }
        for (&id, work) in rows {
            let old = d.old_inodes.get(&id)?.as_ref()?;
            let live = state.inodes.get(&id)?;
            if !state.dirty_inodes.contains(&id) || !state.dirty_content.contains(&id)
                || !state.dirty_extent_maps.contains(&id) || !fs.pending_permits.contains_key(&id)
                || !state.committed_inode_keys.contains_key(&id) || old.kind() != NodeKind::File
                || old.nlink != 1 || old.mode & 0o6000 != 0 || live.generation != old.generation
                || live.size != old.size || old.data_version > d.old_generation
                || live.data_version <= d.old_generation || live.metadata_version != live.data_version
                || live.data_version > state.generation || work.buffered == 0
                || work.buffered == u32::MAX || work.metadata == u32::MAX
                // Each admission dirties metadata once, then records that
                // very generation. A later coalesced timestamp is not a write.
                || work.metadata != work.buffered || work.first_version <= d.old_generation
                || work.base_version != old.data_version
                || work.base_size != old.size
                || old.metadata_version > d.old_generation || old.data_version >= work.first_version
                || live.posix_time.atime_ns != old.posix_time.atime_ns
                || work.last_version != live.data_version
                || work.first_version.checked_add(u64::from(work.buffered) - 1)? > work.last_version
                || work.bytes == 0 || work.bytes > old.size
            { return None; }
            total = total.checked_add(work.bytes)?;
            writes = writes.checked_add(u64::from(work.buffered))?;
            metadata = metadata.checked_add(u64::from(work.metadata))?;
            if let Some(buffer) = buffered.get(&id) {
                // A re-buffered file could still owe a prior close tick.
                // Only an untouched buffer has no such debt to transfer.
                if work.materialized_version.is_some() { return None; }
                let [range] = tracker.dirty_ranges(id)? else { return None; };
                if range.offset != 0 || range.length != old.size || range.writeback_error.is_some()
                    || range.lifecycle != crate::dirty_page_tracker::DirtyLifecycleState::Dirty
                { return None; }
                let debit = fs.buffered_space.get(&id)?;
                // Each deferred row must be a complete edit of its own
                // committed version at this exact funded cut. Neither
                // global generation nor physical issue order is its base.
                if old != fs.buffered_write_base_records.get(&id)? || !owner.store.funded_at(&partition.funding, &debit.claim)
                    || !buffer.contains_range(0, old.size) || work.bytes != old.size
                { return None; }
                partition.writes = partition.writes.checked_add(u64::from(work.buffered))?;
                partition.bytes = partition.bytes.checked_add(work.bytes)?;
                earliest = earliest.min(work.first_version);
                deferred += 1;
            } else {
                if work.materialized_version != Some(live.data_version) { return None; }
                materialized = materialized.checked_add(1)?;
                partition.through = partition.through.max(live.data_version);
            }
        }
        // Buffered edits are charged by mutation_needs_publication only
        // at materialization. A live buffer has not paid a close tick;
        // require every such charge to belong to a materialized row.
        // Per-object evidence is necessary but does not permit crossing
        // an earlier held edit. The ready set must still be a prefix.
        if earliest <= partition.through
            || partition.through.checked_add(partition.writes)? != state.generation
            || fs.uncommitted_mutation_count > materialized
            || deferred != buffered.len() || group.dirty_ops != writes || group.dirty_bytes != total
            || metadata != dirty.metadata_ops || writes.checked_add(metadata)? != dirty.dirty_op_count
            || dirty.data_bytes != total || d.old_generation.checked_add(writes)? != state.generation
            || partition.writes > fs.max_uncommitted_mutations
        { return None; }
        // All logical and materialized changes must already balance. Only
        // the later buffer debits may distinguish the accounting images.
        let mut accounting = d.old_space_accounting.clone();
        accounting.counters().physical_used_bytes.checked_add(partition.bytes)?;
        accounting.track_physical_write(partition.bytes);
        (accounting == state.space_accounting).then_some(partition)
    }
}

impl OpenSuffix {
    fn project(owner: &mut PoolDatasetOwner, prefix: Prefix, held: InodeId) -> Option<Self> {
        let Partition { through, writes, bytes, ids, funding } = Partition::capture(owner, prefix, held)?;
        let fs = &mut *owner.filesystem;
        let state = &mut fs.state;
        // Never clone an inode table in order to avoid a wait.
        let table = Arc::get_mut(&mut state.inodes)?;
        let d = fs.mutation_delta.as_mut()?;
        let buffer = take(&mut fs.write_buffers);
        let mut other = Vec::with_capacity(buffer.len() - 1);
        let mut detach = |id| {
            let old = d.old_inodes.remove(&id).flatten().expect("validated preimage");
            let pending = std::mem::replace(table.get_mut(&id).expect("validated edit"), old);
            state.dirty_inodes.remove(&id);
            state.dirty_content.remove(&id);
            state.dirty_extent_maps.remove(&id);
            DeferredEdit { inode: id, pending, work: fs.dirty_set.detach_buffered(id),
                permit: fs.pending_permits.remove(&id).expect("validated permit") }
        };
        let first = detach(held);
        for &id in buffer.keys() {
            if id != held { other.push(detach(id)); }
        }
        fs.commit_group.dirty_ops -= writes;
        fs.commit_group.dirty_bytes -= bytes;
        let latest = std::mem::replace(&mut state.generation, through);
        let accounting = std::mem::replace(&mut state.space_accounting, d.old_space_accounting.clone());
        Some(Self { first, other, buffer, through, latest, writes, accounting, ids, funding,
            start: fs.commit_group.commit_group_start, phase_start: fs.commit_group.phase_start,
            recorded: fs.mutation_recorded_commit_group_write,
            prefix_ops: fs.commit_group.dirty_ops, prefix_bytes: fs.commit_group.dirty_bytes,
            original_count: fs.uncommitted_mutation_count,
            epoch: fs.commit_group.current_commit_group().0, forced: prefix.forced_group(),
            bases: take(&mut fs.buffered_write_base_records), space: take(&mut fs.buffered_space) })
    }

    fn restore(self, owner: &mut PoolDatasetOwner, posted: Option<&mut Flight>) -> bool {
        let Self { first, other, buffer, bases, space, funding, accounting, through, latest, writes, ids, start, phase_start, recorded,
            prefix_ops, prefix_bytes, original_count, epoch, forced } = self;
        // The moved suffix retains its original debit across both issue
        // and clean refusal. It must not be reconstructed by repricing.
        if !space.values().all(|row| owner.store.funded_at(&funding, &row.claim)) { return false; }
        let fs = &mut *owner.filesystem;
        if fs.forced_group != forced { return false; }
        let on_successor = posted.is_some();
        if let Some(flight) = posted {
            if flight.cut.schedule.current_commit_group.0 != epoch
                || epoch.checked_add(1) != Some(fs.commit_group.current_commit_group().0)
                || !owner.selecting.as_ref().is_some_and(|selection| selection.forced == forced)
            { return false; }
            let Some(mut delta) = flight.cut.delta.take() else { return false; };
            if !delta.old_extent_allocator.retain_successors(&fs.extent_allocator, &ids)
                || !fs.sync_gate.defer_dirty(&ids, CommitGroupId(flight.cut.schedule.current_commit_group.0),
                                             CommitGroupId(fs.commit_group.current_commit_group.0))
            { return false; }
            // The selected root must not inherit a rollback into the
            // projected live rows. All deferred rows are rebound below.
            delta.old_inodes.clear();
            delta.old_generation = through;
            delta.old_reclaim = None;
            delta.hosted_successor = true;
            fs.mutation_delta = Some(delta);
            let Some(selection) = owner.selecting.as_mut() else { return false; };
            selection.admitted_writes = writes;
            // Keep the original open age through selection.
            fs.commit_group.commit_group_start = start;
            fs.commit_group.phase_start = phase_start;
        }
        let Some(delta) = fs.mutation_delta.as_mut() else { return false; };
        let state = &mut fs.state;
        // A refusal is reversible only if the original epoch is intact.
        // Never reconstruct a lost predecessor by adding back suffix totals.
        if !on_successor && (fs.commit_group.phase != CommitGroupPhase::Open
            || fs.commit_group.current_commit_group().0 != epoch
            || fs.mutation_recorded_commit_group_write != recorded
            || fs.commit_group.commit_group_start != start || fs.commit_group.phase_start != phase_start
            || fs.commit_group.dirty_ops != prefix_ops || fs.commit_group.dirty_bytes != prefix_bytes
            || fs.uncommitted_mutation_count != original_count || fs.staged_checkpoint.is_none()
            || owner.selecting.is_some())
        { return false; }
        let Some(table) = Arc::get_mut(&mut state.inodes) else { return false; };
        if !fs.write_buffers.is_empty() || !fs.buffered_write_base_records.is_empty() || !fs.buffered_space.is_empty()
            || buffer.keys().any(|id| !table.contains_key(id) || delta.old_inodes.contains_key(id)
                || fs.pending_permits.contains_key(id) || fs.dirty_set.dirty_inodes.contains_key(id))
        { return false; }
        for DeferredEdit { inode, pending, work, permit } in std::iter::once(first).chain(other) {
            let Some(row) = table.get_mut(&inode) else { return false; };
            let base = std::mem::replace(row, pending);
            if delta.old_inodes.insert(inode, Some(base)).is_some() || !fs.dirty_set.attach_buffered(inode, work)
                || fs.pending_permits.insert(inode, permit).is_some() { return false; }
            state.dirty_inodes.insert(inode);
            state.dirty_content.insert(inode);
            state.dirty_extent_maps.insert(inode);
            fs.commit_group.dirty_ops += u64::from(work.buffered);
            fs.commit_group.dirty_bytes += work.bytes;
        }
        state.generation = latest;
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
    pub(super) fn post_ready_prefix(&mut self, turn: &CheckpointTurn, ready: InodeId, held: Option<InodeId>)
        -> Result<Option<Box<Flight>>>
    {
        if !self.store.can_project_filesystem(self.object_keyspace().dataset_id()) {
            return Err(FileSystemError::DirtyAdmissionDeferred);
        }
        self.post_prefix(turn, Prefix::Sync(ready), held)
    }

    pub(super) fn post_forced_prefix(&mut self, turn: &CheckpointTurn, epoch: u64)
        -> Result<Option<Box<Flight>>>
    {
        if self.isolatable_file_group() {
            if let Some(&held) = self.filesystem.write_buffers.keys().next() {
                match self.post_prefix(turn, Prefix::Forced(epoch), Some(held)) {
                    Err(FileSystemError::DirtyAdmissionDeferred) if !self.mutation_requires_reopen() => (),
                    result => return result,
                }
            }
        }
        // A no-effect refusal restores the original finite group. Never
        // widen that obligation to a different epoch or a posted root.
        if !Prefix::Forced(epoch).includes_obligation(&self.filesystem) || self.selecting.is_some() {
            self.abandon_hosted_checkpoint();
            return Err(FileSystemError::MutationRequiresReopen { operation: "restore forced close group" });
        }
        self.issue_local_barrier(FilesystemCut::live(turn), Boundary::Forced, None)
    }

    fn post_prefix(&mut self, turn: &CheckpointTurn, prefix: Prefix, held: Option<InodeId>)
        -> Result<Option<Box<Flight>>>
    {
        let parked = match held {
            Some(id) => Some(OpenSuffix::project(self, prefix, id).ok_or(FileSystemError::DirtyAdmissionDeferred)?),
            None => None,
        };
        let mut result = (|| {
            if !self.isolated_file_checkpoint() { return Err(FileSystemError::DirtyAdmissionDeferred); }
            let boundary = match prefix {
                Prefix::Sync(inode) => {
                    let Some((started, _)) = self.prepare_inode_sync(inode)? else {
                        return Err(FileSystemError::DirtyAdmissionDeferred);
                    };
                    // This reply requires the posted combined checkpoint.
                    Boundary::File { inode, started, prior: None, datasync: false }
                }
                Prefix::Forced(_) => Boundary::Forced,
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
