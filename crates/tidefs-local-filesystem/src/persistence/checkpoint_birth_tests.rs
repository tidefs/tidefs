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
        _ => panic!("lost the selected predecessor before checkpoint preparation"),
    }
}

fn compare_writers(fs: &mut LocalFileSystem, attempt: &MountedCommitAttempt,
    checkpoint: &mut PreparedMountedCheckpoint, prior: &AuthenticatedPredecessor, root: &RootCommitRecord,
) {
    let auth = fs.filesystem.root_authentication_key;
    std::mem::swap(&mut fs.filesystem.state.space_accounting, &mut checkpoint.accounting);
    let tx = checkpoint.transaction_id;
    let stage = |identity| stage_state_with_pool_at_transaction(fs.store.pool(), &fs.state, identity, auth,
        Some(prior), None, true, Some(root)).unwrap();
    let (scoped, writes) = stage(TransactionIdentity::InPlaceRingSuccessor(tx, edits(fs, attempt, checkpoint)));
    let (full, all) = stage(TransactionIdentity::VacantRingSuccessor(tx));
    assert_eq!(scoped.manifest_rows, full.manifest_rows);
    assert_eq!(scoped.signed, full.signed);
    assert_eq!(writes, all);
    assert_eq!(scoped.writes.inodes, full.writes.inodes);
    assert_eq!(scoped.writes.extent_maps, full.writes.extent_maps);
    assert_eq!(scoped.writes.directories, full.writes.directories);
    std::mem::swap(&mut fs.filesystem.state.space_accounting, &mut checkpoint.accounting);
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

    compare_writers(&mut fs, &attempt, checkpoint, &prior, &root);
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
    let issued = fs.mutation_delta.as_mut().unwrap().old_inodes.remove(&first).unwrap();
    assert!(issued.before.is_none());
    assert!(matches!(plan(&fs), Err(FileSystemError::CorruptState { .. })));
    fs.mutation_delta.as_mut().unwrap().old_inodes.insert(first, issued);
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

fn assert_scoped_removal(fs: &mut LocalFileSystem, expected: &[InodeId], maps: &[InodeId]) {
    let (prior, _, root) = load_authenticated_runtime_manifest(&fs.store, fs.state.dataset_id(),
        fs.filesystem.root_authentication_key).unwrap();
    let mut attempt = fs.begin_mounted_commit();
    let mut prepared = fs.prepare_mounted_commit(&mut attempt, false).unwrap();
    let checkpoint = prepared.checkpoint.as_mut().expect("final release requires a cut");
    let plan = edits(fs, &attempt, checkpoint)
        .plan(fs.store.pool(), &fs.state, &prior, &root, fs.object_keyspace()).unwrap()
        .expect("a covered removal must not visit every live inode");
    assert_eq!(plan.namespace.keys().copied().collect::<BTreeSet<_>>(), expected.iter().copied().collect());
    assert_eq!(plan.extents.keys().copied().collect::<BTreeSet<_>>(), maps.iter().copied().collect());
    for number in 1..fs.next_inode_id().get() {
        let idx = (number - 1) as usize;
        let word = plan.inode_allocation_bitmap[idx / 64];
        assert_eq!(word & (1 << (idx % 64)) != 0, fs.state.inodes.contains_key(&InodeId::new(number)));
    }
    compare_writers(fs, &attempt, checkpoint, &prior, &root);
    fs.settle_mounted_commit(attempt, Err(FileSystemError::DirtyAdmissionDeferred)).unwrap_err();
    assert!(!fs.mutation_requires_reopen());
    assert_eq!(fs.selected_committed_root_summary().unwrap(), root.summary());
}

#[test]
fn final_removal_keeps_only_changed_runs_across_pack_holes_and_map_withdrawal() {
    let (dir, mut fs) = seeded();
    fs.set_max_uncommitted_mutations(256).unwrap();
    let left = fs.stat("/left").unwrap().inode_id;
    let source = fs.stat("/left/source").unwrap().inode_id;
    let sibling = fs.stat("/right/victim").unwrap().inode_id;
    fs.write_file("/left/source", 0, &[0x35; 4096]).unwrap();
    fs.write_file("/right/victim", 0, &[0x9b; 4096]).unwrap();
    let empty = fs.create_dir("/left/empty", 0o700).unwrap().inode_id;
    let mut pack = vec![];
    for n in 0..5 { pack.push(fs.create_file(format!("/left/p{n}"), 0o600).unwrap().inode_id); }
    while fs.next_inode_id().get() < 64 {
        fs.create_file(format!("/right/x{}", fs.next_inode_id().get()), 0o600).unwrap();
    }
    fs.sync_all().unwrap();
    let key = fs.state.committed_inode_keys[&pack[0]];
    assert!(pack.iter().all(|id| fs.state.committed_inode_keys[id] == key));
    let mut expected = vec![ROOT_INODE_ID, left, source, empty];
    expected.extend(fs.state.committed_inode_keys.iter().filter_map(|(&id, &k)| (k == key).then_some(id)));
    let untouched = fs.state.committed_inode_keys[&sibling];
    let old_birth = fs.state.last_extent_map_write_tx[&sibling];
    fs.write_file("/left/source", 0, &[0x46; 4096]).unwrap();
    fs.unlink("/left/source").unwrap();
    fs.unlink("/left/p1").unwrap();
    fs.unlink("/left/p2").unwrap();
    fs.remove_dir("/left/empty").unwrap();
    let hole = create(&mut fs, "gone");
    fs.unlink("/gone").unwrap();
    let born = create(&mut fs, "survivor");
    expected.push(born);
    let transient = fs.create_dir("/brief", 0o700).unwrap().inode_id;
    fs.remove_dir("/brief").unwrap();
    assert_eq!((hole.get(), born.get(), transient.get()), (64, 65, 66));
    assert_scoped_removal(&mut fs, &expected, &[source]);
    let next = fs.next_inode_id();
    fs.sync_all().unwrap();
    assert_eq!(fs.state.committed_inode_keys[&sibling], untouched);
    assert_eq!(fs.state.last_extent_map_write_tx[&sibling], old_birth);
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    let cold = open(dir.path(), RecoveryPolicy::ReadOnly);
    assert_eq!(cold.next_inode_id(), next);
    assert_eq!(cold.stat("/survivor").unwrap().inode_id, born);
    for id in [source, empty, pack[1], pack[2], hole, transient] {
        assert!(!cold.inode_id_is_allocated(id));
        assert!(!cold.state.committed_inode_keys.contains_key(&id));
        assert!(!cold.state.committed_directory_keys.contains_key(&id));
        assert!(!cold.state.extent_maps.lock().unwrap().contains_key(&id));
    }
    for n in [0, 3, 4] { assert_eq!(cold.stat(format!("/left/p{n}")).unwrap().inode_id, pack[n]); }
    assert_eq!(cold.read_file("/right/victim").unwrap(), vec![0x9b; 4096]);
}

#[test]
fn removal_does_not_visit_unrelated_names_and_keeps_a_held_last_link_until_release() {
    for count in [1, 10, 100] {
        let (dir, mut fs) = seeded();
        fs.set_max_uncommitted_mutations(256).unwrap();
        let left = fs.stat("/left").unwrap().inode_id;
        let source = fs.stat("/left/source").unwrap().inode_id;
        fs.write_file("/left/source", 0, &[0x5c; 4096]).unwrap();
        fs.link_file("/left/source", "/left/alias").unwrap();
        for n in 0..count { fs.create_file(format!("/right/noise{n}"), 0o600).unwrap(); }
        fs.sync_all().unwrap();
        let birth = fs.state.last_extent_map_write_tx[&source];
        fs.unlink_child_by_inode(left, b"alias", "/left/alias", true).unwrap();
        assert_eq!(fs.stat("/left/source").unwrap().nlink, 1);
        assert!(fs.orphan_index.lock().unwrap().is_empty());
        fs.unlink_child_by_inode(left, b"source", "/left/source", true).unwrap();
        assert_eq!(fs.state.inodes[&source].nlink, 0);
        assert_eq!(fs.state.last_extent_map_write_tx[&source], birth);
        assert_scoped_removal(&mut fs, &[left, source], &[]);
        fs.sync_all().unwrap();
        assert!(fs.orphan_index.lock().unwrap().contains(source.get()));
        assert!(fs.finalize_orphan_inode(source).unwrap());
        assert_scoped_removal(&mut fs, &[source], &[source]);
        fs.sync_all().unwrap();
        assert!(fs.orphan_index.lock().unwrap().is_empty());
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);
        let cold = open(dir.path(), RecoveryPolicy::ReadOnly);
        assert!(cold.stat("/left/source").is_err() && cold.stat("/left/alias").is_err());
        assert!(!cold.inode_id_is_allocated(source));
        assert!(cold.stat(format!("/right/noise{}", count - 1)).is_ok());
    }
}

