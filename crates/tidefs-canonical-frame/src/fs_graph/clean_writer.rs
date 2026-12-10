// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Restricted writable takeover on the same retained graph as native reads.
//! No repair, reuse, or dirty-suffix recovery occurs here. Native replayable
//! publication starts only from a clean volume under exclusive custody.
use super::{
    inspect_member, member_label, root_wire, GraphError, Inspection, Node, Record, Request, Sector,
    Tree, View, Volume, Workspace, BLOCK, CHUNK, LABEL_AREA_BYTES, RADIX, VOLUME_SECTORS,
};

use super::{redo_layout, redo_wire};
#[path = "replay_writer.rs"]
mod replay_writer;
use super::{data_edge, leaf_wire, read_payload, row_err, volume_wire, wire};
use core::num::NonZeroU64;
pub use replay_writer::ReplayScratch;
use replay_writer::{seal, IntentLog};
use wire::{FrameKey, Kind};

#[path = "namespace_writer.rs"]
mod namespace_writer;
pub use namespace_writer::{
    DensePayload, DirectoryEdit, DirectoryEffect, NamespaceWriter, Rename, WriteAt,
};

// A first bounded native writer can carry the full map in one leaf. Every
// aligned 4 KiB request changes at most two 4032-byte logical chunks: starts
// advance in 64-byte steps within a chunk, so at least 64 bytes remain.
const NATIVE_MEMBER_LIMIT: u64 = 64 * 1024 * 1024;
// Flat map worst case: two data chunks and three metadata frames.
const FLAT_FRAMES: u64 = 5;

/// The port owns exclusive synchronous custody of one fixed-length member
/// (including its inactive slots) until dropped. It must not be clonable to
/// an independent writer. Single and contiguous I/O transfer complete sectors.
/// `sync` covers all previously accepted writes, not just the last range.
pub trait ExclusiveMember {
    fn held(&self) -> bool;
    fn read(&mut self, offset: u64, out: &mut Sector) -> Result<(), GraphError>;
    fn put(&mut self, offset: u64, image: &Sector) -> Result<(), GraphError>;
    fn sync(&mut self) -> Result<(), GraphError>;
    fn read_run(&mut self, offset: u64, out: &mut [u8]) -> Result<(), GraphError> {
        let (sectors, tail) = out.as_chunks_mut::<{ wire::FRAME_BYTES }>();
        if !tail.is_empty() {
            return Err(GraphError::InvalidGraph);
        }
        for (i, dst) in sectors.iter_mut().enumerate() {
            self.read(offset + i as u64 * BLOCK, dst)?;
        }
        Ok(())
    }
    fn put_run(&mut self, offset: u64, bytes: &[u8]) -> Result<(), GraphError> {
        let (sectors, tail) = bytes.as_chunks::<{ wire::FRAME_BYTES }>();
        if !tail.is_empty() {
            return Err(GraphError::InvalidGraph);
        }
        for (i, src) in sectors.iter().enumerate() {
            self.put(offset + i as u64 * BLOCK, src)?;
        }
        Ok(())
    }
}

pub struct Scratch<'a> {
    pub graph: Workspace<'a>,
    pub map: &'a mut [Sector; VOLUME_SECTORS],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenError {
    NotExclusive,
    NotClean,
    ShapeChange,
    NameMissing,
    NameExists,
    NoSpace,
    Clock,
    Graph(GraphError),
    Unconfirmed { offset: u64, backup: bool },
    Unverified,
}

impl From<GraphError> for OpenError {
    fn from(value: GraphError) -> Self {
        Self::Graph(value)
    }
}

/// Private ownership of the exact admitted catalog and freshly confirmed root.
/// A Linux adapter can store this in its sleepable queue context. This object
/// cannot outlive or be detached from the lower port acquired at admission.
pub struct CleanWriter<P> {
    port: P,
    volume: Volume,
    index: Option<Node>,
    tip: Record,
    frontier: u64,
    tip_marks: usize,
    bytes: u64,
    request: Request,
    fenced: bool,
    replayable: bool,
    log: IntentLog,
}

fn inspect(
    member_bytes: u64,
    req: Request,
    p: &mut impl ExclusiveMember,
    work: &mut Scratch<'_>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<Inspection, GraphError> {
    work.graph.marks.fill(None);
    inspect_member(
        member_bytes,
        req,
        Workspace {
            sectors: work.graph.sectors,
            marks: work.graph.marks,
        },
        work.map,
        true,
        |off, out| p.read(off, out),
        hash,
    )
}

