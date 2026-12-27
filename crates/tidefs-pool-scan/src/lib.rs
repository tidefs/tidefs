// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Pool device discovery and label scanning.
//!
//! This crate provides:
//! - Device enumeration and classification (via /sys/block)
//! - Pool label reading with BLAKE3-256 checksum verification
//! - Segment table enumeration from device system areas
//! - Committed-root discovery for crash-consistent recovery points
//! - Pool assembly from labelled devices
//! - Device removal planning with evacuation and redundancy checks
//!
//! Pool import/export behavior is summarized by
//! [`docs/POOL_IMPORT_EXPORT_DEVICE_TOPOLOGY_DESIGN.md`].

#![deny(unsafe_code)]

pub mod committed_root;
pub mod label;
pub mod label_writer;
#[cfg(target_os = "linux")]
mod named_pack_dm;
#[cfg(target_os = "linux")]
mod named_pack_graph;
#[cfg(target_os = "linux")]
pub use named_pack_graph::LinuxPackBacking;
pub mod rebuild;
pub mod result;
pub mod segment;

pub use committed_root::{CommittedRoot, CommittedRootLocator, RootLocatorError};
pub use label::{
    validate_pool_membership, LabelErrorKind, LabelReadOutcome, LabelReader, MembershipError,
    PoolScanConfig,
};
pub use label_writer::{LabelWriteError, PoolLabelWriter};
pub use rebuild::{RebuildAction, RebuildKind, RebuildPlan, RebuildScheduler};
#[cfg(any(feature = "distributed-repair", test))]
pub use result::CommittedMemberEvidence;
pub use result::{DeviceScanInfo, PoolScanResult, PoolScanner};
pub use segment::{
    SegmentDescriptor, SegmentScanError, SegmentState, SegmentTable, SegmentTableReader,
};

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use tidefs_types_pool_label_core::{
    decode_device_layout_v1_bytes, decode_label, decode_pool_lifecycle_v1,
    decode_topology_roster_v1, features, DeviceClass, DeviceLayoutV1Bytes,
    LabelError, PoolLabelV1, PoolLifecycleKindV1, PoolRedundancyPolicy, PoolState,
    DEVICE_HEALTH_ADMIN_OFFLINE, DEVICE_HEALTH_STATE_MASK, POOL_LABEL_LIFECYCLE_V1_CHECKSUM_SIZE,
    POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE, POOL_LABEL_MAGIC, POOL_LABEL_SIZE,
    POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE, POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE,
    POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE, POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET,
    POOL_LABEL_V1_EXT_WIRE_SIZE, POOL_LABEL_V1_MAX_MEMBERS, POOL_LABEL_V1_VERSION,
    POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE,
};

#[cfg(any(feature = "distributed-repair", test))]
pub mod device_removal;
#[cfg(any(feature = "distributed-repair", test))]
pub use device_removal::{
    build_object_placements, check_removal_redundancy, run_device_removal,
    verify_no_receipts_reference_node, DeviceObjectMap, DeviceRemovalError, DeviceRemovalExecutor,
    DeviceRemovalHooks, DeviceRemovalPhase, DeviceRemovalPlan, DeviceRemovalPlanner,
    DeviceRemovalRefusal, DeviceRemovalRefusalClass, DeviceRemovalResult, DeviceRemovalState,
    EvacuationEntry, EvacuationPlanOutcome, NoopDeviceRemovalHooks, ObjectPlacement,
    PostDrainVerificationError, VdevRemoveStats,
};

const COMPLETED_EVACUATIONS_EXTENSION_MAGIC: [u8; 8] = *b"TFSEVAC1";
const COMPLETED_EVACUATIONS_EXTENSION_VERSION: u32 = 1;
const COMPLETED_EVACUATIONS_EXTENSION_HEADER_SIZE: usize = 48;
const COMPLETED_EVACUATION_RECORD_SIZE: usize = 64;

fn decoded_label_wire_size(
    label: &PoolLabelV1,
    lifecycle_payload_len: Option<usize>,
) -> Result<usize, String> {
    if label.features_compat & features::TOPOLOGY_ROSTER_V1 != 0 {
        let roster_end = usize::try_from(label.device_count)
            .ok()
            .and_then(|count| count.checked_mul(POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE))
            .and_then(|size| size.checked_add(POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE))
            .and_then(|size| size.checked_add(POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE))
            .and_then(|size| POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET.checked_add(size))
            .filter(|end| *end <= POOL_LABEL_SIZE)
            .ok_or_else(|| "topology roster extent is outside the label envelope".to_string())?;
        if label.features_compat & features::POOL_LIFECYCLE_V1 == 0 {
            return Ok(roster_end);
        }
        let payload_len = lifecycle_payload_len
            .ok_or_else(|| "Pool lifecycle extent is missing from the label".to_string())?;
        return roster_end
            .checked_add(POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE)
            .and_then(|end| end.checked_add(payload_len))
            .and_then(|end| end.checked_add(POOL_LABEL_LIFECYCLE_V1_CHECKSUM_SIZE))
            .filter(|end| *end <= POOL_LABEL_SIZE)
            .ok_or_else(|| "Pool lifecycle extent is outside the label envelope".to_string());
    }
    if label.features_compat & features::DEVICE_LAYOUT_V1 != 0 {
        Ok(POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE)
    } else {
        Ok(POOL_LABEL_V1_EXT_WIRE_SIZE)
    }
}

pub(crate) fn encode_completed_evacuations_label_extension(
    completed_evacuations: &[CompletedEvacuation],
    label_area_bytes: usize,
) -> Result<Vec<u8>, String> {
    if label_area_bytes < POOL_LABEL_V1_EXT_WIRE_SIZE {
        return Err(format!(
            "label area {label_area_bytes} bytes is smaller than base label {POOL_LABEL_V1_EXT_WIRE_SIZE}"
        ));
    }
    let extension_len = label_area_bytes - POOL_LABEL_V1_EXT_WIRE_SIZE;
    let mut extension = vec![0u8; extension_len];
    if completed_evacuations.is_empty() {
        return Ok(extension);
    }

    let record_bytes = completed_evacuations
        .len()
        .checked_mul(COMPLETED_EVACUATION_RECORD_SIZE)
        .ok_or_else(|| "completed evacuation evidence size overflow".to_string())?;
    let needed = COMPLETED_EVACUATIONS_EXTENSION_HEADER_SIZE
        .checked_add(record_bytes)
        .ok_or_else(|| "completed evacuation evidence size overflow".to_string())?;
    if needed > extension_len {
        return Err(format!(
            "{} completed evacuation receipts require {needed} extension bytes, but label area has {extension_len}",
            completed_evacuations.len()
        ));
    }

    extension[0..8].copy_from_slice(&COMPLETED_EVACUATIONS_EXTENSION_MAGIC);
    extension[8..12].copy_from_slice(&COMPLETED_EVACUATIONS_EXTENSION_VERSION.to_le_bytes());
    extension[12..16].copy_from_slice(&(completed_evacuations.len() as u32).to_le_bytes());

    let mut offset = COMPLETED_EVACUATIONS_EXTENSION_HEADER_SIZE;
    for evacuation in completed_evacuations {
        extension[offset..offset + 16].copy_from_slice(&evacuation.target_device_guid);
        offset += 16;
        extension[offset..offset + 8]
            .copy_from_slice(&evacuation.topology_generation.to_le_bytes());
        offset += 8;
        extension[offset..offset + 32].copy_from_slice(&evacuation.receipt_digest);
        offset += 32;
        extension[offset..offset + 8].copy_from_slice(&evacuation.receipt_id.to_le_bytes());
        offset += 8;
    }

    let mut hasher = blake3::Hasher::new();
    hasher.update(&extension[0..16]);
    hasher.update(&extension[COMPLETED_EVACUATIONS_EXTENSION_HEADER_SIZE..needed]);
    extension[16..48].copy_from_slice(hasher.finalize().as_bytes());
    Ok(extension)
}

pub(crate) fn decode_completed_evacuations_label_extension(
    extension: &[u8],
) -> Result<Vec<CompletedEvacuation>, String> {
    if extension.len() < COMPLETED_EVACUATIONS_EXTENSION_HEADER_SIZE
        || extension[0..8] != COMPLETED_EVACUATIONS_EXTENSION_MAGIC
    {
        return Ok(Vec::new());
    }

    let version = u32::from_le_bytes(extension[8..12].try_into().unwrap());
    if version != COMPLETED_EVACUATIONS_EXTENSION_VERSION {
        return Err(format!(
            "unsupported completed evacuation extension version {version}"
        ));
    }

    let count = u32::from_le_bytes(extension[12..16].try_into().unwrap()) as usize;
    let record_bytes = count
        .checked_mul(COMPLETED_EVACUATION_RECORD_SIZE)
        .ok_or_else(|| "completed evacuation extension size overflow".to_string())?;
    let needed = COMPLETED_EVACUATIONS_EXTENSION_HEADER_SIZE
        .checked_add(record_bytes)
        .ok_or_else(|| "completed evacuation extension size overflow".to_string())?;
    if needed > extension.len() {
        return Err(format!(
            "completed evacuation extension is truncated: need {needed} bytes, have {}",
            extension.len()
        ));
    }

    let mut hasher = blake3::Hasher::new();
    hasher.update(&extension[0..16]);
    hasher.update(&extension[COMPLETED_EVACUATIONS_EXTENSION_HEADER_SIZE..needed]);
    let computed = hasher.finalize();
    if computed.as_bytes() != &extension[16..48] {
        return Err("completed evacuation extension checksum mismatch".to_string());
    }

    let mut evacuations = Vec::with_capacity(count);
    let mut offset = COMPLETED_EVACUATIONS_EXTENSION_HEADER_SIZE;
    for _ in 0..count {
        let target_device_guid = extension[offset..offset + 16].try_into().unwrap();
        offset += 16;
        let topology_generation =
            u64::from_le_bytes(extension[offset..offset + 8].try_into().unwrap());
        offset += 8;
        let receipt_digest = extension[offset..offset + 32].try_into().unwrap();
        offset += 32;
        let receipt_id = u64::from_le_bytes(extension[offset..offset + 8].try_into().unwrap());
        offset += 8;
        evacuations.push(CompletedEvacuation {
            target_device_guid,
            topology_generation,
            receipt_digest,
            receipt_id,
        });
    }

    Ok(evacuations)
}
// ---------------------------------------------------------------------------
// DeviceKind — runtime device classification (not the on-disk enum)
// ---------------------------------------------------------------------------

/// Runtime device kind, classified from sysfs properties.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeviceKind {
    /// Rotational hard disk.
    Hdd,
    /// Non-rotational solid-state (SATA/SAS SSD).
    Ssd,
    /// NVMe namespace device.
    Nvme,
    /// Device-mapper virtual device.
    DmDevice,
    /// MD (software RAID) device.
    MdDevice,
    /// Loopback device.
    Loop,
    /// RAM-backed block device (brd, zram).
    Ram,
    /// Partition on a parent block device.
    Partition,
    /// Unknown / unclassifiable device.
    Unknown,
}

impl DeviceKind {
    /// Returns `true` if this device kind is a real physical device
    /// (not loop/ram/partition).
    #[must_use]
    pub const fn is_physical(&self) -> bool {
        matches!(self, Self::Hdd | Self::Ssd | Self::Nvme)
    }

    /// Returns `true` if this device should be skipped during enumeration.
    #[must_use]
    pub const fn is_skip(&self) -> bool {
        matches!(self, Self::Loop | Self::Ram)
    }

    /// Map to the on-disk `DeviceClass` for label writing.
    /// Returns `None` for kinds that don't map to a storage class
    /// (loop, ram, unknown).
    #[must_use]
    pub const fn to_device_class(self) -> Option<DeviceClass> {
        match self {
            Self::Hdd => Some(DeviceClass::Hdd),
            Self::Ssd => Some(DeviceClass::Ssd),
            Self::Nvme => Some(DeviceClass::Nvme),
            _ => None,
        }
    }
}

impl std::fmt::Display for DeviceKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Hdd => f.write_str("HDD"),
            Self::Ssd => f.write_str("SSD"),
            Self::Nvme => f.write_str("NVME"),
            Self::DmDevice => f.write_str("DM"),
            Self::MdDevice => f.write_str("MD"),
            Self::Loop => f.write_str("LOOP"),
            Self::Ram => f.write_str("RAM"),
            Self::Partition => f.write_str("PART"),
            Self::Unknown => f.write_str("UNKNOWN"),
        }
    }
}

/// Source-backed discard/UNMAP capability observed during device scan.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiscardCapability {
    /// The backing source reports non-zero discard support.
    Supported,
    /// The backing source reports no discard support.
    Unsupported,
    /// Capability could not be determined from the available source.
    Unknown,
    /// Capability probing was refused by the backing source.
    Refused,
    /// Discard requests may be accepted but ignored by the backing stack.
    Ignored,
    /// Development/test backing has not been verified as a discard-capable device.
    Unverified,
}

impl DiscardCapability {
    /// Whether this state proves discard support.
    #[must_use]
    pub const fn is_supported(self) -> bool {
        matches!(self, Self::Supported)
    }

    /// Stable diagnostic spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Unsupported => "unsupported",
            Self::Unknown => "unknown",
            Self::Refused => "refused",
            Self::Ignored => "ignored",
            Self::Unverified => "unverified",
        }
    }
}

impl Default for DiscardCapability {
    fn default() -> Self {
        Self::Unknown
    }
}

impl std::fmt::Display for DiscardCapability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------
// DeviceHealth — persistent health state for a device in the pool
// ---------------------------------------------------------------------------

/// Per-device health state persisted in pool labels and reported during
/// assembly.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeviceHealth {
    /// Device is fully operational.
    Online,
    /// One or more child devices are missing or faulted; the device is
    /// still functional under the pool-wide redundancy policy.
    Degraded,
    /// Device cannot satisfy I/O under the pool-wide redundancy policy.
    Faulted,
    /// Device is administratively offline and does not participate in I/O.
    Offline,
}

impl DeviceHealth {
    /// Decode from the `device_health` u8 field in a pool label.
    #[must_use]
    pub const fn from_label_health(v: u8) -> Self {
        if v & DEVICE_HEALTH_ADMIN_OFFLINE != 0 {
            return Self::Offline;
        }
        match v & DEVICE_HEALTH_STATE_MASK {
            0 => Self::Online,
            1 => Self::Degraded,
            2 => Self::Faulted,
            _ => Self::Online,
        }
    }

    /// Encode to the `device_health` u8 field for a pool label.
    #[must_use]
    pub const fn to_label_health(self) -> u8 {
        match self {
            Self::Online => 0,
            Self::Degraded => 1,
            Self::Faulted => 2,
            Self::Offline => DEVICE_HEALTH_ADMIN_OFFLINE,
        }
    }

    /// Returns true if the device can service I/O.
    #[must_use]
    pub const fn is_operational(self) -> bool {
        matches!(self, Self::Online | Self::Degraded)
    }
}

impl std::fmt::Display for DeviceHealth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Online => f.write_str("ONLINE"),
            Self::Degraded => f.write_str("DEGRADED"),
            Self::Faulted => f.write_str("FAULTED"),
            Self::Offline => f.write_str("OFFLINE"),
        }
    }
}

// ---------------------------------------------------------------------------
// DeviceInfo — discovered device metadata
// ---------------------------------------------------------------------------

/// Information gathered about a device during enumeration.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Absolute path to the block device node (e.g. `/dev/sda`).
    pub device_path: PathBuf,
    /// Total device size in bytes.
    pub size_bytes: u64,
    /// Classified device kind.
    pub kind: DeviceKind,
    /// Kernel device name (e.g. `sda`, `nvme0n1`).
    pub kernel_name: String,
    /// Device model string (from sysfs), if available.
    pub model: Option<String>,
    /// Device serial number (from sysfs), if available.
    pub serial: Option<String>,
    /// WWN (World Wide Name), if available.
    pub wwn: Option<String>,
    /// Whether the device is rotational (1 = HDD, 0 = SSD/NVMe).
    pub rotational: Option<bool>,
    /// Partition number, if this is a partition (e.g. `sda1` → 1).
    pub partition_number: Option<u32>,
    /// Parent device kernel name, if this is a partition.
    pub parent_device: Option<String>,
    /// Byte-addressable backing accepted for pool membership, when known.
    pub device_backing: Option<PoolDeviceBacking>,
    /// Source-backed discard capability for this path.
    pub discard_capability: DiscardCapability,
}

impl DeviceInfo {
    /// Create a minimal `DeviceInfo` for a device at `path`.
    #[must_use]
    pub fn new(device_path: PathBuf) -> Self {
        Self {
            kernel_name: device_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string(),
            device_path,
            size_bytes: 0,
            kind: DeviceKind::Unknown,
            model: None,
            serial: None,
            wwn: None,
            rotational: None,
            partition_number: None,
            parent_device: None,
            device_backing: None,
            discard_capability: DiscardCapability::Unknown,
        }
    }
}

// ---------------------------------------------------------------------------
// DeviceScanEntry — a single device in the scan report
// ---------------------------------------------------------------------------

/// One device entry in a [`DeviceScanReport`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceScanEntry {
    /// Device path.
    pub device_path: PathBuf,
    /// Device size (bytes).
    pub size_bytes: u64,
    /// Classified device kind.
    pub kind: DeviceKind,
    /// Byte-addressable backing accepted for pool membership, when known.
    pub device_backing: Option<PoolDeviceBacking>,
    /// Source-backed discard capability for this path.
    pub discard_capability: DiscardCapability,
    /// Model string, if available.
    pub model: Option<String>,
    /// Serial string, if available.
    pub serial: Option<String>,
    /// Whether the device carries a valid TideFS pool label.
    pub has_tidefs_label: bool,
    /// The pool GUID from the label, if a label was found and parsed.
    pub pool_guid: Option<[u8; 16]>,
    /// The pool name from the label, if found.
    pub pool_name: Option<String>,
    /// Pool state from the label, if found.
    pub pool_state: Option<PoolState>,
    /// Device GUID from the label, if found.
    pub device_guid: Option<[u8; 16]>,
    /// Whether the label passed checksum validation.
    pub label_valid: bool,
    /// Human-readable label status message.
    pub label_status: String,
    /// 0-based device index from the label.
    pub device_index: Option<u32>,
    /// Total device count from the label.
    pub device_count: Option<u32>,
    /// Topology generation from the label.
    pub topology_generation: Option<u64>,
    /// Device class from the label.
    pub device_class: Option<DeviceClass>,
    /// Device capacity from the label.
    pub device_capacity_bytes: Option<u64>,
    /// Per-device health from the label extension.
    pub device_health: Option<DeviceHealth>,
    /// Accumulated read errors from the label.
    pub device_read_errors: Option<u64>,
    /// Accumulated write errors from the label.
    pub device_write_errors: Option<u64>,
    /// Accumulated checksum errors from the label.
    pub device_checksum_errors: Option<u64>,
    /// Pool-wide redundancy policy from the label.
    pub redundancy_policy: Option<PoolRedundancyPolicy>,
    /// Completed evacuation receipts persisted in the label area.
    #[serde(default)]
    pub completed_evacuations: Vec<CompletedEvacuation>,
}

// ---------------------------------------------------------------------------
// DeviceScanReport — the output of a full scan
// ---------------------------------------------------------------------------

/// Output of a device scan: all discovered devices and a summary.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceScanReport {
    /// All scanned devices, keyed by device path.
    pub devices: BTreeMap<PathBuf, DeviceScanEntry>,
    /// Total number of devices scanned.
    pub total_devices: usize,
    /// Number of devices with a valid TideFS label.
    pub labeled_devices: usize,
    /// Number of physical (non-virtual) devices.
    pub physical_devices: usize,
    /// Summary of errors encountered during the scan.
    pub errors: Vec<String>,
}

impl DeviceScanReport {
    /// Create an empty report.
    #[must_use]
    pub fn new() -> Self {
        Self {
            devices: BTreeMap::new(),
            total_devices: 0,
            labeled_devices: 0,
            physical_devices: 0,
            errors: Vec::new(),
        }
    }

    /// Print a human-readable summary to stdout.
    pub fn print_summary(&self) {
        println!("=== TideFS Pool Scan Report ===");
        println!("Total devices scanned: {}", self.total_devices);
        println!("Physical devices:       {}", self.physical_devices);
        println!("Labeled devices:        {}", self.labeled_devices);
        println!();

        if !self.errors.is_empty() {
            println!("Errors:");
            for err in &self.errors {
                println!("  - {err}");
            }
            println!();
        }

        for entry in self.devices.values() {
            println!(
                "  {:<20} {:>10}  {:<8}  discard={:<11}  {}",
                entry.device_path.display(),
                format_size(entry.size_bytes),
                entry.kind,
                entry.discard_capability,
                entry.label_status,
            );
        }
    }
}

impl Default for DeviceScanReport {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// DeviceEnumerator — scan /sys/block for block devices
// ---------------------------------------------------------------------------

/// Enumerates block devices via `/sys/block`.
///
/// Reads each device's size, sysfs properties, and filters out virtual
/// devices (loop, ram, zram) unless `include_virtual` is set.
pub struct DeviceEnumerator {
    include_virtual: bool,
    include_partitions: bool,
}

impl DeviceEnumerator {
    /// Create a new enumerator.
    /// By default, loop/ram/zram and partitions are excluded.
    #[must_use]
    pub fn new() -> Self {
        Self {
            include_virtual: false,
            include_partitions: false,
        }
    }

    /// Include loop, ram, zram devices in the scan.
    #[must_use]
    pub fn include_virtual(mut self, yes: bool) -> Self {
        self.include_virtual = yes;
        self
    }

    /// Include partition devices in the scan.
    #[must_use]
    pub fn include_partitions(mut self, yes: bool) -> Self {
        self.include_partitions = yes;
        self
    }