#[test]
fn removed_binding_must_match_the_selected_row_map_and_membership() {
    let (_dir, mut fs) = seeded();
    fs.write_file("/left/source", 0, &[0x35; 4096]).unwrap();
    fs.sync_all().unwrap();
    let id = fs.stat("/left/source").unwrap().inode_id;
    let (prior, _, root) = load_authenticated_runtime_manifest(&fs.store, fs.state.dataset_id(),
        fs.filesystem.root_authentication_key).unwrap();
    fs.unlink("/left/source").unwrap();
    let mut attempt = fs.begin_mounted_commit();
    let checkpoint = fs.prepare_mounted_commit(&mut attempt, false).unwrap().checkpoint.unwrap();
    let plan = |fs: &LocalFileSystem| edits(fs, &attempt, &checkpoint)
        .plan(fs.store.pool(), &fs.state, &prior, &root, fs.object_keyspace());
    assert!(plan(&fs).unwrap().is_some());
    let wrong = fs.state.committed_inode_keys[&ROOT_INODE_ID];
    let mut old = fs.mutation_delta.as_mut().unwrap().removed_bindings.remove(&id).unwrap();
    assert!(plan(&fs).is_err());
    let key = old.inode.replace(wrong).unwrap();
    fs.mutation_delta.as_mut().unwrap().removed_bindings.insert(id, old);
    assert!(plan(&fs).is_err());
    let old = fs.mutation_delta.as_mut().unwrap().removed_bindings.get_mut(&id).unwrap();
    old.inode = Some(key);
    let birth = old.extent_birth.take().unwrap();
    assert!(plan(&fs).is_err());
    fs.mutation_delta.as_mut().unwrap().removed_bindings.get_mut(&id).unwrap().extent_birth = Some(birth);
    fs.state.known_inode_ids.insert(id);
    assert!(plan(&fs).is_err());
    fs.state.known_inode_ids.remove(&id);
    assert!(plan(&fs).unwrap().is_some());
    fs.settle_mounted_commit(attempt, Err(FileSystemError::DirtyAdmissionDeferred)).unwrap_err();
    fs.rollback_mutation_delta();
    assert_eq!(fs.state.committed_inode_keys[&id], key);
    assert_eq!(fs.state.last_extent_map_write_tx[&id], birth);
    assert_eq!(fs.read_file("/left/source").unwrap(), vec![0x35; 4096]);
}

