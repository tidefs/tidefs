// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

//! PoolLabelV1 on-device label type, PoolState/DeviceClass enums, and
//! BLAKE3-256 encode/decode with checksum verification.
//!
//! Implements the label format summarized by
//! [`docs/POOL_IMPORT_EXPORT_DEVICE_TOPOLOGY_DESIGN.md`].
//!
//! # Label layout
//!
//! Each device carries two copies of the label:
//! - Label 0 at offset 0 (first 256 KiB of device)
//! - Label 1 at offset `capacity - 256 KiB` (last 256 KiB of device)
//!
//! Each copy is self-contained and independently verifiable.

use core::fmt;

#[cfg(all(not(test), feature = "alloc"))]
extern crate alloc;

// ---------------------------------------------------------------------------
// Magic bytes
// ---------------------------------------------------------------------------

/// Magic bytes identifying a TideFS pool label.
pub const POOL_LABEL_MAGIC: [u8; 4] = *b"VBFS";

/// Size of each label copy on disk (256 KiB).
pub const POOL_LABEL_SIZE: usize = 256 * 1024;

/// Maximum pool name length in bytes (UTF-8).
pub const POOL_NAME_MAX: usize = 255;

/// Domain separation tag for label-agreement fingerprints used by
/// membership-epoch promotion gates.
pub const POOL_LABEL_AGREEMENT_FINGERPRINT_DOMAIN: &[u8] =
    b"tidefs-pool-label-agreement-fingerprint-v1";

/// BLAKE3-256 fingerprint of the committed label fields that must agree
/// before a member can enter a membership epoch.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PoolLabelFingerprint(pub [u8; 32]);

impl PoolLabelFingerprint {
    /// The all-zero sentinel value.
    pub const ZERO: Self = Self([0u8; 32]);

    /// Borrow the raw fingerprint bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Return the raw fingerprint bytes.
    #[must_use]
    pub const fn into_inner(self) -> [u8; 32] {
        self.0
    }
}

impl From<[u8; 32]> for PoolLabelFingerprint {
    fn from(value: [u8; 32]) -> Self {
        Self(value)
    }
}

// ---------------------------------------------------------------------------
// PoolState
// ---------------------------------------------------------------------------

/// Operational state of the pool recorded in each device label.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[repr(u8)]
pub enum PoolState {
    /// Pool is live and writable.
    Active = 0,
    /// Pool was cleanly exported; ready for import.
    Exported = 1,
    /// Pool has been administratively destroyed (terminal).
    Destroyed = 2,
}

impl PoolState {
    /// Decode from a u8 wire value.
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Active),
            1 => Some(Self::Exported),
            2 => Some(Self::Destroyed),
            _ => None,
        }
    }

    /// Encode to a u8 wire value.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Returns true if the pool can be imported in this state.
    #[must_use]
    pub const fn is_importable(self) -> bool {
        matches!(self, Self::Active | Self::Exported)
    }
}

impl fmt::Display for PoolState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Active => f.write_str("ACTIVE"),
            Self::Exported => f.write_str("EXPORTED"),
            Self::Destroyed => f.write_str("DESTROYED"),
        }
    }
}

// ---------------------------------------------------------------------------
// DeviceClass
// ---------------------------------------------------------------------------

/// Device class for pool-level allocation routing (on-disk label variant).
///
/// Maps to ZFS allocation classes. Note: this is the on-disk label enum,
/// separate from the runtime `DeviceClass` in `tidefs-local-object-store`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[repr(u8)]
pub enum DeviceClass {
    /// General-purpose HDD storage.
    Hdd = 0,
    /// Solid-state drive storage.
    Ssd = 1,
    /// NVMe flash storage.
    Nvme = 2,
    /// Separate fast intent-log device (LOG_DEVICE).
    LogDevice = 3,
    /// Read cache device (FlashTier).
    Cache = 4,
    /// Special allocation class (small files, dedup tables).
    Special = 5,
    /// Hot spare device — does not participate in normal I/O routing.
    Spare = 6,
}

impl DeviceClass {
    /// Decode from a u8 wire value.
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Hdd),
            1 => Some(Self::Ssd),
            2 => Some(Self::Nvme),
            3 => Some(Self::LogDevice),
            4 => Some(Self::Cache),
            5 => Some(Self::Special),
            6 => Some(Self::Spare),
            _ => None,
        }
    }

    /// Encode to a u8 wire value.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Returns true if this is a data-bearing device class.
    #[must_use]
    pub const fn is_data_bearing(self) -> bool {
        matches!(self, Self::Hdd | Self::Ssd | Self::Nvme | Self::Special)
    }
}

impl fmt::Display for DeviceClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hdd => f.write_str("HDD"),
            Self::Ssd => f.write_str("SSD"),
            Self::Nvme => f.write_str("NVME"),
            Self::LogDevice => f.write_str("LOG_DEVICE"),
            Self::Cache => f.write_str("CACHE"),
            Self::Special => f.write_str("SPECIAL"),
            Self::Spare => f.write_str("SPARE"),
        }
    }
}

// ---------------------------------------------------------------------------
// PoolRedundancyPolicy
// ---------------------------------------------------------------------------

/// Pool-wide allocation policy recorded in every pool member label.
///
/// Labels carry the policy identity, not a fixed device-group layout. The
/// placement planner still chooses concrete targets per object/stripe and
/// persists those choices in placement receipts.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PoolRedundancyPolicy {
    /// Store `copies` full replicas on distinct eligible devices.
    Replicated { copies: u8 },
    /// Store one erasure stripe over `data_shards + parity_shards` targets.
    Erasure { data_shards: u8, parity_shards: u8 },
}

impl Default for PoolRedundancyPolicy {
    fn default() -> Self {
        Self::Replicated { copies: 1 }
    }
}

impl PoolRedundancyPolicy {
    /// Convenience constructor for replicated placement.
    #[must_use]
    pub const fn replicated(copies: u8) -> Self {
        Self::Replicated { copies }
    }

    /// Convenience constructor for erasure `(data,parity)` placement.
    #[must_use]
    pub const fn erasure(data_shards: u8, parity_shards: u8) -> Self {
        Self::Erasure {
            data_shards,
            parity_shards,
        }
    }

    /// Number of distinct physical targets required for one placement.
    #[must_use]
    pub const fn target_width(self) -> u16 {
        match self {
            Self::Replicated { copies } => copies as u16,
            Self::Erasure {
                data_shards,
                parity_shards,
            } => data_shards as u16 + parity_shards as u16,
        }
    }

    /// Returns true when the policy can describe a usable allocation.
    #[must_use]
    pub const fn is_well_formed(self) -> bool {
        match self {
            Self::Replicated { copies } => copies > 0,
            Self::Erasure {
                data_shards,
                parity_shards,
            } => data_shards > 0 && parity_shards > 0,
        }
    }

    /// Encode to the compact on-label policy extension fields.
    #[must_use]
    pub const fn to_wire(self) -> (u8, u8, u8, u8) {
        match self {
            Self::Replicated { copies } => (0, copies, 0, 0),
            Self::Erasure {
                data_shards,
                parity_shards,
            } => (1, data_shards, parity_shards, 0),
        }
    }

    /// Decode from the compact on-label policy extension fields.
    #[must_use]
    pub const fn from_wire(kind: u8, first: u8, second: u8) -> Option<Self> {
        match kind {
            0 if first > 0 && second == 0 => Some(Self::Replicated { copies: first }),
            1 if first > 0 && second > 0 => Some(Self::Erasure {
                data_shards: first,
                parity_shards: second,
            }),
            _ => None,
        }
    }
}

impl fmt::Display for PoolRedundancyPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Replicated { copies: 1 } => f.write_str("single"),
            Self::Replicated { copies } => write!(f, "replicated={copies}"),
            Self::Erasure {
                data_shards,
                parity_shards,
            } => write!(f, "erasure={data_shards}+{parity_shards}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Feature flag bit masks
// ---------------------------------------------------------------------------

/// Feature bit constants for `features_incompat` / `features_ro_compat` /
/// `features_compat` in PoolLabelV1.
pub mod features {
    /// Pool label format V1 (always set for this label version; incompat bit 0).
    pub const POOL_LABEL_V1: u64 = 1 << 0;
    /// Pool uses DeviceClass for allocation policy (compat bit 0).
    pub const DEVICE_CLASS_AWARE: u64 = 1 << 0;
    /// Pool supports hot-spare auto-replace (compat bit 1).
    pub const SPARE_POLICY_SUPPORTED: u64 = 1 << 1;
    /// Per-device health state (ONLINE/DEGRADED/FAULTED) and error counters are
    /// persisted in the label extension area.
    pub const DEVICE_HEALTH_STATE: u64 = 1 << 7;
    /// Pool uses per-object ChaCha20-Poly1305 encryption.
    /// When set, every object in the pool is transparently encrypted at rest.
    /// An importer or mounter must provide a valid sealing/lease secret;
    /// plaintext opens of encrypted pools must fail closed.
    pub const ENCRYPTION_INCOMPAT: u64 = 1 << 8;

    /// Pool is managed by cluster authority (multi-node, lease-fenced,
    /// membership-aware).  Stored in `features_incompat` so standalone
    /// importers refuse to open a clustered pool without cluster authority.
    /// Incompat bit 9.
    pub const CLUSTER_POOL_INCOMPAT: u64 = 1 << 9;
    /// At least one member label uses the administrative-offline bit in
    /// `device_health`. Readers that do not understand that bit must refuse
    /// the selected topology instead of silently allocating to the member.
    /// Incompat bit 10.
    pub const DEVICE_ADMIN_OFFLINE_INCOMPAT: u64 = 1 << 10;

    /// Cluster-aware topology metadata is present in the label.
    /// Stored in `features_compat` — standalone importers can safely open
    /// the pool but will not participate in cluster operations.
    /// Compat bit 8.
    pub const CLUSTER_POOL_COMPAT: u64 = 1 << 8;

    /// Pool-wide redundancy policy extension fields are present in the label.
    /// Compat bit 9.
    pub const POOL_REDUNDANCY_POLICY: u64 = 1 << 9;
    /// A DeviceLayoutV1 record is appended to the pool label header.
    /// Compat bit 10.
    pub const DEVICE_LAYOUT_V1: u64 = 1 << 10;
    /// A checksummed canonical device-GUID roster is appended after the
    /// DeviceLayoutV1 record. Durable member indices are the roster offsets.
    /// Compat bit 11.
    pub const TOPOLOGY_ROSTER_V1: u64 = 1 << 11;
    /// A checksummed Pool lifecycle record follows the topology roster. The
    /// record supplies bootstrap recovery authority before receipt-backed
    /// objects can be opened after an interrupted device operation.
    /// Compat bit 12.
    pub const POOL_LIFECYCLE_V1: u64 = 1 << 12;
}

// ---------------------------------------------------------------------------
// PoolLabelV1
// ---------------------------------------------------------------------------

/// On-device self-describing pool label (version 1).
///
/// Each device in a pool carries this label at two locations for redundancy.
/// The label identifies the pool, device role, topology generation, and
/// recovery point (commit_group).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolLabelV1 {
    /// Magic bytes: `b"VBFS"`.
    pub magic: [u8; 4],
    /// Label format version (1).
    pub version: u32,
    /// Unique pool identifier (UUID v4).
    pub pool_guid: [u8; 16],
    /// Unique device identifier (UUID v4).
    pub device_guid: [u8; 16],
    /// Human-readable pool name (UTF-8, max 255 bytes).
    pub pool_name: [u8; POOL_NAME_MAX],
    /// Actual length of the pool name in `pool_name`.
    pub pool_name_len: u16,
    /// Operational state of the pool.
    pub pool_state: PoolState,
    /// Last committed commit_group on this device.
    pub commit_group: u64,
    /// CommitGroup when this label was last written.
    pub label_commit_group: u64,
    /// Device position in topology (0-based).
    pub device_index: u32,
    /// Incremented on each device add/remove.
    pub topology_generation: u64,
    /// Total devices in pool topology.
    pub device_count: u32,
    /// Allocation class of this device.
    pub device_class: DeviceClass,
    /// Total device capacity in bytes.
    pub device_capacity_bytes: u64,
    /// Byte offset to system area root.
    pub system_area_pointer: u64,
    /// Size of system area in bytes.
    pub system_area_size: u64,
    /// Bitmask: incompatible feature flags.
    pub features_incompat: u64,
    /// Bitmask: read-only-compatible feature flags.
    pub features_ro_compat: u64,
    /// Bitmask: compatible feature flags.
    pub features_compat: u64,
    /// Per-device health state: low 7 bits are 0=Online, 1=Degraded,
    /// 2=Faulted; bit 7 records durable administrative offline state.
    pub device_health: u8,
    /// Accumulated read I/O errors on this device.
    pub device_read_errors: u64,
    /// Accumulated write I/O errors on this device.
    pub device_write_errors: u64,
    /// Accumulated checksum errors on this device.
    pub device_checksum_errors: u64,
    /// Pool-wide allocation policy identity.
    pub redundancy_policy: PoolRedundancyPolicy,
    /// BLAKE3-256 checksum of all preceding fields (zeroed for computation).
    pub checksum: [u8; 32],
}

/// Encoded DeviceLayoutV1 payload stored in a pool label.
pub type DeviceLayoutV1Bytes = [u8; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];

// ---------------------------------------------------------------------------
// Wire format constants
// ---------------------------------------------------------------------------
//
// Off  Size  Field
//   0    4   magic
//   4    4   version
//   8   16   pool_guid
//  24   16   device_guid
//  40    2   pool_name_len
//  42  255   pool_name (padded with zeros)
// 297    1   pool_state
// 298    8   commit_group
// 306    8   label_commit_group
// 314    4   device_index
// 318    8   topology_generation
// 326    4   device_count
// 330    1   device_class
// 331    8   device_capacity_bytes
// 339    8   system_area_pointer
// 347    8   system_area_size
// 355    8   features_incompat
// 363    8   features_ro_compat
// 371    8   features_compat
// 379    1   device_health
// 380    8   device_read_errors
// 388    8   device_write_errors
// 396    8   device_checksum_errors
// 404    1   redundancy_policy_kind (0=replicated, 1=erasure)
// 405    1   redundancy_policy_first (copies or data_shards)
// 406    1   redundancy_policy_second (0 or parity_shards)
// 407    1   redundancy_policy_reserved
// 408   32   checksum (BLAKE3-256)
// 440  124   optional DeviceLayoutV1 record
// 564  var   optional TopologyRosterV1 record

