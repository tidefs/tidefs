// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Use the same raw Pool, VFS staging calls and checkpoint identity as the
//! mounted publisher. Compare before either writer can select a transaction.
use super::*;
use crate::hosted_rename_tests::{open, seeded};
use crate::vfs_engine_impl::VfsLocalFileSystem as Vfs;
use crate::{IntentLogReplyState, LocalFileSystem, MountedCommitAttempt, PreparedMountedCheckpoint, RecoveryPolicy};
use tidefs_types_vfs_core::{SetAttr, FATTR_MTIME, ROOT_INODE_ID};
use tidefs_vfs_engine::{LocalCreate, RenameParent};

fn create(fs: &mut LocalFileSystem, name: &str) -> InodeId {
    let edit = LocalCreate {
        requested_parent: ROOT_INODE_ID,
        parent: RenameParent::from(&fs.stat("/").unwrap().to_inode_attr()),
        parent_path: "/".into(), path: format!("/{name}"),
        mode: 0o600, flags: 0, uid: 0, gid: 0, umask: 0,
    };
    let (id, _, intent) = Vfs::stage_local_create(fs, &edit).unwrap();
    assert_eq!(intent, IntentLogReplyState::Refused);
    fs.charge_mutation();
    id
}

fn stamp(fs: &mut LocalFileSystem, id: InodeId) {
    let mut time = SetAttr::new();
    time.valid = FATTR_MTIME;
    time.mtime_ns = 1_600_000_000_987_654_321;
    assert_eq!(Vfs::stage_metadata_setattr(fs, id, &time).unwrap(), Some(IntentLogReplyState::Refused));
    fs.charge_mutation();
}

fn edits<'a>(fs: &'a LocalFileSystem, attempt: &'a MountedCommitAttempt, checkpoint: &PreparedMountedCheckpoint)
    -> FilesystemCheckpointEdits<'a>
{
    match attempt.identity(checkpoint.transaction_id, checkpoint.intent_fold, checkpoint.predecessor,
        fs.filesystem.mutation_delta.as_ref(), CheckpointPurpose::Ordinary)
    {
        TransactionIdentity::InPlaceRingSuccessor(_, edits) => edits,
        _ => panic!("lost the selected predecessor during creation, timestamping or writeback"),
    }
}

