// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Single-member, bounded leaf profile. Append-only members grow at the frontier; reclaimable members can reuse
//! verified unreferenced slots. Immutable volume snapshots are lifecycle roots, not intents.
use crate::leaf::{decode_ref, encode_ref, push_ref, u64_at, EncodeLeaf, Tree};
use crate::receipt::JoinedMember;
use crate::{
    Error, FramePlacement, FreshMember, MemberIdentity, MemberReader, PoolTree, RecoveredRoot,
    RootExpectation, RootSet, RootStamp, BLOCK, LABEL_AREA_BYTES,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
    ops::Range,
    os::unix::fs::FileExt,
    path::Path,
    sync::Arc,
};
use tidefs_canonical_frame::{DatasetId, FrameKey, Kind, FRAME_BYTES, MAX_PAYLOAD};

#[path = "slot_pressure.rs"]
mod slot_pressure;
#[path = "volume_relocate.rs"]
mod volume_relocate;
pub use slot_pressure::{
    NodeJobAction, NodeJobControl, NodeReclaimState, NodeReclaimStatus, ReclaimWorker,
};

#[path = "volume_pack.rs"]
mod volume_pack;
pub(crate) use volume_pack::{InstalledPrefix, PackMirrorCut};
pub use volume_pack::{PackBatch, PackReceipt, PackedVolume, VolumePackPlan};

#[path = "mount_selection.rs"]
mod mount_selection;
#[path = "retired_inventory.rs"]
mod retired_inventory;
use retired_inventory::Retirements;
pub use retired_inventory::{PoolInventory, RetiredKind, Retirement};
#[derive(Clone, Copy)]
enum CatalogUse {
    Ordinary,
    VerifyRetirements,
    PinReadOnlyCatalog,
    VerifyFilesystemBinding,
}
#[path = "volume_intent.rs"]
mod volume_intent;
#[path = "volume_map.rs"]
mod volume_map;
use volume_map::MapEdit;
#[path = "volume_snapshot.rs"]
mod volume_snapshot;
use volume_snapshot::Snapshots;
#[path = "volume_projection.rs"]
mod volume_projection;
pub use volume_projection::{VolumeChunk, VolumeProjection};

#[path = "filesystem_binding.rs"]
mod filesystem_binding;
use filesystem_binding::Enrollment;
pub use filesystem_binding::{
    FileEdit, FilesystemApplyCursor, FilesystemBinding, FilesystemRenameStamp, FilesystemVoterMember,
};

#[path = "namespace.rs"]
mod namespace;
#[path = "volume_resize.rs"]
mod volume_resize;
#[path = "volume_usage.rs"]
mod volume_usage;
pub use namespace::{
    AttachedNamespace, DirectoryEntries, FileHandle, FileRegion, NamedFile, ReadOnlyNamespace,
    RenameMode,
};
use namespace::{Filesystem, OpenFiles};

// Catalog, lifecycle and allocator each occupy one frame on initial publication.
const GENESIS_FRAMES: u64 = 3;
use tidefs_canonical_frame::volume_wire::{self, key, CHUNK};
const MAX_IO: usize = 128 * 1024;
type Catalog = BTreeMap<[u8; 16], Dataset>;
/// Dataset type and logical geometry. Volume capacity is not allocated space.
#[derive(Clone, Copy, Eq, PartialEq)]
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

impl Dataset {
    fn spec(&self) -> DatasetSpec {
        match self {
            Self::Filesystem(_) => DatasetSpec::Filesystem,
            Self::Volume(v) => DatasetSpec::Volume {
                capacity: v.capacity,
            },
        }
    }
    fn is_empty(&self) -> bool {
        match self {
            Self::Filesystem(fs) => fs.is_empty(),
            Self::Volume(v) => v.chunks.is_empty(),
        }
    }
}

#[derive(Clone)]
struct Volume {
    capacity: u64,
    manifest: FramePlacement,
    chunks: BTreeMap<u64, FramePlacement>,
    pages: volume_map::Pages,
}

// The frontends supply byte ranges. Only the storage service decides what to
// keep, stage or unmap, and whether a successor root is necessary.
#[derive(Clone, Copy)]
enum VolumeUpdate<'a> {
    Write(&'a [u8]),
    Zero(usize),
    Discard(usize),
}
impl VolumeUpdate<'_> {
    fn len(self) -> usize {
        match self {
            Self::Write(data) => data.len(),
            Self::Zero(len) | Self::Discard(len) => len,
        }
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
    volume_wire::chunk_len(capacity, ordinal).ok_or(Error::InvalidVolume)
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
fn catalog_row(id: &[u8; 16], dataset: &Dataset) -> [u8; Tree::Catalog.stride()] {
    let (tag, capacity, manifest) = match dataset {
        Dataset::Volume(v) => (2u64, v.capacity, &v.manifest),
        Dataset::Filesystem(fs) => (1u64, 0, &fs.manifest),
    };
    let mut row = [0; Tree::Catalog.stride()];
    row[..8].copy_from_slice(&tag.to_le_bytes());
    row[8..24].copy_from_slice(id);
    row[24..32].copy_from_slice(&capacity.to_le_bytes());
    row[32..].copy_from_slice(&encode_ref(manifest));
    row
}

fn encode_catalog(catalog: &Catalog) -> Result<Vec<u8>, Error> {
    let header = Tree::Catalog.header(catalog.len())?;
    let mut out = Vec::with_capacity(header.len() + catalog.len() * Tree::Catalog.stride());
    out.extend_from_slice(&header);
    for (id, dataset) in catalog {
        out.extend_from_slice(&catalog_row(id, dataset));
    }
    Ok(out)
}

fn catalog_matches(catalog: &Catalog, bytes: &[u8]) -> Result<bool, Error> {
    let header = Tree::Catalog.header(catalog.len())?;
    let Some(rows) = bytes.strip_prefix(header.as_slice()) else {
        return Ok(false);
    };
    Ok(rows.len() == catalog.len() * Tree::Catalog.stride()
        && rows
            .chunks_exact(Tree::Catalog.stride())
            .zip(catalog)
            .all(|(row, (id, dataset))| row == catalog_row(id, dataset)))
}
fn encode_allocator(start: u64, layout: crate::Layout) -> Result<Vec<u8>, Error> {
    use tidefs_canonical_frame::leaf_wire::{append_suffix, APPEND_SUFFIX_BYTES};
    append_suffix(start, layout.backup(), &mut [0; APPEND_SUFFIX_BYTES])
        .map(<[u8]>::to_vec)
        .ok_or(if start > layout.backup() { Error::NoSpace } else { Error::InvalidAllocation })
}
fn free_start(reader: &MemberReader, root: RecoveredRoot) -> Result<u64, Error> {
    let bytes = reader.read_frame(&root.roots.allocator)?;
    let mut rows = Tree::Free.rows(&bytes)?;
    if let Some(row) = rows.next() {
        let start = u64_at(row, 0);
        let len = u64_at(row, 8);
        if rows.next().is_some() {
            return Err(Error::InvalidAllocation);
        }
        if !include!("allocator_span_matches.inc") {
            return Err(Error::InvalidAllocatorSuffix {
                generation: root.stamp.generation,
                start,
                bytes: len,
            });
        }
        Ok(start)
    } else {
        Ok(reader.layout.backup())
    }
}

/// Space accounting for the current byte image, not authorization to take ownership.
#[derive(Clone, Copy, Debug)]
pub struct AppendRecovery {
    /// Includes gaps before the last nonzero byte in the committed free suffix.
    pub abandoned_prefix_bytes: u64,
    /// None if the changed allocator cannot itself fit. Some(0) is a full
    /// member whose takeover does not need another free frame afterwards.
    pub post_takeover_append_bytes: Option<u64>,
}

/// Facts about one dataset at a verified root, not a provisioning request.
#[derive(Clone, Copy, Debug)]
pub enum DatasetInventory {
    Filesystem {
        names: u64,
        files: u64,
        logical_bytes: u64,
    },
    Volume {
        capacity: u64,
        mapped_bytes: u64,
        hole_bytes: u64,
    },
}

/// The verified live view is tied to the reader that supplied it. Do not mix
/// a recovered map with a file opened for another member or generation.
pub struct PoolView<'a> {
    filesystem_binding: Option<Enrollment>,
    snapshots: Snapshots,
    missing_root_copies: Option<u8>,
    pairs: [crate::RootPair; 2],
    reader: &'a MemberReader,
    root: RecoveredRoot,
    first_free: u64,
    catalog: Catalog,
    read_only_catalog: Option<Vec<u8>>,
}
impl PoolView<'_> {
    // Selection in a verified mixed catalog is not writable admission.
    fn live_volume(&self, id: DatasetId, retired: &Retirements) -> Result<&Volume, Error> {
        if let Some(record) = retired.get(&id.0) {
            return Err(record.refusal(id));
        }
        mount_selection::volume(&self.catalog, id)
    }

    // Recovery already checked both catalogs and the parent/child relation.
    // Compare every previous ID. New IDs and changes to live contents are OK.
    fn check_live_successor(&self, catalog: &Catalog, current: NonZeroU64) -> Result<(), Error> {
        for (id, prior) in &self.catalog {
            let next = catalog.get(id);
            if !include!("live_catalog.inc") {
                return Err(Error::LiveDatasetDiscontinuity {
                    dataset: DatasetId(*id),
                    previous: self.stamp().generation,
                    current,
                });
            }
        }
        Ok(())
    }
    /// Even and odd root pairs, observed while verifying this view, without repair.
    pub fn root_pairs(&self) -> [crate::RootPair; 2] {
        self.pairs
    }
    /// Number of descriptor copies missing at this verified root. None means
    /// a pair contains two valid generations: descriptor repair cannot proceed.
    /// A shared reader does not establish write custody.
    pub fn missing_root_copies(&self) -> Option<u8> {
        self.missing_root_copies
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
        self.catalog
            .iter()
            .map(|(id, d)| (DatasetId(*id), d.spec()))
    }
    /// Current linked files and logical volume coverage, not physical usage.
    /// Recovery has verified name-to-inode coverage, volume extents and file data.
    pub fn dataset_inventory(
        &self,
    ) -> impl ExactSizeIterator<Item = (DatasetId, DatasetInventory)> + '_ {
        self.catalog.iter().map(|(id, d)| {
            let row = match d {
                Dataset::Filesystem(fs) => fs.inventory(),
                Dataset::Volume(volume) => volume_usage::inventory(volume),
            };
            (DatasetId(*id), row)
        })
    }
    /// Committed suffix size, not writable admission or post-crash reuse authority.
    pub fn remaining_append_bytes(&self) -> u64 {
        self.reader.layout.backup() - self.first_free
    }
    /// Scan the committed free suffix without publishing a takeover or changing the member.
    pub fn inspect_append_recovery(&self) -> Result<AppendRecovery, Error> {
        self.append_frontier().map(|(_, budget)| budget)
    }
    fn append_frontier(&self) -> Result<(u64, AppendRecovery), Error> {
        append_frontier(self.reader, self.first_free)
    }
    pub fn volume_capacity(&self, id: DatasetId) -> Option<u64> {
        match self.catalog.get(&id.0)? {
            Dataset::Volume(v) => Some(v.capacity),
            _ => None,
        }
    }
    pub fn read_volume(&self, id: DatasetId, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        read_published_range(self.reader, self.root, &self.catalog, id, offset, len)
    }
}

/// The selected catalog binds the volume's capacity and manifest. Authenticated
/// bytes must agree with the cache before an absent entry can supply zeros.
fn read_published_range(
    reader: &MemberReader,
    root: RecoveredRoot,
    catalog: &Catalog,
    id: DatasetId,
    offset: u64,
    len: usize,
) -> Result<Vec<u8>, Error> {
    let Some(Dataset::Volume(v)) = catalog.get(&id.0) else {
        return Err(Error::VolumeNotFound);
    };
    read_bound_range(reader, root, |bytes| catalog_matches(catalog, bytes), v, offset, len)
}
// Check the full catalog, including rows outside this volume, then verify the
// map before serving a hole or following a data placement. Compare with
// either the live ordered rows or the exact bytes pinned by a shared reader.
fn read_bound_range(
    reader: &MemberReader,
    root: RecoveredRoot,
    matches_catalog: impl FnOnce(&[u8]) -> Result<bool, Error>,
    v: &Volume,
    offset: u64,
    len: usize,
) -> Result<Vec<u8>, Error> {
    let end = range(v.capacity, offset, len)?;
    verify_read_binding(reader, root, matches_catalog, v, offset, end)?;
    read_data(v.capacity, offset, len, |q, piece, out| {
        append_member_piece(reader, v.chunks.get(&q), piece, out)
    })
}
fn verify_read_binding(
    reader: &MemberReader,
    root: RecoveredRoot,
    matches_catalog: impl FnOnce(&[u8]) -> Result<bool, Error>,
    v: &Volume,
    offset: u64,
    end: u64,
) -> Result<(), Error> {
    let mut buffer = [0; 2 * FRAME_BYTES];
    let (catalog_matches, manifest) =
        match reader.read_adjacent_append_frames(&root.roots.catalog, &v.manifest, &mut buffer) {
            Some((catalog, manifest)) => (matches_catalog(catalog)?, Some(manifest)),
            None => (reader.with_frame(&root.roots.catalog, matches_catalog)??, None),
        };
    if !include!("volume_read_binding.inc") {
        return Err(Error::InvalidVolume);
    }
    Ok(())
}
fn read_data<E: From<Error>>(
    capacity: u64,
    offset: u64,
    len: usize,
    mut fetch: impl FnMut(u64, Range<usize>, &mut Vec<u8>) -> Result<bool, E>,
) -> Result<Vec<u8>, E> {
    let end = range(capacity, offset, len)?;
    include!("volume_range.inc")
}