/// Total wire size of a PoolLabelV1 in bytes.
pub const POOL_LABEL_V1_WIRE_SIZE: usize = 411;

/// Extended wire size including device health fields, before pool-wide
/// redundancy policy was added.
pub const POOL_LABEL_V1_HEALTH_WIRE_SIZE: usize = 436;

/// Extended wire size including device health and pool-wide redundancy policy.
pub const POOL_LABEL_V1_EXT_WIRE_SIZE: usize = 440;

/// Encoded size of a DeviceLayoutV1 record embedded in the pool label header.
pub const POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE: usize = 124;

/// Offset of the optional DeviceLayoutV1 record inside the pool label header.
pub const POOL_LABEL_DEVICE_LAYOUT_V1_OFFSET: usize = POOL_LABEL_V1_EXT_WIRE_SIZE;

/// Extended wire size including the optional DeviceLayoutV1 record.
pub const POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE: usize =
    POOL_LABEL_DEVICE_LAYOUT_V1_OFFSET + POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE;

/// Offset of the optional TopologyRosterV1 record inside the pool label.
pub const POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET: usize = POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE;

/// Magic bytes for the canonical device-GUID roster extension.
pub const POOL_LABEL_TOPOLOGY_ROSTER_V1_MAGIC: [u8; 8] = *b"TDFSROS1";

/// Version of the canonical device-GUID roster extension.
pub const POOL_LABEL_TOPOLOGY_ROSTER_V1_VERSION: u16 = 1;

/// Fixed header bytes before the indexed GUID array.
pub const POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE: usize = 28;

/// Bytes occupied by one durable member GUID. Its index in the array is the
/// durable topology index.
pub const POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE: usize = 16;

/// BLAKE3-256 checksum bytes after the indexed GUID array.
pub const POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE: usize = 32;

/// Minimum encoded roster size for a one-member Pool.
pub const POOL_LABEL_TOPOLOGY_ROSTER_V1_MIN_WIRE_SIZE: usize =
    POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE
        + POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE
        + POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE;

/// Magic bytes for the Pool lifecycle bootstrap extension.
pub const POOL_LABEL_LIFECYCLE_V1_MAGIC: [u8; 8] = *b"TDFSLIF1";

/// Version of the Pool lifecycle bootstrap extension.
pub const POOL_LABEL_LIFECYCLE_V1_VERSION: u16 = 1;

/// Fixed bytes before the lifecycle payload.
pub const POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE: usize = 36;

/// BLAKE3-256 checksum bytes after the lifecycle payload.
pub const POOL_LABEL_LIFECYCLE_V1_CHECKSUM_SIZE: usize = 32;

/// Minimum encoded lifecycle size for a cleared record with no payload.
pub const POOL_LABEL_LIFECYCLE_V1_MIN_WIRE_SIZE: usize =
    POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE + POOL_LABEL_LIFECYCLE_V1_CHECKSUM_SIZE;

/// Durable lifecycle state carried by one record generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum PoolLifecycleKindV1 {
    /// No operation is active; the sequence remains as a durable tombstone.
    Clear = 0,
    /// One present member is being evacuated and removed.
    DeviceRemoval = 1,
    /// One present member is being rebuilt onto a replacement.
    DeviceReplacement = 2,
}

impl PoolLifecycleKindV1 {
    fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Clear),
            1 => Some(Self::DeviceRemoval),
            2 => Some(Self::DeviceReplacement),
            _ => None,
        }
    }
}

/// Verified borrowed view of one label lifecycle record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PoolLifecycleRecordV1<'a> {
    sequence: u64,
    topology_generation: u64,
    kind: PoolLifecycleKindV1,
    payload: &'a [u8],
}

impl<'a> PoolLifecycleRecordV1<'a> {
    /// Build a lifecycle record for label encoding.
    pub fn new(
        sequence: u64,
        topology_generation: u64,
        kind: PoolLifecycleKindV1,
        payload: &'a [u8],
    ) -> Result<Self, LabelError> {
        validate_pool_lifecycle_record(sequence, kind, payload)?;
        Ok(Self {
            sequence,
            topology_generation,
            kind,
            payload,
        })
    }

    #[must_use]
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    #[must_use]
    pub const fn topology_generation(&self) -> u64 {
        self.topology_generation
    }

    #[must_use]
    pub const fn kind(&self) -> PoolLifecycleKindV1 {
        self.kind
    }

    #[must_use]
    pub const fn payload(&self) -> &'a [u8] {
        self.payload
    }
}

/// A verified borrowed view of one durable topology roster.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PoolTopologyRosterV1<'a> {
    topology_generation: u64,
    member_bytes: &'a [u8],
}

impl PoolTopologyRosterV1<'_> {
    /// Topology generation to which this roster belongs.
    #[must_use]
    pub const fn topology_generation(&self) -> u64 {
        self.topology_generation
    }

    /// Number of durable members in the roster.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.member_bytes.len() / POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE
    }

    /// Whether the roster contains no members. Valid decoded rosters are
    /// never empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.member_bytes.is_empty()
    }

    /// Return the GUID at one durable topology index.
    #[must_use]
    pub fn member_guid(&self, index: usize) -> Option<[u8; 16]> {
        let start = index.checked_mul(POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE)?;
        let end = start.checked_add(POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE)?;
        self.member_bytes.get(start..end)?.try_into().ok()
    }
}

/// Offset of the checksum field in the wire format.
/// Original checksum offset for labels without health extension.
pub const POOL_LABEL_V1_CHECKSUM_BASE_OFFSET: usize = 379;
pub const POOL_LABEL_V1_CHECKSUM_HEALTH_OFFSET: usize = 404;
pub const POOL_LABEL_V1_CHECKSUM_OFFSET: usize = 408;

/// Durable administrative-offline flag carried in `PoolLabelV1::device_health`.
pub const DEVICE_HEALTH_ADMIN_OFFLINE: u8 = 1 << 7;
/// Mask selecting the underlying health value from `PoolLabelV1::device_health`.
pub const DEVICE_HEALTH_STATE_MASK: u8 = !DEVICE_HEALTH_ADMIN_OFFLINE;

// ---------------------------------------------------------------------------
// Label errors
// ---------------------------------------------------------------------------

/// Possible errors when decoding or validating a pool label.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LabelError {
    /// Input buffer is too small to contain a complete label.
    BufferTooSmall,
    /// Magic bytes do not match [`POOL_LABEL_MAGIC`].
    BadMagic,
    /// Unrecognized label format version.
    UnsupportedVersion(u32),
    /// `PoolState` value out of range.
    BadPoolState(u8),
    /// `DeviceClass` value out of range.
    BadDeviceClass(u8),
    /// Pool-wide redundancy policy extension fields are invalid.
    BadRedundancyPolicy { kind: u8, first: u8, second: u8 },
    /// `pool_name_len` exceeds [`POOL_NAME_MAX`].
    NameTooLong,
    /// BLAKE3-256 checksum mismatch (label is corrupt).
    ChecksumMismatch,
    /// TopologyRosterV1 header, count, reserved bytes, or self-identity is
    /// invalid.
    BadTopologyRoster,
    /// TopologyRosterV1 uses an unsupported version.
    UnsupportedTopologyRosterVersion(u16),
    /// TopologyRosterV1 contains duplicate durable member GUIDs.
    DuplicateTopologyRosterGuid,
    /// TopologyRosterV1 checksum mismatch.
    TopologyRosterChecksumMismatch,
    /// Pool lifecycle extension header, kind, sequence, or payload is invalid.
    BadPoolLifecycle,
    /// Pool lifecycle extension uses an unsupported version.
    UnsupportedPoolLifecycleVersion(u16),
    /// Pool lifecycle extension checksum mismatch.
    PoolLifecycleChecksumMismatch,
    /// Cannot remove the last remaining device from a pool.
    LastDevice,
}

impl fmt::Display for LabelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferTooSmall => f.write_str("buffer too small for label"),
            Self::BadMagic => f.write_str("bad magic bytes"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported label version {v}"),
            Self::BadPoolState(v) => write!(f, "bad pool state {v}"),
            Self::BadDeviceClass(v) => write!(f, "bad device class {v}"),
            Self::BadRedundancyPolicy {
                kind,
                first,
                second,
            } => write!(
                f,
                "bad redundancy policy kind={kind} first={first} second={second}"
            ),
            Self::NameTooLong => f.write_str("pool name too long"),
            Self::ChecksumMismatch => f.write_str("checksum mismatch"),
            Self::BadTopologyRoster => f.write_str("bad topology roster"),
            Self::UnsupportedTopologyRosterVersion(version) => {
                write!(f, "unsupported topology roster version {version}")
            }
            Self::DuplicateTopologyRosterGuid => {
                f.write_str("duplicate topology roster device GUID")
            }
            Self::TopologyRosterChecksumMismatch => {
                f.write_str("topology roster checksum mismatch")
            }
            Self::BadPoolLifecycle => f.write_str("bad Pool lifecycle record"),
            Self::UnsupportedPoolLifecycleVersion(version) => {
                write!(f, "unsupported Pool lifecycle version {version}")
            }
            Self::PoolLifecycleChecksumMismatch => f.write_str("Pool lifecycle checksum mismatch"),
            Self::LastDevice => f.write_str("cannot remove last device from pool"),
        }
    }
}

// ---------------------------------------------------------------------------
// CommittedRootState
// ---------------------------------------------------------------------------

/// Kernel-facing committed-root selection outcome.
///
/// After scanning pool device labels, the mount path uses this enum to
/// decide whether to accept a root, reject the device, or escalate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommittedRootState {
    /// A committed root was found and its self-hash is valid.
    Valid {
        /// Committed transaction group.
        txg: u64,
        /// Device index in the pool topology.
        device_index: u32,
    },

    /// The most-current committed root among all scanned devices (highest txg).
    Current {
        /// Highest committed transaction group across all devices.
        txg: u64,
        /// Device index that contributed the current root.
        device_index: u32,
    },

    /// A candidate committed-root entry had a self-hash mismatch.
    Corrupt {
        /// Device index where the corrupt entry was found.
        device_index: u32,
        /// The txg of the corrupt entry (may be suspect).
        txg: u64,
    },

    /// No committed-root entries were found (empty ledger or no valid label).
    Empty,
}

impl fmt::Display for CommittedRootState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Valid { txg, device_index } => {
                write!(f, "valid root txg={txg} dev={device_index}")
            }
            Self::Current { txg, device_index } => {
                write!(f, "current root txg={txg} dev={device_index}")
            }
            Self::Corrupt { device_index, txg } => {
                write!(f, "corrupt root txg={txg} dev={device_index}")
            }
            Self::Empty => write!(f, "empty committed-root ledger"),
        }
    }
}
// ---------------------------------------------------------------------------
// Encode / Decode
// ---------------------------------------------------------------------------

/// Encode a `PoolLabelV1` into `buf`.
///
/// The buffer must be at least [`POOL_LABEL_V1_WIRE_SIZE`] bytes. When at
/// least [`POOL_LABEL_V1_EXT_WIRE_SIZE`] bytes are available, device health
/// and redundancy-policy fields are included and the checksum covers bytes
/// 0-407. Otherwise a backward-compatible 411-byte label is written with the
/// checksum over bytes 0-378.
pub fn encode_label(label: &PoolLabelV1, buf: &mut [u8]) -> Result<(), LabelError> {
    encode_label_with_device_layout(label, None, buf)
}

/// Encode a `PoolLabelV1` and optionally append a DeviceLayoutV1 record at
/// offset [`POOL_LABEL_DEVICE_LAYOUT_V1_OFFSET`].
pub fn encode_label_with_device_layout(
    label: &PoolLabelV1,
    device_layout_v1: Option<&DeviceLayoutV1Bytes>,
    buf: &mut [u8],
) -> Result<(), LabelError> {
    encode_label_with_extensions(label, device_layout_v1, None, buf)
}

/// Encode a `PoolLabelV1` plus its optional DeviceLayoutV1 and canonical
/// topology-roster extensions.
pub fn encode_label_with_extensions(
    label: &PoolLabelV1,
    device_layout_v1: Option<&DeviceLayoutV1Bytes>,
    topology_roster_v1: Option<&[[u8; 16]]>,
    buf: &mut [u8],
) -> Result<(), LabelError> {
    encode_label_with_all_extensions(label, device_layout_v1, topology_roster_v1, None, buf)
}

/// Encode a `PoolLabelV1` plus its optional layout, roster, and lifecycle
/// bootstrap extensions.
pub fn encode_label_with_all_extensions(
    label: &PoolLabelV1,
    device_layout_v1: Option<&DeviceLayoutV1Bytes>,
    topology_roster_v1: Option<&[[u8; 16]]>,
    pool_lifecycle_v1: Option<PoolLifecycleRecordV1<'_>>,
    buf: &mut [u8],
) -> Result<(), LabelError> {
    if buf.len() < POOL_LABEL_V1_WIRE_SIZE {
        return Err(LabelError::BufferTooSmall);
    }
    if device_layout_v1.is_some() && buf.len() < POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE {
        return Err(LabelError::BufferTooSmall);
    }
    let roster_wire_size = topology_roster_v1
        .map(topology_roster_v1_wire_size)
        .transpose()?;
    if let Some(wire_size) = roster_wire_size {
        if device_layout_v1.is_none()
            || buf.len()
                < POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET
                    .checked_add(wire_size)
                    .ok_or(LabelError::BadTopologyRoster)?
        {
            return Err(LabelError::BufferTooSmall);
        }
    }
    let lifecycle_offset = match (topology_roster_v1, roster_wire_size) {
        (Some(_), Some(wire_size)) => POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET
            .checked_add(wire_size)
            .ok_or(LabelError::BadPoolLifecycle)?,
        (None, None) if pool_lifecycle_v1.is_none() => 0,
        _ => return Err(LabelError::BadPoolLifecycle),
    };
    let lifecycle_wire_size = pool_lifecycle_v1
        .map(pool_lifecycle_v1_wire_size)
        .transpose()?;
    if let Some(wire_size) = lifecycle_wire_size {
        if buf.len()
            < lifecycle_offset
                .checked_add(wire_size)
                .ok_or(LabelError::BadPoolLifecycle)?
        {
            return Err(LabelError::BufferTooSmall);
        }
    }
    let health_ext = buf.len() >= POOL_LABEL_V1_HEALTH_WIRE_SIZE;
    let policy_ext = buf.len() >= POOL_LABEL_V1_EXT_WIRE_SIZE;
    let layout_ext =
        buf.len() >= POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE && device_layout_v1.is_some();
    let roster_ext = topology_roster_v1.is_some();
    let lifecycle_ext = pool_lifecycle_v1.is_some();

    encode_label_header(
        label,
        health_ext,
        policy_ext,
        layout_ext,
        roster_ext,
        lifecycle_ext,
        buf,
    )?;

    if layout_ext {
        buf[POOL_LABEL_DEVICE_LAYOUT_V1_OFFSET..POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE]
            .copy_from_slice(device_layout_v1.unwrap());
    }

    if let Some(members) = topology_roster_v1 {
        encode_topology_roster_v1(label, members, buf)?;
    }
    if let Some(record) = pool_lifecycle_v1 {
        if record.topology_generation != label.topology_generation {
            return Err(LabelError::BadPoolLifecycle);
        }
        encode_pool_lifecycle_v1(record, lifecycle_offset, buf)?;
    }

    Ok(())
}

