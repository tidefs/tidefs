// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Exercise native replacement edits and their publication boundary without
//! a FUSE session, a service registration or a timing-dependent fault.

use super::*;
use tidefs_vfs_engine::{LocalRename, RenameParent};

pub(super) fn open(root: &std::path::Path, policy: RecoveryPolicy) -> LocalFileSystem {
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        root,
        &[root.join("member.img")],
        "tidefs",
        PoolRedundancyPolicy::default(),
        StoreOptions::default(),
        RootAuthenticationKey::demo_key(),
        policy,
    )
    .unwrap();
    fs.stop_background_scheduler();
    fs
}

pub(super) fn seeded() -> (tempfile::TempDir, LocalFileSystem) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::File::create(dir.path().join("member.img")).unwrap().set_len(64 << 20).unwrap();
    let mut fs = open(dir.path(), RecoveryPolicy::default());
    fs.set_auto_commit(false).unwrap();
    fs.create_dir("/left", 0o750).unwrap();
    fs.create_dir("/right", 0o750).unwrap();
    fs.create_file("/left/source", 0o640).unwrap();
    fs.create_file("/right/victim", 0o600).unwrap();
    fs.sync_all().unwrap();
    (dir, fs)
}

fn replacement(fs: &LocalFileSystem) -> LocalRename {
    let left = fs.stat("/left").unwrap();
    let right = fs.stat("/right").unwrap();
    let source = fs.stat("/left/source").unwrap();
    let victim = fs.stat("/right/victim").unwrap();
    LocalRename {
        parents: Some([
            RenameParent::from(&left.to_inode_attr()),
            RenameParent::from(&right.to_inode_attr()),
        ]),
        old_parent: left.inode_id,
        new_parent: right.inode_id,
        old_path: "/left/source".into(),
        new_path: "/right/victim".into(),
        source: vfs_engine_impl::rename_binding(&source),
        target: Some(vfs_engine_impl::rename_binding(&victim)),
        retain: Some(victim.inode_id),
        flags: 0,
    }
}

fn stage(fs: &mut LocalFileSystem, edit: &LocalRename) -> rename_undo::RenameUndo {
    let mut undo = None;
    fs.apply_rename(
        &edit.old_path, &edit.new_path, vfs_engine_impl::rename_flags(edit.flags).unwrap(),
        edit.retain, Some(edit), Some(&mut undo),
    ).unwrap();
    let victim = edit.target.unwrap().inode_id;
    assert_eq!(fs.stat(&edit.new_path).unwrap().inode_id, edit.source.inode_id);
    let delta = fs.filesystem.mutation_delta.as_ref().unwrap();
    assert_eq!(delta.rename_orphan, edit.retain);
    if edit.retain.is_some() {
        assert_eq!(fs.get_inode_by_id(victim).unwrap().nlink, 0);
        assert_eq!(delta.rename_release, None);
    } else {
        assert_eq!(delta.rename_release, Some(victim));
        assert!(fs.get_inode_by_id(victim).is_none());
        assert!(!fs.state.known_inode_ids.contains(&victim));
        assert!(!fs.state.committed_inode_keys.contains_key(&victim));
        assert!(!fs.state.extent_maps.lock().unwrap().contains_key(&victim));
    }
    assert!(fs.filesystem.orphan_index.lock().unwrap().is_empty());
    assert!(!fs.store.pool().raw_primary_store().contains_key(fs.object_keyspace().orphan_index()));
    // Same counter boundary as select_rename. Use the ordinary mounted
    // issuer below so these tests need neither a provider nor a held turn.
    fs.filesystem.uncommitted_mutation_count = 0;
    undo.expect("native overwrite must capture its own savepoint")
}

fn assert_predecessor(fs: &LocalFileSystem, edit: &LocalRename, accepted: InodeId) {
    assert_eq!(fs.stat("/left/accepted").unwrap().inode_id, accepted);
    assert_eq!(vfs_engine_impl::rename_binding(&fs.stat(&edit.old_path).unwrap()), edit.source);
    let original = fs.stat(&edit.new_path).unwrap();
    assert_eq!(Some(vfs_engine_impl::rename_binding(&original)), edit.target);
    assert_eq!(original.nlink, 1);
    assert!(fs.filesystem.orphan_index.lock().unwrap().is_empty());
    assert!(!fs.store.pool().raw_primary_store().contains_key(fs.object_keyspace().orphan_index()));
}