    /// Enumerate all block devices and return a `Vec<DeviceInfo>`.
    pub fn enumerate(&self) -> Result<Vec<DeviceInfo>, std::io::Error> {
        let mut devices = Vec::new();
        let sys_block = Path::new("/sys/block");

        if !sys_block.is_dir() {
            return Ok(devices); // no /sys/block — return empty
        }

        for entry in fs::read_dir(sys_block)? {
            let entry = entry?;
            let kernel_name = entry.file_name().to_string_lossy().to_string();
            let device_path = PathBuf::from("/dev").join(&kernel_name);

            // Check if the device node actually exists.
            if !device_path.exists() {
                continue;
            }

            let mut info = DeviceInfo::new(device_path);
            info.kernel_name = kernel_name.clone();

            // Read device size from /sys/block/<dev>/size (512-byte sectors).
            let size_path = entry.path().join("size");
            if let Ok(size_str) = fs::read_to_string(&size_path) {
                if let Ok(sectors) = size_str.trim().parse::<u64>() {
                    info.size_bytes = sectors.saturating_mul(512);
                }
            }

            // Classify the device kind.
            let kind = DeviceClassifier::classify(&entry.path(), &kernel_name);
            info.kind = kind;

            // Skip virtual devices unless requested.
            if !self.include_virtual && kind.is_skip() {
                continue;
            }

            // Detect partitions.
            let is_partition = DeviceClassifier::is_partition(&kernel_name);
            if is_partition {
                if !self.include_partitions {
                    continue;
                }
                info.partition_number = DeviceClassifier::partition_number(&kernel_name);
                info.parent_device = DeviceClassifier::parent_device(&kernel_name);
            }

            // Gather sysfs properties.
            info.rotational = read_sysfs_u8(&entry.path(), "queue/rotational").map(|v| v == 1);
            info.model = read_sysfs_string(&entry.path(), "device/model");
            info.serial = read_sysfs_string(&entry.path(), "device/serial");
            info.wwn = read_sysfs_string(&entry.path(), "device/wwid");
            info.device_backing = Some(PoolDeviceBacking::BlockDevice);
            info.discard_capability = probe_block_discard_capability(&entry.path());

            devices.push(info);
        }

        Ok(devices)
    }
}

impl Default for DeviceEnumerator {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// DeviceClassifier — classify block device from sysfs properties
// ---------------------------------------------------------------------------

/// Classifies block devices based on kernel name patterns and sysfs
/// properties.
pub struct DeviceClassifier;

impl DeviceClassifier {
    /// Classify a device given its sysfs directory and kernel name.
    #[must_use]
    pub fn classify(sysfs_dir: &Path, kernel_name: &str) -> DeviceKind {
        // Check for NVMe first (nvmeXnY pattern).
        if kernel_name.starts_with("nvme") && !kernel_name.contains('p') {
            return DeviceKind::Nvme;
        }

        // Check for partitions (contains 'p' for NVMe, or ends with digit for others).
        if Self::is_partition(kernel_name) {
            return DeviceKind::Partition;
        }

        // loop devices.
        if kernel_name.starts_with("loop") {
            return DeviceKind::Loop;
        }

        // RAM devices: ram, zram.
        if kernel_name.starts_with("ram") || kernel_name.starts_with("zram") {
            return DeviceKind::Ram;
        }

        // Device-mapper: dm-*.
        if kernel_name.starts_with("dm-") {
            return DeviceKind::DmDevice;
        }

        // MD devices: md*.
        if kernel_name.starts_with("md") {
            return DeviceKind::MdDevice;
        }

        // For sd*/hd*/vd*/xvd* devices, check rotational flag.
        let rotational_path = sysfs_dir.join("queue/rotational");
        if let Ok(contents) = fs::read_to_string(&rotational_path) {
            match contents.trim() {
                "1" => return DeviceKind::Hdd,
                "0" => return DeviceKind::Ssd,
                _ => {}
            }
        }

        DeviceKind::Unknown
    }

    /// Check if `kernel_name` is a partition.
    #[must_use]
    pub fn is_partition(kernel_name: &str) -> bool {
        // NVMe partitions: nvme0n1p1, nvme1n2p3
        if kernel_name.starts_with("nvme") {
            if let Some(idx) = kernel_name.find('p') {
                let after_p = &kernel_name[idx + 1..];
                if after_p.chars().all(|c| c.is_ascii_digit()) {
                    return true;
                }
            }
        }
        // sd*/hd*/vd*/xvd* partitions: sda1, hdb2, vdc3
        let last_char = kernel_name.chars().last();
        if let Some(c) = last_char {
            if c.is_ascii_digit()
                && (kernel_name.starts_with("sd")
                    || kernel_name.starts_with("hd")
                    || kernel_name.starts_with("vd")
                    || kernel_name.starts_with("xvd"))
            {
                return true;
            }
        }
        false
    }

    /// Extract the partition number from a partition kernel name.
    #[must_use]
    pub fn partition_number(kernel_name: &str) -> Option<u32> {
        // NVMe partition: nvme0n1p1 → 1
        if let Some(idx) = kernel_name.rfind('p') {
            let after_p = &kernel_name[idx + 1..];
            if after_p.chars().all(|c| c.is_ascii_digit()) {
                return after_p.parse().ok();
            }
        }
        // sd* partition: sda1 → 1
        let digits: String = kernel_name
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            None
        } else {
            digits.parse().ok()
        }
    }