fn encode_label_header(
    label: &PoolLabelV1,
    health_ext: bool,
    policy_ext: bool,
    layout_ext: bool,
    roster_ext: bool,
    lifecycle_ext: bool,
    buf: &mut [u8],
) -> Result<(), LabelError> {
    if buf.len() < POOL_LABEL_V1_WIRE_SIZE {
        return Err(LabelError::BufferTooSmall);
    }

    // Write fixed fields (little-endian).
    buf[0..4].copy_from_slice(&label.magic);
    buf[4..8].copy_from_slice(&label.version.to_le_bytes());
    buf[8..24].copy_from_slice(&label.pool_guid);
    buf[24..40].copy_from_slice(&label.device_guid);
    buf[40..42].copy_from_slice(&label.pool_name_len.to_le_bytes());
    buf[42..297].copy_from_slice(&label.pool_name);
    buf[297] = label.pool_state.to_u8();
    buf[298..306].copy_from_slice(&label.commit_group.to_le_bytes());
    buf[306..314].copy_from_slice(&label.label_commit_group.to_le_bytes());
    buf[314..318].copy_from_slice(&label.device_index.to_le_bytes());
    buf[318..326].copy_from_slice(&label.topology_generation.to_le_bytes());
    buf[326..330].copy_from_slice(&label.device_count.to_le_bytes());
    buf[330] = label.device_class.to_u8();
    buf[331..339].copy_from_slice(&label.device_capacity_bytes.to_le_bytes());
    buf[339..347].copy_from_slice(&label.system_area_pointer.to_le_bytes());
    buf[347..355].copy_from_slice(&label.system_area_size.to_le_bytes());
    buf[355..363].copy_from_slice(&label.features_incompat.to_le_bytes());
    buf[363..371].copy_from_slice(&label.features_ro_compat.to_le_bytes());
    let mut features_compat_wire = label.features_compat
        & !(features::DEVICE_HEALTH_STATE
            | features::POOL_REDUNDANCY_POLICY
            | features::DEVICE_LAYOUT_V1
            | features::TOPOLOGY_ROSTER_V1
            | features::POOL_LIFECYCLE_V1);
    if health_ext {
        features_compat_wire |= features::DEVICE_HEALTH_STATE;
    }
    if policy_ext {
        features_compat_wire |= features::POOL_REDUNDANCY_POLICY;
    }
    if layout_ext {
        features_compat_wire |= features::DEVICE_LAYOUT_V1;
    }
    if roster_ext {
        features_compat_wire |= features::TOPOLOGY_ROSTER_V1;
    }
    if lifecycle_ext {
        features_compat_wire |= features::POOL_LIFECYCLE_V1;
    }
    buf[371..379].copy_from_slice(&features_compat_wire.to_le_bytes());

    let cksum_off: usize;
    let cksum_end: usize;
    if policy_ext {
        buf[379] = label.device_health;
        buf[380..388].copy_from_slice(&label.device_read_errors.to_le_bytes());
        buf[388..396].copy_from_slice(&label.device_write_errors.to_le_bytes());
        buf[396..404].copy_from_slice(&label.device_checksum_errors.to_le_bytes());
        let (kind, first, second, reserved) = label.redundancy_policy.to_wire();
        buf[404] = kind;
        buf[405] = first;
        buf[406] = second;
        buf[407] = reserved;
        cksum_off = POOL_LABEL_V1_CHECKSUM_OFFSET;
        cksum_end = POOL_LABEL_V1_EXT_WIRE_SIZE;
    } else if health_ext {
        buf[379] = label.device_health;
        buf[380..388].copy_from_slice(&label.device_read_errors.to_le_bytes());
        buf[388..396].copy_from_slice(&label.device_write_errors.to_le_bytes());
        buf[396..404].copy_from_slice(&label.device_checksum_errors.to_le_bytes());
        cksum_off = POOL_LABEL_V1_CHECKSUM_HEALTH_OFFSET;
        cksum_end = POOL_LABEL_V1_HEALTH_WIRE_SIZE;
    } else {
        cksum_off = POOL_LABEL_V1_CHECKSUM_BASE_OFFSET;
        cksum_end = POOL_LABEL_V1_WIRE_SIZE;
    }

    // Zero the checksum field, hash everything before it, then write.
    buf[cksum_off..cksum_end].fill(0);
    let mut hasher = blake3::Hasher::new();
    hasher.update(&buf[0..cksum_off]);
    let digest = hasher.finalize();
    buf[cksum_off..cksum_end].copy_from_slice(digest.as_bytes());

    Ok(())
}

fn topology_roster_v1_wire_size(members: &[[u8; 16]]) -> Result<usize, LabelError> {
    if members.is_empty() || members.len() > u32::MAX as usize {
        return Err(LabelError::BadTopologyRoster);
    }
    let member_bytes = members
        .len()
        .checked_mul(POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE)
        .ok_or(LabelError::BadTopologyRoster)?;
    POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE
        .checked_add(member_bytes)
        .and_then(|size| size.checked_add(POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE))
        .filter(|size| {
            POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET
                .checked_add(*size)
                .is_some_and(|end| end <= POOL_LABEL_SIZE)
        })
        .ok_or(LabelError::BadTopologyRoster)
}

fn encode_topology_roster_v1(
    label: &PoolLabelV1,
    members: &[[u8; 16]],
    buf: &mut [u8],
) -> Result<(), LabelError> {
    let wire_size = topology_roster_v1_wire_size(members)?;
    validate_topology_roster_v1(label, members)?;

    let start = POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET;
    let end = start
        .checked_add(wire_size)
        .ok_or(LabelError::BadTopologyRoster)?;
    let roster = buf.get_mut(start..end).ok_or(LabelError::BufferTooSmall)?;
    roster.fill(0);
    roster[0..8].copy_from_slice(&POOL_LABEL_TOPOLOGY_ROSTER_V1_MAGIC);
    roster[8..10].copy_from_slice(&POOL_LABEL_TOPOLOGY_ROSTER_V1_VERSION.to_le_bytes());
    roster[12..20].copy_from_slice(&label.topology_generation.to_le_bytes());
    roster[20..24].copy_from_slice(&(members.len() as u32).to_le_bytes());
    let mut offset = POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE;
    for guid in members {
        roster[offset..offset + POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE].copy_from_slice(guid);
        offset += POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE;
    }
    let checksum_offset = wire_size - POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE;
    let digest = blake3::hash(&roster[..checksum_offset]);
    roster[checksum_offset..].copy_from_slice(digest.as_bytes());
    Ok(())
}

fn validate_topology_roster_v1(
    label: &PoolLabelV1,
    members: &[[u8; 16]],
) -> Result<(), LabelError> {
    topology_roster_v1_wire_size(members)?;
    if label.device_count as usize != members.len()
        || label.device_index as usize >= members.len()
        || members[label.device_index as usize] != label.device_guid
    {
        return Err(LabelError::BadTopologyRoster);
    }
    for (index, guid) in members.iter().enumerate() {
        if members[..index].contains(guid) {
            return Err(LabelError::DuplicateTopologyRosterGuid);
        }
    }
    Ok(())
}

fn validate_pool_lifecycle_record(
    sequence: u64,
    kind: PoolLifecycleKindV1,
    payload: &[u8],
) -> Result<(), LabelError> {
    if sequence == 0
        || (kind == PoolLifecycleKindV1::Clear && !payload.is_empty())
        || (kind != PoolLifecycleKindV1::Clear && payload.is_empty())
    {
        return Err(LabelError::BadPoolLifecycle);
    }
    Ok(())
}

/// Encoded size of one lifecycle record, excluding the preceding label,
/// layout, and roster bytes.
pub fn pool_lifecycle_v1_wire_size(record: PoolLifecycleRecordV1<'_>) -> Result<usize, LabelError> {
    validate_pool_lifecycle_record(record.sequence, record.kind, record.payload)?;
    POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE
        .checked_add(record.payload.len())
        .and_then(|size| size.checked_add(POOL_LABEL_LIFECYCLE_V1_CHECKSUM_SIZE))
        .filter(|size| *size <= POOL_LABEL_SIZE)
        .ok_or(LabelError::BadPoolLifecycle)
}

fn encode_pool_lifecycle_v1(
    record: PoolLifecycleRecordV1<'_>,
    start: usize,
    buf: &mut [u8],
) -> Result<(), LabelError> {
    let wire_size = pool_lifecycle_v1_wire_size(record)?;
    let end = start
        .checked_add(wire_size)
        .ok_or(LabelError::BadPoolLifecycle)?;
    let encoded = buf.get_mut(start..end).ok_or(LabelError::BufferTooSmall)?;
    encoded.fill(0);
    encoded[0..8].copy_from_slice(&POOL_LABEL_LIFECYCLE_V1_MAGIC);
    encoded[8..10].copy_from_slice(&POOL_LABEL_LIFECYCLE_V1_VERSION.to_le_bytes());
    encoded[10] = record.kind as u8;
    encoded[12..20].copy_from_slice(&record.sequence.to_le_bytes());
    encoded[20..28].copy_from_slice(&record.topology_generation.to_le_bytes());
    let payload_len =
        u32::try_from(record.payload.len()).map_err(|_| LabelError::BadPoolLifecycle)?;
    encoded[28..32].copy_from_slice(&payload_len.to_le_bytes());
    let payload_end = POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE
        .checked_add(record.payload.len())
        .ok_or(LabelError::BadPoolLifecycle)?;
    encoded[POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE..payload_end].copy_from_slice(record.payload);
    let digest = blake3::hash(&encoded[..payload_end]);
    encoded[payload_end..].copy_from_slice(digest.as_bytes());
    Ok(())
}

/// Return a verified borrowed view of the optional Pool lifecycle record.
pub fn decode_pool_lifecycle_v1(
    buf: &[u8],
) -> Result<Option<PoolLifecycleRecordV1<'_>>, LabelError> {
    if buf.len() < POOL_LABEL_V1_WIRE_SIZE {
        return Err(LabelError::BufferTooSmall);
    }
    let features_compat = u64::from_le_bytes(buf[371..379].try_into().unwrap());
    if features_compat & features::POOL_LIFECYCLE_V1 == 0 {
        return Ok(None);
    }
    if features_compat & features::TOPOLOGY_ROSTER_V1 == 0 {
        return Err(LabelError::BadPoolLifecycle);
    }
    let roster = decode_topology_roster_v1(buf)?.ok_or(LabelError::BadPoolLifecycle)?;
    let roster_wire_size = topology_roster_v1_wire_size_for_count(roster.len())?;
    let start = POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET
        .checked_add(roster_wire_size)
        .ok_or(LabelError::BadPoolLifecycle)?;
    let minimum_end = start
        .checked_add(POOL_LABEL_LIFECYCLE_V1_MIN_WIRE_SIZE)
        .ok_or(LabelError::BadPoolLifecycle)?;
    if minimum_end > POOL_LABEL_SIZE || buf.len() < minimum_end {
        return Err(LabelError::BadPoolLifecycle);
    }
    let encoded = &buf[start..];
    if encoded[0..8] != POOL_LABEL_LIFECYCLE_V1_MAGIC
        || encoded[11] != 0
        || encoded[32..36] != [0, 0, 0, 0]
    {
        return Err(LabelError::BadPoolLifecycle);
    }
    let version = u16::from_le_bytes(encoded[8..10].try_into().unwrap());
    if version != POOL_LABEL_LIFECYCLE_V1_VERSION {
        return Err(LabelError::UnsupportedPoolLifecycleVersion(version));
    }
    let kind = PoolLifecycleKindV1::from_u8(encoded[10]).ok_or(LabelError::BadPoolLifecycle)?;
    let sequence = u64::from_le_bytes(encoded[12..20].try_into().unwrap());
    let topology_generation = u64::from_le_bytes(encoded[20..28].try_into().unwrap());
    let payload_len = u32::from_le_bytes(encoded[28..32].try_into().unwrap()) as usize;
    let payload_end = POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE
        .checked_add(payload_len)
        .ok_or(LabelError::BadPoolLifecycle)?;
    let wire_size = payload_end
        .checked_add(POOL_LABEL_LIFECYCLE_V1_CHECKSUM_SIZE)
        .ok_or(LabelError::BadPoolLifecycle)?;
    if start
        .checked_add(wire_size)
        .is_none_or(|end| end > POOL_LABEL_SIZE)
        || encoded.len() < wire_size
    {
        return Err(LabelError::BadPoolLifecycle);
    }
    let payload = &encoded[POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE..payload_end];
    validate_pool_lifecycle_record(sequence, kind, payload)?;
    if blake3::hash(&encoded[..payload_end]).as_bytes() != &encoded[payload_end..wire_size] {
        return Err(LabelError::PoolLifecycleChecksumMismatch);
    }
    Ok(Some(PoolLifecycleRecordV1 {
        sequence,
        topology_generation,
        kind,
        payload,
    }))
}