struct Admission {
    volume: Volume,
    index: Option<Node>,
    previous: Record,
    tip_marks: usize,
    frontier: u64,
    epoch: core::num::NonZeroU64,
    replayable: bool,
}

// Keep the initial inspection and suffix walk out of the frame that waits
// for the descriptor barriers and independently inspects the result.
#[inline(never)]
fn prepare_admission(
    port: &mut impl ExclusiveMember,
    member_bytes: u64,
    req: Request,
    work: &mut Scratch<'_>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<Admission, OpenError> {
    let held = port.held();
    if !held {
        return Err(OpenError::NotExclusive);
    }
    if member_bytes > NATIVE_MEMBER_LIMIT || !member_label::valid_capacity(member_bytes) {
        return Err(GraphError::UnsupportedProfile.into());
    }
    port.sync()?;
    let before = inspect(member_bytes, req, port, work, hash)?;
    let View::Volume(volume) = before.view else {
        return Err(GraphError::MissingFilesystem.into());
    };
    let manifest = read_payload(
        &volume.manifest,
        &mut work.map[0],
        &mut |o, b| port.read(o, b),
        hash,
    )?;
    let index = super::top(manifest)?;
    if index.is_none()
        && !before.replayable
        && volume.capacity() > Tree::Volume.limit() as u64 * CHUNK
    {
        return Err(GraphError::UnsupportedProfile.into());
    }
    let epoch = before
        .tip
        .descriptor
        .generation
        .checked_add(1)
        .ok_or(OpenError::Clock)?;
    epoch.checked_add(1).ok_or(OpenError::Clock)?;
    let end = member_bytes - LABEL_AREA_BYTES;
    // Indexed admission leaves room for at least one changed chunk and
    // its full path; each request must reserve its actual footprint.
    let minimum = index.map_or(FLAT_FRAMES, |top| 4 + u64::from(top.level));
    let room = member_label::append_suffix_len(before.frontier, end)
        .is_some_and(|len| len >= minimum * BLOCK);
    if !room {
        return Err(OpenError::NoSpace);
    }
    let mirrored = before.mirrored;
    if !mirrored {
        return Err(OpenError::NotClean);
    }
    let mut zero_suffix = true;
    let [_, _, scratch] = &mut *work.graph.sectors;
    for off in (before.frontier..end).step_by(BLOCK as usize) {
        port.read(off, scratch)?;
        if scratch.iter().any(|b| *b != 0) {
            zero_suffix = false;
            break;
        }
    }
    if !include!("native_clean_takeover.inc") {
        return Err(OpenError::NotClean);
    }
    Ok(Admission {
        volume,
        index,
        previous: before.tip,
        tip_marks: before.tip_marks,
        frontier: before.frontier,
        epoch,
        replayable: before.replayable,
    })
}

// The independent post-publication walk can reuse the same heap scratch.
// Do not reserve its decoded graph temporaries while a barrier is in flight.
#[inline(never)]
fn verify_admission(
    port: &mut impl ExclusiveMember,
    member_bytes: u64,
    req: Request,
    work: &mut Scratch<'_>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
    admitted: &Admission,
    expected: &Record,
) -> Result<(), OpenError> {
    let after = inspect(member_bytes, req, port, work, hash).map_err(|_| OpenError::Unverified)?;
    let View::Volume(reopened) = after.view else {
        return Err(OpenError::Unverified);
    };
    if after.replayable != admitted.replayable
        || !after.mirrored
        || after.tip != *expected
        || after.preceding != Some(admitted.previous)
        || after.frontier != admitted.frontier
        || reopened != admitted.volume
    {
        return Err(OpenError::Unverified);
    }
    Ok(())
}

