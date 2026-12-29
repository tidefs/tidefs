// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use tidefs_extent_map::ExtentMap;
use tidefs_local_object_store::{checksum64, pool::Pool};
use tidefs_types_vfs_core::InodeId;

use super::{extent_manifest_entry, get_pool_transaction_metadata, AuthenticatedPredecessor};
use crate::encoding::{
    decode_superblock, root_authentication_digest, try_encode_inode, IndexedTransactionManifest,
};
use crate::error::FileSystemError;
use crate::object_keys::FilesystemObjectKeyspace;
use crate::records::RootCommitRecord;
use crate::root_authentication_wire::ROOT_AUTHENTICATION_SUPERBLOCK_DOMAIN;
use crate::transaction_extent_map;
use crate::types::TransactionManifestObjectRole::*;
use crate::types::{InodeRecord, RootAuthenticationCode, TransactionManifestEntry};
use crate::{FileSystemState, InodeHistory, RemovedMetadataBinding, Result};

/// A complete in-place edit captured by the mounted owner from an installed,
/// clean predecessor. The caller must exclude other mutations through staging
/// or revalidate its complete edit against that predecessor. Dirty sets are a
/// coverage check, not evidence that omitted live metadata is unchanged.
///
/// Use the mutation's existing inode before-images and the prior maps
/// displaced by allocator synchronization; no state-wide clone is needed.
pub(crate) struct FilesystemCheckpointEdits<'a> {
    pub(crate) predecessor: RootAuthenticationCode,
    pub(crate) first_unissued: u64,
    pub(crate) old_inodes: &'a BTreeMap<InodeId, InodeHistory>,
    pub(crate) old_extent_maps: &'a BTreeMap<InodeId, Option<ExtentMap>>,
    pub(crate) removed: &'a BTreeMap<InodeId, RemovedMetadataBinding>,
}

pub(super) struct CheckpointEditPlan {
    pub(super) namespace: BTreeMap<InodeId, Range<usize>>,
    /// A rename changes the inode row without changing its content edge.
    /// Keep that prefix in the predecessor gap, not in the replacement.
    pub(super) retained_content: BTreeSet<InodeId>,
    pub(super) extents: BTreeMap<InodeId, Range<usize>>,
    pub(super) superblock: usize,
    pub(super) inode_allocation_bitmap: Vec<u64>,
}

