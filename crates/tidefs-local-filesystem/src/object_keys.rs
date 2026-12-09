// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use tidefs_dataset_lifecycle::DatasetId;
use tidefs_local_object_store::ObjectKey;
use tidefs_types_vfs_core::InodeId;

use crate::constants::*;

/// Dataset-scoped key authority for one filesystem engine.
///
/// The all-zero root dataset retains the unreleased pre-dataset key layout.
/// Every named filesystem instead derives an independent key domain from its
/// stable 128-bit `DatasetId`, so equal inode, transaction, and content
/// identities in two filesystems cannot alias in the shared Pool.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FilesystemObjectKeyspace {
    dataset_id: DatasetId,
}

impl FilesystemObjectKeyspace {
    #[must_use]
    pub(crate) const fn new(dataset_id: DatasetId) -> Self {
        Self { dataset_id }
    }

    #[must_use]
    pub(crate) const fn dataset_id(self) -> DatasetId {
        self.dataset_id
    }

    #[must_use]
    pub(crate) fn scope(self, key: ObjectKey) -> ObjectKey {
        tidefs_pool_runtime::filesystem_object_key(self.dataset_id, key)
    }

    #[must_use]
    pub(crate) fn inode(self, inode_id: InodeId) -> ObjectKey {
        self.scope(inode_object_key(inode_id))
    }

    #[must_use]
    pub(crate) fn directory(self, inode_id: InodeId) -> ObjectKey {
        self.scope(directory_object_key(inode_id))
    }

    #[must_use]
    pub(crate) fn content(self, inode_id: InodeId, data_version: u64) -> ObjectKey {
        self.scope(content_object_key_for_version(inode_id, data_version))
    }

    #[must_use]
    pub(crate) fn content_chunk(
        self,
        inode_id: InodeId,
        data_version: u64,
        chunk_index: u64,
    ) -> ObjectKey {
        self.scope(content_chunk_object_key_for_version(
            inode_id,
            data_version,
            chunk_index,
        ))
    }

    #[must_use]
    pub(crate) fn content_dedup(self, fingerprint: &crate::types::ContentFingerprint) -> ObjectKey {
        self.scope(content_dedup_object_key(fingerprint))
    }

    #[must_use]
    pub(crate) fn content_dedup_refcount(
        self,
        fingerprint: &crate::types::ContentFingerprint,
    ) -> ObjectKey {
        self.scope(content_dedup_refcount_key(fingerprint))
    }

    #[must_use]
    pub(crate) fn root_slot(self, slot: u64) -> ObjectKey {
        self.scope(root_slot_object_key(slot))
    }

    #[must_use]
    pub(crate) fn transaction_superblock(self, transaction_id: u64) -> ObjectKey {
        self.scope(transaction_superblock_object_key(transaction_id))
    }

    #[must_use]
    pub(crate) fn transaction_manifest(self, transaction_id: u64) -> ObjectKey {
        self.scope(transaction_manifest_object_key(transaction_id))
    }

    #[must_use]
    pub(crate) fn transaction_inode(self, transaction_id: u64, inode_id: InodeId) -> ObjectKey {
        self.scope(transaction_inode_object_key(transaction_id, inode_id))
    }

    #[must_use]
    pub(crate) fn transaction_directory(self, transaction_id: u64, inode_id: InodeId) -> ObjectKey {
        self.scope(transaction_directory_object_key(transaction_id, inode_id))
    }

    #[must_use]
    pub(crate) fn transaction_snapshot(self, transaction_id: u64, name: &[u8]) -> ObjectKey {
        self.scope(transaction_snapshot_catalog_entry_object_key(
            transaction_id,
            name,
        ))
    }

    #[must_use]
    pub(crate) fn intent_log_entry(self, entry_id: u64) -> ObjectKey {
        self.scope(intent_log_entry_object_key(entry_id))
    }

    #[must_use]
    pub(crate) fn intent_log_data(self, entry_id: u64) -> ObjectKey {
        self.scope(intent_log_data_object_key(entry_id))
    }

    #[must_use]
    pub(crate) fn intent_log_head(self) -> ObjectKey {
        self.scope(intent_log_head_object_key())
    }

    #[must_use]
    pub(crate) fn space_counters(self) -> ObjectKey {
        self.scope(space_counters_object_key())
    }

    #[must_use]
    pub(crate) fn orphan_index(self) -> ObjectKey {
        self.scope(orphan_index_object_key())
    }

    #[must_use]
    pub(crate) fn feature_flags_roots(self) -> ObjectKey {
        self.scope(feature_flags_roots_object_key())
    }
}
pub(crate) fn retired_v0390_fixed_superblock_object_key() -> ObjectKey {
    ObjectKey::from_name(RETIRED_V0390_FIXED_SUPERBLOCK_OBJECT_NAME)
}

