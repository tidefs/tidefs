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
        if !self.chunks[..self.len]
            .last()
            .is_some_and(|&q| index.contains(q))
        {
            return Err(OpenError::ShapeChange);
        }
        let frames = volume_wire::indexed_path_frames(index, &self.chunks[..self.len])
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

    pub fn read_replayable(
        &mut self,
        offset: u64,
        out: &mut Sector,
        scratch: &mut Sector,
        log: &ReplayScratch<'_>,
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
            hash,
        )?;
        self.log.overlay(offset, out, log.writes);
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
            // Validate every newly touched chunk in the ordered overlay.
            // Other previously granted chunks have not changed.
            self.fenced = true;
            if let Err(e) = self.validate_shape(at, data, &mut work, log.writes, &hash) {
                if e == OpenError::ShapeChange {
                    self.fenced = false;
                }
                return Err(e);
            }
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
    fn validate_shape(
        &mut self,
        at: u64,
        data: &Sector,
        work: &mut Scratch<'_>,
        writes: &[Sector; LIMIT],
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), OpenError> {
        for q in at / CHUNK..=(at + BLOCK - 1) / CHUNK {
            let start = q * CHUNK;
            let len =
                volume_wire::chunk_len(self.volume.capacity, q).ok_or(GraphError::InvalidGraph)?;
            let bytes = &mut work.map[0][..len];
            let present = super::super::read_volume_chunk(
                self.volume,
                q,
                bytes,
                &mut work.graph.sectors[0],
                |off, dst| self.port.read(off, dst),
                hash,
            )?;
            self.log.overlay(start, bytes, writes);
            overlay(start, bytes, at, data);
            // Userspace canonicalizes an all-zero ordinary write to a hole.
            // Refuse erasing a mapped chunk before writing the receipt until
            // removal and radix demotion can be reserved by this path too.
            if present && bytes.iter().all(|&b| b == 0) {
                return Err(OpenError::ShapeChange);
            }
        }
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
            return self.flush().map_err(Into::into);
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
        let base = self.base();
        let plan = Plan::touched(self.log.offsets[..self.log.len].iter().copied())?;
        let upper = self.reserve_plan(&plan, end, work, hash)?;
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
        let edits_len = if self.index.is_none() {
            plan.len + Tree::Volume.limit()
        } else {
            plan.len
        };
        let edits = work
            .graph
            .marks
            .get_mut(..edits_len)
            .ok_or(GraphError::Workspace)?;
        edits.fill(None);
        let mut staged = 0;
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
                    return Err(OpenError::ShapeChange);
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
        let (manifest, next_index) = match (self.index, staged) {
            (index, 0) => (self.volume.manifest, index),
            (Some(index), _) => {
                let (manifest, replaced) = IndexEdit {
                    volume: self.volume,
                    g,
                    edits,
                    insert: true,
                    hash,
                }
                .rewrite(
                    index,
                    true,
                    Some(self.volume.manifest),
                    work.map,
                    scratch,
                    &mut batch,
                )?;
                if replaced != staged {
                    return Err(GraphError::InvalidGraph.into());
                }
                (manifest, Some(index))
            }
            (None, _) => stage_flat_map(
                self.volume,
                edits,
                plan.len,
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

// Merge authenticated old placements into the same Mark arena as the new
// replacements. Promotion never copies existing data or invents new refs.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn stage_flat_map(
    volume: Volume,
    edits: &mut [Option<leaf_wire::Edge>],
    dirty_len: usize,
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
        if !dirty.iter().flatten().any(|e| e.frame.key.ordinal == q) {
            *slot = Some(data_edge(volume, volume.manifest, row)?);
        }
    }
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
            hash,
        }
        .rewrite(tip, true, None, pages, scratch, batch)?;
        if emitted != count {
            return Err(GraphError::InvalidGraph);
        }
        return Ok((manifest, Some(tip)));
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
        assert_eq!(
            plan.frames(Node::for_tip(0), frontier, end, 100, 200 + frames),
            Err(OpenError::ShapeChange)
        );
    }
}
