// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Single-member, append-only allocation. No reclamation,
//! snapshots or intent replay. Reject trees outside the supported leaf profile.
use crate::leaf::{decode_ref, push_ref, u64_at, Tree};
use crate::{
    Error, FramePlacement, FreshMember, MemberIdentity, MemberReader, PoolTree, RecoveredRoot,
    RootSet, RootStamp, BLOCK, LABEL_AREA_BYTES,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
    path::Path,
};
use tidefs_canonical_frame::{DatasetId, FrameKey, Kind, ObjectId, MAX_PAYLOAD};

#[path = "namespace.rs"]
mod namespace;
pub use namespace::{AttachedNamespace, FileHandle, ReadOnlyNamespace};
use namespace::{Filesystem, OpenFiles};

const CHUNK: u64 = MAX_PAYLOAD as u64;
const MAX_IO: usize = 128 * 1024;
type Catalog = BTreeMap<[u8; 16], Dataset>;

/// Dataset type and logical geometry. Volume capacity is not allocated space.
#[derive(Clone, Copy)]
pub enum DatasetSpec {
    Filesystem,
    Volume { capacity: u64 },
}
impl DatasetSpec {
    fn creation_frames(self) -> u64 {
        // Dataset leaves plus the catalog and allocator for the new root.
        match self {
            Self::Filesystem => 5,
            Self::Volume { .. } => 3,
        }
    }
    fn admit(self, catalog: &Catalog, pool: [u8; 16], id: DatasetId) -> Result<(), Error> {
        if let Self::Volume { capacity } = self {
            valid_capacity(capacity)?;
        }
        if id.0 == pool {
            return Err(match self {
                Self::Filesystem => Error::InvalidNamespace,
                Self::Volume { .. } => Error::InvalidVolume,
            });
        }
        if catalog.contains_key(&id.0) {
            return Err(match self {
                Self::Filesystem => Error::DatasetExists,
                Self::Volume { .. } => Error::VolumeExists,
            });
        }
        if catalog.len() >= Tree::Catalog.limit() {
            return Err(Error::ProfileLimit);
        }
        Ok(())
    }
}
#[derive(Clone)]
enum Dataset {
    Volume(Volume),
    Filesystem(Filesystem),
}

#[derive(Clone)]
struct Volume {
    capacity: u64,
    manifest: FramePlacement,
    chunks: BTreeMap<u64, FramePlacement>,
}

fn key(id: DatasetId, kind: Kind, ordinal: u64, ver: NonZeroU64) -> FrameKey {
    let tag = match kind {
        Kind::Metadata => crate::frame_read::VOLUME_MAP_NAME,
        Kind::Data => *b"TIDE:VOL:RAW:v1\0",
    };
    FrameKey {
        dataset: id,
        object: ObjectId(tag),
        kind,
        version: ver.get(),
        ordinal,
    }
}
fn valid_capacity(n: u64) -> Result<(), Error> {
    if n == 0 || n % BLOCK != 0 {
        Err(Error::InvalidVolume)
    } else {
        Ok(())
    }
}
fn chunk_len(capacity: u64, ordinal: u64) -> Result<usize, Error> {
    let start = ordinal
        .checked_mul(CHUNK)
        .filter(|n| *n < capacity)
        .ok_or(Error::InvalidVolume)?;
    Ok((capacity - start).min(CHUNK) as usize)
}
fn range(capacity: u64, offset: u64, len: usize) -> Result<u64, Error> {
    if len > MAX_IO {
        return Err(Error::ProfileLimit);
    }
    offset
        .checked_add(len as u64)
        .filter(|end| *end <= capacity)
        .ok_or(Error::InvalidVolume)
}
fn encode_catalog(catalog: &Catalog) -> Result<Vec<u8>, Error> {
    let mut rows = Vec::new();
    for (id, dataset) in catalog {
        let (tag, capacity, manifest) = match dataset {
            Dataset::Volume(v) => (2u64, v.capacity, &v.manifest),
            Dataset::Filesystem(fs) => (1u64, 0, &fs.manifest),
        };
        rows.extend_from_slice(&tag.to_le_bytes());
        rows.extend_from_slice(id);
        rows.extend_from_slice(&capacity.to_le_bytes());
        push_ref(&mut rows, manifest);
    }
    Tree::Catalog.encode(&rows)
}
fn encode_map(chunks: &BTreeMap<u64, FramePlacement>) -> Result<Vec<u8>, Error> {
    let mut rows = Vec::new();
    for (ordinal, p) in chunks {
        rows.extend_from_slice(&ordinal.to_le_bytes());
        push_ref(&mut rows, p);
    }
    Tree::Volume.encode(&rows)
}
fn encode_allocator(start: u64, end: u64) -> Result<Vec<u8>, Error> {
    if start == end {
        return Tree::Free.encode(&[]);
    }
    let len = end.checked_sub(start).ok_or(Error::NoSpace)?;
    let mut row = start.to_le_bytes().to_vec();
    row.extend_from_slice(&len.to_le_bytes());
    Tree::Free.encode(&row)
}
fn free_start(reader: &MemberReader, root: RecoveredRoot) -> Result<u64, Error> {
    let bytes = reader.read_frame(&root.roots.allocator)?;
    let mut rows = Tree::Free.rows(&bytes)?;
    let end = reader.layout.backup();
    if let Some(row) = rows.next() {
        let start = u64_at(row, 0);
        let len = u64_at(row, 8);
        if rows.next().is_some()
            || !reader.layout.contains_frame(start)
            || start.checked_add(len) != Some(end)
        {
            return Err(Error::InvalidAllocation);
        }
        Ok(start)
    } else {
        Ok(end)
    }
}

