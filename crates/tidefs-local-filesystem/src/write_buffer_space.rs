// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Reserve the immutable content a buffered inode can append. Logical quota
//! and dirty-memory permits do not pay for copy-on-write publication.
use super::*;

#[derive(Debug)]
pub(super) struct BufferedClaim {
    // Dirty ranges are priced and sealed in their predecessor's coordinates.
    pub(super) grain: u32,
    pub(super) claim: tidefs_pool_runtime::PayloadClaim,
}

impl PoolDatasetOwner {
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
                let size = inline.bytes.len() as u64;
                let full = size / grain;
                let last = size % grain;
                let tail = if last == 0 {
                    0
                } else {
                    self.buffered_chunk_cost(last)?
                };
                let cost = self
                    .buffered_chunk_cost(grain)?
                    .checked_mul(full)
                    .and_then(|n| n.checked_add(tail))
                    .ok_or(FileSystemError::SizeOverflow { requested: size })?;
                (0, cost)
            }
        };
        let bytes = encoding::manifest_wire_len(entries).ok_or(FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })?;
        self.store
            .pool()
            .data_object_append_cost(bytes)?
            .checked_add(migration)
            .and_then(|bytes| bytes.checked_add(self.store.canonical_root_append_cost()))
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })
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

    fn change_buffered_claim(&mut self, id: InodeId, next: u64, grain: u32, converting: u64) -> Result<()> {
        self.change_buffered_claim_below(id, next, grain, converting, None)
    }

    fn change_buffered_claim_below(
        &mut self, id: InodeId, next: u64, grain: u32, converting: u64, ceiling: Option<u64>,
    ) -> Result<()> {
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
        debug_assert_eq!(claim.grain, grain);
        let claim = &mut claim.claim;
        let old = claim.reserved_bytes();
        let mut result = claim.replace_filesystem_with_ceiling(&self.store, dataset, protected, siblings, next, ceiling);
        if converting != 0 && old == 0
            && matches!(result, Err(PoolRuntimeError::PhysicalNoSpace { .. }))
        {
            let peers = Self::dirty_parked_file_reservations(&self.parked_filesystems);
            match self.store.make_file_grant_room(dataset, protected, peers, next) {
                Ok(true) => {
                    let siblings = Self::dirty_parked_file_reservations(&self.parked_filesystems);
                    result = claim.replace_filesystem_with_ceiling(&self.store, dataset, protected, siblings, next, ceiling);
                }
                Ok(false) => {}
                Err(error) => result = Err(error),
            }
        }
        if result.is_err() && old == 0 {
            self.filesystem.buffered_space.remove(&id);
        }
        result.map_err(|e| self.map_physical_capacity_error(e))
    }

    /// Only walk chunks affected by this request. A second write into the
    /// same pending chunk replaces data rather than allocating another chunk.
    pub(super) fn reserve_buffered_write(
        &mut self,
        id: InodeId,
        offset: u64,
        end: u64,
        size: u64,
        base: &InodeRecord,
        converted: u64,
        selected_layout: Option<&ContentLayout>,
    ) -> Result<()> {
        let held = self.filesystem.buffered_space.get(&id);
        let first = held.is_none();
        let mut layout = selected_layout;
        let initial_layout;
        let (mut next, chunk_size) = if let Some(held) = held {
            (held.claim.reserved_bytes(), held.grain)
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
        if first && converted == 0 && end.checked_sub(offset) == Some(4096) {
            if layout.is_some_and(|layout| self.uses_small_map(base.size, size, offset, layout)) {
                let (leaf, map, root) = self.small_mapping_price()?;
                let next = leaf.checked_add(map).and_then(|n| n.checked_add(root))
                    .and_then(|n| n.checked_add(Pool::funded_receipt_marker_append_bytes())).ok_or(StoreError::NoSpace)?;
                // Bound the sole mapping, transaction, reclaim and canonical
                // prefix. The publisher separately reprices the actual set.
                let next = if self.fused_mapping_enabled() { next + (48 << 10) } else { next };
                self.change_buffered_claim(id, next, chunk_size, credit)?;
                eprintln!("TIDEFS_SMALL_MAP funded={next}");
                return Ok(());
            }
            if let Some((charge, ceiling, shape)) = self.fixed_admission(
                base.size, size, offset, layout, next,
            )? {
                let result = self.change_buffered_claim_below(id, charge, chunk_size, credit, Some(ceiling));
                eprintln!("TIDEFS_MAPPING_ADMISSION shape={shape} flat={next} charge={charge} ceiling={ceiling} accepted={}", result.is_ok());
                return result;
            }
        }
        self.change_buffered_claim(id, next, chunk_size, credit)
    }

    pub(super) fn restore_buffered_claim(&mut self, id: InodeId, previous: Option<(u64, u32)>) {
        let (bytes, grain) = previous.unwrap_or((0, 0));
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
            .map_or_else(|| layout.write_chunk_size(), |held| held.grain);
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
        self.change_buffered_claim(id, next, grain, 0)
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

// Observation only: this branch never spends the quote or writes a mapping.
// Keep the trial geometry separate from the current manifest cost model.
const MAPPING_QUOTE_CHUNK: u64 = 128 * 1024;
const MAPPING_QUOTE_FANOUT: u64 = 32;
const MAPPING_QUOTE_PAGE: u64 = 128 + MAPPING_QUOTE_FANOUT * 104;
const MAPPING_QUOTE_FILE_ROOT: u64 = 128 + 104;

fn mapping_quote_chunk(eof: u64, next: u64, offset: u64) -> Option<u64> {
    if eof != next || eof > MAPPING_QUOTE_FANOUT * MAPPING_QUOTE_FANOUT * MAPPING_QUOTE_CHUNK
        || offset % 4096 != 0 || offset.checked_add(4096)? > eof
    {
        return None;
    }
    let index = offset / MAPPING_QUOTE_CHUNK;
    // Do not infer the final chunk's length from a rounded-up slot.
    ((index + 1) * MAPPING_QUOTE_CHUNK <= eof).then_some(index)
}

impl PoolDatasetOwner {
    pub(super) fn fused_mapping_enabled(&self) -> bool {
        cfg!(target_os = "linux") && std::env::var_os("TIDEFS_EXPERIMENT_MAPPING_FUSED").as_deref() == Some(std::ffi::OsStr::new("1"))
    }

    pub(super) fn uses_small_map(&self, eof: u64, next: u64, offset: u64, layout: &ContentLayout) -> bool {
        std::env::var_os("TIDEFS_EXPERIMENT_SMALL_MAP").as_deref() == Some(std::ffi::OsStr::new("1"))
            && self.filesystem.mounted_dataset_id == ROOT_DATASET_ID && !self.filesystem.dedup_enabled
            && self.filesystem.content_compression_policy.algorithm == ContentCompressionAlgorithm::None
            && self.store.pool().has_single_raw_checkpoint_inventory()
            && eof == 2 * MAPPING_QUOTE_CHUNK
            && mapping_quote_chunk(eof, next, offset).is_some()
            && matches!(layout, ContentLayout::Chunked(m) if u64::from(m.chunk_size) == MAPPING_QUOTE_CHUNK
                && m.chunks.len() == 2 && m.chunks.iter().all(|r| !r.is_hole() && r.placement_receipt_generation > 0))
    }

    pub(super) fn small_mapping_price(&self) -> Result<(u64, u64, u64)> {
        let pool = self.store.pool();
        Ok((pool.data_object_append_cost(encoding::chunk_wire_len(MAPPING_QUOTE_CHUNK))?,
            pool.data_object_append_cost(encoding::SMALL_MAP_WIRE_BYTES)?, self.store.canonical_root_append_cost()))
    }

    // Price one qualified first buffer before dirty admission. This trial
    // changes the actual Pool hold, but the writer still emits a flat layout.
    fn fixed_admission(
        &self, eof: u64, next: u64, offset: u64, layout: Option<&ContentLayout>, flat: u64,
    ) -> Result<Option<(u64, u64, &'static str)>> {
        if mapping_quote_chunk(eof, next, offset).is_none() {
            return Ok(None);
        }
        let Ok(policy) = std::env::var("TIDEFS_EXPERIMENT_MAPPING_ADMISSION") else {
            return Ok(None);
        };
        let Some((mode, ceiling)) = policy.split_once(':') else { return Ok(None); };
        let Ok(ceiling) = ceiling.parse::<u64>() else { return Ok(None); };
        let pool = self.store.pool();
        if self.filesystem.mounted_dataset_id != ROOT_DATASET_ID || self.filesystem.dedup_enabled
            || self.filesystem.content_compression_policy.algorithm != ContentCompressionAlgorithm::None
            || !pool.has_single_raw_checkpoint_inventory()
        {
            return Ok(None);
        }
        let Some(ContentLayout::Chunked(manifest)) = layout else { return Ok(None); };
        if u64::from(manifest.chunk_size) != MAPPING_QUOTE_CHUNK {
            return Ok(None);
        }
        let Some(row) = content::find_chunk_in_manifest(manifest, offset / MAPPING_QUOTE_CHUNK) else { return Ok(None); };
        if row.is_hole() || row.placement_receipt_generation == 0 || u64::from(row.len) != MAPPING_QUOTE_CHUNK {
            return Ok(None);
        }
        let Some(fixed) = (match mode {
            "flat" => return Ok(Some((flat, ceiling, "flat"))),
            "fixed" => pool.data_object_append_cost(MAPPING_QUOTE_PAGE)?.checked_mul(2)
                .and_then(|v| v.checked_add(pool.data_object_append_cost(MAPPING_QUOTE_FILE_ROOT).ok()?))
                .and_then(|v| v.checked_add(pool.data_object_append_cost(encoding::chunk_wire_len(MAPPING_QUOTE_CHUNK)).ok()?))
                .and_then(|v| v.checked_add(self.store.canonical_root_append_cost())),
            _ => return Ok(None),
        }) else {
            return Err(FileSystemError::SizeOverflow { requested: u64::MAX });
        };
        // The current flat writer must still be fully funded.
        Ok(Some((flat.max(fixed), ceiling, "fixed")))
    }

    pub(super) fn observe_fixed_mapping_quote(
        &self, inode: InodeId, old: &InodeRecord, next: &InodeRecord, layout: &ContentLayout,
        patches: &[ContentOverlayPatch<'_>],
    ) {
        let [patch] = patches else { return; };
        if patch.bytes.len() != 4096 || std::env::var_os("TIDEFS_EXPERIMENT_MAPPING_QUOTE").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return;
        }
        let observation = (|| {
            let index = mapping_quote_chunk(old.size, next.size, patch.offset).ok_or("range")?;
            let pool = self.store.pool();
            if self.filesystem.mounted_dataset_id != ROOT_DATASET_ID || self.filesystem.dedup_enabled
                || self.filesystem.content_compression_policy.algorithm != ContentCompressionAlgorithm::None
                || !pool.has_single_raw_checkpoint_inventory()
            {
                return Err("carrier");
            }
            let ContentLayout::Chunked(manifest) = layout else { return Err("layout"); };
            if u64::from(manifest.chunk_size) != MAPPING_QUOTE_CHUNK {
                return Err("grain");
            }
            let Some(row) = content::find_chunk_in_manifest(manifest, index) else { return Err("hole"); };
            if row.is_hole() || row.placement_receipt_generation == 0 || u64::from(row.len) != MAPPING_QUOTE_CHUNK {
                return Err("unqualified-row");
            }
            let held = self.filesystem.buffered_space.get(&inode).ok_or("no-claim")?;
            if u64::from(held.grain) != MAPPING_QUOTE_CHUNK { return Err("claim-grain"); }
            let held = held.claim.reserved_bytes();
            let cost = |len| pool.data_object_append_cost(len).map_err(|_| "price");
            let chunk = cost(encoding::chunk_wire_len(MAPPING_QUOTE_CHUNK))?;
            let flat = cost(encoding::manifest_wire_len(manifest.chunks.len() as u64).ok_or("price")?)?;
            let page = cost(MAPPING_QUOTE_PAGE)?;
            let file_root = cost(MAPPING_QUOTE_FILE_ROOT)?;
            let checkpoint = self.store.canonical_root_append_cost();
            let current = chunk.checked_add(flat).and_then(|v| v.checked_add(checkpoint)).ok_or("price")?;
            let candidate = page.checked_mul(2).and_then(|v| v.checked_add(file_root))
                .and_then(|v| v.checked_add(chunk)).and_then(|v| v.checked_add(checkpoint)).ok_or("price")?;
            Ok((manifest.chunks.len(), held, chunk, flat, page, file_root, checkpoint, current, candidate))
        })();
        match observation {
            Ok((rows, held, chunk, flat, page, file_root, checkpoint, current, candidate)) => {
                eprintln!("TIDEFS_MAPPING_QUOTE rows={rows} held={held} chunk={chunk} flat={flat} page={page} file_root={file_root} checkpoint={checkpoint} current={current} candidate={candidate}");
            }
            Err(reason) => eprintln!("TIDEFS_MAPPING_QUOTE skipped={reason}"),
        }
    }
}

#[cfg(test)]
mod mapping_quote_tests {
    use super::*;

    #[test]
    fn quote_accepts_only_one_aligned_complete_existing_chunk() {
        let chunk = MAPPING_QUOTE_CHUNK;
        assert_eq!(mapping_quote_chunk(2 * chunk, 2 * chunk, chunk + 4096), Some(1));
        assert_eq!(mapping_quote_chunk(2 * chunk, 2 * chunk, chunk + 4097), None);
        assert_eq!(mapping_quote_chunk(2 * chunk - 1, 2 * chunk - 1, chunk + 4096), None);
        assert_eq!(mapping_quote_chunk(2 * chunk, 3 * chunk, chunk + 4096), None);
        assert_eq!(mapping_quote_chunk(2 * chunk, 2 * chunk, 2 * chunk), None);
        assert_eq!(mapping_quote_chunk(1025 * chunk, 1025 * chunk, 4096), None);
        assert_eq!(mapping_quote_chunk(1024 * chunk, 1024 * chunk, 1024 * chunk - 4096), Some(1023));
    }
}
