// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Temporary projection for the disposable allocation trial. The bounded
//! allocator supplies the only keys of interest. The authenticated file
//! root supplies reachability, including its typed snapshot sources.
use super::*;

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
    tracked: &BTreeMap<ObjectKey, tidefs_local_object_store::IntegrityDigest64>,
    auth_key: RootAuthenticationKey,
) -> Result<Protection> {
    let mut protection = Protection::default();
    for (&key, &checksum) in tracked {
        if let Some(entry) = successor.entry(key) {
            check_row(entry, checksum)?;
            protection.live.insert(key);
        }
    }
    if tracked.is_empty() {
        return Ok(protection);
    }
    let keyspace = FilesystemObjectKeyspace::new(dataset);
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
        let manifest = crate::recovery::validate_root_transaction_manifest_bytes(&root, &auth, &bytes)?;
        for entry in &manifest.entries {
            if let Some(&checksum) = tracked.get(&entry.object_key) {
                check_row(entry, checksum)?;
                protection.retained.insert(entry.object_key);
            }
        }
    }
    Ok(protection)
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
            .map(|entry| (entry.object_key, entry.checksum)).collect();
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
        wrong.values_mut().next().unwrap().0 ^= 1;
        assert!(project(runtime, ROOT_DATASET_ID, &[], &read_manifest(&fs), &wrong, key).is_err());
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