/// The verified live view is tied to the reader that supplied it. Do not mix
/// a recovered map with a file opened for another member or generation.
pub struct PoolView<'a> {
    pairs: [crate::RootPair; 2],
    reader: &'a MemberReader,
    root: RecoveredRoot,
    first_free: u64,
    catalog: Catalog,
}
impl PoolView<'_> {
    /// Even and odd root pairs, observed while verifying this view, without repair.
    pub fn root_pairs(&self) -> [crate::RootPair; 2] {
        self.pairs
    }
    pub fn stamp(&self) -> RootStamp {
        self.root.stamp
    }
    /// Full member length, including both label areas.
    pub fn member_bytes(&self) -> u64 {
        self.reader.layout.size
    }
    /// Dataset inventory at this verified root, in ascending raw ID order.
    pub fn datasets(&self) -> impl ExactSizeIterator<Item = (DatasetId, DatasetSpec)> + '_ {
        self.catalog.iter().map(|(id, d)| {
            let spec = match d {
                Dataset::Filesystem(_) => DatasetSpec::Filesystem,
                Dataset::Volume(v) => DatasetSpec::Volume {
                    capacity: v.capacity,
                },
            };
            (DatasetId(*id), spec)
        })
    }
    /// Committed suffix size, not writable admission or post-crash reuse authority.
    pub fn remaining_append_bytes(&self) -> u64 {
        self.reader.layout.backup() - self.first_free
    }
    pub fn volume_capacity(&self, id: DatasetId) -> Option<u64> {
        match self.catalog.get(&id.0)? {
            Dataset::Volume(v) => Some(v.capacity),
            _ => None,
        }
    }
    pub fn read_volume(&self, id: DatasetId, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        let Some(Dataset::Volume(volume)) = self.catalog.get(&id.0) else {
            return Err(Error::VolumeNotFound);
        };
        read_range(self.reader, volume, offset, len)
    }
}
fn read_range(
    reader: &MemberReader,
    volume: &Volume,
    offset: u64,
    len: usize,
) -> Result<Vec<u8>, Error> {
    let end = range(volume.capacity, offset, len)?;
    let mut out = vec![0; len];
    let mut pos = offset;
    while pos < end {
        let ord = pos / CHUNK;
        let within = (pos % CHUNK) as usize;
        let take = (end - pos).min(CHUNK - pos % CHUNK) as usize;
        if let Some(p) = volume.chunks.get(&ord) {
            let data = reader.read_frame(p)?;
            let i = (pos - offset) as usize;
            out[i..i + take].copy_from_slice(&data[within..within + take]);
        }
        pos += take as u64;
    }
    Ok(out)
}

