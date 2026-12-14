// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::collections::{hash_map::RandomState, BTreeMap};
use std::mem::size_of;

use tidefs_cache_core::{BudgetCategory, BudgetPartitionKey, Governor};

#[cfg(test)]
use tidefs_local_object_store::LocalObjectStore;
use tidefs_local_object_store::{pool::Pool, ObjectKey};
use tidefs_types_vfs_core::{InodeId, ROOT_INODE_ID};

use crate::constants::*;
#[cfg(test)]
use crate::content::read_content_layout_from_store;
use crate::content::{
    content_chunk_count, content_chunk_len, content_chunk_start, find_chunk_in_manifest,
    overlay_chunk_index_bounds, overlay_chunk_writes_only_zeros,
    range_intersects_overlay, retained_content_chunk_ref, ContentOverlayPatch,
    MountedContentReadAuthority,
};
use crate::encoding::{
    compute_content_fingerprint, decode_content, decode_content_chunk, decode_content_chunk_exact,
    decode_content_chunk_frame, decode_content_manifest, decode_dedup_redirect, is_dedup_redirect,
    split_inline_checksum,
};
use crate::error::FileSystemError;
use crate::object_keys::{
    content_chunk_object_key_for_version, content_dedup_object_key, content_object_key_for_version,
    FilesystemObjectKeyspace,
};
use crate::records::ContentLayout;
use crate::types::*;
use crate::{FileSystemState, Result};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AuthenticatedContentIdentity {
    inode_id: InodeId,
    size: u64,
    data_version: u64,
}

impl From<&InodeRecord> for AuthenticatedContentIdentity {
    fn from(record: &InodeRecord) -> Self {
        Self {
            inode_id: record.inode_id,
            size: record.size,
            data_version: record.data_version,
        }
    }
}

#[derive(Debug)]
struct AuthenticatedInodeAllocation {
    identity: AuthenticatedContentIdentity,
    rows: Box<[(ObjectKey, u64)]>,
}

type LiveAllocationIndex = hashbrown::HashMap<InodeId, AuthenticatedInodeAllocation, RandomState>;

#[derive(Debug)]
struct RetainedAllocation {
    roots: Box<[CommittedRootSummary]>,
    rows: Box<[(ObjectKey, u64)]>,
    // Drop the retained allocations before returning their credit.
    _charge: Option<RetainedAllocationCharge>,
}

#[derive(Debug)]
struct RetainedAllocationCharge {
    governor: Governor,
    dataset: BudgetPartitionKey,
    bytes: u64,
}

impl Drop for RetainedAllocationCharge {
    fn drop(&mut self) {
        self.governor
            .release_for_partition(self.dataset, BudgetCategory::InodeState, self.bytes);
    }
}

/// Mount-local allocation maps already authenticated through current Pool
/// receipt authority.
///
/// Capacity planning keys live entries by the complete content identity, not
/// metadata generation, so unrelated chmod/link/timestamp changes do not make
/// the filesystem reread payloads. An externally discovered size or
/// data-version change must pass the normal Pool-backed layout and chunk reads.
/// A locally emitted layout may be recorded after all of its receipt-producing
/// writes succeed, because that path already owns the persisted placement
/// authority. Retained-root entries are reusable only for the exact ordered
/// root set that was authenticated.
#[derive(Debug, Default)]
pub(crate) struct AuthenticatedContentAllocationCache {
    live_inodes: LiveAllocationIndex,
    budget: Option<(Governor, BudgetPartitionKey)>,
    live_row_bytes: u64,
    retained: Option<RetainedAllocation>,
}

impl AuthenticatedContentAllocationCache {
    pub(crate) fn set_budget(&mut self, governor: Governor, partition: BudgetPartitionKey) {
        self.invalidate();
        self.budget = Some((governor, partition));
    }

    pub(crate) fn live_entries(&self, record: &InodeRecord) -> Option<&[(ObjectKey, u64)]> {
        let cached = self.live_inodes.get(&record.inode_id)?;
        (cached.identity == AuthenticatedContentIdentity::from(record)).then_some(&cached.rows)
    }

    pub(crate) fn record_live_entries(
        &mut self,
        record: &InodeRecord,
        entries: &BTreeMap<ObjectKey, u64>,
    ) {
        if self.try_record_live_entries(record, entries).is_none() {
            self.forget_live_inode(record.inode_id);
        }
    }

    fn try_record_live_entries(
        &mut self,
        record: &InodeRecord,
        entries: &BTreeMap<ObjectKey, u64>,
    ) -> Option<()> {
        let old_rows = self.live_inodes.get(&record.inode_id).map(|entry| entry.rows.len());
        let old_bytes = old_rows.unwrap_or(0) * size_of::<(ObjectKey, u64)>();
        let row_bytes = entries.len().checked_mul(size_of::<(ObjectKey, u64)>())?;
        let mut refill = None;
        if old_rows.is_none() && self.live_inodes.len() == self.live_inodes.capacity() {
            // Measure actual backing independently before committing a refill.
            let mut next = LiveAllocationIndex::with_hasher(self.live_inodes.hasher().clone());
            next.try_reserve(self.live_inodes.len().saturating_mul(2).max(4)).ok()?;
            refill = Some(next);
        }
        let old_storage = old_bytes.checked_add(self.live_inodes.allocation_size())?;
        let new_storage = row_bytes.checked_add(refill.as_ref().unwrap_or(&self.live_inodes).allocation_size())?;
        let growth = u64::try_from(new_storage.saturating_sub(old_storage)).ok()?;
        if let Some((governor, partition)) = &self.budget {
            if growth != 0 {
                governor.admit_for_partition(*partition, BudgetCategory::InodeState, growth).ok()?;
            }
        }
        let mut rows = Vec::new();
        if rows.try_reserve_exact(entries.len()).is_err() {
            self.release_live_bytes(growth);
            return None;
        }
        rows.extend(entries.iter().map(|(&key, &bytes)| (key, bytes)));
        if let Some(mut next) = refill {
            next.extend(self.live_inodes.drain());
            self.live_inodes = next;
        }
        self.live_inodes.insert(record.inode_id, AuthenticatedInodeAllocation {
            identity: AuthenticatedContentIdentity::from(record),
            rows: rows.into_boxed_slice(),
        });
        self.live_row_bytes = self.live_row_bytes - old_bytes as u64 + row_bytes as u64;
        self.release_live_bytes(old_storage.saturating_sub(new_storage) as u64);
        Some(())
    }

    fn release_live_bytes(&self, bytes: u64) {
        if bytes != 0 {
            if let Some((governor, partition)) = &self.budget {
                governor.release_for_partition(*partition, BudgetCategory::InodeState, bytes);
            }
        }
    }

    fn release_empty_index(&mut self, mut bytes: u64) {
        if self.live_inodes.is_empty() {
            bytes += self.live_inodes.allocation_size() as u64;
            self.live_inodes = LiveAllocationIndex::default();
        }
        if bytes != 0 {
            self.release_live_bytes(bytes);
        }
    }

    pub(crate) fn forget_live_inode(&mut self, inode_id: InodeId) {
        if let Some(entry) = self.live_inodes.remove(&inode_id) {
            let bytes = (entry.rows.len() * size_of::<(ObjectKey, u64)>()) as u64;
            drop(entry);
            self.live_row_bytes -= bytes;
            self.release_empty_index(bytes);
        }
    }

    pub(crate) fn retain_live_inodes(&mut self, live_inodes: &std::collections::BTreeSet<InodeId>) {
        let before = self.live_row_bytes;
        self.live_inodes.retain(|inode_id, entry| {
            if live_inodes.contains(inode_id) {
                return true;
            }
            self.live_row_bytes -= (entry.rows.len() * size_of::<(ObjectKey, u64)>()) as u64;
            false
        });
        self.release_empty_index(before - self.live_row_bytes);
    }

    fn clear_live_entries(&mut self) {
        let bytes = self.live_row_bytes + self.live_inodes.allocation_size() as u64;
        self.live_inodes = LiveAllocationIndex::default();
        self.live_row_bytes = 0;
        if bytes != 0 {
            self.release_live_bytes(bytes);
        }
    }

    pub(crate) fn retained_entries(
        &self,
        retained_roots: &[CommittedRootSummary],
    ) -> Option<&[(ObjectKey, u64)]> {
        let entry = self.retained.as_ref()?;
        (entry.roots.as_ref() == retained_roots).then_some(entry.rows.as_ref())
    }

    pub(crate) fn record_retained_entries(
        &mut self,
        roots: Vec<CommittedRootSummary>,
        entries: &BTreeMap<ObjectKey, u64>,
    ) {
        self.retained = None;
        self.retained = self.prepare_retained_entries(roots, entries);
    }