fn topology_roster_v1_wire_size_for_count(member_count: usize) -> Result<usize, LabelError> {
    if member_count == 0 {
        return Err(LabelError::BadTopologyRoster);
    }
    POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE
        .checked_add(
            member_count
                .checked_mul(POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE)
                .ok_or(LabelError::BadTopologyRoster)?,
        )
        .and_then(|size| size.checked_add(POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE))
        .ok_or(LabelError::BadTopologyRoster)
}

pub fn decode_label(buf: &[u8]) -> Result<PoolLabelV1, LabelError> {
    // Truncate to at most EXT_WIRE_SIZE bytes; callers may pass
    // the full label file which can be > 256 KiB.
    // Accept buffers >= WIRE_SIZE.  Callers may pass the full
    // label file (which can be > 256 KiB); we only look at the
    // first WIRE_SIZE or EXT_WIRE_SIZE bytes depending on the
    // feature flags read from the payload.
    if buf.len() < POOL_LABEL_V1_WIRE_SIZE {
        return Err(LabelError::BufferTooSmall);
    }

    // Verify magic.
    let magic: [u8; 4] = buf[0..4].try_into().unwrap();
    if magic != POOL_LABEL_MAGIC {
        return Err(LabelError::BadMagic);
    }

    let version = u32::from_le_bytes(buf[4..8].try_into().unwrap());
    if version != 1 {
        return Err(LabelError::UnsupportedVersion(version));
    }

    let pool_guid: [u8; 16] = buf[8..24].try_into().unwrap();
    let device_guid: [u8; 16] = buf[24..40].try_into().unwrap();

    let pool_name_len = u16::from_le_bytes(buf[40..42].try_into().unwrap());
    if pool_name_len as usize > POOL_NAME_MAX {
        return Err(LabelError::NameTooLong);
    }

    let mut pool_name = [0u8; POOL_NAME_MAX];
    pool_name.copy_from_slice(&buf[42..297]);

    let pool_state = PoolState::from_u8(buf[297]).ok_or(LabelError::BadPoolState(buf[297]))?;
    let commit_group = u64::from_le_bytes(buf[298..306].try_into().unwrap());
    let label_commit_group = u64::from_le_bytes(buf[306..314].try_into().unwrap());
    let device_index = u32::from_le_bytes(buf[314..318].try_into().unwrap());
    let topology_generation = u64::from_le_bytes(buf[318..326].try_into().unwrap());
    let device_count = u32::from_le_bytes(buf[326..330].try_into().unwrap());
    let device_class =
        DeviceClass::from_u8(buf[330]).ok_or(LabelError::BadDeviceClass(buf[330]))?;
    let device_capacity_bytes = u64::from_le_bytes(buf[331..339].try_into().unwrap());
    let system_area_pointer = u64::from_le_bytes(buf[339..347].try_into().unwrap());
    let system_area_size = u64::from_le_bytes(buf[347..355].try_into().unwrap());
    let features_incompat = u64::from_le_bytes(buf[355..363].try_into().unwrap());
    let features_ro_compat = u64::from_le_bytes(buf[363..371].try_into().unwrap());
    let features_compat = u64::from_le_bytes(buf[371..379].try_into().unwrap());
    let has_health = features_compat & features::DEVICE_HEALTH_STATE != 0;
    let has_policy = features_compat & features::POOL_REDUNDANCY_POLICY != 0;
    let has_device_layout = features_compat & features::DEVICE_LAYOUT_V1 != 0;
    let has_topology_roster = features_compat & features::TOPOLOGY_ROSTER_V1 != 0;
    let has_pool_lifecycle = features_compat & features::POOL_LIFECYCLE_V1 != 0;
    // If health extension bit is set but the buffer is too short for the
    // extended label, reject early before slicing past the buffer.
    if has_health && buf.len() < POOL_LABEL_V1_HEALTH_WIRE_SIZE {
        return Err(LabelError::BufferTooSmall);
    }
    if has_policy && !has_health {
        return Err(LabelError::BadRedundancyPolicy {
            kind: buf.get(404).copied().unwrap_or(0),
            first: buf.get(405).copied().unwrap_or(0),
            second: buf.get(406).copied().unwrap_or(0),
        });
    }
    if has_policy && buf.len() < POOL_LABEL_V1_EXT_WIRE_SIZE {
        return Err(LabelError::BufferTooSmall);
    }
    if has_policy && buf[407] != 0 {
        return Err(LabelError::BadRedundancyPolicy {
            kind: buf[404],
            first: buf[405],
            second: buf[406],
        });
    }
    if has_device_layout && buf.len() < POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE {
        return Err(LabelError::BufferTooSmall);
    }
    if has_topology_roster && !has_device_layout {
        return Err(LabelError::BadTopologyRoster);
    }
    if has_pool_lifecycle && !has_topology_roster {
        return Err(LabelError::BadPoolLifecycle);
    }
    let (device_health, device_read_errors, device_write_errors, device_checksum_errors) =
        if has_health {
            (
                buf[379],
                u64::from_le_bytes(buf[380..388].try_into().unwrap()),
                u64::from_le_bytes(buf[388..396].try_into().unwrap()),
                u64::from_le_bytes(buf[396..404].try_into().unwrap()),
            )
        } else {
            (0, 0, 0, 0)
        };
    let redundancy_policy = if has_policy {
        PoolRedundancyPolicy::from_wire(buf[404], buf[405], buf[406]).ok_or(
            LabelError::BadRedundancyPolicy {
                kind: buf[404],
                first: buf[405],
                second: buf[406],
            },
        )?
    } else {
        PoolRedundancyPolicy::default()
    };
    let checksum_offset = if has_policy {
        POOL_LABEL_V1_CHECKSUM_OFFSET
    } else if has_health {
        POOL_LABEL_V1_CHECKSUM_HEALTH_OFFSET
    } else {
        POOL_LABEL_V1_CHECKSUM_BASE_OFFSET
    };
    let checksum_end = if has_policy {
        POOL_LABEL_V1_EXT_WIRE_SIZE
    } else if has_health {
        POOL_LABEL_V1_HEALTH_WIRE_SIZE
    } else {
        POOL_LABEL_V1_WIRE_SIZE
    };
    let checksum: [u8; 32] = buf[checksum_offset..checksum_end].try_into().unwrap();
    // Verify checksum: hash everything before the checksum field.
    let mut hasher = blake3::Hasher::new();
    hasher.update(&buf[0..checksum_offset]);
    let computed = hasher.finalize();
    if computed.as_bytes() != &checksum {
        return Err(LabelError::ChecksumMismatch);
    }

    if let Some(roster) = decode_topology_roster_v1(buf)? {
        if roster.topology_generation() != topology_generation
            || roster.len() != device_count as usize
            || roster.member_guid(device_index as usize) != Some(device_guid)
        {
            return Err(LabelError::BadTopologyRoster);
        }
    }
    if let Some(lifecycle) = decode_pool_lifecycle_v1(buf)? {
        if lifecycle.topology_generation() != topology_generation {
            return Err(LabelError::BadPoolLifecycle);
        }
    }

    Ok(PoolLabelV1 {
        magic,
        version,
        pool_guid,
        device_guid,
        pool_name,
        pool_name_len,
        pool_state,
        commit_group,
        label_commit_group,
        device_index,
        topology_generation,
        device_count,
        device_class,
        device_capacity_bytes,
        system_area_pointer,
        system_area_size,
        features_incompat,
        features_ro_compat,
        features_compat,
        device_health,
        device_read_errors,
        device_write_errors,
        device_checksum_errors,
        redundancy_policy,
        checksum,
    })
}

// ---------------------------------------------------------------------------
// Convenience helpers
// ---------------------------------------------------------------------------

/// Convenience: encode and compute a fresh checksum, returning the label with
/// an up-to-date checksum field.
pub fn seal_label(label: PoolLabelV1) -> Result<PoolLabelV1, LabelError> {
    seal_label_with_device_layout(label, None)
}

/// Seal a label while optionally committing a DeviceLayoutV1 sidecar record.
pub fn seal_label_with_device_layout(
    label: PoolLabelV1,
    device_layout_v1: Option<&DeviceLayoutV1Bytes>,
) -> Result<PoolLabelV1, LabelError> {
    seal_label_with_extensions(label, device_layout_v1, None)
}

/// Seal a label while committing its optional DeviceLayoutV1 and canonical
/// topology-roster feature bits. Each sidecar keeps its own integrity field;
/// the label checksum commits their presence.
pub fn seal_label_with_extensions(
    label: PoolLabelV1,
    device_layout_v1: Option<&DeviceLayoutV1Bytes>,
    topology_roster_v1: Option<&[[u8; 16]]>,
) -> Result<PoolLabelV1, LabelError> {
    seal_label_with_all_extensions(label, device_layout_v1, topology_roster_v1, None)
}

/// Seal a label while committing the presence of every current extension.
pub fn seal_label_with_all_extensions(
    mut label: PoolLabelV1,
    device_layout_v1: Option<&DeviceLayoutV1Bytes>,
    topology_roster_v1: Option<&[[u8; 16]]>,
    pool_lifecycle_v1: Option<PoolLifecycleRecordV1<'_>>,
) -> Result<PoolLabelV1, LabelError> {
    if topology_roster_v1.is_some() && device_layout_v1.is_none() {
        return Err(LabelError::BadTopologyRoster);
    }
    if pool_lifecycle_v1.is_some() && topology_roster_v1.is_none() {
        return Err(LabelError::BadPoolLifecycle);
    }
    if let Some(members) = topology_roster_v1 {
        validate_topology_roster_v1(&label, members)?;
    }
    if let Some(record) = pool_lifecycle_v1 {
        if record.topology_generation != label.topology_generation {
            return Err(LabelError::BadPoolLifecycle);
        }
        pool_lifecycle_v1_wire_size(record)?;
    }
    let mut buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
    label.checksum = [0u8; 32];
    // The encoder below always writes both extensions. Verification of the
    // returned label must select the same checksum field as that encoding.
    label.features_compat |= features::DEVICE_HEALTH_STATE | features::POOL_REDUNDANCY_POLICY;
    if device_layout_v1.is_some() {
        label.features_compat |= features::DEVICE_LAYOUT_V1;
    } else {
        label.features_compat &= !features::DEVICE_LAYOUT_V1;
    }
    if topology_roster_v1.is_some() {
        label.features_compat |= features::TOPOLOGY_ROSTER_V1;
    } else {
        label.features_compat &= !features::TOPOLOGY_ROSTER_V1;
    }
    if pool_lifecycle_v1.is_some() {
        label.features_compat |= features::POOL_LIFECYCLE_V1;
    } else {
        label.features_compat &= !features::POOL_LIFECYCLE_V1;
    }
    encode_label_header(
        &label,
        true,
        true,
        device_layout_v1.is_some(),
        topology_roster_v1.is_some(),
        pool_lifecycle_v1.is_some(),
        &mut buf,
    )?;
    label
        .checksum
        .copy_from_slice(&buf[POOL_LABEL_V1_CHECKSUM_OFFSET..POOL_LABEL_V1_EXT_WIRE_SIZE]);
    Ok(label)
}

/// Return the optional DeviceLayoutV1 bytes appended to an encoded label.
pub fn decode_device_layout_v1_bytes(
    buf: &[u8],
) -> Result<Option<DeviceLayoutV1Bytes>, LabelError> {
    if buf.len() < POOL_LABEL_V1_WIRE_SIZE {
        return Err(LabelError::BufferTooSmall);
    }
    let features_compat = u64::from_le_bytes(buf[371..379].try_into().unwrap());
    if features_compat & features::DEVICE_LAYOUT_V1 == 0 {
        return Ok(None);
    }
    if buf.len() < POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE {
        return Err(LabelError::BufferTooSmall);
    }
    Ok(Some(
        buf[POOL_LABEL_DEVICE_LAYOUT_V1_OFFSET..POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE]
            .try_into()
            .unwrap(),
    ))
}

/// Return a verified borrowed view of the optional canonical topology roster.
pub fn decode_topology_roster_v1(
    buf: &[u8],
) -> Result<Option<PoolTopologyRosterV1<'_>>, LabelError> {
    if buf.len() < POOL_LABEL_V1_WIRE_SIZE {
        return Err(LabelError::BufferTooSmall);
    }
    let features_compat = u64::from_le_bytes(buf[371..379].try_into().unwrap());
    if features_compat & features::TOPOLOGY_ROSTER_V1 == 0 {
        return Ok(None);
    }
    if features_compat & features::DEVICE_LAYOUT_V1 == 0
        || buf.len()
            < POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET + POOL_LABEL_TOPOLOGY_ROSTER_V1_MIN_WIRE_SIZE
    {
        return Err(LabelError::BadTopologyRoster);
    }

    let roster = &buf[POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET..];
    if roster[0..8] != POOL_LABEL_TOPOLOGY_ROSTER_V1_MAGIC
        || roster[10..12] != [0, 0]
        || roster[24..28] != [0, 0, 0, 0]
    {
        return Err(LabelError::BadTopologyRoster);
    }
    let version = u16::from_le_bytes(roster[8..10].try_into().unwrap());
    if version != POOL_LABEL_TOPOLOGY_ROSTER_V1_VERSION {
        return Err(LabelError::UnsupportedTopologyRosterVersion(version));
    }
    let topology_generation = u64::from_le_bytes(roster[12..20].try_into().unwrap());
    let member_count = u32::from_le_bytes(roster[20..24].try_into().unwrap()) as usize;
    if member_count == 0 {
        return Err(LabelError::BadTopologyRoster);
    }
    let member_bytes_len = member_count
        .checked_mul(POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE)
        .ok_or(LabelError::BadTopologyRoster)?;
    let checksum_offset = POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE
        .checked_add(member_bytes_len)
        .ok_or(LabelError::BadTopologyRoster)?;
    let wire_size = checksum_offset
        .checked_add(POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE)
        .ok_or(LabelError::BadTopologyRoster)?;
    if POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET
        .checked_add(wire_size)
        .is_none_or(|end| end > POOL_LABEL_SIZE)
        || roster.len() < wire_size
    {
        return Err(LabelError::BadTopologyRoster);
    }
    let expected_checksum = &roster[checksum_offset..wire_size];
    if blake3::hash(&roster[..checksum_offset]).as_bytes() != expected_checksum {
        return Err(LabelError::TopologyRosterChecksumMismatch);
    }
    let member_bytes = &roster[POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE..checksum_offset];
    let decoded = PoolTopologyRosterV1 {
        topology_generation,
        member_bytes,
    };
    for index in 0..decoded.len() {
        let guid = decoded
            .member_guid(index)
            .ok_or(LabelError::BadTopologyRoster)?;
        for prior in 0..index {
            if decoded.member_guid(prior) == Some(guid) {
                return Err(LabelError::DuplicateTopologyRosterGuid);
            }
        }
    }
    Ok(Some(decoded))
}