impl FilesystemCheckpointEdits<'_> {
    /// An unsupported edit shape declines before staging. Authority or
    /// authenticated row mismatches are errors, never a fallback signal.
    pub(super) fn plan(
        self,
        pool: &Pool,
        state: &FileSystemState,
        predecessor: &AuthenticatedPredecessor,
        root: &RootCommitRecord,
        keyspace: FilesystemObjectKeyspace,
    ) -> Result<Option<CheckpointEditPlan>> {
        if self.predecessor != predecessor.root_code {
            return Err(FileSystemError::CorruptState {
                reason: "in-place checkpoint predecessor is no longer selected",
            });
        }
        // The root code binds both the selected namespace and its exact
        // issuance frontier. Validate the entire suffix before deciding
        // whether other edits require the complete writer.
        if root.root_authentication.as_ref().map(|auth| auth.authentication_code) != Some(self.predecessor)
            || root.next_inode_id != self.first_unissued || state.generation < root.generation
        {
            return Err(invalid_run());
        }
        let births = self.check_issuance(root, state)?;
        if state.dirty_inodes.iter().chain(&state.dirty_dirs).chain(&state.dirty_content)
                .any(|id| !self.old_inodes.contains_key(id))
            || state.dirty_extent_maps.iter().any(|id| !self.old_extent_maps.contains_key(id))
            || self.old_extent_maps.keys().any(|id| !self.old_inodes.contains_key(id))
        {
            return Ok(None);
        }
        let prior = &predecessor.manifest;
        let rows = &prior.manifest().entries;
        let superblock_key = keyspace.transaction_superblock(root.transaction_id);
        let superblock = prior.position(superblock_key)
            .filter(|&pos| {
                rows[pos].role == TransactionSuperblock && rows[pos].checksum == root.superblock_checksum
            })
            .ok_or_else(invalid_run)?;

        // Canonical import verifies [namespace][maps][superblock][snapshots].
        // New names come after every old name, not after its extent maps.
        let namespace_end = if births.is_empty() {
            superblock
        } else {
            let end = rows[..superblock].partition_point(|row| row.role != TransactionExtentMap);
            if end == 0 || !matches!(rows[end - 1].role, TransactionInode | TransactionDirectory | DirectoryPage)
                || (end < superblock && rows[end].role != TransactionExtentMap)
            {
                return Err(invalid_run());
            }
            end
        };
        let mut namespace = BTreeMap::new();
        let mut retained_content = BTreeSet::new();
        let mut covered = BTreeSet::new();
        let mut last = 0;
        for (&id, history) in self.old_inodes {
            let Some(old) = &history.before else {
                if self.removed.contains_key(&id) { continue; }
                if last > namespace_end || covered.contains(&id) { return Err(invalid_run()); }
                namespace.insert(id, namespace_end..namespace_end);
                last = namespace_end;
                continue;
            };
            if covered.contains(&id) { continue; }
            if state.inodes.get(&id).is_some_and(|current| {
                old.is_file_like() != current.is_file_like()
                    || old.carries_child_namespace() != current.carries_child_namespace()
            }) {
                return Ok(None);
            }
            let Some(key) = self.inode_key(state, id) else {
                return Ok(None);
            };
            let position = prior.position(key).ok_or_else(invalid_run)?;
            let entry = &rows[position];
            if old.inode_id != id || entry.role != TransactionInode || position < last || position >= namespace_end {
                return Err(invalid_run());
            }
            // A packed row is atomic. Expand just its bounded membership,
            // including untouched survivors and any removed middle member.
            let packed = [id.get().checked_sub(1), id.get().checked_add(1)]
                .into_iter().flatten().any(|n| self.inode_key(state, InodeId::new(n)) == Some(key));
            if packed {
                let bytes = get_pool_transaction_metadata(pool, key)?.ok_or_else(invalid_run)?;
                if checksum64(&bytes) != entry.checksum { return Err(invalid_run()); }
                let members = crate::transaction_inodes::decode_object(&bytes)?;
                if members.len() < 2 || !members.iter().any(|row| row.inode_id == id) {
                    return Err(invalid_run());
                }
                for (i, row) in members.into_iter().enumerate() {
                    let member = row.inode_id;
                    let before = self.old_inodes.get(&member)
                        .map_or_else(|| state.inodes.get(&member), |row| row.before.as_ref());
                    if self.inode_key(state, member) != Some(key) || !covered.insert(member)
                        || !before.is_some_and(|before| before == &row)
                        || state.inodes.get(&member).is_some_and(|live| !live.is_file_like()
                            || live.carries_child_namespace())
                    {
                        return Err(invalid_run());
                    }
                    namespace.insert(member, (position + usize::from(i != 0))..position + 1);
                }
                last = position + 1;
                continue;
            }
            if checksum64(&try_encode_inode(old)?) != entry.checksum { return Err(invalid_run()); }

            let start = if old.is_file_like() && old.size != 0 {
                // This checks the old content role and owning inode, even
                // when the new inode no longer names that content version.
                let first = position.checked_sub(prior.content_entries(old, key, keyspace)?.len())
                    .ok_or_else(invalid_run)?;
                if first < last { return Err(invalid_run()); }
                if !state.dirty_content.contains(&id) && state.inodes.get(&id).is_some_and(|current| {
                    current.inode_id == old.inode_id && current.generation == old.generation
                        && current.size == old.size && current.data_version == old.data_version
                        && current.facets == old.facets
                }) {
                    retained_content.insert(id);
                    position
                } else {
                    first
                }
            } else {
                position
            };
            let mut end = position + 1;
            if old.carries_child_namespace() {
                let directory = self.removed.get(&id).and_then(|binding| binding.directory)
                    .or_else(|| state.committed_directory_keys.get(&id).copied()).ok_or_else(invalid_run)?;
                if !rows.get(end).is_some_and(|entry| {
                    entry.role == TransactionDirectory && entry.object_key == directory
                }) {
                    return Err(invalid_run());
                }
                end += 1;
                while rows.get(end).is_some_and(|row| row.role == DirectoryPage) {
                    end += 1;
                }
            }
            if start < last || end > namespace_end {
                return Err(invalid_run());
            }
            last = end;
            namespace.insert(id, start..end);
        }

        let mut extents = BTreeMap::new();
        // Visit the one ordered edit set. Projection and withdrawal are
        // disjoint and both already own the authenticated map before-image.
        for &id in self.old_inodes.keys() {
            let old = self.removed.get(&id).and_then(|binding| binding.extent.as_ref())
                .or_else(|| self.old_extent_maps.get(&id).and_then(Option::as_ref));
            let Some(old) = old else { continue; };
            let birth = self.removed.get(&id).and_then(|binding| binding.extent_birth)
                .or_else(|| state.last_extent_map_write_tx.get(&id).copied())
                .filter(|&birth| birth != 0 && birth <= prior.manifest().transaction_id)
                .ok_or_else(invalid_run)?;
            let encoded = transaction_extent_map::encode_storage(id, birth, old)?;
            let position = prior.position(transaction_extent_map::object_key(keyspace, &encoded.root))
                .ok_or_else(invalid_run)?;
            let start = position.checked_sub(encoded.pages.len()).ok_or_else(invalid_run)?;
            let end = position + 1;
            if start < last || end > superblock {
                return Err(invalid_run());
            }
            if !encoded.objects().zip(&rows[start..end]).all(|((_, bytes), row)| {
                extent_manifest_entry(keyspace, bytes) == *row
            }) {
                return Err(invalid_run());
            }
            last = end;
            extents.insert(id, start..end);
        }

        // A newly allocated map contributes no predecessor rows. Anchor it
        // at the verified following run, or at the superblock if no later
        // run exists. Descending order handles adjacent insertions. Do not
        // encode unrelated live maps just to find a boundary.
        if self.old_extent_maps.values().any(Option::is_none) {
            use std::ops::Bound::{Excluded, Unbounded};
            let maps = state.extent_maps.lock().unwrap();
            for (&id, old) in self.old_extent_maps.iter().rev() {
                if old.is_some() { continue; }
                if state.last_extent_map_write_tx.contains_key(&id) || !maps.contains_key(&id) {
                    return Ok(None);
                }
                let following = extents.range((Excluded(id), Unbounded)).next();
                let boundary = following.map_or(superblock, |(_, range)| range.start);
                if maps.range((Excluded(id), Unbounded)).next()
                    .is_some_and(|(next, _)| following.is_none_or(|(known, _)| next < known))
                {
                    return Ok(None);
                }
                extents.insert(id, boundary..boundary);
            }
        }

        // Keep prior holes. Only a proven birth or last-link release may
        // change a bit. An open replacement remains allocated.
        let bytes = get_pool_transaction_metadata(pool, superblock_key)?.ok_or_else(invalid_run)?;
        let digest = root.root_authentication.as_ref().ok_or_else(invalid_run)?.superblock_digest;
        if checksum64(&bytes) != root.superblock_checksum
            || root_authentication_digest(ROOT_AUTHENTICATION_SUPERBLOCK_DOMAIN, &bytes) != digest
        {
            return Err(invalid_run());
        }
        let mut old = decode_superblock(&bytes)?;
        if old.generation != root.generation
            || old.inode_count != root.inode_count
            || old.next_inode_id != root.next_inode_id
            || old.inode_allocation_bitmap.len() as u64 != root.next_inode_id.div_ceil(64)
        {
            return Err(invalid_run());
        }
        let words = usize::try_from(births.end.div_ceil(64)).map_err(|_| invalid_run())?;
        old.inode_allocation_bitmap.resize(words, 0);
        // A hole still consumes its number. Check its old bit is clear but
        // do not set it. Only a selected, withdrawn inode clears a bit.
        for (&id, history) in self.old_inodes {
            let before = &history.before;
            let removed = self.removed.contains_key(&id);
            if before.is_some() && !removed { continue; }
            let bit = id.get().checked_sub(1).ok_or_else(invalid_run)?;
            let word = old.inode_allocation_bitmap.get_mut((bit / 64) as usize).ok_or_else(invalid_run)?;
            let mask = 1u64 << (bit % 64);
            if (*word & mask != 0) != before.is_some() { return Err(invalid_run()); }
            if removed { *word &= !mask; } else { *word |= mask; }
        }
        Ok(Some(CheckpointEditPlan {
            namespace,
            retained_content,
            extents,
            superblock,
            inode_allocation_bitmap: old.inode_allocation_bitmap,
        }))
    }

    // BTreeMap order makes the proof independent of allocation distances.
    // Never allocate or walk a range from an unverified cursor difference.
    fn check_issuance(&self, root: &RootCommitRecord, state: &FileSystemState) -> Result<Range<u64>> {
        let mut end = self.first_unissued;
        let mut count = root.inode_count;
        if !self.removed.is_empty() {
            let live_maps = state.extent_maps.lock().unwrap();
            for (id, binding) in self.removed {
                let before = &self.old_inodes.get(id).ok_or_else(invalid_run)?.before;
                if state.inodes.contains_key(id) || state.known_inode_ids.contains(id)
                    || state.directories.contains_key(id) || state.committed_inode_keys.contains_key(id)
                    || state.committed_directory_keys.contains_key(id) || live_maps.contains_key(id)
                    || state.last_extent_map_write_tx.contains_key(id) || self.old_extent_maps.contains_key(id)
                    || binding.inode.is_some() != before.is_some()
                    || binding.directory.is_some() != before.as_ref().is_some_and(|row| row.carries_child_namespace())
                    || binding.extent.is_some() != binding.extent_birth.is_some()
                    || (binding.extent.is_some() && !before.as_ref().is_some_and(InodeRecord::is_file_like))
                {
                    return Err(invalid_run());
                }
            }
        }
        for (&id, history) in self.old_inodes {
            let before = &history.before;
            let removed = self.removed.contains_key(&id);
            if let Some(old) = before {
                if id.get() >= self.first_unissued || old.inode_id != id || state.inodes.contains_key(&id) == removed {
                    return Err(invalid_run());
                }
                if removed { count = count.checked_sub(1).ok_or_else(invalid_run)?; }
                continue;
            }
            if id.get() != end { return Err(invalid_run()); }
            end = end.checked_add(1).ok_or_else(invalid_run)?;
            if removed { continue; }
            let inode = state.inodes.get(&id).ok_or_else(invalid_run)?;
            if inode.inode_id != id || !state.known_inode_ids.contains(&id)
                || inode.generation.get() <= root.generation || inode.generation.get() > state.generation
                || !state.dirty_inodes.contains(&id)
                || state.committed_inode_keys.contains_key(&id) || state.committed_directory_keys.contains_key(&id)
                || state.last_extent_map_write_tx.contains_key(&id)
                || self.old_extent_maps.get(&id).is_some_and(Option::is_some)
                || inode.carries_child_namespace() != state.directories.contains_key(&id)
            {
                return Err(invalid_run());
            }
            count = count.checked_add(1).ok_or_else(invalid_run)?;
        }
        if end != state.next_inode_id_raw() || count != state.inodes.len() as u64 {
            return Err(invalid_run());
        }
        Ok(self.first_unissued..end)
    }

    fn inode_key(&self, state: &FileSystemState, id: InodeId) -> Option<tidefs_local_object_store::ObjectKey> {
        self.removed.get(&id).and_then(|binding| binding.inode)
            .or_else(|| state.committed_inode_keys.get(&id).copied())
    }
}

fn invalid_run() -> FileSystemError {
    FileSystemError::CorruptState {
        reason: "in-place checkpoint does not match the authenticated predecessor run",
    }
}

/// Move forward in the authenticated transcript. A gap is copied verbatim;
/// no row in it is used to stage or inspect a live inode, directory or map.
pub(super) struct RetainedRows<'a> {
    rows: &'a [TransactionManifestEntry],
    next: usize,
}

impl<'a> RetainedRows<'a> {
    pub(super) fn new(prior: &'a IndexedTransactionManifest) -> Self {
        Self { rows: &prior.manifest().entries, next: 0 }
    }

    pub(super) fn replace(&mut self, range: Range<usize>, out: &mut Vec<TransactionManifestEntry>) {
        out.extend_from_slice(&self.rows[self.next..range.start]);
        self.next = range.end;
    }
}
