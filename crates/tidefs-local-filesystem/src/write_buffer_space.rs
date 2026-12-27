// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Reserve the immutable content a buffered inode can append. Logical quota
//! and dirty-memory permits do not pay for copy-on-write publication.
use super::*;

#[derive(Debug)]
pub(super) struct BufferedClaim {
    // Only an overwrite funded for the entire file may defer coordinates.
    // None is not a request for the current mount's default grain.
    pub(super) grain: Option<u32>,
    pub(super) claim: tidefs_pool_runtime::PayloadClaim,
}

pub(super) struct BufferedWritePrice {
    pub(super) bytes: u64,
    grain: Option<u32>,
    conversion_credit: u64,
}

impl BufferedClaim {
    pub(super) fn select_grain(&self, predecessor: &mut content::MountedPatchPredecessor) -> Result<()> {
        let grain = self.grain.unwrap_or_else(|| predecessor.layout().write_chunk_size());
        predecessor.select_claim_grain(grain)
    }
}

impl PoolDatasetOwner {
    /// The selecting root can hide the actual chunk coordinates. A patch
    /// or inline migration emits one manifest and at most one body per
    /// position. All valid grains are multiples of the smallest grain, so
    /// splitting at that grain maximizes framing on the raw singleton.
    /// Repeats spend the same grant.
    #[cfg(target_os = "linux")]
    pub(super) fn quote_checkpoint_overwrite(&self, id: InodeId, size: u64) -> Result<BufferedWritePrice> {
        if let Some(held) = self.filesystem.buffered_space.get(&id) {
            return Ok(BufferedWritePrice {
                bytes: held.claim.reserved_bytes(), grain: held.grain, conversion_credit: 0,
            });
        }
        let minimum = u64::from(MIN_CONTENT_CHUNK_SIZE);
        let units = size.div_ceil(minimum);
        let root = self.buffered_manifest_root_cost(units, self.store.canonical_root_append_cost())?;
        // The manifest above already includes every possible entry. Do
        // not use buffered_chunk_cost, which also charges row growth.
        let pool = self.store.pool();
        let full = pool.data_object_append_cost(encoding::chunk_wire_len(minimum))?;
        let tail = match size % minimum {
            0 => 0,
            len => pool.data_object_append_cost(encoding::chunk_wire_len(len))?,
        };
        let bytes = full.checked_mul(size / minimum)
            .and_then(|n| n.checked_add(tail))
            .and_then(|n| root.checked_add(n))
            .ok_or(FileSystemError::SizeOverflow { requested: size })?;
        Ok(BufferedWritePrice { bytes, grain: None, conversion_credit: 0 })
    }

    fn buffered_chunk_cost(&self, len: u64) -> Result<u64> {
        // Both costs are in logical Pool append units. A new sparse entry
        // grows the manifest payload; its record and receipts are paid once.
        let pool = self.store.pool();
        let chunk = pool.data_object_append_cost(encoding::chunk_wire_len(len))?;
        let entry = pool
            .redundancy_policy()
            .payload_growth_cost(encoding::MANIFEST_ENTRY_WIRE_BYTES)?;
        chunk
            .checked_add(entry)
            .ok_or(FileSystemError::SizeOverflow { requested: len })
    }

    fn buffered_base_cost(&self, layout: &ContentLayout) -> Result<u64> {
        // Sparse files pay for actual retained entries, never size/grain.
        // Inline predecessors must materialize their bytes on conversion.
        let grain = u64::from(content_chunk_size());
        let (entries, migration) = match layout {
            ContentLayout::Chunked(manifest) => (manifest.chunks.len() as u64, 0),
            ContentLayout::Inline(inline) => {
                (0, self.buffered_contiguous_chunk_cost(inline.bytes.len() as u64, grain)?)
            }
        };
        self.buffered_manifest_root_cost(entries, self.store.canonical_root_append_cost())?
            .checked_add(migration)
            .ok_or(FileSystemError::SizeOverflow { requested: u64::MAX })
    }

    fn buffered_contiguous_chunk_cost(&self, size: u64, grain: u64) -> Result<u64> {
        let full = size / grain;
        let rest = size % grain;
        let tail = if rest == 0 { 0 } else { self.buffered_chunk_cost(rest)? };
        self.buffered_chunk_cost(grain)?.checked_mul(full)
            .and_then(|n| n.checked_add(tail))
            .ok_or(FileSystemError::SizeOverflow { requested: size })
    }

