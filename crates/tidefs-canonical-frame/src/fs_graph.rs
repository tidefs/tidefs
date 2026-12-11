// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only admission for bounded canonical members without snapshots. Only
//! block admission also accepts clean replayable members; it never replays.
//! The caller must stabilize the backing inode through admission and for the
//! lifetime of the resulting view.
use super::{
    intent_wire,
    leaf_wire::{self, Edge, Tree},
    member_label::{self, MemberIdentity, Profile, LABEL_AREA_BYTES},
    namespace_wire::{self, Links},
    redo_layout, redo_wire,
    root_history::{self, RetainedPair, Slot},
    root_wire::{self, Decoded, Descriptor, PoolTree, ROLES},
    volume_wire::{self, Node, CHUNK, MAX_LEVEL, RADIX},
    wire::{self, DatasetId, FrameRef, Kind, FRAME_BYTES, MAX_PAYLOAD},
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
    NeedsReplay,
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

fn parse_hex<const N: usize>(digits: &[u8]) -> Option<[u8; N]> {
    if digits.len() != 2 * N {
        return None;
    }
    let mut out = [0; N];
    let hex = |b| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    for (x, p) in out.iter_mut().zip(digits.chunks_exact(2)) {
        *x = (hex(p[0])? << 4) | hex(p[1])?;
    }
    Some(out)
}

pub fn request(arg: &[u8]) -> Option<Request> {
    let mut fields = arg.split(|&b| b == b'/');
    let pool = parse_hex(fields.next()?)?;
    let member = parse_hex(fields.next()?)?;
    let dataset = DatasetId(parse_hex(fields.next()?)?);
    let root_digest = parse_hex(fields.next()?)?;
    if fields.next().is_some() {
        return None;
    }
    Some(Request {
        identity: MemberIdentity { pool, member },
        dataset,
        root_digest,
    })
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

/// A named live volume bound to verified catalog bytes and map root.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Volume {
    id: DatasetId,
    capacity: u64,
    catalog: Edge,
    manifest: Edge,
}

impl Volume {
    pub fn capacity(self) -> u64 {
        self.capacity
    }
}

#[derive(Clone, Copy)]
enum View {
    Filesystem(Namespace),
    Volume(Volume),
}

struct Inspection {
    view: View,
    tip: Record,
    preceding: Option<Record>,
    tip_marks: usize,
    frontier: u64,
    mirrored: bool,
    replayable: bool,
}

#[path = "fs_graph/clean_writer.rs"]
pub mod clean_writer;

pub const VOLUME_SECTORS: usize = MAX_LEVEL as usize + 2;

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
            checked_record(descriptor, digest, end, false).map(Slot::Valid)
        }
    }
}

fn allocation_matches(replayable: bool, allocation: NonZeroU64, version: u64) -> bool {
    allocation.get() == if replayable { version } else { NonZeroU64::MIN.get() }
}

fn checked_record(
    descriptor: Descriptor,
    digest: [u8; 32],
    end: u64,
    replayable: bool,
) -> Result<Record, GraphError> {
    let [a, b, c] = descriptor.refs;
    if a.offset == b.offset
        || b.offset == c.offset
        || a.offset == c.offset
        || descriptor.refs.iter().any(|r| {
            !bounded(r.offset, end)
                || !allocation_matches(replayable, r.allocation_generation, r.version.get())
                || r.version > descriptor.generation
                || r.payload_len as usize > MAX_PAYLOAD
        })
    {
        return Err(GraphError::Descriptor);
    }
    Ok(Record { descriptor, digest })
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
    map_sectors: &mut [Sector; VOLUME_SECTORS],
    read: impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: impl Fn(&[u8]) -> [u8; 32],
) -> Result<Namespace, GraphError> {
    match inspect_member(capacity, req, work, map_sectors, false, read, hash)?.view {
        View::Filesystem(fs) => Ok(fs),
        View::Volume(_) => Err(GraphError::MissingFilesystem),
    }
}

/// The volume variant validates all reachable datasets, not simply the
/// requested one. Supply bounded heap scratch for the deepest indexed map.
pub fn inspect_volume(
    capacity: u64,
    req: Request,
    work: Workspace<'_>,
    map_sectors: &mut [Sector; VOLUME_SECTORS],
    read: impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: impl Fn(&[u8]) -> [u8; 32],
) -> Result<Volume, GraphError> {
    match inspect_member(capacity, req, work, map_sectors, true, read, hash)?.view {
        View::Volume(v) => Ok(v),
        View::Filesystem(_) => Err(GraphError::MissingFilesystem),
    }
}