fn refuse_and_restore(fs: &mut LocalFileSystem, edit: &LocalRename, undo: rename_undo::RenameUndo) {
    // Take remaining physical credit only AFTER admission and capture.
    // Fail before root selection, not during the initial path checks.
    let mut sibling = fs.store.payload_claim();
    let free = fs.store.physical_capacity().unwrap().available_bytes;
    assert!(free > 0);
    sibling.replace(&fs.store, free, free).unwrap();
    let error = fs.do_commit().unwrap_err();
    assert!(matches!(&error,
        FileSystemError::Store(StoreError::NoSpace)
        | FileSystemError::PoolRuntime(tidefs_pool_runtime::PoolRuntimeError::Store(StoreError::NoSpace))
        | FileSystemError::PoolRuntime(tidefs_pool_runtime::PoolRuntimeError::PhysicalNoSpace { .. })
    ), "expected checkpoint refusal, got {error:?}");
    assert!(!fs.mutation_requires_reopen() && !error.keeps_live_state_on_error());
    undo.restore(&mut fs.filesystem, edit).expect("intact rename savepoint");
    assert_eq!(sibling.reserved_bytes(), free);
    drop(sibling);
}

#[test]
fn retaining_rename_clean_refusal_restores_just_its_edit_and_preserves_older_dirty_parent() {
    let (dir, mut fs) = seeded();
    let root = fs.selected_current_root_summary().unwrap();
    // Deliberately dirty one of the *same* parents. Restoring the whole
    // transaction would silently lose this previously accepted name.
    let accepted = fs.create_file("/left/accepted", 0o600).unwrap().inode_id;
    let edit = replacement(&fs);
    let generation = fs.filesystem.state.generation;
    let mutations = fs.filesystem.uncommitted_mutation_count;
    let dirty = fs.filesystem.state.dirty_inodes.clone();
    let dirs = fs.filesystem.state.dirty_dirs.clone();
    let group = &fs.filesystem.commit_group;
    let pending = (group.current_commit_group, group.dirty_bytes, group.dirty_ops);
    assert!(mutations > 0 && dirs.contains(&edit.old_parent));
    assert!(!dirs.contains(&edit.new_parent));
    let undo = stage(&mut fs, &edit);
    refuse_and_restore(&mut fs, &edit, undo);
    assert_eq!(fs.selected_committed_root_summary().unwrap(), root);
    assert_predecessor(&fs, &edit, accepted);
    assert_eq!(fs.filesystem.mutation_delta.as_ref().unwrap().rename_orphan, None);
    assert_eq!(fs.filesystem.state.generation, generation);
    assert_eq!(fs.filesystem.uncommitted_mutation_count, mutations);
    assert_eq!(fs.filesystem.state.dirty_inodes, dirty);
    assert_eq!(fs.filesystem.state.dirty_dirs, dirs);
    let group = &fs.filesystem.commit_group;
    assert_eq!((group.current_commit_group, group.dirty_bytes, group.dirty_ops), pending);
    // Commit only the earlier work. A restored live lookup alone would
    // not catch a lost dirty index or a leaked proposal on the next cut.
    fs.sync_all().unwrap();
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    let recovered = open(dir.path(), RecoveryPolicy::ReadOnly);
    assert_predecessor(&recovered, &edit, accepted);
}

