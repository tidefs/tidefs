// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A bounded mounted request keeps its export borrow across both
//! member turns. Neither the host nor the caller may select another root.
use super::*;
use tidefs_local_object_store::{host_io::HostIo, pool::{HostedVolumeReads, RawProtectionIdentity}};

fn refused() -> PoolRuntimeError {
    PoolRuntimeError::InvalidVolume("hosted volume request has no exact current member view")
}

impl PoolVolume {
    /// Validate the writable export before lending a private write image.
    /// The normal edit admission must still run after the owner rejoins.
    pub fn check_hosted_write(&self, runtime: &PoolRuntime, start: u64, len: usize) -> Result<()> {
        self.check_hosted_view(runtime)?;
        self.check_flush_predecessor(runtime, false)?;
        let block = self.root.geometry.block_size_bytes as usize;
        if len == 0 || len % block != 0 {
            return Err(PoolRuntimeError::InvalidVolume("write payload must contain whole nonempty blocks"));
        }
        self.check_range(start, u64::try_from(len / block).map_err(|_| PoolRuntimeError::Bounds)?)
    }

    pub fn check_hosted_view(&self, runtime: &PoolRuntime) -> Result<()> {
        self.claim.check_owner(runtime, self.dataset_id)?;
        if runtime.publication_requires_reopen() {
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        if self.export_pin.as_ref().is_none_or(|pin| pin.dataset_id != self.dataset_id
            || !Arc::ptr_eq(&pin.owner, &runtime.active_volume_exports))
            || runtime.dataset_root(self.dataset_id) != Some(&self.committed_reference)
        {
            return Err(PoolRuntimeError::StaleVolumeHandle(self.dataset_id));
        }
        Ok(())
    }

    /// Only decline a request outside the bounded clean map geometry before
    /// posting. A missing pin on an admitted shape is not a cache miss.
    pub fn prepare_hosted_map(&self, runtime: &PoolRuntime, start: u64, count: u64)
        -> Result<Option<PreparedVolumeMapRead<'_>>>
    {
        self.check_hosted_view(runtime)?;
        let (offset, len) = self.read_bounds(start, count)?;
        let first = (offset / VOLUME_CHUNK_SIZE) as u64;
        let last = (offset.saturating_add(len.saturating_sub(1)) / VOLUME_CHUNK_SIZE) as u64;
        if len == 0 || len > volume_ranges::PAYLOAD_BLOCKS * volume_ranges::BLOCK
            || self.root.map_root.is_none() || self.root.geometry.map_level() > PreparedMemberNodeWalk::MAX_PATH_LEVEL
            || self.dirty_ranges.contains_key(&first) || self.dirty_ranges.contains_key(&last)
            || !runtime.pool().hosted_volume_read_layout_supported()
        {
            return Ok(None);
        }
        if runtime.pool().host_selector_busy() {
            return Err(PoolRuntimeError::volume_selector_busy());
        }
        self.prepare_volume_map_read_for(runtime, start, count, false, true)?.map(Some).ok_or_else(refused)
    }
}

fn read_paths(
    walk: PreparedMemberNodeWalk, host: &HostIo, level: u8, chunks: [Option<u64>; 2],
) -> Result<ObservedTwoPaths<ObservedMemberNode>> {
    Ok(walk.read_hosted_volume_paths(host, level, |bytes, level, active, _| {
        choose_volume_children(bytes, level, active, chunks)
    })?)
}

fn choose_volume_children(bytes: &[u8], level: u8, active: [bool; 2], chunks: [Option<u64>; 2])
    -> Option<[Option<(ObjectKey, [u8; 32])>; 2]>
{
    let mut children = [None; 2];
    for ((child, chunk), active) in children.iter_mut().zip(chunks).zip(active) {
        if let Some(chunk) = chunk.filter(|_| active) {
            *child = select_volume_map_child(bytes, level, volume_map_digit(chunk, level))
                .ok()?.map(|reference| (reference.object_key, reference.digest));
        }
    }
    Some(children)
}

impl<'a> PreparedVolumeMapRead<'a> {
    pub fn read_hosted(self, host: &HostIo) -> Result<ResolvedVolumeMapRead<'a>> {
        let Self { volume, chunk, second_chunk, level, within, len, read } = self;
        let chunks = [Some(chunk), second_chunk];
        let path = match read {
            PinnedVolumeLeafPaths::Singleton(walk) => ResolvedVolumePath::Singleton(
                ResolvedVolumeLeaves::decode(read_paths(walk, host, level, chunks)?).ok_or_else(refused)?,
            ),
            PinnedVolumeLeafPaths::Mirror(walk) => {
                let observed = walk.read_hosted_volume_paths(host, level, |bytes, level, active, _| {
                    choose_volume_children(bytes, level, active, chunks)
                })?;
                ResolvedVolumePath::Mirror(Box::new(ResolvedVolumeLeaves::decode(observed).ok_or_else(refused)?))
            }
        };
        Ok(ResolvedVolumeMapRead { volume, chunk, within, len, path })
    }
}

