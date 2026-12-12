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