type KeyTuple = ([u8; 16], [u8; 16], u64, u64, u8);
#[derive(Default)]
struct Retained {
    places: BTreeMap<u64, FramePlacement>,
    identities: BTreeMap<KeyTuple, ([u8; 32], u32)>,
}
struct Walk<'a> {
    reader: &'a MemberReader,
    frontier: u64,
    seen: BTreeSet<u64>,
    previous: &'a BTreeSet<u64>,
    previous_frontier: u64,
    retained: &'a mut Retained,
}
impl Walk<'_> {
    fn live(&mut self, p: FramePlacement) -> Result<(), Error> {
        if p.offset >= self.frontier
            || (p.offset < self.previous_frontier && !self.previous.contains(&p.offset))
            || !self.seen.insert(p.offset)
        {
            return Err(Error::InvalidAllocation);
        }
        if self
            .retained
            .places
            .insert(p.offset, p)
            .is_some_and(|prior| prior != p)
        {
            return Err(Error::InvalidAllocation);
        }
        let k = p.frame.key;
        let identity = (
            k.dataset.0,
            k.object.0,
            k.version,
            k.ordinal,
            if k.kind == Kind::Data { 1 } else { 2 },
        );
        let contents = (p.frame.digest, p.frame.payload_len);
        if self
            .retained
            .identities
            .insert(identity, contents)
            .is_some_and(|prior| prior != contents)
        {
            return Err(Error::InvalidLeaf);
        }
        Ok(())
    }
    fn volume(
        &mut self,
        id: DatasetId,
        capacity: u64,
        manifest: FramePlacement,
    ) -> Result<Volume, Error> {
        self.live(manifest)?;
        let bytes = self.reader.read_frame(&manifest)?;
        let mut chunks = BTreeMap::new();
        for row in Tree::Volume.rows(&bytes)? {
            let ordinal = u64_at(row, 0);
            if chunks.last_key_value().is_some_and(|(k, _)| *k >= ordinal) {
                return Err(Error::InvalidVolume);
            }
            let p = decode_ref(
                &row[8..],
                self.reader.identity,
                manifest.frame.key.version,
                |v| key(id, Kind::Data, ordinal, v),
            )?;
            if p.frame.payload_len as usize != chunk_len(capacity, ordinal)? {
                return Err(Error::InvalidVolume);
            }
            self.live(p)?;
            self.reader.read_frame(&p)?;
            chunks.insert(ordinal, p);
        }
        Ok(Volume {
            capacity,
            manifest,
            chunks,
        })
    }
    fn catalog(&mut self, root: RecoveredRoot) -> Result<Catalog, Error> {
        for p in root.roots.refs() {
            self.live(p)?;
        }
        let lifecycle = self.reader.read_frame(&root.roots.lifecycle)?;
        if Tree::Lifecycle.rows(&lifecycle)?.next().is_some() {
            return Err(Error::InvalidLeaf);
        }
        let bytes = self.reader.read_frame(&root.roots.catalog)?;
        let mut datasets = Catalog::new();
        for row in Tree::Catalog.rows(&bytes)? {
            let tag = u64_at(row, 0);
            let id = DatasetId(row[8..24].try_into().unwrap());
            if id.0 == self.reader.identity.pool
                || datasets.last_key_value().is_some_and(|(k, _)| *k >= id.0)
            {
                return Err(Error::InvalidVolume);
            }
            let capacity = u64_at(row, 24);
            let revision = root.roots.catalog.frame.key.version;
            let dataset = match tag {
                2 => {
                    valid_capacity(capacity)?;
                    let manifest = decode_ref(&row[32..], self.reader.identity, revision, |v| {
                        key(id, Kind::Metadata, 0, v)
                    })?;
                    Dataset::Volume(self.volume(id, capacity, manifest)?)
                }
                1 if capacity == 0 => {
                    let manifest = decode_ref(&row[32..], self.reader.identity, revision, |v| {
                        namespace::meta_key(id, Tree::FsRoot, v)
                    })?;
                    Dataset::Filesystem(self.filesystem(id, manifest)?)
                }
                _ => return Err(Error::InvalidLeaf),
            };
            datasets.insert(id.0, dataset);
        }
        Ok(datasets)
    }
}
impl MemberReader {
    /// Validate every retained root, including its transitive volume data. A
    /// later descriptor cannot declare the predecessor's allocations free.
    pub fn recover_pool(&self, minimum: u64) -> Result<PoolView<'_>, Error> {
        let mut retained = Retained::default();
        let mut frontier = LABEL_AREA_BYTES;
        let mut previous = BTreeSet::new();
        let mut view = None;
        let scanned = self.retained_roots(minimum)?;
        for root in scanned.roots {
            let start = free_start(self, root)?;
            if start < frontier {
                return Err(Error::InvalidAllocation);
            }
            let mut walk = Walk {
                reader: self,
                frontier: start,
                previous: &previous,
                previous_frontier: frontier,
                seen: BTreeSet::new(),
                retained: &mut retained,
            };
            let catalog = walk.catalog(root)?;
            previous = walk.seen;
            frontier = start;
            view = Some(PoolView {
                pairs: scanned.pairs,
                reader: self,
                root,
                first_free: start,
                catalog,
            });
        }
        view.ok_or(Error::NoPublishedRoot)
    }
}

