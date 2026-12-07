// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only admission for append-only members whose entire retained catalog
//! contains only filesystem datasets and no snapshots. Never use as a
//! substitute for recovery of other profiles. The caller must stabilize the
//! backing inode through admission and for the lifetime of the resulting view.
use super::{
    leaf_wire::{self, Edge, Tree},
    member_label::{self, MemberIdentity, Profile, LABEL_AREA_BYTES},
    namespace_wire::{self, Links},
    root_history::{self, RetainedPair, Slot},
    root_wire::{self, Decoded, Descriptor, PoolTree, ROLES},
    wire::{self, DatasetId, FrameRef, FRAME_BYTES, MAX_PAYLOAD},
};
use core::num::NonZeroU64;

type Sector = [u8; FRAME_BYTES];
const BLOCK: u64 = FRAME_BYTES as u64;
const ROWS: usize = Tree::Catalog.limit();
const ROOT_MARKS: usize = 3 + ROWS * (3 + Tree::Names.limit());
pub const MAX_MARKS: usize = 3 * ROOT_MARKS;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphError {
    Io,
    Identity,
    UnsupportedProfile,
    Descriptor,
    StaleRoot,
    MissingFilesystem,
    InvalidFrame,
    InvalidGraph,
    Workspace,
}

#[derive(Clone, Copy)]
pub struct Request {
    pub identity: MemberIdentity,
    pub dataset: DatasetId,
    pub root_digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Record {
    descriptor: Descriptor,
    digest: [u8; 32],
}

#[derive(Clone, Copy)]
struct Filesystem {
    id: DatasetId,
    edge: Edge,
}

/// The two authenticated namespace leaves for the chosen dataset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Namespace {
    pub names: Edge,
    pub inodes: Edge,
}

pub struct Workspace<'a> {
    pub sectors: &'a mut [Sector; 3],
    /// A preallocated mount-local arena: an upper bound is MAX_MARKS entries.
    /// These are transient verified edges, never persisted metadata.
    pub marks: &'a mut [Option<Edge>],
}

fn bounded(offset: u64, end: u64) -> bool {
    offset % BLOCK == 0 && (LABEL_AREA_BYTES..end).contains(&offset)
}

fn root_edge(id: MemberIdentity, record: &Record, i: usize, role: PoolTree) -> Edge {
    let r = record.descriptor.refs[i];
    Edge {
        offset: r.offset,
        allocation_generation: r.allocation_generation,
        frame: FrameRef {
            key: role.key(id.pool, r.version),
            payload_len: r.payload_len,
            digest: r.digest,
        },
    }
}

fn root_frames(id: MemberIdentity, record: &Record) -> [FrameRef; 3] {
    [0, 1, 2].map(|i| root_edge(id, record, i, ROLES[i]).frame)
}

fn descriptor(
    s: &Sector,
    id: MemberIdentity,
    parity: u64,
    end: u64,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<Slot<Record>, GraphError> {
    match root_wire::decode(s, id, parity, hash).map_err(|_| GraphError::Descriptor)? {
        Decoded::Blank => Ok(Slot::Blank),
        Decoded::BadChecksum => Ok(Slot::Damaged),
        Decoded::Present { descriptor, digest } => {
            let [a, b, c] = descriptor.refs;
            if a.offset == b.offset
                || b.offset == c.offset
                || a.offset == c.offset
                || descriptor.refs.iter().any(|r| {
                    !bounded(r.offset, end)
                        || r.allocation_generation != NonZeroU64::MIN
                        || r.version > descriptor.generation
                        || r.payload_len as usize > MAX_PAYLOAD
                })
            {
                return Err(GraphError::Descriptor);
            }
            Ok(Slot::Valid(Record { descriptor, digest }))
        }
    }
}

fn read_payload<'a>(
    p: &Edge,
    buf: &'a mut Sector,
    read: &mut impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<&'a [u8], GraphError> {
    read(p.offset, buf)?;
    wire::verify_with_hash(&p.frame, buf, hash)
        .map(|(bytes, _)| bytes)
        .map_err(|_| GraphError::InvalidFrame)
}

fn row_err<T>(r: Result<T, leaf_wire::LeafError>) -> Result<T, GraphError> {
    r.map_err(|_| GraphError::InvalidGraph)
}