    /// Extract the parent device kernel name from a partition kernel name.
    #[must_use]
    pub fn parent_device(kernel_name: &str) -> Option<String> {
        // NVMe partition: nvme0n1p1 → nvme0n1
        if let Some(idx) = kernel_name.rfind('p') {
            let after_p = &kernel_name[idx + 1..];
            if after_p.chars().all(|c| c.is_ascii_digit()) {
                return Some(kernel_name[..idx].to_string());
            }
        }
        // sd* partition: sda1 → sda
        let non_digit_end = kernel_name
            .chars()
            .position(|c| c.is_ascii_digit())
            .unwrap_or(kernel_name.len());
        if non_digit_end > 0 && non_digit_end < kernel_name.len() {
            Some(kernel_name[..non_digit_end].to_string())
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// PoolLabelReader — read and validate a pool label from a device
// ---------------------------------------------------------------------------

/// Reads the TideFS pool label from a block device.
///
/// Tries label copy 0 (first 256 KiB) then label copy 1 (last 256 KiB).
pub struct PoolLabelReader;

struct ScannedMemberLabels {
    verified: Vec<ScannedLabelCopy>,
    first_invalid_label: Option<(u64, String)>,
}

#[derive(Clone, Debug)]
struct ScannedLabelCopy {
    label_offset: u64,
    label: PoolLabelV1,
    device_layout: Option<DeviceLayoutV1Bytes>,
    topology_roster: Option<Vec<[u8; 16]>>,
    lifecycle: Option<ScannedLifecycleRecord>,
    completed_evacuations: Vec<CompletedEvacuation>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ScannedLifecycleRecord {
    sequence: u64,
    kind: PoolLifecycleKindV1,
    payload: Vec<u8>,
}

impl ScannedLabelCopy {
    fn has_self_consistent_roster(&self) -> bool {
        let Some(roster) = self.topology_roster.as_ref() else {
            return false;
        };
        roster.len() == self.label.device_count as usize
            && roster.get(self.label.device_index as usize) == Some(&self.label.device_guid)
            && roster
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == roster.len()
    }

    fn same_topology_authority(&self, other: &Self) -> bool {
        self.label.pool_guid == other.label.pool_guid
            && self.label.topology_generation == other.label.topology_generation
            && self.label.device_count == other.label.device_count
            && self.label.pool_name_len == other.label.pool_name_len
            && self.label.pool_name == other.label.pool_name
            && self.label.redundancy_policy == other.label.redundancy_policy
            && self.topology_roster == other.topology_roster
            && self.lifecycle == other.lifecycle
    }

    fn same_topology(&self, other: &Self) -> bool {
        self.same_topology_authority(other) && self.label.pool_state == other.label.pool_state
    }

    fn lifecycle_sequence(&self) -> u64 {
        self.lifecycle.as_ref().map_or(0, |record| record.sequence)
    }
}

// A terminal copy for the same selected member and authority fences even
// without a complete successor family. In particular a freshly created,
// never-mounted Pool does not have the topology-roster extension yet.
fn prefer_matching_tombstone<'a>(
    selected: &'a ScannedLabelCopy,
    copies: &'a [ScannedLabelCopy],
) -> &'a ScannedLabelCopy {
    copies
        .iter()
        .find(|copy| {
            copy.label.pool_state == PoolState::Destroyed
                && copy.same_topology_authority(selected)
                && copy.label.device_guid == selected.label.device_guid
                && copy.label.device_index == selected.label.device_index
                && copy.label.device_class == selected.label.device_class
                && copy.label.device_capacity_bytes == selected.label.device_capacity_bytes
                && copy.label.features_incompat == selected.label.features_incompat
                && copy.label.features_compat == selected.label.features_compat
                && copy.label.features_ro_compat == selected.label.features_ro_compat
        })
        .unwrap_or(selected)
}

fn pool_state_transition_rank(state: PoolState) -> u8 {
    match state {
        PoolState::Destroyed => 2,
        PoolState::Active => 1,
        PoolState::Exported => 0,
    }
}

impl PoolLabelReader {
    /// Read and parse a pool label from `device_path`.
    ///
    /// Returns `Ok(Some(label))` if a valid label is found, `Ok(None)` if
    /// no TideFS label is present, and `Err` for I/O errors.
    pub fn read_label(device_path: &Path) -> Result<Option<PoolLabelV1>, ScanError> {
        Ok(Self::read_label_with_completed_evacuations(device_path)?
            .map(|(label, _completed_evacuations)| label))
    }

    /// Read and parse a pool label plus completed evacuation evidence.
    pub fn read_label_with_completed_evacuations(
        device_path: &Path,
    ) -> Result<Option<(PoolLabelV1, Vec<CompletedEvacuation>)>, ScanError> {
        Ok(Self::read_label_copies(device_path)?
            .verified
            .into_iter()
            .next()
            .map(|copy| (copy.label, copy.completed_evacuations)))
    }

    fn read_label_copies(device_path: &Path) -> Result<ScannedMemberLabels, ScanError> {
        let (mut file, _, _) = open_member_read_only(device_path).map_err(|e| ScanError::Io {
            path: device_path.to_path_buf(),
            msg: format!("open: {e}"),
        })?;

        Self::read_open_label_copies(&mut file, device_path)
    }

    /// Check for a terminal copy matching the selected label on an already
    /// opened member. Import rechecks this after acquiring Pool custody.
    pub fn matching_open_tombstone(
        file: &mut std::fs::File,
        device_path: &Path,
        selected_offset: u64,
    ) -> Result<bool, ScanError> {
        let copies = Self::read_open_label_copies(file, device_path)?.verified;
        Ok(copies
            .iter()
            .find(|copy| copy.label_offset == selected_offset)
            .is_some_and(|selected| {
                prefer_matching_tombstone(selected, &copies).label.pool_state == PoolState::Destroyed
            }))
    }

    fn read_open_label_copies(
        file: &mut std::fs::File,
        device_path: &Path,
    ) -> Result<ScannedMemberLabels, ScanError> {
        let size = file.seek(SeekFrom::End(0)).map_err(|e| ScanError::Io {
            path: device_path.to_path_buf(),
            msg: format!("seek: {e}"),
        })?;

        let mut labels = ScannedMemberLabels {
            verified: Vec::with_capacity(2),
            first_invalid_label: None,
        };
        // Without a complete magic word, a short image has no recognizable
        // label. If the signature survives, preserve evidence of truncation.
        if size < POOL_LABEL_MAGIC.len() as u64 {
            return Ok(labels);
        }

        let label_area = tidefs_types_pool_label_core::POOL_LABEL_SIZE as u64;
        let backup = size.checked_sub(label_area).filter(|&offset| offset != 0);
        for offset in std::iter::once(0).chain(backup) {
            match Self::try_read_at(file, device_path, offset, size - offset) {
                Ok(Some(copy)) => {
                    // The decoded length is in bounds. Do not let the label's
                    // display accessor turn malformed bytes into an identity.
                    let name = &copy.label.pool_name[..copy.label.pool_name_len as usize];
                    if std::str::from_utf8(name).is_err() {
                        labels.first_invalid_label.get_or_insert_with(|| {
                            (offset, "Pool name is not valid UTF-8".into())
                        });
                    } else {
                        labels.verified.push(copy);
                    }
                }
                Ok(None) => (),
                Err(ScanError::Label(
                    error @ (LabelError::ChecksumMismatch
                    | LabelError::BufferTooSmall
                    | LabelError::NameTooLong
                    | LabelError::BadPoolState(_)
                    | LabelError::BadDeviceClass(_)
                    | LabelError::BadRedundancyPolicy { .. }),
                )) => {
                    labels.first_invalid_label.get_or_insert_with(|| (offset, error.to_string()));
                }
                Err(error) => return Err(error),
            }
        }

        Ok(labels)
    }

    /// Try to read a label from a specific byte offset on an already-open file.
    fn try_read_at(
        file: &mut std::fs::File,
        device_path: &Path,
        offset: u64,
        available: u64,
    ) -> Result<Option<ScannedLabelCopy>, ScanError> {
        let label_io = |operation, error| ScanError::Io {
            path: device_path.to_path_buf(),
            msg: format!("{operation} at label offset {offset}: {error}"),
        };
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| label_io("seek", e))?;

        // Read base label bytes (up to POOL_LABEL_V1_EXT_WIRE_SIZE).
        // If the DEVICE_LAYOUT_V1 compat bit is set, read the
        // additional sidecar bytes so decode_label receives a
        // complete buffer.
        let mut prefix = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
        let prefix_len = available.min(prefix.len() as u64) as usize;
        file.read_exact(&mut prefix[..prefix_len])
            .map_err(|e| label_io("read label prefix", e))?;

        // Quick magic check before full decode.
        let magic: [u8; 4] = prefix[0..4].try_into().unwrap();
        if magic != POOL_LABEL_MAGIC {
            return Ok(None);
        }
        if prefix_len < 8 {
            return Err(ScanError::Label(LabelError::BufferTooSmall));
        }
        // An unknown format can carry newer authority. Do not ignore it or
        // interpret its feature fields using the V1 layout.
        let version = u32::from_le_bytes(prefix[4..8].try_into().unwrap());
        if version != POOL_LABEL_V1_VERSION {
            return Err(ScanError::UnsupportedLabelVersion {
                path: device_path.to_path_buf(),
                offset,
                version,
            });
        }
        if prefix_len < prefix.len() {
            return Err(ScanError::Label(LabelError::BufferTooSmall));
        }

        let features_compat = u64::from_le_bytes(prefix[371..379].try_into().unwrap());
        let has_device_layout = features_compat & features::DEVICE_LAYOUT_V1 != 0;
        let has_topology_roster = features_compat & features::TOPOLOGY_ROSTER_V1 != 0;
        let wire_size = if has_topology_roster {
            POOL_LABEL_SIZE
        } else if has_device_layout {
            POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE
        } else {
            POOL_LABEL_V1_EXT_WIRE_SIZE
        };
        let mut full = prefix.to_vec();
        full.resize(wire_size, 0);
        if wire_size > POOL_LABEL_V1_EXT_WIRE_SIZE {
            file.read_exact(&mut full[POOL_LABEL_V1_EXT_WIRE_SIZE..])
                .map_err(|e| label_io("read label extension", e))?;
        }
        let invalid_extension = |error| ScanError::InvalidLabelExtension {
            path: device_path.to_path_buf(),
            offset,
            error,
        };
        let evacuation_evidence = |msg| ScanError::CompletedEvacuationEvidence {
            path: device_path.to_path_buf(),
            offset,
            msg,
        };
        match decode_label(&full) {
            Ok(label) => {
                let topology_roster = decode_topology_roster_v1(&full)
                    .map_err(invalid_extension)?
                    .map(|roster| {
                        (0..roster.len())
                            .map(|index| {
                                roster
                                    .member_guid(index)
                                    .ok_or_else(|| invalid_extension(LabelError::BadTopologyRoster))
                            })
                            .collect::<Result<Vec<_>, _>>()
                    })
                    .transpose()?;
                let lifecycle = decode_pool_lifecycle_v1(&full)
                    .map_err(invalid_extension)?
                    .map(|record| ScannedLifecycleRecord {
                        sequence: record.sequence(),
                        kind: record.kind(),
                        payload: record.payload().to_vec(),
                    });
                let extension_offset = decoded_label_wire_size(
                    &label,
                    lifecycle.as_ref().map(|record| record.payload.len()),
                )
                .map_err(evacuation_evidence)?;
                let mut extension = full[extension_offset..].to_vec();
                if full.len() < POOL_LABEL_SIZE {
                    let extension_len = POOL_LABEL_SIZE.saturating_sub(full.len());
                    file.take(extension_len as u64)
                        .read_to_end(&mut extension)
                        .map_err(|e| label_io("read completed evacuation extension", e))?;
                }
                let completed_evacuations = decode_completed_evacuations_label_extension(&extension)
                    .map_err(evacuation_evidence)?;
                Ok(Some(ScannedLabelCopy {
                    label_offset: offset,
                    label,
                    device_layout: decode_device_layout_v1_bytes(&full).map_err(invalid_extension)?,
                    topology_roster,
                    lifecycle,
                    completed_evacuations,
                }))
            }
            // A valid base label with unusable extension evidence is not an
            // absent copy. The other label cannot resolve that authority.
            Err(
                error @ (LabelError::BadTopologyRoster
                | LabelError::TopologyRosterChecksumMismatch
                | LabelError::DuplicateTopologyRosterGuid
                | LabelError::UnsupportedTopologyRosterVersion(_)
                | LabelError::BadPoolLifecycle
                | LabelError::UnsupportedPoolLifecycleVersion(_)
                | LabelError::PoolLifecycleChecksumMismatch),
            ) => Err(invalid_extension(error)),
            Err(
                error @ (LabelError::ChecksumMismatch
                | LabelError::NameTooLong
                | LabelError::BadPoolState(_)
                | LabelError::BadDeviceClass(_)
                | LabelError::BadRedundancyPolicy { .. }),
            ) => Err(ScanError::Label(error)),
            Err(_) => Ok(None),
        }
    }

    fn empty_scan_entry(info: &DeviceInfo) -> DeviceScanEntry {
        DeviceScanEntry {
            device_path: info.device_path.clone(),
            size_bytes: info.size_bytes,
            kind: info.kind,
            device_backing: info.device_backing,
            discard_capability: info.discard_capability,
            model: info.model.clone(),
            serial: info.serial.clone(),
            has_tidefs_label: false,
            pool_guid: None,
            pool_name: None,
            pool_state: None,
            device_guid: None,
            label_valid: false,
            label_status: String::new(),
            device_index: None,
            device_count: None,
            topology_generation: None,
            device_class: None,
            device_capacity_bytes: None,
            device_health: None,
            device_read_errors: None,
            device_write_errors: None,
            device_checksum_errors: None,
            redundancy_policy: None,
            completed_evacuations: vec![],
        }
    }

    fn scan_device_with_copy(
        info: &DeviceInfo,
        copy: Option<ScannedLabelCopy>,
        first_invalid_label: Option<(u64, String)>,
    ) -> DeviceScanEntry {
        let mut entry = Self::empty_scan_entry(info);
        let Some(copy) = copy else {
            entry.label_status = first_invalid_label.map_or_else(
                || "no label".into(),
                |(offset, error)| format!("invalid TideFS label at offset {offset}: {error}"),
            );
            return entry;
        };
        let label = copy.label;
        entry.has_tidefs_label = true;
        entry.label_valid = true;
        entry.pool_guid = Some(label.pool_guid);
        entry.pool_name = Some(label.pool_name_str().to_string());
        entry.pool_state = Some(label.pool_state);
        entry.device_guid = Some(label.device_guid);
        entry.device_index = Some(label.device_index);
        entry.device_count = Some(label.device_count);
        entry.topology_generation = Some(label.topology_generation);
        entry.device_class = Some(label.device_class);
        entry.device_capacity_bytes = Some(label.device_capacity_bytes);
        entry.device_health = Some(DeviceHealth::from_label_health(label.device_health));
        entry.device_read_errors = Some(label.device_read_errors);
        entry.device_write_errors = Some(label.device_write_errors);
        entry.device_checksum_errors = Some(label.device_checksum_errors);
        entry.redundancy_policy = Some(label.redundancy_policy);
        entry.completed_evacuations = copy.completed_evacuations;
        entry.label_status = format!("pool={} state={}", label.pool_name_str(), label.pool_state);
        entry
    }

    /// Scan a `DeviceInfo` and produce a `DeviceScanEntry` with label status.
    pub fn scan_device(info: &DeviceInfo) -> DeviceScanEntry {
        match Self::read_label_copies(&info.device_path) {
            Ok(labels) => Self::scan_device_with_copy(
                info,
                labels.verified.into_iter().next(),
                labels.first_invalid_label,
            ),
            Err(ref e) => {
                let mut entry = Self::empty_scan_entry(info);
                entry.label_status = format!("error: {e}");
                entry
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Scan — run a full scan and produce a report
// ---------------------------------------------------------------------------

/// Scan a list of specific device paths (or all devices if empty) and
/// produce a [`DeviceScanReport`].
pub fn scan_devices(
    device_paths: &[PathBuf],
    include_virtual: bool,
) -> Result<DeviceScanReport, ScanError> {
    let mut report = DeviceScanReport::new();

    let devices = if device_paths.is_empty() {
        // Enumerate all block devices.
        DeviceEnumerator::new()
            .include_virtual(include_virtual)
            .enumerate()
            .map_err(|e| ScanError::Io {
                path: PathBuf::from("/sys/block"),
                msg: e.to_string(),
            })?
    } else {
        // Use the provided device paths.
        device_paths
            .iter()
            .map(|p| {
                let mut info = DeviceInfo::new(p.clone());
                // Read size from the device file.
                if let Ok(meta) = std::fs::metadata(p) {
                    if meta.file_type().is_block_device() {
                        info.device_backing = Some(PoolDeviceBacking::BlockDevice);
                        // For block devices, we need to read size via ioctl or sysfs.
                        // Fall back to /sys/block/<name>/size.
                        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                            let size_path = Path::new("/sys/block").join(name).join("size");
                            if let Ok(s) = fs::read_to_string(&size_path) {
                                if let Ok(sec) = s.trim().parse::<u64>() {
                                    info.size_bytes = sec.saturating_mul(512);
                                }
                            }
                            info.kind = DeviceClassifier::classify(
                                &Path::new("/sys/block").join(name),
                                name,
                            );
                        }
                    } else {
                        info.size_bytes = meta.len();
                    }
                }
                if let Ok(backing) = classify_pool_device_backing(p) {
                    info.device_backing = Some(backing);
                    info.discard_capability = discard_capability_for_backing(p, backing);
                }
                info
            })
            .collect()
    };

    report.total_devices = devices.len();

    for info in &devices {
        if info.kind.is_physical() {
            report.physical_devices += 1;
        }

        let entry = PoolLabelReader::scan_device(info);

        // If we got a label read error, record it but don't fail the scan.
        if entry.label_status.starts_with("error:") {
            report.errors.push(format!(
                "{}: {}",
                entry.device_path.display(),
                entry.label_status
            ));
        }

        if entry.has_tidefs_label && entry.label_valid {
            report.labeled_devices += 1;
        }

        report.devices.insert(entry.device_path.clone(), entry);
    }

    Ok(report)
}

/// Scan a list of device paths for TideFS pool labels.
///
/// This is a focused label-scanning entry point that does not enumerate
/// `/sys/block`.  For each device path, it reads and validates the pool
/// label and returns a `DeviceScanEntry`.  Devices without a label are
/// included with `has_tidefs_label = false`.
pub fn scan_labels(device_paths: &[PathBuf]) -> Result<Vec<DeviceScanEntry>, ScanError> {
    Ok(scan_labels_with_offsets(device_paths)?.entries)
}

/// The discovery entries and exact redundant copy offsets from one selection.
pub struct SelectedLabels {
    /// One entry per supplied path, including paths not in the selected roster.
    pub entries: Vec<DeviceScanEntry>,
    /// Only paths whose selected label contributed to the entries.
    pub offsets: BTreeMap<PathBuf, u64>,
    /// Union of the feature words from exactly those selected copies.
    pub features: SelectedLabelFeatures,
    /// Oldest and newest commit groups, or `None` when no copy was selected.
    pub commit_group_bounds: Option<(u64, u64)>,
    conflicting_features: Option<[SelectedLabelFeatures; 2]>,
    conflicting_lifecycle: Option<[PathBuf; 2]>,
    device_layouts: Vec<SelectedDeviceLayout>,
}

/// Layout evidence from one exact selected member label copy.
pub struct SelectedDeviceLayout {
    /// Member path.
    pub path: PathBuf,
    /// Capacity declared by the label.
    pub capacity: u64,
    /// Start of the label's committed-root extent.
    pub root_offset: u64,
    /// Length of the label's committed-root extent.
    pub root_size: u64,
    /// Encoded layout from the same label copy.
    pub bytes: DeviceLayoutV1Bytes,
}

impl SelectedLabels {
    /// Two differing feature tuples: selected members or redundant copies of
    /// one selected member that disagree on persistent incompatibility.
    pub fn conflicting_features(&self) -> Option<[SelectedLabelFeatures; 2]> {
        self.conflicting_features
    }

    /// Two paths whose selected labels carry different lifecycle records, if any.
    pub fn conflicting_lifecycle(&self) -> Option<&[PathBuf; 2]> {
        self.conflicting_lifecycle.as_ref()
    }

    /// Layout evidence for each selected copy carrying the extension.
    pub fn device_layouts(&self) -> &[SelectedDeviceLayout] {
        &self.device_layouts
    }
}

/// Feature words used by the selected labels. The scanner reports them
/// without applying an importer's compatibility policy.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct SelectedLabelFeatures {
    /// Incompatible feature word.
    pub incompat: u64,
    /// Read-only compatible feature word.
    pub ro_compat: u64,
    /// Compatible feature word.
    pub compat: u64,
}

impl From<&PoolLabelV1> for SelectedLabelFeatures {
    fn from(label: &PoolLabelV1) -> Self {
        Self {
            incompat: label.features_incompat,
            ro_compat: label.features_ro_compat,
            compat: label.features_compat,
        }
    }
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
enum ScanBackingIdentity {
    RegularFile { filesystem: u64, inode: u64 },
    BlockDevice(u64),
}

/// Read the redundant copies once and derive both views from the same
/// topology and lifecycle selection. Callers must still validate opened
/// members before writing; this path scan does not grant custody.
pub fn scan_labels_with_offsets(device_paths: &[PathBuf]) -> Result<SelectedLabels, ScanError> {
    select_scanned_labels(read_member_labels(device_paths, |_, _| {}, Err)?)
}

/// Inventory explicit paths in argument order, selecting each Pool separately.
/// This reads labels only and does not establish a roster for import.
pub fn scan_inventory_labels(device_paths: &[PathBuf]) -> Result<Vec<DeviceScanEntry>, ScanError> {
    let grouped = group_member_labels(read_member_labels(device_paths, |_, _| {}, Err)?)?;
    let mut entries = BTreeMap::new();
    for members in grouped.pools.into_values().chain(std::iter::once(grouped.unassigned)) {
        for entry in select_scanned_labels(members)?.entries {
            entries.insert(entry.device_path.clone(), entry);
        }
    }
    device_paths
        .iter()
        .map(|path| {
            entries.remove(path).ok_or_else(|| ScanError::LabelEvidence {
                path: path.clone(),
                msg: "no unique inventory entry for the supplied path".into(),
            })
        })
        .collect()
}

/// Per-Pool label selection outcomes after validating the whole input set.
pub type DiagnosticPoolSelections = BTreeMap<[u8; 16], Result<DiagnosticPoolSelection, ScanError>>;

/// Selected labels and the exact read-only members they were read from.
pub struct DiagnosticPoolSelection {
    labels: SelectedLabels,
    members: Vec<(PathBuf, fs::File, PoolLabelV1)>,
}

impl DiagnosticPoolSelection {
    /// Label facts from the selected roster; excluded inputs are not entries.
    pub fn labels(&self) -> &SelectedLabels {
        &self.labels
    }

    /// Locate segment-format root evidence on the retained selected members.
    /// This does not open a Store or grant import custody.
    pub fn segment_root(&mut self) -> Result<Option<CommittedRoot>, RootLocatorError> {
        #[cfg(target_os = "linux")]
        let mut ranges = (self.members.len() > 1).then(|| Vec::with_capacity(self.members.len()));
        for (path, file, label) in &mut self.members {
            let geometry_error = |error| RootLocatorError::Io {
                device_path: path.clone(),
                msg: format!("cannot verify diagnostic member geometry: {error}"),
            };
            let capacity = file.seek(SeekFrom::End(0)).map_err(geometry_error)?;
            if capacity < label.device_capacity_bytes {
                return Err(RootLocatorError::ShortMember);
            }
            #[cfg(target_os = "linux")]
            if let Some(ranges) = &mut ranges {
                // Device numbers alone do not distinguish overlapping loop windows.
                let range = linux_member_range(file, capacity).map_err(geometry_error)?;
                ranges.push(range);
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(mut ranges) = ranges {
            ranges.sort_unstable();
            if ranges.windows(2).any(|pair| pair[0].0 == pair[1].0 && pair[1].1 < pair[0].2) {
                return Err(RootLocatorError::OverlappingMemberRanges);
            }
        }
        let mut latest = committed_root::LatestRoot::default();
        for (path, file, label) in &mut self.members {
            // A damaged member does not suppress independently checked evidence.
            if let Ok(roots) = CommittedRootLocator::read_from_system_area(path, file, label) {
                for root in roots {
                    latest.observe(root);
                }
            }
            let Ok(table) = SegmentTableReader::read_from_open_member(path, file, label) else {
                continue;
            };
            if let Ok(roots) = CommittedRootLocator::read_open_footers(path, file, &table) {
                for root in roots {
                    latest.observe(root);
                }
            }
        }
        latest.finish()
    }
}

/// Diagnostic selections and counts of inputs that did not supply a label.
pub struct DiagnosticLabelScan {
    /// Outcomes keyed by the verified Pool UUID.
    pub pools: DiagnosticPoolSelections,
    /// Readable device inputs that could not be assigned to any Pool.
    pub devices_without_valid_labels: usize,
    /// Device inputs that could not be opened or read for label discovery.
    pub unreadable_devices: usize,
}

/// Select evidence independently for each Pool in explicit diagnostic inputs.
/// Check backing identity across the whole input, and refuse a member whose
/// verified copies disagree on Pool identity rather than assigning it twice.
/// Unreadable and blank inputs do not belong to any Pool. This grants no custody.
pub fn scan_diagnostic_pools(
    device_paths: &[PathBuf],
) -> Result<DiagnosticLabelScan, ScanError> {
    // The retained file map needs unique keys even if a repeated path would
    // resolve to different backings, or cannot be opened at all.
    let mut paths = BTreeSet::new();
    for path in device_paths {
        if !paths.insert(path) {
            return Err(ScanError::LabelEvidence {
                path: path.clone(),
                msg: "device path supplied more than once for offline diagnostics".into(),
            });
        }
    }
    let mut files = BTreeMap::new();
    let mut unreadable_devices = 0;
    let scanned = read_member_labels(
        device_paths,
        |path, file| { files.insert(path.to_path_buf(), file); },
        |_| {
            unreadable_devices += 1;
            Ok(())
        },
    )?;
    let grouped = group_member_labels(scanned)?;
    Ok(DiagnosticLabelScan {
        pools: grouped.pools
            .into_iter()
            .map(|(pool_guid, scanned)| {
                let mut members = Vec::new();
                let selected = select_scanned_labels_with(scanned, |path, label| {
                    let file = files.remove(path).expect("selected member was retained");
                    members.push((path.to_path_buf(), file, label.clone()));
                });
                (pool_guid, selected.map(|mut labels| {
                    labels.entries.retain(|entry| entry.label_valid);
                    DiagnosticPoolSelection { labels, members }
                }))
            })
            .collect(),
        devices_without_valid_labels: grouped.unassigned.len(),
        unreadable_devices,
    })
}

type MemberLabelReads = Vec<(DeviceInfo, ScannedMemberLabels)>;

#[derive(Default)]
struct GroupedMemberLabels {
    pools: BTreeMap<[u8; 16], MemberLabelReads>,
    unassigned: MemberLabelReads,
}

fn group_member_labels(scanned: MemberLabelReads) -> Result<GroupedMemberLabels, ScanError> {
    let mut grouped = GroupedMemberLabels::default();
    for (info, copies) in scanned {
        let Some(first) = copies.verified.first() else {
            grouped.unassigned.push((info, copies));
            continue;
        };
        let pool_guid = first.label.pool_guid;
        if copies.verified.iter().any(|copy| copy.label.pool_guid != pool_guid) {
            return Err(ScanError::LabelEvidence {
                path: info.device_path,
                msg: "redundant labels disagree on Pool identity".into(),
            });
        }
        grouped.pools.entry(pool_guid).or_default().push((info, copies));
    }
    Ok(grouped)
}

fn read_member_labels(
    device_paths: &[PathBuf],
    mut retain: impl FnMut(&Path, fs::File),
    mut on_io_error: impl FnMut(ScanError) -> Result<(), ScanError>,
) -> Result<Vec<(DeviceInfo, ScannedMemberLabels)>, ScanError> {
    let mut scanned = Vec::with_capacity(device_paths.len());
    let mut seen = BTreeMap::new();
    for p in device_paths {
        let mut info = DeviceInfo::new(p.clone());
        let (mut file, meta, backing) = match open_member_read_only(p) {
            Ok(opened) => opened,
            Err(error) => {
                on_io_error(ScanError::Io {
                    path: p.clone(),
                    msg: format!("open: {error}"),
                })?;
                continue;
            }
        };
        let identity = match backing {
            PoolDeviceBacking::RegularFileDev => ScanBackingIdentity::RegularFile {
                filesystem: meta.dev(),
                inode: meta.ino(),
            },
            PoolDeviceBacking::BlockDevice => ScanBackingIdentity::BlockDevice(meta.rdev()),
        };
        if let Some(first) = seen.insert(identity, p) {
            return Err(ScanError::DuplicateBacking {
                first: first.clone(),
                repeated: p.clone(),
            });
        }
        info.size_bytes = opened_device_capacity(&file, &meta, backing);
        info.device_backing = Some(backing);
        info.discard_capability = discard_capability_for_backing(p, backing);
        let copies = match PoolLabelReader::read_open_label_copies(&mut file, p) {
            Err(error @ ScanError::Io { .. }) => {
                on_io_error(error)?;
                continue;
            }
            other => other?,
        };
        if !copies.verified.is_empty() {
            retain(p, file);
        }
        scanned.push((info, copies));
    }

    Ok(scanned)
}

/// Reselect complete label authority on already opened members. Paths identify
/// entries and errors; neither device discovery nor I/O resolves them again.
pub fn scan_open_labels_with_offsets<'a>(
    devices: impl IntoIterator<Item = (&'a Path, &'a mut fs::File)>,
) -> Result<SelectedLabels, ScanError> {
    let scanned = devices.into_iter().map(|(path, file)| {
        let info = DeviceInfo::new(path.to_path_buf());
        let copies = PoolLabelReader::read_open_label_copies(file, path)?;
        Ok((info, copies))
    }).collect::<Result<Vec<_>, ScanError>>()?;
    select_scanned_labels(scanned)
}

fn select_scanned_labels(
    scanned: Vec<(DeviceInfo, ScannedMemberLabels)>,
) -> Result<SelectedLabels, ScanError> {
    select_scanned_labels_with(scanned, |_, _| {})
}

fn select_scanned_labels_with(
    scanned: Vec<(DeviceInfo, ScannedMemberLabels)>,
    mut selected_member: impl FnMut(&Path, &PoolLabelV1),
) -> Result<SelectedLabels, ScanError> {
    let selected = select_highest_complete_topology(&scanned)?;
    if selected.is_none() {
        // Per-member fallback may expose an incomplete Pool, but it must
        // not combine different ordered rosters into an assembled view.
        let mut rosters = BTreeMap::new();
        for (info, labels) in &scanned {
            let Some(copy) = labels.verified.first() else {
                continue;
            };
            let roster = copy.topology_roster.as_deref();
            let path = &info.device_path;
            let (first_path, first_roster) = rosters
                .entry(copy.label.pool_guid)
                .or_insert((path, roster));
            if *first_roster != roster {
                return Err(ScanError::FallbackRosterDisagreement {
                    first: (*first_path).clone(),
                    conflicting: path.clone(),
                });
            }
        }
    }
    let mut offsets = BTreeMap::new();
    let mut features = SelectedLabelFeatures::default();
    let mut first_features = None;
    let mut conflicting_features = None;
    let mut first_lifecycle: Option<(PathBuf, Option<ScannedLifecycleRecord>)> = None;
    let mut conflicting_lifecycle = None;
    let mut commit_group_bounds: Option<(u64, u64)> = None;
    let mut device_layouts = Vec::new();
    let entries = scanned
        .into_iter()
        .map(|(info, labels)| {
            let copies = labels.verified;
            let mut copy = match &selected {
                Some(selection) => selection.get(&info.device_path),
                None => copies.first(),
            }
            .map(|selected| prefer_matching_tombstone(selected, &copies).clone());
            if let Some(copy) = &mut copy {
                selected_member(&info.device_path, &copy.label);
                offsets.insert(info.device_path.clone(), copy.label_offset);
                let words = SelectedLabelFeatures::from(&copy.label);
                // The selected copy still supplies the view. Report a conflict
                // if its peer describes the same authority with a different
                // wire requirement. The admin-offline bit is member state.
                if conflicting_features.is_none() {
                    if let Some(other) = copies.iter().find(|other| {
                        copy.same_topology_authority(other)
                            && copy.label.device_guid == other.label.device_guid
                            && copy.label.device_index == other.label.device_index
                            && (words.incompat ^ other.label.features_incompat)
                                & !features::DEVICE_ADMIN_OFFLINE_INCOMPAT != 0
                    }) {
                        conflicting_features =
                            Some([words, SelectedLabelFeatures::from(&other.label)]);
                    }
                }
                let first = *first_features.get_or_insert(words);
                if words != first && conflicting_features.is_none() {
                    conflicting_features = Some([first, words]);
                }
                features.incompat |= words.incompat;
                features.ro_compat |= words.ro_compat;
                features.compat |= words.compat;
                let group = copy.label.commit_group;
                commit_group_bounds = Some(commit_group_bounds.map_or((group, group), |(oldest, newest)| {
                    (oldest.min(group), newest.max(group))
                }));
                if let Some(bytes) = copy.device_layout {
                    device_layouts.push(SelectedDeviceLayout {
                        path: info.device_path.clone(),
                        capacity: copy.label.device_capacity_bytes,
                        root_offset: copy.label.system_area_pointer,
                        root_size: copy.label.system_area_size,
                        bytes,
                    });
                }
                // A complete family already agrees, and a matching tombstone
                // preserves lifecycle authority. Fallback has no such check.
                if selected.is_none() && conflicting_lifecycle.is_none() {
                    match &first_lifecycle {
                        None => first_lifecycle = Some((info.device_path.clone(), copy.lifecycle.take())),
                        Some((path, lifecycle)) if *lifecycle != copy.lifecycle => {
                            conflicting_lifecycle = Some([path.clone(), info.device_path.clone()]);
                        }
                        Some(_) => (),
                    }
                }
            } else if !copies.is_empty() {
                let mut entry = PoolLabelReader::empty_scan_entry(&info);
                entry.label_status = "TideFS label excluded from selected Pool topology".into();
                return entry;
            }
            PoolLabelReader::scan_device_with_copy(&info, copy, labels.first_invalid_label)
        })
        .collect();
    Ok(SelectedLabels {
        entries, offsets, features, commit_group_bounds, conflicting_features,
        conflicting_lifecycle, device_layouts,
    })
}

fn select_highest_complete_topology(
    scanned: &[(DeviceInfo, ScannedMemberLabels)],
) -> Result<Option<BTreeMap<PathBuf, ScannedLabelCopy>>, ScanError> {
    let pool_guids = scanned
        .iter()
        .flat_map(|(_, labels)| labels.verified.iter().map(|copy| copy.label.pool_guid))
        .collect::<std::collections::BTreeSet<_>>();
    if pool_guids.len() != 1 {
        return Ok(None);
    }

    let mut complete: Vec<(ScannedLabelCopy, BTreeMap<PathBuf, ScannedLabelCopy>)> = Vec::new();
    for (_, labels) in scanned {
        for candidate in &labels.verified {
            if !candidate.has_self_consistent_roster() {
                continue;
            }
            let roster = candidate.topology_roster.as_ref().unwrap();
            let mut selection = BTreeMap::new();
            let mut complete_candidate = true;
            for (index, guid) in roster.iter().enumerate() {
                let mut matching_path: Option<(&PathBuf, &ScannedLabelCopy)> = None;
                for (info, path_copies) in scanned {
                    if let Some(copy) = path_copies.verified.iter().find(|copy| {
                        copy.same_topology(candidate)
                            && copy.label.device_guid == *guid
                            && copy.label.device_index == index as u32
                    }) {
                        if matching_path
                            .as_ref()
                            .is_some_and(|(path, _)| *path != &info.device_path)
                        {
                            complete_candidate = false;
                            break;
                        }
                        matching_path = Some((&info.device_path, copy));
                    }
                }
                let Some((path, copy)) = matching_path else {
                    complete_candidate = false;
                    break;
                };
                selection.insert(path.clone(), copy.clone());
            }
            if complete_candidate && selection.len() == roster.len() {
                complete.push((candidate.clone(), selection));
            }
        }
    }

    let Some(max_generation) = complete
        .iter()
        .map(|(candidate, _)| candidate.label.topology_generation)
        .max()
    else {
        return Ok(None);
    };
    let highest = complete
        .into_iter()
        .filter(|(candidate, _)| candidate.label.topology_generation == max_generation);
    let max_lifecycle_sequence = highest
        .clone()
        .map(|(candidate, _)| candidate.lifecycle_sequence())
        .max()
        .unwrap_or(0);
    let highest = highest
        .filter(|(candidate, _)| candidate.lifecycle_sequence() == max_lifecycle_sequence)
        .collect::<Vec<_>>();
    let lifecycle_authority = &highest[0].0;
    if highest
        .iter()
        .any(|(candidate, _)| !candidate.same_topology_authority(lifecycle_authority))
    {
        return Err(ScanError::LabelEvidence {
            path: PathBuf::from("<pool-topology>"),
            msg: format!(
                "conflicting complete topology or lifecycle authority at topology generation \
                 {max_generation}, lifecycle sequence {max_lifecycle_sequence}"
            ),
        });
    }
    // ACTIVE is the completed successor of EXPORTED during import. The
    // member projection separately preserves matching terminal evidence,
    // even if this selection has not found a complete tombstone family.
    let state_rank = highest
        .iter()
        .map(|(candidate, _)| pool_state_transition_rank(candidate.label.pool_state))
        .max()
        .unwrap();
    let mut highest = highest.into_iter().filter(|(candidate, _)| {
        pool_state_transition_rank(candidate.label.pool_state) == state_rank
    });
    let (authority, selection) = highest.next().unwrap();
    if highest.any(|(candidate, _)| !candidate.same_topology(&authority)) {
        return Err(ScanError::LabelEvidence {
            path: PathBuf::from("<pool-topology>"),
            msg: format!(
                "conflicting complete topology or lifecycle records at topology generation \
                 {max_generation}, lifecycle sequence {max_lifecycle_sequence}"
            ),
        });
    }
    Ok(Some(selection))
}

// ---------------------------------------------------------------------------
// ScanError
// ---------------------------------------------------------------------------

/// Errors from the pool scan process.
#[derive(Debug)]
pub enum ScanError {
    /// An I/O error occurred.
    Io {
        /// Path that caused the error.
        path: PathBuf,
        /// Human-readable message.
        msg: String,
    },
    /// A label decode/validation error.
    Label(LabelError),
    /// A recognized magic header uses an unsupported version.
    UnsupportedLabelVersion {
        /// Member containing the header.
        path: PathBuf,
        /// Byte offset of the label copy.
        offset: u64,
        /// Version read from the header.
        version: u32,
    },
    /// Topology roster or lifecycle evidence in a valid base label cannot be used.
    InvalidLabelExtension {
        /// Member containing the extension.
        path: PathBuf,
        /// Byte offset of the enclosing label copy.
        offset: u64,
        /// Why the extension was rejected.
        error: LabelError,
    },
    /// Two explicit paths name the same backing, not two members.
    DuplicateBacking {
        /// First path supplied for the backing.
        first: PathBuf,
        /// Path that supplies it again.
        repeated: PathBuf,
    },
    /// Two fallback members of one Pool do not agree on the ordered roster.
    FallbackRosterDisagreement {
        /// First path carrying roster evidence for this Pool.
        first: PathBuf,
        /// Path with different or absent roster evidence.
        conflicting: PathBuf,
    },
    /// Completed evacuation evidence could not be decoded.
    CompletedEvacuationEvidence {
        /// Member containing the evidence.
        path: PathBuf,
        /// Byte offset of the enclosing label copy.
        offset: u64,
        /// Why the evidence was rejected.
        msg: String,
    },
    /// Complete Pool topology or lifecycle authorities conflict.
    LabelEvidence {
        /// Path that caused the error.
        path: PathBuf,
        /// Human-readable message.
        msg: String,
    },
}

/// Render one inventory or diagnostic field without losing path bytes or
/// allowing embedded controls to break the output line.
pub fn scan_text_field(value: &OsStr) -> Cow<'_, str> {
    match value.to_str() {
        Some(text) if !text.contains(|ch: char| {
            ch.is_control() || matches!(ch, '"' | '\u{2028}' | '\u{2029}')
        }) => text.into(),
        // Debug quotes and escapes the whole field, including invalid UTF-8
        // bytes. A literal quote cannot be mistaken for an opening delimiter.
        _ => format!("{value:?}").into(),
    }
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io { path, msg } => {
                write!(f, "I/O error on {}: {msg}", scan_text_field(path.as_os_str()))
            }
            Self::Label(e) => write!(f, "label error: {e}"),
            Self::DuplicateBacking { first, repeated } => write!(
                f,
                "{} and {} name the same Pool member backing",
                scan_text_field(first.as_os_str()),
                scan_text_field(repeated.as_os_str())
            ),
            Self::FallbackRosterDisagreement { first, conflicting } => write!(
                f,
                "fallback Pool topology rosters disagree on {} and {}",
                scan_text_field(first.as_os_str()),
                scan_text_field(conflicting.as_os_str())
            ),
            Self::UnsupportedLabelVersion {
                path,
                offset,
                version,
            } => write!(
                f,
                "unsupported label version {version} on {} at label offset {offset}",
                scan_text_field(path.as_os_str())
            ),
            Self::InvalidLabelExtension {
                path,
                offset,
                error,
            } => write!(
                f,
                "{error} on {} at label offset {offset}",
                scan_text_field(path.as_os_str())
            ),
            Self::CompletedEvacuationEvidence { path, offset, msg } => write!(
                f,
                "{msg} on {} at label offset {offset}",
                scan_text_field(path.as_os_str())
            ),
            Self::LabelEvidence { path, msg } => write!(
                f,
                "completed evacuation label evidence on {}: {msg}",
                scan_text_field(path.as_os_str())
            ),
        }
    }
}

impl std::error::Error for ScanError {}

impl From<LabelError> for ScanError {
    fn from(e: LabelError) -> Self {
        Self::Label(e)
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Read a sysfs file as a string, trimming whitespace.
fn read_sysfs_string(dir: &Path, rel_path: &str) -> Option<String> {
    let path = dir.join(rel_path);
    fs::read_to_string(&path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Read a sysfs file as a u8.
fn read_sysfs_u8(dir: &Path, rel_path: &str) -> Option<u8> {
    let path = dir.join(rel_path);
    fs::read_to_string(&path)
        .ok()
        .and_then(|s| s.trim().parse::<u8>().ok())
}

fn read_sysfs_u64_capability(dir: &Path, rel_path: &str) -> Result<u64, DiscardCapability> {
    let path = dir.join(rel_path);
    let value = fs::read_to_string(&path).map_err(sysfs_discard_read_error_capability)?;
    value
        .trim()
        .parse::<u64>()
        .map_err(|_| DiscardCapability::Unknown)
}

fn sysfs_discard_read_error_capability(error: std::io::Error) -> DiscardCapability {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => DiscardCapability::Refused,
        _ => DiscardCapability::Unknown,
    }
}

fn probe_block_discard_capability(sysfs_dir: &Path) -> DiscardCapability {
    let sysfs_dir = sysfs_dir
        .canonicalize()
        .unwrap_or_else(|_| sysfs_dir.to_path_buf());
    // Linux exposes a partition's queue limits on its parent block device.
    let queue_dir = if sysfs_dir.join("partition").is_file() {
        sysfs_dir
            .parent()
            .unwrap_or(sysfs_dir.as_path())
            .join("queue")
    } else {
        sysfs_dir.join("queue")
    };

    match read_sysfs_u64_capability(&queue_dir, "discard_max_bytes") {
        Ok(0) => DiscardCapability::Unsupported,
        Ok(_) => DiscardCapability::Supported,
        Err(capability) => capability,
    }
}

fn sysfs_class_block_dir(path: &Path) -> Option<PathBuf> {
    // Stable /dev/disk and /dev/mapper aliases do not use the kernel name that
    // identifies their /sys/class/block entry.
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let name = resolved.file_name()?.to_str()?;
    Some(Path::new("/sys/class/block").join(name))
}

pub(crate) fn discard_capability_for_backing(
    path: &Path,
    backing: PoolDeviceBacking,
) -> DiscardCapability {
    match backing {
        PoolDeviceBacking::RegularFileDev => DiscardCapability::Unverified,
        PoolDeviceBacking::BlockDevice => sysfs_class_block_dir(path)
            .as_deref()
            .map(probe_block_discard_capability)
            .unwrap_or(DiscardCapability::Unknown),
    }
}

/// Byte-addressable backing accepted for TideFS pool-member paths.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PoolDeviceBacking {
    /// Production block-device backing.
    BlockDevice,
    /// Explicit regular-file development backing.
    RegularFileDev,
}

impl PoolDeviceBacking {
    /// Human-readable media name for CLI and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BlockDevice => "block-device",
            Self::RegularFileDev => "regular-file-dev",
        }
    }
}

/// Classify a user-supplied pool device path.
///
/// Pool members must be byte-addressable media: production block devices or
/// regular files used explicitly for development. Directory object stores are
/// compatibility stores, not pool-member media.
pub fn classify_pool_device_backing(path: &Path) -> Result<PoolDeviceBacking, std::io::Error> {
    classify_member_metadata(&std::fs::metadata(path)?)
}

fn classify_member_metadata(meta: &fs::Metadata) -> Result<PoolDeviceBacking, std::io::Error> {
    let file_type = meta.file_type();
    if file_type.is_block_device() {
        return Ok(PoolDeviceBacking::BlockDevice);
    }
    if meta.is_file() {
        return Ok(PoolDeviceBacking::RegularFileDev);
    }
    let reason = if meta.is_dir() {
        "pool device path is a directory; use a block device or regular file"
    } else {
        "pool device path is not a block device or regular file"
    };
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        reason,
    ))
}

/// Open a block or development-file member and verify the opened descriptor.
/// On Linux, opening an input replaced by a FIFO does not wait for a writer.
pub fn open_member_read_only(path: &Path) -> std::io::Result<(fs::File, fs::Metadata, PoolDeviceBacking)> {
    open_member(path, false)
}

/// Open an existing member read/write with the same descriptor check as a scan.
pub fn open_member_read_write(path: &Path) -> std::io::Result<(fs::File, fs::Metadata, PoolDeviceBacking)> {
    open_member(path, true)
}

fn open_member(path: &Path, write: bool) -> std::io::Result<(fs::File, fs::Metadata, PoolDeviceBacking)> {
    classify_pool_device_backing(path)?;
    // The path can change after classification. On Linux, do not wait
    // for a FIFO writer if a different object was substituted at open.
    #[cfg(target_os = "linux")]
    let file = {
        use rustix::fs::{open, Mode, OFlags};
        let access = if write { OFlags::RDWR } else { OFlags::RDONLY };
        fs::File::from(open(
            path,
            access | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?)
    };
    #[cfg(not(target_os = "linux"))]
    let file = fs::OpenOptions::new().read(true).write(write).open(path)?;
    let meta = file.metadata()?;
    let backing = classify_member_metadata(&meta)?;
    Ok((file, meta, backing))
}

fn opened_device_capacity(file: &fs::File, meta: &fs::Metadata, backing: PoolDeviceBacking) -> u64 {
    match backing {
        PoolDeviceBacking::RegularFileDev => meta.len(),
        PoolDeviceBacking::BlockDevice => blkgetsize64(file)
            .filter(|size| *size > 0)
            .unwrap_or(meta.len()),
    }
}

/// Get the capacity of a block device or regular file in bytes.
///
/// For Linux block devices, uses the `BLKGETSIZE64` ioctl to query the
/// true device capacity.  For regular files and on non-Linux platforms,
/// falls back to `metadata().len()`.
///
/// The returned value is the usable byte capacity.  Labels and the
/// commit-record region are written within this capacity.
pub fn device_capacity_bytes(path: &Path) -> Result<u64, std::io::Error> {
    match classify_pool_device_backing(path)? {
        PoolDeviceBacking::RegularFileDev => return Ok(std::fs::metadata(path)?.len()),
        PoolDeviceBacking::BlockDevice => {}
    }
    // Block device: use BLKGETSIZE64 ioctl on Linux.
    if let Ok((file, meta, backing)) = open_member_read_only(path) {
        return Ok(opened_device_capacity(&file, &meta, backing));
    }
    // ioctl failed or returned zero — fall back to metadata (will be 0
    // for block special files, which is correct: an unreadable device
    // reports 0 and will be rejected by the caller's size check).
    Ok(std::fs::metadata(path)?.len())
}

/// Positive size of an already retained Linux block member. Do not resolve
/// the member name or move the file position shared with its owner.
#[cfg(target_os = "linux")]
pub fn retained_block_capacity_bytes(file: &fs::File) -> std::io::Result<u64> {
    if !file.metadata()?.file_type().is_block_device() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    blkgetsize64(file).filter(|size| *size > 0).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "unknown retained block capacity")
    })
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn blkgetsize64(file: &fs::File) -> Option<u64> {
    use std::os::fd::AsRawFd;
    // _IOR(0x12, 114, u64) = 0x80081272 on both 32- and 64-bit.
    const BLKGETSIZE64: u64 = 0x80081272;

    extern "C" {
        fn ioctl(
            fd: std::os::raw::c_int,
            request: std::os::raw::c_ulong,
            ...
        ) -> std::os::raw::c_int;
    }

    let fd = file.as_raw_fd();
    let mut size: u64 = 0;
    // SAFETY: BLKGETSIZE64 is a well-known Linux block ioctl that writes
    // exactly 8 bytes into the provided u64 buffer.  The file descriptor
    // is valid (opened above).
    let ret = unsafe { ioctl(fd, BLKGETSIZE64 as std::os::raw::c_ulong, &mut size) };
    if ret == 0 {
        Some(size)
    } else {
        None
    }
}