fn append_piece(out: &mut Vec<u8>, bytes: &[u8], piece: Range<usize>) -> Result<bool, Error> {
    out.extend_from_slice(bytes.get(piece).ok_or(Error::InvalidVolume)?);
    Ok(true)
}

fn append_member_piece(
    reader: &MemberReader,
    place: Option<&FramePlacement>,
    piece: Range<usize>,
    out: &mut Vec<u8>,
) -> Result<bool, Error> {
    let Some(place) = place else {
        return Ok(false);
    };
    reader.with_frame(place, |bytes| append_piece(out, bytes, piece))?
}

#[derive(Default)]
struct Retained {
    // Set by the shared volume walker for both catalogs and all captured maps.
    external: u16,
    places: BTreeMap<u64, FramePlacement>,
    identities: BTreeMap<FrameKey, ([u8; 32], u32)>,
}
impl Retained {
    // Checked graph construction names the exact data sectors, independent of
    // allocation order. Read a bounded span of nearby sectors at once. We never
    // use or authenticate intervening bytes, and on an I/O failure retry only
    // the named sectors: a free/corrupt sector cannot veto an unrelated edit.
    fn verify_frames(&self, reader: &MemberReader, data_only: bool) -> Result<(), Error> {
        debug_assert!(
            reader.layout.format == crate::MemberFormat::Replayable && !reader.replay_frames
        );
        let mut images = reader
            .frame_images
            .lock()
            .map_err(|_| Error::WriterFenced)?;
        // Drop templates for unreferenced placements before allowing new
        // ones. This never contributes to the allocator's live mark.
        images
            .slots
            .retain(|at, (prior, _)| self.places.get(at) == Some(prior));
        const SPAN: usize = 64;
        let wanted = |p: &FramePlacement| !data_only || p.frame.key.kind == Kind::Data;
        let mut frames = self.places.values().filter(|p| wanted(p)).peekable();
        let mut bytes = Vec::new();
        while let Some(first) = frames.next() {
            let mut last = first.offset;
            while let Some(p) = frames.peek() {
                if p.offset - first.offset >= SPAN as u64 * BLOCK || p.offset - last > 4 * BLOCK {
                    break;
                }
                last = p.offset;
                frames.next();
            }
            bytes.resize((last - first.offset) as usize + FRAME_BYTES, 0);
            let read = reader.file.read_exact_at(&mut bytes, first.offset);
            for (_, p) in self.places.range(first.offset..=last) {
                if !wanted(p) {
                    continue;
                }
                reader.check_placement(p)?;
                if read.is_err() {
                    reader.verify_frame(p)?;
                } else {
                    let at = (p.offset - first.offset) as usize;
                    images.verify(p, &bytes[at..at + FRAME_BYTES])?;
                }
            }
        }
        Ok(())
    }
}

struct Walk<'a> {
    reader: &'a MemberReader,
    frontier: u64,
    seen: BTreeSet<u64>,
    previous: &'a BTreeSet<u64>,
    generation: NonZeroU64,
    previous_frontier: u64,
    retained: &'a mut Retained,
    defer_data: bool,
}

// Only a voter check can consume the mark as a verification checklist.
// An allocator always receives the full set of retained placements.
enum WalkGoal<'a> {
    Mark(CatalogUse, &'a mut Retained),
    Voter(&'a Enrollment, filesystem_binding::VoterCheck<'a>),
}

// Only an exact full-placement hit can skip the verification of local data.
fn reuse_retained_slot(
    generation: NonZeroU64,
    prior: &FramePlacement,
    p: &FramePlacement,
) -> Result<bool, Error> {
    include!("read_shared_frame.inc")
}

impl Walk<'_> {
    fn live(&mut self, p: FramePlacement) -> Result<bool, Error> {
        if p.offset >= self.frontier || !self.reader.layout.accepts(&p) {
            return Err(Error::InvalidAllocation);
        }
        if !include!("prior_slot.inc") {
            return Err(Error::UnretainedPrefixSlot {
                generation: self.generation,
                offset: p.offset,
                previous: self.previous_frontier,
            });
        }
        if !self.seen.insert(p.offset) {
            return Err(Error::InvalidAllocation);
        }
        use std::collections::btree_map::Entry;
        match self.retained.places.entry(p.offset) {
            Entry::Occupied(prior) => return reuse_retained_slot(self.generation, prior.get(), &p),
            Entry::Vacant(slot) => {
                slot.insert(p);
            }
        }
        // Exact repeats already passed this check when the slot was first bound.
        self.logical(p)?;
        Ok(true)
    }
    fn verify_local_data(&mut self, p: FramePlacement) -> Result<(), Error> {
        include!("verify_shared_data.inc")
    }

    fn logical(&mut self, p: FramePlacement) -> Result<(), Error> {
        use std::collections::btree_map::Entry;
        let contents = (p.frame.digest, p.frame.payload_len);
        match self.retained.identities.entry(p.frame.key) {
            Entry::Occupied(prior) => include!("logical_binding.inc"),
            Entry::Vacant(slot) => {
                slot.insert(contents);
                Ok(())
            }
        }
    }
    fn catalog(
        &mut self,
        root: RecoveredRoot,
        usage: CatalogUse,
    ) -> Result<(Catalog, Retirements, Vec<u8>), Error> {
        for p in root.roots.refs() {
            self.live(p)?;
        }
        let bytes = self.reader.read_frame(&root.roots.catalog)?;
        let mut datasets = Catalog::new();
        let mut records = Retirements::new();
        let mut last = None;
        for row in Tree::Catalog.rows(&bytes)? {
            let tag = u64_at(row, 0);
            let id = DatasetId(row[8..24].try_into().unwrap());
            if id.0 == self.reader.identity.pool || last.is_some_and(|k| k >= id.0) {
                return Err(Error::InvalidVolume);
            }
            last = Some(id.0);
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
                _ => {
                    let record = Retirement::decode(tag, row, revision)?;
                    if let CatalogUse::Ordinary = usage {
                        return Err(record.refusal(id));
                    }
                    records.insert(id.0, record);
                    continue;
                }
            };
            datasets.insert(id.0, dataset);
        }
        Ok((datasets, records, bytes))
    }
}
impl FreshMember {
    // Descriptor policy and graph walking must see the same post-sync scan.
    pub(crate) fn checked_pool_view(
        &self,
        check: impl FnOnce(&crate::root::RetainedRoots, RecoveredRoot) -> Result<(), Error>,
    ) -> Result<PoolView<'_>, Error> {
        self.checked_pool_view_marked(check, &mut Retained::default())
    }

    fn checked_pool_view_marked(
        &self,
        check: impl FnOnce(&crate::root::RetainedRoots, RecoveredRoot) -> Result<(), Error>,
        retained: &mut Retained,
    ) -> Result<PoolView<'_>, Error> {
        include!("held_pool_view.inc")
    }
}
impl MemberReader {
    /// Validate every retained root, including its transitive volume data. A
    /// later descriptor cannot declare the predecessor's allocations free.
    pub fn recover_pool(
        &self,
        expectation: impl Into<RootExpectation>,
    ) -> Result<PoolView<'_>, Error> {
        self.inspect_pool(expectation.into()).map(|(_, view)| view)
    }
    // Return the same scan for the writer's repair plan. The optional digest
    // confirms the tip of this verified view; it never chooses the tip.
    fn inspect_pool(
        &self,
        expectation: RootExpectation,
    ) -> Result<(crate::root::RetainedRoots, PoolView<'_>), Error> {
        self.inspect_catalog(expectation, CatalogUse::Ordinary)
            .map(|(scan, view, _)| (scan, view))
    }
    fn inspect_catalog(
        &self,
        expectation: RootExpectation,
        usage: CatalogUse,
    ) -> Result<(crate::root::RetainedRoots, PoolView<'_>, Retirements), Error> {
        let scanned = self.retained_roots(expectation.minimum_generation)?;
        let (view, records) = self.walk_retained(&scanned, usage)?;
        if self.replay_frames && volume_intent::Batch::read(self, view.stamp(), false)?.is_some() {
            return Err(Error::VolumeIntentNeedsReplay);
        }
        expectation.confirm(view.stamp())?;
        Ok((scanned, view, records))
    }
    fn verify_retained(&self, scanned: &crate::root::RetainedRoots) -> Result<PoolView<'_>, Error> {
        self.walk_retained(scanned, CatalogUse::Ordinary)
            .map(|(view, _)| view)
    }
    fn walk_retained(
        &self,
        scanned: &crate::root::RetainedRoots,
        usage: CatalogUse,
    ) -> Result<(PoolView<'_>, Retirements), Error> {
        self.walk_marked(scanned, usage, &mut Retained::default())
    }
    fn walk_marked(
        &self,
        scanned: &crate::root::RetainedRoots,
        usage: CatalogUse,
        retained: &mut Retained,
    ) -> Result<(PoolView<'_>, Retirements), Error> {
        // A retained mark is output only. Never reuse an earlier walk's
        // frame verifications, even when both descriptors have the same tip.
        *retained = Retained::default();
        self.walk_for(scanned, WalkGoal::Mark(usage, retained))
    }

    fn walk_for(
        &self,
        scanned: &crate::root::RetainedRoots,
        goal: WalkGoal<'_>,
    ) -> Result<(PoolView<'_>, Retirements), Error> {
        let mut retained = Retained::default();
        let (usage, defer_data) = match &goal {
            // Only a settled replayable owner can verify data in spans.
            WalkGoal::Mark(usage, _) => (
                *usage,
                self.layout.format == crate::MemberFormat::Replayable && !self.replay_frames,
            ),
            WalkGoal::Voter(_, _) => (CatalogUse::VerifyFilesystemBinding, true),
        };
        let mut retired = Retirements::new();
        let mut frontier = LABEL_AREA_BYTES;
        let mut previous = BTreeSet::new();
        let mut view: Option<PoolView<'_>> = None;
        for &root in &scanned.roots {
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
                generation: root.stamp.generation,
                retained: &mut retained,
                defer_data,
            };
            let (catalog, mut records, bytes) = walk.catalog(root, usage)?;
            let read_only_catalog = (matches!(usage, CatalogUse::PinReadOnlyCatalog)
                && scanned.roots.last() == Some(&root)).then_some(bytes);
            if let Some(prior) = &view {
                retired_inventory::check_successor(
                    prior,
                    &retired,
                    &catalog,
                    &mut records,
                    root,
                    start,
                )?;
            }
            let lifecycle = self.read_frame(&root.roots.lifecycle)?;
            let filesystem_binding = filesystem_binding::read(&lifecycle)?;
            let snapshots = if let Some(binding) = filesystem_binding {
                if !matches!(usage, CatalogUse::VerifyFilesystemBinding) {
                    return Err(Error::FilesystemVoterBound);
                }
                filesystem_binding::verify_root(
                    self,
                    root,
                    &catalog,
                    &records,
                    view.as_ref(),
                    binding,
                )?;
                Snapshots::new()
            } else {
                if view
                    .as_ref()
                    .is_some_and(|prior| prior.filesystem_binding.is_some())
                {
                    return Err(Error::FilesystemBindingMismatch);
                }
                walk.snapshots(root, &catalog, view.as_ref(), &lifecycle)?
            };
            retired = records;
            previous = walk.seen;
            frontier = start;
            view = Some(PoolView {
                filesystem_binding,
                snapshots,
                missing_root_copies: scanned.missing_copies(),
                pairs: scanned.pairs,
                reader: self,
                root,
                first_free: start,
                catalog,
                read_only_catalog,
            });
        }
        let view = view.ok_or(Error::NoPublishedRoot)?;
        match goal {
            WalkGoal::Mark(_, output) => {
                if defer_data {
                    retained.verify_frames(self, true)?;
                }
                *output = retained;
            }
            WalkGoal::Voter(selected, check) => selected.verify_voter(&view, retained, check)?,
        }
        Ok((view, retired))
    }
}

