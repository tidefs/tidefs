// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![forbid(unsafe_code)]
#![cfg(unix)]

//! Local member I/O on regular files and dedicated Linux filesystem voter
//! devices. Requires operator custody of the path and backing storage: the
//! label checks identity, not ownership.
//! Labels record whether member slots can be reused and how many external pack
//! slots are configured. These settings are independent of the label version.

mod authority_pack;
mod command;
mod completion;
mod pack_header;
#[cfg(target_os = "linux")]
mod pack_prepare;
pub use command::JoinCommand;
pub use completion::{CompletionRecord, JoinCompletion, JoinStatus};
#[cfg(target_os = "linux")]
mod filesystem_block;
mod import;
mod pack;
mod pack_s3;
pub use pack_s3::S3Mirror;
mod pack_service;
#[cfg(target_os = "linux")]
pub use pack::{PackQuotaCeilings, PackQuotaIdentity};
pub use pack::{PackDirectory, PackId, PackTarget, PackedFrame, Retirement as PackRetirement};
pub use pack_service::{PackProgress, PackWorker};
pub use pool::{PackBatch, PackReceipt, PackedVolume, VolumePackPlan};
mod leaf;
mod mount_space;
pub use mount_space::MountSpace;
mod pool;
mod filesystem_window;
mod pool_join;
pub use pool_join::{FileJoinPort, JoinEdge};
mod receipt;
mod receipt_queue;
pub use receipt_queue::{ReceiptOffer, ReceiptPositions};
mod root;
pub use pool::{
    AppendRecovery, AttachedNamespace, AttachedVolume, DatasetInventory, DatasetSpec,
    DirectoryEntries, FileHandle, FileRegion, FileEdit, FilesystemApplyCursor, FilesystemBinding,
    FilesystemRenameStamp, FilesystemVoterMember, LocalPool, NamedFile, NodeJobAction,
    NodeJobControl, NodeReclaimState, NodeReclaimStatus, PoolInventory, PoolView,
    ReadOnlyNamespace, ReadOnlyVolume, ReclaimWorker, RenameMode, RetiredKind, Retirement,
    VolumeChunk, VolumeProjection,
};
// Keep the provisioning API spelling; observations and creation share one type.
pub use pool::DatasetSpec as NewDataset;
pub use receipt::{
    CompletionTransfer, JoinRegistration, LocalReceipt, PreparedFrame, ReceiptSession,
    ResolvedJoin, SubmittedFrame, VerifyInput, VerifyOffer, WriteBinding,
};
pub use root::{PoolTree, RecoveredRoot, RootCopy, RootExpectation, RootPair, RootSet, RootStamp};
use tidefs_canonical_frame::member_label::{self, Profile};
pub use tidefs_canonical_frame::member_label::{MemberIdentity, LABEL_AREA_BYTES};
pub use tidefs_canonical_frame::DatasetId;

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io;
use std::num::NonZeroU64;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use tidefs_canonical_frame::{encode_into, verify, FrameError, FrameKey, FrameRef, FRAME_BYTES};

const BLOCK: u64 = FRAME_BYTES as u64;
const VIRGIN: NonZeroU64 = NonZeroU64::MIN;

/// Exact sector count for Linux block exports with 4 KiB logical blocks.
/// The end-of-device byte offset must fit in a signed 64-bit offset. This
/// is an export restriction, not a limit on the sparse on-disk volume.
pub fn linux_block_sectors(bytes: u64) -> Option<u64> {
    include!("linux_block_sectors.inc")
}

