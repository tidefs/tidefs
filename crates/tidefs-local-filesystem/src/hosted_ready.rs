// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Select a materialized prefix of two independent overwrites. Only a
//! caller holding the Pool and the earlier-install ticket can project it.
use super::*;

// Move the entire one-entry maps. They continue to own their original
// inputs and funding even while the checkpoint encoder cannot see them.
struct LastOverwrite {
    ready: InodeId,
    held: InodeId,
    pending: InodeRecord,
    buffer: BTreeMap<InodeId, WriteBuffer>,
    bases: BTreeMap<InodeId, InodeRecord>,
    space: BTreeMap<InodeId, write_buffer_space::BufferedClaim>,
    permit: LocalAdmissionPermit,
    accounting: SpaceAccounting,
}

impl LastOverwrite {
    fn project(owner: &mut PoolDatasetOwner, ready: InodeId, held: InodeId) -> Option<Self> {
        if ready == held || !owner.store.pool().has_single_raw_checkpoint_inventory()
            || cfg!(feature = "policy-observation") {
            return None;
        }
        let fs = &mut *owner.filesystem;
        let d = fs.mutation_delta.as_mut()?;
        let state = &mut fs.state;
        let group = &mut fs.commit_group;
        let dirty = &mut fs.dirty_set;
        let bytes = *dirty.per_inode_bytes.get(&held)?;
        let ready_bytes = *dirty.per_inode_bytes.get(&ready)?;
        let total = bytes.checked_add(ready_bytes)?;
        let next = d.old_generation.checked_add(1)?;
        let last = next.checked_add(1)?;
        let exact = |set: &BTreeSet<InodeId>| set.len() == 2 && set.contains(&ready) && set.contains(&held);
        if fs.forced_group.is_some() || fs.staged_checkpoint.as_ref()?.funds_metadata_group()
            || group.phase != CommitGroupPhase::Open || group.inflight_writes != 0
            || group.dirty_ops != 2 || group.dirty_bytes != total || group.backpressure_active
            || group.staged_roots.is_some() || group.current_commit_group.0 == u64::MAX
            || fs.uncommitted_mutation_count != 1 || !fs.mutation_recorded_commit_group_write
            || dirty.metadata_ops != 4 || dirty.dirty_op_count != 6 || dirty.data_bytes != total
            || dirty.per_inode_bytes.len() != 2 || dirty.catalog_dirty || !dirty.dirty_dirs.is_empty()
            || !state.dirty_dirs.is_empty() || !exact(&dirty.dirty_inodes) || !exact(&state.dirty_inodes)
            || !exact(&state.dirty_content) || !exact(&state.dirty_extent_maps)
            || fs.buffered_space.len() != 1 || !fs.buffered_space.contains_key(&held)
            || fs.buffered_write_base_records.len() != 1 || fs.write_buffers.len() != 1
            || !fs.write_buffers.get(&held)?.contains_range(0, bytes)
            || fs.pending_permits.len() != 2 || !fs.pending_permits.contains_key(&ready)
            || !fs.pending_permits.contains_key(&held) || fs.dataset_capacity.pending_bytes() != 0
            || fs.dataset_capacity.reserved_bytes() != 0 || state.generation != last
            || d.old_inodes.len() != 2 || !d.old_directories.is_empty() || !d.removed_bindings.is_empty()
            || d.rename_orphan.is_some() || d.rename_release.is_some() || !d.old_dirty_pages.is_empty()
            || !d.old_buffered_write_base_records.is_empty() || !d.old_write_buffers.as_ref()?.is_empty()
            || !d.old_direct_replacement_maps.is_empty() || d.hosted_successor || d.old_reclaim.is_none()
            || !d.old_extent_allocator.separates_pair(ready.get(), held.get())
            || d.old_inodes.get(&held)? != fs.buffered_write_base_records.get(&held)?
            || d.old_space_accounting.has_pending_delta() || state.space_accounting.has_pending_delta()
        { return None; }
        for (id, len, version) in [(ready, ready_bytes, next), (held, bytes, last)] {
            let old = d.old_inodes.get(&id)?;
            let live = state.inodes.get(&id)?;
            if old.kind() != NodeKind::File || old.nlink != 1 || old.mode & 0o6000 != 0
                || len == 0 || len > u64::from(content_chunk_size()) || old.size != len || live.size != len
                || live.generation != old.generation || live.metadata_version != version || live.data_version != version
                || !state.committed_inode_keys.contains_key(&id) || old.data_version > d.old_generation
            { return None; }
        }
        // B's replacement is fully accounted. A's pending physical write is
        // the only remaining difference, not a reservation or quota change.
        let mut accounting = d.old_space_accounting.clone();
        accounting.counters().physical_used_bytes.checked_add(bytes)?;
        accounting.track_physical_write(bytes);
        if accounting != state.space_accounting { return None; }
        // Do not COW the inode table in order to avoid a wait.
        let table = Arc::get_mut(&mut state.inodes)?;
        let pending = std::mem::replace(table.get_mut(&held)?, d.old_inodes.remove(&held)?);
        state.generation = next;
        state.space_accounting = d.old_space_accounting.clone();
        state.dirty_inodes.remove(&held);
        state.dirty_content.remove(&held);
        state.dirty_extent_maps.remove(&held);
        dirty.forget_inode(held);
        // Each native write records the inode version, data and the
        // subsequent VFS timestamp update. Move all three dirty events.
        dirty.metadata_ops -= 2;
        dirty.dirty_op_count -= 3;
        group.dirty_ops -= 1;
        group.dirty_bytes -= bytes;
        Some(Self { ready, held, pending, accounting,
            buffer: take(&mut fs.write_buffers), bases: take(&mut fs.buffered_write_base_records),
            space: take(&mut fs.buffered_space),
            permit: fs.pending_permits.remove(&held).expect("checked held permit"),
        })
    }