    fn buffered_manifest_root_cost(&self, entries: u64, pool_root: u64) -> Result<u64> {
        let bytes = encoding::manifest_wire_len(entries).ok_or(FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })?;
        self.store.pool().data_object_append_cost(bytes)?
            .checked_add(pool_root)
            .ok_or(FileSystemError::SizeOverflow { requested: u64::MAX })
    }

    /// Fund the ordinary offset-zero buffered write of two accounting blocks
    /// into a new empty file, using the chunk grain of a fresh file. This
    /// prices write admission, not file creation or a later barrier.
    pub(super) fn rebuilt_new_file_buffered_claim(&self) -> Result<u64> {
        let size = 2 * tidefs_space_accounting::StatfsResult::DEFAULT_BLOCK_SIZE;
        let grain = u64::from(content_chunk_size());
        let root = self.store.canonical_root_append_cost_on_current_roster()?;
        self.buffered_manifest_root_cost(0, root)?
            .checked_add(self.buffered_contiguous_chunk_cost(size, grain)?)
            .ok_or(FileSystemError::SizeOverflow { requested: size })
    }

    // A changed EOF can give a retained chunk a new encoded length even
    // when no patch touches it. Staging then copies the old data to a new
    // object. Reserve it once, alongside (not in addition to) dirty chunks.
    fn uncovered_tail(
        &self,
        id: InodeId,
        base: u64,
        size: u64,
        write: Option<(u64, u64)>,
        grain: u64,
    ) -> Option<(u64, u64)> {
        let shorter = base.min(size);
        if base == size || shorter % grain == 0 {
            return None;
        }
        let index = shorter / grain;
        let start = index * grain;
        // Price the bytes that survive the requested EOF. Truncate asks
        // before dropping its dirty suffix, which cannot cover this tail.
        let len = grain.min(size - start);
        if self
            .filesystem
            .write_buffers
            .get(&id)
            .is_some_and(|b| b.overlaps_range(start, len))
            || write.is_some_and(|(lo, hi)| lo < start + len && start < hi)
        {
            return None;
        }
        Some((index, len))
    }

    fn retained_tail_cost(&self, layout: &ContentLayout, tail: Option<(u64, u64)>) -> Result<u64> {
        let Some((index, len)) = tail else {
            return Ok(0);
        };
        match layout {
            ContentLayout::Chunked(m)
                if content::find_chunk_in_manifest(m, index)
                    .is_some_and(|chunk| !chunk.is_hole()) =>
            {
                self.buffered_chunk_cost(len)
            }
            // Inline conversion already reserves the predecessor's bytes.
            // Only the extra zero extension is unpaid.
            ContentLayout::Inline(inline) => {
                let grain = u64::from(content_chunk_size());
                let old = grain.min((inline.bytes.len() as u64).saturating_sub(index * grain));
                Ok(self
                    .buffered_chunk_cost(len)?
                    .saturating_sub(self.buffered_chunk_cost(old)?))
            }
            _ => Ok(0),
        }
    }

    fn change_buffered_claim(&mut self, id: InodeId, next: u64, grain: Option<u32>, converting: u64) -> Result<()> {
        if next == 0 {
            self.filesystem.buffered_space.remove(&id);
            return Ok(());
        }
        let dataset = self.object_keyspace().dataset_id();
        let live = self.filesystem.state.space_accounting.projected_counters_after_pending().reserved_bytes;
        let protected = live.saturating_sub(converting);
        let siblings = Self::dirty_parked_file_reservations(&self.parked_filesystems);
        let claim = self
            .filesystem
            .buffered_space
            .entry(id)
            .or_insert_with(|| BufferedClaim { claim: self.store.payload_claim(), grain });
        debug_assert!(claim.grain.is_none() || grain.is_none() || claim.grain == grain);
        let claim = &mut claim.claim;
        let old = claim.reserved_bytes();
        let mut result = claim.replace_filesystem(&self.store, dataset, protected, siblings, next, converting == 0);
        if converting != 0 && old == 0
            && matches!(result, Err(PoolRuntimeError::PhysicalNoSpace { .. }))
        {
            let peers = Self::dirty_parked_file_reservations(&self.parked_filesystems);
            match self.store.make_file_grant_room(dataset, protected, peers, next) {
                Ok(true) => {
                    let siblings = Self::dirty_parked_file_reservations(&self.parked_filesystems);
                    result = claim.replace_filesystem(&self.store, dataset, protected, siblings, next, converting == 0);
                }
                Ok(false) => {}
                Err(error) => result = Err(error),
            }
        }
        if result.is_ok() {
            self.filesystem.buffered_space.get_mut(&id).expect("admitted claim").grain = grain;
        } else if old == 0 {
            self.filesystem.buffered_space.remove(&id);
        }
        result.map_err(|e| self.map_physical_capacity_error(e))
    }

    /// Only walk chunks affected by this request. A second write into the
    /// same pending chunk replaces data rather than allocating another chunk.
    pub(super) fn quote_buffered_write(
        &self,
        id: InodeId,
        offset: u64,
        end: u64,
        size: u64,
        base: &InodeRecord,
        converted: u64,
        selected_layout: Option<&ContentLayout>,
    ) -> Result<BufferedWritePrice> {
        let held = self.filesystem.buffered_space.get(&id);
        // A successor's unresolved grant already covers every position
        // through its original EOF. After the older selection joins, a
        // different range inside the same file needs dirty admission, but
        // not another immutable chunk or manifest debit. Keep the grant
        // deferred until growth, resize, or the actual seal.
        if let Some(held) = held.filter(|held| held.grain.is_none()) {
            if converted == 0 && size == base.size && end <= size {
                return Ok(BufferedWritePrice {
                    bytes: held.claim.reserved_bytes(), grain: None, conversion_credit: 0,
                });
            }
        }
        let mut layout = selected_layout;
        let initial_layout;
        let (mut next, chunk_size) = if let Some(held) = held {
            // After the selecting turn, an ordinary edit may extend the
            // deferred block. Resolve its coordinates before doing any
            // chunk arithmetic; keep the original funded prefix intact.
            let grain = match held.grain {
                Some(grain) => grain,
                None => match layout {
                    Some(layout) => layout.write_chunk_size(),
                    None => self.read_committed_content_layout(id, base)?.write_chunk_size(),
                },
            };
            (held.claim.reserved_bytes(), grain)
        } else {
            let base_layout = match layout {
                Some(layout) => layout,
                None => {
                    initial_layout = self.read_committed_content_layout(id, base)?;
                    &initial_layout
                }
            };
            let chunk_size = if converted != 0 {
                base_layout.grant_write_grain()
            } else {
                base_layout.write_chunk_size()
            };
            layout = Some(base_layout);
            (0, chunk_size)
        };
        let grain = u64::from(chunk_size);
        let old_size = self.inode(id)?.size;
        let buffer = self.filesystem.write_buffers.get(&id);
        let before = if next == 0 {
            None
        } else {
            self.uncovered_tail(id, base.size, old_size, None, grain)
        };
        let after = self.uncovered_tail(id, base.size, size, Some((offset, end)), grain);
        // Healthy steady writes away from the boundary need no layout read.
        if next == 0 || before != after {
            let tail_layout;
            let layout = match layout {
                Some(layout) => layout,
                None => {
                    tail_layout = self.read_committed_content_layout(id, base)?;
                    &tail_layout
                }
            };
            if next == 0 {
                next = self.buffered_base_cost(layout)?;
            }
            if before != after {
                next = next
                    .checked_sub(self.retained_tail_cost(layout, before)?)
                    .ok_or(FileSystemError::CorruptState {
                        reason: "pending file claim omits its retained tail",
                    })?;
                next = next
                    .checked_add(self.retained_tail_cost(layout, after)?)
                    .ok_or(FileSystemError::SizeOverflow { requested: size })?;
            }
        }
        let mut add = |index: u64| -> Result<()> {
            let start = index * grain;
            let len = grain.min(size - start);
            let old = if buffer.is_some_and(|b| b.overlaps_range(start, grain)) {
                self.buffered_chunk_cost(grain.min(old_size.saturating_sub(start)))?
            } else {
                0
            };
            let growth = self.buffered_chunk_cost(len)?.saturating_sub(old);
            next = next
                .checked_add(growth)
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            Ok(())
        };
        if size > old_size
            && old_size % grain != 0
            && old_size / grain < offset / grain
            && buffer.is_some_and(|b| b.overlaps_range(old_size / grain * grain, grain))
        {
            add(old_size / grain)?;
        }
        for chunk in offset / grain..=(end - 1) / grain {
            add(chunk)?;
        }
        // The entire write was UNWRITTEN, so the first allocated extent at
        // offset is this inode's unwritten extent, not DATA or a later run.
        // Its suffix can fund staging a full chunk before another small write.
        // A mixed write gets only its exact UNWRITTEN overlap, never DATA.
        let credit = if converted != 0 && converted == end - offset {
            self.filesystem.extent_allocator.seek_data(id.0, offset)
                .filter(|&(start, _)| start == offset)
                .map_or(converted, |(_, remaining)| converted.max(remaining))
        } else {
            converted
        };
        Ok(BufferedWritePrice { bytes: next, grain: Some(chunk_size), conversion_credit: credit })
    }

    pub(super) fn reserve_buffered_write(&mut self, id: InodeId, price: BufferedWritePrice) -> Result<()> {
        self.change_buffered_claim(id, price.bytes, price.grain, price.conversion_credit)
    }

    pub(super) fn conversion_batch_needs_selection(&self, id: InodeId, price: &BufferedWritePrice) -> Result<bool> {
        let dataset = self.object_keyspace().dataset_id();
        let Some(buffered) = self.filesystem.buffered_space.get(&id) else { return Ok(false); };
        let live = self.filesystem.state.space_accounting.projected_counters_after_pending().reserved_bytes;
        if self.filesystem.in_transaction || live >= self.store.filesystem_reserved_bytes(dataset)
            || price.bytes <= buffered.claim.reserved_bytes()
        {
            return Ok(false);
        }
        Ok(!self.store.admit_filesystem_conversion_extension(
            dataset, Self::dirty_parked_file_reservations(&self.parked_filesystems), &buffered.claim, price.bytes,
        )?)
    }

    pub(super) fn restore_buffered_claim(&mut self, id: InodeId, previous: Option<(u64, Option<u32>)>) {
        let (bytes, grain) = previous.unwrap_or((0, None));
        if self.change_buffered_claim(id, bytes, grain, 0).is_err() {
            self.filesystem.mutation_requires_reopen = true;
        }
    }

    // Non-growth operations (truncate/punch/rollback) may split or remove
    // several ranges. Reconstruct coverage from the authoritative buffer.
    fn buffered_cost_at_size(
        &self, id: InodeId, size: u64, retained: Option<&RetainedPatchManifest>,
    ) -> Result<(u64, u32)> {
        let Some(buffer) = self.filesystem.write_buffers.get(&id) else {
            return Ok((0, 0));
        };
        let base = self.committed_inode_record(id)?;
        let fresh;
        let layout = match retained.and_then(|m| {
            self.mounted_content_reader().current_patch_layout(id, &base, m)
        }) {
            Some(layout) => layout,
            None => {
                fresh = self.read_committed_content_layout(id, &base)?;
                &fresh
            }
        };
        // Reprice all dirty ranges in the already-admitted coordinates,
        // even before their first row has reached a manifest.
        let chunk_size = self.filesystem.buffered_space.get(&id)
            .and_then(|held| held.grain).unwrap_or_else(|| layout.write_chunk_size());
        let grain = u64::from(chunk_size);
        let mut end_chunk = 0;
        let mut total = 0u64;
        for (off, bytes) in buffer.segments() {
            let end = size.min(off.saturating_add(bytes.len() as u64));
            if end <= off {
                continue;
            }
            let last = (end - 1) / grain;
            let first = end_chunk.max(off / grain);
            if first <= last {
                let cost = self
                    .buffered_chunk_cost(grain)?
                    .checked_mul(last - first)
                    .and_then(|v| total.checked_add(v))
                    .ok_or(FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    })?;
                total = cost
                    .checked_add(self.buffered_chunk_cost(grain.min(size - last * grain))?)
                    .ok_or(FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    })?;
            }
            end_chunk = last + 1;
        }
        if total == 0
            && !self
                .filesystem
                .buffered_write_base_records
                .contains_key(&id)
        {
            return Ok((0, chunk_size));
        }
        let tail =
            self.retained_tail_cost(layout, self.uncovered_tail(id, base.size, size, None, grain))?;
        total
            .checked_add(self.buffered_base_cost(layout)?)
            .and_then(|n| n.checked_add(tail))
            .map(|bytes| (bytes, chunk_size))
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })
    }

    pub(super) fn resize_buffered_epoch(
        &mut self, id: InodeId, size: u64, retained: Option<&RetainedPatchManifest>,
    ) -> Result<()> {
        let (next, grain) = self.buffered_cost_at_size(id, size, retained)?;
        self.change_buffered_claim(id, next, Some(grain), 0)
    }

    pub(super) fn reconcile_buffered_claim(&mut self, id: InodeId) {
        if !self.filesystem.write_buffers.contains_key(&id) {
            self.filesystem.buffered_space.remove(&id);
        } else if self
            .inode(id)
            .map(|r| r.size)
            .and_then(|size| self.resize_buffered_epoch(id, size, None))
            .is_err()
        {
            self.filesystem.mutation_requires_reopen = true;
        }
    }

    pub(super) fn reconcile_all_buffered_claims(&mut self) {
        self.filesystem
            .buffered_space
            .retain(|id, _| self.filesystem.write_buffers.contains_key(id));
        let ids: Vec<_> = self.filesystem.write_buffers.keys().copied().collect();
        for id in ids {
            self.reconcile_buffered_claim(id);
        }
    }
}