/// A candidate manifest entry, not proof of a committed root. On read this
/// entire reference must come from an independently trusted parent or caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FramePlacement {
    pub identity: MemberIdentity,
    pub offset: u64,
    pub allocation_generation: NonZeroU64,
    pub frame: FrameRef,
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Frame(FrameError),
    NotRegularFile,
    InvalidPackTarget,
    InvalidPack,
    StalePackCopy,
    AnonymousPackCapacity(io::Error),
    AnonymousPackIo(io::Error),
    ReadOnlyPackCreate(io::Error),
    UnconfirmedPackRetirement,
    PackRetirementSync(io::Error),
    PackRetirementHeader(io::Error),
    ReadOnlyPackUnlink(io::Error),
    LinkedPackSync(io::Error),
    LinkedPackReadback(io::Error),
    InvalidCapacity,
    LabelMismatch {
        offset: u64,
    },
    WrongMember,
    UnsupportedAllocationGeneration,
    InvalidOffset,
    NoSpace,
    WriterFenced,
    ReceiptIdExhausted,
    ReceiptBindingMismatch,
    ReceiptSlotsFull,
    ReceiptQueueFull,
    InvalidReceiptTransfer,
    ReceiptNotAdmitted,
    ReceiptSessionQuarantined,
    ReceiptSessionDraining,
    ReceiptUnavailable,
    InvalidJoinTransfer,
    InvalidJoinCommand,
    CommandNotAtHead,
    CompletionQueueFull,
    CompletionPositionExhausted,
    InvalidJoinCompletion,
    JoinFailed(JoinStatus),
    ReadbackMismatch,
    /// Root publication returned this stamp, but the final check did not admit a writer.
    TakeoverUnverified {
        published: RootStamp,
        cause: Box<Error>,
    },
    /// The caller obtained a verified writer, but its dataset edit did not return
    /// a publication receipt. A newer root may already be visible on recovery.
    DatasetChangeUnconfirmed {
        takeover: RootStamp,
        cause: Box<Error>,
    },
    CreationUnconfirmed {
        published: RootStamp,
        cause: Box<Error>,
    },
    MemberBusy,
    SeedTargetNotBlank,
    UnsupportedBacking,
    NoPublishedRoot,
    InvalidRoot,
    InvalidVolumeIntent,
    VolumeIntentNeedsReplay,
    InvalidLeaf,
    InvalidRetirementHistory,
    LiveDatasetDiscontinuity {
        dataset: DatasetId,
        previous: NonZeroU64,
        current: NonZeroU64,
    },
    UnsupportedRetirementRecord {
        dataset: DatasetId,
        kind: &'static str,
        generation: u64,
    },
    InvalidAllocation,
    ConflictingFrameContents {
        generation: NonZeroU64,
        revision: u64,
        offset: u64,
    },
    ConflictingRetainedSlot {
        generation: NonZeroU64,
        offset: u64,
    },
    UnretainedPrefixSlot {
        generation: NonZeroU64,
        offset: u64,
        previous: u64,
    },
    InvalidAllocatorSuffix {
        generation: NonZeroU64,
        start: u64,
        bytes: u64,
    },
    InvalidVolume,
    VolumeTailAllocated,
    ResizeUnconfirmed {
        published: RootStamp,
        cause: Box<Error>,
    },
    FilesystemVoterBound,
    FilesystemBindingMismatch,
    InvalidNamespace,
    InvalidName,
    NameExists,
    NameNotFound,
    DatasetExists,
    FilesystemNotFound,
    ExpectedFilesystem,
    ExpectedVolume,
    StaleHandle,
    ReadOnly,
    FileTooLarge,
    DetachedWrite,
    VolumeExists,
    VolumeNotFound,
    SnapshotExists,
    SnapshotNotFound,
    SnapshotSourceNotFound,
    SnapshotUnconfirmed {
        published: RootStamp,
        cause: Box<Error>,
    },
    ProfileLimit,
    AmbiguousRoots,
    BrokenRootLink {
        previous: NonZeroU64,
        current: NonZeroU64,
    },
    UnwitnessedRootPair {
        odd: bool,
        observed: RootPair,
    },
    RootBelowFloor,
    RootDigestMismatch,
    RootStampMismatch,
    RepairUnconfirmed {
        inspected: RootStamp,
        confirmed: usize,
        cause: Box<Error>,
    },
    RootRotationInProgress {
        primary: NonZeroU64,
        backup: NonZeroU64,
    },
    RootGenerationExhausted,
    RootCopyUnconfirmed {
        generation: NonZeroU64,
        backup: bool,
        cause: Box<Error>,
    },
    RootReadback {
        offset: u64,
    },
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<FrameError> for Error {
    fn from(e: FrameError) -> Self {
        Self::Frame(e)
    }
}
impl Error {
    /// Preserve the underlying errno when a transport only returns an I/O status.
    pub fn into_io(self) -> io::Error {
        match self {
            Self::Io(error)
            | Self::AnonymousPackCapacity(error)
            | Self::AnonymousPackIo(error)
            | Self::ReadOnlyPackCreate(error)
            | Self::PackRetirementSync(error)
            | Self::PackRetirementHeader(error)
            | Self::ReadOnlyPackUnlink(error)
            | Self::LinkedPackSync(error)
            | Self::LinkedPackReadback(error) => error,
            Self::RootCopyUnconfirmed { ref cause, .. } => match cause.as_ref() {
                Self::Io(error) => match error.raw_os_error() {
                    Some(errno) => io::Error::from_raw_os_error(errno),
                    None => io::Error::other(self),
                },
                _ => io::Error::other(self),
            },
            other => io::Error::other(other),
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) | Self::AnonymousPackCapacity(e) => write!(f, "member I/O: {e}"),
            Self::AnonymousPackIo(e) => write!(f, "write or sync unnamed auxiliary pack: {e}"),
            Self::ReadOnlyPackCreate(e) => write!(f, "create anonymous auxiliary pack: {e}"),
            Self::PackRetirementSync(e) => write!(f, "sync auxiliary pack retirement: {e}"),
            Self::PackRetirementHeader(e) => write!(f, "read retiring auxiliary pack header: {e}"),
            Self::ReadOnlyPackUnlink(e) => write!(f, "unlink retiring auxiliary pack: {e}"),
            Self::LinkedPackSync(e) => write!(f, "sync newly linked auxiliary pack: {e}"),
            Self::LinkedPackReadback(e) => write!(f, "read back newly linked auxiliary pack: {e}"),
            Self::UnconfirmedPackRetirement => {
                f.write_str("auxiliary pack retirement could not be confirmed")
            }
            Self::LiveDatasetDiscontinuity {dataset, previous, current} => write!(f,
                "live dataset {:032x} disappeared or changed type between retained generations {previous} and {current}", u128::from_be_bytes(dataset.0)),
            Self::ConflictingFrameContents { generation, revision, offset } => write!(f,
                "generation {generation} has conflicting contents for frame revision {revision} at byte {offset}"),
            Self::ConflictingRetainedSlot { generation, offset } => write!(f,
                "generation {generation} conflicts with the retained binding at byte {offset}"),
            Self::UnretainedPrefixSlot { generation, offset, previous } => write!(f,
                "generation {generation} references unretained byte {offset} below the previous allocator frontier {previous}"),
            Self::InvalidAllocatorSuffix { generation, start, bytes } => write!(f,
                "generation {generation} has invalid allocator suffix at byte {start} with length {bytes}"),
            Self::InvalidRetirementHistory => f.write_str("inconsistent dataset retirement between retained catalog roots"),
            Self::UnsupportedRetirementRecord { dataset, kind, generation } => write!(f,
                "{kind} {:032x} has a retirement record at generation {generation}; use pool status to inspect the retained catalog history", u128::from_be_bytes(dataset.0)),
            Self::FilesystemVoterBound => f.write_str("FilesystemVoterBound: local access is not allowed on an enrolled voter member"),
            Self::FilesystemBindingMismatch => f.write_str("FilesystemBindingMismatch: the filesystem seed or voter journal does not match the member"),
            Self::ExpectedFilesystem => {
                f.write_str("requested dataset is a volume, not a filesystem")
            }
            Self::ExpectedVolume => f.write_str("requested dataset is a filesystem, not a volume"),
            Self::RootCopyUnconfirmed { generation, backup, cause } => write!(f,
                "generation {generation} {} descriptor was not confirmed: {cause}; inspect the member before retrying",
                if *backup { "backup" } else { "primary" }),
            Self::BrokenRootLink { previous, current } => write!(f,
                "retained root generation {current} does not follow generation {previous}"),
            Self::UnwitnessedRootPair { odd, observed } => write!(f,"member storage: AmbiguousRoots: {} root pair has no valid copy (primary: {}, backup: {})",if *odd {"odd"} else {"even"},observed.primary,observed.backup),
            Self::RepairUnconfirmed { inspected, confirmed, cause } => write!(f,
                "repair incomplete for inspected generation {} ({}); descriptor copies confirmed: {confirmed}; {cause}; run pool status before retrying",
                inspected.generation, blake3::Hash::from_bytes(inspected.digest).to_hex()),
            Self::RootRotationInProgress { primary, backup } => write!(f,"member storage: RootRotationInProgress: {} root pair is mid-rotation (primary: generation {primary}, backup: generation {backup}); no descriptor copies repaired",if primary.get()%2==1 {"odd"} else {"even"}),
            Self::TakeoverUnverified { published, cause } => write!(f,
                "takeover root published at generation {} ({}), but final verification failed: {cause}; no writer opened; run pool status before retrying",
                published.generation, blake3::Hash::from_bytes(published.digest).to_hex()),
            Self::DatasetChangeUnconfirmed { takeover, cause } => write!(f,
                "writer takeover confirmed at generation {} ({}); dataset change not confirmed: {cause}; inspect the member before retrying",
                takeover.generation, blake3::Hash::from_bytes(takeover.digest).to_hex()),
            Self::ResizeUnconfirmed { published,cause } => write!(f,"volume resize published generation {} ({}), but readback failed: {cause}; inspect the member before retrying",published.generation,blake3::Hash::from_bytes(published.digest).to_hex()),
            Self::SnapshotUnconfirmed { published,cause }=>write!(f,"snapshot operation published generation {} ({}), but readback failed: {cause}; inspect the member before retrying",published.generation,blake3::Hash::from_bytes(published.digest).to_hex()),
            Self::CreationUnconfirmed { published, cause } => write!(f, "dataset creation published generation {} ({}), but readback failed: {cause}; inspect the member before retrying", published.generation, blake3::Hash::from_bytes(published.digest).to_hex()),
            other => write!(f, "member storage: {other:?}"),
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) | Self::AnonymousPackCapacity(e) | Self::AnonymousPackIo(e) | Self::ReadOnlyPackCreate(e)
            | Self::PackRetirementSync(e) | Self::PackRetirementHeader(e)
            | Self::ReadOnlyPackUnlink(e) | Self::LinkedPackSync(e)
            | Self::LinkedPackReadback(e) => Some(e),
            Self::RootCopyUnconfirmed { cause, .. }
            | Self::RepairUnconfirmed { cause, .. }
            | Self::SnapshotUnconfirmed { cause, .. }
            | Self::CreationUnconfirmed { cause, .. }
            | Self::TakeoverUnverified { cause, .. }
            | Self::DatasetChangeUnconfirmed { cause, .. }
            | Self::ResizeUnconfirmed { cause, .. } => Some(cause.as_ref()),
            _ => None,
        }
    }
}

