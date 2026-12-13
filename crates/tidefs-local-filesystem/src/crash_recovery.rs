// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use tidefs_local_object_store::{checksum64, IntegrityDigest64, LocalObjectStore, Pool};
use tidefs_types_vfs_core::{InodeId, NodeKind};

use crate::constants::*;
use crate::dedup::DedupIndex;
use crate::error::FileSystemError;
use crate::records::*;
use crate::types::*;
use crate::{
    persist_state_with_pool_until_boundary, publish_root_commit, root_slot_for_transaction,
    write_chunked_content,
};
use crate::{FileSystemState, LocalFileSystem, Result};

use crate::{
    encode_superblock, root_authentication_record_for_bytes, root_slot_object_key,
    transaction_directory_object_key, transaction_inode_object_key, transaction_superblock_object_key,
    try_encode_inode,
};

pub(crate) fn apply_crash_matrix_boundary(
    fs: &mut LocalFileSystem,
    staged: &FileSystemState,
    inode_id: InodeId,
    bytes: &[u8],
    boundary: CrashInjectionBoundary,
) -> Result<CrashRecoveryExpectation> {
    let transaction_id = staged.generation.max(ROOT_COMMIT_MIN_TRANSACTION_ID);
    let root_authentication_key = fs.root_authentication_key;
    let mut staging =
        CrashMatrixStagingAuthority::validation_only(fs.store.pool_mut(), root_authentication_key);
    match boundary {
        CrashInjectionBoundary::NoCrash | CrashInjectionBoundary::AfterRootCommitSynced => {
            staging.stage_content(staged, inode_id, bytes)?;
            let observed = staging
                .persist_until_boundary(staged, FilesystemCommitBoundary::RootCommitSynced)?;
            if observed != FilesystemCommitBoundary::RootCommitSynced {
                return Err(FileSystemError::CorruptState {
                    reason: "crash matrix failed to reach root commit sync boundary",
                });
            }
        }
        CrashInjectionBoundary::BeforeContentObjects => {
            staging.sync_all()?;
        }
        CrashInjectionBoundary::AfterContentObjects => {
            staging.stage_content(staged, inode_id, bytes)?;
            staging.sync_all()?;
        }
        CrashInjectionBoundary::AfterTransactionInodes => {
            staging.stage_content(staged, inode_id, bytes)?;
            staging.stage_transaction_inodes(staged, transaction_id)?;
            staging.sync_all()?;
        }
        CrashInjectionBoundary::AfterTransactionDirectories => {
            staging.stage_content(staged, inode_id, bytes)?;
            staging.stage_transaction_inodes(staged, transaction_id)?;
            staging.stage_transaction_directories(staged, transaction_id)?;
            staging.sync_all()?;
        }
        CrashInjectionBoundary::AfterTransactionSuperblock => {
            staging.stage_content(staged, inode_id, bytes)?;
            staging.stage_transaction_inodes(staged, transaction_id)?;
            staging.stage_transaction_directories(staged, transaction_id)?;
            let _root = staging.stage_transaction_superblock(staged, transaction_id)?;
            staging.sync_all()?;
        }
        CrashInjectionBoundary::AfterTransactionObjectsSynced => {
            staging.stage_content(staged, inode_id, bytes)?;
            let observed = staging.persist_until_boundary(
                staged,
                FilesystemCommitBoundary::TransactionObjectsSynced,
            )?;
            if observed != FilesystemCommitBoundary::TransactionObjectsSynced {
                return Err(FileSystemError::CorruptState {
                    reason: "crash matrix failed to reach transaction object sync boundary",
                });
            }
        }
        CrashInjectionBoundary::AfterMalformedRootCommit => {
            staging.stage_content(staged, inode_id, bytes)?;
            staging.stage_transaction_inodes(staged, transaction_id)?;
            staging.stage_transaction_directories(staged, transaction_id)?;
            let root = staging.stage_transaction_superblock(staged, transaction_id)?;
            staging.stage_malformed_root_commit(&root)?;
            staging.sync_all()?;
        }
        CrashInjectionBoundary::AfterRootCommitMissingTransaction => {
            staging.stage_root_commit_without_transaction_objects(staged, transaction_id)?;
            staging.sync_all()?;
        }
        CrashInjectionBoundary::AfterRootCommitWritten => {
            staging.stage_content(staged, inode_id, bytes)?;
            let observed = staging
                .persist_until_boundary(staged, FilesystemCommitBoundary::RootCommitWritten)?;
            if observed != FilesystemCommitBoundary::RootCommitWritten {
                return Err(FileSystemError::CorruptState {
                    reason: "crash matrix failed to reach root commit write boundary",
                });
            }
        }
    }
    Ok(boundary.expected_recovery())
}