pub fn dataset_catalog_object_key() -> ObjectKey {
    ObjectKey::from_name(DATASET_CATALOG_OBJECT_NAME)
}

pub fn pool_properties_object_key() -> ObjectKey {
    ObjectKey::from_name(POOL_PROPERTIES_OBJECT_NAME)
}

pub fn inode_object_key(inode_id: InodeId) -> ObjectKey {
    ObjectKey::from_name(format!(
        "{FILESYSTEM_INODE_OBJECT_PREFIX}/{:016x}",
        inode_id.get()
    ))
}

pub fn directory_object_key(inode_id: InodeId) -> ObjectKey {
    ObjectKey::from_name(format!(
        "{FILESYSTEM_DIRECTORY_OBJECT_PREFIX}/{:016x}",
        inode_id.get()
    ))
}

// These bytes are durable. Build the literal parts at compile time, then
// write each u64 field directly into its sixteen-byte destination.
const HEX_WIDTH: usize = 16;
const CONTENT_INODE_START: usize = FILESYSTEM_CONTENT_OBJECT_PREFIX.len() + 1;
const CONTENT_VERSION_START: usize = CONTENT_INODE_START + HEX_WIDTH + 2;
const CONTENT_NAME_LEN: usize = CONTENT_VERSION_START + HEX_WIDTH;
const CONTENT_CHUNK_SEPARATOR: &[u8] = b"/chunk/";
const CONTENT_CHUNK_START: usize = CONTENT_NAME_LEN + CONTENT_CHUNK_SEPARATOR.len();
const CONTENT_CHUNK_NAME_LEN: usize = CONTENT_CHUNK_START + HEX_WIDTH;

const fn content_name_template<const N: usize>() -> [u8; N] {
    let mut name = [0; N];
    let prefix = FILESYSTEM_CONTENT_OBJECT_PREFIX.as_bytes();
    let mut i = 0;
    while i < prefix.len() {
        name[i] = prefix[i];
        i += 1;
    }
    name[CONTENT_INODE_START - 1] = b'/';
    name[CONTENT_VERSION_START - 2] = b'/';
    name[CONTENT_VERSION_START - 1] = b'v';
    if N == CONTENT_CHUNK_NAME_LEN {
        let mut i = 0;
        while i < CONTENT_CHUNK_SEPARATOR.len() {
            name[CONTENT_NAME_LEN + i] = CONTENT_CHUNK_SEPARATOR[i];
            i += 1;
        }
    }
    name
}

fn write_content_hex(name: &mut [u8], start: usize, mut value: u64) {
    const LOWER_HEX: &[u8; 16] = b"0123456789abcdef";
    for digit in name[start..start + HEX_WIDTH].iter_mut().rev() {
        *digit = LOWER_HEX[(value & 0xf) as usize];
        value >>= 4;
    }
}

// Review debt TFR-005: data_version is storage key material, not just mtime.
pub fn content_object_key_for_version(inode_id: InodeId, data_version: u64) -> ObjectKey {
    let mut name = const { content_name_template::<CONTENT_NAME_LEN>() };
    write_content_hex(&mut name, CONTENT_INODE_START, inode_id.get());
    write_content_hex(&mut name, CONTENT_VERSION_START, data_version);
    ObjectKey::from_name(&name)
}

pub fn content_chunk_object_key_for_version(
    inode_id: InodeId,
    data_version: u64,
    chunk_index: u64,
) -> ObjectKey {
    let mut name = const { content_name_template::<CONTENT_CHUNK_NAME_LEN>() };
    write_content_hex(&mut name, CONTENT_INODE_START, inode_id.get());
    write_content_hex(&mut name, CONTENT_VERSION_START, data_version);
    write_content_hex(&mut name, CONTENT_CHUNK_START, chunk_index);
    ObjectKey::from_name(&name)
}

pub fn root_slot_object_key(slot: u64) -> ObjectKey {
    ObjectKey::from_name(format!("{FILESYSTEM_ROOT_OBJECT_PREFIX}/{slot:02x}"))
}

pub fn transaction_superblock_object_key(transaction_id: u64) -> ObjectKey {
    ObjectKey::from_name(format!(
        "{FILESYSTEM_TRANSACTION_OBJECT_PREFIX}/{transaction_id:016x}/superblock"
    ))
}

pub fn transaction_manifest_object_key(transaction_id: u64) -> ObjectKey {
    ObjectKey::from_name(format!(
        "{FILESYSTEM_TRANSACTION_OBJECT_PREFIX}/{transaction_id:016x}/manifest"
    ))
}