#[test]
fn retaining_rename_promotes_only_the_displaced_inode_on_selection() {
    let (dir, mut fs) = seeded();
    let root = fs.selected_current_root_summary().unwrap();
    let edit = replacement(&fs);
    let victim = edit.retain.unwrap();
    let _undo = stage(&mut fs, &edit);
    let key = fs.object_keyspace().orphan_index();
    assert!(matches!(fs.orphan_publication().unwrap(), OrphanPublication::SelectedRows));
    fs.do_commit().unwrap();
    assert_ne!(fs.selected_current_root_summary().unwrap(), root);
    assert!(fs.filesystem.mutation_delta.is_none());
    assert!(fs.stat(&edit.old_path).is_err());
    assert_eq!(fs.stat(&edit.new_path).unwrap().inode_id, edit.source.inode_id);
    assert_eq!(fs.get_inode_by_id(victim).unwrap().nlink, 0);
    let index = fs.filesystem.orphan_index.lock().unwrap();
    assert_eq!(index.collect_inode_ids(), vec![victim.get()]);
    assert!(!index.has_pending());
    assert!(!index.is_dirty());
    drop(index);
    assert!(fs.store.pool().can_project_absent_data(key).unwrap());
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    let read = open(dir.path(), RecoveryPolicy::ReadOnly);
    assert_eq!(read.orphan_index.lock().unwrap().collect_inode_ids(), vec![victim.get()]);
    assert_eq!(read.get_inode_by_id(victim).unwrap().nlink, 0);
    assert_eq!(read.stat(&edit.new_path).unwrap().inode_id, edit.source.inode_id);
    assert!(read.store.pool().can_project_absent_data(key).unwrap());
    drop(read);
    let recovered = open(dir.path(), RecoveryPolicy::default());
    assert!(!recovered.inode_id_is_allocated(victim));
    assert!(recovered.lookup_extents(victim.get(), 0, u64::MAX).is_empty());
    assert_eq!(recovered.stat(&edit.new_path).unwrap().inode_id, edit.source.inode_id);
    assert!(recovered.orphan_index.lock().unwrap().is_empty());
    assert!(recovered.store.pool().can_project_absent_data(key).unwrap());
}

#[test]
fn orphan_projection_does_not_replace_a_damaged_receipted_log() {
    use std::os::unix::fs::FileExt;
    let (dir, mut fs) = seeded();
    let key = fs.object_keyspace().orphan_index();
    let parent = replacement(&fs).new_parent;
    fs.unlink_child_by_inode(parent, b"victim", "/right/victim", true).unwrap();
    fs.do_commit().unwrap();
    let body = fs.orphan_index.lock().unwrap().encode_log();
    assert!(fs.store.pool().can_project_absent_data(key).unwrap());
    // Simulate an existing pair after a topology transition. Use a real
    // Pool placement rather than just changing the in-memory index.
    fs.store.pool_mut().put(DeviceIoClass::Data, key, &body).unwrap();
    fs.store.pool_mut().sync_all().unwrap();
    assert!(!fs.store.pool().can_project_absent_data(key).unwrap());
    assert!(matches!(fs.orphan_publication().unwrap(), OrphanPublication::Guarded));
    let pair = fs.store.pool().raw_receipt_identity(DeviceIoClass::Data, key).unwrap();
    fs.do_commit().unwrap();
    assert_eq!(fs.store.pool().raw_receipt_identity(DeviceIoClass::Data, key), Some(pair));
    let loc = fs.store.pool().raw_primary_store().location_of(key).unwrap();
    let member = std::fs::OpenOptions::new().write(true).open(dir.path().join("member.img")).unwrap();
    member.write_all_at(&[body[0] ^ 1], loc.payload_offset).unwrap();
    member.sync_all().unwrap();
    fs.create_file("/other", 0o600).unwrap();
    assert!(fs.do_commit().is_err());
    assert!(fs.mutation_requires_reopen());
    assert_eq!(fs.store.pool().raw_primary_store().location_of(key), Some(loc));
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
}

#[test]
fn orphan_projection_has_no_single_frame_limit_or_single_file_assumption() {
    let (dir, mut fs) = seeded();
    let key = fs.object_keyspace().orphan_index();
    let mut ids = Vec::new();
    // More rows than the old protected 4096-byte log frame could hold.
    for i in 0..104 {
        let name = format!("held-{i}");
        let path = format!("/{name}");
        ids.push(fs.create_file(&path, 0o600).unwrap().inode_id.get());
        fs.unlink_child_by_inode(ROOT_INODE_ID, name.as_bytes(), &path, true).unwrap();
    }
    fs.sync_all().unwrap();
    ids.sort_unstable();
    assert_eq!(fs.orphan_index.lock().unwrap().collect_inode_ids(), ids);
    assert!(fs.store.pool().can_project_absent_data(key).unwrap());
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    let read = open(dir.path(), RecoveryPolicy::ReadOnly);
    assert_eq!(read.orphan_index.lock().unwrap().collect_inode_ids(), ids);
    assert!(!read.orphan_index.lock().unwrap().is_dirty());
    assert!(read.store.pool().can_project_absent_data(key).unwrap());
    drop(read);
    let recovered = open(dir.path(), RecoveryPolicy::default());
    assert!(recovered.orphan_index.lock().unwrap().is_empty());
    for raw in ids { assert!(!recovered.inode_id_is_allocated(InodeId::new(raw))); }
    assert!(recovered.store.pool().can_project_absent_data(key).unwrap());
}

