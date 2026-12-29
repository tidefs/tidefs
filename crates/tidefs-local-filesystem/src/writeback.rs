// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! ## Authority Classification (per docs/cache-authority-model.md)
//!
//! This DirtySet is **Authoritative** for dirty-state classification and
//! commit-group triggers.  It is the single source of truth for "what is
//! dirty" at the writeback accounting layer.  Every mutation falls into
//! exactly one dirty category (Data/Metadata/Catalog).
//!
// writeback.rs — dirty buffer lifecycle and accounting
//
// §4 of the writeback/transaction/durability design spec (#1190).
// The DirtySet is the single source of truth for "what is dirty."
// It tracks dirty state at per-inode granularity and accounts
// dirty bytes across data extents, metadata records, and catalog
// mutations.  The commit_group state machine reads dirty accounting from
// this layer when evaluating auto-sync triggers.

use std::collections::{BTreeMap, BTreeSet};

use tidefs_types_vfs_core::InodeId;

use crate::commit_group::DurabilityClass;

/// The charge belongs to the same membership row as the edits. Track
/// buffered writes separately: a truncate or a namespace operation is
/// never an independent overwrite just because it has the same price.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct InodeWork {
    pub bytes: u64,
    pub buffered: u32,
    pub metadata: u32,
    // Captured at admission, never reconstructed from byte totals or a
    // later inode image. Zero is not an accepted version.
    pub base_version: u64,
    pub base_size: u64,
    pub first_version: u64,
    pub last_version: u64,
    pub materialized_version: Option<std::num::NonZeroU64>,
    // Already accepted before the last handoff. These writes still own
    // bytes and permits but no longer advance the open group's clock.
    #[cfg(target_os = "linux")]
    pub inherited: u32,
}

/// Centralised dirty-state index for the writeback layer.
///
/// Every mutation to a filesystem object falls into exactly one of
/// three dirty categories (Data, Metadata, Catalog).  Categories
/// are tracked separately because they drive different durability
/// paths:
///
/// - Data-only dirty: triggers full data+metadata commit (steps 1-7)
/// - Metadata-only dirty: triggers metadata-only commit (steps 3-7)
/// - Catalog dirty: always forces pool-map commit
/// - None dirty: do_commit() returns immediately (unless intent log
///   is non-empty)
///   tidefs-queue-root: local_fs.dirty_set
///   admission: LocalAdmissionPermit  service_curve: filesystem-owned bounded work
#[derive(Clone, Debug, Default)]
pub(crate) struct DirtySet {
    /// Total data dirty bytes (padded record bytes) since last commit.
    pub data_bytes: u64,

    /// Count of metadata mutations (inode attrs, dir ops, etc.) since
    /// last commit.
    pub metadata_ops: u64,

    /// Inodes with any dirty flags (data_dirty, attr_dirty, xattr_dirty,
    /// or is_new).
    pub dirty_inodes: BTreeMap<InodeId, InodeWork>,

    /// Directories with dirty entry mutations (add/remove/rename).
    pub dirty_dirs: BTreeSet<InodeId>,

    /// Whether the derived catalog or pool-map needs a commit.
    pub catalog_dirty: bool,

    /// Total mutation count since last commit (coarse-grain trigger).
    pub dirty_op_count: u64,

}