    fn prepare_retained_entries(
        &self,
        roots: Vec<CommittedRootSummary>,
        entries: &BTreeMap<ObjectKey, u64>,
    ) -> Option<RetainedAllocation> {
        let root_bytes = roots.len().checked_mul(size_of::<CommittedRootSummary>())?;
        let row_bytes = entries.len().checked_mul(size_of::<(ObjectKey, u64)>())?;
        let bytes = u64::try_from(root_bytes.checked_add(row_bytes)?).ok()?;
        let charge = match &self.budget {
            Some((governor, dataset)) if bytes != 0 => {
                governor.admit_for_partition(*dataset, BudgetCategory::InodeState, bytes).ok()?;
                Some(RetainedAllocationCharge { governor: governor.clone(), dataset: *dataset, bytes })
            }
            _ => None,
        };
        let mut rows = Vec::new();
        rows.try_reserve_exact(entries.len()).ok()?;
        rows.extend(entries.iter().map(|(&key, &bytes)| (key, bytes)));
        Some(RetainedAllocation {
            roots: roots.into_boxed_slice(),
            rows: rows.into_boxed_slice(),
            _charge: charge,
        })
    }

    pub(crate) fn forget_released_root<'a>(
        &mut self,
        root: &CommittedRootSummary,
        mut retained: impl Iterator<Item = &'a CommittedRootSummary>,
    ) {
        if self.retained.as_ref().is_some_and(|entry| entry.roots.contains(root))
            && !retained.any(|other| other == root)
        {
            self.retained = None;
        }
    }

    pub(crate) fn invalidate(&mut self) {
        self.clear_live_entries();
        self.retained = None;
    }
}

impl Drop for AuthenticatedContentAllocationCache {
    fn drop(&mut self) {
        self.clear_live_entries();
    }
}

pub(crate) fn content_allocation_entries_for_state_pool(
    pool: &Pool,
    state: &FileSystemState,
) -> Result<BTreeMap<ObjectKey, u64>> {
    let keyspace = FilesystemObjectKeyspace::new(state.dataset_id());
    let mut entries = BTreeMap::new();
    for inode in state.inodes.values() {
        if inode.is_file_like() {
            merge_allocation_entries(
                &mut entries,
                content_allocation_entries_for_inode_pool_in_keyspace(pool, inode, keyspace)?,
            );
        }
    }
    Ok(entries)
}

pub(crate) fn content_allocation_entries_for_inode_pool_in_keyspace(
    pool: &Pool,
    inode: &InodeRecord,
    keyspace: FilesystemObjectKeyspace,
) -> Result<BTreeMap<ObjectKey, u64>> {
    let reader = MountedContentReadAuthority::for_dataset(pool, keyspace.dataset_id());
    let layout = reader.read_layout(inode.inode_id, inode)?;
    if let ContentLayout::Chunked(manifest) = &layout {
        for chunk_ref in &manifest.chunks {
            if !chunk_ref.is_hole() {
                let _ = reader.read_chunk(inode.inode_id, chunk_ref)?;
            }
        }
    }
    Ok(
        content_allocation_entries_for_layout(inode.inode_id, &layout)?
            .into_iter()
            .map(|(key, grains)| (keyspace.scope(key), grains))
            .collect(),
    )
}

pub(crate) fn content_allocation_entries_for_layout(
    inode_id: InodeId,
    layout: &ContentLayout,
) -> Result<BTreeMap<ObjectKey, u64>> {
    let mut entries = BTreeMap::new();
    match layout {
        ContentLayout::Inline(content) => {
            let grains = inline_allocation_bytes(content.bytes.len() as u64)?;
            entries.insert(
                content_object_key_for_version(inode_id, content.data_version),
                grains,
            );
        }
        ContentLayout::Chunked(manifest) => {
            for chunk_ref in &manifest.chunks {
                // Hole (sparse) chunks consume no storage.
                if chunk_ref.is_hole() {
                    continue;
                }
                let grains = u64::from(manifest.chunk_size);
                entries.insert(
                    content_chunk_object_key_for_version(
                        manifest.inode_id,
                        chunk_ref.data_version,
                        chunk_ref.chunk_index,
                    ),
                    grains,
                );
            }
        }
    }
    Ok(entries)
}

/// A growing hole copy ends at the new EOF, so only predecessor chunks
/// before its start can survive. Predict both their allocation and birth
/// keys before staging, including any boundary shared with a snapshot.
pub(crate) fn planned_growing_hole_copy_entries(
    old_layout: &ContentLayout,
    new_record: &InodeRecord,
    hole_start: u64,
) -> Result<BTreeMap<ObjectKey, u64>> {
    let grain = old_layout.write_chunk_size();
    let mut entries = BTreeMap::new();
    let mut insert = |index, birth| {
        entries.insert(
            content_chunk_object_key_for_version(new_record.inode_id, birth, index),
            u64::from(grain),
        );
    };
    match old_layout {
        ContentLayout::Inline(content) => {
            let prefix = hole_start.min(content.bytes.len() as u64) as usize;
            for (index, bytes) in content.bytes[..prefix].chunks(grain as usize).enumerate() {
                if bytes.iter().any(|&byte| byte != 0) {
                    insert(index as u64, new_record.data_version);
                }
            }
        }
        ContentLayout::Chunked(manifest) => {
            for row in &manifest.chunks {
                let start = content_chunk_start(grain, row.chunk_index)?;
                if start >= hole_start {
                    break;
                }
                if row.is_hole() {
                    continue;
                }
                let end = start + u64::from(row.len);
                let len = content_chunk_len(grain, new_record.size, row.chunk_index)?;
                let birth = if len == row.len && end <= hole_start {
                    row.data_version
                } else {
                    new_record.data_version
                };
                insert(row.chunk_index, birth);
            }
        }
    }
    Ok(entries)
}

pub(crate) fn planned_chunk_allocation_entries_for_full_content(
    record: &InodeRecord,
) -> Result<BTreeMap<ObjectKey, u64>> {
    let mut entries = BTreeMap::new();
    for chunk_index in 0..content_chunk_count(content_chunk_size(), record.size)? {
        let grains = u64::from(content_chunk_size());
        entries.insert(
            content_chunk_object_key_for_version(record.inode_id, record.data_version, chunk_index),
            grains,
        );
    }
    Ok(entries)
}

pub(crate) fn planned_reflink_allocation_entries_for_source_layout(
    dest_record: &InodeRecord,
    source_layout: &ContentLayout,
) -> Result<BTreeMap<ObjectKey, u64>> {
    let mut entries = BTreeMap::new();
    match source_layout {
        ContentLayout::Inline(content) => {
            let len =
                u64::try_from(content.bytes.len()).map_err(|_| FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            let grains = inline_allocation_bytes(len)?;
            if grains > 0 {
                entries.insert(
                    content_object_key_for_version(dest_record.inode_id, dest_record.data_version),
                    grains,
                );
            }
        }
        ContentLayout::Chunked(manifest) => {
            for chunk_ref in &manifest.chunks {
                if chunk_ref.is_hole() {
                    continue;
                }
                entries.insert(
                    content_chunk_object_key_for_version(
                        dest_record.inode_id,
                        dest_record.data_version,
                        chunk_ref.chunk_index,
                    ),
                    u64::from(manifest.chunk_size),
                );
            }
        }
    }
    Ok(entries)
}

pub(crate) fn materialized_content_bytes_for_layout(layout: &ContentLayout) -> Result<u64> {
    match layout {
        ContentLayout::Inline(content) => {
            u64::try_from(content.bytes.len()).map_err(|_| FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })
        }
        ContentLayout::Chunked(manifest) => manifest
            .chunks
            .iter()
            .filter(|chunk_ref| !chunk_ref.is_hole())
            .try_fold(0_u64, |sum, chunk_ref| {
                sum.checked_add(u64::from(chunk_ref.len))
                    .ok_or(FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    })
            }),
    }
}

#[cfg(test)]
pub(crate) fn planned_chunk_allocation_entries_for_overlay(
    store: &LocalObjectStore,
    old_record: &InodeRecord,
    new_record: &InodeRecord,
    overlay_offset: u64,
    overlay_bytes: &[u8],
    allow_holes: bool,
) -> Result<BTreeMap<ObjectKey, u64>> {
    let old_layout = read_content_layout_from_store(store, old_record.inode_id, old_record)?;
    planned_chunk_allocation_entries_for_overlay_layout(
        &old_layout,
        old_record,
        new_record,
        overlay_offset,
        overlay_bytes,
        allow_holes,
    )
}