impl<'a> ResolvedVolumeMapRead<'a> {
    /// The map is authenticated but the first pin is gone. Check all
    /// observed births before obtaining a second pin for exact payloads.
    pub fn prepare_hosted_payload(self, runtime: &PoolRuntime) -> Result<HostedVolumeSelection<'a>> {
        self.volume.check_hosted_view(runtime)?;
        let pool = runtime.pool();
        self.check_hosted_map_births(runtime)?;
        let prefix = self.len.min(VOLUME_CHUNK_SIZE - self.within);
        let [left, right] = match &self.path {
            ResolvedVolumePath::Singleton(path) => volume_leaf_spans(path),
            ResolvedVolumePath::Mirror(path) => volume_leaf_spans(path),
        };
        let left = left.map_or(&[][..], |spans| {
            overlapping_volume_spans(spans, self.within, self.within + prefix)
        });
        let right = right.map_or(&[][..], |spans| {
            overlapping_volume_spans(spans, 0, self.len - prefix)
        });
        if left.is_empty() && right.is_empty() { return Ok(HostedVolumeSelection::Hole(self.len)); }
        // A packed page or a wider allocation is not a plain payload. Only
        // the ordinary reader can interpret it. No provider failure reaches
        // this branch and no new map lookup is needed.
        if left.iter().chain(right).any(|span| volume_span_read_binding(span).is_none()) {
            let mut output = vec![0; self.len];
            let (first, second) = output.split_at_mut(prefix);
            read_volume_spans(pool, left, self.within, first)?;
            read_volume_spans(pool, right, 0, second)?;
            return Ok(HostedVolumeSelection::Complete(output));
        }
        let spans = left.iter().map(|span| (span, 0))
            .chain(right.iter().map(|span| (span, VOLUME_CHUNK_SIZE)));
        let (bindings, output) = PoolVolume::scatter_volume_spans(self.within..self.within + self.len, spans)
            .ok_or_else(refused)?;
        let reads = match &self.path {
            ResolvedVolumePath::Singleton(_) => {
                let plan = pool.prepare_published_member_reads_by_digest(&bindings)?.ok_or_else(refused)?;
                pool.bind_hosted_volume_reads(plan)?
            }
            ResolvedVolumePath::Mirror(_) => pool.bind_hosted_mirror_volume_reads(&bindings)?,
        };
        Ok(HostedVolumeSelection::Detached(HostedVolumePayload { map: self, reads, output }))
    }

    fn check_hosted_map_births(&self, runtime: &PoolRuntime) -> Result<()> {
        let pool = runtime.pool();
        if pool.host_selector_busy() { return Err(PoolRuntimeError::volume_selector_busy()); }
        let current = match &self.path {
            ResolvedVolumePath::Singleton(path) => path.is_current(|node| node.is_current(pool)),
            ResolvedVolumePath::Mirror(path) => pool.hosted_mirror_volume_read_view_current()
                && path.is_current(|node| node.is_current(pool)),
        };
        if current { Ok(()) } else { Err(refused()) }
    }
}

