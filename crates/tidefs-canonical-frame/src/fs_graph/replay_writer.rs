// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Ordered native edits of a flat or indexed replayable volume.
use super::super::intent_wire::{self, Image, LIMIT};
use super::*;

const MAX_DIRTY: usize = LIMIT * 2;
const MAX_FLAT_UNION: usize = Tree::Volume.limit() + MAX_DIRTY;

// The offsets live with the owner; large byte buffers live in the adapter's
// reserved heap and never move to the worker stack.
pub struct ReplayScratch<'a> {
    pub writes: &'a mut [Sector; LIMIT],
    pub images: &'a mut [Image; 2],
    pub package: &'a mut [Sector; redo_layout::MAX_ROWS + 1],
    pub observed: &'a mut [Sector; redo_layout::MAX_ROWS + 1],
}

pub(super) struct IntentLog {
    offsets: [u64; LIMIT],
    pub(super) len: usize,
}
impl IntentLog {
    pub(super) const fn new() -> Self {
        Self {
            offsets: [0; LIMIT],
            len: 0,
        }
    }

    fn overlay(&self, at: u64, bytes: &mut [u8], writes: &[Sector; LIMIT]) {
        for (&offset, data) in self.offsets[..self.len].iter().zip(writes) {
            overlay(at, bytes, offset, data);
        }
    }
}

fn overlay(at: u64, bytes: &mut [u8], offset: u64, data: &Sector) {
    let hi = (at + bytes.len() as u64).min(offset + BLOCK);
    let lo = at.max(offset);
    if lo < hi {
        bytes[(lo - at) as usize..(hi - at) as usize]
            .copy_from_slice(&data[(lo - offset) as usize..(hi - offset) as usize]);
    }
}

struct Port<'a, P>(&'a mut P);
impl<P: ExclusiveMember> redo_wire::SealIo for Port<'_, P> {
    type Error = GraphError;
    fn store(&mut self, at: u64, bytes: &[u8]) -> Result<(), GraphError> {
        self.0.put_run(at, bytes)
    }
    fn read(&mut self, at: u64, bytes: &mut [u8]) -> Result<(), GraphError> {
        self.0.read_run(at, bytes)
    }
    fn stabilize(&mut self) -> Result<(), GraphError> {
        self.0.sync()
    }
}
impl<P: ExclusiveMember> intent_wire::ReceiptIo for Port<'_, P> {
    type Error = GraphError;
    fn store(&mut self, at: u64, image: &Image) -> Result<(), GraphError> {
        self.0.put_run(at, image)
    }
    fn read(&mut self, at: u64, image: &mut Image) -> Result<(), GraphError> {
        self.0.read_run(at, image)
    }
    fn stabilize(&mut self) -> Result<(), GraphError> {
        self.0.sync()
    }
}

pub(super) fn seal(
    port: &mut impl ExclusiveMember,
    g: NonZeroU64,
    end: u64,
    package: &[u8],
    observed: &mut [u8],
) -> Result<(), OpenError> {
    redo_wire::publish(g, end, package, observed, &mut Port(port)).map_err(|e| match e {
        redo_wire::SealError::Io(e) => e.into(),
        redo_wire::SealError::Bounds => GraphError::InvalidGraph.into(),
        redo_wire::SealError::Readback => OpenError::Unverified,
    })
}

struct Plan {
    chunks: [u64; MAX_DIRTY],
    len: usize,
}
impl Plan {
    fn touched(offsets: impl Iterator<Item = u64>) -> Result<Self, GraphError> {
        let mut plan = Self {
            chunks: [0; MAX_DIRTY],
            len: 0,
        };
        for at in offsets {
            for q in at / CHUNK..=(at + BLOCK - 1) / CHUNK {
                match plan.chunks[..plan.len].binary_search(&q) {
                    Ok(_) => (),
                    Err(i) => {
                        if plan.len == MAX_DIRTY {
                            return Err(GraphError::Workspace);
                        }
                        plan.chunks.copy_within(i..plan.len, i + 1);
                        plan.chunks[i] = q;
                        plan.len += 1;
                    }
                }
            }
        }
        Ok(plan)
    }
    fn frames(
        &self,
        index: Node,
        frontier: u64,
        end: u64,
        tip_marks: usize,
        mark_limit: usize,
    ) -> Result<usize, OpenError> {
        let dirty = &self.chunks[..self.len];
        let max = *dirty.last().ok_or(GraphError::InvalidGraph)?;
        let top = if index.contains(max) {
            index
        } else {
            Node::for_tip(max)
        };
        let frames =
            volume_wire::indexed_path_frames(top, dirty).ok_or(GraphError::InvalidGraph)?;
        // Count newly keyed base-zero children not already charged by a
        // dirty path. The new manifest itself is included in the three roots.
        let clean_spine = (index.level..top.level)
            .filter(|&level| Node::containing(level, dirty[0]).base != 0)
            .count() as u64;
        let frames = frames
            .checked_add(clean_spine)
            .ok_or(GraphError::InvalidGraph)?;
        reserve(frames, frontier, end, tip_marks, mark_limit)
    }