/// Storage profile from both verified identity sectors. It describes the member,
/// not whether a root is recoverable or any space is immediately available.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum MemberFormat {
    AppendOnly,
    Reclaimable,
    Replayable,
    ExternalVolume,
    PackBank,
}
impl MemberFormat {
    pub fn name(self) -> &'static str {
        match self {
            Self::AppendOnly => "canonical-member-append-only",
            Self::Reclaimable => "canonical-member-reclaimable",
            Self::Replayable => "canonical-member-replayable",
            Self::ExternalVolume => "canonical-member-external-pack",
            Self::PackBank => "canonical-member-pack-bank",
        }
    }
    fn supports_filesystem_voter(self) -> bool {
        matches!(self, Self::AppendOnly | Self::Reclaimable)
    }
    pub fn supports_reuse(self) -> bool {
        matches!(
            self,
            Self::Reclaimable | Self::Replayable | Self::ExternalVolume | Self::PackBank
        )
    }
}
/// A root operation and its member format, observed under the same lock.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub struct LabeledRoot {
    pub stamp: RootStamp,
    pub format: MemberFormat,
}

#[derive(Clone, Copy)]
struct Layout {
    bank_slots: u8,
    size: u64,
    format: MemberFormat,
}

impl Layout {
    fn new(size: u64) -> Result<Self, Error> {
        if !member_label::valid_capacity(size) {
            return Err(Error::InvalidCapacity);
        }
        Ok(Self {
            size,
            format: MemberFormat::AppendOnly,
            bank_slots: 0,
        })
    }