#[test]
fn refused_removal_restores_names_content_bindings_and_the_older_queue() {
    let (dir, mut fs) = seeded();
    let source = fs.stat("/left/source").unwrap().inode_id;
    let directory = fs.create_dir("/left/empty", 0o700).unwrap().inode_id;
    fs.set_xattr("/left/source", b"user.kept", b"yes", 0).unwrap();
    fs.write_file("/left/source", 0, &[0x35; 4096]).unwrap();
    fs.sync_all().unwrap();
    let selected = fs.selected_committed_root_summary().unwrap();
    let old_inode = fs.state.committed_inode_keys[&source];
    let old_dir = fs.state.committed_directory_keys[&directory];
    let old_map = fs.state.last_extent_map_write_tx[&source];
    let extents = fs.lookup_extents(source.get(), 0, u64::MAX);
    let map = crate::hosted_rename_tests::committed_map(&fs, source);
    let queue = crate::hosted_rename_tests::queue_rows(&fs);
    fs.begin_transaction().unwrap();
    fs.remove_dir("/left/empty").unwrap();
    fs.unlink("/left/source").unwrap();
    assert!(!fs.state.committed_directory_keys.contains_key(&directory));
    assert!(!fs.state.extent_maps.lock().unwrap().contains_key(&source));
    let mut claim = fs.store.payload_claim();
    let free = fs.store.physical_capacity().unwrap().available_bytes;
    assert!(free > 0);
    claim.replace(&fs.store, free, free).unwrap();
    let error = fs.commit_transaction().unwrap_err();
    assert!(matches!(error,
        FileSystemError::Store(StoreError::NoSpace)
        | FileSystemError::PoolRuntime(tidefs_pool_runtime::PoolRuntimeError::Store(StoreError::NoSpace))
        | FileSystemError::PoolRuntime(tidefs_pool_runtime::PoolRuntimeError::PhysicalNoSpace { .. })
    ), "unexpected refusal: {error:?}");
    drop(claim);
    assert!(!fs.mutation_requires_reopen());
    assert_eq!(fs.selected_committed_root_summary().unwrap(), selected);
    assert_eq!(fs.state.committed_inode_keys[&source], old_inode);
    assert_eq!(fs.state.committed_directory_keys[&directory], old_dir);
    assert_eq!(fs.state.last_extent_map_write_tx[&source], old_map);
    assert_eq!(fs.lookup_extents(source.get(), 0, u64::MAX), extents);
    assert_eq!(crate::hosted_rename_tests::committed_map(&fs, source), map);
    assert_eq!(crate::hosted_rename_tests::queue_rows(&fs), queue);
    assert_eq!(fs.stat("/left/empty").unwrap().inode_id, directory);
    assert_eq!(fs.get_xattr("/left/source", b"user.kept").unwrap().unwrap(), b"yes");
    assert_eq!(fs.read_file("/left/source").unwrap(), vec![0x35; 4096]);
    fs.create_file("/right/retry", 0o600).unwrap();
    fs.sync_all().unwrap();
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    let cold = open(dir.path(), RecoveryPolicy::ReadOnly);
    assert_eq!(cold.stat("/left/empty").unwrap().inode_id, directory);
    assert_eq!(cold.read_file("/left/source").unwrap(), vec![0x35; 4096]);
    assert_eq!(cold.get_xattr("/left/source", b"user.kept").unwrap().unwrap(), b"yes");
    assert!(cold.stat("/right/retry").is_ok());
}