    #[inline(never)]
    fn flat_frames(&self, rows: core::slice::ChunksExact<'_, u8>) -> Result<u64, GraphError> {
        let dirty = &self.chunks[..self.len];
        let mut keys = [0; MAX_FLAT_UNION];
        let mut n = 0;
        let mut i = 0;
        for row in rows {
            let q = leaf_wire::u64_at(row, 0);
            while i < dirty.len() && dirty[i] < q {
                keys[n] = dirty[i];
                n += 1;
                i += 1;
            }
            i += usize::from(dirty.get(i) == Some(&q));
            keys[n] = q;
            n += 1;
        }
        keys[n..n + dirty.len() - i].copy_from_slice(&dirty[i..]);
        n += dirty.len() - i;
        if n <= Tree::Volume.limit() {
            return Ok(3 + self.len as u64);
        }
        let keys = &keys[..n];
        let top = Node::for_tip(keys[n - 1]);
        // Unlike an indexed edit, promotion cannot carry metadata pages:
        // charge all retained child paths, but only dirty data images.
        let full = volume_wire::indexed_path_frames(top, keys).ok_or(GraphError::InvalidGraph)?;
        Ok(full - (n - self.len) as u64)
    }
}

fn reserve(
    frames: u64,
    frontier: u64,
    end: u64,
    tip_marks: usize,
    mark_limit: usize,
) -> Result<usize, OpenError> {
    // The next traversal retains the current root and its successor. At
    // most the staged frames add marks present in neither copy of the tip.
    if tip_marks * 2 + frames as usize > mark_limit
        || frames > redo_layout::MAX_ROWS as u64
        || member_label::append_suffix_len(frontier, end)
            .filter(|n| *n / BLOCK >= frames)
            .is_none()
    {
        return Err(OpenError::NoSpace);
    }
    Ok(frames as usize)
}

impl<P: ExclusiveMember> CleanWriter<P> {
    fn base(&self) -> intent_wire::Base {
        intent_wire::Base {
            identity: self.request.identity,
            generation: self.tip.descriptor.generation,
            digest: self.tip.digest,
        }
    }

    /// Return the base read alone unless pending bytes overlap it. Before
    /// using those bytes, recheck both copies of every intent for the held
    /// base. The ordered caller must not publish `out` on error.
    pub fn read_replayable(
        &mut self,
        offset: u64,
        out: &mut Sector,
        scratch: &mut Sector,
        mut log: ReplayScratch<'_>,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), GraphError> {
        if !self.replayable || self.fenced || !self.port.held() {
            return Err(GraphError::Io);
        }
        super::super::read_volume(
            self.volume,
            offset,
            out,
            scratch,
            |off, dst| self.port.read(off, dst),
            &hash,
        )?;
        let end = offset + BLOCK; // read_volume checked the complete sector range.
        if self.log.offsets[..self.log.len]
            .iter()
            .any(|&at| at < end && offset < at + BLOCK)
        {
            let backup = self.bytes - LABEL_AREA_BYTES;
            if self.confirm_held_intents(&mut log, backup, &hash).is_err() {
                self.fenced = true;
                return Err(GraphError::Io);
            }
            self.log.overlay(offset, out, log.writes);
        }
        Ok(())
    }