#[test]
fn vfs_birth_through_refusal_and_retry_matches_full_checkpoint_exactly() {
    let (dir, mut fs) = seeded();
    let known = fs.stat("/left/source").unwrap().inode_id;
    let survivor = fs.stat("/right/victim").unwrap().inode_id;
    fs.write_file("/left/source", 0, &[0x46; 4096]).unwrap();
    fs.write_file("/right/victim", 0, &[0x69; 4096]).unwrap();
    // Leave one ID in the first bitmap word. Include a pack in the
    // predecessor and preserve a separate, unchanged file and map.
    fs.set_max_uncommitted_mutations(256).unwrap();
    let mut empty = Vec::new();
    while fs.next_inode_id().get() < 64 {
        empty.push(fs.create_file(format!("/p{}", empty.len()), 0o600).unwrap().inode_id);
    }
    fs.sync_all().unwrap();
    let packed = fs.state.committed_inode_keys[&empty[0]];
    assert_eq!(fs.state.committed_inode_keys[&empty[1]], packed);
    let old = fs.selected_committed_root_summary().unwrap();
    let prior_map = |fs: &LocalFileSystem| {
        let mut bytes = vec![];
        fs.state.extent_maps.lock().unwrap()[&known].serialize(&mut bytes).unwrap();
        bytes
    };
    let before = prior_map(&fs);
    let born = create(&mut fs, "new");
    assert_eq!(born.get(), 64);
    fs.write_file("/new", 0, &[0x75; 4096]).unwrap();
    stamp(&mut fs, born);
    let sibling = create(&mut fs, "empty");
    let next = create(&mut fs, "next");
    assert_eq!((sibling.get(), next.get()), (65, 66));
    stamp(&mut fs, empty[1]);
    fs.write_file("/left/source", 0, &[0x52; 4096]).unwrap();
    let auth = fs.filesystem.root_authentication_key;
    let (prior, _, root) = load_authenticated_runtime_manifest(&fs.store, fs.state.dataset_id(), auth).unwrap();
    let keyspace = fs.object_keyspace();
    let mut attempt = fs.begin_mounted_commit();
    let mut prepared = fs.prepare_mounted_commit(&mut attempt, false).unwrap();
    let checkpoint = prepared.checkpoint.as_mut().unwrap();
    assert!(matches!(attempt.projected.get(&born), Some(None)));
    assert!(matches!(attempt.projected.get(&known), Some(Some(_))));
    let plan = edits(&fs, &attempt, checkpoint).plan(fs.store.pool(), &fs.state, &prior, &root, keyspace)
        .unwrap().expect("no full pass for births, packed timestamps and existing maps");
    assert_eq!(plan.inode_allocation_bitmap.len(), 2);
    assert_eq!(plan.inode_allocation_bitmap[1], 3);
    let first_map = prior.manifest.manifest().entries.iter().position(|row| {
        row.role == TransactionManifestObjectRole::TransactionExtentMap
    }).unwrap();
    for id in [born, sibling, next] {
        assert_eq!(plan.namespace[&id], first_map..first_map);
    }
    assert_eq!(plan.extents.keys().copied().collect::<Vec<_>>(), [known, born]);
    let mut expected = BTreeSet::from([ROOT_INODE_ID, born, sibling, next, known]);
    expected.extend(empty.iter().copied().filter(|id| fs.state.committed_inode_keys[id] == packed));
    assert!(!expected.contains(&survivor));
    assert_eq!(plan.namespace.keys().copied().collect::<BTreeSet<_>>(), expected);

    std::mem::swap(&mut fs.filesystem.state.space_accounting, &mut checkpoint.accounting);
    let tx = checkpoint.transaction_id;
    let stage = |identity| stage_state_with_pool_at_transaction(fs.store.pool(), &fs.state, identity, auth,
        Some(&prior), None, true, Some(&root)).unwrap();
    let (scoped, writes) = stage(TransactionIdentity::InPlaceRingSuccessor(tx, edits(&fs, &attempt, checkpoint)));
    let (full, all) = stage(TransactionIdentity::VacantRingSuccessor(tx));
    assert_eq!(scoped.manifest_rows, full.manifest_rows);
    assert_eq!(scoped.signed, full.signed);
    assert_eq!(writes, all);
    assert_eq!(scoped.writes.inodes, full.writes.inodes);
    assert_eq!(scoped.writes.extent_maps, full.writes.extent_maps);
    assert_eq!(scoped.writes.directories, full.writes.directories);
    std::mem::swap(&mut fs.filesystem.state.space_accounting, &mut checkpoint.accounting);
    fs.settle_mounted_commit(attempt, Err(FileSystemError::DirtyAdmissionDeferred)).unwrap_err();
    assert!(!fs.mutation_requires_reopen());
    assert_eq!(old, fs.selected_committed_root_summary().unwrap());
    assert_eq!(before, prior_map(&fs));
    assert!(!fs.state.extent_maps.lock().unwrap().contains_key(&born));
    assert!(fs.filesystem.metadata_base.is_some());
    assert_eq!(fs.stat("/new").unwrap().inode_id, born);
    fs.sync_all().unwrap();
    assert_eq!(fs.state.committed_inode_keys[&sibling], fs.state.committed_inode_keys[&next]);
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    let cold = open(dir.path(), RecoveryPolicy::ReadOnly);
    assert_eq!(cold.stat("/empty").unwrap().inode_id, sibling);
    assert_eq!(cold.stat("/next").unwrap().inode_id, next);
    assert_eq!(cold.stat("/new").unwrap().posix_time.mtime_ns, 1_600_000_000_987_654_321);
    assert_eq!(cold.stat("/p1").unwrap().posix_time.mtime_ns, 1_600_000_000_987_654_321);
    assert_eq!(cold.read_file("/new").unwrap(), vec![0x75; 4096]);
    assert_eq!(cold.read_file("/left/source").unwrap(), vec![0x52; 4096]);
    assert_eq!(cold.read_file("/right/victim").unwrap(), vec![0x69; 4096]);
}