pub(crate) fn planned_chunk_allocation_entries_for_overlay_layout(
    old_layout: &ContentLayout,
    old_record: &InodeRecord,
    new_record: &InodeRecord,
    overlay_offset: u64,
    overlay_bytes: &[u8],
    allow_holes: bool,
) -> Result<BTreeMap<ObjectKey, u64>> {
    let mut entries = BTreeMap::new();
    if allow_holes && overlay_bytes.is_empty() {
        if let crate::records::ContentLayout::Chunked(manifest) = old_layout {
            let new_chunk_count = content_chunk_count(old_layout.write_chunk_size(), new_record.size)?;
            for old_ref in &manifest.chunks {
                if old_ref.is_hole() || old_ref.chunk_index >= new_chunk_count {
                    continue;
                }
                let expected_len = content_chunk_len(old_layout.write_chunk_size(), new_record.size, old_ref.chunk_index)?;
                let data_version = if old_ref.len == expected_len {
                    old_ref.data_version
                } else {
                    new_record.data_version
                };
                let grains = u64::from(old_layout.write_chunk_size());
                entries.insert(
                    content_chunk_object_key_for_version(
                        new_record.inode_id,
                        data_version,
                        old_ref.chunk_index,
                    ),
                    grains,
                );
            }
            return Ok(entries);
        }
    }
    if allow_holes && old_record.size == new_record.size && !overlay_bytes.is_empty() {
        if let crate::records::ContentLayout::Chunked(manifest) = old_layout {
            for old_ref in &manifest.chunks {
                if old_ref.is_hole() {
                    continue;
                }
                let new_len = content_chunk_len(old_layout.write_chunk_size(), new_record.size, old_ref.chunk_index)?;
                if old_ref.len != new_len {
                    continue;
                }
                let chunk_start = content_chunk_start(old_layout.write_chunk_size(), old_ref.chunk_index)?;
                let chunk_end = chunk_start.checked_add(u64::from(new_len)).ok_or(
                    FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    },
                )?;
                if range_intersects_overlay(chunk_start, chunk_end, overlay_offset, overlay_bytes)?
                {
                    continue;
                }
                let grains = u64::from(old_layout.write_chunk_size());
                entries.insert(
                    content_chunk_object_key_for_version(
                        new_record.inode_id,
                        old_ref.data_version,
                        old_ref.chunk_index,
                    ),
                    grains,
                );
            }
            if let Some((first_overlay_chunk, last_overlay_chunk)) =
                overlay_chunk_index_bounds(old_layout.write_chunk_size(), new_record.size, overlay_offset, overlay_bytes.len())?
            {
                for chunk_index in first_overlay_chunk..=last_overlay_chunk {
                    let len = content_chunk_len(old_layout.write_chunk_size(), new_record.size, chunk_index)?;
                    let old_chunk_is_sparse_zero = find_chunk_in_manifest(manifest, chunk_index)
                        .is_none_or(crate::records::ContentChunkRef::is_hole);
                    if old_chunk_is_sparse_zero
                        && overlay_chunk_writes_only_zeros(
                            old_layout.write_chunk_size(),
                            chunk_index,
                            len,
                            overlay_offset,
                            overlay_bytes,
                        )?
                    {
                        continue;
                    }

                    let grains = u64::from(old_layout.write_chunk_size());
                    entries.insert(
                        content_chunk_object_key_for_version(
                            new_record.inode_id,
                            new_record.data_version,
                            chunk_index,
                        ),
                        grains,
                    );
                }
            }
            return Ok(entries);
        }
    }
    if allow_holes && old_record.size != new_record.size && !overlay_bytes.is_empty() {
        if let crate::records::ContentLayout::Chunked(manifest) = old_layout {
            let new_chunk_count = content_chunk_count(old_layout.write_chunk_size(), new_record.size)?;
            for old_ref in &manifest.chunks {
                if old_ref.is_hole() || old_ref.chunk_index >= new_chunk_count {
                    continue;
                }
                let new_len = content_chunk_len(old_layout.write_chunk_size(), new_record.size, old_ref.chunk_index)?;
                let chunk_start = content_chunk_start(old_layout.write_chunk_size(), old_ref.chunk_index)?;
                let chunk_end = chunk_start.checked_add(u64::from(new_len)).ok_or(
                    FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    },
                )?;
                if range_intersects_overlay(chunk_start, chunk_end, overlay_offset, overlay_bytes)?
                {
                    continue;
                }

                let data_version = if old_ref.len == new_len {
                    old_ref.data_version
                } else {
                    new_record.data_version
                };
                let grains = u64::from(old_layout.write_chunk_size());
                entries.insert(
                    content_chunk_object_key_for_version(
                        new_record.inode_id,
                        data_version,
                        old_ref.chunk_index,
                    ),
                    grains,
                );
            }
            if let Some((first_overlay_chunk, last_overlay_chunk)) =
                overlay_chunk_index_bounds(old_layout.write_chunk_size(), new_record.size, overlay_offset, overlay_bytes.len())?
            {
                for chunk_index in first_overlay_chunk..=last_overlay_chunk {
                    let len = content_chunk_len(old_layout.write_chunk_size(), new_record.size, chunk_index)?;
                    let old_chunk_is_sparse_zero =
                        match find_chunk_in_manifest(manifest, chunk_index) {
                            Some(chunk_ref) => chunk_ref.is_hole(),
                            None => true,
                        };
                    if old_chunk_is_sparse_zero
                        && overlay_chunk_writes_only_zeros(
                            old_layout.write_chunk_size(),
                            chunk_index,
                            len,
                            overlay_offset,
                            overlay_bytes,
                        )?
                    {
                        continue;
                    }

                    let grains = u64::from(old_layout.write_chunk_size());
                    entries.insert(
                        content_chunk_object_key_for_version(
                            new_record.inode_id,
                            new_record.data_version,
                            chunk_index,
                        ),
                        grains,
                    );
                }
            }
            return Ok(entries);
        }
    }
    for chunk_index in 0..content_chunk_count(old_layout.write_chunk_size(), new_record.size)? {
        if let Some(retained) = retained_content_chunk_ref(
            old_layout,
            old_record.size,
            new_record.size,
            overlay_offset,
            overlay_bytes,
            chunk_index,
        )? {
            if retained.is_hole() {
                continue;
            }
            let grains = u64::from(old_layout.write_chunk_size());
            entries.insert(
                content_chunk_object_key_for_version(
                    new_record.inode_id,
                    retained.data_version,
                    retained.chunk_index,
                ),
                grains,
            );
            continue;
        }
        if allow_holes {
            // Preserve sparse holes that the write doesn't touch. Chunks that
            // have no old data and no overlay stay absent from the manifest and
            // consume no capacity.
            let cstart = content_chunk_start(old_layout.write_chunk_size(), chunk_index)?;
            let cend = cstart
                .checked_add(u64::from(content_chunk_len(old_layout.write_chunk_size(), new_record.size, chunk_index)?))
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            if !range_intersects_overlay(cstart, cend, overlay_offset, overlay_bytes)? {
                let can_skip_hole = match old_layout {
                    crate::records::ContentLayout::Chunked(manifest) => {
                        find_chunk_in_manifest(manifest, chunk_index).is_none()
                            || cstart >= old_record.size
                    }
                    crate::records::ContentLayout::Inline(_) => cstart >= old_record.size,
                };
                if can_skip_hole {
                    continue;
                }
            }
        }
        let grains = u64::from(old_layout.write_chunk_size());
        entries.insert(
            content_chunk_object_key_for_version(
                new_record.inode_id,
                new_record.data_version,
                chunk_index,
            ),
            grains,
        );
    }
    Ok(entries)
}