    fn pack_slots(self) -> u8 {
        match self.format {
            MemberFormat::PackBank => self.bank_slots,
            MemberFormat::ExternalVolume => 1,
            _ => 0,
        }
    }
    fn external(self, p: &FramePlacement) -> bool {
        self.external_key(p.offset, &p.frame.key)
    }
    fn external_key(self, offset: u64, key: &FrameKey) -> bool {
        let pack_format = matches!(
            self.format,
            MemberFormat::ExternalVolume | MemberFormat::PackBank
        );
        let external = offset < u64::from(self.pack_slots());
        let volume_data =
            key.kind == tidefs_canonical_frame::Kind::Data && key.object.0 == *b"TIDE:VOL:RAW:v1\0";
        include!("external_read.in")
    }
    fn accepts(self, p: &FramePlacement) -> bool {
        if self.external(p) {
            return p.frame.key.version != 0
                && p.frame.key.version <= p.allocation_generation.get();
        }
        if self.format.supports_reuse() {
            p.allocation_generation.get() == p.frame.key.version
        } else {
            p.allocation_generation == VIRGIN
        }
    }

    fn backup(self) -> u64 {
        self.size - LABEL_AREA_BYTES
    }

    fn append_suffix_len(self, start: u64) -> Option<u64> {
        tidefs_canonical_frame::member_label::append_suffix_len(start, self.backup())
    }

    fn contains_frame(self, offset: u64) -> bool {
        offset % BLOCK == 0 && (LABEL_AREA_BYTES..self.backup()).contains(&offset)
    }
}

fn label_hash(b: &[u8]) -> [u8; 32] {
    *blake3::hash(b).as_bytes()
}

fn identity_label(id: MemberIdentity, layout: Layout) -> [u8; FRAME_BYTES] {
    let mut label = [0; FRAME_BYTES];
    let profile = match layout.format {
        MemberFormat::AppendOnly => Profile::AppendOnly,
        MemberFormat::Reclaimable => Profile::Reclaimable,
        MemberFormat::Replayable => Profile::Replayable,
        MemberFormat::ExternalVolume | MemberFormat::PackBank => {
            Profile::PackSlots(layout.pack_slots())
        }
    };
    member_label::encode_into(id, layout.size, profile, &mut label, label_hash);
    label
}

fn read_labels(
    file: &File,
    mut layout: Layout,
    expected_id: Option<MemberIdentity>,
) -> Result<(MemberIdentity, Layout), Error> {
    let mut bytes = [0; FRAME_BYTES];
    file.read_exact_at(&mut bytes, 0)?;
    let primary = member_label::check_primary(&bytes, layout.size, expected_id, label_hash)
        .ok_or(Error::LabelMismatch { offset: 0 })?;
    let offset = layout.backup();
    file.read_exact_at(&mut bytes, offset)?;
    let (id, profile) = primary
        .confirm_backup(&bytes)
        .ok_or(Error::LabelMismatch { offset })?;
    layout.format = match profile {
        Profile::AppendOnly => MemberFormat::AppendOnly,
        Profile::Reclaimable => MemberFormat::Reclaimable,
        Profile::Replayable => MemberFormat::Replayable,
        Profile::PackSlots(1) => MemberFormat::ExternalVolume,
        Profile::PackSlots(slots) => {
            layout.bank_slots = slots;
            MemberFormat::PackBank
        }
    };
    Ok((id, layout))
}

// A bounded dictionary of exact, previously authenticated sector images.
// A hit still requires a fresh read of the entire expected sector.
#[derive(Default)]
struct FrameImages {
    datasets: std::collections::BTreeMap<DatasetId, DatasetImages>,
    count: usize,
}

struct DatasetImages {
    // Also tracks a refused admission, without polling the host on every frame.
    checked: FramePlacement,
    slots: std::collections::BTreeMap<u64, (FramePlacement, Box<[u8]>)>,
    limit: usize,
    #[cfg(target_os = "linux")]
    _reservation: tidefs_cache_core::PeerReadReservation,
}

impl DatasetImages {
    fn open(placement: FramePlacement) -> Self {
        #[cfg(target_os = "linux")]
        let (_reservation, limit) = {
            use tidefs_cache_core::PeerReadReservation;
            let admission = PeerReadReservation::on_host(placement.identity.pool, placement.frame.key.dataset.0);
            let limit = match admission.status() {
                // Charge an extra sector per entry for its placement and index.
                "reserved" => PeerReadReservation::RESIDENT_BYTES / (2 * FRAME_BYTES),
                "not_configured" => FrameImages::LIMIT,
                _ => 0,
            };
            (admission, limit)
        };
        #[cfg(not(target_os = "linux"))]
        let limit = FrameImages::LIMIT;
        Self {
            checked: placement,
            slots: Default::default(),
            limit,
            #[cfg(target_os = "linux")]
            _reservation,
        }
    }
}

impl FrameImages {
    const LIMIT: usize = 2048;