#[test]
fn birth_authority_mismatches_refuse_instead_of_falling_back() {
    let (_dir, mut fs) = seeded();
    let first = create(&mut fs, "one");
    let last = create(&mut fs, "two");
    let (prior, _, root) = load_authenticated_runtime_manifest(&fs.store, fs.state.dataset_id(),
        fs.filesystem.root_authentication_key).unwrap();
    let mut attempt = fs.begin_mounted_commit();
    let checkpoint = fs.prepare_mounted_commit(&mut attempt, false).unwrap().checkpoint.unwrap();
    let plan = |fs: &LocalFileSystem| edits(fs, &attempt, &checkpoint)
        .plan(fs.store.pool(), &fs.state, &prior, &root, fs.object_keyspace());
    assert!(plan(&fs).unwrap().is_some());
    let old = fs.state.committed_inode_keys[&ROOT_INODE_ID];
    fs.state.committed_inode_keys.insert(first, old);
    assert!(matches!(plan(&fs), Err(FileSystemError::CorruptState { .. })));
    fs.state.committed_inode_keys.remove(&first);
    fs.state.last_extent_map_write_tx.insert(last, root.transaction_id);
    assert!(matches!(plan(&fs), Err(FileSystemError::CorruptState { .. })));
    fs.state.last_extent_map_write_tx.remove(&last);
    let mut stale = edits(&fs, &attempt, &checkpoint);
    stale.first_unissued += 1;
    assert!(stale.plan(fs.store.pool(), &fs.state, &prior, &root, fs.object_keyspace()).is_err());
    assert_eq!(fs.mutation_delta.as_mut().unwrap().old_inodes.remove(&first), Some(None));
    assert!(matches!(plan(&fs), Err(FileSystemError::CorruptState { .. })));
    fs.mutation_delta.as_mut().unwrap().old_inodes.insert(first, None);
    fs.settle_mounted_commit(attempt, Err(FileSystemError::DirtyAdmissionDeferred)).unwrap_err();
    fs.rollback_mutation_delta();
}

#[test]
fn birth_rollback_removes_unbound_numbers_nested_names_and_change_streams() {
    let (_dir, mut fs) = seeded();
    let ids = fs.state.known_inode_ids.clone();
    let parent = fs.stat("/").unwrap();
    let first = fs.next_inode_id();
    let folder = fs.create_dir("/nested", 0o700).unwrap().inode_id;
    let file = fs.create_file("/nested/file", 0o600).unwrap().inode_id;
    fs.write_file("/nested/file", 0, &[0x67; 4096]).unwrap();
    let mut attempt = fs.begin_mounted_commit();
    let _prepared = fs.prepare_mounted_commit(&mut attempt, false).unwrap();
    assert!(fs.state.extent_maps.lock().unwrap().contains_key(&file));
    fs.settle_mounted_commit(attempt, Err(FileSystemError::DirtyAdmissionDeferred)).unwrap_err();
    let untouched = fs.allocate_inode_id(); // intent failed before mark or bind
    assert!(fs.state.known_inode_ids.contains(&untouched));
    fs.rollback_mutation_delta();
    assert_eq!(fs.next_inode_id(), first);
    assert_eq!(fs.state.known_inode_ids, ids);
    assert_eq!(fs.stat("/").unwrap(), parent);
    assert!(fs.stat("/nested").is_err());
    assert!(!fs.state.directories.contains_key(&folder));
    assert!(!fs.state.change_streams.contains_key(&folder));
    assert!(fs.state.change_streams.get(&ROOT_INODE_ID)
        .is_none_or(|rows| rows.keys().all(|&revision| revision <= parent.dir_rev)));
    assert!(fs.state.dirty_extent_maps.is_empty());
    assert!(!fs.state.extent_maps.lock().unwrap().contains_key(&file));
    // An actual predecessor with two zero fields is not a birth.
    let id = fs.stat("/left/source").unwrap().inode_id;
    let mut zero = fs.stat("/left/source").unwrap();
    zero.nlink = 0;
    zero.metadata_version = 0;
    fs.update_inode_record(id, zero.clone()).unwrap();
    fs.begin_mutation("zero-link predecessor").unwrap();
    fs.mark_inode_metadata_dirty(id);
    fs.rollback_mutation_delta();
    assert_eq!(fs.state.inodes[&id], zero);
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
}