pub(crate) fn planned_chunk_allocation_entries_for_patch_batch_layout(
    old_layout: &ContentLayout,
    new_record: &InodeRecord,
    patches: &[ContentOverlayPatch<'_>],
    allow_holes: bool,
) -> Result<BTreeMap<ObjectKey, u64>> {
    let mut entries = BTreeMap::new();
    if !allow_holes {
        return Err(FileSystemError::Unsupported {
            operation: "patch batch allocation planning",
            reason: "batch writeback optimization requires sparse-hole authority",
        });
    }
    let crate::records::ContentLayout::Chunked(manifest) = old_layout else {
        return Err(FileSystemError::Unsupported {
            operation: "patch batch allocation planning",
            reason: "batch writeback optimization requires chunked content",
        });
    };

    let mut patched_chunks: BTreeMap<u64, Vec<ContentOverlayPatch<'_>>> = BTreeMap::new();
    for patch in patches {
        let Some((first_chunk, last_chunk)) =
            overlay_chunk_index_bounds(manifest.chunk_size, new_record.size, patch.offset, patch.bytes.len())?
        else {
            continue;
        };
        for chunk_index in first_chunk..=last_chunk {
            patched_chunks.entry(chunk_index).or_default().push(*patch);
        }
    }

    let chunk_count = content_chunk_count(manifest.chunk_size, new_record.size)?;
    for old_ref in &manifest.chunks {
        if old_ref.chunk_index >= chunk_count
            || old_ref.is_hole()
            || patched_chunks.contains_key(&old_ref.chunk_index)
        {
            continue;
        }
        let new_len = content_chunk_len(manifest.chunk_size, new_record.size, old_ref.chunk_index)?;
        let data_version = if old_ref.len == new_len {
            old_ref.data_version
        } else {
            new_record.data_version
        };
        let grains = u64::from(manifest.chunk_size);
        entries.insert(
            content_chunk_object_key_for_version(
                new_record.inode_id,
                data_version,
                old_ref.chunk_index,
            ),
            grains,
        );
    }

    for (chunk_index, chunk_patches) in patched_chunks {
        let len = content_chunk_len(manifest.chunk_size, new_record.size, chunk_index)?;
        let old_chunk_is_sparse_zero = match find_chunk_in_manifest(manifest, chunk_index) {
            Some(chunk_ref) => chunk_ref.is_hole(),
            None => true,
        };
        let patch_bytes_all_zero = chunk_patches.iter().try_fold(true, |all_zero, patch| {
            Ok::<bool, FileSystemError>(
                all_zero
                    && overlay_chunk_writes_only_zeros(
                        manifest.chunk_size,
                        chunk_index,
                        len,
                        patch.offset,
                        patch.bytes,
                    )?,
            )
        })?;
        if old_chunk_is_sparse_zero && patch_bytes_all_zero {
            continue;
        }

        let grains = u64::from(manifest.chunk_size);
        entries.insert(
            content_chunk_object_key_for_version(
                new_record.inode_id,
                new_record.data_version,
                chunk_index,
            ),
            grains,
        );
    }
    Ok(entries)
}

// Inline bytes have no stored record width. Chunked files instead own one
// native slot per non-hole row, including a partial final row. Use that same
// width in planned charges and in the allocation union reconstructed on import.
fn inline_allocation_bytes(len: u64) -> Result<u64> {
    let grain = u64::from(content_chunk_size());
    len.div_ceil(grain).checked_mul(grain)
        .ok_or(FileSystemError::SizeOverflow { requested: u64::MAX })
}

pub(crate) fn merge_allocation_entries(
    target: &mut BTreeMap<ObjectKey, u64>,
    source: impl IntoIterator<Item = (ObjectKey, u64)>,
) {
    for (key, bytes) in source {
        target
            .entry(key)
            .and_modify(|existing| *existing = (*existing).max(bytes))
            .or_insert(bytes);
    }
}

pub(crate) fn allocation_bytes(entries: &BTreeMap<ObjectKey, u64>) -> Result<u64> {
    allocation_rows_bytes(entries.values().copied())
}

pub(crate) fn allocation_rows_bytes(mut bytes: impl Iterator<Item = u64>) -> Result<u64> {
    bytes.try_fold(0_u64, |sum, bytes| {
        sum.checked_add(bytes)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })
    })
}

pub(crate) fn next_generation_after(generation: u64) -> u64 {
    generation.saturating_add(1).max(1)
}

pub(crate) fn next_allocated_inode_id(state: &FileSystemState) -> u64 {
    state
        .next_inode_id_raw()
        .max(ROOT_INODE_ID.get().saturating_add(1))
}

fn dedup_canonical_chunk_is_current(
    pool: &tidefs_local_object_store::pool::Pool,
    canonical_key: ObjectKey,
    expected_len: Option<u32>,
    keyspace: FilesystemObjectKeyspace,
) -> bool {
    use tidefs_local_object_store::DeviceIoClass;

    let read = pool.get_with_current_receipt(DeviceIoClass::Data, keyspace.scope(canonical_key));
    let Ok(Some((canonical_bytes, receipt))) = read else {
        return false;
    };
    if receipt.generation == 0 {
        return false;
    }
    canonical_payload_matches_key(canonical_key, &canonical_bytes, expected_len)
}

fn canonical_payload_matches_key(key: ObjectKey, bytes: &[u8], expected_len: Option<u32>) -> bool {
    let chunk = match expected_len {
        Some(len) => decode_content_chunk_exact(bytes, len),
        None => decode_content_chunk(bytes),
    };
    let Ok(chunk) = chunk else {
        return false;
    };
    content_dedup_object_key(&compute_content_fingerprint(&chunk.bytes)) == key
}

pub(crate) fn pending_device_lifecycle_chunk_payload_matches_ref(
    pool: &tidefs_local_object_store::pool::Pool,
    chunk_ref: &crate::records::ContentChunkRef,
    object_key: ObjectKey,
    bytes: &[u8],
    keyspace: FilesystemObjectKeyspace,
) -> bool {
    if chunk_ref.data_version == 0
        || !(1..=MAX_FILESYSTEM_CONTENT_CHUNK_SIZE).contains(&chunk_ref.len)
        || tidefs_local_object_store::checksum64(bytes) != chunk_ref.checksum
    {
        return false;
    }

    if is_dedup_redirect(bytes) {
        let Ok(canonical_key) = decode_dedup_redirect(bytes) else {
            return false;
        };
        let scoped_key = keyspace.scope(canonical_key);
        let canonical = match pool.get_with_device_lifecycle_survivor_receipt(
            tidefs_local_object_store::DeviceIoClass::Data,
            scoped_key,
        ) {
            Ok(Some(current)) => Some(current),
            Ok(None) => pool
                .get_with_device_lifecycle_predecessor_receipt(
                    tidefs_local_object_store::DeviceIoClass::Data,
                    scoped_key,
                )
                .ok()
                .flatten(),
            Err(_) => None,
        };
        let Some((canonical_bytes, receipt)) = canonical else {
            return false;
        };
        if receipt.generation == 0 {
            return false;
        }
        return canonical_payload_matches_key(canonical_key, &canonical_bytes, Some(chunk_ref.len));
    }

    direct_payload_matches_ref(chunk_ref, object_key, bytes)
}

fn chunk_payload_matches_ref(
    pool: &tidefs_local_object_store::pool::Pool,
    chunk_ref: &crate::records::ContentChunkRef,
    object_key: ObjectKey,
    bytes: &[u8],
    keyspace: FilesystemObjectKeyspace,
) -> bool {
    if chunk_ref.data_version == 0
        || !(1..=MAX_FILESYSTEM_CONTENT_CHUNK_SIZE).contains(&chunk_ref.len)
        || tidefs_local_object_store::checksum64(bytes) != chunk_ref.checksum
    {
        return false;
    }

    if is_dedup_redirect(bytes) {
        let Ok(canonical_key) = decode_dedup_redirect(bytes) else {
            return false;
        };
        return dedup_canonical_chunk_is_current(
            pool,
            canonical_key,
            Some(chunk_ref.len),
            keyspace,
        );
    }

    direct_payload_matches_ref(chunk_ref, object_key, bytes)
}

fn direct_payload_matches_ref(
    chunk_ref: &crate::records::ContentChunkRef,
    object_key: ObjectKey,
    bytes: &[u8],
) -> bool {
    let Ok(frame) = decode_content_chunk_frame(bytes) else {
        return false;
    };
    frame.data_version == chunk_ref.data_version
        && frame.chunk_index == chunk_ref.chunk_index
        && content_chunk_object_key_for_version(
            frame.inode_id,
            frame.data_version,
            frame.chunk_index,
        ) == object_key
        && frame.decode_exact(chunk_ref.len).is_ok()
}

/// Returns true when the placement receipt generation recorded in a chunk ref
/// is durable (matches the pool receipt for the same key).
///
/// A receipt is durable only when a strict current Pool read returns the exact
/// nonzero generation recorded by the chunk ref and the receipted payload
/// matches the ref's checksum, length, and content identity. Dedup redirects
/// additionally require a strict current read of a canonical chunk whose
/// plaintext fingerprint matches its content-addressed key.
///
/// Hole chunks (data_version == 0, no receipt) are always durable-trivial:
/// they consume no storage and have no receipt to validate.
pub(crate) fn chunk_receipt_is_durable(
    pool: &tidefs_local_object_store::pool::Pool,
    chunk_ref: &crate::records::ContentChunkRef,
    object_key: tidefs_local_object_store::ObjectKey,
) -> bool {
    chunk_receipt_is_durable_in_keyspace(
        pool,
        chunk_ref,
        object_key,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
    )
}