/// Admit the highest unambiguous root and every retained graph before the
/// kernel publishes any names. A matching digest does not select an older root.
pub fn inspect(
    capacity: u64,
    req: Request,
    work: Workspace<'_>,
    mut read: impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: impl Fn(&[u8]) -> [u8; 32],
) -> Result<Namespace, GraphError> {
    if !member_label::valid_capacity(capacity) {
        return Err(GraphError::Identity);
    }
    let end = capacity - LABEL_AREA_BYTES;
    let [a, b, c] = work.sectors;
    read(0, a)?;
    let primary = member_label::check_primary(a, capacity, Some(req.identity), &hash)
        .ok_or(GraphError::Identity)?;
    read(end, a)?;
    let (id, profile) = primary.confirm_backup(a).ok_or(GraphError::Identity)?;
    if profile != Profile::AppendOnly {
        return Err(GraphError::UnsupportedProfile);
    }

    let mut candidates = [None; 4];
    let mut n = 0;
    for parity in 0..2 {
        let off = (1 + parity) * BLOCK;
        read(off, a)?;
        let before = descriptor(a, id, parity, end, &hash)?;
        read(end + off, a)?;
        let after = descriptor(a, id, parity, end, &hash)?;
        match root_history::retain_pair(before, after, |r| r.descriptor.generation)
            .map_err(|_| GraphError::Descriptor)?
        {
            RetainedPair::Unused => (),
            RetainedPair::Single(r) | RetainedPair::Mirror(r) => {
                candidates[n] = Some(r);
                n += 1;
            }
            RetainedPair::Rotation(old, new) => {
                candidates[n] = Some(old);
                candidates[n + 1] = Some(new);
                n += 2;
            }
        }
    }
    let candidates = &mut candidates[..n];
    let generation = |r: &Option<Record>| r.as_ref().unwrap().descriptor.generation;
    candidates.sort_unstable_by_key(generation);
    let tip = root_history::select_chain(candidates, 0, generation, |a, b| {
        let (a, b) = (a.as_ref().unwrap(), b.as_ref().unwrap());
        root_history::linked(
            a.descriptor.generation,
            b.descriptor.generation,
            &a.digest,
            &b.descriptor.parent,
            || {
                root_history::trees_follow(
                    root_frames(id, a),
                    root_frames(id, b),
                    b.descriptor.generation,
                )
            },
        )
    })
    .map_err(|_| GraphError::Descriptor)?
    .as_ref()
    .unwrap();

    let mut selected = None;
    let mut previous_catalog = [None; ROWS];
    let mut previous_frontier = LABEL_AREA_BYTES;
    // Ranges of the preceding root and all earlier roots in the arena. Never
    // index by on-disk generation or offset. Each range is ordered by offset.
    let mut spans = [(0, 0); 3];
    let mut used = 0;
    for (i, record) in candidates.iter().flatten().enumerate() {
        let alloc = root_edge(id, record, 1, PoolTree::Allocator);
        let mut rows = row_err(Tree::Free.rows(read_payload(&alloc, a, &mut read, &hash)?))?;
        let frontier = if let Some(row) = rows.next() {
            let start = leaf_wire::u64_at(row, 0);
            if rows.next().is_some()
                || !bounded(start, end)
                || leaf_wire::u64_at(row, 8) != end - start
            {
                return Err(GraphError::InvalidGraph);
            }
            start
        } else {
            end
        };
        if frontier < previous_frontier {
            return Err(GraphError::InvalidGraph);
        }
        let life = root_edge(id, record, 2, PoolTree::Lifecycle);
        let life = read_payload(&life, a, &mut read, &hash)?;
        if life.get(10..12) == Some(&(Tree::VolumeSnapshots as u16).to_le_bytes()) {
            return Err(GraphError::UnsupportedProfile);
        }
        if row_err(Tree::Lifecycle.rows(life))?.next().is_some() {
            return Err(GraphError::UnsupportedProfile);
        }
        let catalog = root_edge(id, record, 0, PoolTree::Catalog);
        let bytes = read_payload(&catalog, a, &mut read, &hash)?;
        let start = used;
        let mut mark = |p: Edge| {
            if !bounded(p.offset, frontier) || p.allocation_generation != NonZeroU64::MIN {
                return Err(GraphError::InvalidGraph);
            }
            *work.marks.get_mut(used).ok_or(GraphError::Workspace)? = Some(p);
            used += 1;
            Ok(())
        };
        for (i, role) in ROLES.into_iter().enumerate() {
            mark(root_edge(id, record, i, role))?;
        }
        let mut catalog_ids = [None; ROWS];
        let mut n = 0;
        selected = None;
        for row in row_err(Tree::Catalog.rows(bytes))? {
            let ds = DatasetId(row[8..24].try_into().unwrap());
            if ds.0 == id.pool || (n > 0 && catalog_ids[n - 1] >= Some(ds)) {
                return Err(GraphError::InvalidGraph);
            }
            catalog_ids[n] = Some(ds);
            n += 1;
            if leaf_wire::u64_at(row, 0) != 1 || leaf_wire::u64_at(row, 24) != 0 {
                return Err(GraphError::UnsupportedProfile);
            }
            let edge = row_err(leaf_wire::decode_ref(
                &row[32..],
                catalog.frame.key.version,
                |v| namespace_wire::meta_key(ds, Tree::FsRoot, v),
                |_, _| false,
            ))?;
            let ns = inspect_fs(
                Filesystem { id: ds, edge },
                [b, c],
                &mut read,
                &hash,
                &mut mark,
            )?;
            if req.dataset == ds {
                selected = Some(ns);
            }
        }
        if previous_catalog
            .iter()
            .flatten()
            .any(|ds| catalog_ids[..n].binary_search(&Some(*ds)).is_err())
        {
            return Err(GraphError::InvalidGraph);
        }
        previous_catalog = catalog_ids;

        let (prior, current) = work.marks[..used].split_at_mut(start);
        let current = &mut *current;
        current.sort_unstable_by_key(|e| e.unwrap().offset);
        if current
            .windows(2)
            .any(|p| p[0].unwrap().offset == p[1].unwrap().offset)
        {
            return Err(GraphError::InvalidGraph);
        }
        for &p in current.iter() {
            let p = p.unwrap();
            let mut in_previous = false;
            for (j, &(start, end)) in spans[..i].iter().enumerate() {
                let earlier = &prior[start..end];
                if let Ok(k) = earlier.binary_search_by_key(&p.offset, |e| e.unwrap().offset) {
                    if earlier[k] != Some(p) {
                        return Err(GraphError::InvalidGraph);
                    }
                    in_previous |= j + 1 == i;
                }
            }
            if !in_previous && p.offset < previous_frontier {
                return Err(GraphError::InvalidGraph);
            }
        }
        spans[i] = (start, used);
        previous_frontier = frontier;
    }
    // Immutable identity must agree even at different physical placements.
    let all = &mut work.marks[..used];
    all.sort_unstable_by_key(|e| e.unwrap().frame.key);
    if all.windows(2).any(|p| {
        let (l, r) = (p[0].unwrap().frame, p[1].unwrap().frame);
        l.key == r.key && l != r
    }) {
        return Err(GraphError::InvalidGraph);
    }
    if tip.digest != req.root_digest {
        return Err(GraphError::StaleRoot);
    }
    selected.ok_or(GraphError::MissingFilesystem)
}