#[cfg(not(target_os = "linux"))]
fn blkgetsize64(_file: &fs::File) -> Option<u64> {
    None
}

/// Coordinate system of a member's half-open range on Linux.
#[cfg(target_os = "linux")]
#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum LinuxRangeBacking {
    BlockParent(PathBuf),
    File(u64, u64),
}

/// Kernel observations about the held block node, not proof of write
/// isolation or durability on its physical backing.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct LinuxBlockGeometry {
    pub backing: LinuxRangeBacking,
    pub start: u64,
    pub end: u64,
    pub logical_bytes: i32,
    pub physical_bytes: u32,
    pub alignment_offset: i32,
}

/// Observe block geometry on the retained descriptor. The caller must
/// keep its mapping stable; this does not acquire a device claim.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub fn linux_block_geometry(file: &fs::File, capacity_bytes: u64) -> std::io::Result<LinuxBlockGeometry> {
    use rustix::ioctl::{ioctl, Getter, Opcode};

    const BLKSSZGET: Opcode = 0x1268;
    const BLKPBSZGET: Opcode = 0x127b;
    const BLKALIGNOFF: Opcode = 0x127a;
    if !file.metadata()?.file_type().is_block_device() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a Linux block device"));
    }
    if blkgetsize64(file) != Some(capacity_bytes) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "could not confirm retained block capacity"));
    }
    let (backing, start, end) = linux_member_range(file, capacity_bytes)?;
    // SAFETY: Each of these Linux block ioctls fills one 32-bit value on
    // success: logical size and alignment are signed, physical is unsigned.
    let (logical_bytes, physical_bytes, alignment_offset) = unsafe {
        (
            ioctl(file, Getter::<BLKSSZGET, i32>::new())?,
            ioctl(file, Getter::<BLKPBSZGET, u32>::new())?,
            ioctl(file, Getter::<BLKALIGNOFF, i32>::new())?,
        )
    };
    Ok(LinuxBlockGeometry { backing, start, end, logical_bytes, physical_bytes, alignment_offset })
}

/// Resolve the byte range of a retained Linux member, checking its size
/// against the admitted capacity. File-backed loops share coordinates with
/// other mappings of the same backing inode.
#[cfg(target_os = "linux")]
pub fn linux_member_range(
    file: &fs::File,
    capacity_bytes: u64,
) -> std::io::Result<(LinuxRangeBacking, u64, u64)> {
    use std::os::unix::fs::MetadataExt;

    let invalid = |message| std::io::Error::new(std::io::ErrorKind::InvalidData, message);
    let metadata = file.metadata()?;
    if metadata.is_file() {
        if metadata.len() != capacity_bytes {
            return Err(invalid("file size does not match the open member"));
        }
        return Ok((
            LinuxRangeBacking::File(metadata.dev(), metadata.ino()),
            0,
            capacity_bytes,
        ));
    }
    if !metadata.file_type().is_block_device() {
        return Err(invalid("not an open byte-addressable member"));
    }
    let dev = metadata.rdev();
    let number = format!("{}:{}", rustix::fs::major(dev), rustix::fs::minor(dev));
    let node = Path::new("/sys/dev/block").join(&number).canonicalize()?;
    let read = |name| std::fs::read_to_string(node.join(name));
    // Linux reports block start and size in 512-byte sectors. Check the
    // resulting length against the capacity of this retained handle.
    let to_bytes = |value: &str| {
        value
            .trim()
            .parse::<u64>()
            .ok()
            .and_then(|sectors| sectors.checked_mul(512))
            .ok_or_else(|| invalid("invalid block geometry"))
    };
    if read("dev")?.trim() != number || to_bytes(&read("size")?)? != capacity_bytes {
        return Err(invalid("block geometry does not match the open member"));
    }
    // A loop partition may have a dynamic device major; inspect its
    // actual block parent, but query identity on the retained descriptor.
    let (parent, parent_major, start) = if node.join("partition").try_exists()? {
        let parent = node
            .parent()
            .ok_or_else(|| invalid("partition has no block parent"))?;
        let parent_dev = std::fs::read_to_string(parent.join("dev"))?;
        let parent_major = parent_dev
            .trim()
            .split_once(':')
            .and_then(|(major, minor)| {
                minor.parse::<u32>().ok()?;
                major.parse::<u32>().ok()
            })
            .ok_or_else(|| invalid("invalid block parent identity"))?;
        (
            parent.to_path_buf(),
            parent_major,
            to_bytes(&read("start")?)?,
        )
    } else {
        (node, rustix::fs::major(dev), 0)
    };
    const LOOP_MAJOR: u32 = 7;
    let backing_file = if parent_major == LOOP_MAJOR {
        let info = linux_loop_status(file)?;
        (info.rdevice == 0).then_some((info.device, info.inode, info.offset))
    } else {
        None
    };
    let (backing, start) = match backing_file {
        Some((dev, ino, offset)) => (
            LinuxRangeBacking::File(dev, ino),
            offset
                .checked_add(start)
                .ok_or_else(|| invalid("loop backing range overflows"))?,
        ),
        None => (LinuxRangeBacking::BlockParent(parent), start),
    };
    let end = start
        .checked_add(capacity_bytes)
        .ok_or_else(|| invalid("block range overflows"))?;
    Ok((backing, start, end))
}

/// Block dependencies of an open loop device and its verified sysfs node.
/// For a regular image, include the hosting filesystem's log and mount policy.
#[cfg(target_os = "linux")]
fn linux_loop_pack_dependencies(
    file: &fs::File,
    node: &Path,
) -> std::io::Result<(u64, named_pack_graph::FilesystemBacking)> {
    use rustix::fs::{open, Mode, OFlags};
    use std::{ffi::OsStr, io::Error, os::fd::AsRawFd, os::unix::ffi::OsStrExt};

    let info = linux_loop_status(file)?;
    if info.rdevice != 0 {
        return Ok((
            info.rdevice,
            named_pack_graph::FilesystemBacking::default(),
        ));
    }
    if rustix::fs::major(info.device) == 0 {
        return Err(Error::other("loop backing has no block device identity"));
    }
    // The sysfs text is a lookup hint, not proof of the bound file. It
    // contains raw path bytes followed by a single newline.
    let name = fs::read(node.join("loop/backing_file"))?;
    let name = name
        .strip_suffix(b"\n")
        .map(|bytes| Path::new(OsStr::from_bytes(bytes)))
        .filter(|path| path.is_absolute())
        .ok_or_else(|| Error::other("loop backing file has no visible absolute path"))?;
    let image = fs::File::from(open(name, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())?);
    let metadata = image.metadata()?;
    if !metadata.is_file() || metadata.dev() != info.device || metadata.ino() != info.inode {
        return Err(Error::other(
            "loop backing file identity differs from kernel status",
        ));
    }
    // Reopen the checked inode, not the name. An O_PATH handle cannot run
    // ioctl and opening an unchecked name could open a special device.
    let readable = open(
        format!("/proc/self/fd/{}", image.as_raw_fd()),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let filesystem = linux_pack_filesystem_backing(&readable)?;
    Ok((info.device, filesystem))
}

// Linux UAPI loop_info64. Only the leading identity and offset are used.
#[cfg(target_os = "linux")]
#[repr(C)]
struct LoopInfo64 {
    device: u64,
    inode: u64,
    rdevice: u64,
    offset: u64,
    _unused: [u8; 200],
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_loop_status(file: &fs::File) -> std::io::Result<LoopInfo64> {
    use rustix::ioctl::{ioctl, Getter, Opcode};

    const LOOP_GET_STATUS64: Opcode = 0x4c05;
    const _: () = assert!(std::mem::size_of::<LoopInfo64>() == 232);
    // SAFETY: LOOP_GET_STATUS64 initializes a complete loop_info64 on success.
    let info = unsafe { ioctl(file, Getter::<LOOP_GET_STATUS64, LoopInfo64>::new()) }?;
    Ok(info)
}

/// For a held Btrfs directory, collect its bounded set of kernel block nodes.
/// Other filesystems have no Btrfs roster. The caller must keep the graph
/// stable; foreign, absent or incomplete sysfs observations are errors.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_btrfs_block_nodes(
    dir: impl std::os::fd::AsFd,
    limit: usize,
) -> std::io::Result<Option<Vec<PathBuf>>> {
    use rustix::ioctl::{ioctl, opcode, Opcode, Updater};
    use std::fmt::Write as _;
    use std::io::Error;

    const BTRFS_SUPER_MAGIC: u32 = 0x9123_683e;
    if rustix::fs::fstatfs(&dir)?.f_type as u32 != BTRFS_SUPER_MAGIC {
        return Ok(None);
    }

    // BTRFS_IOC_FS_INFO reads the request flags as well as writing the result.
    // Only the leading fields are needed; initialize the remaining UAPI bytes.
    #[repr(C)]
    struct FsInfo {
        max_id: u64,
        num_devices: u64,
        fsid: [u8; 16],
        unused: [u8; 992],
    }
    const BTRFS_IOC_FS_INFO: Opcode = opcode::read::<FsInfo>(0x94, 31);
    const _: () = assert!(std::mem::size_of::<FsInfo>() == 1024);
    let mut info = FsInfo { max_id: 0, num_devices: 0, fsid: [0; 16], unused: [0; 992] };
    // SAFETY: this opcode reads and writes exactly the initialized UAPI argument.
    unsafe { ioctl(&dir, Updater::<BTRFS_IOC_FS_INFO, FsInfo>::new(&mut info)) }?;
    if info.num_devices == 0 || info.num_devices > limit as u64 {
        return Err(Error::other("named-pack Btrfs device count outside dependency budget"));
    }
    let mut fsid = String::with_capacity(36);
    for (index, byte) in info.fsid.into_iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            fsid.push('-');
        }
        write!(fsid, "{byte:02x}").expect("writing to String cannot fail");
    }

    // The ioctl binds the filesystem to the held descriptor. Use the kernel's
    // sysfs links, not device paths that can name different disks in /dev.
    let mut nodes = Vec::with_capacity(info.num_devices as usize);
    for entry in fs::read_dir(Path::new("/sys/fs/btrfs").join(fsid).join("devices"))? {
        if nodes.len() == info.num_devices as usize {
            return Err(Error::other("unexpected device in named-pack Btrfs roster"));
        }
        let entry = entry?;
        let node = entry.path().canonicalize()?;
        if !entry.file_type()?.is_symlink()
            || node.join("subsystem").canonicalize()? != Path::new("/sys/class/block")
            || nodes.contains(&node)
        {
            return Err(Error::other("invalid block node in named-pack Btrfs roster"));
        }
        nodes.push(node);
    }
    if nodes.len() != info.num_devices as usize {
        return Err(Error::other("incomplete named-pack Btrfs device roster"));
    }
    Ok(Some(nodes))
}