// A successor is built from the recovered catalog, not the attachment's
// lookup cache. The only other constructor is the initial empty pool.
struct PoolEdit {
    retained: Option<Arc<Retained>>,
    generation: NonZeroU64,
    catalog: Catalog,
}
/// Writer for a newly created or exclusively imported local pool. Only this typed transaction path
/// establishes the leaf/allocator invariants checked by `recover_pool`.
pub struct LocalPool {
    member: JoinedMember,
    catalog: Catalog,
    handles: OpenFiles,
    pressure: Option<slot_pressure::Pressure>,
    intent: Option<volume_intent::Batch>,
    edit_source: Option<VolumeEditSource>,
}

// A memo of parsing and checking the canonical DAG, not evidence that any
// sector is still readable. Each volume edit must reauthenticate this complete
// set under a fresh scan of the exact descriptor chain before it can mutate.
struct VolumeEditSource {
    roots: Vec<RecoveredRoot>,
    first_free: u64,
    catalog: Catalog,
    retained: Arc<Retained>,
}

// Keep the verified selection and the same exclusive member lock between
// inspection and mutation. An unchanged offline request may drop this value
// without queue reservation, owner publication or descriptor repair.
struct PendingTakeover {
    member: MemberReader,
    scanned: crate::root::RetainedRoots,
    root: RecoveredRoot,
    pinned: bool,
    first_free: u64,
    intent: Option<volume_intent::Batch>,
    usage: CatalogUse,
    // Verified only after matching the enrolled voter to its journal.
    filesystem_window: Option<crate::filesystem_window::Window>,
}
impl PendingTakeover {
    fn inspect<T>(
        path: &Path,
        id: MemberIdentity,
        expectation: RootExpectation,
        select: impl FnOnce(&PoolView<'_>) -> Result<T, Error>,
    ) -> Result<(Self, T), Error> {
        Self::inspect_member(
            MemberReader::open_exclusive_synced(path, id)?,
            expectation,
            select,
        )
    }
    fn inspect_member<T>(
        member: MemberReader,
        expectation: RootExpectation,
        select: impl FnOnce(&PoolView<'_>) -> Result<T, Error>,
    ) -> Result<(Self, T), Error> {
        Self::inspect_using(member, expectation, CatalogUse::Ordinary, select)
    }
    fn inspect_using<T>(
        member: MemberReader,
        expectation: RootExpectation,
        usage: CatalogUse,
        select: impl FnOnce(&PoolView<'_>) -> Result<T, Error>,
    ) -> Result<(Self, T), Error> {
        let scanned = member.takeover_roots(expectation)?;
        let (view, _) = member.walk_retained(&scanned, usage)?;
        let root = view.root;
        expectation.confirm(root.stamp)?;
        let intent = volume_intent::Batch::read(&member, root.stamp, true)?;
        if let Some(batch) = &intent {
            batch.check_range(mount_selection::volume(&view.catalog, batch.dataset)?.capacity)?;
        }
        let selected = select(&view)?;
        let first_free = view.first_free;
        drop(view);
        Ok((
            Self {
                member,
                scanned,
                root,
                pinned: expectation.expected_digest.is_some(),
                first_free,
                intent,
                usage,
                filesystem_window: None,
            },
            selected,
        ))
    }
    fn finish<T>(
        self,
        mutation_frames: u64,
        reserve: impl FnOnce() -> Result<T, Error>,
        join: impl FnOnce(FreshMember) -> Result<JoinedMember, Error>,
        publish: impl FnOnce(&mut JoinedMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<(LocalPool, T), Error> {
        let Self {
            member,
            scanned,
            root,
            pinned,
            first_free,
            intent,
            usage,
            filesystem_window,
        } = self;
        // Offline edit admission may have used pre-replay view contents.
        if intent.is_some() && mutation_frames != 0 {
            return Err(Error::VolumeIntentNeedsReplay);
        }
        let id = member.identity;
        let g = root.stamp.generation;
        let generation =
            takeover_generation(g, mutation_frames).ok_or(Error::RootGenerationExhausted)?;
        let layout = member.layout;
        // If checkpointing was interrupted, its arena writes cannot contain
        // a different transaction: the intent's base has exclusive custody.
        // Replan from the selected root, without exposing those abandoned bytes.
        let (next, space) = if intent.is_some() {
            (
                first_free,
                takeover_budget(first_free, first_free, layout.backup())
                    .ok_or(Error::InvalidAllocation)?,
            )
        } else if let Some(window) = &filesystem_window {
            let next = window.cold_start();
            (next, takeover_budget(first_free, next, layout.backup()).ok_or(Error::InvalidAllocation)?)
        } else {
            append_frontier(&member, first_free)?
        };
        let repair_rescue = layout.format == crate::MemberFormat::Replayable
            && pinned
            && scanned.missing_copies() == Some(1);
        let pack_bank = layout.format == crate::MemberFormat::PackBank;
        let one_missing = scanned.missing_copies() == Some(1);
        let pack_repair = include!("takeover_pack_repair.inc");
        let allocator_slot = if append_fits(space.post_takeover_append_bytes, mutation_frames) {
            None
        } else {
            // No client pins survive the exclusive open. Both retained roots
            // must verify before a pure handoff can spend a dead prefix slot.
            let existing_reuse = matches!(
                layout.format,
                crate::MemberFormat::Reclaimable | crate::MemberFormat::Replayable
            );
            if !include!("takeover_reuse.inc")
                || mutation_frames != 0
                || first_free >= next
                || next != layout.backup()
                || (!(repair_rescue || pack_repair)
                    && (scanned.missing_copies() != Some(0)
                        || !crate::root::may_rotate(g, &scanned.pairs)))
            {
                return Err(Error::NoSpace);
            }
            let mut retained = Retained::default();
            member.walk_marked(&scanned, usage, &mut retained)?;
            Some(
                (LABEL_AREA_BYTES..first_free)
                    .step_by(BLOCK as usize)
                    .find(|slot| !retained.places.contains_key(slot))
                    .ok_or(Error::NoSpace)?,
            )
        };
        // Finish caller preparation after storage admission but before the first
        // possible repair. Keep its guard alive through publication and readback.
        let prepared = reserve()?;
        let mut writer = join(FreshMember {
            member,
            next,
            recycled: allocator_slot.into_iter().collect(),
            spent_at: None,
            head: Some((root.stamp, root.roots)),
            fenced: false,
            owner_pid: std::process::id(),
            filesystem_window,
        })?;
        // Neither reservation nor port refusal may repair a descriptor.
        let seal_allocator = allocator_slot.is_some() && layout.format == crate::MemberFormat::Replayable;
        if (intent.is_some() || seal_allocator) && !writer.can_batch(1) {
            return Err(Error::UnsupportedBacking);
        }
        let mut intent = intent;
        if let Some(batch) = &mut intent {
            batch.repair_unreadable(writer.reader())?;
        }
        if allocator_slot.is_some() && pack_repair {
            // Ordinary takeover does not need the predecessor's backup if
            // its primary is exact. Prefix reuse requires both complete pairs.
            let reader = writer.reader();
            reader.repair_missing(&scanned)?;
            let repaired = reader.retained_roots(g.get())?;
            repaired.check_repair(&scanned)?;
            writer.prepare_takeover(&repaired)?;
        } else {
            writer.prepare_takeover(&scanned)?;
        }
        if seal_allocator && repair_rescue {
            // Before spending the marked slot, reread the repaired pair
            // under the same lock. Repair may not change either root.
            let repaired = writer.reader().retained_roots(g.get())?;
            repaired.check_repair(&scanned)?;
        }
        if let Some(batch) = intent {
            // Replay is the successor that takes custody. Publishing a blank
            // takeover first would make this acknowledged prefix disappear.
            let catalog = writer.reader().verify_retained(&scanned)?.catalog;
            let mut owner = LocalPool {
                member: writer,
                catalog,
                handles: OpenFiles::default(),
                pressure: None,
                intent: Some(batch),
                edit_source: None,
            };
            owner.checkpoint_intents()?;
            let (stamp, roots) = owner.member.head.ok_or(Error::NoPublishedRoot)?;
            let after = owner.member.reader().retained_roots(generation.get())?;
            after.check_takeover(&scanned, RecoveredRoot { stamp, roots })?;
            // The new seal has now displaced any torn successor. Do not
            // switch to held header scans while one can still masquerade as
            // that successor during replay planning.
            owner.member.finish_cold_reads();
            let view = owner.member.reader().verify_retained(&after)?;
            if view.first_free != owner.member.next {
                return Err(Error::InvalidAllocation);
            }
            return Ok((owner, prepared));
        }
        // The takeover generation also consumes the abandoned writer's next
        // logical revision. Never return an owner before both slots acknowledge it.
        let mut roots = root.roots;
        let stamp = if space.abandoned_prefix_bytes == 0 {
            publish(&mut writer, roots)?
        } else {
            let frontier = if allocator_slot.is_some() {
                next
            } else {
                next + BLOCK
            };
            let free = encode_allocator(frontier, layout)?;
            let key = PoolTree::Allocator.key(id.pool, generation);
            if seal_allocator {
                // Include the replacement in the same authenticated redo seal
                // as a block checkpoint. The two carried leaves remain exact.
                writer.reader().verify_frame(&roots.catalog)?;
                let mut batch = writer.software_batch(1);
                roots.allocator = batch.stage(key, &free)?;
                batch.publish(roots)?
            } else {
                roots.allocator = writer.persist_frame(key, &free)?;
                publish(&mut writer, roots)?
            }
        };
        writer.finish_cold_reads();
        // Descriptor readback attests sectors, not the children they reference.
        // Final verification is read-only. Never roll back a visible successor.
        let verify = || {
            let after = writer.reader().retained_roots(generation.get())?;
            after.check_takeover(&scanned, RecoveredRoot { stamp, roots })?;
            let (view, _) = writer.reader().walk_retained(&after, usage)?;
            if view.first_free != writer.next {
                return Err(Error::InvalidAllocation);
            }
            Ok(view.catalog)
        };
        let catalog = verify().map_err(|cause| Error::TakeoverUnverified {
            published: stamp,
            cause: Box::new(cause),
        })?;
        Ok((
            LocalPool {
                member: writer,
                catalog,
                handles: OpenFiles::default(),
                pressure: None,
                intent: None,
                edit_source: None,
            },
            prepared,
        ))
    }
}
// Reserve the takeover generation and, when requested, the following dataset
// publication. Return the first generation, not the end of the reservation.
fn takeover_generation(g: NonZeroU64, frames: u64) -> Option<NonZeroU64> {
    include!("takeover_generation.inc")
}
fn takeover_budget(first: u64, next: u64, end: u64) -> Option<AppendRecovery> {
    include!("takeover_budget.inc")
}
fn append_frontier(reader: &MemberReader, first: u64) -> Result<(u64, AppendRecovery), Error> {
    let end = reader.layout.backup();
    let next = crate::import::after_abandoned(&reader.file, first, end)?;
    let budget = takeover_budget(first, next, end).ok_or(Error::InvalidAllocation)?;
    Ok((next, budget))
}
fn append_fits(remaining: Option<u64>, frames: u64) -> bool {
    include!("append_fits.inc")
}
impl LocalPool {
    /// Repair only missing copies of retained, verified roots. Does not publish
    /// a root, reserve append space, or take ownership of the pool.
    pub fn repair_root_copies(
        path: &Path,
        id: MemberIdentity,
        expected_digest: [u8; 32],
    ) -> Result<(RootStamp, usize), Error> {
        Self::repair_labeled(path, id, expected_digest).map(|(r, n)| (r.stamp, n))
    }
    pub fn repair_labeled(
        path: &Path,
        id: MemberIdentity,
        expected_digest: [u8; 32],
    ) -> Result<(crate::LabeledRoot, usize), Error> {
        let expectation = RootExpectation {
            minimum_generation: 0,
            expected_digest: Some(expected_digest),
        };
        let member = MemberReader::open_exclusive_synced(path, id)?;
        // Unlike takeover, this operation only needs the verified descriptors.
        // Never feed the live-only projection into a catalog publisher.
        let inspect = || {
            let (scan, view, _) =
                member.inspect_catalog(expectation, CatalogUse::VerifyRetirements)?;
            Ok::<_, Error>((scan, view.stamp()))
        };
        let (before, _) = inspect()?;
        let repaired = member.repair_missing(&before)?;
        // Re-read every descriptor and verify the graph while still holding the
        // same exclusive lock. A successful write is not itself a repair receipt.
        inspect()
            .and_then(|(after, stamp)| {
                after.check_repair(&before)?;
                Ok((
                    crate::LabeledRoot {
                        stamp,
                        format: member.format(),
                    },
                    repaired,
                ))
            })
            .map_err(|e| before.incomplete_repair(repaired, e))
    }
    pub fn create_new(path: &Path, id: MemberIdentity, size: u64) -> Result<Self, Error> {
        Self::create_using(
            path,
            id,
            size,
            crate::MemberFormat::AppendOnly,
            JoinedMember::new,
        )
    }

    /// Create an append-only pool after writing and syncing every byte of its
    /// new regular-file member. This neither opens existing members for write
    /// nor changes the canonical format.
    pub fn create_new_zeroed(path: &Path, id: MemberIdentity, size: u64) -> Result<Self, Error> {
        Self::create_layout(path, id, super::Layout::new(size)?, true, JoinedMember::new)
    }

    /// Initialize a fresh file pool using an exclusively owned synchronous
    /// port for every data and metadata Join, including the initial root leaves.
    /// This does not select a PCIe device or change the on-disk format.
    pub fn create_new_with_file_port(
        path: &Path,
        id: MemberIdentity,
        size: u64,
        port: Box<dyn crate::FileJoinPort>,
    ) -> Result<Self, Error> {
        Self::create_using(path, id, size, crate::MemberFormat::AppendOnly, |writer| {
            JoinedMember::with_port(writer, port)
        })
    }

    /// Create a new opt-in member. No conversion of an existing inode.
    pub fn create_reclaimable(path: &Path, id: MemberIdentity, size: u64) -> Result<Self, Error> {
        Self::create_using(
            path,
            id,
            size,
            crate::MemberFormat::Reclaimable,
            JoinedMember::new,
        )
    }
    pub fn create_replayable(path: &Path, id: MemberIdentity, size: u64) -> Result<Self, Error> {
        Self::create_using(
            path,
            id,
            size,
            crate::MemberFormat::Replayable,
            JoinedMember::new,
        )
    }
    pub fn create_external_volume_member(
        path: &Path,
        id: MemberIdentity,
        size: u64,
    ) -> Result<Self, Error> {
        Self::create_using(
            path,
            id,
            size,
            crate::MemberFormat::ExternalVolume,
            JoinedMember::new,
        )
    }
    pub fn create_pack_bank(
        path: &Path,
        id: MemberIdentity,
        size: u64,
        slots: u8,
    ) -> Result<Self, Error> {
        if !(2..=tidefs_canonical_frame::member_label::MAX_PACK_SLOTS).contains(&slots) {
            return Err(Error::InvalidCapacity);
        }
        let mut layout = super::Layout::new(size)?;
        layout.format = crate::MemberFormat::PackBank;
        layout.bank_slots = slots;
        Self::create_layout(path, id, layout, false, JoinedMember::new)
    }
    fn create_using(
        path: &Path,
        id: MemberIdentity,
        size: u64,
        format: crate::MemberFormat,
        join: impl FnOnce(FreshMember) -> Result<JoinedMember, Error>,
    ) -> Result<Self, Error> {
        // Check before creating anything; three root leaves are mandatory.
        let mut layout = super::Layout::new(size)?;
        layout.format = format;
        Self::create_layout(path, id, layout, false, join)
    }
    fn create_layout(
        path: &Path,
        id: MemberIdentity,
        layout: super::Layout,
        zero_initialize: bool,
        join: impl FnOnce(FreshMember) -> Result<JoinedMember, Error>,
    ) -> Result<Self, Error> {
        if layout.size < 2 * LABEL_AREA_BYTES + GENESIS_FRAMES * BLOCK {
            return Err(Error::NoSpace);
        }
        let mut p = Self {
            member: join(FreshMember::create_with_layout(
                path,
                id,
                layout,
                zero_initialize,
            )?)?,
            catalog: Catalog::new(),
            handles: OpenFiles::default(),
            pressure: None,
            intent: None,
            edit_source: None,
        };
        p.commit(PoolEdit {
            retained: None,
            catalog: Catalog::new(),
            generation: NonZeroU64::MIN,
        })?;
        Ok(p)
    }
    pub fn format(&self) -> crate::MemberFormat {
        self.member.reader().format()
    }
    /// Confirm the formatter's first publication, not just a recoverable root.
    /// A single surviving descriptor can be inspected but cannot confirm creation.
    pub fn genesis_stamp(&self) -> Result<RootStamp, Error> {
        self.member.require_writer()?;
        let view = self
            .member
            .checked_pool_view(crate::root::RetainedRoots::held_tip)?;
        if include!("genesis_stamp.inc") {
            Ok(view.stamp())
        } else {
            Err(Error::ReadbackMismatch)
        }
    }

    /// Borrow the current verified view without acquiring a competing shared lock.
    pub fn view(&self) -> Result<PoolView<'_>, Error> {
        self.member.require_writer()?;
        if self.intent.is_some() {
            return Err(Error::VolumeIntentNeedsReplay);
        }
        self.member.reader().recover_pool(0)
    }

    /// Open an existing regular-file pool on one host. The owner must control
    /// the inode and directory and exclude noncooperating I/O and network mounts.
    pub fn import(path: &Path, id: MemberIdentity, minimum: u64) -> Result<Self, Error> {
        Self::import_checked(path, id, minimum, 0, |_| Ok(())).map(|(pool, ())| pool)
    }
    /// Writable takeover using a fresh, private synchronous file port. No
    /// prior physical device or outstanding DMA may address this member.
    /// A dirty free suffix requires a checked allocator Join before publication.
    pub fn import_with_file_port(
        path: &Path,
        id: MemberIdentity,
        minimum: u64,
        port: Box<dyn crate::FileJoinPort>,
    ) -> Result<Self, Error> {
        Self::import_using(
            path,
            id,
            minimum,
            0,
            |_| Ok(()),
            Ok,
            |w| JoinedMember::with_port(w, port),
            JoinedMember::publish_root,
        )
        .map(|(pool, ())| pool)
    }

    /// Validate creation under the same exclusive lock as takeover and publication.
    /// Admission errors must not publish even an ownership-only root.
    pub fn create_dataset_offline(
        path: &Path,
        member: MemberIdentity,
        expectation: impl Into<RootExpectation>,
        id: DatasetId,
        new: DatasetSpec,
    ) -> Result<RootStamp, Error> {
        Self::create_dataset_labeled(path, member, expectation, id, new).map(|r| r.stamp)
    }
    pub fn create_dataset_labeled(
        path: &Path,
        member: MemberIdentity,
        expectation: impl Into<RootExpectation>,
        id: DatasetId,
        new: DatasetSpec,
    ) -> Result<crate::LabeledRoot, Error> {
        Self::create_dataset_with_pack(path, member, expectation.into(), id, new, None)
    }
    pub fn create_dataset_with_pack(
        path: &Path,
        member: MemberIdentity,
        expectation: RootExpectation,
        id: DatasetId,
        new: DatasetSpec,
        pack: Option<&Path>,
    ) -> Result<crate::LabeledRoot, Error> {
        if pack.is_some()
            && (!matches!(new, DatasetSpec::Volume { .. }) || expectation.expected_digest.is_none())
        {
            return Err(Error::UnsupportedBacking);
        }
        let reader = MemberReader::open_writer_synced(path, member, pack)?;
        let (pending, ()) = PendingTakeover::inspect_member(reader, expectation, |v| {
            new.admit(&v.catalog, member.pool, id)
        })?;
        let (mut writer, ()) = pending.finish(
            new.creation_frames(),
            || Ok(()),
            JoinedMember::new,
            JoinedMember::publish_root,
        )?;
        let published = writer.publish_offline_edit(|w| match new {
            DatasetSpec::Filesystem => w.create_filesystem(id),
            DatasetSpec::Volume { capacity } => w.create_volume(id, capacity),
        })?;
        let format = writer.member.reader().format();
        writer
            .confirm_creation(published, id, new)
            .map(|stamp| crate::LabeledRoot { stamp, format })
    }

    // Called only after verified takeover. Capture its acknowledged stamp before
    // the edit: a failed publication can leave its successor visible on disk.
    // Keep final readback outside this boundary so that it reports the edit stamp.
    fn publish_offline_edit(
        &mut self,
        edit: impl FnOnce(&mut Self) -> Result<RootStamp, Error>,
    ) -> Result<RootStamp, Error> {
        let (takeover, _) = self.member.head.ok_or(Error::NoPublishedRoot)?;
        edit(self).map_err(|cause| Error::DatasetChangeUnconfirmed {
            takeover,
            cause: Box::new(cause),
        })
    }

    // Consume this offline writer even on failure. Publication already returned;
    // this readback neither repairs nor advances the root, and cannot undo the edit.
    fn confirm_creation(
        self,
        published: RootStamp,
        id: DatasetId,
        request: DatasetSpec,
    ) -> Result<RootStamp, Error> {
        let check = || {
            let view = self.recover_held()?;
            let observed = view
                .catalog
                .get(&id.0)
                .filter(|row| row.is_empty())
                .map(Dataset::spec);
            if include!("creation_receipt.inc") {
                Ok(view.stamp())
            } else {
                Err(Error::ReadbackMismatch)
            }
        };
        check().map_err(|cause| Error::CreationUnconfirmed {
            published,
            cause: Box::new(cause),
        })
    }

    // Carry the value admitted under the exclusive lock through publication.
    // No second catalog lookup (and no new admission failure) after takeover.
    fn import_checked<T>(
        path: &Path,
        id: MemberIdentity,
        expectation: impl Into<RootExpectation>,
        mutation_frames: u64,
        admit: impl FnOnce(&Catalog) -> Result<T, Error>,
    ) -> Result<(Self, T), Error> {
        Self::import_using(
            path,
            id,
            expectation,
            mutation_frames,
            |view| admit(&view.catalog),
            Ok,
            JoinedMember::new,
            JoinedMember::publish_root,
        )
    }

    fn import_using<S, T>(
        path: &Path,
        id: MemberIdentity,
        expectation: impl Into<RootExpectation>,
        mutation_frames: u64,
        admit: impl FnOnce(&PoolView<'_>) -> Result<S, Error>,
        reserve: impl FnOnce(S) -> Result<T, Error>,
        join: impl FnOnce(FreshMember) -> Result<JoinedMember, Error>,
        publish: impl FnOnce(&mut JoinedMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<(Self, T), Error> {
        let (pending, selected) = PendingTakeover::inspect(path, id, expectation.into(), admit)?;
        pending.finish(mutation_frames, || reserve(selected), join, publish)
    }

    fn revision(&self) -> Result<NonZeroU64, Error> {
        self.member.require_writer()?;
        self.member
            .head
            .and_then(|(s, _)| s.generation.checked_add(1))
            .ok_or(Error::RootGenerationExhausted)
    }
    fn recover_held(&self) -> Result<PoolView<'_>, Error> {
        self.member
            .checked_pool_view(crate::root::RetainedRoots::held_tip)
    }
    fn recover_held_marked(&self, retained: &mut Retained) -> Result<PoolView<'_>, Error> {
        self.member
            .checked_pool_view_marked(crate::root::RetainedRoots::held_tip, retained)
    }
    // Validate the same rotation, retained graph and writer before staging
    // either a catalog edit or a lifecycle edit. Logical refusals from the
    // selection are values; only failure to verify the held root fences it.
    fn inspect_edit<T>(
        &mut self,
        select: impl FnOnce(PoolView<'_>) -> T,
    ) -> Result<(T, NonZeroU64, Option<Arc<Retained>>), Error> {
        self.checkpoint_intents()?;
        let mut retained = Retained::default();
        let scheduled = self.pressure.is_some();
        let generation = self.revision()?;
        let result = self.recover_held_marked(&mut retained).and_then(|view| {
            // Publication overwrites the predecessor's backup first. If that
            // write tears, a matching primary must remain at its parity. A
            // damaged backup is fine here; a missing primary is not.
            if !crate::root::may_rotate(view.stamp().generation, &view.pairs) {
                return Err(Error::AmbiguousRoots);
            }
            Ok((
                select(view),
                generation,
                scheduled.then(|| Arc::new(retained)),
            ))
        });
        result.inspect_err(|_| self.member.fence())
    }
    fn begin_edit(&mut self) -> Result<PoolEdit, Error> {
        let (catalog, generation, retained) = self.inspect_edit(|view| view.catalog)?;
        Ok(PoolEdit {
            catalog,
            generation,
            retained,
        })
    }
    /// Mark every retained descriptor and live file handle under the exclusive
    /// writer. The grant is volatile, bounded, and cannot be replayed after loss.
    pub fn reclaim_live_frames(&mut self, limit: u16) -> Result<usize, Error> {
        self.checkpoint_intents()?;
        self.member.require_writer()?;
        let reader = self.member.reader();
        if !reader.layout.format.supports_reuse() {
            return Err(Error::UnsupportedAllocationGeneration);
        }
        let (stamp, _) = self.member.head.ok_or(Error::NoPublishedRoot)?;
        if self.member.recycled.len() >= usize::from(limit) || self.member.spent_at == Some(stamp) {
            return Ok(self.member.recycled.len());
        }
        let mut retained = Retained::default();
        let check = self.recover_held_marked(&mut retained).and_then(|view| {
            if crate::root::may_rotate(stamp.generation, &view.pairs) {
                Ok(())
            } else {
                Err(Error::InvalidAllocation)
            }
        });
        check.inspect_err(|_| self.member.fence())?;
        let mut scan = slot_pressure::SlotScan::capture(self, Arc::new(retained), limit)?;
        while !scan.complete() {
            scan.advance();
        }
        scan.install(self)?;
        Ok(self.member.recycled.len())
    }
    // A verified edit can offer its mark only at the whole-operation preflight,
    // before staging any frames. Logical/profile limits do not request cleaning.
    fn reserve_marked(
        &mut self,
        frames: u64,
        retained: Option<Arc<Retained>>,
    ) -> Result<(), Error> {
        let result = self.reserve(frames);
        if let (true, Some(mark)) = (include!("pressure_cause.in"), retained) {
            self.request_reclaim(mark)?;
        }
        result
    }
    fn reserve(&self, frames: u64) -> Result<(), Error> {
        self.member.require_writer()?;
        let available = self
            .member
            .member
            .layout
            .backup()
            .checked_sub(self.member.next)
            .ok_or(Error::InvalidAllocation)?;
        let recycled = self.member.recycled.len() as u64;
        let demand = include!("append_demand.inc");
        if !append_fits(Some(available), demand) {
            Err(Error::NoSpace)
        } else {
            Ok(())
        }
    }
    fn commit(&mut self, edit: PoolEdit) -> Result<RootStamp, Error> {
        self.commit_with_lifecycle(edit, None)
    }
    fn commit_with_lifecycle(
        &mut self,
        edit: PoolEdit,
        lifecycle: Option<FramePlacement>,
    ) -> Result<RootStamp, Error> {
        let PoolEdit {
            catalog,
            generation: g,
            ..
        } = edit;
        let pool = self.member.member.identity.pool;
        let cat = encode_catalog(&catalog)?;
        self.reserve(if self.member.head.is_none() {
            GENESIS_FRAMES
        } else {
            2
        })?;
        let catalog_ref = self
            .member
            .persist_frame(PoolTree::Catalog.key(pool, g), &cat)?;
        let lifecycle = match (lifecycle, self.member.head) {
            (Some(p), _) => p,
            (None, Some((_, r))) => r.lifecycle,
            (None, None) => self.member.persist_frame(
                PoolTree::Lifecycle.key(pool, g),
                &Tree::Lifecycle.encode(&[])?,
            )?,
        };
        let stamp = self.publish_trees(catalog_ref, lifecycle, g)?;
        self.catalog = catalog;
        Ok(stamp)
    }
    fn publish_trees(
        &mut self,
        catalog: FramePlacement,
        lifecycle: FramePlacement,
        g: NonZeroU64,
    ) -> Result<RootStamp, Error> {
        let pool = self.member.member.identity.pool;
        let after = self.member.next
            + if self.member.recycled.is_empty() {
                BLOCK
            } else {
                0
            };
        let free = encode_allocator(after, self.member.member.layout)?;
        let allocator = self
            .member
            .persist_frame(PoolTree::Allocator.key(pool, g), &free)?;
        self.member.publish_root(RootSet {
            catalog,
            allocator,
            lifecycle,
        })
    }
    pub fn create_volume(&mut self, id: DatasetId, capacity: u64) -> Result<RootStamp, Error> {
        let mut edit = self.begin_edit()?;
        let g = edit.generation;
        let new = DatasetSpec::Volume { capacity };
        new.admit(&edit.catalog, self.member.member.identity.pool, id)?;
        self.reserve(new.creation_frames())?;
        let manifest = self
            .member
            .persist_frame(key(id, Kind::Metadata, 0, g), &Tree::Volume.encode(&[])?)?;
        edit.catalog.insert(
            id.0,
            Dataset::Volume(Volume {
                capacity,
                manifest,
                chunks: BTreeMap::new(),
                pages: BTreeMap::new(),
            }),
        );
        self.commit(edit)
    }
    /// One bounded, all-or-none logical range update in this profile. Does not
    /// expose device-sector/FUA flags or implement a block frontend by itself.
    pub fn write_volume(
        &mut self,
        id: DatasetId,
        offset: u64,
        data: &[u8],
    ) -> Result<RootStamp, Error> {
        self.update_volume(id, offset, VolumeUpdate::Write(data), Self::reserve_marked)
    }
    /// Clear a logical range. A verified no-change discard spends no append
    /// space. Unmapping does not free frames from this append-only member.
    pub fn discard_volume(
        &mut self,
        id: DatasetId,
        offset: u64,
        len: usize,
    ) -> Result<RootStamp, Error> {
        self.update_volume(id, offset, VolumeUpdate::Discard(len), Self::reserve_marked)
    }
    fn update_volume(
        &mut self,
        id: DatasetId,
        offset: u64,
        update: VolumeUpdate<'_>,
        reserve: fn(&mut Self, u64, Option<Arc<Retained>>) -> Result<(), Error>,
    ) -> Result<RootStamp, Error> {
        self.member.require_writer()?;
        let Some(Dataset::Volume(held)) = self.catalog.get(&id.0) else {
            return Err(Error::VolumeNotFound);
        };
        let capacity = held.capacity;
        let len = update.len();
        let discard = matches!(update, VolumeUpdate::Discard(_));
        let end = range(capacity, offset, len)?;
        if len == 0 {
            return Ok(self.member.head.expect("initialized pool").0);
        }
        // A wider write, zero or discard can consume the acknowledged prefix
        // in the same successor. If there are insufficient credits or slots,
        // first fold just the already-reserved prefix through begin_edit.
        if self.intent.as_ref().is_some_and(|b| b.dataset == id) {
            let prior = self.intent.take().expect("same owner lock");
            if self.member.head.map(|h| h.0) != Some(prior.base) {
                self.member.fence();
                return Err(Error::InvalidVolumeIntent);
            }
            let (mut edit, staged, map, frames) =
                self.intent_edit(id, prior.updates().chain(std::iter::once((offset, update))))?;
            if self.member.can_batch(frames) {
                match reserve(self, frames as u64, edit.retained.take()) {
                    Ok(()) => {
                        if let Err(error) = prior.confirm_held(self.member.reader()) {
                            self.intent = Some(prior);
                            self.member.fence();
                            return Err(error);
                        }
                        let g = edit.generation;
                        return self
                            .publish_volume_edit(edit, id, staged, map, frames, g)
                            .inspect_err(|_| self.member.fence());
                    }
                    Err(Error::NoSpace) => (),
                    Err(error) => {
                        self.intent = Some(prior);
                        return Err(error);
                    }
                }
            }
            self.intent = Some(prior);
        }
        // A Join proves staging, not source authority. Replayable volume
        // edits verify the retained sources before reserving any new frames.
        let mut edit = if self.format() == crate::MemberFormat::Replayable {
            self.checkpoint_intents()?;
            let generation = self.revision()?;
            let (catalog, retained) = self.edit_source().inspect_err(|_| self.member.fence())?;
            PoolEdit {
                catalog,
                retained: Some(retained),
                generation,
            }
        } else {
            self.begin_edit()?
        };
        let retained = edit.retained.take();
        let g = edit.generation;
        let v = match edit.catalog.get_mut(&id.0) {
            Some(Dataset::Volume(v)) if v.capacity == capacity => v,
            _ => {
                self.member.fence();
                return Err(Error::InvalidVolume);
            }
        };
        let mut changes = VolumeChanges::default();
        changes
            .apply(v, offset, end, update, |p| {
                self.member.reader().read_frame(p)
            })
            .inspect_err(|_| self.member.fence())?;
        let removed = changes.removed;
        let updates = changes.staged;
        if !include!("trim_publish.inc") {
            return Ok(self.member.head.expect("initialized pool").0);
        }
        let map = MapEdit::plan(v, updates.keys().copied(), &changes.dirty);
        let frames = updates.len() + map.frames() + 2;
        reserve(self, frames as u64, retained)?;
        self.publish_volume_edit(edit, id, updates, map, frames, g)
    }

    fn edit_source(&mut self) -> Result<(Catalog, Arc<Retained>), Error> {
        let (stamp, roots) = self.member.head.ok_or(Error::NoPublishedRoot)?;
        let reader = self.member.reader();
        let held = RecoveredRoot { stamp, roots };
        let scan = reader.retained_roots(stamp.generation.get())?;
        include!("volume_edit_source.inc")?;
        if !crate::root::may_rotate(stamp.generation, &scan.pairs) {
            return Err(Error::AmbiguousRoots);
        }
        if !reader.replay_frames {
            if let Some(source) = &self.edit_source {
                let same_roots = source.roots == scan.roots;
                let same_frontier = source.first_free == self.member.next;
                if include!("match_intent_source.inc") {
                    source.retained.verify_frames(reader, false)?;
                    return Ok((source.catalog.clone(), source.retained.clone()));
                }
            }
        }
        let mut mark = Retained::default();
        let (view, _) = reader.walk_marked(&scan, CatalogUse::Ordinary, &mut mark)?;
        if view.first_free != self.member.next {
            return Err(Error::InvalidAllocation);
        }
        let mark = Arc::new(mark);
        if !reader.replay_frames {
            self.edit_source = Some(VolumeEditSource {
                roots: scan.roots,
                first_free: view.first_free,
                catalog: view.catalog.clone(),
                retained: mark.clone(),
            });
        }
        Ok((view.catalog, mark))
    }

    fn intent_edit<'a>(
        &mut self,
        id: DatasetId,
        updates: impl Iterator<Item = (u64, VolumeUpdate<'a>)>,
    ) -> Result<(PoolEdit, BTreeMap<u64, Vec<u8>>, MapEdit, usize), Error> {
        let generation = self.revision()?;
        let result = (|| {
            let (mut catalog, mark) = self.edit_source()?;
            let Some(Dataset::Volume(v)) = catalog.get_mut(&id.0) else {
                return Err(Error::VolumeNotFound);
            };
            let mut changes = VolumeChanges::default();
            for (at, update) in updates {
                let end = range(v.capacity, at, update.len())?;
                changes.apply(v, at, end, update, |p| self.member.reader().read_frame(p))?;
            }
            if changes.dirty.is_empty() {
                return Err(Error::InvalidVolumeIntent);
            }
            let map = MapEdit::plan(v, changes.staged.keys().copied(), &changes.dirty);
            let frames = changes.staged.len() + map.frames() + 2;
            Ok((
                PoolEdit {
                    catalog,
                    generation,
                    retained: Some(mark),
                },
                changes.staged,
                map,
                frames,
            ))
        })();
        result.inspect_err(|_| self.member.fence())
    }

    fn checkpoint_intents(&mut self) -> Result<(), Error> {
        self.member.require_writer()?;
        let Some(batch) = self.intent.take() else {
            return Ok(());
        };
        let result = (|| {
            let (mut edit, staged, map, frames) =
                self.intent_edit(batch.dataset, batch.updates())?;
            if self.member.head.map(|h| h.0) != Some(batch.base) || !self.member.can_batch(frames) {
                return Err(Error::InvalidVolumeIntent);
            }
            // A live edit checked the chain above. Cold takeover already
            // recovered the redo and checked the prefix under the same lock.
            if !self.member.reader().replay_frames {
                batch.confirm_held(self.member.reader())?;
            }
            let mark = edit.retained.take().ok_or(Error::InvalidVolumeIntent)?;
            // The live owner already reserved this checkpoint. Cold recovery
            // rederives the grant from the verified graph, with no inherited pins.
            if matches!(self.reserve(frames as u64), Err(Error::NoSpace)) && self.pressure.is_none()
            {
                let mut scan = slot_pressure::SlotScan::capture(self, mark, frames)?;
                while !scan.complete() {
                    scan.advance();
                }
                scan.install(self)?;
                self.reserve(frames as u64)?;
            } else {
                self.reserve_block_write(frames as u64, Some(mark))?;
            }
            let g = edit.generation;
            self.publish_volume_edit(edit, batch.dataset, staged, map, frames, g)?;
            Ok(())
        })();
        result.inspect_err(|_| self.member.fence())
    }

    fn log_volume_write(&mut self, id: DatasetId, at: u64, data: &[u8]) -> Result<(), Error> {
        if self.format() != crate::MemberFormat::Replayable
            || data.len() != volume_intent::WRITE_BYTES
            || at % volume_intent::WRITE_BYTES as u64 != 0
            || !self.member.can_batch(1)
        {
            return self
                .update_volume(id, at, VolumeUpdate::Write(data), Self::reserve_block_write)
                .map(|_| ());
        }
        let capacity = mount_selection::volume(&self.catalog, id)?.capacity;
        range(capacity, at, data.len())?;
        loop {
            if self.intent.as_ref().is_some_and(|b| b.dataset != id) {
                self.checkpoint_intents()?;
            }
            let mut prior = self.intent.take();
            let writes = prior.iter().flat_map(volume_intent::Batch::updates);
            let (mut edit, staged, map, frames) = self.intent_edit(
                id,
                writes.chain(std::iter::once((at, VolumeUpdate::Write(data)))),
            )?;
            if !self.member.can_batch(frames) {
                self.intent = prior;
                return self
                    .update_volume(id, at, VolumeUpdate::Write(data), Self::reserve_block_write)
                    .map(|_| ());
            }
            match self.reserve_block_write(frames as u64, edit.retained.take()) {
                Err(Error::NoSpace) if prior.is_some() => {
                    self.intent = prior;
                    self.checkpoint_intents()?;
                    continue;
                }
                Err(error) => {
                    self.intent = prior;
                    return Err(error);
                }
                Ok(()) => (),
            }
            let base = self.member.head.ok_or(Error::NoPublishedRoot)?.0;
            if prior.as_ref().is_some_and(|b| b.base != base) {
                self.member.fence();
                return Err(Error::InvalidVolumeIntent);
            }
            // Fold this request directly into the checkpoint at rotation. The
            // old root can still replay its entire acknowledged prefix if the
            // checkpoint tears; the successor includes this unlogged request.
            if let Some(full) = prior
                .as_ref()
                .filter(|b| b.writes.len() == volume_intent::LIMIT)
            {
                if let Err(error) = full.confirm_held(self.member.reader()) {
                    self.intent = prior;
                    self.member.fence();
                    return Err(error);
                }
                let g = edit.generation;
                return self
                    .publish_volume_edit(edit, id, staged, map, frames, g)
                    .map(|_| ())
                    .inspect_err(|_| self.member.fence());
            }
            let batch = prior.get_or_insert_with(|| volume_intent::Batch::new(base, id));
            batch
                .append(
                    self.member.reader(),
                    volume_intent::Write {
                        offset: at,
                        bytes: data.try_into().unwrap(),
                    },
                )
                .inspect_err(|_| self.member.fence())?;
            self.intent = prior;
            return Ok(());
        }
    }

    fn publish_volume_edit(
        &mut self,
        mut edit: PoolEdit,
        id: DatasetId,
        updates: BTreeMap<u64, Vec<u8>>,
        map: MapEdit,
        frames: usize,
        g: NonZeroU64,
    ) -> Result<RootStamp, Error> {
        let Some(Dataset::Volume(v)) = edit.catalog.get_mut(&id.0) else {
            return Err(Error::VolumeNotFound);
        };
        let pool = self.member.member.identity.pool;
        let layout = self.member.member.layout;
        let lifecycle = self.member.head.expect("initialized pool").1.lifecycle;
        if self.member.can_batch(frames) {
            let mut batch = self.member.software_batch(frames);
            for (ord, bytes) in updates {
                v.chunks
                    .insert(ord, batch.stage(key(id, Kind::Data, ord, g), &bytes)?);
            }
            map.persist(v, id, g, |k, bytes| batch.stage(k, bytes))?;
            let catalog = batch.stage(
                PoolTree::Catalog.key(pool, g),
                &encode_catalog(&edit.catalog)?,
            )?;
            let free = encode_allocator(batch.allocator_frontier(), layout)?;
            let allocator = batch.stage(PoolTree::Allocator.key(pool, g), &free)?;
            let stamp = batch.publish(RootSet {
                catalog,
                lifecycle,
                allocator,
            })?;
            self.catalog = edit.catalog;
            return Ok(stamp);
        }
        for (ord, bytes) in updates {
            v.chunks.insert(
                ord,
                self.member
                    .persist_frame(key(id, Kind::Data, ord, g), &bytes)?,
            );
        }
        map.persist(v, id, g, |k, bytes| self.member.persist_frame(k, bytes))?;
        self.commit(edit)
    }
}

#[derive(Default)]
struct VolumeChanges {
    staged: BTreeMap<u64, Vec<u8>>,
    removed: bool,
    dirty: Vec<std::ops::RangeInclusive<u64>>,
}
impl VolumeChanges {
    fn apply(
        &mut self,
        v: &mut Volume,
        offset: u64,
        end: u64,
        update: VolumeUpdate<'_>,
        mut read: impl FnMut(&FramePlacement) -> Result<Vec<u8>, Error>,
    ) -> Result<(), Error> {
        let first = offset / CHUNK;
        let last = (end - 1) / CHUNK;
        self.dirty.push(first..=last);
        let zero_write = matches!(update, VolumeUpdate::Zero(_));
        // Keep verified placements in this private map until their replacement
        // is known. A carried placement still counts against the row limit.
        enum Change {
            Hole,
            Carry,
            Stage,
        }
        let mut pos = offset;
        for ord in first..=last {
            let placement = v.chunks.get(&ord);
            let staged = self.staged.contains_key(&ord);
            let present = placement.is_some() || staged;
            let mut bytes = if let Some(bytes) = self.staged.remove(&ord) {
                bytes
            } else if let Some(p) = placement {
                read(p)?
            } else {
                vec![0; chunk_len(v.capacity, ord)?]
            };
            let within = (pos % CHUNK) as usize;
            let take = (bytes.len() - within).min((end - pos) as usize);
            let i = (pos - offset) as usize;
            let window = &mut bytes[within..within + take];
            let same = match update {
                VolumeUpdate::Write(data) => {
                    let input = &data[i..i + take];
                    let same = window == input;
                    if !same {
                        window.copy_from_slice(input);
                    }
                    same
                }
                VolumeUpdate::Zero(_) | VolumeUpdate::Discard(_) => {
                    let same = window.iter().all(|&b| b == 0);
                    if !same {
                        window.fill(0);
                    }
                    same
                }
            };
            pos += take as u64;
            let nonzero = include!("sparse_store.inc");
            let keep_mapping = include!("zero_mapping.inc");
            match include!("chunk_change.inc") {
                Change::Carry => {
                    if staged {
                        self.staged.insert(ord, bytes);
                    }
                }
                Change::Hole => {
                    self.removed |= staged || v.chunks.remove(&ord).is_some();
                }
                Change::Stage => {
                    v.chunks.remove(&ord);
                    self.staged.insert(ord, bytes);
                }
            }
        }
        Ok(())
    }
}

struct CatalogImage {
    bytes: Vec<u8>,
    #[cfg(target_os = "linux")]
    _reservation: tidefs_cache_core::PeerReadReservation,
}

impl CatalogImage {
    fn admit(bytes: Vec<u8>, _pool: [u8; 16], _id: DatasetId) -> Option<Self> {
        #[cfg(target_os = "linux")]
        let _reservation = {
            use tidefs_cache_core::PeerReadReservation;
            let admission = PeerReadReservation::on_host(_pool, _id.0);
            if !admission.permits_retention() {
                return None;
            }
            // One canonical catalog payload fits in its reserved cell.
            debug_assert!(bytes.capacity() <= FRAME_BYTES && FRAME_BYTES <= PeerReadReservation::RESIDENT_BYTES);
            admission
        };
        Some(Self {
            bytes,
            #[cfg(target_os = "linux")]
            _reservation,
        })
    }
}

/// A fixed volume in one verified root, pinned by a shared member lock.
/// No takeover, repair or publication on this path.
pub struct ReadOnlyVolume {
    reader: MemberReader,
    root: RecoveredRoot,
    catalog_image: Option<CatalogImage>,
    id: DatasetId,
    volume: Volume,
}
impl ReadOnlyVolume {
    pub fn open(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        expectation: impl Into<RootExpectation>,
    ) -> Result<Self, Error> {
        Self::from_member(MemberReader::open(path, identity)?, id, expectation.into())
    }
    pub fn from_member(
        reader: MemberReader,
        id: DatasetId,
        expectation: RootExpectation,
    ) -> Result<Self, Error> {
        let (_, view, records) = reader.inspect_catalog(expectation, CatalogUse::PinReadOnlyCatalog)?;
        let volume = view.live_volume(id, &records)?.clone();
        let root = view.root;
        // Keep the exact verified bytes that supplied the decoded catalog.
        // Later requests still authenticate fresh bytes against this binding.
        let catalog_image = CatalogImage::admit(
            view.read_only_catalog.ok_or(Error::InvalidVolume)?, reader.identity.pool, id,
        );
        Ok(Self { reader, root, catalog_image, id, volume })
    }
    pub fn capacity(&self) -> u64 {
        self.volume.capacity
    }
    pub fn stamp(&self) -> RootStamp {
        self.root.stamp
    }
    pub fn read(&self, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        // Unlike a writer, read-only recovery can use a surviving copy.
        let scanned = self
            .reader
            .retained_roots(self.root.stamp.generation.get())?;
        if scanned.roots.last() != Some(&self.root) {
            return Err(Error::AmbiguousRoots);
        }
        read_bound_range(
            &self.reader,
            self.root,
            |bytes| {
                if let Some(image) = &self.catalog_image {
                    return Ok(bytes == image.bytes);
                }
                // The exact catalog frame has just authenticated in full.
                // Recheck the selected live row without retaining a second
                // copy of the complete catalog or dropping sibling checks.
                Ok(Tree::Catalog.rows(bytes)?.any(|row| {
                    row[8..24] == self.id.0
                        && u64_at(row, 0) == 2
                        && u64_at(row, 24) == self.volume.capacity
                        && row[32..] == encode_ref(&self.volume.manifest)
                }))
            },
            &self.volume,
            offset,
            len,
        )
    }
}

/// Exclusive fixed-size export. No reopen/replay of old kernel requests.
pub struct AttachedVolume {
    remote_busy: std::sync::Weak<()>,
    remote_reads: (u64, u64),
    owner: LocalPool,
    packed: Option<PackedVolume>,
    pack_reads: (u64, u64),
    id: DatasetId,
    capacity: u64,
}
impl AttachedVolume {
    pub fn reclaim_live_frames(&mut self, limit: u16) -> Result<usize, Error> {
        self.owner.reclaim_live_frames(limit)
    }
    pub const MAX_IO_BYTES: usize = MAX_IO;
    pub fn open(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        expectation: impl Into<RootExpectation>,
    ) -> Result<Self, Error> {
        Self::open_reserved(path, identity, id, expectation, |_| Ok(()), Ok).map(|(disk, ())| disk)
    }
    /// Attach an existing volume to a fresh synchronous file port. Dataset
    /// admission and taking ownership use the same lock as subsequent writes.
    pub fn open_with_file_port(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        minimum: u64,
        port: Box<dyn crate::FileJoinPort>,
    ) -> Result<Self, Error> {
        Self::open_using(
            MemberReader::open_exclusive_synced(path, identity)?,
            id,
            minimum,
            |_| Ok(()),
            |_, _| Ok(()),
            Ok,
            |w| JoinedMember::with_port(w, port),
        )
        .map(|(disk, ())| disk)
    }
    /// Check the exact tip (if required) and frontend geometry while the same
    /// exclusive lock protects selection, repair and takeover publication.
    pub fn open_admitted<T>(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        minimum: u64,
        digest: Option<[u8; 32]>,
        admit: impl FnOnce(u64) -> Result<T, Error>,
    ) -> Result<(Self, T), Error> {
        Self::open_reserved(
            path,
            identity,
            id,
            RootExpectation {
                minimum_generation: minimum,
                expected_digest: digest,
            },
            admit,
            Ok,
        )
    }
    /// Reserve a caller-owned resource under the same lock, after all admission
    /// checks but before repair or takeover. On later failure the resource drops.
    pub fn open_reserved<S, T>(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        expectation: impl Into<RootExpectation>,
        admit: impl FnOnce(u64) -> Result<S, Error>,
        reserve: impl FnOnce(S) -> Result<T, Error>,
    ) -> Result<(Self, T), Error> {
        Self::open_using(
            MemberReader::open_exclusive_synced(path, identity)?,
            id,
            expectation,
            |_| Ok(()),
            |n, _| admit(n),
            reserve,
            JoinedMember::new,
        )
    }
    /// Admit frontend geometry and an exact root before arming a private file
    /// port. Reuse the locked member for takeover and later volume I/O.
    pub fn open_admitted_with_file_port<T>(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        root: RootStamp,
        port: Box<dyn crate::FileJoinPort>,
        admit: impl FnOnce(u64) -> Result<T, Error>,
    ) -> Result<(Self, T), Error> {
        Self::open_reserved_with_file_port(path, identity, id, root, port, admit, Ok)
    }
    /// Reserve frontend resources only after the exact root, volume and space
    /// have passed admission, and before the supplied port is armed.
    pub fn open_reserved_with_file_port<S, T>(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        root: RootStamp,
        port: Box<dyn crate::FileJoinPort>,
        admit: impl FnOnce(u64) -> Result<S, Error>,
        reserve: impl FnOnce(S) -> Result<T, Error>,
    ) -> Result<(Self, T), Error> {
        Self::open_using(
            MemberReader::open_exclusive_synced(path, identity)?,
            id,
            root.generation.get(),
            |stamp| root.confirm_exact(stamp),
            |n, _| admit(n),
            reserve,
            |writer| JoinedMember::with_port(writer, port),
        )
    }
    fn open_using<S, T>(
        member: MemberReader,
        id: DatasetId,
        expectation: impl Into<RootExpectation>,
        check_root: impl FnOnce(RootStamp) -> Result<(), Error>,
        admit: impl FnOnce(u64, crate::MemberFormat) -> Result<S, Error>,
        reserve: impl FnOnce(S) -> Result<T, Error>,
        join: impl FnOnce(FreshMember) -> Result<JoinedMember, Error>,
    ) -> Result<(Self, T), Error> {
        let (pending, selected) =
            PendingTakeover::inspect_member(member, expectation.into(), |view| {
                check_root(view.stamp())?;
                let capacity = mount_selection::volume(&view.catalog, id)?.capacity;
                Ok((capacity, admit(capacity, view.reader.format())?))
            })?;
        let (capacity, geometry) = selected;
        let (owner, geometry) =
            pending.finish(0, || reserve(geometry), join, JoinedMember::publish_root)?;
        Ok((
            Self {
                owner,
                id,
                capacity,
                packed: None,
                pack_reads: (0, 0),
                remote_busy: Default::default(),
                remote_reads: (0, 0),
            },
            geometry,
        ))
    }
    /// Only the plain, software-owned redo profile opts into Linux write-through.
    pub fn writes_through(&self) -> bool {
        self.owner.format() == crate::MemberFormat::Replayable
    }
    pub fn capacity(&self) -> u64 {
        self.capacity
    }
    pub fn read(&mut self, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        self.read_completed(offset, len, |_, _, _| None)
    }
    fn read_completed<'reply>(
        &mut self,
        offset: u64,
        len: usize,
        mut substitute: impl FnMut(&PackedVolume, RootStamp, &crate::PackedFrame) -> Option<&'reply [u8]>,
    ) -> Result<Vec<u8>, Error> {
        let with = |p: &PackedVolume, root, row: &crate::PackedFrame, _: Option<&crate::PackedFrame>| {
            Ok::<_, std::convert::Infallible>(substitute(p, root, row))
        };
        match self.read_using(offset, len, false, with)? {
            std::ops::ControlFlow::Continue(bytes) => Ok(bytes),
            std::ops::ControlFlow::Break(never) => match never {},
        }
    }
    // A copy miss may suspend this request. It is not a storage error or a hole.
    fn read_using<'reply, B>(
        &mut self,
        offset: u64,
        len: usize,
        member_before_probe: bool,
        mut miss: impl FnMut(
            &PackedVolume,
            RootStamp,
            &crate::PackedFrame,
            Option<&crate::PackedFrame>,
        ) -> Result<Option<&'reply [u8]>, B>,
    ) -> Result<std::ops::ControlFlow<B, Vec<u8>>, Error> {
        enum Stop<B> {
            Storage(Error),
            Pending(B),
        }
        impl<B> From<Error> for Stop<B> {
            fn from(e: Error) -> Self {
                Self::Storage(e)
            }
        }
        self.owner.member.require_writer()?;
        let end = range(self.capacity, offset, len)?;
        let result = (|| {
            let (stamp, roots) = self.owner.member.head.ok_or(Error::NoPublishedRoot)?;
            let held = RecoveredRoot { stamp, roots };
            let reader = self.owner.member.reader();
            let scan = reader.retained_roots(stamp.generation.get())?;
            scan.held_tip(held)?;
            let v = mount_selection::volume(&self.owner.catalog, self.id)?;
            verify_read_binding(
                reader,
                held,
                |bytes| catalog_matches(&self.owner.catalog, bytes),
                v,
                offset,
                end,
            )?;
            let mut packed = self.packed.as_ref().map(|copy| (copy, copy.reader()));
            let mut bytes = read_data(v.capacity, offset, len, |q, piece, out| {
                let Some(p) = v.chunks.get(&q) else {
                    return Ok(false);
                };
                if let Some((copy, pack_reader)) = &mut packed {
                    if let Some(row) = copy.matching_frame(q, &p.frame) {
                        if let Ok(appended) = copy.with_frame(pack_reader, q, row, &v.chunks, end,
                            |bytes| append_piece(out, bytes, piece.clone()))
                        {
                            self.pack_reads.0 = self.pack_reads.0.saturating_add(1);
                            return Ok(appended?);
                        }
                        // A failed member read is only final if neither exact
                        // pack candidate can satisfy this request.
                        let member_error = if member_before_probe {
                            match reader.with_frame(p, |bytes| append_piece(out, bytes, piece.clone())) {
                                Ok(appended) => {
                                    self.pack_reads.1 = self.pack_reads.1.saturating_add(1);
                                    return Ok(appended?);
                                }
                                Err(error) => Some(error),
                            }
                        } else { None };
                        // Only the two frames of one aligned block can share
                        // a rescue. The same binding already covers both.
                        let second = if member_error.is_some() && stamp == copy.stamp()
                            && len == FRAME_BYTES && offset % BLOCK == 0
                            && q == offset / CHUNK && q + 1 == (end - 1) / CHUNK
                        {
                            v.chunks.get(&(q + 1)).and_then(|next| {
                                let other = copy.matching_frame(q + 1, &next.frame)?;
                                ((row.adjacent_at(other, 1) || row.pack() != other.pack())
                                    && copy.with_frame(pack_reader, q + 1, other, &v.chunks, end, |_| ()).is_err()
                                    && reader.with_frame(next, |_| ()).is_err()).then_some(other)
                            })
                        } else {
                            None
                        };
                        if let Some(bytes) = miss(copy, stamp, row, second).map_err(Stop::Pending)? {
                            return Ok(append_piece(out, bytes, piece)?);
                        }
                        self.pack_reads.1 = self.pack_reads.1.saturating_add(1);
                        if let Some(error) = member_error {
                            return Err(Stop::Storage(error));
                        }
                    }
                }
                Ok(append_member_piece(reader, Some(p), piece, out)?)
            })?;
            if let Some(intent) = self
                .owner
                .intent
                .as_ref()
                .filter(|batch| batch.dataset == self.id)
            {
                intent.read_overlay(reader, held.stamp, offset, end, &mut bytes)?;
            }
            Ok(bytes)
        })();
        match result {
            Ok(bytes) => Ok(std::ops::ControlFlow::Continue(bytes)),
            Err(Stop::Pending(probe)) => Ok(std::ops::ControlFlow::Break(probe)),
            Err(Stop::Storage(e)) => {
                self.owner.member.fence();
                Err(e)
            }
        }
    }
    pub fn write(&mut self, offset: u64, bytes: &[u8]) -> Result<RootStamp, Error> {
        self.owner.write_volume(self.id, offset, bytes)
    }
    /// A host block write may reclaim a bounded set of slots before staging.
    pub fn write_with_reclaim(&mut self, offset: u64, data: &[u8]) -> Result<RootStamp, Error> {
        self.owner.update_volume(
            self.id,
            offset,
            VolumeUpdate::Write(data),
            LocalPool::reserve_block_write,
        )
    }
    /// Complete a stable block write without fabricating a checkpoint stamp.
    pub fn complete_block_write(&mut self, offset: u64, data: &[u8]) -> Result<(), Error> {
        self.owner.log_volume_write(self.id, offset, data)
    }
    /// Write zeroes without turning a mapped chunk into a hole. Already absent
    /// chunks stay absent; as with an ordinary write, a nonempty request commits.
    pub fn write_zeroes(&mut self, offset: u64, len: usize) -> Result<RootStamp, Error> {
        self.owner.update_volume(
            self.id,
            offset,
            VolumeUpdate::Zero(len),
            LocalPool::reserve_block_write,
        )
    }
    pub fn discard(&mut self, offset: u64, len: usize) -> Result<RootStamp, Error> {
        self.owner.update_volume(
            self.id,
            offset,
            VolumeUpdate::Discard(len),
            LocalPool::reserve_block_write,
        )
    }
    pub fn flush(&mut self) -> Result<RootStamp, Error> {
        self.owner.checkpoint_intents()?;
        let (id, capacity) = (self.id, self.capacity);
        self.owner
            .member
            .sync_held_volume(|view| match view.volume_capacity(id) {
                Some(found) if found == capacity => Ok(()),
                _ => Err(Error::InvalidVolume),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_binding_matches_the_full_canonical_encoding() {
        let t = tempfile::tempdir().unwrap();
        let member = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let fs = DatasetId([1; 16]);
        let volume = DatasetId([2; 16]);
        let mut owner =
            LocalPool::create_new(&member, id, 2 * LABEL_AREA_BYTES + 48 * BLOCK).unwrap();
        owner.create_volume(volume, BLOCK).unwrap();
        owner.create_filesystem(fs).unwrap();
        drop(owner);
        let reader = MemberReader::open(&member, id).unwrap();
        let view = reader.recover_pool(0).unwrap();
        let catalog = &view.catalog;
        let encoded = reader.read_frame(&view.root.roots.catalog).unwrap();
        let Dataset::Filesystem(filesystem) = &catalog[&fs.0] else {
            panic!("expected a filesystem row");
        };
        let Dataset::Volume(block) = &catalog[&volume.0] else {
            panic!("expected a volume row");
        };
        let mut rows = Vec::new();
        for (id, tag, capacity, manifest) in [
            (fs, 1u64, 0, filesystem.manifest),
            (volume, 2, BLOCK, block.manifest),
        ] {
            rows.extend_from_slice(&tag.to_le_bytes());
            rows.extend_from_slice(&id.0);
            rows.extend_from_slice(&capacity.to_le_bytes());
            push_ref(&mut rows, &manifest);
        }
        assert_eq!(encoded, Tree::Catalog.encode(&rows).unwrap());
        assert!(catalog_matches(catalog, &encoded).unwrap());
        let mut changed = encoded.clone();
        for i in 0..encoded.len() {
            changed[i] ^= 1;
            assert!(!catalog_matches(catalog, &changed).unwrap(), "byte {i}");
            changed[i] ^= 1;
            assert!(!catalog_matches(catalog, &encoded[..i]).unwrap(), "length {i}");
        }
        changed.push(0);
        assert!(!catalog_matches(catalog, &changed).unwrap());
        let start = encoded.len() - rows.len();
        let stride = Tree::Catalog.stride();
        changed.pop();
        changed[start..].rotate_left(stride);
        assert!(!catalog_matches(catalog, &changed).unwrap());
    }

    #[test]
    fn allocator_encoding_only_emits_a_layout_suffix() {
        let layout = crate::Layout::new(2 * LABEL_AREA_BYTES + 8 * BLOCK).unwrap();
        let end = layout.backup();
        assert!(matches!(
            encode_allocator(end - 1, layout),
            Err(Error::InvalidAllocation)
        ));
        assert!(matches!(
            encode_allocator(LABEL_AREA_BYTES - BLOCK, layout),
            Err(Error::InvalidAllocation)
        ));
        assert!(matches!(
            encode_allocator(end + BLOCK, layout),
            Err(Error::NoSpace)
        ));
        let full = encode_allocator(end, layout).unwrap();
        assert_eq!(Tree::Free.rows(&full).unwrap().len(), 0);
        let remainder = encode_allocator(end - BLOCK, layout).unwrap();
        let mut rows = Tree::Free.rows(&remainder).unwrap();
        let row = rows.next().unwrap();
        assert_eq!((u64_at(row, 0), u64_at(row, 8)), (end - BLOCK, BLOCK));
        assert_eq!(rows.len(), 0);
    }

    #[test]
    fn retained_live_ids_accept_growth_but_not_omission_or_kind_change() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let volume = DatasetId([2; 16]);
        let fs = DatasetId([1; 16]);
        let mut owner =
            LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 48 * BLOCK).unwrap();
        owner.create_volume(volume, BLOCK).unwrap();
        owner.create_filesystem(fs).unwrap();
        drop(owner);
        let reader = MemberReader::open(&path, id).unwrap();
        let old = reader.recover_pool(0).unwrap();
        let g = old.stamp().generation;
        let child = g.checked_add(1).unwrap();
        // Use decoded observations only. Do not construct a damaged on-disk root.
        for target in [fs, volume] {
            let other = if target == fs { volume } else { fs };
            let mut observed = old.catalog.clone();
            observed.remove(&target.0);
            for replace in [false, true] {
                if replace {
                    observed.insert(target.0, old.catalog[&other.0].clone());
                }
                let err = old
                    .check_live_successor(&observed, child)
                    .expect_err("lost or rebound live ID");
                assert!(
                    matches!(err,Error::LiveDatasetDiscontinuity{dataset,previous,current} if dataset==target && previous==g && current==child)
                );
            }
        }
        let mut grown = old.catalog.clone();
        let Some(Dataset::Volume(v)) = grown.get_mut(&volume.0) else {
            unreachable!()
        };
        v.capacity += BLOCK;
        grown.insert([3; 16], old.catalog[&fs.0].clone());
        old.check_live_successor(&grown, child).unwrap();
    }
    #[test]
    fn malformed_catalog_rows_are_not_retirement_evidence() {
        for (tag, generation, reserved) in
            [(3, 0u64, 0), (4, 1, 0), (3, 6, 0), (4, 5, 1), (5, 5, 0)]
        {
            let mut row = [0; 96];
            row[24..32].copy_from_slice(&generation.to_le_bytes());
            row[95] = reserved;
            assert!(matches!(
                Retirement::decode(tag, &row, 5),
                Err(Error::InvalidLeaf)
            ));
        }
    }

    use crate::VIRGIN;
    use tidefs_canonical_frame::{encode_into, FRAME_BYTES};
    #[test]
    fn repair_receipt_refuses_a_lost_predecessor_copy_even_if_the_tip_still_recovers() {
        use std::{fs::OpenOptions, os::unix::fs::FileExt};
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let size = 2 * LABEL_AREA_BYTES + 20 * BLOCK;
        let mut pool = LocalPool::create_new(&path, id, size).unwrap();
        let tip = pool.create_volume(DatasetId([4; 16]), BLOCK).unwrap();
        drop(pool);
        let raw = OpenOptions::new().write(true).open(&path).unwrap();
        raw.write_all_at(&[0; FRAME_BYTES], BLOCK).unwrap();
        raw.sync_all().unwrap();
        let expectation = RootExpectation {
            minimum_generation: tip.generation.get(),
            expected_digest: Some(tip.digest),
        };
        let (locked, ()) = PendingTakeover::inspect(&path, id, expectation, |_| Ok(())).unwrap();
        assert_eq!(locked.member.repair_missing(&locked.scanned).unwrap(), 1);
        // Per-copy sync and readback have finished. Losing an unrelated copy
        // still invalidates the operator's final repair receipt.
        raw.write_all_at(&[0; FRAME_BYTES], size - LABEL_AREA_BYTES + 2 * BLOCK)
            .unwrap();
        raw.sync_all().unwrap();
        let (after, view) = locked.member.inspect_pool(expectation).unwrap();
        assert_eq!(view.stamp(), tip);
        assert!(matches!(
            after.check_repair(&locked.scanned),
            Err(Error::ReadbackMismatch)
        ));
    }
    #[test]
    fn refused_port_drops_reservation_without_repairing_missing_descriptor() {
        use std::{fs, io, os::unix::fs::FileExt};
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let volume = DatasetId([4; 16]);
        let mut p = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 20 * BLOCK).unwrap();
        let tip = p.create_volume(volume, BLOCK).unwrap();
        drop(p);
        let raw = fs::OpenOptions::new().write(true).open(&path).unwrap();
        raw.write_all_at(&[0; FRAME_BYTES], (1 + tip.generation.get() % 2) * BLOCK)
            .unwrap();
        raw.sync_all().unwrap();
        drop(raw);
        let damaged = fs::read(&path).unwrap();
        let reservation = t.path().join("reserved");
        // Inject refusal at the same constructor boundary as a failed port arm.
        let refused = LocalPool::import_using(
            &path,
            id,
            tip.generation.get(),
            0,
            |view| {
                assert_eq!(view.stamp(), tip);
                Ok(())
            },
            |()| {
                let guard = tempfile::Builder::new()
                    .prefix("reserved")
                    .rand_bytes(0)
                    .tempdir_in(t.path())?;
                assert_eq!(guard.path(), reservation);
                Ok(guard)
            },
            |_| {
                assert!(reservation.is_dir());
                Err(io::Error::other("port refused").into())
            },
            |_, _| panic!("published after port refusal"),
        );
        assert!(matches!(refused,Err(Error::Io(e)) if e.to_string()=="port refused"));
        assert!(!reservation.exists());
        assert!(
            fs::read(&path).unwrap() == damaged,
            "port refusal changed a descriptor"
        );
        let reader = MemberReader::open(&path, id).unwrap();
        assert_eq!(reader.recover_pool(0).unwrap().stamp(), tip);
    }
    #[test]
    fn visible_takeover_is_not_authority_to_open_a_corrupt_filesystem() {
        use std::{fs, os::unix::fs::FileExt};
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let dataset = DatasetId([4; 16]);
        let mut pool = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 48 * BLOCK).unwrap();
        pool.create_filesystem(dataset).unwrap();
        let marker = b"final-check-file-payload";
        let prior = pool.create_file(dataset, b"retained", marker).unwrap();
        drop(pool);
        let before = fs::read(&path).unwrap();
        let mut hits = before
            .windows(marker.len())
            .enumerate()
            .filter(|(_, b)| *b == marker);
        let (byte, _) = hits.next().unwrap();
        assert!(hits.next().is_none());
        let mut successor = None;
        let result = LocalPool::import_using(
            &path,
            id,
            prior.generation.get(),
            0,
            |_| Ok(()),
            Ok,
            JoinedMember::new,
            |w, r| {
                let stamp = w.publish_root(r)?;
                successor = Some(stamp);
                // File-backed fault after both descriptor receipts, before returning the writer.
                w.reader().file.write_all_at(b"!", byte as u64)?;
                w.reader().file.sync_all()?;
                Ok(stamp)
            },
        );
        let stamp = successor.unwrap();
        assert!(
            matches!(result, Err(Error::TakeoverUnverified { published, cause })
            if published == stamp && matches!(*cause, Error::Frame(tidefs_canonical_frame::FrameError::DigestMismatch))),
            "a corrupt graph must refuse the writer and name only the published stamp"
        );
        let reader = MemberReader::open(&path, id).unwrap();
        assert_eq!(
            reader.recover_root(stamp.generation.get()).unwrap().stamp,
            stamp
        );
        assert!(matches!(
            reader.recover_pool(stamp.generation.get()),
            Err(Error::Frame(
                tidefs_canonical_frame::FrameError::DigestMismatch
            ))
        ));
        if let Some(dst) = std::env::var_os("TIDEFS_TEST_REFUSED_TAKEOVER_IMAGE") {
            let mut out = fs::File::create_new(dst).unwrap();
            std::io::copy(&mut fs::File::open(&path).unwrap(), &mut out).unwrap();
            out.sync_all().unwrap();
        }
    }
    #[test]
    fn loss_of_either_descriptor_after_publication_refuses_ownership_not_read_recovery() {
        use std::{fs, os::unix::fs::FileExt};
        let t = tempfile::tempdir().unwrap();
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let original = t.path().join("healthy");
        let size = 2 * LABEL_AREA_BYTES + 20 * BLOCK;
        let mut pool = LocalPool::create_new(&original, id, size).unwrap();
        let prior = pool.create_volume(DatasetId([4; 16]), 8192).unwrap();
        drop(pool);
        for (role, g) in [
            ("prior", prior.generation.get()),
            ("successor", prior.generation.get() + 1),
        ] {
            for base in [0, size - LABEL_AREA_BYTES] {
                let p = t.path().join(format!("{role}-{base}"));
                fs::copy(&original, &p).unwrap();
                let off = base + (1 + g % 2) * BLOCK;
                let result = LocalPool::import_using(
                    &p,
                    id,
                    prior.generation.get(),
                    0,
                    |_| Ok(()),
                    Ok,
                    JoinedMember::new,
                    |w, r| {
                        let written = w.publish_root(r)?;
                        w.reader().file.write_all_at(&[0; FRAME_BYTES], off)?;
                        w.reader().file.sync_all()?;
                        Ok(written)
                    },
                );
                let reader = MemberReader::open(&p, id).unwrap();
                let view = reader.recover_pool(prior.generation.get() + 1).unwrap();
                assert!(
                    matches!(result, Err(Error::TakeoverUnverified { published, cause })
                    if published == view.stamp() && matches!(*cause, Error::AmbiguousRoots)),
                    "{role}, base {base}"
                );
                assert_eq!(view.stamp().generation.get(), prior.generation.get() + 1);
                assert_eq!(view.volume_capacity(DatasetId([4; 16])), Some(8192));
                let mut missing = [1; FRAME_BYTES];
                reader.file.read_exact_at(&mut missing, off).unwrap();
                assert_eq!(
                    missing, [0; FRAME_BYTES],
                    "refusal repaired {role}, base {base}"
                );
            }
        }
    }

    #[test]
    fn creation_receipt_requires_the_exact_published_stamp_and_empty_requested_row() {
        let t = tempfile::tempdir().unwrap();
        let identity = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([3; 16]);
        let volume = DatasetSpec::Volume { capacity: BLOCK };
        // Every case uses ordinary writer operations and a recoverable graph.
        for case in ["stamp", "id", "kind", "capacity", "allocated", "populated"] {
            let path = t.path().join(case);
            let mut owner =
                LocalPool::create_new(&path, identity, 2 * LABEL_AREA_BYTES + 48 * BLOCK).unwrap();
            let (mut published, mut requested, mut row) = (
                match case {
                    "populated" => {
                        owner.create_filesystem(id).unwrap();
                        owner.create_file(id, b"entry", b"bytes").unwrap()
                    }
                    "allocated" => {
                        owner.create_volume(id, BLOCK).unwrap();
                        owner.write_volume(id, 0, b"bytes").unwrap()
                    }
                    _ => owner.create_volume(id, BLOCK).unwrap(),
                },
                volume,
                id,
            );
            let actual = published;
            match case {
                "stamp" => published.digest[0] ^= 1,
                "id" => row = DatasetId([4; 16]),
                "kind" | "populated" => requested = DatasetSpec::Filesystem,
                "capacity" => {
                    requested = DatasetSpec::Volume {
                        capacity: 2 * BLOCK,
                    }
                }
                _ => {}
            }
            let before = std::fs::read(&path).unwrap();
            let e = owner
                .confirm_creation(published, row, requested)
                .unwrap_err();
            assert!(
                matches!(e,Error::CreationUnconfirmed {published:p,ref cause} if p==published && matches!(**cause,Error::ReadbackMismatch)),
                "{case}: {e}"
            );
            assert_eq!(std::fs::read(&path).unwrap(), before, "{case}");
            let reader = MemberReader::open(&path, identity).unwrap();
            assert_eq!(
                reader
                    .recover_pool(actual.generation.get())
                    .unwrap()
                    .stamp(),
                actual
            );
        }
    }
    #[test]
    fn confirmed_frame_with_wrong_receipt_cannot_publish_through_attached_volume() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let vol = DatasetId([3; 16]);
        let size = 2 * LABEL_AREA_BYTES + 32 * BLOCK;
        let mut pool = LocalPool::create_new(&path, id, size).unwrap();
        pool.create_volume(vol, BLOCK).unwrap();
        pool.write_volume(vol, 0, b"old").unwrap();
        drop(pool);
        let mut attached = AttachedVolume::open(&path, id, vol, 0).unwrap();
        let prior = attached.flush().unwrap();
        let offset = attached.owner.member.next;
        // The adapter executes the real file write, sync and readback. Change
        // only the delivered handle between the receipt FIFO and its consumer.
        attached.owner.member.corrupt_next_delivery = true;
        assert!(matches!(
            attached.write(0, b"new"),
            Err(Error::InvalidReceiptTransfer)
        ));
        assert!(matches!(attached.flush(), Err(Error::WriterFenced)));
        assert!(matches!(
            attached.write(0, b"retry"),
            Err(Error::WriterFenced)
        ));
        drop(attached);
        let reader = MemberReader::open(&path, id).unwrap();
        let view = reader.recover_pool(prior.generation.get()).unwrap();
        assert_eq!(view.stamp(), prior);
        assert_eq!(view.read_volume(vol, 0, 3).unwrap(), b"old");
        let mut data = vec![0; MAX_PAYLOAD];
        data[..3].copy_from_slice(b"new");
        let frame = encode_into(
            key(vol, Kind::Data, 0, prior.generation.checked_add(1).unwrap()),
            &data,
            &mut [0; FRAME_BYTES],
        )
        .unwrap();
        let abandoned = FramePlacement {
            identity: id,
            offset,
            allocation_generation: VIRGIN,
            frame,
        };
        assert_eq!(reader.read_frame(&abandoned).unwrap(), data);
        drop(reader);
        let mut reopened = AttachedVolume::open(&path, id, vol, prior.generation.get()).unwrap();
        assert_eq!(reopened.read(0, 3).unwrap(), b"old");
        reopened.write(0, b"safe").unwrap();
        assert_eq!(reopened.read(0, 4).unwrap(), b"safe");
        drop(reopened);
        assert_eq!(
            MemberReader::open(&path, id)
                .unwrap()
                .read_frame(&abandoned)
                .unwrap(),
            data
        );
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
                    &encode_allocator(
                        LABEL_AREA_BYTES + start * BLOCK,
                        crate::Layout::new(size).unwrap(),
                    )
                    .unwrap(),
                )
                .unwrap();
            let chunks = BTreeMap::from([(0, expected)]);
            let manifest = w
                .persist_frame(
                    key(vol, Kind::Metadata, 0, g),
                    &volume_map::encode_leaf(&chunks).unwrap(),
                )
                .unwrap();
            let volumes = BTreeMap::from([(
                vol.0,
                Dataset::Volume(Volume {
                    capacity: BLOCK,
                    manifest,
                    chunks,
                    pages: BTreeMap::new(),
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