pub(crate) fn chunk_receipt_is_durable_in_keyspace(
    pool: &tidefs_local_object_store::pool::Pool,
    chunk_ref: &crate::records::ContentChunkRef,
    object_key: tidefs_local_object_store::ObjectKey,
    keyspace: FilesystemObjectKeyspace,
) -> bool {
    use tidefs_local_object_store::DeviceIoClass;

    // Hole chunks never need receipt validation.
    if chunk_ref.is_hole() {
        return true;
    }

    if chunk_ref.placement_receipt_generation == 0 {
        return false;
    }

    let Ok(Some((bytes, receipt))) =
        pool.get_with_current_receipt(DeviceIoClass::Data, keyspace.scope(object_key))
    else {
        return false;
    };

    receipt.generation == chunk_ref.placement_receipt_generation
        && receipt.generation > 0
        && chunk_payload_matches_ref(pool, chunk_ref, object_key, &bytes, keyspace)
}

fn content_manifest_replacement_is_current(
    pool: &tidefs_local_object_store::pool::Pool,
    object_key: ObjectKey,
    bytes: &[u8],
    keyspace: FilesystemObjectKeyspace,
) -> bool {
    let Ok(manifest) = decode_content_manifest(bytes) else {
        return false;
    };
    if manifest.inode_id.get() == 0
        || manifest.data_version == 0
        || content_object_key_for_version(manifest.inode_id, manifest.data_version) != object_key
        || !is_valid_content_chunk_size(manifest.chunk_size)
    {
        return false;
    }

    let expected_chunks = if manifest.file_size == 0 {
        0
    } else {
        (manifest.file_size - 1) / u64::from(manifest.chunk_size) + 1
    };
    let mut previous_index = None;
    for chunk_ref in &manifest.chunks {
        if previous_index.is_some_and(|index| chunk_ref.chunk_index <= index)
            || chunk_ref.chunk_index >= expected_chunks
        {
            return false;
        }
        previous_index = Some(chunk_ref.chunk_index);

        let chunk_start = match chunk_ref
            .chunk_index
            .checked_mul(u64::from(manifest.chunk_size))
        {
            Some(start) => start,
            None => return false,
        };
        let expected_len =
            (manifest.file_size - chunk_start).min(u64::from(manifest.chunk_size)) as u32;
        if chunk_ref.len != expected_len {
            return false;
        }
        if chunk_ref.is_hole() {
            continue;
        }
        if chunk_ref.data_version == 0 || chunk_ref.data_version > manifest.data_version {
            return false;
        }
        let chunk_key = content_chunk_object_key_for_version(
            manifest.inode_id,
            chunk_ref.data_version,
            chunk_ref.chunk_index,
        );
        if !chunk_receipt_is_durable_in_keyspace(pool, chunk_ref, chunk_key, keyspace) {
            return false;
        }
    }
    true
}

fn replacement_payload_matches_key(
    pool: &tidefs_local_object_store::pool::Pool,
    object_key: ObjectKey,
    bytes: &[u8],
    keyspace: FilesystemObjectKeyspace,
) -> bool {
    if is_dedup_redirect(bytes) {
        let Ok(canonical_key) = decode_dedup_redirect(bytes) else {
            return false;
        };
        return dedup_canonical_chunk_is_current(pool, canonical_key, None, keyspace);
    }
    if bytes.starts_with(&CONTENT_MANIFEST_MAGIC)
        || bytes.starts_with(&CONTENT_MANIFEST_SPARSE_MAGIC)
    {
        return content_manifest_replacement_is_current(pool, object_key, bytes, keyspace);
    }
    if bytes.starts_with(&CONTENT_CHUNK_MAGIC) {
        let Ok(chunk) = decode_content_chunk(bytes) else {
            return false;
        };
        return chunk.inode_id.get() != 0
            && chunk.data_version != 0
            && content_chunk_object_key_for_version(
                chunk.inode_id,
                chunk.data_version,
                chunk.chunk_index,
            ) == object_key;
    }
    if !bytes.starts_with(&CONTENT_MAGIC)
        || !matches!(split_inline_checksum(bytes), Ok((_, Some(_))))
    {
        return false;
    }
    let Ok(content) = decode_content(bytes) else {
        return false;
    };
    content.inode_id.get() != 0
        && content.data_version != 0
        && content_object_key_for_version(content.inode_id, content.data_version) == object_key
}

/// Check whether a replacement object key has a durable placement receipt.
///
/// The key is durable only when a strict current Pool read returns a nonzero
/// receipt and a decodable filesystem content payload whose identity projects
/// back to the same key. Manifests recursively require exact current receipt
/// authority for every non-hole chunk they reference.
#[cfg(test)]
pub(crate) fn replacement_key_receipt_is_durable(
    pool: &tidefs_local_object_store::pool::Pool,
    object_key: tidefs_local_object_store::ObjectKey,
) -> bool {
    replacement_key_receipt_is_durable_in_keyspace(
        pool,
        object_key,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
    )
}

pub(crate) fn replacement_key_receipt_is_durable_in_keyspace(
    pool: &tidefs_local_object_store::pool::Pool,
    object_key: tidefs_local_object_store::ObjectKey,
    keyspace: FilesystemObjectKeyspace,
) -> bool {
    use tidefs_local_object_store::DeviceIoClass;

    let Ok(Some((bytes, receipt))) =
        pool.get_with_current_receipt(DeviceIoClass::Data, keyspace.scope(object_key))
    else {
        return false;
    };
    receipt.generation > 0 && replacement_payload_matches_key(pool, object_key, &bytes, keyspace)
}

/// Classify old extent keys from a chunked rewrite into trimmable and
/// deferred sets, gated on replacement receipt durability.
///
/// For each non-hole old chunk in `old_manifest`, we decide whether its
/// object-store key can be reclaimed now or must be deferred:
///
/// - When a replacement chunk exists in `new_chunks` with a different
///   `data_version`, the old chunk is only safe to trim once the
///   replacement's exact recorded placement generation and payload are
///   current under strict Pool authority.
/// - When no replacement exists (file shrunk past the chunk), the old
///   chunk is trimmable unconditionally — the file no longer needs it.
/// - When the same chunk is retained (identical `data_version`), it is
///   not obsolete at all and is excluded.
///
/// Returns `(trimmable_keys, deferred_pairs)` where trimmable entries
/// can be queued for immediate reclaim and deferred entries carry
/// `(old_key, replacement_key)` pairs for a future receipt-durability check.
/// INTENT: wired into rewrite path in lib.rs (issue #377)
#[cfg(test)]
pub(crate) fn obsolete_extent_keys_for_chunked_rewrite(
    pool: &tidefs_local_object_store::pool::Pool,
    inode_id: InodeId,
    old_manifest: &crate::records::ContentManifestObject,
    new_chunks: &[crate::records::ContentChunkRef],
) -> (Vec<ObjectKey>, Vec<(ObjectKey, ObjectKey)>) {
    obsolete_extent_keys_for_chunked_rewrite_in_keyspace(
        pool,
        inode_id,
        old_manifest,
        new_chunks,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
    )
}

pub(crate) fn obsolete_extent_keys_for_chunked_rewrite_in_keyspace(
    pool: &tidefs_local_object_store::pool::Pool,
    inode_id: InodeId,
    old_manifest: &crate::records::ContentManifestObject,
    new_chunks: &[crate::records::ContentChunkRef],
    keyspace: FilesystemObjectKeyspace,
) -> (Vec<ObjectKey>, Vec<(ObjectKey, ObjectKey)>) {
    let mut trimmable = Vec::new();
    let mut deferred = Vec::new();

    // Build a lookup of new chunks by chunk_index for replacement checks.
    let new_by_index: BTreeMap<u64, &crate::records::ContentChunkRef> =
        new_chunks.iter().map(|c| (c.chunk_index, c)).collect();

    for old_chunk in &old_manifest.chunks {
        if old_chunk.is_hole() {
            continue;
        }

        let old_key = content_chunk_object_key_for_version(
            inode_id,
            old_chunk.data_version,
            old_chunk.chunk_index,
        );

        match new_by_index.get(&old_chunk.chunk_index) {
            Some(new_chunk) if new_chunk.data_version != old_chunk.data_version => {
                // Replacement exists; gate on its receipt durability.
                let new_key = content_chunk_object_key_for_version(
                    inode_id,
                    new_chunk.data_version,
                    new_chunk.chunk_index,
                );
                if chunk_receipt_is_durable_in_keyspace(pool, new_chunk, new_key, keyspace) {
                    trimmable.push(old_key);
                } else {
                    deferred.push((old_key, new_key));
                }
            }
            Some(_new_chunk) => {
                // Same data_version: chunk was retained, not obsolete.
            }
            None => {
                // No replacement: chunk is beyond new file size.
                // The old chunk is trimmable unconditionally.
                trimmable.push(old_key);
            }
        }
    }

    (trimmable, deferred)
}