    fn retain(&mut self, live: &std::collections::BTreeMap<u64, FramePlacement>) {
        let mut count = 0;
        self.datasets.retain(|_, bucket| {
            bucket.slots.retain(|at, (prior, _)| live.get(at) == Some(prior));
            count += bucket.slots.len();
            !bucket.slots.is_empty() || live.get(&bucket.checked.offset) == Some(&bucket.checked)
        });
        self.count = count;
    }

    fn verify(&mut self, p: &FramePlacement, bytes: &[u8]) -> Result<(), Error> {
        let id = p.frame.key.dataset;
        if id.0 == p.identity.pool {
            // Pool catalog, lifecycle and allocator aren't owned by a dataset.
            return Ok(verify(&p.frame, bytes).map(|_| ())?);
        }
        if let Some((_, image)) = self.datasets.get(&id)
            .and_then(|bucket| bucket.slots.get(&p.offset))
            .filter(|(prior, _)| prior == p)
        {
            return check_verified_image(&p.frame, image, bytes);
        }
        verify(&p.frame, bytes)?;
        let bucket = self.datasets.entry(id).or_insert_with(|| DatasetImages::open(*p));
        bucket.checked = *p;
        if bucket.slots.contains_key(&p.offset) || (bucket.slots.len() < bucket.limit && self.count < Self::LIMIT) {
            if bucket.slots.insert(p.offset, (*p, bytes.into())).is_none() {
                self.count += 1;
            }
        }
        Ok(())
    }
}

/// Read-only frame access. Reads never trust an on-media payload length, promote
/// a staging write to committed state, or repair a damaged label implicitly.
pub struct MemberReader {
    authority: Option<authority_pack::AuthorityPack>,
    file: File,
    identity: MemberIdentity,
    layout: Layout,
    // Cold verification may reconstruct a damaged frame. An established
    // writer verifies arena frames directly and fences on damage.
    replay_frames: bool,
    frame_images: std::sync::Mutex<FrameImages>,
}

impl MemberReader {
    pub fn identity(&self) -> MemberIdentity {
        self.identity
    }
    pub fn open(path: &Path, expected: MemberIdentity) -> Result<Self, Error> {
        Self::open_locked(path, expected, false)
    }

    // Settle earlier I/O under exclusive custody before examining the roots.
    fn open_exclusive_synced(path: &Path, expected: MemberIdentity) -> Result<Self, Error> {
        Self::open_writer_synced(path, expected, None)
    }
    fn open_writer_synced(
        path: &Path,
        expected: MemberIdentity,
        pack: Option<&Path>,
    ) -> Result<Self, Error> {
        let member = Self::open_using(path, expected, true, pack)?;
        member.file.sync_all()?;
        Ok(member)
    }

    fn open_locked(path: &Path, expected: MemberIdentity, writer: bool) -> Result<Self, Error> {
        Self::open_using(path, expected, writer, None)
    }
    /// Lock the member and the named pack directory for shared access. Neither
    /// is opened for write. Never auto-select a pack for older member formats.
    pub fn open_with_authoritative_pack(
        path: &Path,
        expected: MemberIdentity,
        pack: &Path,
    ) -> Result<Self, Error> {
        Self::open_using(path, expected, false, Some(pack))
    }
    fn open_using(
        path: &Path,
        expected: MemberIdentity,
        writer: bool,
        pack: Option<&Path>,
    ) -> Result<Self, Error> {
        let (file, layout) = Self::lock_file(path, writer)?;
        Self::from_open_description(file, layout, expected, writer, pack)
    }

    fn from_open_description(
        file: File,
        layout: Layout,
        expected: MemberIdentity,
        writer: bool,
        pack: Option<&Path>,
    ) -> Result<Self, Error> {
        let (_, layout) = read_labels(&file, layout, Some(expected))?;
        let authority = match (layout.pack_slots(), pack) {
            (slots, Some(dir)) if slots > 0 => Some(authority_pack::AuthorityPack::open(
                dir, expected, writer, slots,
            )?),
            (0, None) => None,
            _ => return Err(Error::UnsupportedBacking),
        };
        Ok(Self {
            file,
            identity: expected,
            layout,
            authority,
            replay_frames: layout.format == MemberFormat::Replayable,
            frame_images: Default::default(),
        })
    }
    /// Discover a candidate identity from matching canonical labels. This
    /// checks neither the root graph nor freshness and never grants a writer.
    pub fn scan_identity(path: &Path) -> Result<MemberIdentity, Error> {
        Self::scan_labels(path).map(|(id, _)| id)
    }

