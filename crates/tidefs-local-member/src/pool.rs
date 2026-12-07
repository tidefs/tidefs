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

#[path = "dataset_admission.rs"]
mod dataset_admission;
#[path = "genesis_receipt.rs"]
mod genesis_receipt;
#[path = "held_barrier.rs"]
mod held_barrier;
#[path = "held_view.rs"]
mod held_view;
#[path = "published_view.rs"]
mod published_view;

#[path = "catalog_row.rs"]
mod catalog_row;
#[path = "volume_map_row.rs"]
mod volume_map_row;
use catalog_row::valid_capacity;
#[path = "namespace.rs"]
mod namespace;
pub use namespace::{AttachedNamespace, FileHandle, ReadOnlyNamespace};
use namespace::{Filesystem, OpenFiles};

#[path = "source_root.rs"]
mod source_root;
use source_root::SourceRoot;

#[path = "takeover_budget.rs"]
mod takeover_budget;
#[cfg(test)]
#[path = "takeover_budget_tests.rs"]
mod takeover_budget_tests;
#[path = "takeover_graph.rs"]
mod takeover_graph;

fn stage_takeover(
    writer: &mut FreshMember,
    generation: NonZeroU64,
) -> Result<FramePlacement, Error> {
    allocator_frontier::stage(writer, generation, FreshMember::persist_frame)
}

// The empty catalog, lifecycle and allocator each occupy one immutable frame.
const GENESIS_END: u64 = LABEL_AREA_BYTES + 3 * BLOCK;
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
#[derive(Clone, PartialEq, Eq)]
enum Dataset {
    Volume(Volume),
    Filesystem(Filesystem),
}