fn volume_leaf_spans<N>(path: &ResolvedVolumeLeaves<N>) -> [Option<&[volume_ranges::Span]>; 2] {
    path.leaves.each_ref().map(|leaf| leaf.as_ref().map(|(_, spans)| spans.as_slice()))
}

#[must_use]
pub enum HostedVolumeSelection<'a> {
    Hole(usize),
    Complete(Vec<u8>),
    Detached(HostedVolumePayload<'a>),
}

#[must_use]
pub struct HostedVolumePayload<'a> {
    map: ResolvedVolumeMapRead<'a>,
    reads: HostedVolumeReads,
    output: VolumeReadOutput,
}

#[must_use]
pub struct HostedVolumeReply<'a> {
    map: ResolvedVolumeMapRead<'a>,
    births: Vec<RawProtectionIdentity>,
    bytes: Vec<u8>,
}

impl<'a> HostedVolumePayload<'a> {
    pub fn read(self, host: &HostIo) -> Result<HostedVolumeReply<'a>> {
        let (rows, births) = self.reads.read(host)?;
        let bytes = self.output.assemble(rows.into_iter().map(Ok).collect())?.ok_or_else(refused)?;
        Ok(HostedVolumeReply { map: self.map, births, bytes })
    }
}

impl HostedVolumeReply<'_> {
    pub fn finish(self, runtime: &PoolRuntime) -> Result<Vec<u8>> {
        self.map.volume.check_hosted_view(runtime)?;
        self.map.check_hosted_map_births(runtime)?;
        if !runtime.pool().hosted_volume_births_current(&self.births)
            || self.bytes.len() != self.map.len
        {
            return Err(refused());
        }
        Ok(self.bytes)
    }
}

impl<'volume, 'data> PinnedLocalVolumeLeaves<'volume, 'data> {
    pub fn read_hosted(self, host: &HostIo) -> Result<VerifiedLocalVolumeLeaves<'volume, 'data>> {
        let Self { write, ranges, read } = self;
        let PinnedVolumeLeafPaths::Singleton(walk) = read else { return Err(refused()); };
        let chunks = ranges.each_ref().map(|range| range.as_ref().map(|range| range.index));
        let path = read_paths(walk, host, write.volume.root.geometry.map_level(), chunks)?;
        let verified = decode_volume_edit_path(path, ranges, &write.operation).ok_or_else(refused)?;
        Ok(VerifiedLocalVolumeLeaves { write, verified: Some(VerifiedVolumeEdit::Singleton(verified)) })
    }
}

impl<'volume, 'data> VerifiedLocalVolumeLeaves<'volume, 'data> {
    pub fn finish_hosted(self, runtime: &PoolRuntime) -> Result<PlannedLocalVolumeEdit<'volume, 'data>> {
        let Self { mut write, verified } = self;
        write.volume.check_flush_predecessor(runtime, false)?;
        let Some(VerifiedVolumeEdit::Singleton(path)) = verified else { return Err(refused()); };
        let leaves = path.live_leaves(|node| node.is_current(runtime.pool())).ok_or_else(refused)?;
        let planned = write.planned.get_or_insert_with(Vec::new);
        planned.extend(leaves.into_iter().flatten().map(|leaf| leaf.entry));
        planned.sort_unstable_by_key(|entry| entry.0);
        Ok(write)
    }
}

impl PinnedLocalFlushMap {
    pub fn read_hosted(self, host: &HostIo) -> Result<ReadLocalFlushMap> {
        let Self { plan, walk } = self;
        let LocalFlushMapRead::Singleton(walk) = walk else { return Err(refused()); };
        let (level, budget) = (plan.level, plan.budget);
        let mut failure = None;
        let map = plan.finish(|select| {
            match walk.read_hosted_flush_map(host, level, budget, select) {
                Ok((node, children)) => Some(FlushMapEvidence::Singleton { node, children }),
                Err(error) => { failure = Some(error); None }
            }
        });
        map.ok_or_else(|| failure.map_or_else(refused, PoolRuntimeError::from))
    }
}