/// Compute obsolete extent keys for a chunked content rewrite.
///
/// Each old chunk key is classified by
/// [`obsolete_extent_keys_for_chunked_rewrite`].  The old manifest object is
/// also obsolete because the inode now points at the new data version; it is
/// gated on the new manifest object's replacement receipt.
///
/// Also returns the old versioned content-manifest key, similarly gated.
/// INTENT: wired into replace_content in lib.rs (issue #377)
#[cfg(test)]
pub(crate) fn obsolete_extent_keys_for_full_replace(
    pool: &tidefs_local_object_store::pool::Pool,
    inode_id: InodeId,
    old_manifest: &crate::records::ContentManifestObject,
    new_chunks: &[crate::records::ContentChunkRef],
    new_data_version: u64,
) -> (Vec<ObjectKey>, Vec<(ObjectKey, ObjectKey)>) {
    obsolete_extent_keys_for_full_replace_in_keyspace(
        pool,
        inode_id,
        old_manifest,
        new_chunks,
        new_data_version,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
    )
}

pub(crate) fn obsolete_extent_keys_for_full_replace_in_keyspace(
    pool: &tidefs_local_object_store::pool::Pool,
    inode_id: InodeId,
    old_manifest: &crate::records::ContentManifestObject,
    new_chunks: &[crate::records::ContentChunkRef],
    new_data_version: u64,
    keyspace: FilesystemObjectKeyspace,
) -> (Vec<ObjectKey>, Vec<(ObjectKey, ObjectKey)>) {
    // For a full replace, the old manifest key is always obsolete.
    let old_manifest_key = content_object_key_for_version(inode_id, old_manifest.data_version);

    let new_manifest_key = content_object_key_for_version(inode_id, new_data_version);

    let (mut trimmable, mut deferred) = obsolete_extent_keys_for_chunked_rewrite_in_keyspace(
        pool,
        inode_id,
        old_manifest,
        new_chunks,
        keyspace,
    );

    // Gate old manifest key on new manifest receipt durability.
    if replacement_key_receipt_is_durable_in_keyspace(pool, new_manifest_key, keyspace) {
        trimmable.push(old_manifest_key);
    } else {
        deferred.push((old_manifest_key, new_manifest_key));
    }

    (trimmable, deferred)
}

/// Select obsolete logical content keys from the exact layout returned by a
/// completed receipt-producing rewrite.
///
/// The caller must hold a [`crate::content::ContentWriteOutcome`] whose
/// `receipted_layout()` returned `Some`. In that case every new non-hole object
/// and the new manifest already have persisted placement authority, so a
/// second recursive Pool read cannot add reclaim safety. Paths without that
/// returned authority continue to use the strict/deferred helpers above.
pub(crate) fn obsolete_extent_keys_after_receipted_full_replace(
    inode_id: InodeId,
    old_layout: &ContentLayout,
    new_layout: &ContentLayout,
) -> Vec<ObjectKey> {
    let new_data_version = match new_layout {
        ContentLayout::Inline(content) => content.data_version,
        ContentLayout::Chunked(manifest) => manifest.data_version,
    };

    match old_layout {
        ContentLayout::Inline(content) => {
            if content.data_version == new_data_version {
                Vec::new()
            } else {
                vec![content_object_key_for_version(
                    inode_id,
                    content.data_version,
                )]
            }
        }
        ContentLayout::Chunked(old_manifest) => {
            let new_by_index: BTreeMap<u64, &crate::records::ContentChunkRef> = match new_layout {
                ContentLayout::Inline(_) => BTreeMap::new(),
                ContentLayout::Chunked(new_manifest) => new_manifest
                    .chunks
                    .iter()
                    .map(|chunk| (chunk.chunk_index, chunk))
                    .collect(),
            };
            let mut obsolete = Vec::new();
            for old_chunk in &old_manifest.chunks {
                if old_chunk.is_hole()
                    || new_by_index
                        .get(&old_chunk.chunk_index)
                        .is_some_and(|new_chunk| new_chunk.data_version == old_chunk.data_version)
                {
                    continue;
                }
                obsolete.push(content_chunk_object_key_for_version(
                    inode_id,
                    old_chunk.data_version,
                    old_chunk.chunk_index,
                ));
            }
            if old_manifest.data_version != new_data_version {
                obsolete.push(content_object_key_for_version(
                    inode_id,
                    old_manifest.data_version,
                ));
            }
            obsolete
        }
    }
}

/// Classify old extent keys for an inline content replacement.
///
/// The old inline content object is obsolete.  Trimming is gated on
/// the replacement receipt for the new inline content key.
/// INTENT: wired into replace_content inline path in lib.rs (issue #377)
#[cfg(test)]
pub(crate) fn obsolete_extent_keys_for_inline_replace(
    pool: &tidefs_local_object_store::pool::Pool,
    inode_id: InodeId,
    old_data_version: u64,
    new_data_version: u64,
) -> (Vec<ObjectKey>, Vec<(ObjectKey, ObjectKey)>) {
    obsolete_extent_keys_for_inline_replace_in_keyspace(
        pool,
        inode_id,
        old_data_version,
        new_data_version,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
    )
}

pub(crate) fn obsolete_extent_keys_for_inline_replace_in_keyspace(
    pool: &tidefs_local_object_store::pool::Pool,
    inode_id: InodeId,
    old_data_version: u64,
    new_data_version: u64,
    keyspace: FilesystemObjectKeyspace,
) -> (Vec<ObjectKey>, Vec<(ObjectKey, ObjectKey)>) {
    let old_key = content_object_key_for_version(inode_id, old_data_version);
    let new_key = content_object_key_for_version(inode_id, new_data_version);

    if replacement_key_receipt_is_durable_in_keyspace(pool, new_key, keyspace) {
        (vec![old_key], Vec::new())
    } else {
        (Vec::new(), vec![(old_key, new_key)])
    }
}