fn closed_replacement(fs: &mut LocalFileSystem) -> (LocalRename, Vec<u8>) {
    fs.enable_idle_reclaim();
    let mut bytes = vec![0x37; 2 * content_chunk_size() as usize];
    bytes[content_chunk_size() as usize..].fill(0xa6);
    fs.write_file("/right/victim", 0, &bytes).unwrap();
    fs.write_file("/left/source", 0, b"winner").unwrap();
    fs.sync_all().unwrap();
    // Older unselected work, not part of this rename's savepoint.
    fs.create_file("/left/accepted", 0o600).unwrap();
    let mut edit = replacement(fs);
    edit.retain = None;
    assert_eq!(edit.target.unwrap().nlink, 1);
    (edit, bytes)
}

pub(super) fn queue_rows(fs: &LocalFileSystem) -> std::collections::BTreeMap<ReclaimObjectKey, ReclaimQueueEntry> {
    fs.reclaim_queue.lock().unwrap().entries().into_iter().collect()
}

pub(super) fn committed_map(fs: &LocalFileSystem, id: InodeId) -> Vec<u8> {
    let mut bytes = Vec::new();
    fs.state.extent_maps.lock().unwrap().get(&id).expect("victim extent map")
        .serialize(&mut bytes).unwrap();
    bytes
}

#[test]
fn closed_last_link_refusal_restores_bytes_bindings_and_only_its_own_reclaim_rows() {
    let (dir, mut fs) = seeded();
    let (edit, bytes) = closed_replacement(&mut fs);
    let victim = edit.target.unwrap().inode_id;
    let accepted = fs.stat("/left/accepted").unwrap().inode_id;
    let root = fs.selected_committed_root_summary().unwrap();
    let extents = fs.lookup_extents(victim.get(), 0, u64::MAX);
    assert!(!extents.is_empty());
    let map = committed_map(&fs, victim);
    let inode_key = fs.state.committed_inode_keys.get(&victim).copied().unwrap();
    let birth = fs.state.last_extent_map_write_tx.get(&victim).copied();
    let used = fs.state.space_accounting.projected_counters_after_pending().logical_used_bytes;
    let dirty = fs.state.dirty_extent_maps.clone();
    // An earlier edit can already owe a decrement of the compatibility
    // key. A savepoint must not delete it just because the keys match.
    let prior = ReclaimObjectKey(*fs.object_keyspace().content(victim, 0).as_bytes());
    let row = ReclaimQueueEntry::new(prior, -1, ReclaimQueueFamily::Extent);
    let inserted = fs.reclaim_queue.lock().unwrap().insert(row);
    let before = queue_rows(&fs);
    assert_eq!(before.get(&prior), Some(&row));
    let undo = stage(&mut fs, &edit);
    assert_eq!(fs.lookup_extents(victim.get(), 0, u64::MAX), extents);
    assert!(fs.state.space_accounting.projected_counters_after_pending().logical_used_bytes < used);
    assert!(queue_rows(&fs).len() > before.len());
    refuse_and_restore(&mut fs, &edit, undo);

    assert_eq!(fs.selected_committed_root_summary().unwrap(), root);
    assert_predecessor(&fs, &edit, accepted);
    let delta = fs.filesystem.mutation_delta.as_ref().unwrap();
    assert_eq!(delta.rename_release, None);
    assert!(!delta.removed_bindings.contains_key(&victim));
    assert_eq!(queue_rows(&fs), before);
    assert_eq!(fs.state.committed_inode_keys[&victim], inode_key);
    assert_eq!(fs.state.last_extent_map_write_tx.get(&victim).copied(), birth);
    assert_eq!(fs.state.dirty_extent_maps, dirty);
    assert_eq!(committed_map(&fs, victim), map);
    assert_eq!(fs.lookup_extents(victim.get(), 0, u64::MAX), extents);
    assert_eq!(fs.state.space_accounting.projected_counters_after_pending().logical_used_bytes, used);
    assert_eq!(fs.read_file(&edit.new_path).unwrap(), bytes);
    // The overlap fixture is not itself a real deletion. Do not select
    // a synthetic decrement against a live file when committing the retry.
    if inserted {
        assert!(fs.reclaim_queue.lock().unwrap().delete(&prior));
    }
    fs.sync_all().unwrap();
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    let recovered = open(dir.path(), RecoveryPolicy::ReadOnly);
    assert_predecessor(&recovered, &edit, accepted);
    assert_eq!(recovered.read_file(&edit.new_path).unwrap(), bytes);
    assert_eq!(recovered.lookup_extents(victim.get(), 0, u64::MAX), extents);
}