impl<P: ExclusiveMember> CleanWriter<P> {
    /// Synchronize and verify the whole retained graph independently of the
    /// expected digest. Refuse nonempty abandoned space instead of overwriting
    /// it. Verify the old and new pairs again before returning ownership.
    #[inline(never)] // Separate admission from adapter and graph stack frames.
    pub fn acquire(
        mut port: P,
        member_bytes: u64,
        req: Request,
        mut work: Scratch<'_>,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<Self, OpenError> {
        let admitted = prepare_admission(&mut port, member_bytes, req, &mut work, &hash)?;
        let epoch = admitted.epoch;
        let end = member_bytes - LABEL_AREA_BYTES;
        let [image, readback, _] = &mut *work.graph.sectors;
        let descriptor = root_wire::Descriptor {
            generation: epoch,
            parent: admitted.previous.digest,
            refs: admitted.previous.descriptor.refs,
        };
        root_wire::encode_into(req.identity, descriptor, image, &hash);
        let digest = image[root_wire::CHECKSUM..].try_into().unwrap();
        let primary = root_wire::slot_offset(epoch.get());
        if admitted.replayable {
            redo_wire::bind(image, core::iter::empty(), &hash);
            seal(&mut port, epoch, end, image, readback)?;
        } else {
            confirm(&mut port, end, primary, image, readback)?;
        }
        let request = Request {
            root_digest: digest,
            ..req
        };
        let tip = Record { descriptor, digest };
        verify_admission(
            &mut port,
            member_bytes,
            request,
            &mut work,
            &hash,
            &admitted,
            &tip,
        )?;
        Ok(Self {
            port,
            volume: admitted.volume,
            index: admitted.index,
            tip,
            frontier: admitted.frontier,
            tip_marks: admitted.tip_marks,
            bytes: member_bytes,
            request,
            fenced: false,
            replayable: admitted.replayable,
            log: IntentLog::new(),
        })
    }

    pub fn replayable(&self) -> bool {
        self.replayable
    }

    pub fn capacity(&self) -> u64 {
        self.volume.capacity()
    }
    pub fn digest(&self) -> [u8; 32] {
        self.tip.digest
    }
    pub fn frontier(&self) -> u64 {
        self.frontier
    }

    /// Reauthenticate the bound view on every read rather than caching bytes
    /// from a different owner. Stage output until the request can succeed.
    pub fn read(
        &mut self,
        offset: u64,
        out: &mut [u8],
        scratch: &mut Sector,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), GraphError> {
        if self.fenced || !self.port.held() || self.log.len != 0 {
            return Err(GraphError::Io);
        }
        super::read_volume(
            self.volume,
            offset,
            out,
            scratch,
            |off, dst| self.port.read(off, dst),
            hash,
        )
    }
}

fn confirm(
    port: &mut impl ExclusiveMember,
    end: u64,
    primary: u64,
    image: &Sector,
    readback: &mut Sector,
) -> Result<(), OpenError> {
    root_wire::confirm_pair(end + primary, primary, |offset, backup| {
        let mut verify = || -> Result<(), GraphError> {
            port.put(offset, image)?;
            port.sync()?;
            port.read(offset, readback)?;
            if image != readback {
                return Err(GraphError::Descriptor);
            }
            Ok(())
        };
        verify().map_err(|_| OpenError::Unconfirmed { offset, backup })
    })
}

struct Batch<'a, P> {
    port: &'a mut P,
    next: u64,
    end: u64,
    image: &'a mut Sector,
    readback: &'a mut Sector,
    redo: Option<RedoBatch<'a>>,
}
struct RedoBatch<'a> {
    start: u64,
    frames: &'a mut [Sector],
}
impl<P: ExclusiveMember> Batch<'_, P> {
    fn stage(
        &mut self,
        key: FrameKey,
        data: &[u8],
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<leaf_wire::Edge, GraphError> {
        let offset = self.next;
        self.next = offset
            .checked_add(BLOCK)
            .filter(|n| *n <= self.end)
            .ok_or(GraphError::InvalidGraph)?;
        let frame = wire::encode_with_hash(key, data, self.image, hash)
            .map_err(|_| GraphError::InvalidFrame)?;
        self.port.put(offset, self.image)?;
        self.port.read(offset, self.readback)?;
        if self.image != self.readback {
            return Err(GraphError::InvalidFrame);
        }
        let allocation_generation = if let Some(redo) = &mut self.redo {
            let index = ((offset - redo.start) / BLOCK) as usize;
            redo.frames
                .get_mut(index)
                .ok_or(GraphError::InvalidGraph)?
                .copy_from_slice(self.image);
            NonZeroU64::new(key.version).ok_or(GraphError::InvalidGraph)?
        } else {
            NonZeroU64::MIN
        };
        Ok(leaf_wire::Edge {
            offset,
            allocation_generation,
            frame,
        })
    }
}