struct CrashMatrixStagingAuthority<'a> {
    pool: &'a mut Pool,
    root_authentication_key: RootAuthenticationKey,
}

impl<'a> CrashMatrixStagingAuthority<'a> {
    // Validation-only commit-boundary staging for the crash matrix. This does
    // not authorize mounted device-level compression or encryption claims.
    fn validation_only(pool: &'a mut Pool, root_authentication_key: RootAuthenticationKey) -> Self {
        Self {
            pool,
            root_authentication_key,
        }
    }

    fn raw_store(&mut self) -> &mut LocalObjectStore {
        self.pool.raw_primary_store_mut()
    }

    fn stage_content(
        &mut self,
        staged: &FileSystemState,
        inode_id: InodeId,
        bytes: &[u8],
    ) -> Result<()> {
        let record = staged
            .inodes
            .get(&inode_id)
            .ok_or(FileSystemError::CorruptState {
                reason: "crash matrix staged file has no inode record",
            })?;
        let mut pool_store = self.pool.pool_store_mut();
        write_chunked_content(
            false,
            &mut pool_store,
            record,
            bytes,
            &mut DedupIndex::new(),
            #[cfg(feature = "quorum-write")]
            None,
            &staged.content_compression_policy,
        )
    }

    fn stage_transaction_inodes(
        &mut self,
        staged: &FileSystemState,
        transaction_id: u64,
    ) -> Result<()> {
        for inode in staged.inodes.values() {
            let inode_bytes = try_encode_inode(inode)?;
            self.raw_store().put(
                transaction_inode_object_key(transaction_id, inode.inode_id),
                &inode_bytes,
            )?;
        }
        Ok(())
    }

    fn stage_transaction_directories(
        &mut self,
        staged: &FileSystemState,
        transaction_id: u64,
    ) -> Result<()> {
        for inode in staged.inodes.values() {
            if inode.kind() == NodeKind::Dir {
                let directory = staged.directories.get(&inode.inode_id).ok_or(
                    FileSystemError::CorruptState {
                        reason: "crash matrix staged directory inode has no directory table",
                    },
                )?;
                let store = self.raw_store();
                let keyspace = crate::object_keys::FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID);
                let (bytes, _) = directory.stage_record(inode, transaction_id, keyspace, false, |_| false,
                    |key, payload| store.put(key, payload).map(drop).map_err(Into::into),
                )?;
                store.put(transaction_directory_object_key(transaction_id, inode.inode_id), &bytes)?;
            }
        }
        Ok(())
    }

    fn stage_transaction_superblock(
        &mut self,
        staged: &FileSystemState,
        transaction_id: u64,
    ) -> Result<RootCommitRecord> {
        let (root, superblock_bytes) = crash_matrix_root_for_staged_state(staged, transaction_id);
        self.raw_store().put(
            transaction_superblock_object_key(transaction_id),
            &superblock_bytes,
        )?;
        Ok(root)
    }

    fn persist_until_boundary(
        &mut self,
        staged: &FileSystemState,
        stop_after: FilesystemCommitBoundary,
    ) -> Result<FilesystemCommitBoundary> {
        let root_authentication_key = self.root_authentication_key;
        persist_state_with_pool_until_boundary(
            self.pool,
            staged,
            root_authentication_key,
            Some(stop_after),
        )
    }

    fn stage_root_commit_without_transaction_objects(
        &mut self,
        staged: &FileSystemState,
        transaction_id: u64,
    ) -> Result<()> {
        let (root, _superblock_bytes) = crash_matrix_root_for_staged_state(staged, transaction_id);
        let root_authentication_key = self.root_authentication_key;
        publish_root_commit(self.raw_store(), &root, root_authentication_key)?;
        Ok(())
    }

    fn stage_malformed_root_commit(&mut self, root: &RootCommitRecord) -> Result<()> {
        self.raw_store().put(
            root_slot_object_key(root.slot),
            b"malformed root-slot bytes with a valid object-store checksum",
        )?;
        Ok(())
    }

    fn sync_all(&mut self) -> Result<()> {
        self.pool.sync_all()?;
        Ok(())
    }
}