#[test]
fn abort_only_retracts_the_groups_own_orphan_observations() {
    let (_dir, mut fs) = seeded();
    let left = fs.stat("/left").unwrap().inode_id;
    let source = fs.stat("/left/source").unwrap().inode_id;
    let right = fs.stat("/right").unwrap().inode_id;
    let victim = fs.stat("/right/victim").unwrap().inode_id;
    fs.unlink_child_by_inode(left, b"source", "/left/source", true).unwrap();
    fs.sync_all().unwrap();
    fs.pending_orphan_deletions.lock().unwrap().push(source.get());
    fs.begin_transaction().unwrap();
    fs.unlink_child_by_inode(right, b"victim", "/right/victim", true).unwrap();
    fs.finalize_orphan_inode(victim).unwrap();
    fs.finalize_orphan_inode(source).unwrap();
    let unnamed = fs.create_unlinked_regular_file(ROOT_INODE_ID, 0o600, 0, 0, BTreeMap::new()).unwrap();
    fs.link_file_by_inode(unnamed.inode_id, left, b"tmp", "/left/tmp").unwrap();
    // A later scan of the same ID is independent of our edit.
    fs.pending_orphan_deletions.lock().unwrap().push(source.get());
    fs.rollback_transaction().unwrap();
    assert_eq!(fs.orphan_index.lock().unwrap().collect_inode_ids(), vec![source.get()]);
    assert_eq!(*fs.pending_orphan_deletions.lock().unwrap(), vec![source.get(); 2]);
    assert!(!fs.inode_id_is_allocated(unnamed.inode_id));
    assert!(fs.stat("/left/tmp").is_err());
    assert_eq!(fs.state.inodes[&source].nlink, 0);
    assert_eq!(fs.stat("/right/victim").unwrap().inode_id, victim);
    assert!(fs.finalize_orphan_inode(source).unwrap());
    fs.sync_all().unwrap();
    assert!(fs.orphan_index.lock().unwrap().is_empty());
}

#[test]
fn relink_and_unlink_use_the_selected_link_count_not_the_first_nomination() {
    let (dir, mut fs) = seeded();
    let left = fs.stat("/left").unwrap().inode_id;
    let id = fs.stat("/left/source").unwrap().inode_id;
    fs.unlink_child_by_inode(left, b"source", "/left/source", true).unwrap();
    fs.sync_all().unwrap();
    // The scanner saw the orphan before either relink. Its queue is
    // independent of the two nominations by the transaction below.
    fs.pending_orphan_deletions.lock().unwrap().push(id.get());
    fs.begin_transaction().unwrap();
    for _ in 0..2 {
        fs.link_file_by_inode(id, left, b"new", "/left/new").unwrap();
        fs.unlink_child_by_inode(left, b"new", "/left/new", true).unwrap();
    }
    assert_eq!(fs.pending_orphan_deletions.lock().unwrap().as_slice(), &[id.get()]);
    assert_eq!(fs.reclaim_stats().pending_orphan_deletions, 2);
    fs.commit_transaction().unwrap();
    assert!(fs.orphan_index.lock().unwrap().contains(id.get()));
    assert_eq!(fs.get_inode_by_id(id).unwrap().nlink, 0);
    assert_eq!(fs.reclaim_stats().pending_orphan_deletions, 0);
    // A cold-but-allocated inode is not an absent one.
    let mut index = fs.orphan_index.lock().unwrap().clone();
    let mut image = fs.state.clone();
    std::sync::Arc::make_mut(&mut image.inodes).remove(&id);
    image.check_selected_marker(&mut index, id);
    assert!(index.contains(id.get()));
    drop(image);
    fs.link_file_by_inode(id, left, b"kept", "/left/kept").unwrap();
    fs.sync_all().unwrap();
    assert!(fs.orphan_index.lock().unwrap().is_empty());
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    let cold = open(dir.path(), RecoveryPolicy::ReadOnly);
    assert_eq!(cold.stat("/left/kept").unwrap().inode_id, id);
    assert!(!cold.orphan_index.lock().unwrap().contains(id.get()));
}
