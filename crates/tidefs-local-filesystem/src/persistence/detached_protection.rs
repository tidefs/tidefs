// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Temporary projection for the disposable allocation trial. The bounded
//! allocator supplies the only keys of interest. The authenticated file
//! root supplies reachability, including its typed snapshot sources.
use super::*;
use tidefs_local_object_store::pool::PrepublicationLeaf;

// A production release must use a bounded delta, not scan each snapshot.
const MAX_ENTRIES: u64 = 4096;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Protection {
    pub(super) live: BTreeSet<ObjectKey>,
    pub(super) retained: BTreeSet<ObjectKey>,
}

pub(super) fn project(
    runtime: &PoolRuntime,
    dataset: DatasetId,
    updates: &[DatasetRootUpdate<'_>],
    successor: &IndexedTransactionManifest,
    tracked: &BTreeMap<ObjectKey, PrepublicationLeaf>,
    auth_key: RootAuthenticationKey,
) -> Result<Protection> {
    if tracked.is_empty() {
        return Ok(Protection::default());
    }
    let keyspace = FilesystemObjectKeyspace::new(dataset);
    let mut protection = Protection {
        live: protected_births(runtime.pool(), keyspace, successor, tracked)?,
        retained: BTreeSet::new(),
    };
    for source in runtime.trial_filesystem_snapshot_sources(dataset, updates)? {
        let bytes = runtime.load_root_reference(source)?;
        let root = decode_root_commit(&bytes)?;
        if root.generation != source.semantic_generation || root.manifest_entry_count > MAX_ENTRIES {
            return Err(FileSystemError::CorruptState {
                reason: "detached allocation snapshot source differs or exceeds trial bound",
            });
        }
        let auth = validate_root_authentication_record(&root, auth_key)?;
        let marker = get_pool_transaction_metadata(runtime.pool(), keyspace.transaction_manifest(root.transaction_id))?
            .ok_or(FileSystemError::CorruptState { reason: "detached allocation snapshot manifest missing" })?;
        let bytes = read_transaction_manifest_payload(keyspace, root.transaction_id, marker,
            Some(root.manifest_entry_count), |key| get_pool_transaction_metadata(runtime.pool(), key))?;
        let manifest = crate::recovery::validate_indexed_root_transaction_manifest_bytes(&root, &auth, &bytes)?;
        protection.retained.extend(protected_births(runtime.pool(), keyspace, &manifest, tracked)?);
    }
    Ok(protection)
}

fn protected_births(
    pool: &Pool,
    keyspace: FilesystemObjectKeyspace,
    manifest: &IndexedTransactionManifest,
    tracked: &BTreeMap<ObjectKey, PrepublicationLeaf>,
) -> Result<BTreeSet<ObjectKey>> {
    let invalid = || FileSystemError::CorruptState {
        reason: "detached allocation differs from authenticated chunk reference",
    };
    let entries = &manifest.manifest().entries;
    let mut parents = BTreeMap::<usize, Vec<(ObjectKey, PrepublicationLeaf)>>::new();
    for (&key, &birth) in tracked {
        let Some(at) = manifest.position(key) else { continue; };
        check_row(&entries[at], birth.checksum)?;
        let parent = (0..at).rev().take(MAX_ENTRIES as usize)
            .find(|&index| entries[index].role != TransactionManifestObjectRole::VersionedContentChunk)
            .filter(|&index| entries[index].role == TransactionManifestObjectRole::VersionedContent)
            .ok_or_else(invalid)?;
        parents.entry(parent).or_default().push((key, birth));
    }
    let mut protected = BTreeSet::new();
    for (parent, children) in parents {
        let object = &entries[parent];
        // Bound transfer before reading the affected layout. The strict read
        // must agree with this exact receipt and the signed parent row.
        let receipt = pool.placement_receipt_for_key(DeviceIoClass::Data, object.object_key)?
            .filter(|receipt| receipt.payload_len <= 256 * 1024).ok_or_else(invalid)?;
        let (bytes, observed) = pool.get_with_current_receipt(DeviceIoClass::Data, object.object_key)?
            .ok_or_else(invalid)?;
        if observed != receipt || checksum64(&bytes) != object.checksum {
            return Err(invalid());
        }
        let ContentLayout::Chunked(layout) = decode_content_layout(&bytes)? else { return Err(invalid()); };
        if keyspace.content(layout.inode_id, layout.data_version) != object.object_key {
            return Err(invalid());
        }
        let mut children: BTreeMap<_, _> = children.into_iter().collect();
        for chunk in layout.chunks {
            if chunk.is_hole() { continue; }
            let key = keyspace.content_chunk(layout.inode_id, chunk.data_version, chunk.chunk_index);
            let Some(birth) = children.remove(&key) else { continue; };
            if birth.generation == 0 || chunk.placement_receipt_generation != birth.generation
                || chunk.checksum != birth.checksum || !protected.insert(key)
            {
                return Err(invalid());
            }
        }
        if !children.is_empty() {
            return Err(invalid());
        }
    }
    Ok(protected)
}

fn check_row(entry: &TransactionManifestEntry, checksum: tidefs_local_object_store::IntegrityDigest64) -> Result<()> {
    if entry.role == TransactionManifestObjectRole::VersionedContentChunk && entry.checksum == checksum {
        return Ok(());
    }
    Err(FileSystemError::CorruptState { reason: "detached allocation differs from authenticated chunk row" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LocalFileSystem, RecoveryPolicy, StoreOptions};
    use tidefs_pool_runtime::ROOT_DATASET_ID;

    #[test]
    fn detached_pts_held_read_excludes_slot_after_last_root_releases() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(128 << 20).unwrap();
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            dir.path(), std::slice::from_ref(&member), "tidefs", Default::default(),
            StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
        ).unwrap();
        fs.stop_background_scheduler();
        fs.enable_idle_reclaim();
        for path in ["/first", "/second", "/third"] {
            fs.create_file(path, crate::DEFAULT_FILE_PERMISSIONS).unwrap();
        }
        fs.sync_all().unwrap();
        fs.enable_detached_filesystem_trial().unwrap();
        fs.set_auto_commit(false).unwrap();
        let first = vec![0x31; 128 * 1024];
        let second = vec![0x52; 128 * 1024];
        let third = vec![0x73; 128 * 1024];
        let write = |fs: &mut LocalFileSystem, path: &str, data: &[u8]| {
            fs.write_file(path, 0, data).unwrap();
            fs.sync_inode(fs.stat(path).unwrap().inode_id).unwrap();
        };
        let rows = |fs: &LocalFileSystem| fs.pool_runtime().pool().trial_file_bodies().collect::<Vec<_>>();
        write(&mut fs, "/first", &first);
        fs.create_snapshot("hold").unwrap();
        let record = fs.stat("/first").unwrap();
        let inode = record.inode_id;
        let old = rows(&fs)[0];
        let selected = fs.mounted_content_reader().prepare_trial_chunk(&record, 0, first.len()).unwrap().unwrap();
        assert!(fs.mounted_content_reader().prepare_trial_chunk(&record, 0, first.len()).unwrap().is_none());
        std::thread::scope(|scope| {
            let (release, held) = std::sync::mpsc::channel();
            let read = scope.spawn(move || {
                held.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
                selected.read().unwrap()
            });
            fs.truncate_file("/first", 0).unwrap();
            fs.sync_inode(inode).unwrap();
            fs.delete_snapshot("hold").unwrap();
            assert!(rows(&fs).is_empty());
            write(&mut fs, "/second", &second);
            let intervening = rows(&fs)[0];
            assert_eq!(intervening.slot, old.slot + 1);
            release.send(()).unwrap();
            assert_eq!(read.join().unwrap(), first);
        });
        write(&mut fs, "/third", &third);
        let new = rows(&fs).into_iter().find(|row| row.slot == old.slot).unwrap();
        assert!(new.birth > old.birth);
        assert!(fs.pool_runtime().pool().trial_read_file_body(old.key, old.file_leaf().generation).is_err());
        assert_eq!(fs.read_file("/second").unwrap(), second);
        assert_eq!(fs.read_file("/third").unwrap(), third);
    }

    #[test]
    fn detached_pts_file_sync_selects_snapshot_and_reuse() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(128 << 20).unwrap();
        let open = |policy| {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path(), std::slice::from_ref(&member), "tidefs", Default::default(),
                StoreOptions::default(), RootAuthenticationKey::demo_key(), policy,
            ).unwrap();
            fs.stop_background_scheduler();
            fs.enable_idle_reclaim();
            fs
        };
        let write = |fs: &mut LocalFileSystem, path: &str, data: &[u8]| {
            fs.write_file(path, 0, data).unwrap();
            let generation = fs.pool_runtime().generation();
            let inode = fs.stat(path).unwrap().inode_id;
            fs.sync_inode(inode).unwrap();
            assert_eq!(fs.pool_runtime().generation(), generation + 1, "sync of {path}");
        };
        let bodies = |fs: &LocalFileSystem| fs.pool_runtime().pool().trial_file_bodies().collect::<Vec<_>>();
        let data = vec![0x21; 128 * 1024];
        let other = vec![0x47; 128 * 1024];
        let mut fs = open(RecoveryPolicy::default());
        fs.create_file("/file", crate::DEFAULT_FILE_PERMISSIONS).unwrap();
        fs.create_file("/other", crate::DEFAULT_FILE_PERMISSIONS).unwrap();
        fs.sync_all().unwrap();
        fs.enable_detached_filesystem_trial().unwrap();
        fs.set_auto_commit(false).unwrap();
        write(&mut fs, "/file", &data);
        let allocated = bodies(&fs);
        assert_eq!(allocated.len(), 1, "normal file fsync must allocate a detached chunk");
        let first = allocated[0];
        assert_eq!(first.slot, 0);
        assert!(fs.pool_runtime().pool().raw_retirement_slots_empty(first.key));
        assert_eq!(fs.read_file("/file").unwrap(), data);
        fs.create_snapshot("hold").unwrap();
        fs.truncate_file("/file", 0).unwrap();
        fs.fsync_file("/file").unwrap();
        write(&mut fs, "/other", &other);
        assert!(bodies(&fs).iter().any(|row| row.slot == 1));
        assert!(bodies(&fs).contains(&first));
        assert_eq!(fs.extract_snapshot_file_from_open_pool("hold", "/file").unwrap(), data);
        drop(fs);
        let mut fs = open(RecoveryPolicy::default());
        assert_eq!(fs.extract_snapshot_file_from_open_pool("hold", "/file").unwrap(), data);
        assert_eq!(fs.read_file("/other").unwrap(), other);
        fs.delete_snapshot("hold").unwrap();
        assert!(!bodies(&fs).contains(&first));
        fs.set_auto_commit(false).unwrap();
        write(&mut fs, "/file", &data);
        let reissued = bodies(&fs).into_iter().find(|row| row.slot == first.slot).unwrap();
        assert!(reissued.birth > first.birth);
        assert_ne!(reissued.key, first.key);
        drop(fs);
        let fs = open(RecoveryPolicy::ReadOnly);
        assert_eq!(fs.read_file("/file").unwrap(), data);
        assert_eq!(fs.read_file("/other").unwrap(), other);
        assert!(bodies(&fs).contains(&reissued));
    }

    #[test]
    fn detached_protection_follows_real_filesystem_snapshot_and_clone() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let key = RootAuthenticationKey::demo_key();
        let open = |policy| {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path(), std::slice::from_ref(&member), "tidefs",
                Default::default(), StoreOptions::default(), key, policy,
            ).unwrap();
            fs.stop_background_scheduler();
            fs
        };
        let mut fs = open(RecoveryPolicy::default());
        let data = vec![0xc7; 256 * 1024];
        fs.create_file("/file", crate::DEFAULT_FILE_PERMISSIONS).unwrap();
        fs.write_file("/file", 0, &data).unwrap();
        fs.sync_all().unwrap();
        let read_manifest = |fs: &LocalFileSystem| {
            load_authenticated_runtime_manifest(fs.pool_runtime(), ROOT_DATASET_ID, key).unwrap().0.manifest
        };
        let tracked: BTreeMap<_, _> = read_manifest(&fs).manifest().entries.iter()
            .filter(|entry| entry.role == TransactionManifestObjectRole::VersionedContentChunk)
            .map(|entry| {
                let receipt = fs.pool_runtime().pool().placement_receipt_for_key(DeviceIoClass::Data, entry.object_key)
                    .unwrap().unwrap();
                (entry.object_key, PrepublicationLeaf { generation: receipt.generation, checksum: entry.checksum })
            }).collect();
        assert!(!tracked.is_empty(), "the real file must have allocated chunk objects");
        let keys: BTreeSet<_> = tracked.keys().copied().collect();
        let check = |fs: &LocalFileSystem, live: bool, retained: bool| {
            let projected = project(fs.pool_runtime(), ROOT_DATASET_ID, &[],
                &read_manifest(fs), &tracked, key).unwrap();
            assert_eq!(projected.live, if live { keys.clone() } else { BTreeSet::new() });
            assert_eq!(projected.retained, if retained { keys.clone() } else { BTreeSet::new() });
        };
        check(&fs, true, false);
        fs.create_snapshot("save").unwrap();
        fs.create_clone("last", "save").unwrap();
        fs.truncate_file("/file", 0).unwrap();
        fs.sync_all().unwrap();
        check(&fs, false, true);
        fs.delete_snapshot("save").unwrap();
        check(&fs, false, true);
        assert_eq!(fs.extract_snapshot_file_from_open_pool("last", "/file").unwrap(), data);

        let runtime = fs.pool_runtime();
        let source = runtime.trial_filesystem_snapshot_sources(ROOT_DATASET_ID, &[]).unwrap();
        assert_eq!(source.len(), 1);
        let mut wrong = tracked.clone();
        wrong.values_mut().next().unwrap().checksum.0 ^= 1;
        assert!(project(runtime, ROOT_DATASET_ID, &[], &read_manifest(&fs), &wrong, key).is_err());
        let mut stale = tracked.clone();
        stale.values_mut().next().unwrap().generation += 1;
        assert!(project(runtime, ROOT_DATASET_ID, &[], &read_manifest(&fs), &stale, key).is_err());
        assert!(project(runtime, ROOT_DATASET_ID, &[], &read_manifest(&fs), &tracked,
            RootAuthenticationKey::from_bytes32([19; 32])).is_err());

        let path = format!("{}@last", fs.mounted_dataset_path());
        let clone = runtime.dataset_catalog().lookup(&path).unwrap();
        let generation = runtime.generation();
        let before = *runtime.dataset_root(clone).unwrap();
        fs.pool_runtime_mut("stage clone deletion for trial").unwrap()
            .dataset_catalog_mut().unwrap().destroy(&path).unwrap();
        // This answer is for the proposed catalog only. Before a successful
        // publication, replay still needs the range and the selected clone.
        check(&fs, false, false);
        assert_eq!(fs.pool_runtime().generation(), generation);
        assert_eq!(fs.pool_runtime().dataset_root(clone), Some(&before));
        assert!(fs.pool_runtime().committed_dataset_catalog().snapshot().unwrap().contains(&path));
        fs.pool_runtime_mut("discard proposed clone deletion").unwrap().discard_metadata_candidate();
        check(&fs, false, true);

        fs.delete_clone("last").unwrap();
        check(&fs, false, false);
        drop(fs);
        let fs = open(RecoveryPolicy::ReadOnly);
        check(&fs, false, false);
        assert!(fs.read_file("/file").unwrap().is_empty());
    }
}