    /// Acknowledge one aligned write only after granting a whole-prefix
    /// checkpoint and confirming the shared intent pair. A full window is
    /// sealed first; an unacknowledged request never enters that checkpoint.
    #[inline(never)]
    pub fn write_replayable(
        &mut self,
        at: u64,
        data: &Sector,
        mut work: Scratch<'_>,
        candidate: &mut Sector,
        mut log: ReplayScratch<'_>,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), OpenError> {
        if self.fenced || !self.port.held() {
            return Err(OpenError::NotExclusive);
        }
        if !self.replayable {
            return Err(GraphError::UnsupportedProfile.into());
        }
        if at % BLOCK != 0
            || at
                .checked_add(BLOCK)
                .is_none_or(|end| end > self.volume.capacity)
        {
            return Err(GraphError::InvalidGraph.into());
        }
        let end = self.bytes - LABEL_AREA_BYTES;
        loop {
            let base = self.base();
            base.generation.checked_add(1).ok_or(OpenError::Clock)?;
            if self.log.len == LIMIT {
                self.checkpoint(&mut work, candidate, &mut log, &hash)?;
                continue;
            }
            let plan = Plan::touched(
                self.log.offsets[..self.log.len]
                    .iter()
                    .copied()
                    .chain(core::iter::once(at)),
            )?;
            match self.reserve_plan(&plan, end, &mut work, &hash) {
                Err(OpenError::NoSpace) if self.log.len != 0 => {
                    self.checkpoint(&mut work, candidate, &mut log, &hash)?;
                    continue;
                }
                Err(error) => {
                    if matches!(error, OpenError::Graph(_)) {
                        self.fenced = true;
                    }
                    return Err(error);
                }
                Ok(_) => (),
            }
            // Authenticate both the existing chunk and an absent path
            // before publishing a receipt; a zero result is now admissible.
            self.fenced = true;
            self.validate_paths(at, &mut work, &hash)?;
            // IntentWindow.live_append_checks_entire_prefix: recovery
            // needs the preceding records before it can reach the new one.
            self.confirm_held_intents(&mut log, end, &hash)?;
            let n = self.log.len;
            let [image, observed] = &mut *log.images;
            intent_wire::encode_into(
                base,
                n,
                intent_wire::Write {
                    dataset: self.volume.id,
                    offset: at,
                    bytes: data,
                },
                image,
                &hash,
            );
            intent_wire::Pair::new(base, n, end)
                .ok_or(GraphError::InvalidGraph)?
                .publish(&mut Port(&mut self.port), image, observed)
                .map_err(intent_error)?;
            log.writes[n].copy_from_slice(data);
            self.log.offsets[n] = at;
            self.log.len += 1;
            self.fenced = false;
            return Ok(());
        }
    }

    #[inline(never)]
    fn reserve_plan(
        &mut self,
        plan: &Plan,
        end: u64,
        work: &mut Scratch<'_>,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<usize, OpenError> {
        let marks = work.graph.marks.len();
        if let Some(top) = self.index {
            return plan.frames(top, self.frontier, end, self.tip_marks, marks);
        }
        let current = read_payload(
            &self.volume.manifest,
            &mut work.map[0],
            &mut |at, bytes| self.port.read(at, bytes),
            hash,
        )?;
        let frames = plan.flat_frames(row_err(Tree::Volume.rows(current))?)?;
        reserve(frames, self.frontier, end, self.tip_marks, marks)
    }

    #[inline(never)]
    fn validate_paths(
        &mut self,
        at: u64,
        work: &mut Scratch<'_>,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), GraphError> {
        for q in at / CHUNK..=(at + BLOCK - 1) / CHUNK {
            let len =
                volume_wire::chunk_len(self.volume.capacity, q).ok_or(GraphError::InvalidGraph)?;
            super::super::read_volume_chunk(
                self.volume,
                q,
                &mut work.map[0][..len],
                &mut work.graph.sectors[0],
                |off, dst| self.port.read(off, dst),
                hash,
            )?;
        }
        Ok(())
    }

    /// Check the held intent copies before the existing block barrier.
    /// A flush never folds the window or changes the selected base.
    pub fn flush(
        &mut self,
        scratch: Option<ReplayScratch<'_>>,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), OpenError> {
        if self.fenced || !self.port.held() {
            return Err(OpenError::NotExclusive);
        }
        self.fenced = true;
        if self.log.len != 0 {
            let mut log = scratch.ok_or(GraphError::Workspace)?;
            self.confirm_held_intents(&mut log, self.bytes - LABEL_AREA_BYTES, &hash)?;
        }
        self.port.sync()?;
        self.fenced = false;
        Ok(())
    }