#[inline(never)] // Never stack descriptor decode temporaries atop graph traversal.
fn gather(
    id: MemberIdentity,
    end: u64,
    scratch: &mut Sector,
    candidates: &mut [Option<Record>; 4],
    read: &mut impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<(usize, bool), GraphError> {
    let mut n = 0;
    let mut mirrored = true;
    for parity in 0..2 {
        let off = (1 + parity) * BLOCK;
        read(off, scratch)?;
        let before = descriptor(scratch, id, parity, end, &hash)?;
        read(end + off, scratch)?;
        let after = descriptor(scratch, id, parity, end, &hash)?;
        match root_history::retain_pair(before, after, |r| r.descriptor.generation)
            .map_err(|_| GraphError::Descriptor)?
        {
            RetainedPair::Unused => (),
            RetainedPair::Mirror(r) => {
                candidates[n] = Some(r);
                n += 1;
            }
            RetainedPair::Single(r) => {
                mirrored = false;
                candidates[n] = Some(r);
                n += 1;
            }
            RetainedPair::Rotation(old, new) => {
                mirrored = false;
                candidates[n] = Some(old);
                candidates[n + 1] = Some(new);
                n += 2;
            }
        }
    }
    Ok((n, mirrored))
}

#[inline(never)]
fn gather_replayable(
    id: MemberIdentity,
    end: u64,
    [a, b, body]: [&mut Sector; 3],
    candidates: &mut [Option<Record>; 4],
    read: &mut impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<usize, GraphError> {
    // Observe all authentic headers before ranking. An authentic but
    // incomplete successor must never let a root-only open step backward.
    let mut newest = None;
    for slot in 0..redo_layout::SLOTS {
        let rel = redo_layout::slot_start(slot);
        read(rel, a)?;
        read(end + rel, b)?;
        let mut primary_generation = None;
        for (index, header) in [&*a, &*b].into_iter().enumerate() {
            if let Some((descriptor, digest)) = redo_wire::decode(header, body, id, end, rel, hash)
                .map_err(|_| GraphError::Descriptor)?
            {
                checked_record(descriptor, digest, end, true)?;
                let g = descriptor.generation;
                if index == 0 {
                    primary_generation = Some(g);
                } else if primary_generation == Some(g) && a != b {
                    return Err(GraphError::Descriptor);
                }
                newest = newest.max(Some(g));
            }
        }
    }
    let top = newest.ok_or(GraphError::Descriptor)?;
    let prior = NonZeroU64::new(top.get() - 1);
    let mut n = 0;
    for generation in [prior, Some(top)].into_iter().flatten() {
        let rel = redo_layout::relative(generation);
        read(rel, a)?;
        read(end + rel, b)?;
        if a != b {
            return Err(GraphError::NeedsReplay);
        }
        let (descriptor, digest) = redo_wire::decode(a, body, id, end, rel, hash)
            .map_err(|_| GraphError::Descriptor)?
            .filter(|(descriptor, _)| descriptor.generation == generation)
            .ok_or(GraphError::NeedsReplay)?;
        // A primary-only graph cannot use the backup redo payload. A
        // complete primary seal is enough for userspace to select this
        // generation, regardless of the state of the backup payload.
        for (offset, expected) in redo_wire::rows(a).ok_or(GraphError::Descriptor)? {
            read(offset, body)?;
            if hash(body) != expected {
                return Err(GraphError::NeedsReplay);
            }
        }
        candidates[n] = Some(checked_record(descriptor, digest, end, true)?);
        n += 1;
    }
    Ok(n)
}

#[inline(never)]
fn require_empty_intents(
    id: MemberIdentity,
    tip: &Record,
    end: u64,
    map: &mut [Sector; VOLUME_SECTORS],
    read: &mut impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<(), GraphError> {
    const _: () = assert!(VOLUME_SECTORS >= 4);
    let (images, _) = map[..4].as_flattened_mut().as_chunks_mut::<{ 2 * FRAME_BYTES }>();
    let base = intent_wire::Base {
        identity: id,
        generation: tip.descriptor.generation,
        digest: tip.digest,
    };
    match intent_wire::scan(
        base,
        end,
        images.try_into().unwrap(),
        |offset, image| {
            let (first, second) = image.split_at_mut(FRAME_BYTES);
            read(offset, first.try_into().unwrap())?;
            read(offset + BLOCK, second.try_into().unwrap())
        },
        |_| false, // Native admission is observation-only, never repair.
        hash,
        |_, _| {},
    ) {
        Ok(None) => Ok(()),
        Ok(Some(_)) | Err(intent_wire::ScanError::Invalid) => Err(GraphError::NeedsReplay),
        Err(intent_wire::ScanError::Io(e)) => Err(e),
    }
}

fn inspect_member(
    capacity: u64,
    req: Request,
    work: Workspace<'_>,
    volume_sectors: &mut [Sector; VOLUME_SECTORS],
    allow_replayable: bool,
    mut read: impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: impl Fn(&[u8]) -> [u8; 32],
) -> Result<Inspection, GraphError> {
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
    let mut candidates = [None; 4];
    let replayable = match profile {
        Profile::AppendOnly => false,
        Profile::Replayable if allow_replayable => true,
        _ => return Err(GraphError::UnsupportedProfile),
    };
    let (n, mirrored) = if replayable {
        let n = gather_replayable(id, end, [a, b, c], &mut candidates, &mut read, &hash)?;
        require_empty_intents(id, candidates[n - 1].as_ref().unwrap(), end, volume_sectors, &mut read, &hash)?;
        (n, true)
    } else {
        gather(id, end, a, &mut candidates, &mut read, &hash)?
    };
    traverse(
        id,
        req,
        end,
        [a, b, c],
        work.marks,
        &mut candidates[..n],
        mirrored,
        replayable,
        volume_sectors,
        &mut read,
        &hash,
    )
}

// Heapsort over the caller's arena. The generic library sort can put
// many copies of our large decoded records on the Linux kernel stack.
// This sort is iterative and exchanges one pair at a time.
#[inline(never)]
fn sort_graph_by_key<T, K: Ord>(rows: &mut [T], key: impl Fn(&T) -> K) {
    fn sift<T, K: Ord>(rows: &mut [T], mut root: usize, end: usize, key: &impl Fn(&T) -> K) {
        // Both children are representable after the left-child guard.
        while root < end / 2 {
            let left = 2 * root + 1;
            let right = left + 1;
            let child = if right < end && key(&rows[left]) < key(&rows[right]) {
                right
            } else {
                left
            };
            if key(&rows[root]) >= key(&rows[child]) {
                break;
            }
            rows.swap(root, child);
            root = child;
        }
    }

    for root in (0..rows.len() / 2).rev() {
        sift(rows, root, rows.len(), &key);
    }
    for end in (1..rows.len()).rev() {
        rows.swap(0, end);
        sift(rows, 0, end, &key);
    }
}

#[allow(clippy::too_many_arguments)] // The caller supplies and retains all scratch.
#[inline(never)]
fn traverse(
    id: MemberIdentity,
    req: Request,
    end: u64,
    [a, b, c]: [&mut Sector; 3],
    marks: &mut [Option<Edge>],
    candidates: &mut [Option<Record>],
    mirrored: bool,
    replayable: bool,
    volume_sectors: &mut [Sector; VOLUME_SECTORS],
    read: &mut impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<Inspection, GraphError> {
    let n = candidates.len();
    let generation = |r: &Option<Record>| r.as_ref().unwrap().descriptor.generation;
    sort_graph_by_key(candidates, generation);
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
        let mut rows = row_err(Tree::Free.rows(read_payload(&alloc, a, read, hash)?))?;
        let frontier = if let Some(row) = rows.next() {
            let start = leaf_wire::u64_at(row, 0);
            if rows.next().is_some()
                || leaf_wire::u64_at(row, 8) == 0
                || member_label::append_suffix_len(start, end) != Some(leaf_wire::u64_at(row, 8))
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
        let life = read_payload(&life, a, read, hash)?;
        if [Tree::VolumeSnapshots, Tree::FilesystemBinding, Tree::FilesystemWindowBinding]
            .iter()
            .any(|role| life.get(10..12) == Some(&(*role as u16).to_le_bytes()))
        {
            return Err(GraphError::UnsupportedProfile);
        }
        if row_err(Tree::Lifecycle.rows(life))?.next().is_some() {
            return Err(GraphError::UnsupportedProfile);
        }
        let catalog = root_edge(id, record, 0, PoolTree::Catalog);
        let bytes = read_payload(&catalog, a, read, hash)?;
        let start = used;
        let (prior, current) = marks.split_at_mut(start);
        let preceding = i.checked_sub(1).map_or(&prior[..0], |j| {
            let (start, end) = spans[j];
            &prior[start..end]
        });
        let mut mark = |p: Edge| {
            if !bounded(p.offset, frontier)
                || !allocation_matches(replayable, p.allocation_generation, p.frame.key.version)
            {
                return Err(GraphError::InvalidGraph);
            }
            *current.get_mut(used - start).ok_or(GraphError::Workspace)? = Some(p);
            used += 1;
            // Every preceding edge was authenticated, directly or by exact
            // induction, during this invocation on the same held member.
            // Do not suppress the mark: same-root aliases, resurrection and
            // cross-root identity conflicts are still rejected below.
            Ok(preceding
                .binary_search_by_key(&p.offset, |e| e.unwrap().offset)
                .is_ok_and(|idx| preceding[idx] == Some(p)))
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
            let stamp = catalog.frame.key.version;
            let volume_capacity = leaf_wire::u64_at(row, 24);
            let view = match leaf_wire::u64_at(row, 0) {
                1 if volume_capacity == 0 => {
                    let edge = row_err(leaf_wire::decode_ref(
                        &row[32..],
                        stamp,
                        |v| namespace_wire::meta_key(ds, Tree::FsRoot, v),
                        |_, _| false,
                    ))?;
                    View::Filesystem(inspect_fs(
                        Filesystem { id: ds, edge },
                        [b, c],
                        read,
                        hash,
                        &mut mark,
                    )?)
                }
                2 if volume_capacity != 0 && volume_capacity % BLOCK == 0 => {
                    let manifest = row_err(leaf_wire::decode_ref(
                        &row[32..],
                        stamp,
                        |v| volume_wire::key(ds, Kind::Metadata, 0, v),
                        |_, _| false,
                    ))?;
                    let volume = Volume {
                        id: ds,
                        capacity: volume_capacity,
                        catalog,
                        manifest,
                    };
                    inspect_map(volume, volume_sectors, read, hash, &mut mark)?;
                    View::Volume(volume)
                }
                _ => return Err(GraphError::InvalidGraph),
            };
            if req.dataset == ds {
                selected = Some(view);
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

        let (prior, current) = marks[..used].split_at_mut(start);
        let current = &mut *current;
        sort_graph_by_key(current, |e| e.unwrap().offset);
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
    let all = &mut marks[..used];
    sort_graph_by_key(all, |e| e.unwrap().frame.key);
    if all.windows(2).any(|p| {
        let (l, r) = (p[0].unwrap().frame, p[1].unwrap().frame);
        l.key == r.key && l != r
    }) {
        return Err(GraphError::InvalidGraph);
    }
    if tip.digest != req.root_digest {
        return Err(GraphError::StaleRoot);
    }
    Ok(Inspection {
        view: selected.ok_or(GraphError::MissingFilesystem)?,
        tip: *tip,
        preceding: n.checked_sub(2).and_then(|i| candidates[i]),
        tip_marks: used - spans[n - 1].0,
        frontier: previous_frontier,
        mirrored,
        replayable,
    })
}

#[inline(never)]
fn inspect_fs(
    fs: Filesystem,
    [b, c]: [&mut Sector; 2],
    read: &mut impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
    mark: &mut impl FnMut(Edge) -> Result<bool, GraphError>,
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
        if !mark(data)? {
            read_payload(&data, b, read, hash)?;
        }
        prev = Some(ino);
    }
    links.finish().map_err(|_| GraphError::InvalidGraph)?;
    Ok(Namespace { names, inodes })
}

fn data_edge(volume: Volume, parent: Edge, row: &[u8]) -> Result<Edge, GraphError> {
    let ordinal = leaf_wire::u64_at(row, 0);
    let edge = row_err(leaf_wire::decode_ref(
        &row[8..],
        parent.frame.key.version,
        |v| volume_wire::key(volume.id, Kind::Data, ordinal, v),
        |_, _| false,
    ))?;
    if volume_wire::chunk_len(volume.capacity, ordinal) != Some(edge.frame.payload_len as usize) {
        return Err(GraphError::InvalidGraph);
    }
    Ok(edge)
}

fn top(bytes: &[u8]) -> Result<Option<Node>, GraphError> {
    if bytes.get(10..12) != Some(&(Tree::VolumeIndex as u16).to_le_bytes()) {
        return Ok(None);
    }
    let head = row_err(Tree::VolumeIndex.rows(bytes))?
        .next()
        .ok_or(GraphError::InvalidGraph)?;
    let child = Node::from_wire(leaf_wire::u64_at(head, 0)).ok_or(GraphError::InvalidGraph)?;
    Ok(Some(Node {
        level: child.level + 1,
        base: 0,
    }))
}

#[inline(never)]
fn inspect_map(
    volume: Volume,
    mut scratch: &mut [Sector],
    read: &mut impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
    mark: &mut impl FnMut(Edge) -> Result<bool, GraphError>,
) -> Result<(), GraphError> {
    mark(volume.manifest)?;
    let (parent, rest) = scratch.split_first_mut().ok_or(GraphError::Workspace)?;
    scratch = rest;
    let bytes = read_payload(&volume.manifest, parent, read, hash)?;
    let top = top(bytes)?;
    let mut walk = MapWalk {
        volume,
        read,
        hash,
        mark,
        seen: 0,
        last_ordinal: None,
    };
    walk.page(volume.manifest, top, bytes, scratch)?;
    if let Some(top) = top {
        let last = walk.last_ordinal.ok_or(GraphError::InvalidGraph)?;
        if walk.seen <= Tree::Volume.limit() || Node::for_tip(last).level != top.level {
            return Err(GraphError::InvalidGraph);
        }
    }
    Ok(())
}

struct MapWalk<'a, R, H, M> {
    volume: Volume,
    read: &'a mut R,
    hash: &'a H,
    mark: &'a mut M,
    seen: usize,
    last_ordinal: Option<u64>,
}

impl<R, H, M> MapWalk<'_, R, H, M>
where
    R: FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    H: Fn(&[u8]) -> [u8; 32],
    M: FnMut(Edge) -> Result<bool, GraphError>,
{
    fn page(
        &mut self,
        bound: Edge,
        node: Option<Node>,
        bytes: &[u8],
        scratch: &mut [Sector],
    ) -> Result<(), GraphError> {
        let (sector, tail) = scratch.split_first_mut().ok_or(GraphError::Workspace)?;
        if let Some(node) = node.filter(|n| n.level > 0) {
            let rows = row_err(Tree::VolumeIndex.rows(bytes))?;
            if !(1..=RADIX).contains(&rows.len()) {
                return Err(GraphError::InvalidGraph);
            }
            let mut last_child = None;
            for row in rows {
                let child = node
                    .child(leaf_wire::u64_at(row, 0), last_child)
                    .ok_or(GraphError::InvalidGraph)?;
                last_child = Some(child.base);
                let edge = row_err(leaf_wire::decode_ref(
                    &row[8..],
                    bound.frame.key.version,
                    |r| child.page_key(self.volume.id, r),
                    |_, _| false,
                ))?;
                (self.mark)(edge)?;
                let payload = read_payload(&edge, sector, self.read, self.hash)?;
                self.page(edge, Some(child), payload, tail)?;
            }
        } else {
            let rows = row_err(Tree::Volume.rows(bytes))?;
            if node.is_some() && rows.len() == 0 {
                return Err(GraphError::InvalidGraph);
            }
            for row in rows {
                let ordinal = leaf_wire::u64_at(row, 0);
                if node.is_some_and(|n| !n.contains(ordinal))
                    || self.last_ordinal.is_some_and(|last| last >= ordinal)
                {
                    return Err(GraphError::InvalidGraph);
                }
                let edge = data_edge(self.volume, bound, row)?;
                include!("fs_graph/verify_native_retained_data.inc")?;
                self.seen += 1;
                self.last_ordinal = Some(ordinal);
            }
        }
        Ok(())
    }
}

/// Read from pinned custody. Revalidate the retained catalog witness and
/// each traversed map and data frame, including the path proving a hole.
/// The caller must not publish the staging buffer on failure.
pub fn read_volume(
    volume: Volume,
    offset: u64,
    out: &mut [u8],
    sector: &mut Sector,
    mut read: impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: impl Fn(&[u8]) -> [u8; 32],
) -> Result<(), GraphError> {
    if offset
        .checked_add(out.len() as u64)
        .is_none_or(|end| end > volume.capacity)
    {
        return Err(GraphError::InvalidGraph);
    }
    read_payload(&volume.catalog, sector, &mut read, &hash)?;
    let mut done = 0;
    while done < out.len() {
        let pos = offset + done as u64;
        let ordinal = pos / CHUNK;
        let within = (pos % CHUNK) as usize;
        let n = (out.len() - done)
            .min(volume_wire::chunk_len(volume.capacity, ordinal).unwrap() - within);
        let dest = &mut out[done..done + n];
        read_volume_part(volume, ordinal, within, dest, sector, &mut read, &hash)?;
        done += n;
    }
    Ok(())
}

/// Authenticate the catalog and the exact path proving a full chunk's
/// placement or absence. An allocated payload of zeroes is not a hole.
fn read_volume_chunk(
    volume: Volume,
    ordinal: u64,
    out: &mut [u8],
    sector: &mut Sector,
    mut read: impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<bool, GraphError> {
    if volume_wire::chunk_len(volume.capacity, ordinal) != Some(out.len()) {
        return Err(GraphError::InvalidGraph);
    }
    read_payload(&volume.catalog, sector, &mut read, hash)?;
    read_volume_part(volume, ordinal, 0, out, sector, &mut read, hash)
}

fn read_volume_part(
    volume: Volume,
    ordinal: u64,
    within: usize,
    out: &mut [u8],
    sector: &mut Sector,
    read: &mut impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<bool, GraphError> {
    let mut edge = volume.manifest;
    let mut payload = read_payload(&edge, sector, read, hash)?;
    let mut node = top(payload)?;
    loop {
        if let Some(parent) = node.filter(|n| n.level != 0) {
            let mut next = None;
            for row in row_err(Tree::VolumeIndex.rows(payload))? {
                let child = parent
                    .child(leaf_wire::u64_at(row, 0), None)
                    .ok_or(GraphError::InvalidGraph)?;
                if child.contains(ordinal) {
                    let bound = row_err(leaf_wire::decode_ref(
                        &row[8..],
                        edge.frame.key.version,
                        |v| child.page_key(volume.id, v),
                        |_, _| false,
                    ))?;
                    next = Some((bound, child));
                    break;
                }
            }
            let Some((bound, child)) = next else {
                break;
            };
            edge = bound;
            node = Some(child);
            payload = read_payload(&edge, sector, read, hash)?;
        } else {
            for row in row_err(Tree::Volume.rows(payload))? {
                if leaf_wire::u64_at(row, 0) == ordinal {
                    let data = data_edge(volume, edge, row)?;
                    let bytes = read_payload(&data, sector, read, hash)?;
                    out.copy_from_slice(
                        bytes
                            .get(within..within + out.len())
                            .ok_or(GraphError::InvalidGraph)?,
                    );
                    return Ok(true);
                }
            }
            break;
        }
    }
    out.fill(0);
    Ok(false)
}

#[cfg(test)]
mod graph_sort_tests {
    use super::{sort_graph_by_key, MAX_MARKS};

    #[test]
    fn graph_sort_preserves_every_row_in_key_order() {
        let mut rows = [(0usize, 0usize); MAX_MARKS];
        let mut seen = [false; MAX_MARKS];
        for len in [0, 1, 2, 3, 4, 17, 64, MAX_MARKS] {
            let keys: [fn(usize) -> usize; 4] =
                [|i| i, |i| MAX_MARKS - i, |i| (i * 13 + 19) % 17, |_| 0];
            for key in keys {
                seen[..len].fill(false);
                for (i, row) in rows[..len].iter_mut().enumerate() {
                    *row = (key(i), i);
                }
                sort_graph_by_key(&mut rows[..len], |row| row.0);
                assert!(rows[..len].is_sorted_by_key(|row| row.0));
                for &(k, i) in &rows[..len] {
                    assert!(i < len && !seen[i]);
                    assert_eq!(k, key(i));
                    seen[i] = true;
                }
            }
        }
    }
}