/// Observe the mounted ext4 or XFS filesystem of this file or directory,
/// including its log and ext4 barrier policy source. Other filesystems
/// cannot be verified from `st_dev` alone. Direct Btrfs is
/// probed separately. The caller must keep the block graph stable.
#[cfg(target_os = "linux")]
fn linux_pack_filesystem_backing(
    file: impl std::os::fd::AsFd,
) -> std::io::Result<named_pack_graph::FilesystemBacking> {
    const EXT4_SUPER_MAGIC: u32 = 0xef53;
    const XFS_SUPER_MAGIC: u32 = 0x58465342;
    let kind = rustix::fs::fstatfs(&file)?.f_type as u32;
    if !include!("named_pack_known_filesystem.inc") {
        return Err(std::io::Error::other(
            "cannot verify pack backing filesystem dependencies",
        ));
    }
    let ext4_options = if kind == EXT4_SUPER_MAGIC {
        // ext4 reports the effective policy here, even when it came from
        // on-disk defaults and does not appear in mountinfo. Resolve the
        // kernel name from the held filesystem, not the user's mount path.
        let dev = rustix::fs::fstat(&file)?.st_dev;
        let disk = named_pack_graph::block_path(dev)
            .ok_or_else(|| std::io::Error::other("ext4 pack backing has no block identity"))?
            .canonicalize()?;
        let name = disk
            .file_name()
            .ok_or_else(|| std::io::Error::other("ext4 pack backing has no kernel name"))?;
        Some(Path::new("/proc/fs/ext4").join(name).join("options"))
    } else {
        None
    };
    let require_log = kind == XFS_SUPER_MAGIC;
    if require_log && !xfs_has_external_log(&file)? {
        return Ok(named_pack_graph::FilesystemBacking::default());
    }
    let observed = linux_mounted_other_block_node(file)?;
    if include!("named_pack_external_log_required.inc") {
        return Err(std::io::Error::other("XFS external log device was not observed"));
    }
    Ok(named_pack_graph::FilesystemBacking {
        external_log: observed,
        ext4_options,
    })
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn xfs_has_external_log(file: impl std::os::fd::AsFd) -> std::io::Result<bool> {
    use rustix::ioctl::{ioctl, opcode, Getter, Opcode};

    // XFS_IOC_FSGEOMETRY_V4 is a fixed-size prefix of newer geometry.
    // logstart == 0 denotes an external log; rtblocks counts realtime blocks.
    #[repr(C)]
    struct Geometry {
        dimensions: [u32; 8],
        data_blocks: u64,
        rt_blocks: u64,
        rt_extents: u64,
        log_start: u64,
        uuid: [u8; 16],
        features_and_alignment: [u32; 8],
    }
    const _: () = assert!(size_of::<Geometry>() == 112);
    const GEOMETRY: Opcode = opcode::read::<Geometry>(b'X', 124);
    // SAFETY: FSGEOMETRY_V4 initializes this exact layout on success.
    let geometry = unsafe { ioctl(file, Getter::<GEOMETRY, Geometry>::new()) }?;
    if geometry.rt_blocks != 0 {
        return Err(std::io::Error::other("cannot verify realtime XFS pack dependencies"));
    }
    Ok(geometry.log_start == 0)
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_mounted_other_block_node(
    dir: impl std::os::fd::AsFd,
) -> std::io::Result<Option<PathBuf>> {
    use rustix::ioctl::{ioctl, opcode, Opcode, Updater};
    use std::io::Error;

    let device = rustix::fs::fstat(&dir)?.st_dev;
    let data = encode_fsmap_device(rustix::fs::major(device), rustix::fs::minor(device))?;

    // Linux UAPI struct fsmap_head plus space for one fsmap record. Only
    // device identity and physical bounds are needed; all reserved fields
    // stay zero. The opcode encodes the head size, not the appended record.
    #[derive(Clone, Copy, Default)]
    #[repr(C)]
    struct Mapping {
        device: u32,
        flags: u32,
        physical: u64,
        owner: u64,
        offset: u64,
        length: u64,
        reserved: [u64; 3],
    }
    #[repr(C)]
    struct Head {
        input_flags: u32,
        output_flags: u32,
        count: u32,
        entries: u32,
        reserved: [u64; 6],
        keys: [Mapping; 2],
    }
    #[repr(C)]
    struct Query {
        head: Head,
        record: Mapping,
    }
    const _: () = assert!(size_of::<Head>() == 192 && size_of::<Query>() == 256);
    const GETFSMAP: Opcode = opcode::read_write::<Head>(b'X', 59);
    const DEVICE_NUMBERS: u32 = 1;

    // The caller has at most one device besides data. Probe each side of
    // the data device number instead of scanning its extents; the bounds
    // must use mounted device numbers or end-of-range sentinels.
    let query = |lo, hi| -> std::io::Result<Option<u32>> {
        let mut range = Query {
            head: Head {
                input_flags: 0,
                output_flags: 0,
                count: 1,
                entries: 0,
                reserved: [0; 6],
                keys: [lo, hi],
            },
            record: Mapping::default(),
        };
        // SAFETY: GETFSMAP reads and updates the initialized head and at most
        // count records. Query has exactly one such trailing record.
        unsafe { ioctl(&dir, Updater::<GETFSMAP, Query>::new(&mut range)) }?;
        if range.head.output_flags != DEVICE_NUMBERS {
            return Err(Error::other(
                "getfsmap did not return kernel device numbers",
            ));
        }
        match range.head.entries {
            0 => Ok(None),
            1 if range.record.device != data && range.record.length != 0 => {
                Ok(Some(range.record.device))
            }
            // Some kernels return a data extent that starts at physical
            // byte zero for the inclusive high bound of the lower query.
            1 if range.record.device == data && hi.device == data => Ok(None),
            _ => Err(Error::other("invalid getfsmap device result")),
        }
    };
    let below = query(
        Mapping::default(),
        Mapping {
            device: data,
            ..Mapping::default()
        },
    )?;
    let journal = if let Some(below) = below {
        below
    } else if let Some(above) = query(
        Mapping {
            device: data,
            physical: u64::MAX,
            ..Mapping::default()
        },
        Mapping {
            device: u32::MAX,
            physical: u64::MAX,
            owner: u64::MAX,
            ..Mapping::default()
        },
    )? {
        above
    } else {
        return Ok(None);
    };
    let (major, minor) = decode_fsmap_device(journal);
    if major == 0 {
        return Err(Error::other("external ext4 journal has no kernel major"));
    }
    let node = PathBuf::from(format!("/sys/dev/block/{major}:{minor}")).canonicalize()?;
    if node.join("subsystem").canonicalize()? != Path::new("/sys/class/block") {
        return Err(Error::other(
            "external ext4 journal is not a kernel block node",
        ));
    }
    Ok(Some(node))
}

#[cfg(target_os = "linux")]
fn encode_fsmap_device(major: u32, minor: u32) -> std::io::Result<u32> {
    if major == 0 || major >= (1 << 12) || minor >= (1 << 20) {
        return Err(std::io::Error::other(
            "data device cannot be encoded for getfsmap",
        ));
    }
    let encoded = (minor & 0xff) | (major << 8) | ((minor & !0xff) << 12);
    if encoded == u32::MAX {
        return Err(std::io::Error::other(
            "data device collides with getfsmap sentinel",
        ));
    }
    Ok(encoded)
}

#[cfg(target_os = "linux")]
fn decode_fsmap_device(encoded: u32) -> (u32, u32) {
    (
        (encoded >> 8) & 0xfff,
        (encoded & 0xff) | ((encoded >> 12) & 0xfff00),
    )
}

/// Format a byte count as a human-readable string.
fn format_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut size = bytes as f64;
    let mut unit_idx = 0;
    while size >= 1024.0 && unit_idx < UNITS.len() - 1 {
        size /= 1024.0;
        unit_idx += 1;
    }
    if unit_idx == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {}", UNITS[unit_idx])
    }
}

// ---------------------------------------------------------------------------
// DeviceType — a node in the device tree
// ---------------------------------------------------------------------------

/// A node in the assembled device topology.  The normal data root is a
/// pool-wide eligible member set; leaf nodes are byte-addressable devices.
/// Legacy mirror/parity nodes are retained only for older serialized fixtures
/// and compatibility callers.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum DeviceType {
    /// A single block device (leaf).
    Leaf {
        /// Absolute path to the block device node.
        device_path: PathBuf,
        /// Per-device GUID from the label.
        device_guid: [u8; 16],
        /// 0-based index of this device in the topology.
        device_index: u32,
        /// Total device capacity in bytes.
        capacity_bytes: u64,
        /// Allocation class.
        device_class: DeviceClass,
        /// Current health state.
        health: DeviceHealth,
        /// Accumulated read errors.
        read_errors: u64,
        /// Accumulated write errors.
        write_errors: u64,
        /// Accumulated checksum errors.
        checksum_errors: u64,
    },
    /// Pool-wide eligible data-member set.  Placement receipts and the
    /// pool-wide redundancy policy decide which children hold each object or
    /// stripe.
    PoolWideData {
        /// Child devices eligible for policy-driven placement.
        children: Vec<DeviceType>,
    },
    /// Legacy N-way mirror group.  Do not use for new imported pool topology.
    Mirror {
        /// Child devices in the legacy mirror.
        children: Vec<DeviceType>,
    },
    /// Legacy parity stripe group.  Do not use for new imported pool topology.
    ParityRaid {
        /// Number of parity devices in the legacy group.
        parity: u8,
        /// Child devices in the legacy stripe.
        children: Vec<DeviceType>,
    },
}

impl DeviceType {
    /// Collect all leaf devices from the device tree.
    #[must_use]
    pub fn collect_leaves(&self) -> Vec<LeafRef> {
        let mut leaves = Vec::new();
        self._collect_leaves_into(&mut leaves);
        leaves
    }

    fn _collect_leaves_into(&self, out: &mut Vec<LeafRef>) {
        match self {
            Self::Leaf {
                device_guid,
                device_index,
                capacity_bytes,
                device_class,
                health,
                read_errors,
                write_errors,
                checksum_errors,
                ..
            } => out.push(LeafRef {
                device_guid: *device_guid,
                device_index: *device_index,
                capacity_bytes: *capacity_bytes,
                device_class: *device_class,
                health: *health,
                read_errors: *read_errors,
                write_errors: *write_errors,
                checksum_errors: *checksum_errors,
            }),
            Self::PoolWideData { children }
            | Self::Mirror { children }
            | Self::ParityRaid { children, .. } => {
                for child in children {
                    child._collect_leaves_into(out);
                }
            }
        }
    }

    /// Returns the aggregate health of this device node.
    #[must_use]
    pub fn aggregate_health(&self) -> DeviceHealth {
        match self {
            Self::Leaf { health, .. } => *health,
            Self::PoolWideData { children } | Self::Mirror { children } => {
                let operational = children
                    .iter()
                    .filter(|c| c.aggregate_health().is_operational())
                    .count();
                if operational == 0 || children.is_empty() {
                    DeviceHealth::Faulted
                } else if operational < children.len() {
                    DeviceHealth::Degraded
                } else {
                    DeviceHealth::Online
                }
            }
            Self::ParityRaid { parity, children } => {
                let operational = children
                    .iter()
                    .filter(|c| c.aggregate_health().is_operational())
                    .count();
                let needed = children.len().saturating_sub(*parity as usize);
                if operational == 0 || operational < needed {
                    DeviceHealth::Faulted
                } else if operational < children.len() {
                    DeviceHealth::Degraded
                } else {
                    DeviceHealth::Online
                }
            }
        }
    }

    /// Total raw capacity of this device subtree.
    #[must_use]
    pub fn total_capacity_bytes(&self) -> u64 {
        match self {
            Self::Leaf { capacity_bytes, .. } => *capacity_bytes,
            Self::PoolWideData { children }
            | Self::Mirror { children }
            | Self::ParityRaid { children, .. } => {
                children.iter().map(|c| c.total_capacity_bytes()).sum()
            }
        }
    }

    /// Number of leaf devices in this subtree.
    #[must_use]
    pub fn leaf_count(&self) -> usize {
        match self {
            Self::Leaf { .. } => 1,
            Self::PoolWideData { children }
            | Self::Mirror { children }
            | Self::ParityRaid { children, .. } => children.iter().map(|c| c.leaf_count()).sum(),
        }
    }
    /// Look up a leaf device by its path, returning leaf fields if found.
    #[must_use]
    pub fn find_leaf(&self, path: &Path) -> Option<LeafRef> {
        self._find_leaf_by(|leaf_path, _guid, _idx| leaf_path == path)
    }

    /// Look up a leaf device by its device GUID.
    #[must_use]
    pub fn find_leaf_by_guid(&self, guid: &[u8; 16]) -> Option<LeafRef> {
        self._find_leaf_by(|_path, leaf_guid, _idx| leaf_guid == guid)
    }

    /// Generic leaf finder: predicate receives (device_path, device_guid, device_index).
    fn _find_leaf_by(
        &self,
        pred: impl Fn(&Path, &[u8; 16], u32) -> bool + Copy,
    ) -> Option<LeafRef> {
        match self {
            Self::Leaf {
                device_path,
                device_guid,
                device_index,
                capacity_bytes,
                device_class,
                health,
                read_errors,
                write_errors,
                checksum_errors,
            } if pred(device_path, device_guid, *device_index) => Some(LeafRef {
                device_guid: *device_guid,
                device_index: *device_index,
                capacity_bytes: *capacity_bytes,
                device_class: *device_class,
                health: *health,
                read_errors: *read_errors,
                write_errors: *write_errors,
                checksum_errors: *checksum_errors,
            }),
            Self::Leaf { .. } => None,
            Self::PoolWideData { children }
            | Self::Mirror { children }
            | Self::ParityRaid { children, .. } => {
                children.iter().find_map(|c| c._find_leaf_by(pred))
            }
        }
    }

    /// Collect all leaf device paths in this subtree.
    #[must_use]
    pub fn all_leaf_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        self.collect_leaf_paths(&mut paths);
        paths
    }

    /// Recursive helper for all_leaf_paths.
    fn collect_leaf_paths(&self, out: &mut Vec<PathBuf>) {
        match self {
            Self::Leaf { device_path, .. } => out.push(device_path.clone()),
            Self::PoolWideData { children }
            | Self::Mirror { children }
            | Self::ParityRaid { children, .. } => {
                for child in children {
                    child.collect_leaf_paths(out);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------

// PoolConfig — assembled pool configuration
// ---------------------------------------------------------------------------

/// Durable evidence that a device evacuation completed with a committed
/// evacuation receipt.  Stored in pool metadata so that post-removal scans
/// can verify that placement receipts were relocated before the device
/// was retired.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletedEvacuation {
    /// GUID of the evacuated device.
    pub target_device_guid: [u8; 16],
    /// Topology generation at evacuation completion.
    pub topology_generation: u64,
    /// BLAKE3 digest of the committed evacuation receipt.
    pub receipt_digest: [u8; 32],
    /// Monotonic receipt identifier.
    pub receipt_id: u64,
}

/// Output of a successful pool assembly: a coherent view of one pool's
/// devices, topology, and capability flags.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PoolConfig {
    /// Pool UUID (identical across all devices).
    pub pool_uuid: [u8; 16],
    /// Human-readable pool name.
    pub pool_name: String,
    /// Assembled device tree (root → internal → leaf).
    pub device_tree: DeviceType,
    /// Pool-wide allocation policy used by the placement planner.
    pub redundancy_policy: PoolRedundancyPolicy,
    /// Aggregate health of the pool.
    pub health: DeviceHealth,
    /// Operational state from the label.
    pub state: PoolState,
    /// Total raw capacity across all devices.
    pub total_capacity_bytes: u64,
    /// Bytes currently allocated (approximate, derived from commit_group).
    pub allocated_bytes: u64,
    /// Feature flags from a representative label.
    pub feature_flags: u64,
    /// Topology generation — must match across all devices.
    pub topology_generation: u64,
    /// Number of devices present vs. expected.
    pub device_count: u32,
    /// Indices of devices expected but not found.
    pub missing_indices: Vec<u32>,
    /// Indices of devices currently being removed (allocation-fenced).
    pub removing_device_indices: Vec<u32>,
    /// Completed evacuation receipts committed before device retirement.
    #[serde(default)]
    pub completed_evacuations: Vec<CompletedEvacuation>,
}
/// A borrowed reference to a leaf device's immutable fields,
/// returned by [`DeviceType::find_leaf`].
#[derive(Clone, Copy, Debug)]
pub struct LeafRef {
    /// Device GUID.
    pub device_guid: [u8; 16],
    /// Device index.
    pub device_index: u32,
    /// Device capacity in bytes.
    pub capacity_bytes: u64,
    /// Device class.
    pub device_class: DeviceClass,
    /// Device health.
    pub health: DeviceHealth,
    /// Accumulated read errors.
    pub read_errors: u64,
    /// Accumulated write errors.
    pub write_errors: u64,
    /// Accumulated checksum errors.
    pub checksum_errors: u64,
}

impl PoolConfig {
    /// Returns true if no devices are missing.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.missing_indices.is_empty()
    }

    /// Returns true if the pool can be imported in its current state.
    #[must_use]
    pub fn is_importable(&self) -> bool {
        self.state.is_importable() && self.health.is_operational()
    }

    /// Generate one `PoolLabelV1` per leaf device in the device tree.
    ///
    /// Each label carries the pool-wide fields (pool_guid, pool_name,
    /// pool_state, topology_generation, device_count, feature_flags)
    /// and the per-device fields (device_guid, device_index,
    /// device_capacity_bytes, device_class, health, error counters).
    ///
    /// Returns labels with zeroed checksums; callers must
    /// [`tidefs_types_pool_label_core::seal_label`] each label or
    /// [`tidefs_types_pool_label_core::encode_label`] with an
    /// extended buffer to compute checksums before writing to disk.
    #[must_use]
    pub fn to_labels(&self) -> Vec<PoolLabelV1> {
        let mut labels = Vec::with_capacity(self.device_count as usize);
        let has_administratively_offline_member = self
            .device_tree
            .collect_leaves()
            .iter()
            .any(|leaf| leaf.health == DeviceHealth::Offline);
        self.collect_labels(
            &self.device_tree,
            has_administratively_offline_member,
            &mut labels,
        );
        labels
    }

    /// Recursively walk the device tree, collecting labels for each leaf.
    fn collect_labels(
        &self,
        node: &DeviceType,
        has_administratively_offline_member: bool,
        out: &mut Vec<PoolLabelV1>,
    ) {
        match node {
            DeviceType::Leaf {
                device_guid,
                device_index,
                capacity_bytes,
                device_class,
                health,
                read_errors,
                write_errors,
                checksum_errors,
                ..
            } => {
                let mut label = PoolLabelV1::new(self.pool_uuid, *device_guid, &self.pool_name);
                label.pool_state = self.state;
                label.topology_generation = self.topology_generation;
                label.device_count = self.device_count;
                label.device_index = *device_index;
                label.device_class = *device_class;
                label.device_capacity_bytes = *capacity_bytes;
                label.device_health = health.to_label_health();
                label.device_read_errors = *read_errors;
                label.device_write_errors = *write_errors;
                label.device_checksum_errors = *checksum_errors;
                label.redundancy_policy = self.redundancy_policy;
                label.features_compat = self.feature_flags;
                if has_administratively_offline_member {
                    label.features_incompat |= features::DEVICE_ADMIN_OFFLINE_INCOMPAT;
                }
                out.push(label);
            }
            DeviceType::PoolWideData { children }
            | DeviceType::Mirror { children }
            | DeviceType::ParityRaid { children, .. } => {
                for child in children {
                    self.collect_labels(child, has_administratively_offline_member, out);
                }
            }
        }
    }
    // ---------------------------------------------------------------------------

    /// Remove a device from the pool by path.
    ///
    /// Walks the device tree to find the leaf matching `device_path`,
    /// removes it from its parent data-member set, updates
    /// `device_count`, increments `topology_generation`, and adds the
    /// removed device index to `missing_indices`.
    ///
    /// # Errors
    ///
    /// Returns [`DeviceRemovalError::TargetDeviceNotFound`] if the device
    /// is not found in the tree, or [`DeviceRemovalError::WouldEmptyPool`]
    /// if removing it would leave the pool with zero devices.
    #[cfg(any(feature = "distributed-repair", test))]
    pub fn remove_device(&mut self, device_path: &Path) -> Result<(), DeviceRemovalError> {
        // Check that removing this device won't compromise redundancy.
        check_removal_redundancy(&self.device_tree, device_path)?;

        // Walk the tree and remove the matching leaf.
        let removed = Self::remove_leaf_from_tree(&mut self.device_tree, device_path);

        if !removed {
            return Err(DeviceRemovalError::TargetDeviceNotFound {
                path: device_path.to_path_buf(),
            });
        }

        // Update pool metadata.
        self.device_count = self.device_count.saturating_sub(1);
        self.topology_generation = self.topology_generation.saturating_add(1);
        self.total_capacity_bytes = self.device_tree.total_capacity_bytes();

        Ok(())
    }

    /// Recursively walk the device tree and remove the leaf matching `path`.
    /// Returns `true` if a leaf was found and removed.
    #[cfg(any(feature = "distributed-repair", test))]
    fn remove_leaf_from_tree(node: &mut DeviceType, path: &Path) -> bool {
        match node {
            DeviceType::Leaf { device_path, .. } => {
                // We cannot remove a root leaf here; the caller ensures
                // leaf_count > 1 before descending.
                *device_path == path
            }
            DeviceType::PoolWideData { children }
            | DeviceType::Mirror { children }
            | DeviceType::ParityRaid { children, .. } => {
                if let Some(pos) = children.iter().position(|c| match c {
                    DeviceType::Leaf { device_path, .. } => device_path == path,
                    _ => false,
                }) {
                    children.remove(pos);
                    return true;
                }
                // Recurse into nested topology.
                for child in children.iter_mut() {
                    if Self::remove_leaf_from_tree(child, path) {
                        return true;
                    }
                }
                false
            }
        }
    }

    /// Mark a device as being removed (fences new allocations).
    pub fn mark_device_removing(&mut self, device_index: u32) {
        if !self.removing_device_indices.contains(&device_index) {
            self.removing_device_indices.push(device_index);
        }
    }

    /// Clear the removing flag for a device.
    pub fn clear_device_removing(&mut self, device_index: u32) {
        self.removing_device_indices.retain(|&i| i != device_index);
    }

    /// Returns true if the given device index is marked as being removed.
    #[must_use]
    pub fn is_device_removing(&self, device_index: u32) -> bool {
        self.removing_device_indices.contains(&device_index)
    }

    /// Returns a copy of the device indices currently being removed.
    #[must_use]
    pub fn removing_device_ids(&self) -> Vec<u32> {
        self.removing_device_indices.clone()
    }
}

// ---------------------------------------------------------------------------
// AssemblyError
// ---------------------------------------------------------------------------

/// Errors that can occur during pool assembly.
#[derive(Debug)]
pub enum AssemblyError {
    /// No devices with valid TideFS labels were provided.
    NoLabeledDevices,
    /// The provided devices belong to more than one pool.
    MultiplePools {
        /// Distinct pool UUIDs found.
        pool_uuids: Vec<[u8; 16]>,
    },
    /// A device with the requested pool UUID was not found.
    PoolNotFound {
        /// UUID that was looked up.
        pool_uuid: [u8; 16],
    },
    /// Selected members of one Pool UUID carry different names.
    PoolNameMismatch {
        /// First selected member and its name.
        first: (PathBuf, Option<String>),
        /// Conflicting selected member and its name.
        conflicting: (PathBuf, Option<String>),
    },
    /// Devices in the same pool have mismatched topology generation.
    TopologyMismatch {
        /// The device path.
        device_path: PathBuf,
        /// Expected generation.
        expected: u64,
        /// Actual generation.
        found: u64,
    },
    /// Devices in the same pool have mismatched device count.
    MemberCountMismatch {
        /// The device path.
        device_path: PathBuf,
        /// Expected count.
        expected: u32,
        /// Actual count.
        found: u32,
    },
    /// The declared member count cannot be represented by a V1 topology roster.
    InvalidMemberCount {
        /// Member path carrying the declared count.
        device_path: PathBuf,
        /// Declared member count.
        count: u32,
    },
    /// A selected label names a member outside its declared roster.
    MemberIndexOutOfRange {
        /// Member path carrying the invalid index.
        device_path: PathBuf,
        /// Claimed index.
        index: u32,
        /// Number of members in the declared roster.
        count: u32,
    },
    /// Two selected labels claim the same member index.
    DuplicateMemberIndex {
        /// Repeated member index.
        index: u32,
        /// First path to claim the index.
        first: PathBuf,
        /// Other path claiming the index.
        repeated: PathBuf,
    },
    /// Two selected labels claim the same member GUID.
    DuplicateMemberGuid {
        /// First path to claim the GUID.
        first: PathBuf,
        /// Other path claiming the GUID.
        repeated: PathBuf,
    },
    /// Devices in the same pool have mismatched pool-wide redundancy policy.
    RedundancyPolicyMismatch {
        /// The device path.
        device_path: PathBuf,
        /// Expected policy.
        expected: PoolRedundancyPolicy,
        /// Actual policy.
        found: PoolRedundancyPolicy,
    },
    /// One or more expected devices are missing.
    MissingDevices {
        /// Total devices expected.
        expected: u32,
        /// Number of devices found.
        found: u32,
        /// Indices of missing devices.
        missing: Vec<u32>,
    },
    /// The pool is in Destroyed state and cannot be assembled.
    PoolDestroyed,
}

impl std::fmt::Display for AssemblyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoLabeledDevices => f.write_str("no devices with valid TideFS labels"),
            Self::MultiplePools { pool_uuids } => {
                write!(f, "devices belong to multiple pools: ")?;
                for (i, uuid) in pool_uuids.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{uuid:02x?}")?;
                }
                Ok(())
            }
            Self::PoolNotFound { pool_uuid } => {
                write!(f, "pool {pool_uuid:02x?} not found among provided devices")
            }
            Self::PoolNameMismatch { first, conflicting } => {
                let display_name = |name: &Option<String>| {
                    name.as_ref().map_or_else(|| "<absent>".into(), |name| format!("{name:?}"))
                };
                write!(
                    f,
                    "Pool member names disagree: {} on {:?}, {} on {:?}",
                    display_name(&first.1),
                    first.0,
                    display_name(&conflicting.1),
                    conflicting.0,
                )
            }
            Self::TopologyMismatch {
                device_path,
                expected,
                found,
            } => {
                write!(
                    f,
                    "topology generation mismatch on {}: expected {expected}, found {found}",
                    device_path.display()
                )
            }
            Self::MemberCountMismatch {
                device_path,
                expected,
                found,
            } => {
                write!(
                    f,
                    "member count mismatch on {}: expected {expected}, found {found}",
                    device_path.display()
                )
            }
            Self::InvalidMemberCount { device_path, count } => write!(
                f,
                "declared member count {count} is outside 1..={POOL_LABEL_V1_MAX_MEMBERS} on {}",
                device_path.display()
            ),
            Self::MemberIndexOutOfRange {
                device_path,
                index,
                count,
            } => write!(
                f,
                "member index {index} is outside the declared roster of {count} on {}",
                device_path.display()
            ),
            Self::DuplicateMemberIndex {
                index,
                first,
                repeated,
            } => write!(
                f,
                "{} and {} claim the same Pool member index {index}",
                first.display(),
                repeated.display()
            ),
            Self::DuplicateMemberGuid { first, repeated } => write!(
                f,
                "{} and {} claim the same Pool member GUID",
                first.display(),
                repeated.display()
            ),
            Self::RedundancyPolicyMismatch {
                device_path,
                expected,
                found,
            } => {
                write!(
                    f,
                    "redundancy policy mismatch on {}: expected {expected}, found {found}",
                    device_path.display()
                )
            }
            Self::MissingDevices {
                expected,
                found,
                missing,
            } => {
                write!(
                    f,
                    "missing devices: expected {expected}, found {found}, missing indices: {missing:?}"
                )
            }
            Self::PoolDestroyed => f.write_str("pool is destroyed"),
        }
    }
}