/// Writer for a newly created or exclusively imported local pool. Only this typed transaction path
/// establishes the leaf/allocator invariants checked by `recover_pool`.
pub struct LocalPool {
    member: FreshMember,
    catalog: Catalog,
    handles: OpenFiles,
}
impl LocalPool {
    pub fn create_new(path: &Path, id: MemberIdentity, size: u64) -> Result<Self, Error> {
        // Check before creating anything; three root leaves are mandatory.
        super::Layout::new(size)?;
        if size < 2 * LABEL_AREA_BYTES + 3 * BLOCK {
            return Err(Error::NoSpace);
        }
        let mut p = Self {
            member: FreshMember::create_new(path, id, size)?,
            catalog: Catalog::new(),
            handles: OpenFiles::default(),
        };
        p.commit(Catalog::new(), NonZeroU64::MIN)?;
        Ok(p)
    }
    /// Borrow the current verified view without acquiring a competing shared lock.
    pub fn view(&self) -> Result<PoolView<'_>, Error> {
        self.member.require_writer()?;
        self.member.reader().recover_pool(0)
    }

    /// Open an existing regular-file pool on one host. The owner must control
    /// the inode and directory and exclude noncooperating I/O and network mounts.
    pub fn import(path: &Path, id: MemberIdentity, minimum: u64) -> Result<Self, Error> {
        Self::import_checked(path, id, minimum, 0, |_| Ok(()))
    }

    /// Validate creation under the same exclusive lock as takeover and publication.
    /// Admission errors must not publish even an ownership-only root.
    pub fn create_dataset_offline(
        path: &Path,
        member: MemberIdentity,
        minimum: u64,
        id: DatasetId,
        new: DatasetSpec,
    ) -> Result<RootStamp, Error> {
        let mut writer =
            Self::import_checked(path, member, minimum, new.creation_frames(), |catalog| {
                new.admit(catalog, member.pool, id)
            })?;
        match new {
            DatasetSpec::Filesystem => writer.create_filesystem(id),
            DatasetSpec::Volume { capacity } => writer.create_volume(id, capacity),
        }
    }

    fn import_checked(
        path: &Path,
        id: MemberIdentity,
        minimum: u64,
        mutation_frames: u64,
        admit: impl FnOnce(&Catalog) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let member = MemberReader::open_locked(path, id, true)?;
        member.file.sync_all()?;
        let PoolView {
            root,
            first_free,
            catalog,
            ..
        } = member.recover_pool(minimum)?;
        admit(&catalog)?;
        let generation = root
            .stamp
            .generation
            .checked_add(1)
            .ok_or(Error::RootGenerationExhausted)?;
        let end = member.layout.backup();
        if mutation_frames != 0 && generation.get() == u64::MAX {
            return Err(Error::RootGenerationExhausted);
        }
        let next = crate::import::after_abandoned(&member.file, first_free, end)?;
        let takeover_frames = u64::from(next != first_free);
        if (end - next) / BLOCK < mutation_frames + takeover_frames {
            return Err(Error::NoSpace);
        }
        member.stabilize_selected(root)?;
        let mut writer = FreshMember {
            member,
            next,
            head: Some((root.stamp, root.roots)),
            fenced: false,
            owner_pid: std::process::id(),
        };
        let mut roots = root.roots;
        if next != first_free {
            let free = encode_allocator(next + BLOCK, end)?;
            roots.allocator =
                writer.persist_frame(PoolTree::Allocator.key(id.pool, generation), &free)?;
        }
        // The takeover generation also consumes the abandoned writer's next
        // logical revision. Never return an owner before both slots acknowledge it.
        writer.publish_root(roots)?;
        Ok(Self {
            member: writer,
            catalog,
            handles: OpenFiles::default(),
        })
    }

    fn revision(&self) -> Result<NonZeroU64, Error> {
        self.member.require_writer()?;
        self.member
            .head
            .and_then(|(s, _)| s.generation.checked_add(1))
            .ok_or(Error::RootGenerationExhausted)
    }
    fn reserve(&self, frames: u64) -> Result<(), Error> {
        self.member.require_writer()?;
        let cursor = self.member.next;
        let limit = self.member.member.layout.backup();
        if include!("append_fits.inc") {
            Ok(())
        } else {
            Err(Error::NoSpace)
        }
    }
    fn commit(&mut self, catalog: Catalog, g: NonZeroU64) -> Result<RootStamp, Error> {
        self.commit_using(catalog, g, FreshMember::persist_frame)
    }
    fn commit_using(
        &mut self,
        catalog: Catalog,
        g: NonZeroU64,
        persist_allocator: impl FnOnce(
            &mut FreshMember,
            FrameKey,
            &[u8],
        ) -> Result<FramePlacement, Error>,
    ) -> Result<RootStamp, Error> {
        let pool = self.member.member.identity.pool;
        let cat = encode_catalog(&catalog)?;
        self.reserve(if self.member.head.is_none() { 3 } else { 2 })?;
        let catalog_ref = self
            .member
            .persist_frame(PoolTree::Catalog.key(pool, g), &cat)?;
        let lifecycle = match self.member.head {
            Some((_, r)) => r.lifecycle,
            None => self.member.persist_frame(
                PoolTree::Lifecycle.key(pool, g),
                &Tree::Lifecycle.encode(&[])?,
            )?,
        };
        let free = encode_allocator(self.member.next + BLOCK, self.member.member.layout.backup())?;
        let stamp = include!("seal_root.inc")?;
        self.catalog = catalog;
        Ok(stamp)
    }
    pub fn create_volume(&mut self, id: DatasetId, capacity: u64) -> Result<RootStamp, Error> {
        let g = self.revision()?;
        let new = DatasetSpec::Volume { capacity };
        new.admit(&self.catalog, self.member.member.identity.pool, id)?;
        self.reserve(new.creation_frames())?;
        let manifest = self
            .member
            .persist_frame(key(id, Kind::Metadata, 0, g), &Tree::Volume.encode(&[])?)?;
        let mut catalog = self.catalog.clone();
        catalog.insert(
            id.0,
            Dataset::Volume(Volume {
                capacity,
                manifest,
                chunks: BTreeMap::new(),
            }),
        );
        self.commit(catalog, g)
    }
    /// One bounded, all-or-none logical range update in this profile. Does not
    /// expose device-sector/FUA flags or implement a block frontend by itself.
    pub fn write_volume(
        &mut self,
        id: DatasetId,
        offset: u64,
        data: &[u8],
    ) -> Result<RootStamp, Error> {
        let g = self.revision()?;
        let mut catalog = self.catalog.clone();
        let Some(Dataset::Volume(v)) = catalog.get_mut(&id.0) else {
            return Err(Error::VolumeNotFound);
        };
        let end = range(v.capacity, offset, data.len())?;
        if data.is_empty() {
            return Ok(self.member.head.expect("initialized pool").0);
        }
        let first = offset / CHUNK;
        let last = (end - 1) / CHUNK;
        let new = (first..=last)
            .filter(|ord| !v.chunks.contains_key(ord))
            .count();
        if new > Tree::Volume.limit() - v.chunks.len() {
            return Err(Error::ProfileLimit);
        }
        self.reserve(last - first + 1 + 3)?;
        // Read old authenticated bytes before staging anything. Only absent
        // extents synthesize zeroes. One new catalog root publishes all pieces.
        let mut updates = Vec::new();
        let mut pos = offset;
        for ord in first..=last {
            let mut bytes = match v.chunks.get(&ord) {
                Some(p) => self
                    .member
                    .member
                    .read_frame(p)
                    .inspect_err(|_| self.member.fenced = true)?,
                None => vec![0; chunk_len(v.capacity, ord)?],
            };
            let within = (pos % CHUNK) as usize;
            let take = (bytes.len() - within).min((end - pos) as usize);
            let i = (pos - offset) as usize;
            bytes[within..within + take].copy_from_slice(&data[i..i + take]);
            pos += take as u64;
            updates.push((ord, bytes));
        }
        for (ord, bytes) in updates {
            v.chunks.insert(
                ord,
                self.member
                    .persist_frame(key(id, Kind::Data, ord, g), &bytes)?,
            );
        }
        v.manifest = self
            .member
            .persist_frame(key(id, Kind::Metadata, 0, g), &encode_map(&v.chunks)?)?;
        self.commit(catalog, g)
    }
}