    fn lock_file(path: &Path, writer: bool) -> Result<(File, Layout), Error> {
        // Do not block opening a FIFO or follow a replaced final symlink before
        // checking the opened object's type. Ancestor custody is still required.
        let file = OpenOptions::new()
            .read(true)
            .write(writer)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(Error::NotRegularFile);
        }
        import::local_backing(&file)?;
        import::lock(&file, writer)?;
        // Re-read size under the lock: creation may have overlapped the first stat.
        let layout = Layout::new(file.metadata()?.len())?;
        Ok((file, layout))
    }

    pub fn format(&self) -> MemberFormat {
        self.layout.format
    }
    pub fn scan_labels(path: &Path) -> Result<(MemberIdentity, MemberFormat), Error> {
        let (file, layout) = Self::lock_file(path, false)?;
        read_labels(&file, layout, None).map(|(id, l)| (id, l.format))
    }
    fn check_placement(&self, reference: &FramePlacement) -> Result<(), Error> {
        if reference.identity != self.identity {
            return Err(Error::WrongMember);
        }
        if !self.layout.accepts(reference) {
            return Err(Error::UnsupportedAllocationGeneration);
        }
        if !self.layout.external(reference) && !self.layout.contains_frame(reference.offset) {
            return Err(Error::InvalidOffset);
        }
        Ok(())
    }
    pub fn read_frame(&self, reference: &FramePlacement) -> Result<Vec<u8>, Error> {
        self.with_frame(reference, <[u8]>::to_vec)
    }
    fn with_frame<T>(
        &self,
        reference: &FramePlacement,
        consume: impl FnOnce(&[u8]) -> T,
    ) -> Result<T, Error> {
        let bytes = self.read_raw_frame(reference)?;
        Ok(consume(
            &bytes[tidefs_canonical_frame::HEADER_BYTES..][..reference.frame.payload_len as usize],
        ))
    }
    // Both references must be readable by this member, and the two reads
    // must not need redo or any external authority. The caller retains the
    // ordinary path for every failed pair, including a failed verification.
    fn read_adjacent_append_frames<'a>(
        &self,
        first: &FramePlacement,
        second: &FramePlacement,
        buffer: &'a mut [u8; 2 * FRAME_BYTES],
    ) -> Option<(&'a [u8], &'a [u8])> {
        if self.layout.format != MemberFormat::AppendOnly
            || self.layout.external(first)
            || self.layout.external(second)
            || self.check_placement(first).is_err()
            || self.check_placement(second).is_err()
        {
            return None;
        }
        let start = first.offset.min(second.offset);
        if first.offset.abs_diff(second.offset) != BLOCK
            || !matches!(self.file.read_at(buffer, start), Ok(n) if n == buffer.len())
        {
            return None;
        }
        let (low, high) = buffer.split_at(FRAME_BYTES);
        let (a, b) = if first.offset == start {
            (low, high)
        } else {
            (high, low)
        };
        Some((
            verify(&first.frame, a).ok()?,
            verify(&second.frame, b).ok()?,
        ))
    }

    // Authenticate in the read buffer: graph walks do not need owned bytes.
    fn verify_frame(&self, reference: &FramePlacement) -> Result<(), Error> {
        if self.layout.external(reference) {
            return self.read_raw_frame(reference).map(|_| ());
        }
        self.check_placement(reference)?;
        self.read_verified_local_frame(reference, &mut [0; FRAME_BYTES])
    }

    fn read_raw_frame(&self, reference: &FramePlacement) -> Result<[u8; FRAME_BYTES], Error> {
        self.check_placement(reference)?;
        if self.layout.external(reference) {
            return self
                .authority
                .as_ref()
                .ok_or(Error::InvalidPack)?
                .read(reference.offset, &reference.frame);
        }
        let mut bytes = [0; FRAME_BYTES];
        self.read_verified_local_frame(reference, &mut bytes)?;
        Ok(bytes)
    }

    // Both callers check placement before passing a local offset here.
    fn read_verified_local_frame(
        &self,
        reference: &FramePlacement,
        bytes: &mut [u8; FRAME_BYTES],
    ) -> Result<(), Error> {
        let damage = match self.file.read_exact_at(bytes, reference.offset) {
            Ok(()) => match verify(&reference.frame, bytes) {
                Ok(_) => return Ok(()),
                Err(damage) => damage.into(),
            },
            Err(error) if self.replay_frames && error.raw_os_error() == Some(libc::EIO) => {
                error.into()
            }
            Err(error) => return Err(error.into()),
        };
        if !self.replay_frames {
            return Err(damage);
        }
        let Some(repaired) = root::read_repair(self, reference)? else {
            return Err(damage);
        };
        verify(&reference.frame, &repaired)?;
        *bytes = repaired;
        Ok(())
    }
}

// `image` and `reference` are sealed together by FreshMember::prepare_image.
// A complete readback of that exact image needs no second hash. On any
// difference, keep the full verifier's diagnostic; even a matching digest
// cannot turn different bytes into a successful write confirmation.
fn check_sealed_readback(
    reference: &FrameRef,
    image: &[u8; FRAME_BYTES],
    seen: &[u8; FRAME_BYTES],
) -> Result<(), Error> {
    check_verified_image(reference, image, seen)
}

fn check_verified_image(reference: &FrameRef, image: &[u8], seen: &[u8]) -> Result<(), Error> {
    if include!("different_frame_image.inc") {
        verify(reference, seen)?;
        return Err(Error::ReadbackMismatch);
    }
    Ok(())
}

// Only called on a fresh exclusively held file before label publication.
// A bounded buffer keeps initialization memory independent of member size.
fn zero_member(file: &File, size: u64) -> io::Result<()> {
    static ZEROES: [u8; 256 * 1024] = [0; 256 * 1024];
    let mut at = 0;
    while at < size {
        let len = (size - at).min(ZEROES.len() as u64) as usize;
        file.write_all_at(&ZEROES[..len], at)?;
        at += len as u64;
    }
    Ok(())
}

/// Exclusive writer. New allocations append unless the owner has marked a free
/// prefix slot on a reclaimable member. Initialization never formats an existing file.
pub struct FreshMember {
    recycled: Vec<u64>,
    spent_at: Option<RootStamp>,
    member: MemberReader,
    next: u64,
    head: Option<(RootStamp, RootSet)>,
    fenced: bool,
    owner_pid: u32,
    filesystem_window: Option<filesystem_window::Window>,
}