impl std::error::Error for AssemblyError {}

// ---------------------------------------------------------------------------
// PoolAssembler
// ---------------------------------------------------------------------------

/// Assembles a coherent pool view from a set of labeled devices.
///
/// Verifies that all devices for a pool agree on UUID, name, topology generation,
/// and member count; detects missing devices; and builds a [`PoolConfig`]
/// with a reconstructed device tree.
pub struct PoolAssembler;

impl PoolAssembler {
    /// Assemble a single pool from scanned devices.
    ///
    /// If `pool_uuid` is `Some`, only devices matching that UUID are
    /// considered. If `None`, all labeled devices must belong to the
    /// same pool.
    ///
    /// The returned [`PoolConfig`] includes the assembled device tree,
    /// aggregate health, and a list of any missing device indices.
    pub fn assemble(
        entries: &[DeviceScanEntry],
        pool_uuid: Option<[u8; 16]>,
    ) -> Result<PoolConfig, AssemblyError> {
        Self::assemble_with_terminal_labels(entries, pool_uuid, false)
    }

    /// Assemble the selected members for offline destroy inspection and retry.
    /// Terminal labels remain visible, and the caller must still check custody,
    /// exact confirmation and the complete exported/terminal local roster.
    pub fn assemble_for_destroy(entries: &[DeviceScanEntry]) -> Result<PoolConfig, AssemblyError> {
        Self::assemble_with_terminal_labels(entries, None, true)
    }

    fn assemble_with_terminal_labels(
        entries: &[DeviceScanEntry],
        pool_uuid: Option<[u8; 16]>,
        allow_destroyed: bool,
    ) -> Result<PoolConfig, AssemblyError> {
        let labeled: Vec<&DeviceScanEntry> = entries
            .iter()
            .filter(|e| e.has_tidefs_label && e.label_valid)
            .collect();

        if labeled.is_empty() {
            return Err(AssemblyError::NoLabeledDevices);
        }

        let candidates: Vec<&&DeviceScanEntry> = if let Some(uuid) = pool_uuid {
            let filtered: Vec<_> = labeled
                .iter()
                .filter(|e| e.pool_guid == Some(uuid))
                .collect();
            if filtered.is_empty() {
                return Err(AssemblyError::PoolNotFound { pool_uuid: uuid });
            }
            filtered
        } else {
            let first_uuid = labeled[0].pool_guid;
            for entry in &labeled[1..] {
                if entry.pool_guid != first_uuid {
                    let mut uuids: Vec<[u8; 16]> = Vec::new();
                    for e in &labeled {
                        if let Some(u) = e.pool_guid {
                            if !uuids.contains(&u) {
                                uuids.push(u);
                            }
                        }
                    }
                    return Err(AssemblyError::MultiplePools { pool_uuids: uuids });
                }
            }
            labeled.iter().collect()
        };

        let first = candidates[0];
        let ref_uuid = first.pool_guid.ok_or(AssemblyError::NoLabeledDevices)?;
        let ref_gen = first.topology_generation.unwrap_or(0);
        let ref_count = first.device_count.unwrap_or(candidates.len() as u32);
        if !(1..=POOL_LABEL_V1_MAX_MEMBERS).contains(&ref_count) {
            return Err(AssemblyError::InvalidMemberCount {
                device_path: first.device_path.clone(),
                count: ref_count,
            });
        }
        let ref_policy = first.redundancy_policy.unwrap_or_default();
        let mut completed_evacuations = Vec::new();

        let destroyed = candidates
            .iter()
            .any(|entry| entry.pool_state == Some(PoolState::Destroyed));
        if destroyed && !allow_destroyed {
            return Err(AssemblyError::PoolDestroyed);
        }
        let state = if allow_destroyed
            && candidates.iter().any(|entry| entry.pool_state == Some(PoolState::Active))
        {
            PoolState::Active
        } else if destroyed {
            PoolState::Destroyed
        } else {
            first.pool_state.unwrap_or(PoolState::Active)
        };

        // Build leaves sorted by device_index and verify consistency.
        let mut leaves: Vec<DeviceType> = Vec::with_capacity(candidates.len());
        let mut seen_indices = BTreeMap::new();
        let mut seen_guids = BTreeMap::new();

        for entry in &candidates {
            let index = entry.device_index.unwrap_or(0);

            // Verify topology consistency.
            if entry.pool_name != first.pool_name {
                return Err(AssemblyError::PoolNameMismatch {
                    first: (first.device_path.clone(), first.pool_name.clone()),
                    conflicting: (entry.device_path.clone(), entry.pool_name.clone()),
                });
            }
            if entry.topology_generation.unwrap_or(0) != ref_gen {
                return Err(AssemblyError::TopologyMismatch {
                    device_path: entry.device_path.clone(),
                    expected: ref_gen,
                    found: entry.topology_generation.unwrap_or(0),
                });
            }
            if entry.device_count.unwrap_or(ref_count) != ref_count {
                return Err(AssemblyError::MemberCountMismatch {
                    device_path: entry.device_path.clone(),
                    expected: ref_count,
                    found: entry.device_count.unwrap_or(ref_count),
                });
            }
            if index >= ref_count {
                return Err(AssemblyError::MemberIndexOutOfRange {
                    device_path: entry.device_path.clone(),
                    index,
                    count: ref_count,
                });
            }
            let found_policy = entry.redundancy_policy.unwrap_or_default();
            if found_policy != ref_policy {
                return Err(AssemblyError::RedundancyPolicyMismatch {
                    device_path: entry.device_path.clone(),
                    expected: ref_policy,
                    found: found_policy,
                });
            }

            for evacuation in &entry.completed_evacuations {
                if !completed_evacuations.contains(evacuation) {
                    completed_evacuations.push(evacuation.clone());
                }
            }

            if let Some(first) = seen_indices.insert(index, &entry.device_path) {
                return Err(AssemblyError::DuplicateMemberIndex {
                    index,
                    first: first.clone(),
                    repeated: entry.device_path.clone(),
                });
            }
            let guid = entry.device_guid.unwrap_or([0u8; 16]);
            if let Some(first) = seen_guids.insert(guid, &entry.device_path) {
                return Err(AssemblyError::DuplicateMemberGuid {
                    first: first.clone(),
                    repeated: entry.device_path.clone(),
                });
            }

            leaves.push(DeviceType::Leaf {
                device_path: entry.device_path.clone(),
                device_guid: guid,
                device_index: index,
                capacity_bytes: entry.device_capacity_bytes.unwrap_or(entry.size_bytes),
                device_class: entry.device_class.unwrap_or(DeviceClass::Hdd),
                health: entry.device_health.unwrap_or(DeviceHealth::Online),
                read_errors: entry.device_read_errors.unwrap_or(0),
                write_errors: entry.device_write_errors.unwrap_or(0),
                checksum_errors: entry.device_checksum_errors.unwrap_or(0),
            });
        }

        // Sort by device_index.
        leaves.sort_by_key(|l| match l {
            DeviceType::Leaf { device_index, .. } => *device_index,
            _ => 0,
        });

        // Distinct in-range indices mean a full roster has no gaps.
        let mut missing: Vec<u32> = Vec::new();
        if (leaves.len() as u32) < ref_count {
            for idx in 0..ref_count {
                if !seen_indices.contains_key(&idx) {
                    missing.push(idx);
                }
            }
        }

        // Labels identify the eligible pool-member set; the pool-wide
        // redundancy policy and persisted placement receipts decide per-object
        // targets.
        let device_tree = if leaves.len() == 1 {
            leaves.into_iter().next().unwrap()
        } else {
            DeviceType::PoolWideData { children: leaves }
        };

        let total_capacity = device_tree.total_capacity_bytes();
        let mut health = device_tree.aggregate_health();
        // Downgrade health when devices are missing.
        if !missing.is_empty() && health == DeviceHealth::Online {
            health = DeviceHealth::Degraded;
        }

        Ok(PoolConfig {
            pool_uuid: ref_uuid,
            pool_name: first.pool_name.clone().unwrap_or_default(),
            device_tree,
            redundancy_policy: ref_policy,
            health,
            state,
            total_capacity_bytes: total_capacity,
            allocated_bytes: 0,
            feature_flags: 0,
            topology_generation: ref_gen,
            device_count: ref_count,
            missing_indices: missing,
            removing_device_indices: vec![],
            completed_evacuations,
        })
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// ── Tier policy builder ──────────────────────────────────────────

/// Build a [`tidefs_membership_epoch::StorageTierPolicy`] from a device tree.
///
/// Walks all leaf devices, maps their [`DeviceClass`] to a storage tier
/// via the authoritative `storage_tier_from_device_class` mapping, and returns
/// a tier policy. Auto-promotion and auto-demotion default to disabled.
#[must_use]
#[cfg(any(feature = "data-policy", test))]
pub fn build_tier_policy_from_device_tree(
    device_tree: &DeviceType,
) -> tidefs_membership_epoch::StorageTierPolicy {
    let leaves = device_tree.collect_leaves();
    let entries: Vec<(tidefs_membership_epoch::DomainId, u8)> = leaves
        .iter()
        .map(|leaf| {
            (
                tidefs_membership_epoch::DomainId::new(leaf.device_index as u64),
                leaf.device_class as u8,
            )
        })
        .collect();
    tidefs_membership_epoch::StorageTierPolicy::from_device_entries(&entries)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tidefs_types_pool_label_core::{
        encode_label, encode_label_with_all_extensions, encode_label_with_extensions, seal_label,
        seal_label_with_all_extensions, seal_label_with_extensions, PoolLifecycleKindV1,
        PoolLifecycleRecordV1, POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE,
        POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE, POOL_LABEL_V1_EXT_WIRE_SIZE,
    };

    #[cfg(target_os = "linux")]
    #[test]
    fn fsmap_device_round_trips_extended_minor_and_rejects_sentinels() {
        let device = encode_fsmap_device(259, 0x1_2345).unwrap();
        assert_eq!(decode_fsmap_device(device), (259, 0x1_2345));
        for (major, minor) in [(0, 0), (4095, 1_048_575), (4096, 0), (1, 1_048_576)] {
            assert!(encode_fsmap_device(major, minor).is_err());
        }
    }

    // -- DeviceKind tests --

    #[test]
    fn device_kind_is_physical() {
        assert!(DeviceKind::Hdd.is_physical());
        assert!(DeviceKind::Ssd.is_physical());
        assert!(DeviceKind::Nvme.is_physical());
        assert!(!DeviceKind::Loop.is_physical());
        assert!(!DeviceKind::Ram.is_physical());
        assert!(!DeviceKind::DmDevice.is_physical());
        assert!(!DeviceKind::Unknown.is_physical());
    }

    #[test]
    fn device_kind_is_skip() {
        assert!(DeviceKind::Loop.is_skip());
        assert!(DeviceKind::Ram.is_skip());
        assert!(!DeviceKind::Hdd.is_skip());
    }

    #[test]
    fn device_kind_to_device_class() {
        assert_eq!(DeviceKind::Hdd.to_device_class(), Some(DeviceClass::Hdd));
        assert_eq!(DeviceKind::Ssd.to_device_class(), Some(DeviceClass::Ssd));
        assert_eq!(DeviceKind::Nvme.to_device_class(), Some(DeviceClass::Nvme));
        assert_eq!(DeviceKind::Loop.to_device_class(), None);
        assert_eq!(DeviceKind::Unknown.to_device_class(), None);
    }

    #[test]
    fn device_kind_display() {
        assert_eq!(format!("{}", DeviceKind::Hdd), "HDD");
        assert_eq!(format!("{}", DeviceKind::Nvme), "NVME");
        assert_eq!(format!("{}", DeviceKind::DmDevice), "DM");
    }

    // -- DeviceClassifier tests --

    #[test]
    fn classify_nvme() {
        assert_eq!(
            DeviceClassifier::classify(Path::new("/sys/block/nvme0n1"), "nvme0n1"),
            DeviceKind::Nvme
        );
    }

    #[test]
    fn classify_nvme_partition_is_partition() {
        assert_eq!(
            DeviceClassifier::classify(Path::new("/sys/block/nvme0n1"), "nvme0n1p1"),
            DeviceKind::Partition
        );
    }

    #[test]
    fn classify_loop_is_loop() {
        assert_eq!(
            DeviceClassifier::classify(Path::new("/sys/block/loop0"), "loop0"),
            DeviceKind::Loop
        );
    }

    #[test]
    fn classify_ram_is_ram() {
        assert_eq!(
            DeviceClassifier::classify(Path::new("/sys/block/ram0"), "ram0"),
            DeviceKind::Ram
        );
    }

    #[test]
    fn classify_zram_is_ram() {
        assert_eq!(
            DeviceClassifier::classify(Path::new("/sys/block/zram0"), "zram0"),
            DeviceKind::Ram
        );
    }

    #[test]
    fn classify_dm() {
        assert_eq!(
            DeviceClassifier::classify(Path::new("/sys/block/dm-0"), "dm-0"),
            DeviceKind::DmDevice
        );
    }

    #[test]
    fn classify_md() {
        assert_eq!(
            DeviceClassifier::classify(Path::new("/sys/block/md0"), "md0"),
            DeviceKind::MdDevice
        );
    }

    #[test]
    fn classify_sda_partition() {
        assert!(DeviceClassifier::is_partition("sda1"));
        assert!(!DeviceClassifier::is_partition("sda"));
        assert!(!DeviceClassifier::is_partition("nvme0n1"));
    }

    #[test]
    fn partition_number_extraction() {
        assert_eq!(DeviceClassifier::partition_number("sda1"), Some(1));
        assert_eq!(DeviceClassifier::partition_number("nvme0n1p2"), Some(2));
        assert_eq!(DeviceClassifier::partition_number("sda"), None);
    }

    #[test]
    fn parent_device_extraction() {
        assert_eq!(
            DeviceClassifier::parent_device("nvme0n1p2"),
            Some("nvme0n1".to_string())
        );
        assert_eq!(
            DeviceClassifier::parent_device("sda1"),
            Some("sda".to_string())
        );
    }

    // -- PoolLabelReader tests --

    fn make_test_label(pool_name: &str) -> PoolLabelV1 {
        let pool_guid = [0x11u8; 16];
        let device_guid = [0x22u8; 16];
        let label = PoolLabelV1::new(pool_guid, device_guid, pool_name);
        seal_label(label).unwrap()
    }

    fn write_label_to_file(path: &Path, label: &PoolLabelV1) {
        let mut file = std::fs::File::create(path).unwrap();
        let mut buf = [0u8; tidefs_types_pool_label_core::POOL_LABEL_V1_EXT_WIRE_SIZE];
        encode_label(label, &mut buf).unwrap();
        file.write_all(&buf).unwrap();
    }

    fn write_label_at_offset(path: &Path, label: &PoolLabelV1, offset: u64) {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .unwrap();
        let mut buf = [0u8; tidefs_types_pool_label_core::POOL_LABEL_V1_EXT_WIRE_SIZE];
        encode_label(label, &mut buf).unwrap();
        // Extend the file if needed.
        // Use POOL_LABEL_SIZE so that size-based offset calculation
        // (size - POOL_LABEL_SIZE) lands at `offset`.
        let end = offset + tidefs_types_pool_label_core::POOL_LABEL_SIZE as u64;
        if file.metadata().map(|m| m.len()).unwrap_or(0) < end {
            file.set_len(end).unwrap();
        }
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&buf).unwrap();
    }

    fn write_topology_label_at_offset(
        path: &Path,
        pool_guid: [u8; 16],
        device_guid: [u8; 16],
        device_index: u32,
        topology_generation: u64,
        roster: &[[u8; 16]],
        offset: u64,
    ) {
        let mut label = PoolLabelV1::new(pool_guid, device_guid, "topology-test");
        label.pool_state = PoolState::Active;
        label.device_index = device_index;
        label.device_count = roster.len() as u32;
        label.topology_generation = topology_generation;
        let layout = [0u8; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
        let label = seal_label_with_extensions(label, Some(&layout), Some(roster)).unwrap();
        let mut buf = vec![0u8; POOL_LABEL_SIZE];
        encode_label_with_extensions(&label, Some(&layout), Some(roster), &mut buf).unwrap();

        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .unwrap();
        file.set_len(2 * POOL_LABEL_SIZE as u64).unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&buf).unwrap();
        file.sync_all().unwrap();
    }

    fn write_complete_topology(
        paths: &[PathBuf],
        pool_guid: [u8; 16],
        roster: &[[u8; 16]],
        topology_generation: u64,
        offset: u64,
    ) {
        for (device_index, (path, device_guid)) in paths.iter().zip(roster).enumerate() {
            write_topology_label_at_offset(
                path,
                pool_guid,
                *device_guid,
                device_index as u32,
                topology_generation,
                roster,
                offset,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn write_lifecycle_topology_label_at_offset(
        path: &Path,
        pool_guid: [u8; 16],
        device_guid: [u8; 16],
        device_index: u32,
        topology_generation: u64,
        roster: &[[u8; 16]],
        lifecycle_sequence: u64,
        lifecycle_kind: PoolLifecycleKindV1,
        lifecycle_payload: &[u8],
        offset: u64,
    ) {
        let mut label = PoolLabelV1::new(pool_guid, device_guid, "topology-test");
        label.pool_state = PoolState::Active;
        label.device_index = device_index;
        label.device_count = roster.len() as u32;
        label.topology_generation = topology_generation;
        let layout = [0u8; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
        let lifecycle = PoolLifecycleRecordV1::new(
            lifecycle_sequence,
            topology_generation,
            lifecycle_kind,
            lifecycle_payload,
        )
        .unwrap();
        let label =
            seal_label_with_all_extensions(label, Some(&layout), Some(roster), Some(lifecycle))
                .unwrap();
        let mut buf = vec![0u8; POOL_LABEL_SIZE];
        encode_label_with_all_extensions(
            &label,
            Some(&layout),
            Some(roster),
            Some(lifecycle),
            &mut buf,
        )
        .unwrap();

        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .unwrap();
        file.set_len(2 * POOL_LABEL_SIZE as u64).unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&buf).unwrap();
        file.sync_all().unwrap();
    }

    fn write_complete_lifecycle_topology(
        paths: &[PathBuf],
        pool_guid: [u8; 16],
        roster: &[[u8; 16]],
        topology_generation: u64,
        lifecycle: (u64, PoolLifecycleKindV1, &[u8]),
        offset: u64,
    ) {
        let (lifecycle_sequence, lifecycle_kind, lifecycle_payload) = lifecycle;
        for (device_index, (path, device_guid)) in paths.iter().zip(roster).enumerate() {
            write_lifecycle_topology_label_at_offset(
                path,
                pool_guid,
                *device_guid,
                device_index as u32,
                topology_generation,
                roster,
                lifecycle_sequence,
                lifecycle_kind,
                lifecycle_payload,
                offset,
            );
        }
    }

    fn read_scanned_copies(paths: &[PathBuf]) -> Vec<(DeviceInfo, ScannedMemberLabels)> {
        paths
            .iter()
            .map(|path| {
                (
                    DeviceInfo::new(path.clone()),
                    PoolLabelReader::read_label_copies(path).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn complete_topology_partial_backup_staging_selects_old_roster() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..3)
            .map(|index| dir.path().join(format!("device-{index}")))
            .collect();
        let pool_guid = [0x31; 16];
        let old_roster = [[0x41; 16], [0x42; 16], [0x43; 16]];
        write_complete_topology(&paths, pool_guid, &old_roster, 7, 0);

        let reduced_roster = [old_roster[1], old_roster[2]];
        write_topology_label_at_offset(
            &paths[1],
            pool_guid,
            reduced_roster[0],
            0,
            8,
            &reduced_roster,
            POOL_LABEL_SIZE as u64,
        );

        let SelectedLabels { entries, offsets, .. } = scan_labels_with_offsets(&paths).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(offsets.len(), 3);
        assert!(paths.iter().all(|path| offsets.get(path) == Some(&0)));
        assert!(entries.iter().all(|entry| entry.has_tidefs_label));
        assert!(entries
            .iter()
            .all(|entry| entry.topology_generation == Some(7)));
        assert!(entries.iter().all(|entry| entry.device_count == Some(3)));
    }

    #[test]
    fn complete_topology_fully_staged_reduced_roster_excludes_stale_target() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..3)
            .map(|index| dir.path().join(format!("device-{index}")))
            .collect();
        let pool_guid = [0x51; 16];
        let old_roster = [[0x61; 16], [0x62; 16], [0x63; 16]];
        write_complete_topology(&paths, pool_guid, &old_roster, 11, 0);

        let survivor_paths = paths[1..].to_vec();
        let reduced_roster = [old_roster[1], old_roster[2]];
        write_complete_topology(
            &survivor_paths,
            pool_guid,
            &reduced_roster,
            12,
            POOL_LABEL_SIZE as u64,
        );

        let SelectedLabels { entries, offsets, .. } = scan_labels_with_offsets(&paths).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(offsets.len(), 2);
        assert!(!offsets.contains_key(&paths[0]));
        assert!(!entries[0].has_tidefs_label);
        assert_eq!(entries[0].pool_guid, None);
        assert_eq!(entries[0].device_guid, None);
        assert_eq!(
            entries[0].label_status,
            "TideFS label excluded from selected Pool topology"
        );
        assert_eq!(entries[0].device_path, paths[0]);
        for (index, entry) in entries[1..].iter().enumerate() {
            assert!(entry.has_tidefs_label);
            assert_eq!(offsets[&entry.device_path], POOL_LABEL_SIZE as u64);
            assert_eq!(entry.topology_generation, Some(12));
            assert_eq!(entry.device_count, Some(2));
            assert_eq!(entry.device_index, Some(index as u32));
            assert_eq!(entry.device_guid, Some(reduced_roster[index]));
        }
    }

    #[test]
    fn lifecycle_highest_complete_sequence_selects_clear_tombstone() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..2)
            .map(|index| dir.path().join(format!("lifecycle-device-{index}")))
            .collect();
        let pool_guid = [0x71; 16];
        let roster = [[0x81; 16], [0x82; 16]];
        write_complete_lifecycle_topology(
            &paths,
            pool_guid,
            &roster,
            13,
            (4, PoolLifecycleKindV1::DeviceRemoval, b"old-removal"),
            0,
        );
        write_complete_lifecycle_topology(
            &paths,
            pool_guid,
            &roster,
            13,
            (5, PoolLifecycleKindV1::Clear, b""),
            POOL_LABEL_SIZE as u64,
        );

        let scanned = read_scanned_copies(&paths);
        let selected = select_highest_complete_topology(&scanned).unwrap().unwrap();
        for path in &paths {
            let lifecycle = selected[path].lifecycle.as_ref().unwrap();
            assert_eq!(lifecycle.sequence, 5);
            assert_eq!(lifecycle.kind, PoolLifecycleKindV1::Clear);
            assert!(lifecycle.payload.is_empty());
        }
    }

    #[test]
    fn lifecycle_partial_higher_sequence_keeps_complete_predecessor() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..2)
            .map(|index| dir.path().join(format!("lifecycle-partial-{index}")))
            .collect();
        let pool_guid = [0x91; 16];
        let roster = [[0xA1; 16], [0xA2; 16]];
        write_complete_lifecycle_topology(
            &paths,
            pool_guid,
            &roster,
            17,
            (8, PoolLifecycleKindV1::DeviceReplacement, b"complete"),
            0,
        );
        write_lifecycle_topology_label_at_offset(
            &paths[0],
            pool_guid,
            roster[0],
            0,
            17,
            &roster,
            9,
            PoolLifecycleKindV1::DeviceReplacement,
            b"partial",
            POOL_LABEL_SIZE as u64,
        );

        let scanned = read_scanned_copies(&paths);
        let selected = select_highest_complete_topology(&scanned).unwrap().unwrap();
        for path in &paths {
            let lifecycle = selected[path].lifecycle.as_ref().unwrap();
            assert_eq!(lifecycle.sequence, 8);
            assert_eq!(lifecycle.payload, b"complete");
        }
    }