#[test]
fn closed_last_link_selection_retires_the_victim_allocator_and_keeps_reclaim_debt() {
    let (dir, mut fs) = seeded();
    let (edit, bytes) = closed_replacement(&mut fs);
    let victim = edit.target.unwrap().inode_id;
    let record = fs.committed_inode_record(victim).unwrap();
    assert_eq!(fs.read_file(&edit.new_path).unwrap(), bytes);
    let accepted = fs.stat("/left/accepted").unwrap().inode_id;
    let root = fs.selected_committed_root_summary().unwrap();
    let extents = fs.lookup_extents(victim.get(), 0, u64::MAX);
    assert!(!extents.is_empty());
    let source = fs.lookup_extents(edit.source.inode_id.get(), 0, u64::MAX);
    let mut expected = queue_rows(&fs);
    let keys = fs.object_keyspace();
    let mut nominate = |key: ObjectKey, family| {
        let key = ReclaimObjectKey(*key.as_bytes());
        expected.entry(key).or_insert_with(|| ReclaimQueueEntry::new(key, -1, family));
    };
    nominate(keys.inode(victim), ReclaimQueueFamily::InodeTombstone);
    nominate(keys.content(victim, 0), ReclaimQueueFamily::Extent);
    nominate(keys.content(victim, record.data_version), ReclaimQueueFamily::Extent);
    let ContentLayout::Chunked(manifest) = fs.mounted_content_reader().read_layout(victim, &record).unwrap() else {
        panic!("expected a two-chunk victim");
    };
    assert_eq!(manifest.chunks.len(), 2);
    for chunk in manifest.chunks {
        assert!(!chunk.is_hole());
        nominate(keys.content_chunk(victim, chunk.data_version, chunk.chunk_index), ReclaimQueueFamily::Extent);
    }
    let _undo = stage(&mut fs, &edit);
    assert_eq!(queue_rows(&fs), expected);
    assert_eq!(fs.lookup_extents(victim.get(), 0, u64::MAX), extents);
    assert_eq!(fs.selected_committed_root_summary().unwrap(), root);
    fs.do_commit().unwrap();
    assert_ne!(fs.selected_current_root_summary().unwrap(), root);
    assert!(fs.filesystem.mutation_delta.is_none());
    assert!(fs.lookup_extents(victim.get(), 0, u64::MAX).is_empty());
    assert_eq!(fs.lookup_extents(edit.source.inode_id.get(), 0, u64::MAX), source);
    // Selection may add its own metadata retirement; it cannot lose
    // the older queue or any of the victim's exact decrement keys.
    let selected = queue_rows(&fs);
    for (key, entry) in expected {
        assert_eq!(selected.get(&key), Some(&entry));
    }
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    let recovered = open(dir.path(), RecoveryPolicy::ReadOnly);
    assert_eq!(recovered.stat("/left/accepted").unwrap().inode_id, accepted);
    assert!(recovered.stat(&edit.old_path).is_err());
    assert_eq!(recovered.stat(&edit.new_path).unwrap().inode_id, edit.source.inode_id);
    assert_eq!(recovered.read_file(&edit.new_path).unwrap(), b"winner");
    assert!(!recovered.state.known_inode_ids.contains(&victim));
    assert!(recovered.lookup_extents(victim.get(), 0, u64::MAX).is_empty());
    assert!(recovered.orphan_index.lock().unwrap().is_empty());
    assert_eq!(queue_rows(&recovered), selected);
}