pub fn transaction_inode_object_key(transaction_id: u64, inode_id: InodeId) -> ObjectKey {
    ObjectKey::from_name(format!(
        "{FILESYSTEM_TRANSACTION_OBJECT_PREFIX}/{transaction_id:016x}/inode/{:016x}",
        inode_id.get()
    ))
}

pub fn transaction_directory_object_key(transaction_id: u64, inode_id: InodeId) -> ObjectKey {
    ObjectKey::from_name(format!(
        "{FILESYSTEM_TRANSACTION_OBJECT_PREFIX}/{transaction_id:016x}/directory/{:016x}",
        inode_id.get()
    ))
}

pub fn intent_log_entry_object_key(entry_id: u64) -> ObjectKey {
    ObjectKey::from_name(format!(
        "{FILESYSTEM_INTENT_LOG_OBJECT_PREFIX}/entry/{entry_id:016x}"
    ))
}

/// Intent-log data payload for a given entry (stores write data for crash replay).
pub fn intent_log_data_object_key(entry_id: u64) -> ObjectKey {
    ObjectKey::from_name(format!(
        "{FILESYSTEM_INTENT_LOG_OBJECT_PREFIX}/data/{entry_id:016x}"
    ))
}

pub fn intent_log_head_object_key() -> ObjectKey {
    ObjectKey::from_name(format!("{FILESYSTEM_INTENT_LOG_OBJECT_PREFIX}/head"))
}

pub fn content_dedup_object_key(fingerprint: &crate::types::ContentFingerprint) -> ObjectKey {
    ObjectKey::from_name(format!(
        "tidefs.local-filesystem.v1.content-dedup/{fingerprint}"
    ))
}

/// Refcount key for a canonical dedup object.
///
/// Stores a little-endian u64 reference count in a dedicated object-store
/// key so the reclaim authority can determine when a canonical dedup object
/// has no remaining file references and can be freed.
pub fn content_dedup_refcount_key(fingerprint: &crate::types::ContentFingerprint) -> ObjectKey {
    ObjectKey::from_name(format!(
        "tidefs.local-filesystem.v1.content-dedup-refcount/{fingerprint}"
    ))
}

pub fn transaction_snapshot_catalog_entry_object_key(
    transaction_id: u64,
    name: &[u8],
) -> ObjectKey {
    let prefix = format!("{FILESYSTEM_SNAPSHOT_CATALOG_OBJECT_PREFIX}/{transaction_id:016x}/");
    let mut name_hex = String::new();
    for byte in name {
        use std::fmt::Write;
        write!(&mut name_hex, "{byte:02x}").unwrap();
    }
    ObjectKey::from_name(format!("{prefix}{name_hex}"))
}

/// Object key for the dataset space counters (logical used, reserved, etc.).
pub fn space_counters_object_key() -> ObjectKey {
    ObjectKey::from_name("tidefs:space:counters:v0")
}

/// Object key for the persisted orphan index B+tree.
pub fn orphan_index_object_key() -> ObjectKey {
    ObjectKey::from_name(crate::constants::FILESYSTEM_ORPHAN_INDEX_OBJECT_NAME)
}

/// Object key for the orphan index B+tree root pointer (u64).
/// Stored separately so the root survives independently of the full-log encoding.
pub fn orphan_index_root_object_key() -> ObjectKey {
    ObjectKey::from_name("tidefs:orphan-index-root:v0")
}

/// Object key for persisted dataset feature flags roots.
pub fn feature_flags_roots_object_key() -> ObjectKey {
    ObjectKey::from_name("tidefs:dataset:feature-flags-roots:v0")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_object_keys_match_durable_heap_formatted_names() {
        let values = [0, 1, 0xf, 0x10, 0xfedc_ba98_7654_3210, u64::MAX];
        for dataset in [
            DatasetId::from_bytes([0; 16]),
            DatasetId::from_bytes([0x42; 16]),
        ] {
            let keys = FilesystemObjectKeyspace::new(dataset);
            for id in values {
                let inode = InodeId::new(id);
                for version in values {
                    let parent =
                        format!("tidefs.local-filesystem.v1.content/{id:016x}/v{version:016x}");
                    let expected = tidefs_pool_runtime::filesystem_object_key(
                        dataset,
                        ObjectKey::from_name(&parent),
                    );
                    assert_eq!(keys.content(inode, version), expected);
                    for chunk in values {
                        let leaf = format!("{parent}/chunk/{chunk:016x}");
                        let expected = tidefs_pool_runtime::filesystem_object_key(
                            dataset,
                            ObjectKey::from_name(&leaf),
                        );
                        assert_eq!(keys.content_chunk(inode, version, chunk), expected);
                    }
                }
            }
        }
    }
}