fn reference(edge: leaf_wire::Edge, version: NonZeroU64) -> root_wire::Reference {
    root_wire::Reference {
        offset: edge.offset,
        allocation_generation: edge.allocation_generation,
        version,
        payload_len: edge.frame.payload_len,
        digest: edge.frame.digest,
    }
}

impl<P: ExclusiveMember> CleanWriter<P> {
    /// A flush acknowledges only a live writer. A failed barrier fences all
    /// subsequent service until this ownership is discarded and recovered.
    pub fn flush(&mut self) -> Result<(), GraphError> {
        if self.fenced || !self.port.held() {
            return Err(GraphError::Io);
        }
        self.port.sync().inspect_err(|_| self.fenced = true)
    }

    /// Publish one aligned logical sector as an atomic append-only edit.
    /// All successful writes are stable, including FUA. No request may reuse
    /// a reservation after an uncertain I/O or partially confirmed root.
    #[inline(never)] // A queue adapter may have unrelated read temporaries.
    pub fn write_sector(
        &mut self,
        offset: u64,
        data: &Sector,
        work: Scratch<'_>,
        candidate: &mut Sector,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), OpenError> {
        if self.fenced || !self.port.held() {
            return Err(OpenError::NotExclusive);
        }
        if self.replayable {
            return Err(GraphError::UnsupportedProfile.into());
        }
        if offset % BLOCK != 0
            || offset
                .checked_add(BLOCK)
                .is_none_or(|n| n > self.volume.capacity)
        {
            return Err(GraphError::InvalidGraph.into());
        }
        let end = self.bytes - LABEL_AREA_BYTES;
        let available =
            member_label::append_suffix_len(self.frontier, end).ok_or(GraphError::InvalidGraph)?;
        if self.index.is_none() && available < FLAT_FRAMES * BLOCK {
            return Err(OpenError::NoSpace);
        }
        let g = self
            .tip
            .descriptor
            .generation
            .checked_add(1)
            .ok_or(OpenError::Clock)?;
        // Pre-fence before any write, even to unreachable frames. All early
        // errors from here until fresh verification retain that fence.
        self.fenced = true;
        let [image, readback, scratch] = &mut *work.graph.sectors;
        let volume = self.volume;
        let mut batch = Batch {
            port: &mut self.port,
            next: self.frontier,
            end,
            image,
            readback,
            redo: None,
        };
        let manifest = if let Some(index) = self.index {
            let patches =
                match prepare_indexed(volume, offset, data, work.map, scratch, &mut batch, &hash) {
                    Ok(patches) => patches,
                    Err(OpenError::ShapeChange) => {
                        // No frames were placed; this refusal leaves a usable writer.
                        self.fenced = false;
                        return Err(OpenError::ShapeChange);
                    }
                    Err(e) => return Err(e),
                };
            if patches.iter().all(Option::is_none) {
                self.fenced = false;
                return Ok(());
            }
            let mut ordinals = [0; 2];
            let mut count = 0;
            for &(q, _) in patches.iter().flatten() {
                ordinals[count] = q;
                count += 1;
            }
            let frames = volume_wire::indexed_path_frames(index, &ordinals[..count])
                .ok_or(GraphError::InvalidGraph)?;
            if available / BLOCK < frames {
                // The input was authenticated and no frames were placed.
                self.fenced = false;
                return Err(OpenError::NoSpace);
            }
            batch.end = self.frontier + frames * BLOCK;
            let mut edits = [None; 2];
            for (i, patch) in patches.into_iter().enumerate() {
                if let Some((ordinal, len)) = patch {
                    edits[i] = Some(batch.stage(
                        volume_wire::key(volume.id, Kind::Data, ordinal, g),
                        &work.map[i][..len],
                        &hash,
                    )?);
                }
            }
            let (manifest, replaced) = IndexEdit {
                volume,
                g,
                edits: &edits,
                insert: false,
                graft: None,
                removed: &[],
                hash: &hash,
            }
            .rewrite(
                index,
                true,
                Some(volume.manifest),
                work.map,
                scratch,
                &mut batch,
            )?;
            let manifest = manifest.ok_or(GraphError::InvalidGraph)?;
            if replaced != edits.iter().flatten().count() {
                return Err(GraphError::InvalidGraph.into());
            }
            manifest
        } else {
            let [map, _, chunk, ..] = &mut *work.map;
            update_flat(
                volume,
                offset,
                data,
                FlatScratch {
                    map,
                    chunk,
                    scratch,
                },
                &mut batch,
                g,
                &hash,
            )?
        };
        let (parent, alloc, frontier) = stage_roots(
            &mut batch,
            work.map,
            scratch,
            (volume.id, volume.catalog),
            manifest,
            self.request.identity,
            g,
            end,
            self.index.is_some(),
            &hash,
        )?;
        batch.port.sync()?;
        self.commit_graph(
            work, candidate, manifest, parent, alloc, frontier, g, None, &hash,
        )
    }
}