    #[test]
    fn lifecycle_same_sequence_conflict_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..2)
            .map(|index| dir.path().join(format!("lifecycle-conflict-{index}")))
            .collect();
        let pool_guid = [0xB1; 16];
        let roster = [[0xC1; 16], [0xC2; 16]];
        write_complete_lifecycle_topology(
            &paths,
            pool_guid,
            &roster,
            19,
            (12, PoolLifecycleKindV1::DeviceRemoval, b"first"),
            0,
        );
        write_complete_lifecycle_topology(
            &paths,
            pool_guid,
            &roster,
            19,
            (12, PoolLifecycleKindV1::DeviceReplacement, b"second"),
            POOL_LABEL_SIZE as u64,
        );

        let scanned = read_scanned_copies(&paths);
        let error = select_highest_complete_topology(&scanned).unwrap_err();
        assert!(error.to_string().contains("lifecycle sequence 12"));
    }

    #[test]
    fn lifecycle_checksum_corruption_is_a_label_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lifecycle-corrupt");
        let pool_guid = [0xD1; 16];
        let roster = [[0xE1; 16]];
        write_lifecycle_topology_label_at_offset(
            &path,
            pool_guid,
            roster[0],
            0,
            23,
            &roster,
            15,
            PoolLifecycleKindV1::DeviceRemoval,
            b"intent",
            0,
        );
        let lifecycle_offset = POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE;
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        file.seek(SeekFrom::Start(
            (lifecycle_offset + POOL_LABEL_LIFECYCLE_V1_HEADER_SIZE) as u64,
        ))
        .unwrap();
        file.write_all(&[0xFF]).unwrap();
        file.sync_all().unwrap();

        assert!(matches!(
            scan_labels(std::slice::from_ref(&path)),
            Err(ScanError::InvalidLabelExtension {
                path: member, offset: 0, error: LabelError::PoolLifecycleChecksumMismatch,
            }) if member == path
        ));
    }

    #[test]
    fn read_label_from_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("testdev");
        let label = make_test_label("mypool");
        write_label_to_file(&path, &label);

        let result = PoolLabelReader::read_label(&path).unwrap();
        assert!(result.is_some());
        let parsed = result.unwrap();
        assert_eq!(parsed.pool_guid, [0x11u8; 16]);
        assert_eq!(parsed.device_guid, [0x22u8; 16]);
        assert_eq!(parsed.pool_name_str(), "mypool");
    }

    #[test]
    fn read_label_copy1() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("testdev2");
        let label = make_test_label("secondcopy");

        // Write label at end of a 512 KiB file (label copy 1 position).
        let file_size = 512 * 1024;
        let offset = file_size - tidefs_types_pool_label_core::POOL_LABEL_SIZE as u64;
        write_label_at_offset(&path, &label, offset);

        let result = PoolLabelReader::read_label(&path).unwrap();
        assert!(result.is_some());
        assert_eq!(result.unwrap().pool_name_str(), "secondcopy");
    }

    #[test]
    fn read_label_no_magic_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nolabel");
        std::fs::write(&path, b"not a tidefs label at all, just random bytes here").unwrap();

        let result = PoolLabelReader::read_label(&path).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn read_label_corrupted_checksum_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("corrupt");
        let label = make_test_label("corrupt");
        write_label_to_file(&path, &label);

        // Corrupt a byte in the file.
        let mut data = std::fs::read(&path).unwrap();
        data[10] ^= 0xFF;
        std::fs::write(&path, &data).unwrap();

        let result = PoolLabelReader::read_label(&path).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn scan_device_with_label() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("labeled");
        let label = make_test_label("testpool");
        write_label_to_file(&path, &label);

        let mut info = DeviceInfo::new(path.clone());
        info.size_bytes = 4096;
        info.kind = DeviceKind::Hdd;

        let entry = PoolLabelReader::scan_device(&info);
        assert!(entry.has_tidefs_label);
        assert!(entry.label_valid);
        assert_eq!(entry.pool_name.as_deref(), Some("testpool"));
        assert_eq!(entry.pool_state, Some(PoolState::Active));
    }

    #[test]
    fn scan_device_no_label() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain");
        std::fs::write(&path, b"just a regular file").unwrap();

        let mut info = DeviceInfo::new(path.clone());
        info.kind = DeviceKind::Hdd;
        info.size_bytes = 100;

        let entry = PoolLabelReader::scan_device(&info);
        assert!(!entry.has_tidefs_label);
        assert!(!entry.label_valid);
        assert_eq!(entry.label_status, "no label");
    }

    // -- DeviceScanReport tests --

    #[test]
    fn empty_report() {
        let report = DeviceScanReport::new();
        assert_eq!(report.total_devices, 0);
        assert_eq!(report.labeled_devices, 0);
        assert!(report.devices.is_empty());
        assert!(report.errors.is_empty());
    }

    #[test]
    fn report_default_is_empty() {
        let report = DeviceScanReport::default();
        assert_eq!(report.total_devices, 0);
    }

    // -- DeviceEnumerator tests (unit-level) --

    #[test]
    fn device_info_new() {
        let info = DeviceInfo::new(PathBuf::from("/dev/sda"));
        assert_eq!(info.kernel_name, "sda");
        assert_eq!(info.kind, DeviceKind::Unknown);
        assert_eq!(info.size_bytes, 0);
        assert_eq!(info.device_backing, None);
        assert_eq!(info.discard_capability, DiscardCapability::Unknown);
    }

    #[test]
    fn discard_capability_only_supported_is_open() {
        assert!(DiscardCapability::Supported.is_supported());
        for capability in [
            DiscardCapability::Unsupported,
            DiscardCapability::Unknown,
            DiscardCapability::Refused,
            DiscardCapability::Ignored,
            DiscardCapability::Unverified,
        ] {
            assert!(!capability.is_supported(), "{capability:?}");
        }
    }

    #[test]
    fn probe_block_discard_capability_reads_sysfs_discard_max_bytes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("queue")).unwrap();
        let discard_max_bytes = dir.path().join("queue/discard_max_bytes");

        std::fs::write(&discard_max_bytes, b"4096\n").unwrap();
        assert_eq!(
            probe_block_discard_capability(dir.path()),
            DiscardCapability::Supported
        );

        std::fs::write(&discard_max_bytes, b"0\n").unwrap();
        assert_eq!(
            probe_block_discard_capability(dir.path()),
            DiscardCapability::Unsupported
        );

        std::fs::write(&discard_max_bytes, b"not-a-number\n").unwrap();
        assert_eq!(
            probe_block_discard_capability(dir.path()),
            DiscardCapability::Unknown
        );
    }

    #[test]
    fn probe_block_discard_capability_reads_parent_queue_for_partition() {
        let dir = tempfile::tempdir().unwrap();
        let device_dir = dir.path().join("vdb");
        let partition_dir = device_dir.join("vdb1");
        std::fs::create_dir_all(device_dir.join("queue")).unwrap();
        std::fs::create_dir_all(&partition_dir).unwrap();
        std::fs::write(partition_dir.join("partition"), b"1\n").unwrap();
        std::fs::write(device_dir.join("queue/discard_max_bytes"), b"4096\n").unwrap();

        assert_eq!(
            probe_block_discard_capability(&partition_dir),
            DiscardCapability::Supported
        );
    }

    #[test]
    fn sysfs_class_block_dir_resolves_stable_device_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let device_path = dir.path().join("vdb1");
        let by_id_dir = dir.path().join("disk/by-id");
        let stable_path = by_id_dir.join("tidefs-test-device");
        std::fs::write(&device_path, b"").unwrap();
        std::fs::create_dir_all(&by_id_dir).unwrap();
        std::os::unix::fs::symlink(&device_path, &stable_path).unwrap();

        assert_eq!(
            sysfs_class_block_dir(&stable_path),
            Some(PathBuf::from("/sys/class/block/vdb1"))
        );
    }

    #[test]
    fn probe_block_discard_capability_missing_sysfs_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            probe_block_discard_capability(dir.path()),
            DiscardCapability::Unknown
        );
    }

    #[test]
    fn sysfs_discard_read_errors_fail_closed() {
        let refused = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(
            sysfs_discard_read_error_capability(refused),
            DiscardCapability::Refused
        );

        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(
            sysfs_discard_read_error_capability(missing),
            DiscardCapability::Unknown
        );

        let invalid = std::io::Error::from(std::io::ErrorKind::InvalidData);
        assert_eq!(
            sysfs_discard_read_error_capability(invalid),
            DiscardCapability::Unknown
        );
    }

    #[test]
    fn regular_file_discard_capability_is_unverified() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("devfile");
        std::fs::write(&file_path, b"dev").unwrap();

        assert_eq!(
            discard_capability_for_backing(&file_path, PoolDeviceBacking::RegularFileDev),
            DiscardCapability::Unverified
        );
    }

    #[test]
    fn scan_labels_reports_regular_file_backing_as_unverified() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("devfile");
        std::fs::write(&file_path, b"not a label").unwrap();

        let entries = scan_labels(std::slice::from_ref(&file_path)).unwrap();

        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].device_backing,
            Some(PoolDeviceBacking::RegularFileDev)
        );
        assert_eq!(entries[0].discard_capability, DiscardCapability::Unverified);
    }

    // -- format_size tests --

    #[test]
    fn format_size_bytes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
    }

    #[test]
    fn format_size_kib() {
        assert_eq!(format_size(1024), "1.0 KiB");
        assert_eq!(format_size(2048), "2.0 KiB");
    }

    #[test]
    fn format_size_mib() {
        assert_eq!(format_size(1048576), "1.0 MiB");
    }

    #[test]
    fn format_size_gib() {
        assert_eq!(format_size(1073741824), "1.0 GiB");
    }

    // -- ScanError tests --

    #[test]
    fn scan_error_from_label_error() {
        let le = LabelError::BadMagic;
        let se: ScanError = le.into();
        assert!(matches!(se, ScanError::Label(LabelError::BadMagic)));
    }

    // -- PoolAssembler tests --

    fn make_labeled_entry(
        pool_guid: [u8; 16],
        device_guid: [u8; 16],
        device_index: u32,
        device_count: u32,
        topology_generation: u64,
        pool_name: &str,
        pool_state: PoolState,
    ) -> DeviceScanEntry {
        DeviceScanEntry {
            device_path: PathBuf::from(format!("/dev/test/disk{device_index}")),
            size_bytes: 1024 * 1024 * 1024,
            kind: DeviceKind::Hdd,
            device_backing: None,
            discard_capability: DiscardCapability::Unknown,
            model: None,
            serial: None,
            has_tidefs_label: true,
            pool_guid: Some(pool_guid),
            pool_name: Some(pool_name.to_string()),
            pool_state: Some(pool_state),
            device_guid: Some(device_guid),
            label_valid: true,
            label_status: format!("pool={pool_name} state={pool_state}"),
            device_index: Some(device_index),
            device_count: Some(device_count),
            topology_generation: Some(topology_generation),
            device_class: Some(DeviceClass::Hdd),
            device_capacity_bytes: Some(1024 * 1024 * 1024),
            device_health: Some(DeviceHealth::Online),
            device_read_errors: Some(0),
            device_write_errors: Some(0),
            device_checksum_errors: Some(0),
            redundancy_policy: Some(PoolRedundancyPolicy::replicated(1)),
            completed_evacuations: vec![],
        }
    }

    #[test]
    fn assemble_single_device_pool() {
        let pool_uuid = [0x11u8; 16];
        let entries = vec![make_labeled_entry(
            pool_uuid,
            [0x01u8; 16],
            0,
            1,
            1,
            "single",
            PoolState::Active,
        )];

        let config = PoolAssembler::assemble(&entries, None).unwrap();
        assert_eq!(config.pool_uuid, pool_uuid);
        assert_eq!(config.pool_name, "single");
        assert_eq!(config.device_count, 1);
        assert!(config.missing_indices.is_empty());
        assert!(config.is_complete());
        assert!(config.is_importable());
        assert_eq!(config.health, DeviceHealth::Online);
        assert_eq!(
            config.redundancy_policy,
            PoolRedundancyPolicy::replicated(1)
        );
        // Single device stays a Leaf; multi-device imports use PoolWideData.
        assert!(matches!(config.device_tree, DeviceType::Leaf { .. }));
    }

    #[test]
    fn assemble_three_device_replicated_policy_as_pool_wide_data() {
        let pool_uuid = [0x22u8; 16];
        let entries = vec![
            make_labeled_entry(
                pool_uuid,
                [0x01u8; 16],
                0,
                3,
                1,
                "datapool",
                PoolState::Active,
            ),
            make_labeled_entry(
                pool_uuid,
                [0x02u8; 16],
                1,
                3,
                1,
                "datapool",
                PoolState::Active,
            ),
            make_labeled_entry(
                pool_uuid,
                [0x03u8; 16],
                2,
                3,
                1,
                "datapool",
                PoolState::Active,
            ),
        ];

        let config = PoolAssembler::assemble(&entries, None).unwrap();
        assert_eq!(config.pool_name, "datapool");
        assert_eq!(config.device_count, 3);
        assert!(config.missing_indices.is_empty());
        assert_eq!(config.health, DeviceHealth::Online);

        match &config.device_tree {
            DeviceType::PoolWideData { children } => {
                assert_eq!(children.len(), 3);
                for (i, child) in children.iter().enumerate() {
                    if let DeviceType::Leaf { device_index, .. } = child {
                        assert_eq!(*device_index as usize, i);
                    } else {
                        panic!("expected Leaf child");
                    }
                }
            }
            _ => panic!("expected PoolWideData root for multi-device pool"),
        }
    }

    #[test]
    fn assemble_four_device_erasure_policy_as_pool_wide_data() {
        let pool_uuid = [0x33u8; 16];
        let entries: Vec<DeviceScanEntry> = (0..4u32)
            .map(|i| {
                let mut entry = make_labeled_entry(
                    pool_uuid,
                    [0x10u8 + (i as u8); 16],
                    i,
                    4,
                    1,
                    "erasurepool",
                    PoolState::Active,
                );
                entry.redundancy_policy = Some(PoolRedundancyPolicy::erasure(3, 1));
                entry
            })
            .collect();

        let config = PoolAssembler::assemble(&entries, None).unwrap();
        assert_eq!(config.pool_name, "erasurepool");
        assert_eq!(config.device_count, 4);
        assert!(config.missing_indices.is_empty());
        assert_eq!(config.health, DeviceHealth::Online);
        assert_eq!(
            config.redundancy_policy,
            PoolRedundancyPolicy::erasure(3, 1)
        );
        assert!(matches!(
            config.device_tree,
            DeviceType::PoolWideData { .. }
        ));
    }

    #[test]
    fn assemble_with_specific_pool_uuid() {
        let pool_a = [0xAAu8; 16];
        let pool_b = [0xBBu8; 16];

        let entries = vec![
            make_labeled_entry(pool_a, [0x01u8; 16], 0, 1, 1, "poolA", PoolState::Active),
            make_labeled_entry(pool_b, [0x02u8; 16], 0, 1, 1, "poolB", PoolState::Active),
        ];

        let config = PoolAssembler::assemble(&entries, Some(pool_a)).unwrap();
        assert_eq!(config.pool_name, "poolA");

        let config = PoolAssembler::assemble(&entries, Some(pool_b)).unwrap();
        assert_eq!(config.pool_name, "poolB");
    }

    #[test]
    fn assemble_rejects_multiple_pools_without_uuid() {
        let pool_a = [0xAAu8; 16];
        let pool_b = [0xBBu8; 16];

        let entries = vec![
            make_labeled_entry(pool_a, [0x01u8; 16], 0, 1, 1, "poolA", PoolState::Active),
            make_labeled_entry(pool_b, [0x02u8; 16], 0, 1, 1, "poolB", PoolState::Active),
        ];

        let result = PoolAssembler::assemble(&entries, None);
        assert!(result.is_err());
        match result.unwrap_err() {
            AssemblyError::MultiplePools { .. } => {}
            e => panic!("expected MultiplePools, got {e:?}"),
        }
    }

    #[test]
    fn assemble_rejects_repeated_indices_and_guids_independently() {
        let pool = [0x44; 16];
        let first = make_labeled_entry(pool, [1; 16], 0, 2, 1, "pair", PoolState::Exported);
        let second = make_labeled_entry(pool, [2; 16], 1, 2, 1, "pair", PoolState::Exported);
        let mut repeated_index = second.clone();
        repeated_index.device_index = first.device_index;
        let mut repeated_guid = second;
        repeated_guid.device_guid = first.device_guid;
        assert!(matches!(
            PoolAssembler::assemble(&[first.clone(), repeated_index], None),
            Err(AssemblyError::DuplicateMemberIndex { index: 0, .. })
        ));
        assert!(matches!(
            PoolAssembler::assemble(&[first, repeated_guid], None),
            Err(AssemblyError::DuplicateMemberGuid { .. })
        ));
    }

    #[test]
    fn assemble_detects_missing_device() {
        let pool_uuid = [0x44u8; 16];
        // Expect 3 devices, but only provide 2.
        let entries = vec![
            make_labeled_entry(
                pool_uuid,
                [0x01u8; 16],
                0,
                3,
                1,
                "degraded",
                PoolState::Active,
            ),
            make_labeled_entry(
                pool_uuid,
                [0x02u8; 16],
                2,
                3,
                1,
                "degraded",
                PoolState::Active,
            ),
        ];

        let config = PoolAssembler::assemble(&entries, None).unwrap();
        assert_eq!(config.device_count, 3);
        assert!(!config.is_complete());
        assert_eq!(config.missing_indices, vec![1]);
        assert_eq!(config.health, DeviceHealth::Degraded);
    }

    #[test]
    fn assemble_rejects_topology_mismatch() {
        let pool_uuid = [0x55u8; 16];
        let entries = vec![
            make_labeled_entry(
                pool_uuid,
                [0x01u8; 16],
                0,
                2,
                1,
                "splitbrain",
                PoolState::Active,
            ),
            make_labeled_entry(
                pool_uuid,
                [0x02u8; 16],
                1,
                2,
                2, // different generation
                "splitbrain",
                PoolState::Active,
            ),
        ];

        let result = PoolAssembler::assemble(&entries, None);
        assert!(result.is_err());
        match result.unwrap_err() {
            AssemblyError::TopologyMismatch { .. } => {}
            e => panic!("expected TopologyMismatch, got {e:?}"),
        }
    }

    #[test]
    fn assemble_rejects_member_count_mismatch() {
        let pool_uuid = [0x66u8; 16];
        let entries = vec![
            make_labeled_entry(
                pool_uuid,
                [0x01u8; 16],
                0,
                3,
                1,
                "miscount",
                PoolState::Active,
            ),
            make_labeled_entry(
                pool_uuid,
                [0x02u8; 16],
                1,
                2,
                1, // different count
                "miscount",
                PoolState::Active,
            ),
        ];

        let result = PoolAssembler::assemble(&entries, None);
        assert!(result.is_err());
        match result.unwrap_err() {
            AssemblyError::MemberCountMismatch { .. } => {}
            e => panic!("expected MemberCountMismatch, got {e:?}"),
        }
    }

    #[test]
    fn assemble_rejects_redundancy_policy_mismatch() {
        let pool_uuid = [0x67u8; 16];
        let mut entries = vec![
            make_labeled_entry(
                pool_uuid,
                [0x01u8; 16],
                0,
                2,
                1,
                "policy-split",
                PoolState::Active,
            ),
            make_labeled_entry(
                pool_uuid,
                [0x02u8; 16],
                1,
                2,
                1,
                "policy-split",
                PoolState::Active,
            ),
        ];
        entries[0].redundancy_policy = Some(PoolRedundancyPolicy::replicated(2));
        entries[1].redundancy_policy = Some(PoolRedundancyPolicy::erasure(1, 1));

        let result = PoolAssembler::assemble(&entries, None);
        assert!(result.is_err());
        match result.unwrap_err() {
            AssemblyError::RedundancyPolicyMismatch {
                expected, found, ..
            } => {
                assert_eq!(expected, PoolRedundancyPolicy::replicated(2));
                assert_eq!(found, PoolRedundancyPolicy::erasure(1, 1));
            }
            e => panic!("expected RedundancyPolicyMismatch, got {e:?}"),
        }
    }

    #[test]
    fn assemble_rejects_destroyed_pool() {
        let pool_uuid = [0x77u8; 16];
        let entries = vec![make_labeled_entry(
            pool_uuid,
            [0x01u8; 16],
            0,
            1,
            1,
            "deadpool",
            PoolState::Destroyed,
        )];

        let result = PoolAssembler::assemble(&entries, None);
        assert!(result.is_err());
        match result.unwrap_err() {
            AssemblyError::PoolDestroyed => {}
            e => panic!("expected PoolDestroyed, got {e:?}"),
        }
    }

    #[test]
    fn assemble_no_labeled_devices() {
        let entries = vec![DeviceScanEntry {
            device_path: PathBuf::from("/dev/sda"),
            size_bytes: 0,
            kind: DeviceKind::Hdd,
            device_backing: None,
            discard_capability: DiscardCapability::Unknown,
            model: None,
            serial: None,
            has_tidefs_label: false,
            pool_guid: None,
            pool_name: None,
            pool_state: None,
            device_guid: None,
            label_valid: false,
            label_status: "no label".to_string(),
            device_index: None,
            device_count: None,
            topology_generation: None,
            device_class: None,
            device_capacity_bytes: None,
            device_health: None,
            device_read_errors: None,
            device_write_errors: None,
            device_checksum_errors: None,
            redundancy_policy: None,
            completed_evacuations: vec![],
        }];

        let result = PoolAssembler::assemble(&entries, None);
        assert!(result.is_err());
        match result.unwrap_err() {
            AssemblyError::NoLabeledDevices => {}
            e => panic!("expected NoLabeledDevices, got {e:?}"),
        }
    }

    #[test]
    fn assemble_exported_pool_importable() {
        let pool_uuid = [0x88u8; 16];
        let entries = vec![make_labeled_entry(
            pool_uuid,
            [0x01u8; 16],
            0,
            1,
            1,
            "exported",
            PoolState::Exported,
        )];

        let config = PoolAssembler::assemble(&entries, None).unwrap();
        assert!(config.is_importable());
        assert_eq!(config.state, PoolState::Exported);
    }

    #[test]
    fn device_health_display() {
        assert_eq!(format!("{}", DeviceHealth::Online), "ONLINE");
        assert_eq!(format!("{}", DeviceHealth::Degraded), "DEGRADED");
        assert_eq!(format!("{}", DeviceHealth::Faulted), "FAULTED");
        assert_eq!(format!("{}", DeviceHealth::Offline), "OFFLINE");
    }

    #[test]
    fn device_health_from_label() {
        assert_eq!(DeviceHealth::from_label_health(0), DeviceHealth::Online);
        assert_eq!(DeviceHealth::from_label_health(1), DeviceHealth::Degraded);
        assert_eq!(DeviceHealth::from_label_health(2), DeviceHealth::Faulted);
        assert_eq!(
            DeviceHealth::from_label_health(DEVICE_HEALTH_ADMIN_OFFLINE),
            DeviceHealth::Offline
        );
        assert_eq!(
            DeviceHealth::from_label_health(DEVICE_HEALTH_ADMIN_OFFLINE | 1),
            DeviceHealth::Offline
        );
        assert_eq!(
            DeviceHealth::Offline.to_label_health(),
            DEVICE_HEALTH_ADMIN_OFFLINE
        );
        // Unknown values default to Online.
        assert_eq!(DeviceHealth::from_label_health(99), DeviceHealth::Online);
    }

    #[test]
    fn device_health_is_operational() {
        assert!(DeviceHealth::Online.is_operational());
        assert!(DeviceHealth::Degraded.is_operational());
        assert!(!DeviceHealth::Faulted.is_operational());
        assert!(!DeviceHealth::Offline.is_operational());
    }

    #[test]
    fn pool_config_is_importable() {
        let pool_uuid = [0x99u8; 16];
        let entries = vec![make_labeled_entry(
            pool_uuid,
            [0x01u8; 16],
            0,
            1,
            1,
            "ok",
            PoolState::Active,
        )];
        let config = PoolAssembler::assemble(&entries, None).unwrap();
        assert!(config.is_importable());
    }

    #[test]
    fn pool_not_found() {
        let pool_uuid = [0xAAu8; 16];
        let entries = vec![make_labeled_entry(
            pool_uuid,
            [0x01u8; 16],
            0,
            1,
            1,
            "present",
            PoolState::Active,
        )];

        let missing = [0xFFu8; 16];
        let result = PoolAssembler::assemble(&entries, Some(missing));
        assert!(result.is_err());
        match result.unwrap_err() {
            AssemblyError::PoolNotFound { pool_uuid } => {
                assert_eq!(pool_uuid, missing);
            }
            e => panic!("expected PoolNotFound, got {e:?}"),
        }
    }

    #[test]
    fn assembly_error_display() {
        let err = AssemblyError::NoLabeledDevices;
        assert_eq!(format!("{err}"), "no devices with valid TideFS labels");

        let err = AssemblyError::PoolDestroyed;
        assert_eq!(format!("{err}"), "pool is destroyed");

        let err = AssemblyError::MissingDevices {
            expected: 3,
            found: 2,
            missing: vec![1],
        };
        assert!(format!("{err}").contains("missing devices"));
        assert!(format!("{err}").contains("expected 3"));
        assert!(format!("{err}").contains("found 2"));
    }

    fn make_single_device_config() -> PoolConfig {
        PoolConfig {
            pool_uuid: [0x11u8; 16],
            pool_name: "testpool".to_string(),
            redundancy_policy: tidefs_types_pool_label_core::PoolRedundancyPolicy::replicated(1),
            device_tree: DeviceType::Leaf {
                device_path: PathBuf::from("/dev/test/disk0"),
                device_guid: [0x01u8; 16],
                device_index: 0,
                capacity_bytes: 1024 * 1024 * 1024,
                device_class: DeviceClass::Hdd,
                health: DeviceHealth::Online,
                read_errors: 0,
                write_errors: 0,
                checksum_errors: 0,
            },
            health: DeviceHealth::Online,
            state: PoolState::Active,
            total_capacity_bytes: 1024 * 1024 * 1024,
            allocated_bytes: 0,
            feature_flags: 0,
            topology_generation: 1,
            device_count: 1,
            missing_indices: vec![],
            removing_device_indices: vec![],
            completed_evacuations: vec![],
        }
    }

    #[test]
    fn pool_labels_gate_administrative_offline_state_on_every_member() {
        let mut config = make_single_device_config();
        config.device_tree = DeviceType::PoolWideData {
            children: vec![
                DeviceType::Leaf {
                    device_path: PathBuf::from("/dev/test/disk0"),
                    device_guid: [0x01; 16],
                    device_index: 0,
                    capacity_bytes: 1024 * 1024 * 1024,
                    device_class: DeviceClass::Hdd,
                    health: DeviceHealth::Offline,
                    read_errors: 0,
                    write_errors: 0,
                    checksum_errors: 0,
                },
                DeviceType::Leaf {
                    device_path: PathBuf::from("/dev/test/disk1"),
                    device_guid: [0x02; 16],
                    device_index: 1,
                    capacity_bytes: 1024 * 1024 * 1024,
                    device_class: DeviceClass::Hdd,
                    health: DeviceHealth::Online,
                    read_errors: 0,
                    write_errors: 0,
                    checksum_errors: 0,
                },
            ],
        };
        config.device_count = 2;

        let labels = config.to_labels();
        assert_eq!(labels.len(), 2);
        assert!(labels.iter().all(|label| {
            label.features_incompat & features::DEVICE_ADMIN_OFFLINE_INCOMPAT != 0
        }));
        assert_eq!(labels[0].device_health, DEVICE_HEALTH_ADMIN_OFFLINE);
        assert_eq!(labels[1].device_health, 0);
    }

    #[test]
    fn pool_config_completed_evacuations_serde_roundtrip_and_default() {
        let mut config = make_single_device_config();
        let evacuation = CompletedEvacuation {
            target_device_guid: [0xEEu8; 16],
            topology_generation: 2,
            receipt_digest: [0xD0u8; 32],
            receipt_id: 7,
        };
        config.completed_evacuations.push(evacuation.clone());

        let encoded = serde_json::to_value(&config).unwrap();
        let decoded: PoolConfig = serde_json::from_value(encoded.clone()).unwrap();
        assert_eq!(decoded.completed_evacuations, vec![evacuation]);

        let mut legacy_encoded = encoded;
        legacy_encoded
            .as_object_mut()
            .unwrap()
            .remove("completed_evacuations");
        let legacy_decoded: PoolConfig = serde_json::from_value(legacy_encoded).unwrap();
        assert!(legacy_decoded.completed_evacuations.is_empty());
    }

    // -- Label round-trip property test --

    /// Build a PoolConfig -> generate labels -> write to files ->
    /// scan -> reconstruct -> assert key fields match the original.
    #[test]
    fn label_roundtrip_single_device() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");

        let tree = DeviceType::Leaf {
            device_path: dev_path.clone(),
            device_guid: [0x01u8; 16],
            device_index: 0,
            capacity_bytes: 1024 * 1024 * 1024,
            device_class: DeviceClass::Hdd,
            health: DeviceHealth::Online,
            read_errors: 0,
            write_errors: 0,
            checksum_errors: 0,
        };
        let evacuation = CompletedEvacuation {
            target_device_guid: [0xEEu8; 16],
            topology_generation: 7,
            receipt_digest: [0x5Au8; 32],
            receipt_id: 41,
        };
        let original = PoolConfig {
            pool_uuid: [0xABu8; 16],
            pool_name: "roundtrip".to_string(),
            redundancy_policy: tidefs_types_pool_label_core::PoolRedundancyPolicy::replicated(1),
            device_tree: tree,
            health: DeviceHealth::Online,
            state: PoolState::Exported,
            total_capacity_bytes: 1024 * 1024 * 1024,
            allocated_bytes: 0,
            feature_flags: 0,
            topology_generation: 7,
            device_count: 1,
            missing_indices: vec![],
            removing_device_indices: vec![],
            completed_evacuations: vec![evacuation.clone()],
        };

        // 1. Generate labels from the config.
        let labels = original.to_labels();
        assert_eq!(labels.len(), 1);
        assert_eq!(labels[0].pool_guid, [0xABu8; 16]);
        assert_eq!(labels[0].pool_name_str(), "roundtrip");
        assert_eq!(labels[0].pool_state, PoolState::Exported);
        assert_eq!(labels[0].topology_generation, 7);

        // 2. Write the label through the pool-scan writer so completed
        // evacuation evidence is persisted in the label extension.
        let file_size = (POOL_LABEL_SIZE * 2) as u64;
        let f = std::fs::File::create(&dev_path).unwrap();
        f.set_len(file_size).unwrap();
        let scan_cfg = PoolScanConfig::new(vec![dev_path.clone()]);
        let mut sizes = BTreeMap::new();
        sizes.insert(0, file_size);
        PoolLabelWriter::new(scan_cfg)
            .write_pool_labels(&original, Some(&sizes))
            .unwrap();

        // 3. Scan labels from device files.
        let entries = scan_labels(&[dev_path.clone()]).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].has_tidefs_label);
        assert!(entries[0].label_valid);
        assert_eq!(entries[0].pool_guid, Some([0xABu8; 16]));
        assert_eq!(entries[0].completed_evacuations, vec![evacuation.clone()]);

        // 4. Reconstruct PoolConfig.
        let reconstructed = PoolAssembler::assemble(&entries, None).unwrap();

        // 5. Assert key fields match the original.
        assert_eq!(reconstructed.pool_uuid, original.pool_uuid);
        assert_eq!(reconstructed.pool_name, original.pool_name);
        assert_eq!(reconstructed.state, original.state);
        assert_eq!(reconstructed.health, original.health);
        assert_eq!(reconstructed.device_count, original.device_count);
        assert_eq!(
            reconstructed.topology_generation,
            original.topology_generation
        );
        assert!(reconstructed.missing_indices.is_empty());
        assert_eq!(reconstructed.completed_evacuations, vec![evacuation]);
    }

    #[test]
    fn label_roundtrip_three_device_mirror() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = dir.path().join("device0");
        let dev1 = dir.path().join("vdev1");
        let dev2 = dir.path().join("vdev2");

        let leaf0 = DeviceType::Leaf {
            device_path: dev0.clone(),
            device_guid: [0x01u8; 16],
            device_index: 0,
            capacity_bytes: 500 * 1024 * 1024,
            device_class: DeviceClass::Hdd,
            health: DeviceHealth::Online,
            read_errors: 0,
            write_errors: 0,
            checksum_errors: 0,
        };
        let leaf1 = DeviceType::Leaf {
            device_path: dev1.clone(),
            device_guid: [0x02u8; 16],
            device_index: 1,
            capacity_bytes: 500 * 1024 * 1024,
            device_class: DeviceClass::Hdd,
            health: DeviceHealth::Online,
            read_errors: 0,
            write_errors: 0,
            checksum_errors: 0,
        };
        let leaf2 = DeviceType::Leaf {
            device_path: dev2.clone(),
            device_guid: [0x03u8; 16],
            device_index: 2,
            capacity_bytes: 500 * 1024 * 1024,
            device_class: DeviceClass::Hdd,
            health: DeviceHealth::Degraded,
            read_errors: 5,
            write_errors: 0,
            checksum_errors: 1,
        };
        let tree = DeviceType::Mirror {
            children: vec![leaf0, leaf1, leaf2],
        };
        let original = PoolConfig {
            pool_uuid: [0xCDu8; 16],
            pool_name: "mirrorpool".to_string(),
            redundancy_policy: tidefs_types_pool_label_core::PoolRedundancyPolicy::replicated(1),
            device_tree: tree,
            health: DeviceHealth::Degraded,
            state: PoolState::Active,
            total_capacity_bytes: 1500 * 1024 * 1024,
            allocated_bytes: 0,
            feature_flags: 0,
            topology_generation: 3,
            device_count: 3,
            missing_indices: vec![],
            removing_device_indices: vec![],
            completed_evacuations: vec![],
        };

        // Generate labels and write each to its corresponding device file.
        let labels = original.to_labels();
        assert_eq!(labels.len(), 3);

        // Verify per-device fields in generated labels.
        assert_eq!(labels[0].device_index, 0);
        assert_eq!(labels[1].device_index, 1);
        assert_eq!(labels[2].device_index, 2);
        // Third device has degraded health.
        assert_eq!(
            labels[2].device_health,
            DeviceHealth::Degraded.to_label_health()
        );
        assert_eq!(labels[2].device_read_errors, 5);
        assert_eq!(labels[2].device_checksum_errors, 1);

        // Write labels to device files.
        let device_paths = [dev0.clone(), dev1.clone(), dev2.clone()];
        for (i, label) in labels.iter().enumerate() {
            let sealed = seal_label(label.clone()).unwrap();
            let mut buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
            encode_label(&sealed, &mut buf).unwrap();
            std::fs::write(&device_paths[i], buf).unwrap();
        }

        // Scan and reconstruct.
        let entries = scan_labels(&device_paths).unwrap();
        assert_eq!(entries.len(), 3);
        let reconstructed = PoolAssembler::assemble(&entries, None).unwrap();

        assert_eq!(reconstructed.pool_uuid, original.pool_uuid);
        assert_eq!(reconstructed.pool_name, original.pool_name);
        assert_eq!(reconstructed.device_count, 3);
        assert_eq!(reconstructed.topology_generation, 3);
        assert!(reconstructed.health.is_operational());
        assert!(reconstructed.missing_indices.is_empty());
    }

    // -- device_capacity_bytes tests --

    #[test]
    fn device_capacity_bytes_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("testfile");
        let expected_size: u64 = 4096;
        {
            let f = std::fs::File::create(&file_path).unwrap();
            f.set_len(expected_size).unwrap();
        }
        let size = device_capacity_bytes(&file_path).unwrap();
        assert_eq!(size, expected_size);
        assert_eq!(
            classify_pool_device_backing(&file_path).unwrap(),
            PoolDeviceBacking::RegularFileDev
        );
    }

    #[test]
    fn device_capacity_bytes_nonexistent() {
        let result = device_capacity_bytes(&PathBuf::from("/nonexistent/path/for/testing"));
        assert!(result.is_err());
    }

    #[test]
    fn device_capacity_bytes_rejects_directory() {
        let dir = tempfile::tempdir().unwrap();
        let result = device_capacity_bytes(dir.path());
        assert!(result.is_err());

        let err = classify_pool_device_backing(dir.path()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("directory"));
    }

    #[test]
    fn device_capacity_bytes_block_device_zero_fallback() {
        // In the unit-test environment, a regular file is not a block
        // device, so this path exercises the regular-file branch for
        // coverage.  Block-device validation is covered by the QEMU
        // child issue #6065.
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("zerofile");
        std::fs::write(&file_path, b"").unwrap();
        let size = device_capacity_bytes(&file_path).unwrap();
        assert_eq!(size, 0);
    }
}