#[derive(Clone, PartialEq, Eq)]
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
fn range(capacity: u64, offset: u64, len: usize) -> Result<u64, Error> {
    if len > MAX_IO {
        return Err(Error::ProfileLimit);
    }
    offset
        .checked_add(len as u64)
        .filter(|end| *end <= capacity)
        .ok_or(Error::InvalidVolume)
}
#[path = "catalog_writer.rs"]
mod catalog_writer;
use catalog_writer::encode_catalog;
fn encode_map(
    writer: &FreshMember,
    id: DatasetId,
    parent: u64,
    capacity: u64,
    chunks: &BTreeMap<u64, FramePlacement>,
) -> Result<Vec<u8>, Error> {
    include!("volume_map_pack.inc")
}
fn verify_map_at(
    writer: &FreshMember,
    candidate: FramePlacement,
    id: DatasetId,
    v: &Volume,
) -> Result<(), Error> {
    verified_catalog_at(writer, candidate, id, v).map(|_| ())
}
// Return the same authenticated catalog used to follow the selected map.
fn verified_catalog_at(
    writer: &FreshMember,
    candidate: FramePlacement,
    id: DatasetId,
    v: &Volume,
) -> Result<Vec<u8>, Error> {
    include!("volume_map_source.inc")
}
#[path = "live_volume_read.rs"]
mod live_volume_read;
#[path = "volume_flush.rs"]
mod volume_flush;
#[path = "volume_peers.rs"]
mod volume_peers;
#[path = "volume_receipt.rs"]
mod volume_receipt;
#[path = "volume_root_health.rs"]
mod volume_root_health;
#[path = "volume_scope.rs"]
mod volume_scope;
struct VolumeReview<'a> {
    id: DatasetId,
    offset: u64,
    input: &'a [u8],
}
fn volume_piece(
    reader: &MemberReader,
    v: &Volume,
    offset: u64,
    end: u64,
    data: &[u8],
    ord: u64,
) -> Result<Vec<u8>, Error> {
    include!("volume_range_piece.inc")
}
#[path = "allocator_frontier.rs"]
mod allocator_frontier;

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
        live_volume_read::range_bytes(self.reader, volume, offset, len)
    }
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
    fn visit_frame(&mut self, p: FramePlacement) -> Result<Vec<u8>, Error> {
        include!("visit_frame.inc")
    }
    fn live(&mut self, p: FramePlacement) -> Result<(), Error> {
        include!("live_placement.inc")
    }
    fn volume(
        &mut self,
        id: DatasetId,
        capacity: u64,
        manifest: FramePlacement,
    ) -> Result<Volume, Error> {
        include!("volume_walk.inc")
    }
    fn catalog(&mut self, root: RecoveredRoot) -> Result<Catalog, Error> {
        include!("pool_catalog_walk.inc")
    }
}
impl MemberReader {
    /// Validate every retained root, including its transitive volume data. A
    /// later descriptor cannot declare the predecessor's allocations free.
    pub fn recover_pool(&self, minimum: u64) -> Result<PoolView<'_>, Error> {
        self.recover_for_import(minimum).map(|(view, _)| view)
    }
    fn recover_for_import(
        &self,
        minimum: u64,
    ) -> Result<(PoolView<'_>, crate::root::RepairPermit), Error> {
        self.recover_checked(minimum, |_| Ok(()))
    }
    fn recover_checked(
        &self,
        minimum: u64,
        check: impl FnOnce(&crate::root::RetainedRoots) -> Result<(), Error>,
    ) -> Result<(PoolView<'_>, crate::root::RepairPermit), Error> {
        self.recover_observing(minimum, check, |_, _| Ok(()))
    }
    // Observe catalogs from the same checked walk, including the predecessor.
    fn recover_observing(
        &self,
        minimum: u64,
        check: impl FnOnce(&crate::root::RetainedRoots) -> Result<(), Error>,
        mut observe: impl FnMut(RecoveredRoot, &Catalog) -> Result<(), Error>,
    ) -> Result<(PoolView<'_>, crate::root::RepairPermit), Error> {
        let mut retained = Retained::default();
        let mut frontier = LABEL_AREA_BYTES;
        let mut previous = BTreeSet::new();
        let scanned = self.retained_roots(minimum)?;
        check(&scanned)?;
        let (view, selected) = crate::root::walk(&scanned.records, |_, record| {
            let root = record.root;
            let start = allocator_frontier::read(self, root, frontier)?;
            let mut walk = Walk {
                reader: self,
                frontier: start,
                previous: &previous,
                previous_frontier: frontier,
                seen: BTreeSet::new(),
                retained: &mut retained,
            };
            let catalog = walk.catalog(root)?;
            observe(root, &catalog)?;
            previous = walk.seen;
            frontier = start;
            Ok((
                PoolView {
                    pairs: scanned.pairs,
                    reader: self,
                    root,
                    first_free: start,
                    catalog,
                },
                record,
            ))
        })?;
        Ok((view, crate::root::permit(selected, &scanned.records)))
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
        Self::create_new_with_stamp(path, id, size).map(|(pool, _)| pool)
    }
    /// Format a new member and return its locked owner and verified genesis stamp.
    pub fn create_new_with_stamp(
        path: &Path,
        id: MemberIdentity,
        size: u64,
    ) -> Result<(Self, RootStamp), Error> {
        Self::create_new_using(path, id, size, FreshMember::publish_root)
    }
    fn create_new_using(
        path: &Path,
        id: MemberIdentity,
        size: u64,
        labels: impl FnOnce(&mut FreshMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<(Self, RootStamp), Error> {
        // Check before creating anything; three root leaves are mandatory.
        super::Layout::new(size)?;
        if size < GENESIS_END + LABEL_AREA_BYTES {
            return Err(Error::NoSpace);
        }
        let mut p = Self {
            member: FreshMember::create_new(path, id, size)?,
            catalog: Catalog::new(),
            handles: OpenFiles::default(),
        };
        let stamp = p.commit_using(
            Catalog::new(),
            NonZeroU64::MIN,
            None,
            FreshMember::persist_frame,
            |w, r, _| genesis_receipt::publish(w, r, labels),
        )?;
        Ok((p, stamp))
    }
    /// Verify this owner's published head and append cursor, without repair or sync.
    pub fn view(&mut self) -> Result<PoolView<'_>, Error> {
        self.member
            .checked_view(crate::root::RetainedRoots::owner_tip)
    }

    /// Open an existing regular-file pool on one host. The owner must control
    /// the inode and directory and exclude noncooperating I/O and network mounts.
    pub fn import(path: &Path, id: MemberIdentity, minimum: u64) -> Result<Self, Error> {
        Self::import_checked(path, id, SourceRoot::floor(minimum), 0, |_| Ok(()))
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
        let mut writer = Self::import_checked(
            path,
            member,
            SourceRoot::floor(minimum),
            new.creation_frames(),
            |catalog| new.admit(catalog, member.pool, id),
        )?;
        // import_checked admitted this exact post-takeover catalog. Nothing else
        // uses the writer before staging; a further full walk adds no evidence.
        let g = writer.revision()?;
        let catalog = std::mem::take(&mut writer.catalog);
        writer.stage_dataset(id, new, g, catalog)
    }

    #[cfg(test)]
    pub(crate) fn import_with_repair(
        path: &Path,
        id: MemberIdentity,
        minimum: u64,
        stabilize: impl FnOnce(
            &MemberReader,
            crate::root::RepairPermit,
        ) -> Result<crate::root::RepairActivity, Error>,
    ) -> Result<Self, Error> {
        Self::import_checked_using(
            path,
            id,
            SourceRoot::floor(minimum),
            0,
            |_| Ok(()),
            stabilize,
            stage_takeover,
        )
    }

    fn import_checked(
        path: &Path,
        id: MemberIdentity,
        source: SourceRoot,
        mutation_frames: u64,
        admit: impl Fn(&Catalog) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        Self::import_checked_using(
            path,
            id,
            source,
            mutation_frames,
            admit,
            MemberReader::stabilize_selected,
            stage_takeover,
        )
    }

    fn import_checked_using(
        path: &Path,
        id: MemberIdentity,
        source: SourceRoot,
        mutation_frames: u64,
        admit: impl Fn(&Catalog) -> Result<(), Error>,
        stabilize: impl FnOnce(
            &MemberReader,
            crate::root::RepairPermit,
        ) -> Result<crate::root::RepairActivity, Error>,
        stage: impl FnOnce(&mut FreshMember, NonZeroU64) -> Result<FramePlacement, Error>,
    ) -> Result<Self, Error> {
        Self::import_using(
            path,
            id,
            source,
            mutation_frames,
            admit,
            (stabilize, stage, FreshMember::publish_root),
        )
    }
    #[cfg(test)]
    pub(crate) fn import_with_publication(
        path: &Path,
        id: MemberIdentity,
        minimum: u64,
        publish: impl FnOnce(&mut FreshMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<Self, Error> {
        Self::import_using(
            path,
            id,
            SourceRoot::floor(minimum),
            0,
            |_| Ok(()),
            (MemberReader::stabilize_selected, stage_takeover, publish),
        )
    }
    fn import_using(
        path: &Path,
        id: MemberIdentity,
        source: SourceRoot,
        mutation_frames: u64,
        admit: impl Fn(&Catalog) -> Result<(), Error>,
        (stabilize, stage, publish): (
            impl FnOnce(
                &MemberReader,
                crate::root::RepairPermit,
            ) -> Result<crate::root::RepairActivity, Error>,
            impl FnOnce(&mut FreshMember, NonZeroU64) -> Result<FramePlacement, Error>,
            impl FnOnce(&mut FreshMember, RootSet) -> Result<RootStamp, Error>,
        ),
    ) -> Result<Self, Error> {
        let member = MemberReader::open_locked(path, id, true)?;
        member.file.sync_all()?;
        let (
            PoolView {
                root,
                first_free,
                catalog,
                ..
            },
            permit,
        ) = source.select(&member, &admit)?;
        drop(catalog);
        let (wanted, previous) = (permit.selected, permit.previous);
        let end = member.layout.backup();
        let budget = takeover_budget::plan(
            root.stamp.generation,
            mutation_frames,
            first_free,
            end,
            || crate::import::after_abandoned(&member.file, first_free, end),
        )?;
        let (generation, next, rewrite_allocator) = budget.into_parts();
        let repairs = stabilize(&member, permit)?;
        let mut writer = FreshMember {
            member,
            next,
            head: Some((root.stamp, root.roots)),
            fenced: false,
            owner_pid: std::process::id(),
        };
        let mut roots = root.roots;
        if rewrite_allocator {
            roots.allocator = stage(&mut writer, generation)?;
        }
        takeover_budget::review(budget, &writer, root.roots.allocator, roots.allocator)?;
        repairs.before_publication(rewrite_allocator, || {
            takeover_graph::catalog(writer.reader(), wanted, previous, first_free, &admit)
        })?;
        // The takeover generation also consumes the abandoned writer's next
        // logical revision. Never return an owner before both slots acknowledge it.
        let stamp = publish(&mut writer, roots)?;
        // A post-publication error does not roll back an already visible
        // generation. Drop the locked writer rather than handing it out.
        let catalog =
            takeover_graph::owner(writer.reader(), wanted, roots, stamp, writer.next, admit)?;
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
    #[cfg(test)]
    fn commit(&mut self, catalog: Catalog, g: NonZeroU64) -> Result<RootStamp, Error> {
        self.commit_using(catalog, g, None, FreshMember::persist_frame, |w, r, _| {
            w.publish_root(r)
        })
    }
    fn commit_using(
        &mut self,
        catalog: Catalog,
        g: NonZeroU64,
        review: Option<VolumeReview<'_>>,
        persist_allocator: impl FnOnce(
            &mut FreshMember,
            FrameKey,
            &[u8],
        ) -> Result<FramePlacement, Error>,
        publish: impl FnOnce(&mut FreshMember, RootSet, &Catalog) -> Result<RootStamp, Error>,
    ) -> Result<RootStamp, Error> {
        // Both maps are immutable from here through final on-media readback.
        // Reject out-of-range edits before appending the catalog or labels.
        if let Some(r) = &review {
            volume_scope::check(r, &self.catalog, &catalog)
                .inspect_err(|_| self.member.fenced = true)?;
        }
        let pool = self.member.member.identity.pool;
        let cat = encode_catalog(&self.member, g, &catalog)?;
        if let Some(r) = &review {
            volume_peers::before(&self.member, r.id, &cat)
                .inspect_err(|_| self.member.fenced = true)?;
        }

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
        let stamp = include!("seal_root.inc")?;
        self.catalog = catalog;
        Ok(stamp)
    }
    pub fn create_volume(&mut self, id: DatasetId, capacity: u64) -> Result<RootStamp, Error> {
        self.create_dataset(id, DatasetSpec::Volume { capacity })
    }
    fn stage_empty_volume(
        &mut self,
        id: DatasetId,
        g: NonZeroU64,
        capacity: u64,
    ) -> Result<Volume, Error> {
        let manifest = self
            .member
            .persist_frame(key(id, Kind::Metadata, 0, g), &Tree::Volume.encode(&[])?)?;
        Ok(Volume {
            capacity,
            manifest,
            chunks: BTreeMap::new(),
        })
    }
    /// One bounded, all-or-none logical range update in this profile. Does not
    /// expose device-sector/FUA flags or implement a block frontend by itself.
    pub fn write_volume(
        &mut self,
        id: DatasetId,
        offset: u64,
        data: &[u8],
    ) -> Result<RootStamp, Error> {
        self.write_volume_using(
            id,
            offset,
            data,
            std::fs::File::sync_all,
            FreshMember::persist_frame,
            FreshMember::publish_root,
        )
    }
    fn write_volume_using(
        &mut self,
        id: DatasetId,
        offset: u64,
        data: &[u8],
        mut sync_data: impl FnMut(&std::fs::File) -> std::io::Result<()>,
        persist_allocator: impl FnOnce(
            &mut FreshMember,
            FrameKey,
            &[u8],
        ) -> Result<FramePlacement, Error>,
        publish: impl FnOnce(&mut FreshMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<RootStamp, Error> {
        self.member.require_writer()?;
        let mut catalog = self.catalog.clone();
        let Some(Dataset::Volume(v)) = catalog.get_mut(&id.0) else {
            return Err(Error::VolumeNotFound);
        };
        let end = range(v.capacity, offset, data.len())?;
        // A no-op receipts the observed source; only an update needs a successor.
        if let Some(stamp) = volume_receipt::write_source(&mut self.member, id, v, data.is_empty())?
        {
            return Ok(stamp);
        }
        let g = self.revision()?;
        let (first, last) = include!("volume_range_ends.inc");
        let new = (first..=last)
            .filter(|ord| !v.chunks.contains_key(ord))
            .count();
        if new > Tree::Volume.limit() - v.chunks.len() {
            return Err(Error::ProfileLimit);
        }
        self.reserve(last - first + 1 + 3)?;
        // Read old authenticated bytes before staging anything. Only absent
        // extents synthesize zeroes. One new catalog root publishes all pieces.
        let updates = include!("volume_range_plan.inc");
        include!("volume_append_batch.inc");
        v.manifest = self.member.persist_frame(
            key(id, Kind::Metadata, 0, g),
            &encode_map(&self.member, id, g.get(), v.capacity, &v.chunks)?,
        )?;
        self.commit_using(
            catalog,
            g,
            Some(VolumeReview {
                id,
                offset,
                input: data,
            }),
            persist_allocator,
            |w, r, _| publish(w, r),
        )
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
        Self::open_from(path, identity, id, SourceRoot::floor(minimum))
    }
    /// Require the recovered source digest before taking over a volume.
    pub fn open_exact(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        minimum: u64,
        digest: [u8; 32],
    ) -> Result<Self, Error> {
        Self::open_from(
            path,
            identity,
            id,
            SourceRoot {
                minimum,
                digest: Some(digest),
            },
        )
    }
    fn open_from(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        source: SourceRoot,
    ) -> Result<Self, Error> {
        let owner =
            LocalPool::import_checked(path, identity, source, 0, |cat| match cat.get(&id.0) {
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
        live_volume_read::live(&self.owner.member, self.id, v, offset, len)
            .inspect_err(|_| self.owner.member.fenced = true)
    }
    pub fn write(&mut self, offset: u64, bytes: &[u8]) -> Result<RootStamp, Error> {
        self.owner.write_volume(self.id, offset, bytes)
    }
    /// Sync the held file, then recover this generation without writing. A
    /// failed barrier or readback fences the export, including later flushes.
    pub fn flush(&mut self) -> Result<RootStamp, Error> {
        volume_flush::flush(
            &mut self.owner.member,
            self.id,
            self.capacity,
            std::fs::File::sync_all,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VIRGIN;
    use tidefs_canonical_frame::{encode_into, FRAME_BYTES};
    #[test]
    fn pool_create_does_not_grant_an_owner_from_label_acknowledgements_alone() {
        use std::{fs, os::unix::fs::FileExt};
        use tidefs_canonical_frame::{FrameError, HEADER_BYTES};
        let t = tempfile::tempdir().unwrap();
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let size = 2 * LABEL_AREA_BYTES + 3 * BLOCK;
        for fault in [
            "catalog",
            "allocator",
            "lifecycle",
            "missing primary",
            "missing backup",
            "wrong receipt",
        ] {
            let path = t.path().join(fault);
            let mut visible = None;
            let mut image = Vec::new();
            let result = LocalPool::create_new_using(&path, id, size, |w, roots| {
                let mut stamp = w.publish_root(roots)?;
                visible = Some(stamp);
                match fault {
                    "missing primary" => {
                        w.reader().file.write_all_at(&[0; FRAME_BYTES], 2 * BLOCK)?
                    }
                    "missing backup" => w
                        .reader()
                        .file
                        .write_all_at(&[0; FRAME_BYTES], size - LABEL_AREA_BYTES + 2 * BLOCK)?,
                    "wrong receipt" => stamp.digest[0] ^= 1,
                    _ => {
                        let p = match fault {
                            "catalog" => roots.catalog,
                            "allocator" => roots.allocator,
                            _ => roots.lifecycle,
                        };
                        w.reader()
                            .file
                            .write_all_at(b"!", p.offset + HEADER_BYTES as u64)?;
                    }
                }
                w.reader().file.sync_all()?;
                image = fs::read(&path)?;
                Ok(stamp)
            })
            .map(|(_, stamp)| stamp);
            let refused = match fault {
                "missing primary" | "missing backup" => {
                    matches!(result, Err(Error::AmbiguousRoots))
                }
                "wrong receipt" => matches!(result, Err(Error::ReadbackMismatch)),
                _ => matches!(result, Err(Error::Frame(FrameError::DigestMismatch))),
            };
            assert!(refused, "{fault}: {result:?}");
            let r = MemberReader::open(&path, id).unwrap();
            // Descriptor selection alone does not read the damaged children.
            let records = r.retained_roots(0).unwrap();
            assert_eq!(records.records.len(), 1);
            assert_eq!(records.records[0].root.stamp, visible.unwrap());
            if matches!(
                fault,
                "missing primary" | "missing backup" | "wrong receipt"
            ) {
                assert_eq!(r.recover_pool(0).unwrap().stamp(), visible.unwrap());
            } else {
                assert!(matches!(
                    r.recover_pool(0),
                    Err(Error::Frame(FrameError::DigestMismatch))
                ));
            }
            assert!(image == fs::read(&path).unwrap());
        }
    }
    #[test]
    fn dataset_receipt_refuses_damage_after_the_labels_acknowledge() {
        use std::{fs, os::unix::fs::FileExt};
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let vol = DatasetId([4; 16]);
        let path = t.path().join("member");
        let mut pool =
            LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 32 * BLOCK).unwrap();
        let generation = pool.revision().unwrap();
        let target = pool.stage_empty_volume(vol, generation, BLOCK).unwrap();
        let at = target.manifest.offset + tidefs_canonical_frame::HEADER_BYTES as u64;
        let mut catalog = pool.catalog.clone();
        catalog.insert(vol.0, Dataset::Volume(target));
        let mut visible = None;
        let mut cut = Vec::new();
        let reply = pool.commit_dataset_using(catalog, generation, |writer, roots| {
            let stamp = writer.publish_root(roots)?;
            visible = Some(stamp);
            writer.reader().file.write_all_at(b"!", at)?;
            writer.reader().file.sync_all()?;
            cut = fs::read(&path)?;
            Ok(stamp)
        });
        assert!(
            matches!(
                reply,
                Err(Error::Frame(
                    tidefs_canonical_frame::FrameError::DigestMismatch
                ))
            ),
            "{reply:?}"
        );
        assert!(!pool.catalog.contains_key(&vol.0));
        assert!(matches!(pool.revision(), Err(Error::WriterFenced)));
        drop(pool);
        let reader = MemberReader::open(&path, owner).unwrap();
        assert_eq!(reader.recover_root(0).unwrap().stamp, visible.unwrap());
        assert!(matches!(
            reader.recover_pool(0),
            Err(Error::Frame(
                tidefs_canonical_frame::FrameError::DigestMismatch
            ))
        ));
        assert!(fs::read(path).unwrap() == cut);
    }
    #[test]
    fn a_recoverable_but_different_volume_map_is_not_a_creation_receipt() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let mut pool =
            LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 32 * BLOCK).unwrap();
        let g = pool.revision().unwrap();
        let mut volume = pool.stage_empty_volume(id, g, BLOCK).unwrap();
        // Both the empty published map and this staged data frame verify. The
        // intended catalog says the frame is linked, but the manifest does not.
        let placement = pool
            .member
            .persist_frame(key(id, Kind::Data, 0, g), &vec![7; MAX_PAYLOAD])
            .unwrap();
        volume.chunks.insert(0, placement);
        let mut intended = pool.catalog.clone();
        intended.insert(id.0, Dataset::Volume(volume));
        assert!(matches!(
            pool.commit_dataset_using(intended, g, FreshMember::publish_root),
            Err(Error::ReadbackMismatch)
        ));
        assert!(matches!(pool.revision(), Err(Error::WriterFenced)));
        assert!(!pool.catalog.contains_key(&id.0));
        drop(pool);
        let reader = MemberReader::open(&path, owner).unwrap();
        let actual = reader.recover_pool(g.get()).unwrap();
        assert_eq!(actual.stamp().generation, g);
        assert_eq!(actual.read_volume(id, 0, 1).unwrap(), [0]);
    }

    #[test]
    fn held_barrier_reads_after_sync_and_a_refusal_fences_both_targets() {
        use std::{cell::Cell, fs, os::unix::fs::FileExt};
        let t = tempfile::tempdir().unwrap();
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let vol = DatasetId([4; 16]);
        let ns = DatasetId([5; 16]);
        for damage in [false, true] {
            let path = t.path().join(if damage { "damage" } else { "target" });
            let mut p =
                LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 48 * BLOCK).unwrap();
            p.create_volume(vol, 8192).unwrap();
            let tip = p.create_filesystem(ns).unwrap();
            assert_eq!(p.sync_directory(ns).unwrap(), tip);
            let sector = (1 + tip.generation.get() % 2) * BLOCK;
            let calls = Cell::new(0);
            let mut expected = fs::read(&path).unwrap();
            let result = p.member.sync_held(
                |file| {
                    // The last successful barrier saw two copies. Damage one only
                    // inside this sync, so a pre-sync read could not see the loss.
                    if damage {
                        file.write_all_at(&[0; FRAME_BYTES], sector)?;
                        expected[sector as usize..sector as usize + FRAME_BYTES].fill(0);
                    }
                    file.sync_all()
                },
                |view| {
                    calls.set(calls.get() + 1);
                    assert_eq!(view.stamp(), tip);
                    Err(Error::InvalidVolume)
                },
            );
            if damage {
                assert!(matches!(result, Err(Error::AmbiguousRoots)));
                assert_eq!(calls.get(), 0);
            } else {
                assert!(matches!(result, Err(Error::InvalidVolume)));
                assert_eq!(calls.get(), 1);
            }
            assert!(matches!(p.sync_directory(ns), Err(Error::WriterFenced)));
            assert!(matches!(
                volume_flush::flush(&mut p.member, vol, 8192, |_| panic!(
                    "a fenced writer cannot sync"
                )),
                Err(Error::WriterFenced)
            ));
            assert_eq!(fs::read(&path).unwrap(), expected);
            drop(p);
            let reader = MemberReader::open(&path, id).unwrap();
            assert_eq!(
                reader.recover_pool(tip.generation.get()).unwrap().stamp(),
                tip
            );
        }
    }

    #[test]
    fn lost_flush_reply_cannot_reuse_a_success_or_continue_on_the_owner() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let vol = DatasetId([4; 16]);
        let mut p = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 32 * BLOCK).unwrap();
        p.create_volume(vol, 8192).unwrap();
        drop(p);
        let mut writer = AttachedVolume::open(&path, id, vol, 0).unwrap();
        let current = writer.flush().unwrap();
        let before = std::fs::read(&path).unwrap();
        let result = volume_flush::flush(&mut writer.owner.member, vol, 8192, |f| {
            f.sync_all()?;
            Err(std::io::Error::from_raw_os_error(28))
        });
        assert!(matches!(result,Err(Error::Io(e)) if e.raw_os_error()==Some(28)));
        assert!(matches!(writer.flush(), Err(Error::WriterFenced)));
        assert!(matches!(
            writer.write(0, b"retry"),
            Err(Error::WriterFenced)
        ));
        drop(writer);
        assert_eq!(before, std::fs::read(&path).unwrap());
        let mut fresh = AttachedVolume::open(&path, id, vol, current.generation.get()).unwrap();
        assert_eq!(
            fresh.flush().unwrap().generation.get(),
            current.generation.get() + 1
        );
    }

    #[test]
    fn volume_staging_refuses_a_cursor_on_either_side_of_the_published_frontier() {
        let t = tempfile::tempdir().unwrap();
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let vol = DatasetId([4; 16]);
        for ahead in [false, true] {
            let path = t.path().join(if ahead { "gap" } else { "occupied" });
            let mut p =
                LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 48 * BLOCK).unwrap();
            p.create_volume(vol, 3 * BLOCK).unwrap();
            let tip = p.write_volume(vol, 0, b"held").unwrap();
            let before = std::fs::read(&path).unwrap();
            // Perfectly readable labels, allocation frame and map. Arithmetic
            // headroom alone admits either cursor, including the live allocator.
            let cursor = p.member.next;
            p.member.next = if ahead {
                cursor + BLOCK
            } else {
                cursor - BLOCK
            };
            assert!(matches!(
                p.write_volume(vol, 0, b"stale"),
                Err(Error::InvalidAllocation)
            ));
            p.member.next = cursor;
            assert!(matches!(
                p.write_volume(vol, 0, b"retry"),
                Err(Error::WriterFenced)
            ));
            drop(p);
            assert!(std::fs::read(&path).unwrap() == before);
            let m = MemberReader::open(&path, id).unwrap();
            let v = m.recover_pool(0).unwrap();
            assert_eq!(v.stamp(), tip);
            assert_eq!(v.read_volume(vol, 0, 4).unwrap(), b"held");
        }
    }

    #[test]
    fn before_labels_check_the_request_not_just_consistent_staging_bytes() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        // Both candidate frames and the map are valid. The write crosses a
        // frame boundary from allocated data into a hole. Only one byte is bad.
        for fault in ["prefix", "request", "suffix", "intact"] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 80 * BLOCK).unwrap();
            p.create_volume(id, BLOCK * 3).unwrap();
            let tip = p.write_volume(id, CHUNK - 8, b"original").unwrap();
            let before = std::fs::read(&path).unwrap();
            let g = p.revision().unwrap();
            let at = CHUNK - 4;
            let data = b"verified";
            let end = at + data.len() as u64;
            let mut catalog = p.catalog.clone();
            let Some(Dataset::Volume(v)) = catalog.get_mut(&id.0) else {
                panic!()
            };
            for ord in 0..=1 {
                let mut bytes = volume_piece(p.member.reader(), v, at, end, data, ord).unwrap();
                match (fault, ord) {
                    ("prefix", 0) => bytes[(at - 1) as usize] ^= 1,
                    ("request", 1) => bytes[0] ^= 1,
                    ("suffix", 1) => bytes[(end - CHUNK) as usize] ^= 1,
                    _ => (),
                };
                let f = p
                    .member
                    .persist_frame(key(id, Kind::Data, ord, g), &bytes)
                    .unwrap();
                v.chunks.insert(ord, f);
            }
            v.manifest = p
                .member
                .persist_frame(
                    key(id, Kind::Metadata, 0, g),
                    &encode_map(&p.member, id, g.get(), v.capacity, &v.chunks).unwrap(),
                )
                .unwrap();
            let mut called = false;
            let r = p.commit_using(
                catalog,
                g,
                Some(VolumeReview {
                    id,
                    offset: at,
                    input: data,
                }),
                FreshMember::persist_frame,
                |w, r, _| {
                    called = true;
                    w.publish_root(r)
                },
            );
            drop(p);
            let disk = std::fs::read(&path).unwrap();
            let l = LABEL_AREA_BYTES as usize;
            let moved = (
                before[..l] != disk[..l],
                before[before.len() - l..] != disk[disk.len() - l..],
            );
            let reader = MemberReader::open(&path, owner).unwrap();
            let view = reader.recover_pool(0).unwrap();
            if fault == "intact" {
                assert!(called && r.is_ok());
                assert_eq!(moved, (true, true));
                assert_eq!(view.read_volume(id, at, data.len()).unwrap(), data);
            } else {
                assert!(matches!(r, Err(Error::ReadbackMismatch)));
                assert_eq!(
                    (called, moved, view.stamp()),
                    (false, (false, false), tip),
                    "{fault}"
                );
                assert_eq!(
                    view.read_volume(id, CHUNK - 8, 16).unwrap(),
                    b"original\0\0\0\0\0\0\0\0"
                );
            }
        }
    }
    #[test]
    fn a_valid_map_changing_an_unrequested_ordinal_cannot_publish() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for fault in ["drop suffix", "revive prefix", "fill hole"] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 80 * BLOCK).unwrap();
            p.create_volume(id, BLOCK * 8).unwrap();
            // All placements are authentic, including this old version of the
            // prefix. The malformed candidate has a correct requested frame.
            p.write_volume(id, 0, b"history").unwrap();
            let Some(Dataset::Volume(prior)) = p.catalog.get(&id.0) else {
                unreachable!()
            };
            let retired = prior.chunks[&0];
            p.write_volume(id, 0, b"present").unwrap();
            let tip = p.write_volume(id, 6 * CHUNK, b"suffix").unwrap();
            let g = p.revision().unwrap();
            let mut catalog = p.catalog.clone();
            let Some(Dataset::Volume(target)) = catalog.get_mut(&id.0) else {
                unreachable!()
            };
            let wanted = vec![42; MAX_PAYLOAD];
            let at = 3 * CHUNK;
            let entry = p
                .member
                .persist_frame(key(id, Kind::Data, 3, g), &wanted)
                .unwrap();
            target.chunks.insert(3, entry);
            match fault {
                "drop suffix" => {
                    target.chunks.remove(&6).unwrap();
                }
                "revive prefix" => {
                    target.chunks.insert(0, retired);
                }
                _ => {
                    let unrelated = p
                        .member
                        .persist_frame(key(id, Kind::Data, 1, g), &vec![17; MAX_PAYLOAD])
                        .unwrap();
                    target.chunks.insert(1, unrelated);
                }
            }
            target.manifest = p
                .member
                .persist_frame(
                    key(id, Kind::Metadata, 0, g),
                    &encode_map(&p.member, id, g.get(), target.capacity, &target.chunks).unwrap(),
                )
                .unwrap();
            let staged = std::fs::read(&path).unwrap();
            let result = p.commit_using(
                catalog,
                g,
                Some(VolumeReview {
                    id,
                    offset: at,
                    input: &wanted,
                }),
                FreshMember::persist_frame,
                |w, r, _| w.publish_root(r),
            );
            assert!(
                matches!(result, Err(Error::InvalidVolume)),
                "accepted an out-of-range map edit ({fault}): {result:?}"
            );
            assert!(matches!(
                p.write_volume(id, at, &wanted),
                Err(Error::WriterFenced)
            ));
            drop(p);
            assert!(
                std::fs::read(&path).unwrap() == staged,
                "scope rejection appended additional metadata or labels"
            );
            let r = MemberReader::open(&path, owner).unwrap();
            let v = r.recover_pool(0).unwrap();
            assert_eq!(v.stamp(), tip);
            assert_eq!(v.read_volume(id, 0, 7).unwrap(), b"present");
            assert_eq!(v.read_volume(id, CHUNK, 1).unwrap(), [0]);
            assert_eq!(v.read_volume(id, at, 1).unwrap(), [0]);
            assert_eq!(v.read_volume(id, 6 * CHUNK, 6).unwrap(), b"suffix");
        }
    }

    #[test]
    fn a_target_write_cannot_publish_stale_peer_catalog_rows() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let fs = DatasetId([3; 16]);
        let peer = DatasetId([6; 16]);
        for fault in ["missing filesystem", "stale volume", "resized volume"] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 80 * BLOCK).unwrap();
            p.create_volume(id, BLOCK * 8).unwrap();
            p.create_filesystem(fs).unwrap();
            p.create_file(fs, b"file", b"peer filesystem").unwrap();
            p.create_volume(peer, 2 * BLOCK).unwrap();
            let stale = p.catalog[&peer.0].clone();
            let tip = p.write_volume(peer, 0, b"current peer").unwrap();
            // Corrupt only the writer's cached peer. The source and candidate
            // Rust catalogs will agree on the wrong peer; the held disk won't.
            match fault {
                "missing filesystem" => {
                    p.catalog.remove(&fs.0).unwrap();
                }
                "stale volume" => {
                    p.catalog.insert(peer.0, stale);
                }
                _ => {
                    let Some(Dataset::Volume(v)) = p.catalog.get_mut(&peer.0) else {
                        unreachable!()
                    };
                    v.capacity += BLOCK;
                }
            }
            let before = std::fs::read(&path).unwrap();
            let result = p.write_volume(id, 0, b"target");
            assert!(
                matches!(result, Err(Error::InvalidVolume)),
                "target write accepted {fault}: {result:?}"
            );
            assert!(matches!(
                p.write_volume(id, 0, b"retry"),
                Err(Error::WriterFenced)
            ));
            drop(p);
            let after = std::fs::read(&path).unwrap();
            let area = LABEL_AREA_BYTES as usize;
            assert!(
                before[..area] == after[..area]
                    && before[before.len() - area..] == after[after.len() - area..]
            );
            let r = MemberReader::open(&path, owner).unwrap();
            let v = r.recover_pool(0).unwrap();
            assert_eq!(v.stamp(), tip);
            assert_eq!(v.read_named_file(fs, b"file").unwrap(), b"peer filesystem");
            assert_eq!(v.volume_capacity(peer), Some(2 * BLOCK));
            assert_eq!(v.read_volume(peer, 0, 12).unwrap(), b"current peer");
            assert_eq!(v.read_volume(id, 0, 6).unwrap(), [0; 6]);
        }
    }

    #[test]
    fn final_label_damage_cannot_acknowledge_a_range_or_flush() {
        let t = tempfile::tempdir().unwrap();
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let vol = DatasetId([4; 16]);
        for fault in [
            "lifecycle",
            "prior-allocator",
            "range",
            "allocator",
            "predecessor",
            "source-data",
            "source-map",
        ] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 48 * BLOCK).unwrap();
            p.create_volume(vol, 3 * BLOCK).unwrap();
            p.write_volume(vol, 0, b"left of request").unwrap();
            let Some(Dataset::Volume(source)) = p.catalog.get(&vol.0) else {
                panic!("missing volume");
            };
            let source_data = source.chunks[&0].offset;
            let source_map = source.manifest.offset;
            drop(p);
            let mut export = AttachedVolume::open(&path, id, vol, 0).unwrap();
            let old = export.flush().unwrap();
            let start = export.owner.member.next;
            let retained = export.owner.member.head.unwrap().1;
            let damage = match fault {
                "lifecycle" => {
                    retained.lifecycle.offset + tidefs_canonical_frame::HEADER_BYTES as u64
                }
                "prior-allocator" => {
                    retained.allocator.offset + tidefs_canonical_frame::HEADER_BYTES as u64
                }
                "source-data" => source_data + tidefs_canonical_frame::HEADER_BYTES as u64,
                "source-map" => source_map + tidefs_canonical_frame::HEADER_BYTES as u64,
                "range" => start + 2 * BLOCK + tidefs_canonical_frame::HEADER_BYTES as u64,
                "predecessor" => (1 + old.generation.get() % 2) * BLOCK,
                _ => start + 5 * BLOCK + tidefs_canonical_frame::HEADER_BYTES as u64,
            };
            // Three chunks, including a partial first and last. The primary
            // write damages one already reviewed location outside its sector.
            let result = export.owner.write_volume_using(
                vol,
                7,
                &vec![0x52; 2 * MAX_PAYLOAD + 17],
                std::fs::File::sync_all,
                FreshMember::persist_frame,
                |w, r| w.publish_with_damage(r, damage),
            );
            if matches!(fault, "lifecycle" | "prior-allocator") {
                assert!(
                    export
                        .owner
                        .member
                        .reader()
                        .recover_pool(old.generation.get())
                        .is_err(),
                    "recovery accepted damaged {fault}"
                );
            }
            assert!(
                result.is_err(),
                "published write acknowledged with {fault} damage"
            );
            if fault == "predecessor" {
                assert!(matches!(result, Err(Error::AmbiguousRoots)));
            } else {
                assert!(matches!(
                    result,
                    Err(Error::Frame(
                        tidefs_canonical_frame::FrameError::DigestMismatch
                    ))
                ));
            }
            assert!(matches!(export.flush(), Err(Error::WriterFenced)));
            assert!(matches!(
                export.write(0, b"retry"),
                Err(Error::WriterFenced)
            ));
            drop(export);
            let r = MemberReader::open(&path, id).unwrap();
            assert_eq!(
                r.retained_roots(0)
                    .unwrap()
                    .records
                    .last()
                    .unwrap()
                    .root
                    .stamp
                    .generation
                    .get(),
                old.generation.get() + 1
            );
        }
    }

    #[test]
    fn allocator_append_damage_is_refused_before_either_root_label_changes() {
        use std::{fs, os::unix::fs::FileExt};
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let vol = DatasetId([4; 16]);
        // Damage a first or last staged data frame, or the new map that
        // would select them. All three are below the direct catalog root.
        for damaged in [0, 2, 3] {
            let path = t.path().join(format!("member-{damaged}"));
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 48).unwrap();
            p.create_volume(vol, BLOCK * 3).unwrap();
            let old = p.write_volume(vol, 0, b"before").unwrap();
            let first = p.member.next;
            let before = fs::read(&path).unwrap();
            let result = p.write_volume_using(
                vol,
                0,
                &vec![23; 2 * MAX_PAYLOAD + 37],
                fs::File::sync_all,
                |w, k, b| {
                    let a = w.persist_frame(k, b)?;
                    assert_eq!(a.offset, first + 5 * BLOCK);
                    w.member.file.write_all_at(
                        b"!",
                        first + damaged * BLOCK + tidefs_canonical_frame::HEADER_BYTES as u64,
                    )?;
                    w.member.file.sync_all()?;
                    Ok(a)
                },
                FreshMember::publish_root,
            );
            assert!(
                matches!(
                    result,
                    Err(Error::Frame(
                        tidefs_canonical_frame::FrameError::DigestMismatch
                    ))
                ),
                "slot {damaged}: {result:?}"
            );
            assert_eq!(p.member.head.unwrap().0, old);
            assert!(matches!(
                p.write_volume(vol, 0, b"retry"),
                Err(Error::WriterFenced)
            ));
            drop(p);
            let after = fs::read(&path).unwrap();
            assert!(before[..first as usize] == after[..first as usize]);
            let stop = (first + 6 * BLOCK) as usize;
            assert!(before[stop..] == after[stop..]);
            let r = MemberReader::open(&path, owner).unwrap();
            let view = r.recover_pool(old.generation.get()).unwrap();
            assert_eq!(view.stamp(), old);
            assert_eq!(view.read_volume(vol, 0, 6).unwrap(), b"before");
            assert_eq!(view.read_volume(vol, CHUNK, 6).unwrap(), [0; 6]);
        }
    }

    #[test]
    fn a_late_data_append_cannot_publish_over_an_earlier_damaged_chunk() {
        use std::{fs, os::unix::fs::FileExt};
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let vol = DatasetId([4; 16]);
        // Both prior receipts must survive the third write; the third slot
        // itself was synchronously reread by write_prepared.
        for damaged in [0, 1] {
            let path = t.path().join(format!("member-{damaged}"));
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 48).unwrap();
            p.create_volume(vol, BLOCK * 3).unwrap();
            let old = p.write_volume(vol, 0, b"before").unwrap();
            let first = p.member.next;
            let before = fs::read(&path).unwrap();
            let mut writes = 0;
            let result = p.write_volume_using(
                vol,
                0,
                &vec![23; 2 * MAX_PAYLOAD + 37],
                |file| {
                    writes += 1;
                    if writes == 3 {
                        // A later operation also dirties an already verified slot.
                        // All three syncs & individual frame readbacks still succeed.
                        file.write_all_at(
                            b"!",
                            first + damaged * BLOCK + tidefs_canonical_frame::HEADER_BYTES as u64,
                        )?;
                    }
                    file.sync_all()
                },
                FreshMember::persist_frame,
                FreshMember::publish_root,
            );
            assert!(matches!(
                result,
                Err(Error::Frame(
                    tidefs_canonical_frame::FrameError::DigestMismatch
                ))
            ));
            assert_eq!(writes, 3);
            assert_eq!(
                p.member.next,
                first + 3 * BLOCK,
                "the manifest must not be staged"
            );
            assert!(matches!(
                p.write_volume(vol, 0, b"retry"),
                Err(Error::WriterFenced)
            ));
            drop(p);
            let after = fs::read(&path).unwrap();
            assert!(before[..first as usize] == after[..first as usize]);
            let stop = (first + 3 * BLOCK) as usize;
            assert!(before[stop..] == after[stop..]);
            let r = MemberReader::open(&path, owner).unwrap();
            let view = r.recover_pool(old.generation.get()).unwrap();
            assert_eq!(view.stamp(), old);
            assert_eq!(view.read_volume(vol, 0, 6).unwrap(), b"before");
            assert_eq!(view.read_volume(vol, CHUNK, 6).unwrap(), [0; 6]);
        }
    }

    #[test]
    fn volume_rewrite_refuses_stale_current_chunk_or_hole_before_staging() {
        let t = tempfile::tempdir().unwrap();
        let member = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for fault in [
            "stale-map",
            "stale-touched",
            "stale-untouched",
            "false-hole",
            "ordinal",
            "member",
            "alias",
            "size",
        ] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, member, 2 * LABEL_AREA_BYTES + BLOCK * 56).unwrap();
            // Ends with a short last chunk; the middle chunk stays sparse.
            let cap = BLOCK * 2;
            p.create_volume(id, cap).unwrap();
            p.write_volume(id, 0, b"retired").unwrap();
            let Some(Dataset::Volume(prior)) = p.catalog.get(&id.0).cloned() else {
                unreachable!()
            };
            p.write_volume(id, 0, b"current").unwrap();
            let head = p.write_volume(id, cap - 4, b"tail").unwrap();
            let Some(Dataset::Volume(v)) = p.catalog.get_mut(&id.0) else {
                unreachable!()
            };
            let start = if fault == "stale-untouched" {
                cap - 4
            } else {
                1
            };
            match fault {
                "stale-map" => *v = prior,
                "stale-touched" | "stale-untouched" => {
                    v.chunks.insert(0, prior.chunks[&0]);
                }
                "false-hole" => {
                    v.chunks.remove(&0);
                }
                "ordinal" => v.chunks.get_mut(&0).unwrap().frame.key.ordinal = 1,
                "member" => v.chunks.get_mut(&2).unwrap().identity.member[0] ^= 1,
                "alias" => v.chunks.get_mut(&2).unwrap().offset = v.chunks[&0].offset,
                "size" => v.chunks.get_mut(&2).unwrap().frame.payload_len -= 1,
                _ => unreachable!(),
            }
            let before = std::fs::read(&path).unwrap();
            assert!(
                matches!(
                    p.write_volume(id, start, b"!"),
                    Err(Error::InvalidVolume | Error::InvalidAllocation)
                ),
                "{fault}"
            );
            assert!(matches!(
                p.write_volume(id, start, b"!"),
                Err(Error::WriterFenced)
            ));
            drop(p);
            assert!(
                std::fs::read(&path).unwrap() == before,
                "{fault} wrote the member"
            );
            let reader = MemberReader::open(&path, member).unwrap();
            let view = reader.recover_pool(head.generation.get()).unwrap();
            assert_eq!(view.stamp(), head);
            assert_eq!(view.read_volume(id, 0, 7).unwrap(), b"current");
            assert_eq!(view.read_volume(id, CHUNK, 6).unwrap(), [0; 6]);
            assert_eq!(view.read_volume(id, cap - 4, 4).unwrap(), b"tail");
        }
    }

    #[test]
    fn an_unrelated_file_edit_cannot_republish_a_misbound_catalog_manifest() {
        let t = tempfile::tempdir().unwrap();
        let member = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let fs = DatasetId([2; 16]);
        let vol = DatasetId([4; 16]);
        let other = DatasetId([6; 16]);
        for fault in [
            "volume-as-filesystem",
            "filesystem-as-volume",
            "volume-owner",
            "volume-capacity",
            "member",
            "pool-as-dataset",
            "aliased",
            "label-slot",
            "future",
        ] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, member, 2 * LABEL_AREA_BYTES + BLOCK * 52).unwrap();
            p.create_filesystem(fs).unwrap();
            p.create_volume(vol, BLOCK).unwrap();
            p.write_volume(vol, 0, b"volume bytes").unwrap();
            p.create_filesystem(other).unwrap();
            p.create_file(other, b"unrelated", b"other bytes").unwrap();
            let old = p.create_file(fs, b"kept", b"old").unwrap();
            let Some(Dataset::Filesystem(s)) = p.catalog.get(&other.0) else {
                unreachable!()
            };
            let fsroot = s.manifest;
            let Some(Dataset::Volume(v)) = p.catalog.get_mut(&vol.0) else {
                unreachable!()
            };
            match fault {
                "filesystem-as-volume" => v.manifest = fsroot,
                "volume-owner" => v.manifest.frame.key.dataset = fs,
                "volume-capacity" => v.capacity += 1,
                "member" => v.manifest.identity.member[0] ^= 1,
                "label-slot" => v.manifest.offset = 0,
                "future" => v.manifest.frame.key.version = old.generation.get() + 2,
                "pool-as-dataset" => {
                    let item = p.catalog.remove(&vol.0).unwrap();
                    p.catalog.insert(member.pool, item);
                }
                "volume-as-filesystem" | "aliased" => {
                    let volume = v.manifest;
                    let Some(Dataset::Filesystem(s)) = p.catalog.get_mut(&other.0) else {
                        unreachable!()
                    };
                    if fault == "aliased" {
                        s.manifest.offset = volume.offset;
                    } else {
                        s.manifest = volume;
                    }
                }
                _ => unreachable!(),
            }
            // No write at the catalog boundary, even for the last row. An
            // ordinary edit can stage dependencies but cannot publish them.
            let next = p.member.next;
            assert!(
                p.commit(p.catalog.clone(), p.revision().unwrap()).is_err(),
                "{fault}"
            );
            assert_eq!(p.member.next, next);
            assert!(p.set_file_contents(fs, b"kept", b"new").is_err(), "{fault}");
            drop(p);
            let reader = MemberReader::open(&path, member).unwrap();
            let view = reader.recover_pool(old.generation.get()).unwrap();
            assert_eq!(view.stamp(), old);
            assert_eq!(view.read_named_file(fs, b"kept").unwrap(), b"old");
            assert_eq!(view.read_volume(vol, 0, 12).unwrap(), b"volume bytes");
            assert_eq!(
                view.read_named_file(other, b"unrelated").unwrap(),
                b"other bytes"
            );
        }
    }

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
        let fail = p.commit_using(
            changed,
            rev,
            None,
            |writer, key, payload| {
                let mut image = [0; FRAME_BYTES];
                let placement = writer.prepare_image(key, payload, &mut image)?;
                lost = Some((placement, payload.to_vec()));
                writer.write_prepared(placement, &image, |file| {
                    file.sync_all()?;
                    Err(std::io::Error::other("lost allocator flush reply"))
                })
            },
            |w, r, _| w.publish_root(r),
        );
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
                .persist_frame(PoolTree::Allocator.key(id.pool, g), &{
                    let offset = LABEL_AREA_BYTES + start * BLOCK;
                    let mut row = offset.to_le_bytes().to_vec();
                    row.extend_from_slice(&(size - LABEL_AREA_BYTES - offset).to_le_bytes());
                    Tree::Free.encode(&row).unwrap()
                })
                .unwrap();
            let chunks = BTreeMap::from([(0, expected)]);
            let manifest = w
                .persist_frame(key(vol, Kind::Metadata, 0, g), &{
                    // Deliberately point FORWARD past the allocator frontier;
                    // do not pass through the production map writer.
                    let mut rows = Vec::new();
                    volume_map_row::append(&mut rows, 0, &expected);
                    Tree::Volume.encode(&rows).unwrap()
                })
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
                    &encode_catalog(&w, g, &volumes).unwrap(),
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