/// Exclusive fixed-size export. No reopen/replay of old kernel requests.
pub struct AttachedVolume {
    owner: LocalPool,
    id: DatasetId,
    capacity: u64,
}
impl AttachedVolume {
    pub const MAX_IO_BYTES: usize = MAX_IO;
    pub fn open(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        minimum: u64,
    ) -> Result<Self, Error> {
        let owner =
            LocalPool::import_checked(path, identity, minimum, 0, |cat| match cat.get(&id.0) {
                Some(Dataset::Volume(_)) => Ok(()),
                _ => Err(Error::VolumeNotFound),
            })?;
        let Some(Dataset::Volume(v)) = owner.catalog.get(&id.0) else {
            return Err(Error::VolumeNotFound);
        };
        let capacity = v.capacity;
        Ok(Self {
            owner,
            id,
            capacity,
        })
    }
    pub fn capacity(&self) -> u64 {
        self.capacity
    }
    pub fn read(&mut self, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        self.owner.member.require_writer()?;
        range(self.capacity, offset, len)?;
        let Some(Dataset::Volume(v)) = self.owner.catalog.get(&self.id.0) else {
            return Err(Error::VolumeNotFound);
        };
        read_range(self.owner.member.reader(), v, offset, len)
            .inspect_err(|_| self.owner.member.fenced = true)
    }
    pub fn write(&mut self, offset: u64, bytes: &[u8]) -> Result<RootStamp, Error> {
        self.owner.write_volume(self.id, offset, bytes)
    }
    pub fn flush(&self) -> Result<RootStamp, Error> {
        self.owner.member.require_writer()?;
        Ok(self.owner.member.head.ok_or(Error::NoPublishedRoot)?.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VIRGIN;
    use tidefs_canonical_frame::{encode_into, FRAME_BYTES};
    #[test]
    fn lost_allocator_flush_reply_preserves_both_root_labels_and_the_previous_catalog() {
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let fs = DatasetId([4; 16]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        let mut p = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 32 * BLOCK).unwrap();
        p.create_filesystem(fs).unwrap();
        let old = p.create_file(fs, b"kept", b"old bytes").unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut changed = p.catalog.clone();
        assert!(changed.remove(&fs.0).is_some());
        let mut lost = None;
        let rev = p.revision().unwrap();
        let fail = p.commit_using(changed, rev, |writer, key, payload| {
            let mut image = [0; FRAME_BYTES];
            let placement = writer.prepare_image(key, payload, &mut image)?;
            lost = Some((placement, payload.to_vec()));
            writer.write_prepared(placement, &image, |file| {
                file.sync_all()?;
                Err(std::io::Error::other("lost allocator flush reply"))
            })
        });
        assert!(matches!(fail, Err(Error::Io(_))));
        assert!(p.catalog.contains_key(&fs.0));
        assert!(matches!(p.revision(), Err(Error::WriterFenced)));
        assert_eq!(p.member.head.unwrap().0, old);
        drop(p);
        let after = std::fs::read(&path).unwrap();
        let labels = LABEL_AREA_BYTES as usize;
        assert!(after[..labels] == before[..labels]);
        assert!(after[after.len() - labels..] == before[before.len() - labels..]);
        let r = MemberReader::open(&path, id).unwrap();
        let (placement, expected) = lost.unwrap();
        assert_eq!(placement.frame.key, PoolTree::Allocator.key(id.pool, rev));
        assert_eq!(r.read_frame(&placement).unwrap(), expected);
        let view = r.recover_pool(old.generation.get()).unwrap();
        assert_eq!(view.stamp(), old);
        assert_eq!(view.read_named_file(fs, b"kept").unwrap(), b"old bytes");
    }
    #[test]
    fn checksum_valid_allocator_cannot_free_a_transitive_data_frame() {
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let vol = DatasetId([3; 16]);
        let g = NonZeroU64::MIN;
        let t = tempfile::tempdir().unwrap();
        for (start, valid) in [(4, false), (5, true)] {
            let path = t.path().join(format!("member-{start}"));
            let size = 2 * LABEL_AREA_BYTES + 8 * BLOCK;
            let mut w = FreshMember::create_new(&path, id, size).unwrap();
            // Deliberately put the data frame AFTER all three direct roots.
            let pos = LABEL_AREA_BYTES + 4 * BLOCK;
            let mut image = [0; FRAME_BYTES];
            let data = [42; MAX_PAYLOAD];
            let expected = FramePlacement {
                identity: id,
                offset: pos,
                allocation_generation: VIRGIN,
                frame: encode_into(key(vol, Kind::Data, 0, g), &data, &mut image).unwrap(),
            };
            let lifecycle = w
                .persist_frame(
                    PoolTree::Lifecycle.key(id.pool, g),
                    &Tree::Lifecycle.encode(&[]).unwrap(),
                )
                .unwrap();
            let allocator = w
                .persist_frame(
                    PoolTree::Allocator.key(id.pool, g),
                    &encode_allocator(LABEL_AREA_BYTES + start * BLOCK, size - LABEL_AREA_BYTES)
                        .unwrap(),
                )
                .unwrap();
            let chunks = BTreeMap::from([(0, expected)]);
            let manifest = w
                .persist_frame(
                    key(vol, Kind::Metadata, 0, g),
                    &encode_map(&chunks).unwrap(),
                )
                .unwrap();
            let volumes = BTreeMap::from([(
                vol.0,
                Dataset::Volume(Volume {
                    capacity: BLOCK,
                    manifest,
                    chunks,
                }),
            )]);
            let catalog = w
                .persist_frame(
                    PoolTree::Catalog.key(id.pool, g),
                    &encode_catalog(&volumes).unwrap(),
                )
                .unwrap();
            assert_eq!(
                w.persist_frame(expected.frame.key, &data).unwrap(),
                expected
            );
            w.publish_root(RootSet {
                catalog,
                allocator,
                lifecycle,
            })
            .unwrap();
            drop(w);
            let m = MemberReader::open(&path, id).unwrap();
            assert!(m.recover_root(1).is_ok());
            if valid {
                assert_eq!(
                    m.recover_pool(1).unwrap().read_volume(vol, 0, 2).unwrap(),
                    [42; 2]
                );
            } else {
                assert!(matches!(m.recover_pool(1), Err(Error::InvalidAllocation)));
            }
        }
    }
}
