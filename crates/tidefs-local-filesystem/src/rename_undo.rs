// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Undo for one native rename, including a removed last link. The normal
//! transaction delta belongs to every earlier edit in this group; it
//! cannot stand in for the state just before this particular rename.
use super::*;

// A rename of a retained inode cannot change its allocation, xattrs or
// data. Do not copy any of those (or a whole directory) for a savepoint.
struct Attr {
    id: InodeId,
    size: u64,
    nlink: u32,
    version: u64,
    data: u64,
    subtree: u64,
    dir: u64,
    time: PosixTimeRecord,
    inode_dirty: bool,
    dir_dirty: bool,
    work: Option<crate::writeback::InodeWork>,
    dir_tracked: bool,
    inode_captured: bool,
    dir_captured: bool,
}

impl Attr {
    fn capture(fs: &FilesystemDatasetEngine, id: InodeId) -> Option<Self> {
        let record = fs.state.inodes.get(&id)?;
        let delta = fs.mutation_delta.as_ref();
        Some(Self { id, size: record.size, nlink: record.nlink, version: record.metadata_version,
            data: record.data_version, subtree: record.subtree_rev, dir: record.dir_rev,
            time: record.posix_time, inode_dirty: fs.state.dirty_inodes.contains(&id),
            dir_dirty: fs.state.dirty_dirs.contains(&id), work: fs.dirty_set.dirty_inodes.get(&id).copied(),
            dir_tracked: fs.dirty_set.dirty_dirs.contains(&id),
            inode_captured: delta.is_some_and(|delta| delta.old_inodes.contains_key(&id)),
            dir_captured: delta.is_some_and(|delta| delta.old_directories.contains_key(&id)),
        })
    }

    fn restore(self, fs: &mut FilesystemDatasetEngine) -> Option<()> {
        let id = self.id;
        let record = Arc::make_mut(&mut fs.state.inodes).get_mut(&id)?;
        if let Some(changes) = fs.state.change_streams.get_mut(&id) {
            // Exactly the removals and insertions made by this edit.
            while changes.last_key_value().is_some_and(|(&rev, _)| rev > self.dir) {
                changes.pop_last();
            }
        }
        record.size = self.size;
        record.nlink = self.nlink;
        record.metadata_version = self.version;
        record.data_version = self.data;
        record.subtree_rev = self.subtree;
        record.dir_rev = self.dir;
        record.posix_time = self.time;
        fs.inode_cache.borrow_mut().invalidate(id);
        if self.inode_dirty { fs.state.dirty_inodes.insert(id); }
        else { fs.state.dirty_inodes.remove(&id); }
        if !self.dir_dirty { fs.state.dirty_dirs.remove(&id); }
        if let Some(row) = self.work { fs.dirty_set.dirty_inodes.insert(id, row); }
        else { fs.dirty_set.dirty_inodes.remove(&id); }
        if !self.dir_tracked { fs.dirty_set.dirty_dirs.remove(&id); }
        let delta = fs.mutation_delta.as_mut()?;
        if !self.inode_captured { delta.old_inodes.remove(&id); }
        if !self.dir_captured { delta.old_directories.remove(&id); }
        Some(())
    }
}

struct Entry {
    inode_id: InodeId,
    generation: Generation,
    facets: tidefs_types_vfs_core::NodeFacets,
    mode: u32,
}

impl From<&NamespaceEntry> for Entry {
    fn from(entry: &NamespaceEntry) -> Self {
        Self { inode_id: entry.inode_id, generation: entry.generation, facets: entry.facets, mode: entry.mode }
    }
}

impl Entry {
    fn restore(self, dir: &mut DirectoryTable, name: &[u8]) {
        dir.insert(name.to_vec(), NamespaceEntry { name: name.to_vec(), inode_id: self.inode_id,
            generation: self.generation, facets: self.facets, mode: self.mode });
    }
}