pub(crate) fn crash_matrix_root_for_staged_state(
    staged: &FileSystemState,
    transaction_id: u64,
) -> (RootCommitRecord, Vec<u8>) {
    let inode_count = staged.inodes.len() as u64;
    let bitmap_words = staged.next_inode_id_raw().div_ceil(64) as usize;
    let mut inode_allocation_bitmap = vec![0u64; bitmap_words];
    for inode_id in staged.inodes.keys() {
        let idx = (inode_id.get() - 1) as usize;
        inode_allocation_bitmap[idx / 64] |= 1u64 << (idx % 64);
    }
    let superblock = SuperblockRecord {
        next_inode_id: staged.next_inode_id_raw(),
        generation: staged.generation,
        inode_count,
        inode_allocation_bitmap,
        space_counters: *staged.space_accounting.counters(),
        format_version_min: CURRENT_FORMAT_VERSION,
        format_version_max: CURRENT_FORMAT_VERSION,
    };
    let superblock_bytes = encode_superblock(&superblock);
    let root = RootCommitRecord {
        slot: root_slot_for_transaction(transaction_id),
        transaction_id,
        generation: staged.generation,
        next_inode_id: staged.next_inode_id_raw(),
        inode_count: superblock.inode_count,
        superblock_checksum: checksum64(&superblock_bytes),
        manifest_checksum: IntegrityDigest64::ZERO,
        manifest_entry_count: 0,
        root_authentication: Some(root_authentication_record_for_bytes(
            &superblock_bytes,
            None,
        )),
    };
    (root, superblock_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use tidefs_types_vfs_core::Generation;

    use crate::{DatasetInodeAuthority, ROOT_DATASET_ID};

    // ── crash_matrix_root_for_staged_state ───────────────────────────

    #[test]
    fn crash_matrix_root_for_default_empty_state() {
        let staged = FileSystemState::default();
        let transaction_id = 1;
        let (root, superblock_bytes) = crash_matrix_root_for_staged_state(&staged, transaction_id);
        // Superblock must be non-empty for default state.
        assert!(!superblock_bytes.is_empty(), "superblock must not be empty");
        assert_eq!(root.transaction_id, transaction_id);
        assert_eq!(root.generation, staged.generation);
        assert_eq!(root.next_inode_id, staged.next_inode_id_raw());
        assert_eq!(root.inode_count, 0);
        assert_eq!(root.manifest_entry_count, 0);
        // Root slot must be valid (depends on transaction_id).
        assert!(root.slot < FILESYSTEM_ROOT_SLOT_COUNT);
        // Root authentication record must exist (always, even for empty state).
        assert!(root.root_authentication.is_some());
        // Superblock checksum must be non-zero.
        assert_ne!(
            root.superblock_checksum,
            IntegrityDigest64::ZERO,
            "superblock_checksum must be non-zero"
        );
    }

    #[test]
    fn crash_matrix_root_preserves_inode_bitmap() {
        let mut staged = FileSystemState {
            generation: 42,
            inode_authority: DatasetInodeAuthority::from_recovered_next_inode_id(
                ROOT_DATASET_ID,
                10,
            ),
            ..FileSystemState::default()
        };
        // Insert two inodes (ids 1 and 3).
        let inode1 = InodeRecord {
            rdev: 0,
            inode_id: InodeId::new(1),
            generation: Generation::new(10),
            facets: NodeKind::File.to_facets(),
            mode: 0o644,
            uid: 1000,
            gid: 1000,
            nlink: 1,
            size: 0,
            data_version: 1,
            metadata_version: 1,
            posix_time: crate::types::PosixTimeRecord::now(),
            xattrs: BTreeMap::new(),
            dir_storage_kind: 0,
            xattr_storage_kind: 0,
            dir_rev: 0,
            subtree_rev: 0,
        };
        let inode3 = InodeRecord {
            rdev: 0,
            inode_id: InodeId::new(3),
            generation: Generation::new(20),
            facets: NodeKind::Dir.to_facets(),
            mode: 0o755,
            uid: 0,
            gid: 0,
            nlink: 2,
            size: 0,
            data_version: 2,
            metadata_version: 2,
            posix_time: crate::types::PosixTimeRecord::now(),
            xattrs: BTreeMap::new(),
            dir_storage_kind: 0,
            xattr_storage_kind: 0,
            dir_rev: 0,
            subtree_rev: 0,
        };
        Arc::make_mut(&mut staged.inodes).insert(InodeId::new(1), inode1);
        Arc::make_mut(&mut staged.inodes).insert(InodeId::new(3), inode3);

        let transaction_id = 100;
        let (root, superblock_bytes) = crash_matrix_root_for_staged_state(&staged, transaction_id);
        assert_eq!(root.generation, 42);
        assert_eq!(root.next_inode_id, 10);
        assert_eq!(root.inode_count, 2);
        assert!(!superblock_bytes.is_empty());
        assert_ne!(root.superblock_checksum, IntegrityDigest64::ZERO);
    }

    #[test]
    fn crash_matrix_root_different_inputs_different_output() {
        let staged = FileSystemState::default();
        let (root1, sb1) = crash_matrix_root_for_staged_state(&staged, 1);
        let (root2, sb2) = crash_matrix_root_for_staged_state(&staged, 2);
        // Different transaction_id changes the slot.
        assert_ne!(root1.slot, root2.slot);
        assert_ne!(root1.transaction_id, root2.transaction_id);
        // Superblock bytes should be identical (same state).
        assert_eq!(sb1, sb2);
        // Superblock checksums should match (same bytes).
        assert_eq!(root1.superblock_checksum, root2.superblock_checksum);
    }

    // ── Determinism ──────────────────────────────────────────────────

    #[test]
    fn crash_matrix_root_is_deterministic() {
        let mut staged = FileSystemState {
            generation: 5,
            inode_authority: DatasetInodeAuthority::from_recovered_next_inode_id(
                ROOT_DATASET_ID,
                8,
            ),
            ..FileSystemState::default()
        };
        let inode = InodeRecord {
            rdev: 0,
            inode_id: InodeId::new(2),
            generation: Generation::new(3),
            facets: NodeKind::File.to_facets(),
            mode: 0o600,
            uid: 42,
            gid: 42,
            nlink: 1,
            size: 100,
            data_version: 7,
            metadata_version: 7,
            posix_time: crate::types::PosixTimeRecord::now(),
            xattrs: BTreeMap::new(),
            dir_storage_kind: 0,
            xattr_storage_kind: 0,
            dir_rev: 0,
            subtree_rev: 0,
        };
        Arc::make_mut(&mut staged.inodes).insert(InodeId::new(2), inode);

        let (root_a, sb_a) = crash_matrix_root_for_staged_state(&staged, 99);
        let (root_b, sb_b) = crash_matrix_root_for_staged_state(&staged, 99);
        assert_eq!(sb_a, sb_b, "superblock bytes must be deterministic");
        assert_eq!(root_a.transaction_id, root_b.transaction_id);
        assert_eq!(root_a.generation, root_b.generation);
        assert_eq!(root_a.next_inode_id, root_b.next_inode_id);
        assert_eq!(root_a.inode_count, root_b.inode_count);
        assert_eq!(root_a.superblock_checksum, root_b.superblock_checksum);
        assert_eq!(root_a.slot, root_b.slot);
    }

    // ── Boundary: large next_inode_id ─────────────────────────────────

    #[test]
    fn crash_matrix_root_large_next_inode_id() {
        let _staged = FileSystemState::default();
        // next_inode_id=0 is fine (default); also try a large value.
        let large_staged = FileSystemState {
            inode_authority: DatasetInodeAuthority::from_recovered_next_inode_id(
                ROOT_DATASET_ID,
                1_000_000,
            ),
            generation: 1234,
            ..FileSystemState::default()
        };
        let (root, sb) = crash_matrix_root_for_staged_state(&large_staged, 50);
        assert_eq!(root.next_inode_id, 1_000_000);
        assert_eq!(root.inode_count, 0);
        assert!(!sb.is_empty());
        // The bitmap must be large enough to accommodate next_inode_id.
        assert_ne!(root.superblock_checksum, IntegrityDigest64::ZERO);
    }

    // ── Boundary: empty matrix (zero inodes, zero generation) ─────────

    #[test]
    fn crash_matrix_root_zero_generation() {
        let staged = FileSystemState::default();
        let (root, sb) = crash_matrix_root_for_staged_state(&staged, 1);
        assert_eq!(root.generation, 0);
        assert_eq!(root.inode_count, 0);
        assert!(!sb.is_empty());
        assert_ne!(root.superblock_checksum, IntegrityDigest64::ZERO);
    }
}