    fn restore(self, fs: &mut FilesystemDatasetEngine, posted: Option<&mut Flight>) -> bool {
        let Self { ready, held, pending, accounting, buffer, bases, space, permit } = self;
        let version = pending.data_version;
        let bytes = pending.size;
        let state = &mut fs.state;
        let Some(table) = Arc::get_mut(&mut state.inodes) else { return false; };
        let Some(row) = table.get_mut(&held) else { return false; };
        let base = std::mem::replace(row, pending);
        state.generation = version;
        state.space_accounting = accounting;
        state.dirty_inodes.insert(held);
        state.dirty_content.insert(held);
        state.dirty_extent_maps.insert(held);
        fs.dirty_set.record_metadata_op(held);
        fs.dirty_set.record_data_write(held, bytes);
        fs.dirty_set.record_metadata_op(held);
        fs.write_buffers = buffer;
        fs.buffered_write_base_records = bases;
        fs.buffered_space = space;
        if fs.pending_permits.insert(held, permit).is_some() || !fs.commit_group.record_write(bytes) {
            return false;
        }
        fs.mutation_recorded_commit_group_write = true;
        if let Some(flight) = posted {
            // No rename or other tail. Its undo has served its only reader
            // (the encoder); move the remaining inode into the open group.
            let Some(mut delta) = flight.cut.delta.take() else { return false; };
            if !delta.old_extent_allocator.keep_successor(&fs.extent_allocator, ready.get(), held.get())
                || !fs.sync_gate.defer_dirty(held.get(), CommitGroupId(flight.cut.schedule.current_commit_group.0),
                                             CommitGroupId(fs.commit_group.current_commit_group.0))
            { return false; }
            delta.old_inodes.remove(&ready);
            delta.old_generation = version - 1;
            delta.old_reclaim = None;
            delta.hosted_successor = true;
            fs.mutation_delta = Some(delta);
        }
        let Some(delta) = fs.mutation_delta.as_mut() else { return false; };
        delta.old_inodes.insert(held, base).is_none()
    }
}

impl PoolDatasetOwner {
    pub(super) fn post_ready_prefix(&mut self, turn: &CheckpointTurn, ready: InodeId, held: Option<InodeId>)
        -> Result<Option<Box<Flight>>>
    {
        let parked = match held {
            Some(id) => Some(LastOverwrite::project(self, ready, id).ok_or(FileSystemError::DirtyAdmissionDeferred)?),
            None => None,
        };
        let mut result = (|| {
            if !self.isolated_root_checkpoint() { return Err(FileSystemError::DirtyAdmissionDeferred); }
            let Some((started, prior)) = self.prepare_inode_sync(ready)? else {
                return Err(FileSystemError::DirtyAdmissionDeferred);
            };
            self.issue_local_barrier(turn, Boundary::File { inode: ready, started, prior, datasync: false })
        })();
        if let Some(prior) = parked {
            let posted = result.as_mut().ok().and_then(Option::as_deref_mut);
            if !prior.restore(&mut self.filesystem, posted) || matches!(result, Ok(None)) {
                self.abandon_hosted_checkpoint();
                return Err(FileSystemError::MutationRequiresReopen { operation: "restore projected overwrite" });
            }
        }
        result
    }
}
