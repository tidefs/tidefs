// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Ordered native overwrites of an admitted indexed replayable volume.
use super::super::intent_wire::{self, Image, LIMIT};
use super::*;

const MAX_DIRTY: usize = LIMIT * 2;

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
    fn frames(&self, index: Node, frontier: u64, end: u64) -> Result<usize, OpenError> {
        let frames = volume_wire::overwrite_frames(index, &self.chunks[..self.len])
            .ok_or(GraphError::InvalidGraph)?;
        if frames > redo_layout::MAX_ROWS as u64
            || member_label::append_suffix_len(frontier, end)
                .filter(|n| *n / BLOCK >= frames)
                .is_none()
        {
            return Err(OpenError::NoSpace);
        }
        Ok(frames as usize)
    }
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
        let index = self
            .index
            .filter(|_| self.replayable)
            .ok_or(GraphError::UnsupportedProfile)?;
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
                self.checkpoint(&mut work, candidate, &mut log, index, &hash)?;
                continue;
            }
            let plan = Plan::touched(
                self.log.offsets[..self.log.len]
                    .iter()
                    .copied()
                    .chain(core::iter::once(at)),
            )?;
            match plan.frames(index, self.frontier, end) {
                Err(OpenError::NoSpace) if self.log.len != 0 => {
                    self.checkpoint(&mut work, candidate, &mut log, index, &hash)?;
                    continue;
                }
                result => {
                    result?;
                }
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
            super::super::read_volume(
                self.volume,
                start,
                bytes,
                &mut work.graph.sectors[0],
                |off, dst| self.port.read(off, dst),
                hash,
            )?;
            if bytes.iter().all(|&b| b == 0) {
                return Err(OpenError::ShapeChange);
            }
            self.log.overlay(start, bytes, writes);
            overlay(start, bytes, at, data);
            if bytes.iter().all(|&b| b == 0) {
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
        let index = self
            .index
            .filter(|_| self.replayable)
            .ok_or(GraphError::UnsupportedProfile)?;
        if self.log.len == 0 {
            return self.flush().map_err(Into::into);
        }
        self.checkpoint(&mut work, candidate, &mut log, index, &hash)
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
        index: Node,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), OpenError> {
        self.fenced = true;
        let base = self.base();
        let g = base.generation.checked_add(1).ok_or(OpenError::Clock)?;
        let end = self.bytes - LABEL_AREA_BYTES;
        let (manifest, parent, alloc, frontier, frames) =
            self.stage_checkpoint(work, log, index, g, end, hash)?;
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
        )
    }

    #[allow(clippy::type_complexity)]
    #[inline(never)]
    fn stage_checkpoint(
        &mut self,
        work: &mut Scratch<'_>,
        log: &mut ReplayScratch<'_>,
        index: Node,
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
        ),
        OpenError,
    > {
        let base = self.base();
        let plan = Plan::touched(self.log.offsets[..self.log.len].iter().copied())?;
        let frames = plan.frames(index, self.frontier, end)?;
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
        let reserved = self.frontier + frames as u64 * BLOCK;
        let mut batch = Batch {
            port: &mut self.port,
            next: self.frontier,
            end: reserved,
            image,
            readback,
            redo: Some(RedoBatch {
                start: self.frontier,
                frames: &mut log.package[1..=frames],
            }),
        };
        let edits = work
            .graph
            .marks
            .get_mut(..plan.len)
            .ok_or(GraphError::Workspace)?;
        for (&q, entry) in plan.chunks[..plan.len].iter().zip(edits.iter_mut()) {
            let start = q * CHUNK;
            let len =
                volume_wire::chunk_len(self.volume.capacity, q).ok_or(GraphError::InvalidGraph)?;
            let bytes = &mut work.map[0][..len];
            super::super::read_volume(
                self.volume,
                start,
                bytes,
                scratch,
                |off, dst| batch.port.read(off, dst),
                hash,
            )?;
            if bytes.iter().all(|&b| b == 0) {
                return Err(OpenError::ShapeChange);
            }
            self.log.overlay(start, bytes, log.writes);
            if bytes.iter().all(|&b| b == 0) {
                return Err(OpenError::ShapeChange);
            }
            *entry = Some(batch.stage(
                volume_wire::key(self.volume.id, Kind::Data, q, g),
                bytes,
                hash,
            )?);
        }
        let (manifest, replaced) = IndexEdit {
            volume: self.volume,
            g,
            edits,
            hash,
        }
        .rewrite(index, self.volume.manifest, work.map, scratch, &mut batch)?;
        if replaced != plan.len {
            return Err(GraphError::InvalidGraph.into());
        }
        let (parent, alloc, frontier) = stage_roots(
            &mut batch,
            work.map,
            scratch,
            (self.volume.id, self.volume.catalog),
            manifest,
            self.request.identity,
            g,
            end,
            true,
            hash,
        )?;
        Ok((manifest, parent, alloc, frontier, frames))
    }
}

fn intent_error(e: intent_wire::ReceiptError<GraphError>) -> OpenError {
    match e {
        intent_wire::ReceiptError::Io(e) => e.into(),
        intent_wire::ReceiptError::Readback => OpenError::Unverified,
    }
}