fn inspect_fs(
    fs: Filesystem,
    [b, c]: [&mut Sector; 2],
    read: &mut impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
    mark: &mut impl FnMut(Edge) -> Result<(), GraphError>,
) -> Result<Namespace, GraphError> {
    mark(fs.edge)?;
    let manifest = read_payload(&fs.edge, b, read, hash)?;
    let [names, inodes] =
        namespace_wire::filesystem_leaves(fs.id, fs.edge.frame.key.version, manifest)
            .map_err(|_| GraphError::InvalidGraph)?;
    mark(names)?;
    mark(inodes)?;
    let mut links = Links::default();
    let mut prev = None;
    for row in row_err(Tree::Names.rows(read_payload(&names, b, read, hash)?))? {
        let (name, ino) = namespace_wire::name_row(row, names.frame.key.version)
            .map_err(|_| GraphError::InvalidGraph)?;
        if prev.is_some_and(|p| p >= name) {
            return Err(GraphError::InvalidGraph);
        }
        prev = Some(name);
        links.record(ino).map_err(|_| GraphError::InvalidGraph)?;
    }
    let mut prev = None;
    for row in row_err(Tree::Inodes.rows(read_payload(&inodes, c, read, hash)?))? {
        let (ino, data) = namespace_wire::inode_row(row, fs.id, inodes.frame.key.version, prev)
            .map_err(|_| GraphError::InvalidGraph)?;
        links.consume(ino).map_err(|_| GraphError::InvalidGraph)?;
        mark(data)?;
        read_payload(&data, b, read, hash)?;
        prev = Some(ino);
    }
    links.finish().map_err(|_| GraphError::InvalidGraph)?;
    Ok(Namespace { names, inodes })
}