impl FreshMember {
    fn require_owner(&self) -> Result<(), Error> {
        if self.owner_pid != std::process::id() {
            Err(Error::WriterFenced)
        } else {
            Ok(())
        }
    }
    fn require_writer(&self) -> Result<(), Error> {
        self.require_owner()?;
        if self.fenced {
            Err(Error::WriterFenced)
        } else {
            Ok(())
        }
    }
    /// A quiescent read through the writer's own locked open description.
    pub fn reader(&self) -> &MemberReader {
        &self.member
    }

    pub fn create_new(path: &Path, id: MemberIdentity, size: u64) -> Result<Self, Error> {
        Self::create_with_layout(path, id, Layout::new(size)?, false)
    }
    fn create_with_layout(
        path: &Path,
        id: MemberIdentity,
        layout: Layout,
        zero_initialize: bool,
    ) -> Result<Self, Error> {
        let size = layout.size;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(parent)?;
        import::local_backing(&directory)?;
        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
        import::local_backing(&file)?;
        import::lock(&file, true)?;
        file.set_len(size)?;
        if zero_initialize {
            // No label or descriptor is offered until the newly created file
            // is fully initialized and durable. Leave an unlabeled file on
            // failure; do not unlink a path that may no longer name this file.
            include!("initialize_new_zeroes.inc");
        }
        if layout.format == MemberFormat::Replayable {
            // Materialize the zero-valued intent bytes while the new file is
            // private to this owner and before either identity is published.
            // Merely reserving unwritten extents still leaves conversions for
            // the first hot-path receipts. Existing members are never changed.
            let range = tidefs_canonical_frame::intent_wire::BLANK_BANKS;
            let zero = vec![0; (range.end - range.start) as usize];
            for label_start in [layout.backup(), 0] {
                file.write_all_at(&zero, label_start + range.start)?;
            }
        }
        let label = identity_label(id, layout);
        file.write_all_at(&label, layout.backup())?;
        file.write_all_at(&label, 0)?;
        file.sync_all()?;
        read_labels(&file, layout, Some(id))?;
        directory.sync_all()?;
        Ok(Self {
            member: MemberReader {
                authority: None,
                file,
                identity: id,
                layout,
                replay_frames: false,
                frame_images: Default::default(),
            },
            next: LABEL_AREA_BYTES,
            recycled: Vec::new(),
            spent_at: None,
            head: None,
            fenced: false,
            owner_pid: std::process::id(),
            filesystem_window: None,
        })
    }

    /// Write one new immutable frame, sync this file and verify readback.
    /// A returned placement covers this member only, not a file/volume transaction.
    /// An error after I/O starts leaves the outcome unknown and fences this handle.
    pub fn persist_frame(
        &mut self,
        key: FrameKey,
        payload: &[u8],
    ) -> Result<FramePlacement, Error> {
        let mut bytes = [0; FRAME_BYTES];
        let placement = self.prepare_image(key, payload, &mut bytes)?;
        self.write_prepared(placement, &bytes, File::sync_all)
    }

    fn prepare_image(
        &mut self,
        key: FrameKey,
        payload: &[u8],
        bytes: &mut [u8; FRAME_BYTES],
    ) -> Result<FramePlacement, Error> {
        self.require_writer()?;
        let offset = self.recycled.last().copied().unwrap_or(self.next);
        let allocation_generation = if self.member.layout.format.supports_reuse() {
            let generation = match self.head {
                Some((s, _)) => s
                    .generation
                    .checked_add(1)
                    .ok_or(Error::RootGenerationExhausted)?,
                None => VIRGIN,
            };
            if key.version != generation.get() {
                return Err(Error::UnsupportedAllocationGeneration);
            }
            generation
        } else {
            VIRGIN
        };
        if !self.member.layout.contains_frame(offset) {
            return Err(Error::NoSpace);
        }
        let frame = encode_into(key, payload, bytes)?;
        // A reclaimed position was marked under this exclusive owner and
        // is below the verified frontier. Only suffix spending needs a seal.
        if self.recycled.is_empty() {
            if let Some(window) = &mut self.filesystem_window {
                if let Err(e) = window.admit(&self.member, offset) {
                    self.fenced = true;
                    return Err(e);
                }
            }
        }
        Ok(FramePlacement {
            identity: self.member.identity,
            offset,
            allocation_generation,
            frame,
        })
    }