// Finish a private edit without reborrowing its already held port.
#[allow(clippy::too_many_arguments)]
fn stage_roots(
    batch: &mut Batch<'_, impl ExclusiveMember>,
    map: &mut [Sector; VOLUME_SECTORS],
    scratch: &mut Sector,
    (dataset, old_catalog): (wire::DatasetId, leaf_wire::Edge),
    manifest: leaf_wire::Edge,
    id: member_label::MemberIdentity,
    g: NonZeroU64,
    end: u64,
    exact: bool,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<(leaf_wire::Edge, leaf_wire::Edge, u64), GraphError> {
    let [_, catalog, chunk, ..] = &mut *map;
    let old = read_payload(
        &old_catalog,
        scratch,
        &mut |o, b| batch.port.read(o, b),
        &hash,
    )?;
    let count = row_err(Tree::Catalog.rows(old))?.len();
    let h = row_err(Tree::Catalog.header(count))?.len();
    catalog[..old.len()].copy_from_slice(old);
    let row = catalog[h..old.len()]
        .chunks_exact_mut(Tree::Catalog.stride())
        .find(|row| row[8..24] == dataset.0)
        .ok_or(GraphError::InvalidGraph)?;
    row[32..].copy_from_slice(&leaf_wire::encode_ref(&manifest));
    let parent = batch.stage(
        super::PoolTree::Catalog.key(id.pool, g),
        &catalog[..old.len()],
        &hash,
    )?;
    let frontier = batch.next + BLOCK;
    if exact && frontier != batch.end {
        return Err(GraphError::InvalidGraph);
    }
    let free = leaf_wire::append_suffix(
        frontier,
        end,
        (&mut chunk[..leaf_wire::APPEND_SUFFIX_BYTES])
            .try_into()
            .unwrap(),
    )
    .ok_or(GraphError::InvalidGraph)?;
    let alloc = batch.stage(super::PoolTree::Allocator.key(id.pool, g), free, &hash)?;
    Ok((parent, alloc, frontier))
}

impl<P: ExclusiveMember> CleanWriter<P> {
    // Predicted and post-publication graph authority are identical for both
    // formats. The selector and receipt differ, never the canonical digest.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn commit_graph(
        &mut self,
        mut work: Scratch<'_>,
        candidate: &mut Sector,
        manifest: leaf_wire::Edge,
        parent: leaf_wire::Edge,
        alloc: leaf_wire::Edge,
        frontier: u64,
        g: NonZeroU64,
        redo: Option<(&mut [Sector], &mut [Sector])>,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), OpenError> {
        let id = self.request.identity;
        let end = self.bytes - LABEL_AREA_BYTES;
        let descriptor = root_wire::Descriptor {
            generation: g,
            parent: self.tip.digest,
            refs: [
                reference(parent, g),
                reference(alloc, g),
                self.tip.descriptor.refs[2],
            ],
        };
        root_wire::encode_into(id, descriptor, candidate, hash);
        let digest = candidate[root_wire::CHECKSUM..].try_into().unwrap();
        let req = Request {
            root_digest: digest,
            ..self.request
        };
        let primary = if let Some((package, _)) = &redo {
            let start = self.frontier;
            redo_wire::bind(
                candidate,
                package[1..]
                    .iter()
                    .enumerate()
                    .map(|(i, b)| (start + i as u64 * BLOCK, hash(b))),
                hash,
            );
            redo_layout::relative(g)
        } else {
            root_wire::slot_offset(g.get())
        };
        // Authenticate the stable prospective graph before either descriptor
        // write, with only the exact proposed pair supplied by the writer.
        let check = |obs: &Inspection| {
            obs.replayable == self.replayable
                && obs.mirrored
                && obs.tip.descriptor == descriptor
                && obs.preceding == Some(self.tip)
                && obs.frontier == frontier
                && matches!(obs.view, View::Volume(v) if v.catalog == parent && v.manifest == manifest)
        };
        let predicted = inspect_member(
            self.bytes,
            req,
            Workspace {
                sectors: work.graph.sectors,
                marks: work.graph.marks,
            },
            work.map,
            self.replayable,
            |o, out| {
                if o == primary || o == end + primary {
                    out.copy_from_slice(candidate);
                    Ok(())
                } else {
                    self.port.read(o, out)
                }
            },
            hash,
        )?;
        if !check(&predicted) {
            return Err(GraphError::InvalidGraph.into());
        }
        if let Some((package, observed)) = redo {
            package[0].copy_from_slice(candidate);
            seal(
                &mut self.port,
                g,
                end,
                package.as_flattened(),
                observed.as_flattened_mut(),
            )?;
        } else {
            confirm(
                &mut self.port,
                end,
                primary,
                candidate,
                &mut work.graph.sectors[0],
            )?;
        }
        let after = inspect(self.bytes, req, &mut self.port, &mut work, &hash)
            .map_err(|_| OpenError::Unverified)?;
        if !check(&after) {
            return Err(OpenError::Unverified);
        }
        let View::Volume(volume) = after.view else {
            return Err(OpenError::Unverified);
        };
        self.volume = volume;
        self.tip = after.tip;
        self.frontier = frontier;
        self.tip_marks = after.tip_marks;
        self.request = req;
        // The outstanding prefix belongs to the previous immutable base.
        self.log.len = 0;
        self.fenced = false;
        Ok(())
    }
}