/// Verify a label's checksum in-place (without allocating a separate buffer).
pub fn verify_label_checksum(label: &PoolLabelV1) -> bool {
    let mut buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
    let health = label.features_compat & features::DEVICE_HEALTH_STATE != 0;
    let policy = label.features_compat & features::POOL_REDUNDANCY_POLICY != 0;
    let layout = label.features_compat & features::DEVICE_LAYOUT_V1 != 0;
    let roster = label.features_compat & features::TOPOLOGY_ROSTER_V1 != 0;
    let lifecycle = label.features_compat & features::POOL_LIFECYCLE_V1 != 0;
    if encode_label_header(label, health, policy, layout, roster, lifecycle, &mut buf).is_err() {
        return false;
    }
    let (checksum_offset, checksum_end) = if policy {
        (POOL_LABEL_V1_CHECKSUM_OFFSET, POOL_LABEL_V1_EXT_WIRE_SIZE)
    } else if health {
        (
            POOL_LABEL_V1_CHECKSUM_HEALTH_OFFSET,
            POOL_LABEL_V1_HEALTH_WIRE_SIZE,
        )
    } else {
        (POOL_LABEL_V1_CHECKSUM_BASE_OFFSET, POOL_LABEL_V1_WIRE_SIZE)
    };
    buf[checksum_offset..checksum_end] == label.checksum
}

/// Compute the committed label-agreement fingerprint for a valid pool label.
#[must_use]
pub fn compute_label_agreement_fingerprint(label: &PoolLabelV1) -> PoolLabelFingerprint {
    let mut hasher = blake3::Hasher::new();
    hasher.update(POOL_LABEL_AGREEMENT_FINGERPRINT_DOMAIN);
    hasher.update(&label.magic);
    hasher.update(&label.version.to_le_bytes());
    hasher.update(&label.pool_guid);
    hasher.update(&label.device_guid);
    hasher.update(&label.pool_name_len.to_le_bytes());
    hasher.update(&label.pool_name);
    hasher.update(&[label.pool_state.to_u8()]);
    hasher.update(&label.commit_group.to_le_bytes());
    hasher.update(&label.label_commit_group.to_le_bytes());
    hasher.update(&label.device_index.to_le_bytes());
    hasher.update(&label.topology_generation.to_le_bytes());
    hasher.update(&label.device_count.to_le_bytes());
    hasher.update(&[label.device_class.to_u8()]);
    hasher.update(&label.device_capacity_bytes.to_le_bytes());
    hasher.update(&label.system_area_pointer.to_le_bytes());
    hasher.update(&label.system_area_size.to_le_bytes());
    hasher.update(&label.features_incompat.to_le_bytes());
    hasher.update(&label.features_ro_compat.to_le_bytes());
    hasher.update(&label.features_compat.to_le_bytes());
    hasher.update(&[label.device_health]);
    hasher.update(&label.device_read_errors.to_le_bytes());
    hasher.update(&label.device_write_errors.to_le_bytes());
    hasher.update(&label.device_checksum_errors.to_le_bytes());
    let (kind, first, second, reserved) = label.redundancy_policy.to_wire();
    hasher.update(&[kind, first, second, reserved]);
    hasher.update(&label.checksum);
    PoolLabelFingerprint(hasher.finalize().into())
}

impl PoolLabelV1 {
    /// Create a new label with default fields and zero checksum.
    /// Callers should populate fields then call [`seal_label`].
    #[must_use]
    pub fn new(pool_guid: [u8; 16], device_guid: [u8; 16], pool_name: &str) -> Self {
        let name_bytes = pool_name.as_bytes();
        let name_len = name_bytes.len().min(POOL_NAME_MAX);
        let mut name_buf = [0u8; POOL_NAME_MAX];
        name_buf[..name_len].copy_from_slice(&name_bytes[..name_len]);

        Self {
            magic: POOL_LABEL_MAGIC,
            version: 1,
            pool_guid,
            device_guid,
            pool_name: name_buf,
            pool_name_len: name_len as u16,
            pool_state: PoolState::Active,
            commit_group: 0,
            label_commit_group: 0,
            device_index: 0,
            topology_generation: 0,
            device_count: 1,
            device_class: DeviceClass::Hdd,
            device_capacity_bytes: 0,
            system_area_pointer: 0,
            system_area_size: 0,
            features_incompat: 0,
            features_ro_compat: 0,
            features_compat: 0,
            device_health: 0,
            device_read_errors: 0,
            device_write_errors: 0,
            device_checksum_errors: 0,
            redundancy_policy: PoolRedundancyPolicy::default(),
            checksum: [0u8; 32],
        }
    }

    /// Returns the pool name as a UTF-8 `&str`, truncating at
    /// `pool_name_len`. Returns an empty string for zero-length names.
    #[must_use]
    pub fn pool_name_str(&self) -> &str {
        let len = self.pool_name_len as usize;
        let slice = &self.pool_name[..len.min(POOL_NAME_MAX)];
        core::str::from_utf8(slice).unwrap_or("")
    }

    /// Compute the committed label-agreement fingerprint for this label.
    #[must_use]
    pub fn agreement_fingerprint(&self) -> PoolLabelFingerprint {
        compute_label_agreement_fingerprint(self)
    }

    /// Returns true when the pool uses per-object encryption.
    #[must_use]
    pub const fn is_encrypted(&self) -> bool {
        (self.features_incompat & features::ENCRYPTION_INCOMPAT) != 0
    }

    /// Set the encryption flag on this label.
    ///
    /// Callers must re-seal the label via [`seal_label`] after calling this.
    pub fn set_encrypted(&mut self) {
        self.features_incompat |= features::ENCRYPTION_INCOMPAT;
    }

    /// Returns true when the pool is managed by cluster authority
    /// (multi-node, lease-fenced, membership-aware).
    ///
    /// When true, standalone importers must refuse to open the pool
    /// unless cluster authority is available.
    #[must_use]
    pub const fn is_clustered(&self) -> bool {
        (self.features_incompat & features::CLUSTER_POOL_INCOMPAT) != 0
    }

    /// Set the cluster-pool flag on this label.
    ///
    /// Callers must re-seal the label via [`seal_label`] after calling this.
    pub fn set_clustered(&mut self) {
        self.features_incompat |= features::CLUSTER_POOL_INCOMPAT;
    }
}

/// Remove a device from pool membership by updating the label on a
/// remaining device.
///
/// Decrements `device_count`, increments `topology_generation`, and
/// recomputes the BLAKE3 checksum.  The label is sealed via
/// [`seal_label`] before returning.
///
/// # Errors
///
/// Returns [`LabelError::LastDevice`] when `device_count <= 1`
/// (cannot remove the last remaining device from a pool).
pub fn remove_device_from_label(label: &PoolLabelV1) -> Result<PoolLabelV1, LabelError> {
    if label.device_count <= 1 {
        return Err(LabelError::LastDevice);
    }

    let mut updated = label.clone();
    updated.device_count = updated.device_count.saturating_sub(1);
    updated.topology_generation = updated.topology_generation.saturating_add(1);

    // Recompute checksum
    seal_label(updated)
}

/// Returns `true` when `label` represents a device that has been
/// removed from the pool (i.e., `pool_state` is [`PoolState::Destroyed`]).
#[must_use]
pub fn is_device_removed(label: &PoolLabelV1) -> bool {
    label.pool_state == PoolState::Destroyed
}

// ---------------------------------------------------------------------------
// VCRL committed-root ledger format (system area)
// ---------------------------------------------------------------------------

/// Magic bytes for the VCRL committed-root ledger ("VCRL").
pub const VCRL_MAGIC: [u8; 4] = *b"VCRL";

/// Current VCRL ledger format version.
pub const VCRL_VERSION: u32 = 1;

/// Header size: magic(4) + version(4) + entry_count(4).
pub const VCRL_HEADER_SIZE: usize = 12;

/// Size of a single ledger entry: root_ino(8) + pool_uuid(32) + txg(8) + digest(32).
pub const VCRL_ENTRY_SIZE: usize = 80;

/// Footer size: BLAKE3-256 checksum of header + entries.
pub const VCRL_FOOTER_SIZE: usize = 32;

/// Minimum ledger size (header + footer, zero entries).
pub const VCRL_MIN_SIZE: usize = VCRL_HEADER_SIZE + VCRL_FOOTER_SIZE;

/// BLAKE3 domain separator for committed-root anchor hashes.
/// Must match the kmod CommittedRootAnchor domain so that self-hashes verify.
pub const VCRL_DOMAIN: &str = "tidefs-kmod-posix-vfs-committed-root-v1";

/// Expand a 16-byte pool GUID into a 32-byte pool UUID (zero-extend).
#[must_use]
pub fn pool_guid_to_uuid32(guid: &[u8; 16]) -> [u8; 32] {
    let mut uuid = [0u8; 32];
    uuid[..16].copy_from_slice(guid);
    uuid
}

/// A committed-root ledger entry supplied by pool creation or root commit code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VcrlEntry {
    pub root_ino: u64,
    pub pool_uuid: [u8; 32],
    pub txg: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VcrlEncodeError {
    EntryCountOverflow,
    BufferTooSmall { required: usize, provided: usize },
}

/// Compute the BLAKE3 entry digest for a VCRL ledger entry.
///
/// Domain: VCRL_DOMAIN. Input: root_ino || pool_uuid || txg (all LE).
#[must_use]
pub fn compute_vcrl_entry_digest(root_ino: u64, pool_uuid: &[u8; 32], txg: u64) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_derive_key(VCRL_DOMAIN);
    hasher.update(&root_ino.to_le_bytes());
    hasher.update(pool_uuid);
    hasher.update(&txg.to_le_bytes());
    hasher.finalize().into()
}

#[must_use]
pub fn vcrl_required_len(entry_count: usize) -> Option<usize> {
    entry_count
        .checked_mul(VCRL_ENTRY_SIZE)
        .and_then(|entries| VCRL_HEADER_SIZE.checked_add(entries))
        .and_then(|without_footer| without_footer.checked_add(VCRL_FOOTER_SIZE))
}