pub(super) struct RenameUndo {
    parents: [InodeId; 2],
    entries: (Entry, Option<Entry>),
    attrs: [Option<Attr>; 4],
    generation: u64,
    recorded: bool,
    operations: u64,
    pressure: bool,
    mutations: u64,
    metadata: u64,
    dirty: u64,
    previous_delta: bool,
    release: Option<Release>,
}

impl RenameUndo {
    pub(super) fn capture(fs: &FilesystemDatasetEngine, parents: [InodeId; 2],
        source: &NamespaceEntry, victim: Option<&NamespaceEntry>) -> Option<Self>
    {
        let [a, b] = parents;
        // Never allow a saturated change-stream revision to overwrite an
        // earlier row. Parent revisions advance at most four times here.
        if parents.iter().any(|id| fs.state.inodes.get(id).is_none_or(|r| r.dir_rev > u64::MAX - 4)
            || !fs.state.directories.contains_key(id)) { return None; }
        let attrs = [Some(Attr::capture(fs, a)?),
            if a == b { None } else { Some(Attr::capture(fs, b)?) },
            Some(Attr::capture(fs, source.inode_id)?),
            match victim { Some(entry) => Some(Attr::capture(fs, entry.inode_id)?), None => None }];
        if victim.is_some_and(|entry| fs.mutation_delta.as_ref()
            .is_some_and(|d| d.removed_bindings.contains_key(&entry.inode_id))) { return None; }
        Some(Self { parents, attrs, release: None, entries: (source.into(), victim.map(Entry::from)),
            generation: fs.state.generation, recorded: fs.mutation_recorded_commit_group_write,
            operations: fs.commit_group.dirty_ops, pressure: fs.commit_group.backpressure_active,
            mutations: fs.uncommitted_mutation_count, metadata: fs.dirty_set.metadata_ops,
            dirty: fs.dirty_set.dirty_op_count, previous_delta: fs.mutation_delta.is_some() })
    }

    #[cfg(target_os = "linux")]
    pub(super) fn restore(self, fs: &mut FilesystemDatasetEngine, edit: &tidefs_vfs_engine::LocalRename) -> Option<()> {
        let [a, b] = self.parents;
        let old = edit.old_path.rsplit('/').next()?.as_bytes();
        let new = edit.new_path.rsplit('/').next()?.as_bytes();
        let dirs = Arc::make_mut(&mut fs.state.directories);
        self.entries.0.restore(dirs.get_mut(&a)?, old);
        let dst = dirs.get_mut(&b)?;
        if let Some(victim) = self.entries.1 { victim.restore(dst, new); } else { dst.remove(new); }
        if let Some(release) = self.release { release.restore(fs)?; }
        for attr in self.attrs.into_iter().flatten() { attr.restore(fs)?; }
        fs.state.generation = self.generation;
        fs.mutation_recorded_commit_group_write = self.recorded;
        fs.commit_group.dirty_ops = self.operations;
        fs.commit_group.backpressure_active = self.pressure;
        fs.uncommitted_mutation_count = self.mutations;
        fs.dirty_set.metadata_ops = self.metadata;
        fs.dirty_set.dirty_op_count = self.dirty;
        fs.mutation_delta.as_mut()?.rename_orphan = None;
        if !self.previous_delta { fs.mutation_delta = None; }
        Some(())
    }
}

/// The exact victim is moved, not copied. The selected allocator map is
/// still live while this decision is reversible. Queue rows unique to the
/// candidate double as their own undo keys; never retract an older row.
struct Release {
    record: InodeRecord,
    directory: Option<DirectoryTable>,
    content_dirty: bool,
    map_dirty: bool,
    uncommitted_map: Option<tidefs_extent_map::ExtentMap>,
    accounting: SpaceAccounting,
    capacity: DatasetCapacitySnapshot,
    nominations: Vec<ReclaimQueueEntry>,
    tombstone: Option<ReclaimObjectKey>,
}