    // Called only for the placement prepared under this writer's exclusive borrow,
    // after its complete file readback. A prefix spend never rewinds the suffix.
    fn consume_slot(&mut self, offset: u64) {
        if let Some(grant) = self.recycled.pop() {
            assert_eq!(offset, grant);
            self.spent_at = self.head.map(|(s, _)| s);
        } else {
            assert_eq!(offset, self.next);
            self.next += BLOCK;
        }
    }
    fn write_prepared(
        &mut self,
        placement: FramePlacement,
        image: &[u8; FRAME_BYTES],
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<FramePlacement, Error> {
        include!("write_prepared.inc")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidefs_canonical_frame::{DatasetId, Kind, ObjectId, HEADER_BYTES};

    #[test]
    fn frame_image_credit_bounds_retention_but_not_fresh_authentication() {
        let key = FrameKey {
            kind: Kind::Data,
            object: ObjectId([3; 16]),
            version: 1,
            ordinal: 0,
            dataset: DatasetId([4; 16]),
        };
        let mut bytes = [0; FRAME_BYTES];
        let frame = encode_into(key, b"verified data", &mut bytes).unwrap();
        let first = FramePlacement {
            identity: MemberIdentity { pool: [1; 16], member: [2; 16] },
            offset: LABEL_AREA_BYTES,
            allocation_generation: NonZeroU64::MIN,
            frame,
        };
        let second = FramePlacement { offset: first.offset + BLOCK, ..first };
        let mut images = FrameImages::default();
        let mut bucket = DatasetImages::open(first);
        bucket.limit = 0;
        images.datasets.insert(key.dataset, bucket);
        images.verify(&first, &bytes).unwrap();
        assert_eq!(images.count, 0);
        images.datasets.get_mut(&key.dataset).unwrap().limit = 1;
        images.verify(&first, &bytes).unwrap();
        images.verify(&second, &bytes).unwrap();
        assert_eq!(images.count, 1);
        assert!(images.datasets[&key.dataset].slots.contains_key(&first.offset));
        let other_key = FrameKey { dataset: DatasetId([5; 16]), ..key };
        let mut other_bytes = [0; FRAME_BYTES];
        let frame = encode_into(other_key, b"other data", &mut other_bytes).unwrap();
        let other = FramePlacement { offset: second.offset + BLOCK, frame, ..first };
        let mut bucket = DatasetImages::open(other);
        bucket.limit = 1;
        images.datasets.insert(other_key.dataset, bucket);
        images.verify(&other, &other_bytes).unwrap();
        assert_eq!(images.count, 2);
        bytes[HEADER_BYTES] ^= 1;
        for p in [first, second] {
            assert!(matches!(images.verify(&p, &bytes), Err(Error::Frame(FrameError::DigestMismatch))));
        }
        images.retain(&[(other.offset, other)].into());
        assert_eq!(images.count, 1);
        assert!(!images.datasets.contains_key(&key.dataset));
        assert!(images.datasets[&other_key.dataset].slots.contains_key(&other.offset));
    }

    #[test]
    fn single_frame_writeback_refuses_corruption_after_backing_sync() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [1; 16],
            member: [2; 16],
        };
        let writer = FreshMember::create_new(&path, id, 2 * LABEL_AREA_BYTES + 2 * BLOCK).unwrap();
        let key = FrameKey {
            kind: Kind::Data,
            object: ObjectId([3; 16]),
            version: 1,
            ordinal: 0,
            dataset: DatasetId([4; 16]),
        };
        let mut session = writer.receipt_session(NonZeroU64::MIN).unwrap();
        let prepared = session.prepare(key, b"sealed").unwrap();
        let offset = prepared.binding().placement.offset + HEADER_BYTES as u64;
        let result = prepared.submit().persist_with(|file| {
            file.sync_all()?;
            file.write_all_at(b"!", offset)?;
            file.sync_all()
        });
        assert!(matches!(
            result,
            Err(Error::Frame(FrameError::DigestMismatch))
        ));
        assert!(session.receipt_head().unwrap().is_none());
        assert!(session.poll_completion().unwrap().is_none());
        assert!(matches!(
            session.prepare(key, b"retry"),
            Err(Error::WriterFenced)
        ));
    }

    #[test]
    fn lost_flush_result_fences_writer_even_if_bytes_reached_the_backing_file() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [1; 16],
            member: [2; 16],
        };
        let writer = FreshMember::create_new(&path, id, 2 * LABEL_AREA_BYTES + 2 * BLOCK).unwrap();
        let key = FrameKey {
            kind: Kind::Data,
            object: ObjectId([3; 16]),
            version: 1,
            ordinal: 0,
            dataset: DatasetId([4; 16]),
        };
        // Complete the real file sync but report an error to the writer. It
        // must not issue a receipt, retry the slot, or assume missing bytes.
        let mut session = writer.receipt_session(NonZeroU64::MIN).unwrap();
        let confirmed = session.prepare(key, b"known").unwrap();
        let first = confirmed.binding();
        let submitted = confirmed.submit();
        let first_command = submitted.command();
        let confirmed = submitted.persist().unwrap();
        let prepared = session.prepare(key, b"maybe").unwrap();
        let uncertain = prepared.binding();
        let submitted = prepared.submit();
        let uncertain_command = submitted.command();
        let err = submitted.persist_with(|file| {
            file.sync_all()?;
            Err(io::Error::other("injected lost barrier outcome"))
        });
        assert!(matches!(err, Err(Error::Io(_))));
        // Fencing writes doesn't discard the live table. Suppress the failed
        // write, but allow an earlier independent confirmation to drain.
        session.request_abort(&uncertain).unwrap();
        session
            .observe_start(&first_command, 4, &first.join_start(), 2)
            .unwrap();
        session
            .observe_start(&uncertain_command, 4, &uncertain.join_start(), 2)
            .unwrap();
        session.post_receipt(&first, &confirmed).unwrap();
        assert!(matches!(
            session.prepare(key, b"other"),
            Err(Error::WriterFenced)
        ));
        let mut data = [0; 5];
        File::open(path)
            .unwrap()
            .read_exact_at(&mut data, uncertain.placement.offset + HEADER_BYTES as u64)
            .unwrap();
        assert_eq!(&data, b"maybe");
    }
}