struct FlatScratch<'a> {
    map: &'a mut Sector,
    chunk: &'a mut Sector,
    scratch: &'a mut Sector,
}

#[inline(never)]
fn update_flat(
    volume: Volume,
    offset: u64,
    data: &Sector,
    FlatScratch {
        map,
        chunk,
        scratch,
    }: FlatScratch<'_>,
    batch: &mut Batch<'_, impl ExclusiveMember>,
    g: NonZeroU64,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<leaf_wire::Edge, GraphError> {
    let old = read_payload(
        &volume.manifest,
        scratch,
        &mut |o, b| batch.port.read(o, b),
        hash,
    )?;
    let rows = row_err(Tree::Volume.rows(old))?;
    let count = rows.len();
    let h = row_err(Tree::Volume.header(count))?.len();
    let mut used = old.len();
    map[..used].copy_from_slice(old);
    let mut done = 0;
    while done < data.len() {
        let pos = offset + done as u64;
        let ordinal = pos / CHUNK;
        let within = (pos % CHUNK) as usize;
        let len =
            volume_wire::chunk_len(volume.capacity, ordinal).ok_or(GraphError::InvalidGraph)?;
        let n = (data.len() - done).min(len - within);
        let stride = Tree::Volume.stride();
        let mut rows = map[h..used].chunks_exact(stride);
        let skip = rows
            .by_ref()
            .take_while(|row| leaf_wire::u64_at(row, 0) < ordinal)
            .count();
        let i = h + skip * stride;
        let old = map
            .get(i..i + stride)
            .filter(|row| i < used && leaf_wire::u64_at(row, 0) == ordinal);
        let present = old.is_some();
        if let Some(row) = old {
            let prior = data_edge(volume, volume.manifest, row)?;
            chunk[..len].copy_from_slice(read_payload(
                &prior,
                scratch,
                &mut |o, b| batch.port.read(o, b),
                hash,
            )?);
        } else {
            chunk[..len].fill(0);
        }
        if chunk[within..within + n] != data[done..done + n] {
            chunk[within..within + n].copy_from_slice(&data[done..done + n]);
            // An all-zero chunk is an ordinary hole. Do not retain an
            // unreachable placement in the replacement manifest.
            if chunk[..len].iter().all(|&b| b == 0) {
                if present {
                    map.copy_within(i + stride..used, i);
                    used -= stride;
                }
            } else {
                let edge = batch.stage(
                    volume_wire::key(volume.id, Kind::Data, ordinal, g),
                    &chunk[..len],
                    hash,
                )?;
                if !present {
                    if used + stride > wire::MAX_PAYLOAD {
                        return Err(GraphError::InvalidGraph);
                    }
                    map.copy_within(i..used, i + stride);
                    used += stride;
                }
                map[i..i + 8].copy_from_slice(&ordinal.to_le_bytes());
                map[i + 8..i + stride].copy_from_slice(&leaf_wire::encode_ref(&edge));
            }
        }
        done += n;
    }
    map[..h].copy_from_slice(&row_err(
        Tree::Volume.header((used - h) / Tree::Volume.stride()),
    )?);
    batch.stage(
        volume_wire::key(volume.id, Kind::Metadata, 0, g),
        &map[..used],
        hash,
    )
}

// Read and validate both chunks before placing anything. A first indexed
// writer supports overwrites without changing map shape (no newly allocated
// logical chunks or conversion of a data chunk into a hole). The userspace
// writer remains the ordinary path for shape changes.
#[inline(never)]
fn prepare_indexed(
    volume: Volume,
    offset: u64,
    data: &Sector,
    pages: &mut [Sector; VOLUME_SECTORS],
    scratch: &mut Sector,
    batch: &mut Batch<'_, impl ExclusiveMember>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<[Option<(u64, usize)>; 2], OpenError> {
    let mut pending = [None; 2];
    let mut done = 0;
    for (out, chunk) in pending.iter_mut().zip(pages) {
        if done == data.len() {
            break;
        }
        let pos = offset + done as u64;
        let q = pos / CHUNK;
        let within = (pos % CHUNK) as usize;
        let len = volume_wire::chunk_len(volume.capacity, q).ok_or(GraphError::InvalidGraph)?;
        let n = (data.len() - done).min(len - within);
        super::read_volume(
            volume,
            q * CHUNK,
            &mut chunk[..len],
            scratch,
            |o, b| batch.port.read(o, b),
            hash,
        )?;
        if chunk[within..within + n] != data[done..done + n] {
            if chunk[..len].iter().all(|&b| b == 0) {
                return Err(OpenError::ShapeChange);
            }
            chunk[within..within + n].copy_from_slice(&data[done..done + n]);
            if chunk[..len].iter().all(|&b| b == 0) {
                return Err(OpenError::ShapeChange);
            }
            *out = Some((q, len));
        }
        done += n;
    }
    if done != data.len() {
        return Err(GraphError::InvalidGraph.into());
    }
    Ok(pending)
}

struct IndexEdit<'a, H> {
    volume: Volume,
    g: NonZeroU64,
    edits: &'a [Option<leaf_wire::Edge>],
    insert: bool,
    // During growth the old manifest becomes the base-zero child at
    // its original level. Its payload is reused, not its manifest key.
    graft: Option<(Node, leaf_wire::Edge)>,
    removed: &'a [u64],
    hash: &'a H,
}