impl DirtySet {
    /// Cache authority classification per docs/cache-authority-model.md.
    /// This DirtySet is Authoritative for dirty-state classification.
    #[allow(dead_code)]
    pub(crate) const CACHE_AUTHORITY_CLASS: &str = "Authoritative";
    /// Return the cache authority classification at runtime.
    #[allow(dead_code)]
    pub fn cache_authority_class(&self) -> &'static str {
        Self::CACHE_AUTHORITY_CLASS
    }

    /// True when no dirty state is tracked.
    pub fn is_clean(&self) -> bool {
        self.data_bytes == 0
            && self.metadata_ops == 0
            && self.dirty_inodes.is_empty()
            && self.dirty_dirs.is_empty()
            && !self.catalog_dirty
            && self.dirty_op_count == 0
    }

    /// Reset all dirty tracking to the empty state.
    /// Called after a successful SYNC phase completes.
    pub fn clear(&mut self) {
        self.data_bytes = 0;
        self.metadata_ops = 0;
        self.dirty_inodes.clear();
        self.dirty_dirs.clear();
        self.catalog_dirty = false;
        self.dirty_op_count = 0;
    }

    pub fn forget_inode(&mut self, inode_id: InodeId) {
        if let Some(row) = self.dirty_inodes.remove(&inode_id) {
            self.data_bytes = self.data_bytes.saturating_sub(row.bytes);
        }
    }

    /// Transfer the exact admitted work. The caller has verified the
    /// complete decomposition and keeps exclusive access through return.
    #[cfg(target_os = "linux")]
    pub(crate) fn detach_buffered(&mut self, id: InodeId) -> InodeWork {
        let row = self.dirty_inodes.remove(&id).expect("validated dirty inode");
        self.data_bytes -= row.bytes;
        self.metadata_ops -= u64::from(row.metadata);
        self.dirty_op_count -= u64::from(row.buffered) + u64::from(row.metadata);
        row
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn attach_buffered(&mut self, id: InodeId, row: InodeWork) -> bool {
        let std::collections::btree_map::Entry::Vacant(slot) = self.dirty_inodes.entry(id) else { return false; };
        slot.insert(row);
        self.data_bytes += row.bytes;
        self.metadata_ops += u64::from(row.metadata);
        self.dirty_op_count += u64::from(row.buffered) + u64::from(row.metadata);
        true
    }

    #[allow(dead_code)] // INTENT: writeback/dirty-set types for planned writeback daemon integration
    /// Derive the durability class from the current dirty profile.
    ///
    /// - Data bytes present or catalog dirty → DataAndMetadata
    /// - Only metadata operations          → MetadataOnly
    /// - Clean (caller gates on is_clean() + intent log separately)
    pub fn durability_class(&self) -> DurabilityClass {
        if self.is_clean() {
            return DurabilityClass::MetadataOnly;
        }
        if self.data_bytes > 0 || self.catalog_dirty {
            return DurabilityClass::DataAndMetadata;
        }
        DurabilityClass::MetadataOnly
    }

    // ── mutation accounting helpers ────────────────────────────
    #[allow(dead_code)] // INTENT: writeback/dirty-set types for planned writeback daemon integration
    /// Record a data write (write(2), truncate, fallocate).
    /// `bytes` is the padded record size written to the data
    /// SegmentStore.
    pub fn record_data_write(&mut self, inode_id: InodeId, bytes: u64) {
        self.data_bytes = self.data_bytes.saturating_add(bytes);
        self.dirty_op_count = self.dirty_op_count.saturating_add(1);
        let row = self.dirty_inodes.entry(inode_id).or_default();
        row.bytes = row.bytes.saturating_add(bytes);
    }

    pub fn record_buffered_write(&mut self, inode: InodeId, bytes: u64, version: u64, prior: u64, size: u64) {
        self.data_bytes = self.data_bytes.saturating_add(bytes);
        self.dirty_op_count = self.dirty_op_count.saturating_add(1);
        let row = self.dirty_inodes.entry(inode).or_default();
        row.bytes = row.bytes.saturating_add(bytes);
        if row.buffered == 0 {
            row.base_version = prior;
            row.base_size = size;
            row.first_version = version;
        } else if row.last_version != prior || row.base_size != size || version <= prior {
            // A replacement or a size transition breaks this accepted
            // lineage even if a later overwrite restores the old length.
            row.first_version = 0;
        }
        row.last_version = version;
        row.buffered = row.buffered.saturating_add(1);
    }
    /// Keep a close-materialization witness until the owning group retires.
    pub fn record_materialized(&mut self, inode: InodeId) {
        if let Some(row) = self.dirty_inodes.get_mut(&inode) {
            if row.buffered != 0 { row.materialized_version = std::num::NonZeroU64::new(row.last_version); }
        }
    }

    #[allow(dead_code)] // INTENT: writeback/dirty-set types for planned writeback daemon integration
    /// Record a metadata mutation (chmod, chown, utimes, setxattr,
    /// snapshot create, etc.) on `inode_id`.
    pub fn record_metadata_op(&mut self, inode_id: InodeId) {
        self.metadata_ops = self.metadata_ops.saturating_add(1);
        let row = self.dirty_inodes.entry(inode_id).or_default();
        row.metadata = row.metadata.saturating_add(1);
        self.dirty_op_count = self.dirty_op_count.saturating_add(1);
    }
    #[allow(dead_code)] // INTENT: writeback/dirty-set types for planned writeback daemon integration
    /// Record a directory-entry mutation (mkdir, unlink, rename)
    /// on the parent directory `inode_id`.
    pub fn record_dir_op(&mut self, inode_id: InodeId) {
        self.metadata_ops = self.metadata_ops.saturating_add(1);
        self.dirty_dirs.insert(inode_id);
        self.dirty_op_count = self.dirty_op_count.saturating_add(1);
    }
    #[allow(dead_code)] // INTENT: writeback/dirty-set types for planned writeback daemon integration
    /// Record a content mutation (truncate that frees extents,
    /// punch_hole) without byte count change.
    pub fn record_content_mutation(&mut self, inode_id: InodeId) {
        self.dirty_inodes.entry(inode_id).or_default();
        self.dirty_op_count = self.dirty_op_count.saturating_add(1);
    }
    #[allow(dead_code)] // INTENT: writeback/dirty-set types for planned writeback daemon integration
    /// Mark the catalog as needing a pool-map commit.
    pub fn mark_catalog_dirty(&mut self) {
        self.catalog_dirty = true;
        self.dirty_op_count = self.dirty_op_count.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u64) -> InodeId {
        InodeId::new(n)
    }

    #[test]
    fn dirty_set_starts_clean() {
        let ds = DirtySet::default();
        assert!(ds.is_clean());
        assert_eq!(ds.durability_class(), DurabilityClass::MetadataOnly);
    }

    #[test]
    fn data_write_makes_dirty() {
        let mut ds = DirtySet::default();
        ds.record_data_write(id(1), 4096);
        assert!(!ds.is_clean());
        assert_eq!(ds.data_bytes, 4096);
        assert!(ds.dirty_inodes.contains_key(&id(1)));
        assert_eq!(ds.dirty_op_count, 1);
        assert_eq!(ds.dirty_inodes[&id(1)].bytes, 4096);
    }

    #[test]
    fn data_write_yields_data_and_metadata_class() {
        let mut ds = DirtySet::default();
        ds.record_data_write(id(1), 4096);
        assert_eq!(ds.durability_class(), DurabilityClass::DataAndMetadata);
    }

    #[test]
    fn metadata_only_yields_metadata_only_class() {
        let mut ds = DirtySet::default();
        ds.record_metadata_op(id(2));
        assert!(ds.dirty_inodes.contains_key(&id(2)));
        assert_eq!(ds.metadata_ops, 1);
        assert_eq!(ds.durability_class(), DurabilityClass::MetadataOnly);
    }

    #[test]
    fn dir_op_tracks_dirty_dirs() {
        let mut ds = DirtySet::default();
        ds.record_dir_op(id(3));
        assert!(ds.dirty_dirs.contains(&id(3)));
        assert_eq!(ds.metadata_ops, 1);
        assert_eq!(ds.dirty_op_count, 1);
    }

    #[test]
    fn catalog_dirty_forces_data_and_metadata() {
        let mut ds = DirtySet::default();
        ds.mark_catalog_dirty();
        assert!(ds.catalog_dirty);
        assert_eq!(ds.durability_class(), DurabilityClass::DataAndMetadata);
    }

    #[test]
    fn clear_resets_everything() {
        let mut ds = DirtySet::default();
        ds.record_data_write(id(1), 4096);
        ds.record_metadata_op(id(2));
        ds.record_dir_op(id(3));
        ds.mark_catalog_dirty();
        assert!(!ds.is_clean());
        ds.clear();
        assert!(ds.is_clean());
        assert_eq!(ds.data_bytes, 0);
        assert_eq!(ds.metadata_ops, 0);
        assert!(ds.dirty_inodes.is_empty());
        assert!(ds.dirty_dirs.is_empty());
        assert!(!ds.catalog_dirty);
        assert_eq!(ds.dirty_op_count, 0);
    }

    #[test]
    fn forget_inode_drops_per_inode_data_bytes() {
        let mut ds = DirtySet::default();
        ds.record_data_write(id(1), 4096);
        ds.record_data_write(id(2), 1024);

        ds.forget_inode(id(1));

        assert_eq!(ds.data_bytes, 1024);
        assert!(!ds.dirty_inodes.contains_key(&id(1)));
        assert!(ds.dirty_inodes.contains_key(&id(2)));
    }

    #[test]
    fn saturation_handles_extreme_counts() {
        let mut ds = DirtySet {
            data_bytes: u64::MAX,
            ..DirtySet::default()
        };
        ds.record_data_write(id(1), 1);
        assert_eq!(ds.data_bytes, u64::MAX);
    }
}