impl RenameUndo {
    pub(super) fn withdraw(&mut self, owner: &mut PoolDatasetOwner, record: InodeRecord) {
        let id = record.inode_id;
        let accounting = owner.filesystem.state.space_accounting.clone();
        let capacity = owner.filesystem.dataset_capacity.snapshot_for_rollback();
        let (mut nominations, mut tombstone) = if record.kind() == NodeKind::Dir {
            (Vec::new(), None)
        } else {
            owner.account_final_inode_release(&record);
            (owner.inode_release_nominations(&record, true),
                Some(ReclaimObjectKey(*owner.object_keyspace().inode(id).as_bytes())))
        };
        let fs = &mut *owner.filesystem;
        {
            let mut queue = fs.reclaim_queue.lock().unwrap();
            nominations.retain(|row| queue.get(&row.object_key).is_none() && queue.insert(*row));
            tombstone = tombstone.filter(|key| queue.get(key).is_none()
                && queue.insert(ReclaimQueueEntry::new(*key, -1, ReclaimQueueFamily::InodeTombstone)));
        }
        let delta = fs.mutation_delta.as_mut().expect("tracked rename");
        delta.rename_release = Some(id);
        let state = &mut fs.state;
        let record = Arc::make_mut(&mut state.inodes).remove(&id).expect("captured live victim");
        let directory = Arc::make_mut(&mut state.directories).remove(&id);
        let content_dirty = state.dirty_content.remove(&id);
        let map_dirty = state.dirty_extent_maps.remove(&id);
        state.dirty_inodes.remove(&id);
        state.known_inode_ids.remove(&id);
        let mut extent = state.extent_maps.lock().unwrap().remove(&id);
        if let Some(inode) = state.committed_inode_keys.remove(&id) {
            delta.removed_bindings.insert(id, RemovedMetadataBinding {
                inode, directory: state.committed_directory_keys.remove(&id),
                extent_birth: state.last_extent_map_write_tx.remove(&id), extent: extent.take(),
            });
        } else {
            fs.metadata_base = None;
        }
        self.release = Some(Release { record, directory, content_dirty, map_dirty,
            uncommitted_map: extent, accounting, capacity, nominations, tombstone });
        fs.inode_cache.borrow_mut().invalidate(id);
    }
}

impl Release {
    fn restore(self, fs: &mut FilesystemDatasetEngine) -> Option<()> {
        let id = self.record.inode_id;
        let delta = fs.mutation_delta.as_mut()?;
        if delta.rename_release.take() != Some(id) { return None; }
        let state = &mut fs.state;
        Arc::make_mut(&mut state.inodes).insert(id, self.record);
        if let Some(table) = self.directory { Arc::make_mut(&mut state.directories).insert(id, table); }
        state.known_inode_ids.insert(id);
        if self.content_dirty { state.dirty_content.insert(id); }
        if self.map_dirty { state.dirty_extent_maps.insert(id); }
        let extent = if let Some(binding) = delta.removed_bindings.remove(&id) {
            state.committed_inode_keys.insert(id, binding.inode);
            if let Some(key) = binding.directory { state.committed_directory_keys.insert(id, key); }
            if let Some(birth) = binding.extent_birth { state.last_extent_map_write_tx.insert(id, birth); }
            binding.extent
        } else { self.uncommitted_map };
        if let Some(map) = extent { state.extent_maps.lock().unwrap().insert(id, map); }
        fs.dataset_capacity.restore_from_snapshot(&self.capacity);
        state.space_accounting = self.accounting;
        let mut queue = fs.reclaim_queue.lock().unwrap();
        for row in self.nominations {
            if queue.get(&row.object_key) != Some(row) || !queue.delete(&row.object_key) { return None; }
        }
        if let Some(key) = self.tombstone {
            if queue.get(&key) != Some(ReclaimQueueEntry::new(key, -1, ReclaimQueueFamily::InodeTombstone))
                || !queue.delete(&key) { return None; }
        }
        Some(())
    }
}