/// Queue extent keys into the reclaim queue for the next drain cycle.
/// INTENT: wired into rewrite reclaim queuing in lib.rs (issue #377)
pub(crate) fn queue_extent_keys_for_reclaim(
    queue: &std::sync::Arc<std::sync::Mutex<tidefs_reclaim_queue_core::BPlusTreeReclaimQueue>>,
    keys: &[ObjectKey],
) {
    use tidefs_types_reclaim_queue_core::{QueueFamily, ReclaimQueueEntry};
    let mut q = queue.lock().unwrap();
    for key in keys {
        q.insert(ReclaimQueueEntry::new(
            tidefs_types_reclaim_queue_core::ObjectKey(*key.as_bytes()),
            -1,
            QueueFamily::Extent,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ContentChunkRef, ContentManifestObject};
    use std::time::{SystemTime, UNIX_EPOCH};
    use tidefs_local_object_store::pool::{Pool, PoolConfig, PoolProperties};
    use tidefs_local_object_store::{
        checksum64, DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass, DeviceKind,
        StoreOptions,
    };
    use tidefs_types_vfs_core::{Generation, NodeKind};

    fn temp_store(label: &str) -> LocalObjectStore {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tidefs-allocation-{label}-{nanos}-{}",
            std::process::id()
        ));
        LocalObjectStore::open(root).expect("open temp object store")
    }

    fn temp_pool(label: &str) -> Pool {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tidefs-allocation-pool-{label}-{nanos}-{}",
            std::process::id()
        ));
        let data_dir = root.join("data");
        Pool::create(
            PoolConfig {
                name: "allocation-test".into(),
                root_path: root,
                devices: vec![DeviceConfig {
                    media_class: Default::default(),
                    path: data_dir.clone(),
                    backing: DeviceBacking::DirectoryObjectStoreCompat,
                    class: DeviceClass::Data,
                    kind: DeviceKind::Single { path: data_dir },
                    encryption: None,
                    compression: None,
                }],
            },
            PoolProperties::default(),
            &StoreOptions::test_fast(),
        )
        .expect("create temp pool")
    }

    fn test_record(inode_id: u64, data_version: u64, size: u64) -> InodeRecord {
        InodeRecord {
            dir_storage_kind: 0,
            inode_id: InodeId::new(inode_id),
            generation: Generation(1),
            facets: NodeKind::File.to_facets(),
            mode: 0o644,
            uid: 0,
            gid: 0,
            nlink: 1,
            size,
            data_version,
            metadata_version: data_version,
            posix_time: PosixTimeRecord::now(),
            xattr_storage_kind: 0,
            xattrs: BTreeMap::new(),
            dir_rev: 0,
            subtree_rev: 0,
            rdev: 0,
        }
    }

    #[test]
    fn authenticated_allocation_cache_reuses_only_exact_content_identity() {
        let record = test_record(42, 7, 123);
        let key = content_object_key_for_version(record.inode_id, record.data_version);
        let entries = BTreeMap::from([(key, u64::from(content_chunk_size()))]);
        let mut cache = AuthenticatedContentAllocationCache::default();

        assert!(cache.retained_entries(&[]).is_none());
        cache.record_retained_entries(Vec::new(), &BTreeMap::new());
        assert_eq!(cache.retained_entries(&[]), Some([].as_slice()));

        cache.record_live_entries(&record, &entries);
        assert_eq!(cache.live_entries(&record), Some(&[(key, u64::from(content_chunk_size()))][..]));

        let mut metadata_only_change = record.clone();
        metadata_only_change.metadata_version += 1;
        metadata_only_change.nlink += 1;
        assert_eq!(
            cache.live_entries(&metadata_only_change),
            Some(&[(key, u64::from(content_chunk_size()))][..]),
            "metadata-only changes must not reread unchanged payloads"
        );

        let mut changed_content = record.clone();
        changed_content.data_version += 1;
        assert!(cache.live_entries(&changed_content).is_none());
        changed_content = record.clone();
        changed_content.size += 1;
        assert!(cache.live_entries(&changed_content).is_none());

        let changed_key =
            content_object_key_for_version(changed_content.inode_id, changed_content.data_version);
        let changed_entries = BTreeMap::from([(changed_key, u64::from(content_chunk_size()))]);
        cache.record_live_entries(&changed_content, &changed_entries);
        assert_eq!(
            cache.live_entries(&changed_content),
            Some(&[(changed_key, u64::from(content_chunk_size()))][..]),
            "a locally receipted content identity can carry its allocation authority forward"
        );

        cache.retain_live_inodes(&std::collections::BTreeSet::new());
        assert!(cache.live_entries(&record).is_none());
        cache.record_live_entries(&record, &entries);
        cache.invalidate();
        assert!(cache.live_entries(&record).is_none());
        assert!(cache.retained_entries(&[]).is_none());
    }

    #[test]
    fn live_allocation_cache_accounts_for_rows_and_index() {
        let governor = Governor::mounted_read_cache();
        let dataset = [0x51; 16].into();
        let sibling = [0x52; 16].into();
        let category = BudgetCategory::InodeState;
        let mut cache = AuthenticatedContentAllocationCache::default();
        cache.set_budget(governor.clone(), dataset);
        governor.admit_for_partition(sibling, category, 17).unwrap();
        let first = test_record(42, 7, 123);
        let key = content_object_key_for_version(first.inode_id, first.data_version);
        let entries = BTreeMap::from([(key, 4096)]);
        let limit = governor.partition_limit(dataset, category);
        governor.admit_for_partition(dataset, category, limit).unwrap();
        cache.record_live_entries(&first, &entries);
        assert!(cache.live_entries(&first).is_none());
        assert_eq!(cache.live_inodes.allocation_size(), 0);
        assert_eq!(governor.partition_used(dataset, category), limit);
        governor.release_for_partition(dataset, category, limit);
        for id in 42..90 {
            cache.record_live_entries(&test_record(id, 7, 123), &entries);
        }
        let retained = cache.live_inodes.allocation_size() as u64 + 48 * size_of::<(ObjectKey, u64)>() as u64;
        assert_eq!(governor.partition_used(dataset, category), retained);
        let new_version = test_record(42, 8, 124);
        cache.record_live_entries(&new_version, &entries);
        assert!(cache.live_entries(&first).is_none());
        assert_eq!(cache.live_entries(&new_version), Some(&[(key, 4096)][..]));
        assert_eq!(governor.partition_used(dataset, category), retained);
        cache.retain_live_inodes(&std::collections::BTreeSet::from([first.inode_id]));
        assert_eq!(governor.partition_used(dataset, category),
            cache.live_inodes.allocation_size() as u64 + size_of::<(ObjectKey, u64)>() as u64);
        cache.forget_live_inode(first.inode_id);
        assert_eq!(governor.partition_used(dataset, category), 0);
        cache.record_live_entries(&first, &entries);
        cache.invalidate();
        assert_eq!(governor.partition_used(dataset, category), 0);
        cache.record_live_entries(&first, &entries);
        assert!(governor.partition_used(dataset, category) > 0);
        drop(cache);
        assert_eq!(governor.partition_used(dataset, category), 0);
        assert_eq!(governor.partition_used(sibling, category), 17);
    }

    fn receipted_chunk(
        pool: &mut Pool,
        inode_id: u64,
        data_version: u64,
        chunk_index: u64,
        payload: &[u8],
    ) -> (ObjectKey, Vec<u8>, ContentChunkRef) {
        let record = test_record(inode_id, data_version, payload.len() as u64);
        let encoded = crate::encoding::encode_content_chunk(
            &record,
            chunk_index,
            payload,
            &ContentCompressionPolicy::off(),
        )
        .expect("encode receipted chunk");
        let key = content_chunk_object_key_for_version(record.inode_id, data_version, chunk_index);
        let (_, receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, key, &encoded)
            .expect("write receipted chunk");
        let chunk_ref = ContentChunkRef {
            chunk_index,
            data_version,
            len: payload.len() as u32,
            checksum: checksum64(&encoded),
            placement_receipt_generation: receipt.generation,
        };
        (key, encoded, chunk_ref)
    }

    #[test]
    fn reclaim_receipt_chunk_requires_exact_generation_and_payload() {
        let mut pool = temp_pool("chunk-exact");
        let (key, encoded, chunk_ref) = receipted_chunk(&mut pool, 100, 7, 0, b"exact chunk");

        assert!(chunk_receipt_is_durable(&pool, &chunk_ref, key));

        let mut zero_generation = chunk_ref.clone();
        zero_generation.placement_receipt_generation = 0;
        assert!(!chunk_receipt_is_durable(&pool, &zero_generation, key));

        let mut future_generation = chunk_ref.clone();
        future_generation.placement_receipt_generation += 1;
        assert!(!chunk_receipt_is_durable(&pool, &future_generation, key));

        let (_, newer_receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, key, &encoded)
            .expect("republish identical chunk");
        assert!(newer_receipt.generation > chunk_ref.placement_receipt_generation);
        assert!(
            !chunk_receipt_is_durable(&pool, &chunk_ref, key),
            "a newer current receipt must not satisfy an older recorded generation"
        );

        let mut current_ref = chunk_ref;
        current_ref.placement_receipt_generation = newer_receipt.generation;
        assert!(chunk_receipt_is_durable(&pool, &current_ref, key));
        current_ref.checksum = checksum64(b"different raw payload");
        assert!(!chunk_receipt_is_durable(&pool, &current_ref, key));
    }

    #[test]
    fn reclaim_receipt_chunk_refuses_lengths_past_the_filesystem_ceiling() {
        let mut pool = temp_pool("chunk-length-ceiling");
        let mut payload = vec![b'x'; MAX_FILESYSTEM_CONTENT_CHUNK_SIZE as usize];
        let (key, _, reference) = receipted_chunk(&mut pool, 100, 7, 0, &payload);
        assert!(chunk_receipt_is_durable(&pool, &reference, key));

        payload.push(b'y');
        let (key, stored, reference) = receipted_chunk(&mut pool, 100, 8, 0, &payload);
        assert!(replacement_key_receipt_is_durable(&pool, key));
        assert!(!chunk_receipt_is_durable(&pool, &reference, key));
        assert!(!pending_device_lifecycle_chunk_payload_matches_ref(
            &pool,
            &reference,
            key,
            &stored,
            FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
        ));
    }

    #[test]
    #[cfg(feature = "data-policy")]
    fn reclaim_receipt_chunk_bounds_compressed_direct_and_canonical_payloads() {
        let mut pool = temp_pool("chunk-compressed");
        let payload = vec![b'x'; 128 * 1024 + 29];
        let len = payload.len() as u32;
        let record = test_record(100, 7, len.into());
        let key = content_chunk_object_key_for_version(record.inode_id, record.data_version, 0);
        let canonical = content_dedup_object_key(&compute_content_fingerprint(&payload));
        let redirect = crate::encoding::encode_dedup_redirect(canonical);
        for (algorithm, level) in [
            (ContentCompressionAlgorithm::Zstd, 3),
            (ContentCompressionAlgorithm::Lz4, 0),
        ] {
            let policy = ContentCompressionPolicy { algorithm, level, min_savings_bytes: 32 };
            let stored = crate::encoding::encode_content_chunk(&record, 0, &payload, &policy).unwrap();
            assert_eq!(decode_content_chunk_frame(&stored).unwrap().algorithm, algorithm);
            let (_, receipt) = pool.put_with_receipt(DeviceIoClass::Data, key, &stored).unwrap();
            let mut reference = ContentChunkRef {
                chunk_index: 0,
                data_version: 7,
                len,
                checksum: checksum64(&stored),
                placement_receipt_generation: receipt.generation,
            };
            let keyspace = FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID);
            for expected in [len, len - 1, len + 1] {
                reference.len = expected;
                assert_eq!(chunk_receipt_is_durable(&pool, &reference, key), expected == len);
                assert_eq!(pending_device_lifecycle_chunk_payload_matches_ref(
                    &pool, &reference, key, &stored, keyspace,
                ), expected == len);
            }

            pool.put_with_receipt(DeviceIoClass::Data, canonical, &stored).unwrap();
            let alias = content_chunk_object_key_for_version(InodeId::new(101), 8, 2);
            let (_, receipt) = pool.put_with_receipt(DeviceIoClass::Data, alias, &redirect).unwrap();
            reference = ContentChunkRef {
                chunk_index: 2,
                data_version: 8,
                len,
                checksum: checksum64(&redirect),
                placement_receipt_generation: receipt.generation,
            };
            for expected in [len, len - 1, len + 1] {
                reference.len = expected;
                assert_eq!(chunk_receipt_is_durable(&pool, &reference, alias), expected == len);
            }
            let different = vec![b'y'; payload.len()];
            let wrong = crate::encoding::encode_content_chunk(&record, 0, &different, &policy).unwrap();
            pool.put_with_receipt(DeviceIoClass::Data, canonical, &wrong).unwrap();
            reference.len = len;
            assert!(!chunk_receipt_is_durable(&pool, &reference, alias));
        }
    }

    #[test]
    fn reclaim_receipt_chunk_rejects_receiptless_corrupt_and_wrong_identity() {
        let mut pool = temp_pool("chunk-invalid");
        let record = test_record(101, 3, 5);
        let expected_key =
            content_chunk_object_key_for_version(record.inode_id, record.data_version, 0);
        let encoded = crate::encoding::encode_content_chunk(
            &record,
            0,
            b"bytes",
            &ContentCompressionPolicy::off(),
        )
        .expect("encode receiptless chunk");
        pool.raw_primary_store_mut()
            .put(expected_key, &encoded)
            .expect("write receiptless raw chunk");
        let receiptless_ref = ContentChunkRef {
            chunk_index: 0,
            data_version: 3,
            len: 5,
            checksum: checksum64(&encoded),
            placement_receipt_generation: 1,
        };
        assert!(!chunk_receipt_is_durable(
            &pool,
            &receiptless_ref,
            expected_key
        ));

        let wrong_record = test_record(102, 3, 5);
        let wrong_encoded = crate::encoding::encode_content_chunk(
            &wrong_record,
            0,
            b"bytes",
            &ContentCompressionPolicy::off(),
        )
        .expect("encode wrong-identity chunk");
        let wrong_key =
            content_chunk_object_key_for_version(record.inode_id, record.data_version, 1);
        let (_, receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, wrong_key, &wrong_encoded)
            .expect("write wrong-identity chunk");
        let wrong_identity_ref = ContentChunkRef {
            chunk_index: 1,
            data_version: 3,
            len: 5,
            checksum: checksum64(&wrong_encoded),
            placement_receipt_generation: receipt.generation,
        };
        assert!(!chunk_receipt_is_durable(
            &pool,
            &wrong_identity_ref,
            wrong_key
        ));

        pool.raw_primary_store_mut()
            .put(wrong_key, b"corrupt current bytes")
            .expect("corrupt current physical payload");
        assert!(!chunk_receipt_is_durable(
            &pool,
            &wrong_identity_ref,
            wrong_key
        ));
    }

    #[test]
    #[cfg(feature = "data-policy")]
    fn reclaim_receipt_chunk_validates_dedup_canonical_authority() {
        let mut pool = temp_pool("chunk-dedup");
        let payload = b"dedup replacement bytes";
        let canonical_record = test_record(900, 90, payload.len() as u64);
        let canonical_encoded = crate::encoding::encode_content_chunk(
            &canonical_record,
            12,
            payload,
            &ContentCompressionPolicy::off(),
        )
        .expect("encode canonical chunk");
        let fingerprint = compute_content_fingerprint(payload);
        let canonical_key = content_dedup_object_key(&fingerprint);
        pool.put_with_receipt(DeviceIoClass::Data, canonical_key, &canonical_encoded)
            .expect("write canonical chunk");

        let logical_inode = InodeId::new(103);
        let logical_key = content_chunk_object_key_for_version(logical_inode, 4, 2);
        let redirect = crate::encoding::encode_dedup_redirect(canonical_key);
        let (_, receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, logical_key, &redirect)
            .expect("write logical redirect");
        let chunk_ref = ContentChunkRef {
            chunk_index: 2,
            data_version: 4,
            len: payload.len() as u32,
            checksum: checksum64(&redirect),
            placement_receipt_generation: receipt.generation,
        };
        assert!(chunk_receipt_is_durable(&pool, &chunk_ref, logical_key));

        pool.raw_primary_store_mut()
            .put(canonical_key, b"unreadable canonical bytes")
            .expect("corrupt canonical payload");
        assert!(!chunk_receipt_is_durable(&pool, &chunk_ref, logical_key));
    }

    #[test]
    fn reclaim_receipt_replacement_validates_content_and_manifest_identity() {
        let mut pool = temp_pool("replacement");
        let inline_record = test_record(104, 5, 6);
        let inline_key =
            content_object_key_for_version(inline_record.inode_id, inline_record.data_version);
        let inline = crate::encoding::encode_content(&inline_record, b"inline");
        pool.put_with_receipt(DeviceIoClass::Data, inline_key, &inline)
            .expect("write inline replacement");
        assert!(replacement_key_receipt_is_durable(&pool, inline_key));

        let wrong_record = test_record(105, 5, 6);
        let wrong_key = content_object_key_for_version(InodeId::new(106), 5);
        let wrong_inline = crate::encoding::encode_content(&wrong_record, b"inline");
        pool.put_with_receipt(DeviceIoClass::Data, wrong_key, &wrong_inline)
            .expect("write wrong-identity inline replacement");
        assert!(!replacement_key_receipt_is_durable(&pool, wrong_key));

        let malformed_key = content_object_key_for_version(InodeId::new(109), 5);
        pool.put_with_receipt(
            DeviceIoClass::Data,
            malformed_key,
            b"not filesystem content",
        )
        .expect("write malformed replacement");
        assert!(!replacement_key_receipt_is_durable(&pool, malformed_key));

        let receiptless_record = test_record(107, 5, 6);
        let receiptless_key = content_object_key_for_version(receiptless_record.inode_id, 5);
        let receiptless_inline = crate::encoding::encode_content(&receiptless_record, b"inline");
        pool.raw_primary_store_mut()
            .put(receiptless_key, &receiptless_inline)
            .expect("write receiptless inline replacement");
        assert!(!replacement_key_receipt_is_durable(&pool, receiptless_key));

        let (chunk_key, chunk_bytes, chunk_ref) =
            receipted_chunk(&mut pool, 108, 6, 0, b"manifest chunk");
        let manifest = ContentManifestObject {
            inode_id: InodeId::new(108),
            data_version: 6,
            file_size: b"manifest chunk".len() as u64,
            chunk_size: content_chunk_size(),
            chunks: vec![chunk_ref],
        };
        let manifest_key = content_object_key_for_version(manifest.inode_id, 6);
        let manifest_bytes = crate::encoding::encode_content_manifest_sparse(&manifest);
        pool.put_with_receipt(DeviceIoClass::Data, manifest_key, &manifest_bytes)
            .expect("write replacement manifest");
        assert!(replacement_key_receipt_is_durable(&pool, manifest_key));

        pool.put_with_receipt(DeviceIoClass::Data, chunk_key, &chunk_bytes)
            .expect("advance referenced chunk generation");
        assert!(
            !replacement_key_receipt_is_durable(&pool, manifest_key),
            "a manifest must not authorize reclaim after a referenced receipt advances"
        );
    }

    #[test]
    fn sparse_size_changing_overlay_allocation_plans_only_touched_far_chunk() {
        let store = temp_store("far-sparse-overlay-plan");
        let old_record = test_record(42, 1, 0);
        let far_chunk_index = 100_000_000_u64;
        let chunk_size = u64::from(content_chunk_size());
        let offset_in_chunk = 123_u64;
        let overlay_offset = far_chunk_index * chunk_size + offset_in_chunk;
        let payload = b"generic-013-fsstress-write".to_vec();
        let new_record = test_record(42, 2, overlay_offset + payload.len() as u64);

        let entries = planned_chunk_allocation_entries_for_overlay(
            &store,
            &old_record,
            &new_record,
            overlay_offset,
            &payload,
            true,
        )
        .expect("plan far sparse overlay allocation");

        let expected_key =
            content_chunk_object_key_for_version(new_record.inode_id, 2, far_chunk_index);
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries.get(&expected_key).copied(),
            Some(u64::from(content_chunk_size()))
        );
    }
}