    /// Fold the current prefix under the live owner. The carrier serializes
    /// this with I/O; no later write is covered by this receipt.
    #[inline(never)]
    pub fn checkpoint_replayable(
        &mut self,
        mut work: Scratch<'_>,
        candidate: &mut Sector,
        mut log: ReplayScratch<'_>,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), OpenError> {
        if self.fenced || !self.port.held() {
            return Err(OpenError::NotExclusive);
        }
        if !self.replayable {
            return Err(GraphError::UnsupportedProfile.into());
        }
        if self.log.len == 0 {
            return self.flush(None, hash);
        }
        self.checkpoint(&mut work, candidate, &mut log, &hash)
    }

    /// Reauthenticate the acknowledged media prefix; never repair it from
    /// RAM. After staging only inside the reservation, retain the old intent
    /// bank until the exact successor and its graph have been verified.
    #[inline(never)]
    fn checkpoint(
        &mut self,
        work: &mut Scratch<'_>,
        candidate: &mut Sector,
        log: &mut ReplayScratch<'_>,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), OpenError> {
        self.fenced = true;
        let base = self.base();
        let g = base.generation.checked_add(1).ok_or(OpenError::Clock)?;
        let end = self.bytes - LABEL_AREA_BYTES;
        let (manifest, parent, alloc, frontier, frames, next_index) =
            self.stage_checkpoint(work, log, g, end, hash)?;
        self.commit_graph(
            Scratch {
                graph: Workspace {
                    sectors: work.graph.sectors,
                    marks: work.graph.marks,
                },
                map: work.map,
            },
            candidate,
            manifest,
            parent,
            alloc,
            frontier,
            g,
            Some((&mut log.package[..=frames], &mut log.observed[..=frames])),
            hash,
        )?;
        self.index = next_index;
        Ok(())
    }

    fn confirm_held_intents(
        &mut self,
        log: &mut ReplayScratch<'_>,
        end: u64,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), OpenError> {
        let base = self.base();
        let [encoded, readback] = &mut *log.images;
        for (n, &offset) in self.log.offsets[..self.log.len].iter().enumerate() {
            intent_wire::encode_into(
                base,
                n,
                intent_wire::Write {
                    dataset: self.volume.id,
                    offset,
                    bytes: &log.writes[n],
                },
                encoded,
                hash,
            );
            intent_wire::Pair::new(base, n, end)
                .ok_or(GraphError::InvalidGraph)?
                .confirm(&mut Port(&mut self.port), encoded, readback)
                .map_err(intent_error)?;
        }
        Ok(())
    }