impl<H: Fn(&[u8]) -> [u8; 32]> IndexEdit<'_, H> {
    // Copy only affected pages, visiting their common ancestors once. Pass a
    // disjoint workspace suffix down each level instead of copying pages or
    // allocating sector arrays on the kernel stack.
    #[inline(never)]
    fn rewrite(
        &self,
        node: Node,
        manifest: bool,
        old: Option<leaf_wire::Edge>,
        pages: &mut [Sector],
        scratch: &mut Sector,
        batch: &mut Batch<'_, impl ExclusiveMember>,
    ) -> Result<(Option<leaf_wire::Edge>, usize), GraphError> {
        let (page, rest) = pages.split_first_mut().ok_or(GraphError::Workspace)?;
        let graft_here = self.graft.filter(|(prior, _)| node == *prior);
        let old = old.or(graft_here.map(|(_, edge)| edge));
        let bytes = if let Some(old) = old {
            Some(read_payload(
                &old,
                scratch,
                &mut |o, b| batch.port.read(o, b),
                self.hash,
            )?)
        } else {
            None
        };
        let tree = if node.level == 0 {
            Tree::Volume
        } else {
            Tree::VolumeIndex
        };
        let mut count = 0;
        let mut len = leaf_wire::HEADER;
        if let Some(bytes) = bytes {
            count = row_err(tree.rows(bytes))?.len();
            len = bytes.len();
            page[..len].copy_from_slice(bytes);
        }
        let header = leaf_wire::HEADER;
        let mut updated = 0;
        let stride = tree.stride();
        let mut kept = header;
        for at in (header..len).step_by(stride) {
            let row = &mut page[at..at + stride];
            let q = leaf_wire::u64_at(row, 0);
            let changed = if node.level == 0 {
                if self.removed.binary_search(&q).is_ok() {
                    Some((None, 1))
                } else {
                    self.edits
                        .iter()
                        .flatten()
                        .find(|p| p.frame.key.ordinal == q)
                        .map(|p| (Some(*p), 1))
                }
            } else {
                let child = node.child(q, None).ok_or(GraphError::InvalidGraph)?;
                if self
                    .edits
                    .iter()
                    .flatten()
                    .any(|p| child.contains(p.frame.key.ordinal))
                    || self.removed.iter().any(|&q| child.contains(q))
                {
                    let prior = row_err(leaf_wire::decode_ref(
                        &row[8..],
                        old.ok_or(GraphError::InvalidGraph)?.frame.key.version,
                        |g| child.page_key(self.volume.id, g),
                        |_, _| false,
                    ))?;
                    Some(self.rewrite(child, false, Some(prior), rest, scratch, batch)?)
                } else {
                    None
                }
            };
            if let Some((edge, changes)) = changed {
                updated += changes;
                let Some(edge) = edge else {
                    count -= 1;
                    continue;
                };
                row[8..].copy_from_slice(&leaf_wire::encode_ref(&edge));
            }
            if kept != at {
                page.copy_within(at..at + stride, kept);
            }
            kept += stride;
        }
        len = kept;
        if self
            .graft
            .is_some_and(|(prior, _)| node.base == 0 && node.level > prior.level)
        {
            // Every level above the old manifest starts with an empty
            // page. Seed its first row before merging new sibling paths.
            if old.is_some() {
                return Err(GraphError::InvalidGraph);
            }
            let left = Node {
                level: node.level - 1,
                base: 0,
            };
            let (edge, changes) = self.rewrite(left, false, None, rest, scratch, batch)?;
            updated += changes;
            if let Some(edge) = edge {
                let stride = tree.stride();
                page[header..header + 8].copy_from_slice(&left.wire().to_le_bytes());
                page[header + 8..header + stride].copy_from_slice(&leaf_wire::encode_ref(&edge));
                count = 1;
                len = header + stride;
            }
        }
        if self.insert {
            let stride = tree.stride();
            let mut last = None;
            for edit in self.edits.iter().flatten() {
                let ordinal = edit.frame.key.ordinal;
                if !node.contains(ordinal) {
                    continue;
                }
                let child = (node.level > 0).then(|| Node::containing(node.level - 1, ordinal));
                let key = child.map_or(ordinal, Node::wire);
                if last == Some(key) {
                    continue;
                }
                last = Some(key);
                let (at, found) = row_position(&page[header..len], stride, key);
                if found {
                    continue;
                }
                if count == RADIX {
                    return Err(GraphError::InvalidGraph);
                }
                let (edge, n) = if let Some(child) = child {
                    self.rewrite(child, false, None, rest, scratch, batch)?
                } else {
                    (Some(*edit), 1)
                };
                let edge = edge.ok_or(GraphError::InvalidGraph)?;
                let at = header + at * stride;
                page.copy_within(at..len, at + stride);
                page[at..at + 8].copy_from_slice(&key.to_le_bytes());
                page[at + 8..at + stride].copy_from_slice(&leaf_wire::encode_ref(&edge));
                count += 1;
                len += stride;
                updated += n;
            }
        }
        if count == 0 {
            return Ok((None, updated));
        }
        if updated == 0
            && !manifest
            && !self
                .graft
                .is_some_and(|(prior, _)| node.base == 0 && node.level >= prior.level)
        {
            return Err(GraphError::InvalidGraph);
        }
        page[..header].copy_from_slice(&row_err(tree.header(count))?);
        let key = if manifest {
            volume_wire::key(self.volume.id, Kind::Metadata, 0, self.g)
        } else {
            node.page_key(self.volume.id, self.g)
        };
        Ok((Some(batch.stage(key, &page[..len], self.hash)?), updated))
    }
}

fn row_position(rows: &[u8], stride: usize, key: u64) -> (usize, bool) {
    let mut lo = 0;
    let mut hi = rows.len() / stride;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match leaf_wire::u64_at(rows, mid * stride).cmp(&key) {
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
            core::cmp::Ordering::Equal => return (mid, true),
        }
    }
    (lo, false)
}