/// Encode a set of entries into a caller-provided VCRL ledger buffer.
///
/// The caller supplies only root identity fields. This function computes every
/// per-entry digest and the final ledger checksum internally, so callers cannot
/// smuggle an unauthenticated digest into a pool image.
pub fn encode_vcrl_ledger_into(
    entries: &[VcrlEntry],
    buf: &mut [u8],
) -> Result<usize, VcrlEncodeError> {
    let count = u32::try_from(entries.len()).map_err(|_| VcrlEncodeError::EntryCountOverflow)?;
    let total = vcrl_required_len(entries.len()).ok_or(VcrlEncodeError::EntryCountOverflow)?;
    if buf.len() < total {
        return Err(VcrlEncodeError::BufferTooSmall {
            required: total,
            provided: buf.len(),
        });
    }

    // Header
    buf[0..4].copy_from_slice(&VCRL_MAGIC);
    buf[4..8].copy_from_slice(&VCRL_VERSION.to_le_bytes());
    buf[8..12].copy_from_slice(&count.to_le_bytes());

    // Entries
    for (i, entry) in entries.iter().enumerate() {
        let off = VCRL_HEADER_SIZE + i * VCRL_ENTRY_SIZE;
        buf[off..off + 8].copy_from_slice(&entry.root_ino.to_le_bytes());
        buf[off + 8..off + 40].copy_from_slice(&entry.pool_uuid);
        buf[off + 40..off + 48].copy_from_slice(&entry.txg.to_le_bytes());
        let digest = compute_vcrl_entry_digest(entry.root_ino, &entry.pool_uuid, entry.txg);
        buf[off + 48..off + 80].copy_from_slice(&digest);
    }

    // Footer checksum over header + entries.
    let entries_bytes = entries.len() * VCRL_ENTRY_SIZE;
    let payload_end = VCRL_HEADER_SIZE + entries_bytes;
    let mut hasher = blake3::Hasher::new();
    hasher.update(&buf[..payload_end]);
    let checksum = hasher.finalize();
    buf[payload_end..payload_end + VCRL_FOOTER_SIZE].copy_from_slice(checksum.as_bytes());
    Ok(total)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn make_label(name: &str) -> PoolLabelV1 {
        let pool_guid = [0xAAu8; 16];
        let device_guid = [0xBBu8; 16];
        PoolLabelV1::new(pool_guid, device_guid, name)
    }

    #[test]
    fn encode_decode_roundtrip() {
        let label = make_label("testpool");
        let sealed = seal_label(label).unwrap();

        let mut buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
        encode_label(&sealed, &mut buf).unwrap();

        let decoded = decode_label(&buf).unwrap();
        assert_eq!(decoded.magic, POOL_LABEL_MAGIC);
        assert_eq!(decoded.version, 1);
        assert_eq!(decoded.pool_guid, [0xAAu8; 16]);
        assert_eq!(decoded.device_guid, [0xBBu8; 16]);
        assert_eq!(decoded.pool_name_str(), "testpool");
        assert_eq!(decoded.pool_state, PoolState::Active);
        assert_eq!(decoded, sealed);
        assert!(verify_label_checksum(&sealed));
    }

    #[test]
    fn device_health_administrative_offline_bit_roundtrips() {
        let mut label = make_label("offline-health");
        label.features_incompat |= features::DEVICE_ADMIN_OFFLINE_INCOMPAT;
        label.device_health = DEVICE_HEALTH_ADMIN_OFFLINE | 1;
        label.device_read_errors = 7;
        let sealed = seal_label(label).unwrap();
        let mut buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
        encode_label(&sealed, &mut buf).unwrap();

        let decoded = decode_label(&buf).unwrap();
        assert_ne!(
            decoded.features_incompat & features::DEVICE_ADMIN_OFFLINE_INCOMPAT,
            0
        );
        assert_ne!(decoded.device_health & DEVICE_HEALTH_ADMIN_OFFLINE, 0);
        assert_eq!(decoded.device_health & DEVICE_HEALTH_STATE_MASK, 1);
        assert_eq!(decoded.device_read_errors, 7);
    }

    #[test]
    fn encode_decode_roundtrip_with_device_layout_sidecar() {
        let layout = [0x5Au8; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
        let label = make_label("layout");
        let sealed = seal_label_with_device_layout(label, Some(&layout)).unwrap();

        let mut buf = [0u8; POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE];
        encode_label_with_device_layout(&sealed, Some(&layout), &mut buf).unwrap();

        let decoded = decode_label(&buf).unwrap();
        assert!(decoded.features_compat & features::DEVICE_LAYOUT_V1 != 0);
        assert_eq!(decoded.checksum, sealed.checksum);
        assert_eq!(decode_device_layout_v1_bytes(&buf).unwrap(), Some(layout));
        assert!(verify_label_checksum(&decoded));
    }

    #[test]
    fn topology_roster_roundtrip_preserves_indexed_member_identity() {
        let layout = [0x5Au8; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
        let members = [[0x11; 16], [0x22; 16]];
        let mut label = PoolLabelV1::new([0xAA; 16], members[1], "roster");
        label.device_index = 1;
        label.device_count = 2;
        label.topology_generation = 9;
        let sealed = seal_label_with_extensions(label, Some(&layout), Some(&members)).unwrap();
        let mut buf = [0u8; POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE
            + 2 * POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE];

        encode_label_with_extensions(&sealed, Some(&layout), Some(&members), &mut buf).unwrap();

        let decoded = decode_label(&buf).unwrap();
        assert!(decoded.features_compat & features::TOPOLOGY_ROSTER_V1 != 0);
        assert!(verify_label_checksum(&decoded));
        let roster = decode_topology_roster_v1(&buf).unwrap().unwrap();
        assert_eq!(roster.topology_generation(), 9);
        assert_eq!(roster.len(), 2);
        assert_eq!(roster.member_guid(0), Some(members[0]));
        assert_eq!(roster.member_guid(1), Some(members[1]));
        assert_eq!(roster.member_guid(2), None);
    }

    #[test]
    fn topology_roster_corruption_fails_closed() {
        let layout = [0x5Au8; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
        let members = [[0x11; 16], [0x22; 16]];
        let mut label = PoolLabelV1::new([0xAA; 16], members[0], "roster-corrupt");
        label.device_count = 2;
        label.topology_generation = 3;
        let sealed = seal_label_with_extensions(label, Some(&layout), Some(&members)).unwrap();
        let mut buf = [0u8; POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE
            + 2 * POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE];
        encode_label_with_extensions(&sealed, Some(&layout), Some(&members), &mut buf).unwrap();
        buf[POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET + POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE] ^= 1;

        assert_eq!(
            decode_label(&buf),
            Err(LabelError::TopologyRosterChecksumMismatch)
        );
    }

    #[test]
    fn topology_roster_rejects_duplicate_or_wrong_self_identity() {
        let layout = [0x5Au8; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
        let mut label = PoolLabelV1::new([0xAA; 16], [0x22; 16], "roster-invalid");
        label.device_index = 1;
        label.device_count = 2;
        label.topology_generation = 3;

        assert_eq!(
            seal_label_with_extensions(
                label.clone(),
                Some(&layout),
                Some(&[[0x22; 16], [0x22; 16]])
            ),
            Err(LabelError::DuplicateTopologyRosterGuid)
        );
        assert_eq!(
            seal_label_with_extensions(label, Some(&layout), Some(&[[0x11; 16], [0x33; 16]])),
            Err(LabelError::BadTopologyRoster)
        );
    }

    #[test]
    fn topology_roster_rejects_truncated_stale_or_incomplete_authority() {
        let layout = [0x5Au8; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
        let members = [[0x11; 16], [0x22; 16]];
        let mut label = PoolLabelV1::new([0xAA; 16], members[1], "roster-structural");
        label.device_index = 1;
        label.device_count = 2;
        label.topology_generation = 9;
        let sealed = seal_label_with_extensions(label, Some(&layout), Some(&members)).unwrap();
        let mut encoded = [0u8; POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE
            + 2 * POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE];
        encode_label_with_extensions(&sealed, Some(&layout), Some(&members), &mut encoded).unwrap();

        assert_eq!(
            decode_label(&encoded[..encoded.len() - 1]),
            Err(LabelError::BadTopologyRoster)
        );

        let mut stale = encoded;
        let roster_start = POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET;
        stale[roster_start + 12..roster_start + 20].copy_from_slice(&8u64.to_le_bytes());
        let stale_checksum_offset = stale.len() - POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE;
        let stale_checksum = blake3::hash(&stale[roster_start..stale_checksum_offset]);
        stale[stale_checksum_offset..].copy_from_slice(stale_checksum.as_bytes());
        assert_eq!(decode_label(&stale), Err(LabelError::BadTopologyRoster));

        let mut incomplete = encoded;
        incomplete[roster_start + 20..roster_start + 24].copy_from_slice(&1u32.to_le_bytes());
        let incomplete_checksum_offset = roster_start
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE;
        let incomplete_checksum =
            blake3::hash(&incomplete[roster_start..incomplete_checksum_offset]);
        incomplete[incomplete_checksum_offset
            ..incomplete_checksum_offset + POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE]
            .copy_from_slice(incomplete_checksum.as_bytes());
        assert_eq!(
            decode_label(&incomplete),
            Err(LabelError::BadTopologyRoster)
        );
    }

    fn encode_lifecycle_label(kind: PoolLifecycleKindV1, sequence: u64, payload: &[u8]) -> Vec<u8> {
        let layout = [0x5Au8; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
        let members = [[0x11; 16], [0x22; 16]];
        let mut label = PoolLabelV1::new([0xAA; 16], members[1], "lifecycle");
        label.device_index = 1;
        label.device_count = 2;
        label.topology_generation = 9;
        let lifecycle = PoolLifecycleRecordV1::new(sequence, 9, kind, payload).unwrap();
        let sealed =
            seal_label_with_all_extensions(label, Some(&layout), Some(&members), Some(lifecycle))
                .unwrap();
        let mut encoded = vec![0; POOL_LABEL_SIZE];
        encode_label_with_all_extensions(
            &sealed,
            Some(&layout),
            Some(&members),
            Some(lifecycle),
            &mut encoded,
        )
        .unwrap();
        encoded
    }

    fn lifecycle_offset(member_count: usize) -> usize {
        POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE
            + member_count * POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE
    }

    fn rechecksum_lifecycle(encoded: &mut [u8], start: usize, payload_len: usize) {
        let checksum_offset = start + POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE + payload_len;
        let checksum = blake3::hash(&encoded[start..checksum_offset]);
        encoded[checksum_offset..checksum_offset + POOL_LABEL_LIFECYCLE_V1_CHECKSUM_SIZE]
            .copy_from_slice(checksum.as_bytes());
    }

    #[test]
    fn lifecycle_roundtrip_preserves_clear_removal_and_replacement() {
        let cases: &[(PoolLifecycleKindV1, u64, &[u8])] = &[
            (PoolLifecycleKindV1::Clear, 4, b""),
            (PoolLifecycleKindV1::DeviceRemoval, 5, b"removal-intent"),
            (
                PoolLifecycleKindV1::DeviceReplacement,
                6,
                b"replacement-evidence",
            ),
        ];

        for &(kind, sequence, payload) in cases {
            let encoded = encode_lifecycle_label(kind, sequence, payload);
            let label = decode_label(&encoded).unwrap();
            assert!(label.features_compat & features::POOL_LIFECYCLE_V1 != 0);
            let lifecycle = decode_pool_lifecycle_v1(&encoded).unwrap().unwrap();
            assert_eq!(lifecycle.sequence(), sequence);
            assert_eq!(lifecycle.topology_generation(), 9);
            assert_eq!(lifecycle.kind(), kind);
            assert_eq!(lifecycle.payload(), payload);
            assert_eq!(
                pool_lifecycle_v1_wire_size(lifecycle).unwrap(),
                POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE
                    + payload.len()
                    + POOL_LABEL_LIFECYCLE_V1_CHECKSUM_SIZE
            );
        }
    }

    #[test]
    fn lifecycle_requires_roster_valid_sequence_and_matching_topology() {
        let layout = [0x5Au8; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
        let members = [[0x11; 16], [0x22; 16]];
        let mut label = PoolLabelV1::new([0xAA; 16], members[0], "lifecycle-invalid");
        label.device_count = 2;
        label.topology_generation = 9;
        let removal =
            PoolLifecycleRecordV1::new(1, 9, PoolLifecycleKindV1::DeviceRemoval, b"intent")
                .unwrap();

        assert_eq!(
            seal_label_with_all_extensions(label.clone(), Some(&layout), None, Some(removal)),
            Err(LabelError::BadPoolLifecycle)
        );
        let stale = PoolLifecycleRecordV1::new(1, 8, PoolLifecycleKindV1::DeviceRemoval, b"intent")
            .unwrap();
        assert_eq!(
            seal_label_with_all_extensions(label, Some(&layout), Some(&members), Some(stale)),
            Err(LabelError::BadPoolLifecycle)
        );
        assert_eq!(
            PoolLifecycleRecordV1::new(0, 9, PoolLifecycleKindV1::Clear, b""),
            Err(LabelError::BadPoolLifecycle)
        );
        assert_eq!(
            PoolLifecycleRecordV1::new(1, 9, PoolLifecycleKindV1::Clear, b"payload"),
            Err(LabelError::BadPoolLifecycle)
        );
        assert_eq!(
            PoolLifecycleRecordV1::new(1, 9, PoolLifecycleKindV1::DeviceRemoval, b""),
            Err(LabelError::BadPoolLifecycle)
        );
    }

    #[test]
    fn lifecycle_checksum_corruption_and_truncation_fail_closed() {
        let mut encoded = encode_lifecycle_label(PoolLifecycleKindV1::DeviceRemoval, 7, b"intent");
        let start = lifecycle_offset(2);
        encoded[start + POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE] ^= 1;
        assert_eq!(
            decode_label(&encoded),
            Err(LabelError::PoolLifecycleChecksumMismatch)
        );

        let encoded = encode_lifecycle_label(PoolLifecycleKindV1::Clear, 8, b"");
        let exact_end = start + POOL_LABEL_LIFECYCLE_V1_MIN_WIRE_SIZE;
        assert_eq!(
            decode_label(&encoded[..exact_end - 1]),
            Err(LabelError::BadPoolLifecycle)
        );
    }

    #[test]
    fn lifecycle_rejects_invalid_kind_reserved_payload_and_generation() {
        let start = lifecycle_offset(2);

        let mut invalid_kind =
            encode_lifecycle_label(PoolLifecycleKindV1::DeviceRemoval, 9, b"intent");
        invalid_kind[start + 10] = 0xFF;
        assert_eq!(
            decode_label(&invalid_kind),
            Err(LabelError::BadPoolLifecycle)
        );

        let mut reserved = encode_lifecycle_label(PoolLifecycleKindV1::DeviceRemoval, 9, b"intent");
        reserved[start + 11] = 1;
        assert_eq!(decode_label(&reserved), Err(LabelError::BadPoolLifecycle));

        let mut clear_with_payload =
            encode_lifecycle_label(PoolLifecycleKindV1::DeviceRemoval, 9, b"intent");
        clear_with_payload[start + 10] = PoolLifecycleKindV1::Clear as u8;
        rechecksum_lifecycle(&mut clear_with_payload, start, b"intent".len());
        assert_eq!(
            decode_label(&clear_with_payload),
            Err(LabelError::BadPoolLifecycle)
        );

        let mut active_without_payload = encode_lifecycle_label(PoolLifecycleKindV1::Clear, 9, b"");
        active_without_payload[start + 10] = PoolLifecycleKindV1::DeviceReplacement as u8;
        rechecksum_lifecycle(&mut active_without_payload, start, 0);
        assert_eq!(
            decode_label(&active_without_payload),
            Err(LabelError::BadPoolLifecycle)
        );

        let mut stale_generation =
            encode_lifecycle_label(PoolLifecycleKindV1::DeviceRemoval, 9, b"intent");
        stale_generation[start + 20..start + 28].copy_from_slice(&8u64.to_le_bytes());
        rechecksum_lifecycle(&mut stale_generation, start, b"intent".len());
        assert_eq!(
            decode_label(&stale_generation),
            Err(LabelError::BadPoolLifecycle)
        );
    }

    #[test]
    fn checksum_detects_corruption() {
        let label = make_label("corrupt");
        let sealed = seal_label(label).unwrap();

        let mut buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
        encode_label(&sealed, &mut buf).unwrap();

        // Flip a byte in the payload area (pool_guid), before the checksum.
        buf[8] ^= 0x01;

        let result = decode_label(&buf);
        assert_eq!(result, Err(LabelError::ChecksumMismatch));
    }

    #[test]
    fn agreement_fingerprint_is_stable_for_same_committed_label() {
        let sealed = seal_label(make_label("agree")).unwrap();

        assert_ne!(sealed.agreement_fingerprint(), PoolLabelFingerprint::ZERO);
        assert_eq!(
            sealed.agreement_fingerprint(),
            compute_label_agreement_fingerprint(&sealed)
        );
    }

    #[test]
    fn agreement_fingerprint_changes_with_committed_label_evidence() {
        let mut a = make_label("agree-change");
        a.commit_group = 7;
        a.label_commit_group = 7;
        let a = seal_label(a).unwrap();

        let mut b = make_label("agree-change");
        b.commit_group = 8;
        b.label_commit_group = 8;
        let b = seal_label(b).unwrap();

        assert_ne!(a.agreement_fingerprint(), b.agreement_fingerprint());
    }

    #[test]
    fn bad_magic_rejected() {
        let label = make_label("badmagic");
        let sealed = seal_label(label).unwrap();

        let mut buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
        encode_label(&sealed, &mut buf).unwrap();

        buf[0] = b'X';
        assert_eq!(decode_label(&buf), Err(LabelError::BadMagic));
    }

    #[test]
    fn bad_version_rejected() {
        let label = make_label("badver");
        let sealed = seal_label(label).unwrap();

        let mut buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
        encode_label(&sealed, &mut buf).unwrap();

        buf[4..8].copy_from_slice(&42u32.to_le_bytes());
        assert_eq!(decode_label(&buf), Err(LabelError::UnsupportedVersion(42)));
    }

    #[test]
    fn pool_state_roundtrip() {
        for v in 0u8..=2u8 {
            let state = PoolState::from_u8(v).unwrap();
            assert_eq!(state.to_u8(), v);
        }
        assert!(PoolState::from_u8(3).is_none());
        assert!(PoolState::from_u8(255).is_none());
    }

    #[test]
    fn device_class_roundtrip() {
        for v in 0u8..=6u8 {
            let class = DeviceClass::from_u8(v).unwrap();
            assert_eq!(class.to_u8(), v);
        }
        assert!(DeviceClass::from_u8(7).is_none());
        assert!(DeviceClass::from_u8(255).is_none());
    }

    #[test]
    fn pool_redundancy_policy_roundtrip() {
        let policies = [
            PoolRedundancyPolicy::replicated(1),
            PoolRedundancyPolicy::replicated(3),
            PoolRedundancyPolicy::erasure(4, 2),
        ];

        for policy in policies {
            let (kind, first, second, reserved) = policy.to_wire();
            assert_eq!(reserved, 0);
            assert_eq!(
                PoolRedundancyPolicy::from_wire(kind, first, second),
                Some(policy)
            );
            assert!(policy.is_well_formed());
        }

        assert_eq!(PoolRedundancyPolicy::replicated(1).target_width(), 1);
        assert_eq!(PoolRedundancyPolicy::erasure(4, 2).target_width(), 6);
        assert_eq!(format!("{}", PoolRedundancyPolicy::replicated(1)), "single");
        assert_eq!(
            format!("{}", PoolRedundancyPolicy::replicated(3)),
            "replicated=3"
        );
        assert_eq!(
            format!("{}", PoolRedundancyPolicy::erasure(4, 2)),
            "erasure=4+2"
        );
    }

    #[test]
    fn pool_redundancy_policy_rejects_invalid_wire_values() {
        assert_eq!(PoolRedundancyPolicy::from_wire(0, 0, 0), None);
        assert_eq!(PoolRedundancyPolicy::from_wire(0, 2, 1), None);
        assert_eq!(PoolRedundancyPolicy::from_wire(1, 2, 0), None);
        assert_eq!(PoolRedundancyPolicy::from_wire(99, 1, 1), None);
        assert!(!PoolRedundancyPolicy::replicated(0).is_well_formed());
        assert!(!PoolRedundancyPolicy::erasure(0, 1).is_well_formed());
        assert!(!PoolRedundancyPolicy::erasure(1, 0).is_well_formed());
    }

    #[test]
    fn pool_name_truncation() {
        let long = "a".repeat(500);
        let label = make_label(&long);
        assert_eq!(label.pool_name_len as usize, 255);
        assert_eq!(label.pool_name_str().len(), 255);
    }

    #[test]
    fn verify_checksum_in_place() {
        let label = make_label("verify");
        let sealed = seal_label(label).unwrap();
        assert!(verify_label_checksum(&sealed));

        let mut corrupted = sealed.clone();
        corrupted.device_capacity_bytes ^= 1;
        assert!(!verify_label_checksum(&corrupted));
    }

    #[test]
    fn buffer_too_small() {
        let label = make_label("small");
        let mut buf = [0u8; 10];
        assert_eq!(
            encode_label(&label, &mut buf),
            Err(LabelError::BufferTooSmall)
        );
        assert_eq!(decode_label(&buf), Err(LabelError::BufferTooSmall));
    }

    #[test]
    fn is_importable() {
        assert!(PoolState::Active.is_importable());
        assert!(PoolState::Exported.is_importable());
        assert!(!PoolState::Destroyed.is_importable());
    }

    #[test]
    fn data_bearing_device_classes() {
        assert!(DeviceClass::Hdd.is_data_bearing());
        assert!(DeviceClass::Ssd.is_data_bearing());
        assert!(DeviceClass::Nvme.is_data_bearing());
        assert!(DeviceClass::Special.is_data_bearing());
        assert!(!DeviceClass::LogDevice.is_data_bearing());
        assert!(!DeviceClass::Cache.is_data_bearing());
    }

    // ── remove_device_from_label tests ──────────────────────────────

    fn make_test_label(device_count: u32, generation: u64) -> PoolLabelV1 {
        let mut label = make_label("testpool");
        label.device_count = device_count;
        label.topology_generation = generation;
        label
    }

    #[test]
    fn remove_device_decrements_count() {
        let label = make_test_label(3, 5);
        let updated = remove_device_from_label(&label).unwrap();
        assert_eq!(updated.device_count, 2);
        assert_eq!(updated.topology_generation, 6);
        assert_eq!(updated.pool_guid, label.pool_guid);
        assert_eq!(updated.pool_name_str(), label.pool_name_str());
    }

    #[test]
    fn remove_device_recomputes_checksum() {
        let label = make_test_label(2, 1);
        let updated = remove_device_from_label(&label).unwrap();
        // Checksum must differ from original since device_count and generation changed
        assert_ne!(updated.checksum, label.checksum);
        // Updated label must pass self-verification
        assert!(verify_label_checksum(&updated));
    }

    #[test]
    fn remove_device_last_device_is_error() {
        let label = make_test_label(1, 0);
        let result = remove_device_from_label(&label);
        assert_eq!(result, Err(LabelError::LastDevice));
    }

    #[test]
    fn remove_device_zero_device_count_is_error() {
        let mut label = make_label("empty");
        label.device_count = 0;
        let result = remove_device_from_label(&label);
        assert_eq!(result, Err(LabelError::LastDevice));
    }

    #[test]
    fn remove_device_preserves_original() {
        let label = make_test_label(4, 10);
        let original = label.clone();
        let _updated = remove_device_from_label(&label).unwrap();
        // Original label must be unchanged
        assert_eq!(label.device_count, original.device_count);
        assert_eq!(label.topology_generation, original.topology_generation);
    }

    #[test]
    fn remove_device_roundtrip_encode_decode() {
        let label = make_test_label(3, 7);
        let updated = remove_device_from_label(&label).unwrap();

        // Encode the updated label
        let mut buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
        encode_label(&updated, &mut buf).unwrap();

        // Decode back
        let decoded = decode_label(&buf).unwrap();
        assert_eq!(decoded.device_count, 2);
        assert_eq!(decoded.topology_generation, 8);
        assert_eq!(decoded.checksum, updated.checksum);
    }

    #[test]
    fn remove_device_topology_generation_wraps() {
        let mut label = make_test_label(2, u64::MAX);
        // seal it so checksum matches pre-removal state
        label = seal_label(label).unwrap();
        let updated = remove_device_from_label(&label).unwrap();
        // saturating_add on u64::MAX wraps to u64::MAX; 0 would be wrapping_add
        // Using saturating_add means it stays at u64::MAX. This is acceptable.
        assert_eq!(updated.topology_generation, u64::MAX);
        assert_eq!(updated.device_count, 1);
    }

    #[test]
    fn remove_device_multiple_times() {
        let label = make_test_label(4, 0);
        let after1 = remove_device_from_label(&label).unwrap();
        assert_eq!(after1.device_count, 3);
        assert_eq!(after1.topology_generation, 1);

        let after2 = remove_device_from_label(&after1).unwrap();
        assert_eq!(after2.device_count, 2);
        assert_eq!(after2.topology_generation, 2);

        let after3 = remove_device_from_label(&after2).unwrap();
        assert_eq!(after3.device_count, 1);
        assert_eq!(after3.topology_generation, 3);

        // Cannot remove the last device
        assert_eq!(
            remove_device_from_label(&after3),
            Err(LabelError::LastDevice)
        );
    }

    #[test]
    fn remove_device_checksum_detects_tampering() {
        let label = make_test_label(3, 5);
        let mut updated = remove_device_from_label(&label).unwrap();
        // Tamper with device_count after sealing
        updated.device_count = 99;
        assert!(!verify_label_checksum(&updated));
    }

    #[test]
    fn last_device_error_display() {
        let err = LabelError::LastDevice;
        let s = format!("{err}");
        assert_eq!(s, "cannot remove last device from pool");
    }

    #[test]
    fn is_device_removed_false_for_active() {
        let label = make_test_label(3, 1);
        assert!(!is_device_removed(&label));
    }

    // ── CommittedRootState tests ──────────────────────────────────────

    #[test]
    fn committed_root_state_valid() {
        let s = CommittedRootState::Valid {
            txg: 42,
            device_index: 0,
        };
        assert!(matches!(
            s,
            CommittedRootState::Valid {
                txg: 42,
                device_index: 0
            }
        ));
    }

    #[test]
    fn committed_root_state_current() {
        let s = CommittedRootState::Current {
            txg: 100,
            device_index: 1,
        };
        match s {
            CommittedRootState::Current { txg, device_index } => {
                assert_eq!(txg, 100);
                assert_eq!(device_index, 1);
            }
            _ => panic!("expected Current"),
        }
    }

    #[test]
    fn committed_root_state_corrupt() {
        let s = CommittedRootState::Corrupt {
            device_index: 2,
            txg: 7,
        };
        match s {
            CommittedRootState::Corrupt { device_index, txg } => {
                assert_eq!(device_index, 2);
                assert_eq!(txg, 7);
            }
            _ => panic!("expected Corrupt"),
        }
    }

    #[test]
    fn committed_root_state_empty() {
        assert_eq!(CommittedRootState::Empty, CommittedRootState::Empty);
    }

    #[test]
    fn committed_root_state_display() {
        let s = format!(
            "{}",
            CommittedRootState::Valid {
                txg: 5,
                device_index: 0
            }
        );
        assert!(s.contains("txg=5"));
        let s = format!(
            "{}",
            CommittedRootState::Current {
                txg: 10,
                device_index: 1
            }
        );
        assert!(s.contains("current root"));
        let s = format!(
            "{}",
            CommittedRootState::Corrupt {
                device_index: 2,
                txg: 3
            }
        );
        assert!(s.contains("corrupt root"));
        let s = format!("{}", CommittedRootState::Empty);
        assert!(s.contains("empty"));
    }

    #[test]
    fn committed_root_state_clone_eq() {
        let a = CommittedRootState::Valid {
            txg: 1,
            device_index: 0,
        };
        let b = a;
        assert_eq!(a, b);
        let c = CommittedRootState::Valid {
            txg: 2,
            device_index: 0,
        };
        assert_ne!(a, c);
    }

    #[test]
    fn vcrl_encoder_computes_entry_digest() {
        let entry = VcrlEntry {
            root_ino: 1,
            pool_uuid: [0x42; 32],
            txg: 7,
        };
        let mut buf = [0u8; VCRL_HEADER_SIZE + VCRL_ENTRY_SIZE + VCRL_FOOTER_SIZE];
        let written = encode_vcrl_ledger_into(&[entry.clone()], &mut buf).unwrap();
        assert_eq!(written, buf.len());
        assert_eq!(&buf[0..4], &VCRL_MAGIC);
        assert_eq!(u32::from_le_bytes(buf[8..12].try_into().unwrap()), 1);

        let stored_digest: [u8; 32] = buf[60..92].try_into().unwrap();
        assert_eq!(
            stored_digest,
            compute_vcrl_entry_digest(entry.root_ino, &entry.pool_uuid, entry.txg)
        );

        let mut footer_hasher = blake3::Hasher::new();
        footer_hasher.update(&buf[..VCRL_HEADER_SIZE + VCRL_ENTRY_SIZE]);
        assert_eq!(
            &buf[VCRL_HEADER_SIZE + VCRL_ENTRY_SIZE..written],
            footer_hasher.finalize().as_bytes()
        );
    }

    #[test]
    fn vcrl_encoder_requires_caller_buffer() {
        let entry = VcrlEntry {
            root_ino: 1,
            pool_uuid: [0x24; 32],
            txg: 1,
        };
        let mut short = [0u8; VCRL_MIN_SIZE];
        let err = encode_vcrl_ledger_into(&[entry], &mut short).unwrap_err();
        assert_eq!(
            err,
            VcrlEncodeError::BufferTooSmall {
                required: VCRL_HEADER_SIZE + VCRL_ENTRY_SIZE + VCRL_FOOTER_SIZE,
                provided: VCRL_MIN_SIZE,
            }
        );
    }

    // ── Wire format constant assertions ─────────────────────────────

    #[test]
    fn format_constants_match_411_436_440_layout() {
        assert_eq!(POOL_LABEL_MAGIC, *b"VBFS");
        assert_eq!(POOL_LABEL_V1_WIRE_SIZE, 411);
        assert_eq!(POOL_LABEL_V1_HEALTH_WIRE_SIZE, 436);
        assert_eq!(POOL_LABEL_V1_EXT_WIRE_SIZE, 440);
        assert_eq!(POOL_LABEL_V1_CHECKSUM_BASE_OFFSET, 379);
        assert_eq!(POOL_LABEL_V1_CHECKSUM_HEALTH_OFFSET, 404);
        assert_eq!(POOL_LABEL_V1_CHECKSUM_OFFSET, 408);
        assert_eq!(POOL_LABEL_SIZE, 262_144);
        assert_eq!(POOL_NAME_MAX, 255);

        // VCRL constants.
        assert_eq!(VCRL_MAGIC, *b"VCRL");
        assert_eq!(VCRL_VERSION, 1);
        assert_eq!(VCRL_HEADER_SIZE, 12);
        assert_eq!(VCRL_ENTRY_SIZE, 80);
        assert_eq!(VCRL_FOOTER_SIZE, 32);
        assert_eq!(VCRL_MIN_SIZE, 44);

        // Internal consistency: extended = base + health fields + policy fields.
        assert_eq!(POOL_LABEL_V1_HEALTH_WIRE_SIZE, POOL_LABEL_V1_WIRE_SIZE + 25);
        assert_eq!(
            POOL_LABEL_V1_EXT_WIRE_SIZE,
            POOL_LABEL_V1_HEALTH_WIRE_SIZE + 4
        );
        assert_eq!(
            POOL_LABEL_V1_CHECKSUM_HEALTH_OFFSET,
            POOL_LABEL_V1_CHECKSUM_BASE_OFFSET + 25
        );
        assert_eq!(
            POOL_LABEL_V1_CHECKSUM_OFFSET,
            POOL_LABEL_V1_CHECKSUM_HEALTH_OFFSET + 4
        );
    }

    // ── Helpers for decode-rejection tests ──────────────────────────

    /// Encode a label into a fresh current extended buffer and return
    /// (buffer, checksum_offset, has_health).
    fn encode_valid_ext_label(name: &str) -> ([u8; POOL_LABEL_V1_EXT_WIRE_SIZE], usize, bool) {
        let label = make_label(name);
        let sealed = seal_label(label).unwrap();
        let mut buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
        encode_label(&sealed, &mut buf).unwrap();
        // The current extended buffer triggers both health and policy
        // extensions in encode_label.
        let has_health = u64::from_le_bytes(buf[371..379].try_into().unwrap())
            & features::DEVICE_HEALTH_STATE
            != 0;
        assert!(
            has_health,
            "EXT_WIRE_SIZE buffer should set DEVICE_HEALTH_STATE"
        );
        assert!(
            u64::from_le_bytes(buf[371..379].try_into().unwrap())
                & features::POOL_REDUNDANCY_POLICY
                != 0,
            "EXT_WIRE_SIZE buffer should set POOL_REDUNDANCY_POLICY"
        );
        (buf, POOL_LABEL_V1_CHECKSUM_OFFSET, has_health)
    }

    /// Recompute the BLAKE3 checksum over buf[0..cksum_off] and write it
    /// into buf[cksum_off..cksum_off+32].
    fn rechecksum_buf(buf: &mut [u8], cksum_off: usize) {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&buf[0..cksum_off]);
        let digest = hasher.finalize();
        buf[cksum_off..cksum_off + 32].copy_from_slice(digest.as_bytes());
    }

    // ── Decode rejection: BadPoolState via corrupt buffer ───────────

    #[test]
    fn decode_rejects_bad_pool_state() {
        let (mut buf, cksum_off, _) = encode_valid_ext_label("badpool");
        buf[297] = 0xFF;
        rechecksum_buf(&mut buf, cksum_off);
        assert_eq!(decode_label(&buf), Err(LabelError::BadPoolState(0xFF)));
    }

    #[test]
    fn decode_rejects_bad_pool_state_boundary_3() {
        let (mut buf, cksum_off, _) = encode_valid_ext_label("boundary");
        buf[297] = 3; // valid range: 0..=2
        rechecksum_buf(&mut buf, cksum_off);
        assert_eq!(decode_label(&buf), Err(LabelError::BadPoolState(3)));
    }

    // ── Decode rejection: BadDeviceClass via corrupt buffer ─────────

    #[test]
    fn decode_rejects_bad_device_class() {
        let (mut buf, cksum_off, _) = encode_valid_ext_label("badclass");
        buf[330] = 0xFF;
        rechecksum_buf(&mut buf, cksum_off);
        assert_eq!(decode_label(&buf), Err(LabelError::BadDeviceClass(0xFF)));
    }

    #[test]
    fn decode_rejects_bad_device_class_boundary_7() {
        let (mut buf, cksum_off, _) = encode_valid_ext_label("classbound");
        buf[330] = 7; // valid range: 0..=6
        rechecksum_buf(&mut buf, cksum_off);
        assert_eq!(decode_label(&buf), Err(LabelError::BadDeviceClass(7)));
    }

    // ── Decode rejection: NameTooLong via corrupt buffer ────────────

    #[test]
    fn decode_rejects_name_too_long_300() {
        let (mut buf, cksum_off, _) = encode_valid_ext_label("okname");
        buf[40..42].copy_from_slice(&300u16.to_le_bytes());
        rechecksum_buf(&mut buf, cksum_off);
        assert_eq!(decode_label(&buf), Err(LabelError::NameTooLong));
    }

    #[test]
    fn decode_accepts_name_at_254() {
        let (mut buf, cksum_off, _) = encode_valid_ext_label("okname");
        buf[40..42].copy_from_slice(&254u16.to_le_bytes());
        rechecksum_buf(&mut buf, cksum_off);
        assert!(decode_label(&buf).is_ok());
    }

    #[test]
    fn decode_rejects_name_at_256() {
        let (mut buf, cksum_off, _) = encode_valid_ext_label("okname");
        buf[40..42].copy_from_slice(&256u16.to_le_bytes());
        rechecksum_buf(&mut buf, cksum_off);
        assert_eq!(decode_label(&buf), Err(LabelError::NameTooLong));
    }

    // ── Boundary tests: exact minimum / one-byte-short / health ext ─

    #[test]
    fn decode_exact_411_byte_buffer_succeeds() {
        let label = make_label("exact411");
        let sealed = seal_label(label).unwrap();
        let mut short_buf = [0u8; POOL_LABEL_V1_WIRE_SIZE];
        encode_label(&sealed, &mut short_buf).unwrap();
        let decoded = decode_label(&short_buf).unwrap();
        assert_eq!(decoded.magic, POOL_LABEL_MAGIC);
    }

    #[test]
    fn decode_410_byte_buffer_rejected() {
        let buf = [0u8; 410];
        assert_eq!(decode_label(&buf), Err(LabelError::BufferTooSmall));
    }

    #[test]
    fn decode_411_byte_buffer_with_health_flag_rejected() {
        let (ext_buf, _, _) = encode_valid_ext_label("healthtest");
        let mut short_buf = [0u8; POOL_LABEL_V1_WIRE_SIZE];
        short_buf.copy_from_slice(&ext_buf[..POOL_LABEL_V1_WIRE_SIZE]);
        let mut fc = u64::from_le_bytes(short_buf[371..379].try_into().unwrap());
        fc |= features::DEVICE_HEALTH_STATE;
        short_buf[371..379].copy_from_slice(&fc.to_le_bytes());
        rechecksum_buf(&mut short_buf, POOL_LABEL_V1_CHECKSUM_BASE_OFFSET);
        assert_eq!(decode_label(&short_buf), Err(LabelError::BufferTooSmall));
    }

    #[test]
    fn decode_exact_436_byte_buffer_with_health_succeeds() {
        let label = make_label("exact436");
        let sealed = seal_label(label).unwrap();
        let mut buf = [0u8; POOL_LABEL_V1_HEALTH_WIRE_SIZE];
        encode_label(&sealed, &mut buf).unwrap();
        let decoded = decode_label(&buf).unwrap();
        assert_eq!(decoded.magic, POOL_LABEL_MAGIC);
        assert_eq!(
            decoded.redundancy_policy,
            PoolRedundancyPolicy::replicated(1)
        );
    }

    #[test]
    fn decode_435_byte_with_health_flag_rejected() {
        let label = make_label("healthext435");
        let sealed = seal_label(label).unwrap();
        let mut full_buf = [0u8; POOL_LABEL_V1_HEALTH_WIRE_SIZE];
        encode_label(&sealed, &mut full_buf).unwrap();
        // Truncating to 435 bytes with the health flag still set in
        // features_compat should trigger BufferTooSmall before the checksum
        // read, so no re-checksum is needed.
        let mut short = [0u8; 435];
        short.copy_from_slice(&full_buf[..435]);
        assert_eq!(decode_label(&short), Err(LabelError::BufferTooSmall));
    }

    #[test]
    fn decode_exact_440_byte_buffer_with_policy_succeeds() {
        let (buf, _, _) = encode_valid_ext_label("exact440");
        let decoded = decode_label(&buf).unwrap();
        assert_eq!(decoded.magic, POOL_LABEL_MAGIC);
        assert_eq!(
            decoded.redundancy_policy,
            PoolRedundancyPolicy::replicated(1)
        );
    }

    #[test]
    fn decode_439_byte_with_policy_flag_rejected() {
        let (full_buf, _, _) = encode_valid_ext_label("policyext439");
        let mut short = [0u8; 439];
        short.copy_from_slice(&full_buf[..439]);
        assert_eq!(decode_label(&short), Err(LabelError::BufferTooSmall));
    }

    #[test]
    fn decode_layout_flag_requires_full_sidecar() {
        let layout = [0xA5u8; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
        let sealed = seal_label_with_device_layout(make_label("layoutext"), Some(&layout)).unwrap();
        let mut full = [0u8; POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE];
        encode_label_with_device_layout(&sealed, Some(&layout), &mut full).unwrap();

        let mut short = [0u8; POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE - 1];
        let short_len = short.len();
        short.copy_from_slice(&full[..short_len]);
        assert_eq!(decode_label(&short), Err(LabelError::BufferTooSmall));
        assert_eq!(
            decode_device_layout_v1_bytes(&short),
            Err(LabelError::BufferTooSmall)
        );
    }

    #[test]
    fn decode_rejects_bad_redundancy_policy() {
        let (mut buf, cksum_off, _) = encode_valid_ext_label("badpolicy");
        buf[404] = 1;
        buf[405] = 2;
        buf[406] = 0;
        rechecksum_buf(&mut buf, cksum_off);
        assert_eq!(
            decode_label(&buf),
            Err(LabelError::BadRedundancyPolicy {
                kind: 1,
                first: 2,
                second: 0
            })
        );
    }

    #[test]
    fn decode_rejects_nonzero_redundancy_policy_reserved_byte() {
        let (mut buf, cksum_off, _) = encode_valid_ext_label("badpolicyreserved");
        buf[407] = 1;
        rechecksum_buf(&mut buf, cksum_off);
        assert_eq!(
            decode_label(&buf),
            Err(LabelError::BadRedundancyPolicy {
                kind: 0,
                first: 1,
                second: 0
            })
        );
    }

    // ── Zero-hash / committed-root rejection ────────────────────────

    #[test]
    fn zero_checksum_fails_verify_label_checksum() {
        let mut label = make_label("zerohash");
        label.checksum = [0u8; 32];
        assert!(
            !verify_label_checksum(&label),
            "label with zeroed checksum must not pass verification"
        );
    }

    #[test]
    fn zero_checksum_buffer_fails_decode_label() {
        let sealed = seal_label(make_label("zerohash2")).unwrap();
        let mut buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
        encode_label(&sealed, &mut buf).unwrap();
        buf[POOL_LABEL_V1_CHECKSUM_OFFSET..POOL_LABEL_V1_CHECKSUM_OFFSET + 32].fill(0);
        assert_eq!(
            decode_label(&buf),
            Err(LabelError::ChecksumMismatch),
            "decode_label must reject buffer with zeroed checksum"
        );
    }

    // ── Consolidated negative-path table test ───────────────────────

    struct CorruptionCase {
        name: &'static str,
        offset: usize,
        value: u8,
        rechecksum: bool,
        expected: LabelError,
    }

    #[test]
    fn decode_negative_path_table() {
        let cases = [
            CorruptionCase {
                name: "bad magic byte 0",
                offset: 0,
                value: b'X',
                rechecksum: true,
                expected: LabelError::BadMagic,
            },
            CorruptionCase {
                name: "bad magic byte 3",
                offset: 3,
                value: 0xFF,
                rechecksum: true,
                expected: LabelError::BadMagic,
            },
            CorruptionCase {
                name: "unsupported version 42",
                offset: 4,
                value: 42,
                rechecksum: true,
                expected: LabelError::UnsupportedVersion(42),
            },
            CorruptionCase {
                name: "name too long 300",
                offset: 40,
                value: 44,
                rechecksum: true,
                expected: LabelError::NameTooLong,
            },
            CorruptionCase {
                name: "bad pool state 0xFF",
                offset: 297,
                value: 0xFF,
                rechecksum: true,
                expected: LabelError::BadPoolState(0xFF),
            },
            CorruptionCase {
                name: "bad device class 0xFF",
                offset: 330,
                value: 0xFF,
                rechecksum: true,
                expected: LabelError::BadDeviceClass(0xFF),
            },
            CorruptionCase {
                name: "checksum mismatch",
                offset: 8,
                value: 0x77,
                rechecksum: false,
                expected: LabelError::ChecksumMismatch,
            },
        ];

        for case in &cases {
            let (mut buf, cksum_off, _) = encode_valid_ext_label("tabletest");
            if case.offset == 40 {
                // Write u16 LE at offset 40: LSB=case.value, MSB=1
                buf[40] = case.value;
                buf[41] = 1;
            } else {
                buf[case.offset] = case.value;
            }
            if case.rechecksum {
                rechecksum_buf(&mut buf, cksum_off);
            }
            let result = decode_label(&buf);
            assert_eq!(
                result,
                Err(case.expected),
                "case '{}': expected {:?}, got {:?}",
                case.name,
                case.expected,
                result
            );
        }
    }

    // ── Post-seal checksum consistency ──────────────────────────────

    #[test]
    fn sealed_label_has_nonzero_unique_checksum() {
        let a = seal_label(make_label("a")).unwrap();
        let b = seal_label(make_label("b")).unwrap();
        assert_ne!(a.checksum, [0u8; 32]);
        assert_ne!(b.checksum, [0u8; 32]);
        assert_ne!(a.checksum, b.checksum);
        assert!(verify_label_checksum(&a));
        assert!(verify_label_checksum(&b));
    }

    // ── cluster feature flag tests ────────────────────────────────────

    #[test]
    fn is_clustered_false_by_default() {
        let label = make_label("standalone");
        assert!(!label.is_clustered());
    }

    #[test]
    fn set_clustered_makes_is_clustered_true() {
        let mut label = make_label("clustered");
        assert!(!label.is_clustered());
        label.set_clustered();
        assert!(label.is_clustered());
    }

    #[test]
    fn clustered_label_roundtrip_encode_decode() {
        let mut label = make_label("clust");
        label.set_clustered();
        let sealed = seal_label(label).unwrap();
        assert!(sealed.is_clustered());

        let mut buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
        encode_label(&sealed, &mut buf).unwrap();
        let decoded = decode_label(&buf).unwrap();
        assert!(decoded.is_clustered());
        assert_eq!(decoded.pool_name_str(), "clust");
    }

    #[test]
    fn cluster_incompat_flag_preserved_after_seal() {
        let mut label = make_label("clust2");
        label.set_clustered();
        let sealed = seal_label(label).unwrap();
        assert!(sealed.features_incompat & features::CLUSTER_POOL_INCOMPAT != 0);
        assert!(verify_label_checksum(&sealed));
    }

    #[test]
    fn cluster_compat_flag_can_be_set() {
        let mut label = make_label("clustcompat");
        label.features_compat |= features::CLUSTER_POOL_COMPAT;
        let sealed = seal_label(label).unwrap();
        assert!(sealed.features_compat & features::CLUSTER_POOL_COMPAT != 0);
        assert!(verify_label_checksum(&sealed));
    }
}