    #[allow(clippy::type_complexity)]
    #[inline(never)]
    fn stage_checkpoint(
        &mut self,
        work: &mut Scratch<'_>,
        log: &mut ReplayScratch<'_>,
        g: NonZeroU64,
        end: u64,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<
        (
            leaf_wire::Edge,
            leaf_wire::Edge,
            leaf_wire::Edge,
            u64,
            usize,
            Option<Node>,
        ),
        OpenError,
    > {
        let plan = Plan::touched(self.log.offsets[..self.log.len].iter().copied())?;
        let upper = self.reserve_plan(&plan, end, work, hash)?;
        self.confirm_held_intents(log, end, hash)?;
        let [image, readback, scratch] = &mut *work.graph.sectors;
        let reserved = self.frontier + upper as u64 * BLOCK;
        let mut batch = Batch {
            port: &mut self.port,
            next: self.frontier,
            end: reserved,
            image,
            readback,
            redo: Some(RedoBatch {
                start: self.frontier,
                frames: &mut log.package[1..=upper],
            }),
        };
        let edits_len = plan.len + Tree::Volume.limit();
        let edits = work
            .graph
            .marks
            .get_mut(..edits_len)
            .ok_or(GraphError::Workspace)?;
        edits.fill(None);
        let mut staged = 0;
        let mut removed = [0; MAX_DIRTY];
        let mut removed_count = 0;
        for (&q, entry) in plan.chunks[..plan.len].iter().zip(edits.iter_mut()) {
            let start = q * CHUNK;
            let len =
                volume_wire::chunk_len(self.volume.capacity, q).ok_or(GraphError::InvalidGraph)?;
            let bytes = &mut work.map[0][..len];
            let present = super::super::read_volume_chunk(
                self.volume,
                q,
                bytes,
                scratch,
                |off, dst| batch.port.read(off, dst),
                hash,
            )?;
            self.log.overlay(start, bytes, log.writes);
            if bytes.iter().all(|&b| b == 0) {
                if present {
                    removed[removed_count] = q;
                    removed_count += 1;
                }
                *entry = None;
                continue;
            }
            staged += 1;
            *entry = Some(batch.stage(
                volume_wire::key(self.volume.id, Kind::Data, q, g),
                bytes,
                hash,
            )?);
        }
        let removed = &removed[..removed_count];
        let (manifest, next_index) = match (self.index, staged, removed.is_empty()) {
            (index, 0, true) => (self.volume.manifest, index),
            (Some(index), _, true) => {
                let tip = Node::for_tip(
                    edits[..plan.len]
                        .iter()
                        .flatten()
                        .last()
                        .ok_or(GraphError::InvalidGraph)?
                        .frame
                        .key
                        .ordinal,
                );
                let tip = if tip.level > index.level { tip } else { index };
                let (manifest, replaced) = IndexEdit {
                    volume: self.volume,
                    g,
                    edits: &edits[..plan.len],
                    insert: true,
                    graft: (tip != index).then_some((index, self.volume.manifest)),
                    removed,
                    hash,
                }
                .rewrite(
                    tip,
                    true,
                    (tip == index).then_some(self.volume.manifest),
                    work.map,
                    scratch,
                    &mut batch,
                )?;
                if replaced != staged {
                    return Err(GraphError::InvalidGraph.into());
                }
                (manifest.ok_or(GraphError::InvalidGraph)?, Some(tip))
            }
            (Some(index), _, false) => stage_index_removal(
                self.volume,
                index,
                edits,
                plan.len,
                removed,
                work.map,
                scratch,
                &mut batch,
                g,
                hash,
            )?,
            (None, _, _) => stage_flat_map(
                self.volume,
                edits,
                plan.len,
                removed,
                work.map,
                scratch,
                &mut batch,
                g,
                hash,
            )?,
        };
        let (parent, alloc, frontier) = stage_roots(
            &mut batch,
            work.map,
            scratch,
            (self.volume.id, self.volume.catalog),
            manifest,
            self.request.identity,
            g,
            end,
            false,
            hash,
        )?;
        let actual = ((frontier - self.frontier) / BLOCK) as usize;
        Ok((manifest, parent, alloc, frontier, actual, next_index))
    }
}

// A removal can empty a child, unpin the old height, or make the whole
// map fit inline. Walk authenticated metadata before staging any pages;
// unchanged data references need not be re-staged or re-read here. The
// prospective graph and the publication check still authenticate them.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn stage_index_removal(
    volume: Volume,
    index: Node,
    edits: &mut [Option<leaf_wire::Edge>],
    dirty_len: usize,
    removed: &[u64],
    pages: &mut [Sector; VOLUME_SECTORS],
    scratch: &mut Sector,
    batch: &mut Batch<'_, impl ExclusiveMember>,
    g: NonZeroU64,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<(leaf_wire::Edge, Option<Node>), GraphError> {
    let (dirty, retained) = edits.split_at_mut(dirty_len);
    let mut count = dirty.iter().flatten().count();
    let mut max = dirty.iter().flatten().map(|e| e.frame.key.ordinal).max();
    let mut left = [None; volume_wire::MAX_LEVEL as usize];
    super::super::inspect_map(
        volume,
        pages,
        &mut |at, out| batch.port.read(at, out),
        hash,
        &mut |edge| {
            let key = edge.frame.key;
            let q = key.ordinal;
            if key.kind == Kind::Data {
                if removed.binary_search(&q).is_err()
                    && !dirty.iter().flatten().any(|e| e.frame.key.ordinal == q)
                {
                    if let Some(row) = retained.get_mut(count) {
                        *row = Some(edge);
                    }
                    count += 1;
                    max = max.max(Some(q));
                }
            } else if let Some(node) = Node::from_wire(q).filter(|n| n.base == 0 && n.level > 0) {
                left[node.level as usize] = Some(edge);
            }
            Ok(true)
        },
    )?;
    if count <= Tree::Volume.limit() {
        return stage_merged_flat(volume, edits, pages, scratch, batch, g, hash);
    }
    let tip = Node::for_tip(max.ok_or(GraphError::InvalidGraph)?);
    let prior = if tip.level > index.level {
        None
    } else if tip == index {
        Some(volume.manifest)
    } else {
        left[tip.level as usize]
    };
    let (manifest, _) = IndexEdit {
        volume,
        g,
        edits: dirty,
        insert: true,
        graft: (tip.level > index.level).then_some((index, volume.manifest)),
        removed,
        hash,
    }
    .rewrite(tip, true, prior, pages, scratch, batch)?;
    Ok((manifest.ok_or(GraphError::InvalidGraph)?, Some(tip)))
}

// Merge authenticated old placements into the same Mark arena as the new
// replacements. Promotion never copies existing data or invents new refs.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn stage_flat_map(
    volume: Volume,
    edits: &mut [Option<leaf_wire::Edge>],
    dirty_len: usize,
    removed: &[u64],
    pages: &mut [Sector],
    scratch: &mut Sector,
    batch: &mut Batch<'_, impl ExclusiveMember>,
    g: NonZeroU64,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<(leaf_wire::Edge, Option<Node>), GraphError> {
    let (dirty, retained) = edits.split_at_mut(dirty_len);
    let old = read_payload(
        &volume.manifest,
        scratch,
        &mut |o, b| batch.port.read(o, b),
        hash,
    )?;
    for (row, slot) in row_err(Tree::Volume.rows(old))?.zip(retained) {
        let q = leaf_wire::u64_at(row, 0);
        if removed.binary_search(&q).is_err()
            && !dirty.iter().flatten().any(|e| e.frame.key.ordinal == q)
        {
            *slot = Some(data_edge(volume, volume.manifest, row)?);
        }
    }
    stage_merged_flat(volume, edits, pages, scratch, batch, g, hash)
}

#[inline(never)]
fn stage_merged_flat(
    volume: Volume,
    edits: &mut [Option<leaf_wire::Edge>],
    pages: &mut [Sector],
    scratch: &mut Sector,
    batch: &mut Batch<'_, impl ExclusiveMember>,
    g: NonZeroU64,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<(leaf_wire::Edge, Option<Node>), GraphError> {
    let mut count = 0;
    for i in 0..edits.len() {
        if let Some(edge) = edits[i].take() {
            let at = edits[..count].partition_point(|e| {
                e.is_some_and(|e| e.frame.key.ordinal < edge.frame.key.ordinal)
            });
            edits.copy_within(at..count, at + 1);
            edits[at] = Some(edge);
            count += 1;
        }
    }
    let rows = &edits[..count];
    if count > Tree::Volume.limit() {
        let tip = Node::for_tip(
            rows.last()
                .and_then(|e| *e)
                .ok_or(GraphError::InvalidGraph)?
                .frame
                .key
                .ordinal,
        );
        let (manifest, emitted) = IndexEdit {
            volume,
            g,
            edits: rows,
            insert: true,
            graft: None,
            removed: &[],
            hash,
        }
        .rewrite(tip, true, None, pages, scratch, batch)?;
        if emitted != count {
            return Err(GraphError::InvalidGraph);
        }
        return Ok((manifest.ok_or(GraphError::InvalidGraph)?, Some(tip)));
    }
    let page = pages.first_mut().ok_or(GraphError::Workspace)?;
    let header = leaf_wire::HEADER;
    let stride = Tree::Volume.stride();
    let end = header + count * stride;
    page[..header].copy_from_slice(&row_err(Tree::Volume.header(count))?);
    for (out, edge) in page[header..end]
        .chunks_exact_mut(stride)
        .zip(rows.iter().flatten())
    {
        out[..8].copy_from_slice(&edge.frame.key.ordinal.to_le_bytes());
        out[8..].copy_from_slice(&leaf_wire::encode_ref(edge));
    }
    Ok((
        batch.stage(
            volume_wire::key(volume.id, Kind::Metadata, 0, g),
            &page[..end],
            hash,
        )?,
        None,
    ))
}

fn intent_error(e: intent_wire::ReceiptError<GraphError>) -> OpenError {
    match e {
        intent_wire::ReceiptError::Io(e) => e.into(),
        intent_wire::ReceiptError::Readback => OpenError::Unverified,
    }
}

#[cfg(test)]
mod sparse_tests {
    use super::*;

    #[test]
    fn flat_promotion_charges_retained_pages_and_only_dirty_data() {
        let count = Tree::Volume.limit();
        let stride = Tree::Volume.stride();
        let h = leaf_wire::HEADER;
        let mut bytes = [0; wire::MAX_PAYLOAD];
        bytes[..h].copy_from_slice(&Tree::Volume.header(count).unwrap());
        let mut possible = [0; Tree::Volume.limit() + 1];
        for (q, key) in possible.iter_mut().take(count).enumerate() {
            *key = q as u64 * 32;
        }
        for (row, q) in bytes[h..h + count * stride]
            .chunks_exact_mut(stride)
            .zip(&possible[..count])
        {
            row[..8].copy_from_slice(&q.to_le_bytes());
        }
        let rows = Tree::Volume.rows(&bytes[..h + count * stride]).unwrap();
        let mut plan = Plan {
            chunks: [0; MAX_DIRTY],
            len: 1,
        };
        assert_eq!(plan.flat_frames(rows.clone()), Ok(4)); // only an overwrite
        plan.chunks[1] = 2048;
        plan.len = 2;
        possible[count] = 2048;
        let top = Node::for_tip(2048);
        let paths =
            volume_wire::indexed_path_frames(top, &possible).unwrap() - possible.len() as u64 - 3;
        let charged = plan.flat_frames(rows).unwrap();
        assert_eq!(charged, 2 + paths + 3);
        let end = LABEL_AREA_BYTES + charged * BLOCK;
        assert_eq!(
            reserve(charged, LABEL_AREA_BYTES, end, 100, 400),
            Err(OpenError::NoSpace)
        );
    }

    #[test]
    fn charges_new_child_paths_before_admitting_a_receipt() {
        let top = Node::for_tip(2048);
        let pending = [31 * CHUNK, 32 * CHUNK, 1024 * CHUNK];
        let plan = Plan::touched(pending.into_iter()).unwrap();
        assert_eq!(&plan.chunks[..plan.len], &[31, 32, 33, 1024, 1025]);
        let frames = 5 + 3 + 2 + 3; // data, leaves, intermediate pages, roots
        let frontier = LABEL_AREA_BYTES;
        let end = frontier + frames as u64 * BLOCK;
        assert_eq!(
            plan.frames(top, frontier, end, 100, 200 + frames),
            Ok(frames)
        );
        assert_eq!(
            plan.frames(top, frontier, end - BLOCK, 100, 200 + frames),
            Err(OpenError::NoSpace)
        );
        assert_eq!(
            plan.frames(top, frontier, end, 100, 199 + frames),
            Err(OpenError::NoSpace)
        );
        // A dirty path through base zero already charges the old root.
        assert_eq!(
            plan.frames(Node::for_tip(0), frontier, end, 100, 200 + frames),
            Ok(frames)
        );
    }

    #[test]
    fn charges_each_clean_left_spine_page_before_growth() {
        let q = 32768;
        let index = Node::for_tip(0);
        let plan = Plan::touched(core::iter::once(q * CHUNK)).unwrap();
        let tip = Node::for_tip(q);
        let dirty = &plan.chunks[..plan.len];
        assert_eq!(dirty, &[q, q + 1]);
        let frames = volume_wire::indexed_path_frames(tip, dirty).unwrap() as usize + 2;
        let end = LABEL_AREA_BYTES + frames as u64 * BLOCK;
        assert_eq!(
            plan.frames(index, LABEL_AREA_BYTES, end, 100, 200 + frames),
            Ok(frames)
        );
        assert_eq!(
            plan.frames(index, LABEL_AREA_BYTES, end - BLOCK, 100, 200 + frames),
            Err(OpenError::NoSpace)
        );
        assert_eq!(
            plan.frames(index, LABEL_AREA_BYTES, end, 100, 199 + frames),
            Err(OpenError::NoSpace)
        );
    }
}
