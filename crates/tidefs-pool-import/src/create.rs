// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Pool creation: initialize byte-addressable pool devices with TideFS labels,
//! superblock data, and an initial committed root.
//!
//! This is the bootstrap path that writes the initial on-disk structures
//! needed to make a pool importable.  Each device receives dual-copy
//! BLAKE3-verified pool labels (at offset 0 and at the end of the device)
//! plus an initial committed-root region so that pool import can locate
//! a valid starting epoch.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{flock, open, openat, FlockOperation, Mode, OFlags};
use rustix::io::Errno;
use tidefs_commit_group::{
    seal_commit_hash, CommitGroupId, CommitGroupWriter, CommittedRootBlock, RootPointer,
};
use tidefs_encryption::StoreKey;
use tidefs_local_object_store::encrypt::PoolEncryptionKey;
use tidefs_local_object_store::device_layout::{
    decode_device_layout_v1, encode_device_layout_v1, DeviceLayoutPolicy, DeviceLayoutV1,
    MIN_SEGMENT_SIZE_BYTES,
};
use tidefs_local_object_store::pool::{
    bootstrap_labelled_pool, preflight_labelled_pool_bootstrap, PoolBootstrapConfig,
    PoolBootstrapMember,
};
use tidefs_local_object_store::{
    DeviceBacking, EncryptionConfig as StoreEncryptionConfig, StoreEncryptionKey, StoreError,
};
use tidefs_pool_scan::PoolDeviceBacking;
use tidefs_types_pool_label_core::{
    decode_device_layout_v1_bytes, decode_label, encode_label_with_device_layout,
    encode_vcrl_ledger_into, pool_guid_to_uuid32, seal_label_with_device_layout, vcrl_required_len,
    DeviceLayoutV1Bytes, LabelError, PoolLabelV1, PoolState, VcrlEntry,
    POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE, POOL_LABEL_SIZE, POOL_LABEL_V1_MAX_MEMBERS,
    POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE, POOL_NAME_MAX,
};

use crate::committed_root::{
    encode_commit_record_region, CommittedRoot, ParsedCommitRecord, COMMIT_RECORD_REGION_MAX,
    COMMIT_RECORD_REGION_OFFSET,
};
use tidefs_auth::local_only::LocalOnlyGuard;

/// Pool-wide redundancy policy accepted by pool creation.
pub use tidefs_types_pool_label_core::PoolRedundancyPolicy as RedundancyPolicy;

const LABEL_AND_COMMIT_MIN_DEVICE_BYTES: u64 =
    (2 * POOL_LABEL_SIZE as u64) + COMMIT_RECORD_REGION_OFFSET + COMMIT_RECORD_REGION_MAX;
const STORE_MIN_DEVICE_BYTES: u64 =
    tidefs_local_object_store::LocalObjectStore::minimum_block_device_capacity();
const MIN_DEVICE_BYTES: u64 = if LABEL_AND_COMMIT_MIN_DEVICE_BYTES > STORE_MIN_DEVICE_BYTES {
    if LABEL_AND_COMMIT_MIN_DEVICE_BYTES > MIN_SEGMENT_SIZE_BYTES {
        LABEL_AND_COMMIT_MIN_DEVICE_BYTES
    } else {
        MIN_SEGMENT_SIZE_BYTES
    }
} else if STORE_MIN_DEVICE_BYTES > MIN_SEGMENT_SIZE_BYTES {
    STORE_MIN_DEVICE_BYTES
} else {
    MIN_SEGMENT_SIZE_BYTES
};
const INITIAL_ROOT_INO: u64 = 1;
const INITIAL_TXG: u64 = 1;
const INITIAL_SYSTEM_AREA_BLOCK_SIZE: u64 = 4096;
const INITIAL_SYSTEM_AREA_BLOCKS: u64 = 4;
const INITIAL_SYSTEM_AREA_SIZE: u64 = INITIAL_SYSTEM_AREA_BLOCK_SIZE * INITIAL_SYSTEM_AREA_BLOCKS;
const INITIAL_SYSTEM_AREA_OFFSET: u64 =
    COMMIT_RECORD_REGION_OFFSET + COMMIT_RECORD_REGION_MAX - INITIAL_SYSTEM_AREA_SIZE;
const INITIAL_STATE_AREA_OFFSET: u64 = INITIAL_SYSTEM_AREA_OFFSET + INITIAL_SYSTEM_AREA_SIZE;
const INITIAL_VCRP_RECORD_SIZE: usize = 96;
const INITIAL_VCRP_HEADER_SIZE: usize = 64;
const INITIAL_VCRP_HASH_OFFSET: usize = 64;

// ---------------------------------------------------------------------------
// PoolCreateConfig
// ---------------------------------------------------------------------------

/// Configuration for creating a new TideFS pool.
#[derive(Clone, Debug)]
pub struct PoolCreateConfig {
    /// Human-readable pool name (max 255 bytes UTF-8).
    pub pool_name: String,
    /// Pool GUID (UUID v4).  Auto-generated from `/dev/urandom` when `None`.
    pub pool_guid: Option<[u8; 16]>,
    /// Redundancy policy for the pool.
    pub redundancy: RedundancyPolicy,
    /// When `Some`, mark the pool as encrypted and use this key
    /// for all stored data.  The key must be obtained from a
    /// [`PoolEncryptionKeyLease`] issued via a [`PoolEncryptionSecretHandle`].
    ///
    /// When `None`, the pool is created unencrypted (plaintext).
    ///
    /// [`PoolEncryptionKeyLease`]: tidefs_encryption::PoolEncryptionKeyLease
    /// [`PoolEncryptionSecretHandle`]: tidefs_encryption::PoolEncryptionSecretHandle
    pub encryption_key: Option<StoreKey>,
    /// When true, set CLUSTER_POOL_INCOMPAT and CLUSTER_POOL_COMPAT feature
    /// flags so pool labels advertise clustered operation.
    pub clustered: bool,
}

// ---------------------------------------------------------------------------
// PoolCreateOutcome
// ---------------------------------------------------------------------------

/// Outcome of a successful pool creation.
#[derive(Clone, Debug)]
pub struct PoolCreateOutcome {
    /// Pool GUID assigned to the pool.
    pub pool_guid: [u8; 16],
    /// Pool name.
    pub pool_name: String,
    /// Number of devices in the pool.
    pub device_count: u32,
    /// Pool-wide redundancy policy persisted in every pool label.
    pub redundancy: RedundancyPolicy,
    /// Pool operational state after creation.
    pub state: PoolState,
    /// Whether the pool was created with per-object encryption enabled.
    pub encrypted: bool,
    /// Per-device GUIDs assigned during label creation (one per device).
    pub device_guids: Vec<[u8; 16]>,
    /// Explicit backing media accepted for each created device.
    pub device_backings: Vec<PoolDeviceBacking>,
    /// Hex key fingerprint (first 8 bytes of BLAKE3 keyed hash of the
    /// encryption key) for operator verification.  `None` when unencrypted.
    pub encryption_key_fingerprint: Option<String>,
    /// The initial committed root (epoch 1, empty dirty set).
    pub committed_root: CommittedRoot,
}

// ---------------------------------------------------------------------------
// CreateError
// ---------------------------------------------------------------------------

/// Errors that can occur during pool creation.
#[derive(Debug)]
pub enum CreateError {
    /// A device path could not be opened.
    DeviceOpen {
        /// Device path that failed to open.
        device_path: PathBuf,
        /// OS-level error description.
        msg: String,
    },
    /// Nonblocking acquisition found a member lock; the holder is unknown.
    DeviceLockBusy { device_path: PathBuf },
    /// Lock acquisition failed for a reason other than contention.
    DeviceLockFailed {
        device_path: PathBuf,
        source: std::io::Error,
    },
    /// Device is too small to hold a pool (needs room for two labels and
    /// the commit-record region).
    DeviceTooSmall {
        /// Device path.
        device_path: PathBuf,
        /// Capacity in bytes of the device.
        capacity_bytes: u64,
        /// Minimum required capacity in bytes.
        required_bytes: u64,
    },
    /// Device already has a valid pool label whose pool GUID differs from
    /// the one being created.
    DeviceAlreadyLabeled {
        /// Device path.
        device_path: PathBuf,
        /// Existing pool GUID found on the device.
        existing_pool_guid: [u8; 16],
    },
    /// An I/O error occurred during reads or writes.
    Io {
        /// Device path, if known.
        device_path: Option<PathBuf>,
        /// Error description.
        msg: String,
    },
    /// Label encoding or sealing error.
    Label(LabelError),
    /// The requested UTF-8 Pool name cannot fit in the label unchanged.
    NameTooLong { byte_length: usize },
    /// Existing media cannot be proven to be blank or one exact fresh retry.
    AmbiguousMedia {
        /// Device path whose current state was refused.
        device_path: PathBuf,
        /// Exact reason the state is not safe to continue.
        reason: String,
    },
    /// Creation could not assign a unique placement replay key to this member.
    ReplayKeyConflict {
        device_path: PathBuf,
        reason: &'static str,
    },
    /// Pool-owned object-store bootstrap rejected the media.
    Store(StoreError),
    /// Envelope publication failed before any member initialization. An
    /// exclusively created envelope is left in place for inspection.
    EnvelopePublication {
        path: PathBuf,
        created_by_attempt: bool,
        source: std::io::Error,
    },
    /// Member initialization failed after entering the write phase. The
    /// attempted UUID identifies the operation, not a confirmed usable Pool.
    MemberInitializationUnconfirmed {
        pool_guid: [u8; 16],
        source: Box<CreateError>,
    },
    /// No devices were specified.
    NoDevices,
    /// The requested redundancy policy cannot be satisfied by the device set.
    InvalidRedundancyPolicy {
        /// Requested policy.
        policy: RedundancyPolicy,
        /// Number of byte-addressable devices supplied.
        device_count: u32,
        /// Human-readable reason.
        reason: String,
    },
    /// Caller is not in a local process context -- privileged operation refused.
    NotLocal {
        operation: &'static str,
        reason: String,
    },
}

impl std::fmt::Display for CreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DeviceOpen { device_path, msg } => {
                write!(f, "failed to open device {}: {msg}", device_path.display())
            }
            Self::DeviceLockBusy { device_path } => {
                write!(f, "device {} is locked by another holder", device_path.display())
            }
            Self::DeviceLockFailed { device_path, source } => {
                write!(f, "failed to lock device {}: {source}", device_path.display())
            }
            Self::DeviceTooSmall {
                device_path,
                capacity_bytes,
                required_bytes,
            } => {
                write!(
                    f,
                    "device {} is too small: {capacity_bytes} bytes, {required_bytes} required",
                    device_path.display()
                )
            }
            Self::DeviceAlreadyLabeled {
                device_path,
                existing_pool_guid,
            } => {
                write!(
                    f,
                    "device {} already labeled with pool {existing_pool_guid:02x?}",
                    device_path.display()
                )
            }
            Self::Io { device_path, msg } => {
                if let Some(p) = device_path {
                    write!(f, "I/O error on {}: {msg}", p.display())
                } else {
                    write!(f, "I/O error: {msg}")
                }
            }
            Self::Label(e) => write!(f, "label error: {e}"),
            Self::NameTooLong { byte_length } => write!(
                f,
                "pool name has {byte_length} bytes; maximum is {POOL_NAME_MAX} bytes",
            ),
            Self::AmbiguousMedia {
                device_path,
                reason,
            } => write!(
                f,
                "refusing ambiguous pool-creation media {}: {reason}",
                device_path.display()
            ),
            Self::ReplayKeyConflict {
                device_path,
                reason,
            } => write!(
                f,
                "refusing pool creation on {}: {reason}",
                device_path.display()
            ),
            Self::Store(error) => write!(f, "Pool object-store bootstrap failed: {error}"),
            Self::EnvelopePublication { path, source, .. } => write!(
                f,
                "I/O error: publish new encryption envelope {} before writing members: {source}",
                path.display(),
            ),
            Self::MemberInitializationUnconfirmed { source, .. } => write!(f, "{source}"),
            Self::InvalidRedundancyPolicy {
                policy,
                device_count,
                reason,
            } => write!(
                f,
                "invalid redundancy policy {policy} for {device_count} device(s): {reason}"
            ),
            Self::NotLocal { operation, reason } => {
                write!(
                    f,
                    "privileged operation '{operation}' requires local execution: {reason}"
                )
            }
            Self::NoDevices => write!(f, "no devices specified for pool creation"),
        }
    }
}

impl From<tidefs_auth::local_only::LocalOnlyError> for CreateError {
    fn from(err: tidefs_auth::local_only::LocalOnlyError) -> Self {
        match err {
            tidefs_auth::local_only::LocalOnlyError::NotLocal { operation, reason } => {
                Self::NotLocal { operation, reason }
            }
            tidefs_auth::local_only::LocalOnlyError::NoProcessIdentity { operation } => {
                Self::NotLocal {
                    operation,
                    reason: "no local process identity".to_string(),
                }
            }
        }
    }
}
impl std::error::Error for CreateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::DeviceLockFailed { source, .. } | Self::EnvelopePublication { source, .. } => {
                Some(source)
            }
            Self::MemberInitializationUnconfirmed { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

impl From<LabelError> for CreateError {
    fn from(e: LabelError) -> Self {
        Self::Label(e)
    }
}

impl From<StoreError> for CreateError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

// ---------------------------------------------------------------------------
// Internal: open-device handle
// ---------------------------------------------------------------------------

/// An open byte-addressable device path used during pool creation.
///
/// Production callers pass block devices. Development callers may pass regular
/// files. Directories and other special files are not pool devices.
struct CreationDevice {
    /// Absolute path to the device.
    device_path: PathBuf,
    /// 0-based device index.
    device_index: u32,
    /// Total capacity in bytes.
    capacity_bytes: u64,
    /// Explicit backing media classification.
    backing: PoolDeviceBacking,
    /// Stable identity used to reject aliases of the same underlying media.
    media_identity: (u8, u64, u64),
    /// Opened read/write file handle.
    file: File,
}

#[cfg(target_os = "linux")]
fn validate_creation_ranges(handles: &[CreationDevice]) -> Result<(), CreateError> {
    if handles.len() < 2
        || !handles
            .iter()
            .any(|member| member.backing == PoolDeviceBacking::BlockDevice)
    {
        return Ok(());
    }
    let mut ranges = Vec::with_capacity(handles.len());
    for member in handles {
        let ambiguous = |reason| CreateError::AmbiguousMedia {
            device_path: member.device_path.clone(),
            reason,
        };
        let (backing, start, end) =
            tidefs_pool_scan::linux_member_range(&member.file, member.capacity_bytes)
                .map_err(|error| ambiguous(format!("cannot verify member geometry: {error}")))?;
        ranges.push((backing, start, end, &member.device_path));
    }
    ranges.sort_unstable();
    for pair in ranges.windows(2) {
        let [(backing_a, _, end_a, path_a), (backing_b, start_b, _, path_b)] = pair else {
            unreachable!("two adjacent ranges");
        };
        if backing_a == backing_b && start_b < end_a {
            return Err(CreateError::AmbiguousMedia {
                device_path: (*path_b).clone(),
                reason: format!("overlapping member ranges with {}", path_a.display()),
            });
        }
    }
    Ok(())
}

impl CreationDevice {
    /// Open a pool device for creation. Fails if the path does not exist,
    /// is not a block device or regular file, or cannot be opened read/write.
    fn open(path: &Path, device_index: u32) -> Result<Self, CreateError> {
        let backing = tidefs_pool_scan::classify_pool_device_backing(path).map_err(|e| {
            CreateError::DeviceOpen {
                device_path: path.to_path_buf(),
                msg: format!("{e}"),
            }
        })?;

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| CreateError::DeviceOpen {
                device_path: path.to_path_buf(),
                msg: format!("{e}"),
            })?;

        flock(&file, FlockOperation::NonBlockingLockExclusive).map_err(|error| match error {
            Errno::WOULDBLOCK => CreateError::DeviceLockBusy {
                device_path: path.to_path_buf(),
            },
            _ => CreateError::DeviceLockFailed {
                device_path: path.to_path_buf(),
                source: error.into(),
            },
        })?;
        let capacity_bytes = file
            .seek(SeekFrom::End(0))
            .map_err(|e| CreateError::DeviceOpen {
                device_path: path.to_path_buf(),
                msg: format!("device capacity: {e}"),
            })?;
        let metadata = file.metadata().map_err(|e| CreateError::DeviceOpen {
            device_path: path.to_path_buf(),
            msg: format!("device identity: {e}"),
        })?;
        let media_identity = match backing {
            PoolDeviceBacking::BlockDevice => (1, metadata.rdev(), 0),
            PoolDeviceBacking::RegularFileDev => (2, metadata.dev(), metadata.ino()),
        };

        // Reject devices that are too small.
        if capacity_bytes < MIN_DEVICE_BYTES {
            return Err(CreateError::DeviceTooSmall {
                device_path: path.to_path_buf(),
                capacity_bytes,
                required_bytes: MIN_DEVICE_BYTES,
            });
        }

        Ok(Self {
            device_path: path.to_path_buf(),
            device_index,
            capacity_bytes,
            backing,
            media_identity,
            file,
        })
    }

    /// Flush stdio state and force the device/file contents to stable storage.
    fn flush_and_sync(&mut self, action: &'static str) -> Result<(), CreateError> {
        self.file.flush().map_err(|e| CreateError::Io {
            device_path: Some(self.device_path.clone()),
            msg: format!("flush {action}: {e}"),
        })?;
        self.file.sync_all().map_err(|e| CreateError::Io {
            device_path: Some(self.device_path.clone()),
            msg: format!("sync {action}: {e}"),
        })?;
        Ok(())
    }

    /// Read and decode a pool label at `offset`.
    #[cfg(test)]
    fn read_label_at(&mut self, offset: u64) -> Result<PoolLabelV1, CreateError> {
        let buf = self.read_label_bytes_at(offset)?;
        decode_label(&buf).map_err(CreateError::Label)
    }

    /// Zero the exact retained member after every member passed preflight.
    fn zero_all_bytes(&mut self) -> Result<(), CreateError> {
        let zeros = vec![0; 1024 * 1024];
        let mut write_zeros = || -> std::io::Result<()> {
            self.file.seek(SeekFrom::Start(0))?;
            let mut remaining = self.capacity_bytes;
            while remaining != 0 {
                let len = remaining.min(zeros.len() as u64) as usize;
                self.file.write_all(&zeros[..len])?;
                remaining -= len as u64;
            }
            Ok(())
        };
        write_zeros().map_err(|e| CreateError::Io {
            device_path: Some(self.device_path.clone()),
            msg: format!("zero member: {e}"),
        })?;
        self.flush_and_sync("zero member")
    }

    /// Read one complete fixed-offset label slot without interpreting it.
    fn read_label_bytes_at(&mut self, offset: u64) -> Result<Vec<u8>, CreateError> {
        let mut buf = vec![0u8; POOL_LABEL_SIZE];
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|e| CreateError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!("seek: {e}"),
            })?;
        self.file
            .read_exact(&mut buf)
            .map_err(|e| CreateError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!("read at {offset}: {e}"),
            })?;

        Ok(buf)
    }

    /// Encode and write a sealed label at `offset`.
    fn write_label_at(
        &mut self,
        label: &PoolLabelV1,
        device_layout_v1: Option<&DeviceLayoutV1Bytes>,
        offset: u64,
    ) -> Result<(), CreateError> {
        // Only the current encoded header belongs to the label write. The
        // leading 256 KiB reservation overlaps fixed bootstrap root regions;
        // rewriting zero padding here would destroy those separately-owned
        // records during retry or final dual-label convergence.
        let mut buf = vec![0u8; POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE];
        encode_label_with_device_layout(label, device_layout_v1, &mut buf)?;

        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|e| CreateError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!("seek: {e}"),
            })?;
        self.file.write_all(&buf).map_err(|e| CreateError::Io {
            device_path: Some(self.device_path.clone()),
            msg: format!("write at {offset}: {e}"),
        })?;
        self.flush_and_sync("pool label")?;
        Ok(())
    }

    /// Write the commit-record region blob at the standard offset.
    fn write_commit_region(&mut self, region: &[u8]) -> Result<(), CreateError> {
        if region.len() > COMMIT_RECORD_REGION_MAX as usize {
            return Err(CreateError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!(
                    "commit region too large: {} > {COMMIT_RECORD_REGION_MAX}",
                    region.len()
                ),
            });
        }

        self.file
            .seek(SeekFrom::Start(COMMIT_RECORD_REGION_OFFSET))
            .map_err(|e| CreateError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!("seek commit region: {e}"),
            })?;
        self.file.write_all(region).map_err(|e| CreateError::Io {
            device_path: Some(self.device_path.clone()),
            msg: format!("write commit region: {e}"),
        })?;
        self.flush_and_sync("commit region")?;
        Ok(())
    }

    /// Write the kmod-readable committed-root ledger into the label-advertised
    /// system area. The initial image reserves four 4 KiB blocks so the
    /// mounted kernel path can later add duplicate VCRP pointer records and a
    /// VRBT committed-root block beside the VCRL ledger without overwriting the
    /// userspace VBCR commit-record region.
    fn write_system_area(&mut self, area: &[u8]) -> Result<(), CreateError> {
        if area.len() > INITIAL_SYSTEM_AREA_SIZE as usize {
            return Err(CreateError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!(
                    "system area too large: {} > {INITIAL_SYSTEM_AREA_SIZE}",
                    area.len()
                ),
            });
        }

        let mut padded = vec![0u8; INITIAL_SYSTEM_AREA_SIZE as usize];
        padded[..area.len()].copy_from_slice(area);

        self.file
            .seek(SeekFrom::Start(INITIAL_SYSTEM_AREA_OFFSET))
            .map_err(|e| CreateError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!("seek system area: {e}"),
            })?;
        self.file.write_all(&padded).map_err(|e| CreateError::Io {
            device_path: Some(self.device_path.clone()),
            msg: format!("write system area: {e}"),
        })?;
        self.flush_and_sync("system area")?;
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ValidCreationLabel {
    label: PoolLabelV1,
    layout_bytes: DeviceLayoutV1Bytes,
    layout: DeviceLayoutV1,
}

#[derive(Clone, Debug)]
enum CreationLabelState {
    Blank,
    Retry {
        valid: ValidCreationLabel,
        leading_blank: bool,
        trailing_blank: bool,
    },
}

fn ambiguous_media(
    device_path: &Path,
    reason: impl Into<String>,
) -> Result<CreationLabelState, CreateError> {
    Err(CreateError::AmbiguousMedia {
        device_path: device_path.to_path_buf(),
        reason: reason.into(),
    })
}

fn decode_creation_label_copy(
    device_path: &Path,
    copy_name: &'static str,
    raw: &[u8],
    label_owned_end: usize,
) -> Result<Option<ValidCreationLabel>, CreateError> {
    // The leading reservation overlaps fixed-region roots beginning at the
    // commit-record offset. Bytes before that boundary, and all bytes after
    // the trailing header, remain label-owned and must be blank for a fresh
    // retry.
    let header = &raw[..POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE];
    if raw[POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE..label_owned_end]
        .iter()
        .any(|byte| *byte != 0)
    {
        return Err(CreateError::AmbiguousMedia {
            device_path: device_path.to_path_buf(),
            reason: format!("{copy_name} label has unexpected extension bytes"),
        });
    }
    if header.iter().all(|byte| *byte == 0) {
        return Ok(None);
    }
    let label = decode_label(raw).map_err(|error| CreateError::AmbiguousMedia {
        device_path: device_path.to_path_buf(),
        reason: format!("{copy_name} label is nonblank but invalid: {error}"),
    })?;
    let layout_bytes = decode_device_layout_v1_bytes(raw)
        .map_err(|error| CreateError::AmbiguousMedia {
            device_path: device_path.to_path_buf(),
            reason: format!("{copy_name} label DeviceLayoutV1 is invalid: {error}"),
        })?
        .ok_or_else(|| CreateError::AmbiguousMedia {
            device_path: device_path.to_path_buf(),
            reason: format!("{copy_name} label lacks DeviceLayoutV1 authority"),
        })?;
    let layout =
        decode_device_layout_v1(&layout_bytes).map_err(|error| CreateError::AmbiguousMedia {
            device_path: device_path.to_path_buf(),
            reason: format!("{copy_name} label DeviceLayoutV1 is corrupt: {error}"),
        })?;
    Ok(Some(ValidCreationLabel {
        label,
        layout_bytes,
        layout,
    }))
}

fn inspect_creation_labels(handle: &mut CreationDevice) -> Result<CreationLabelState, CreateError> {
    let leading_raw = handle.read_label_bytes_at(0)?;
    let trailing_offset = handle.capacity_bytes - POOL_LABEL_SIZE as u64;
    let trailing_raw = handle.read_label_bytes_at(trailing_offset)?;
    let leading = decode_creation_label_copy(
        &handle.device_path,
        "leading",
        &leading_raw,
        COMMIT_RECORD_REGION_OFFSET as usize,
    )?;
    let trailing = decode_creation_label_copy(
        &handle.device_path,
        "trailing",
        &trailing_raw,
        POOL_LABEL_SIZE,
    )?;

    match (leading, trailing) {
        (None, None) => Ok(CreationLabelState::Blank),
        (Some(valid), None) => Ok(CreationLabelState::Retry {
            valid,
            leading_blank: false,
            trailing_blank: true,
        }),
        (None, Some(valid)) => Ok(CreationLabelState::Retry {
            valid,
            leading_blank: true,
            trailing_blank: false,
        }),
        (Some(leading), Some(trailing)) if leading == trailing => Ok(CreationLabelState::Retry {
            valid: leading,
            leading_blank: false,
            trailing_blank: false,
        }),
        (Some(_), Some(_)) => {
            ambiguous_media(&handle.device_path, "leading and trailing labels conflict")
        }
    }
}

fn object_store_backing(backing: PoolDeviceBacking) -> DeviceBacking {
    match backing {
        PoolDeviceBacking::BlockDevice => DeviceBacking::BlockDevice,
        PoolDeviceBacking::RegularFileDev => DeviceBacking::RegularFileDev,
    }
}

fn canonical_creation_label(
    mut label: PoolLabelV1,
    layout_bytes: &DeviceLayoutV1Bytes,
) -> Result<PoolLabelV1, CreateError> {
    label = seal_label_with_device_layout(label, Some(layout_bytes))?;
    let mut encoded = vec![0u8; POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE];
    encode_label_with_device_layout(&label, Some(layout_bytes), &mut encoded)?;
    decode_label(&encoded).map_err(CreateError::Label)
}

fn initial_creation_label(
    pool_guid: [u8; 16],
    device_guid: [u8; 16],
    name: &str,
    capacity: u64,
) -> PoolLabelV1 {
    use tidefs_types_pool_label_core::features;

    let mut label = PoolLabelV1::new(pool_guid, device_guid, name);
    label.pool_state = PoolState::Exported;
    label.commit_group = INITIAL_TXG;
    label.label_commit_group = INITIAL_TXG;
    label.device_capacity_bytes = capacity;
    label.system_area_pointer = INITIAL_SYSTEM_AREA_OFFSET;
    label.system_area_size = INITIAL_SYSTEM_AREA_SIZE;
    label.features_incompat = features::POOL_LABEL_V1;
    label.features_compat = features::DEVICE_CLASS_AWARE;
    label
}

/// Observed label publication on an exact initial guarded singleton.
/// Neither observation grants permission to write or import.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuardedSingletonPublication {
    TrailingOnly,
    BothExact,
}

/// Verify initial publication against an independently known identity and
/// name. The caller must keep the retained member stable during observation.
/// This reads the Store, fixed roots and label ranges without repairing them.
/// It does not acquire custody or establish physical durability.
pub fn verify_guarded_singleton_publication(
    file: &mut File,
    path: &Path,
    pool_guid: [u8; 16],
    device_guid: [u8; 16],
    name: &str,
) -> Result<GuardedSingletonPublication, CreateError> {
    use tidefs_types_pool_label_core::features;

    let invalid = |reason: &str| CreateError::AmbiguousMedia {
        device_path: path.to_path_buf(),
        reason: reason.into(),
    };
    PoolCreator::validate_name_length(name)?;
    if name.is_empty() || name.contains('\0') {
        return Err(invalid("guarded publication requires an exact nonempty Pool name"));
    }
    tidefs_local_object_store::LocalObjectStore::verify_guarded_store_genesis(
        file, path, pool_guid, device_guid,
    )?;
    let capacity = file.seek(SeekFrom::End(0)).map_err(|error| CreateError::Io {
        device_path: Some(path.to_path_buf()),
        msg: format!("measure guarded publication capacity: {error}"),
    })?;
    let layout = DeviceLayoutPolicy::Slice0Small.compute(capacity)
        .map_err(|error| invalid(&format!("guarded publication layout: {error}")))?;
    let mut layout_bytes = [0; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
    encode_device_layout_v1(&layout, &mut layout_bytes);
    let mut label = initial_creation_label(pool_guid, device_guid, name, capacity);
    label.redundancy_policy = RedundancyPolicy::replicated(1);
    label.features_incompat |= features::REBAKE_GUARD_INCOMPAT;
    let label = seal_label_with_device_layout(label, Some(&layout_bytes))?;
    let mut expected = [0; POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE];
    encode_label_with_device_layout(&label, Some(&layout_bytes), &mut expected)?;

    let read = |offset, bytes: &mut [u8]| {
        file.read_exact_at(bytes, offset).map_err(|error| CreateError::Io {
            device_path: Some(path.to_path_buf()),
            msg: format!("read guarded publication at {offset}: {error}"),
        })
    };
    let exact_label = |bytes: &[u8]| {
        bytes.starts_with(&expected) && bytes[expected.len()..].iter().all(|&b| b == 0)
    };
    // Both root representations occupy the commit-region reservation, not
    // label padding. Check its unused gap as well as each encoded root.
    let system_at = (INITIAL_SYSTEM_AREA_OFFSET - COMMIT_RECORD_REGION_OFFSET) as usize;
    let (commit, _) = initial_commit_region();
    let system = encode_initial_system_area(&pool_guid)?;
    let mut observed = vec![0; (COMMIT_RECORD_REGION_MAX as usize).max(POOL_LABEL_SIZE)];
    let roots = &mut observed[..COMMIT_RECORD_REGION_MAX as usize];
    read(COMMIT_RECORD_REGION_OFFSET, roots)?;
    let (commit_region, system_region) = roots.split_at(system_at);
    if !commit_region.starts_with(&commit)
        || commit_region[commit.len()..].iter().any(|&b| b != 0)
        || &*system_region != system.as_slice()
    {
        return Err(invalid("guarded publication requires exact initial fixed roots"));
    }

    let trailing = &mut observed[..POOL_LABEL_SIZE];
    read(capacity - POOL_LABEL_SIZE as u64, trailing)?;
    if !exact_label(trailing) {
        return Err(invalid("guarded publication requires the exact trailing label"));
    }
    let leading = &mut observed[..COMMIT_RECORD_REGION_OFFSET as usize];
    read(0, leading)?;
    if leading.iter().all(|&b| b == 0) {
        Ok(GuardedSingletonPublication::TrailingOnly)
    } else if exact_label(leading) {
        Ok(GuardedSingletonPublication::BothExact)
    } else {
        Err(invalid("guarded publication requires a blank or exact leading label"))
    }
}

fn store_encryption_config(config: &PoolCreateConfig) -> Option<StoreEncryptionConfig> {
    config.encryption_key.as_ref().map(|key| {
        StoreEncryptionConfig::new(
            StoreEncryptionKey::from_bytes(key.as_bytes())
                .expect("tidefs-encryption StoreKey is exactly 32 bytes"),
        )
    })
}

// ---------------------------------------------------------------------------
// PoolCreator
// ---------------------------------------------------------------------------

// Pool placement replay projects the first eight bytes of the full GUID.
fn replay_key(guid: &[u8; 16]) -> [u8; 8] {
    guid[..8].try_into().unwrap()
}

const DEVICE_GUID_ATTEMPTS: usize = 8;

fn generate_device_guid(
    device_path: &Path,
    used_keys: &mut BTreeSet<[u8; 8]>,
    next_guid: &mut impl FnMut() -> Result<[u8; 16], std::io::Error>,
) -> Result<[u8; 16], CreateError> {
    for _ in 0..DEVICE_GUID_ATTEMPTS {
        let guid = next_guid().map_err(|e| CreateError::Io {
            device_path: Some(device_path.to_path_buf()),
            msg: format!("generate device GUID: {e}"),
        })?;
        if used_keys.insert(replay_key(&guid)) {
            return Ok(guid);
        }
    }
    Err(CreateError::ReplayKeyConflict {
        device_path: device_path.to_path_buf(),
        reason: "could not generate a unique device replay key",
    })
}

/// Creates TideFS pools on byte-addressable device paths.
///
/// This is the bootstrap path: it writes dual-copy BLAKE3-verified pool
/// labels to every device, initializes the superblock fields within the
/// labels, and writes an initial committed root so the pool is immediately
/// importable via [`crate::pool_import`].
///
/// # Example
///
/// ```ignore
/// use tidefs_pool_import::create::{PoolCreator, PoolCreateConfig, RedundancyPolicy};
///
/// let config = PoolCreateConfig {
///     pool_name: "mypool".into(),
///     pool_guid: None,
///     redundancy: RedundancyPolicy::replicated(1),
///     encryption_key: None,
/// };
/// let outcome = PoolCreator::create_pool(&["/dev/sda".into()], &config)?;
/// ```
pub struct PoolCreator;

fn publish_pool_envelope(
    path: &Path,
    key: &StoreKey,
    wrapping_key: &[u8; 32],
) -> Result<(), CreateError> {
    let failure = |created_by_attempt, source| CreateError::EnvelopePublication {
        path: path.to_path_buf(),
        created_by_attempt,
        source,
    };
    let (directory, mut file) = (|| -> std::io::Result<_> {
        let name = match path
            .as_os_str()
            .as_bytes()
            .rsplit(|&byte| byte == b'/')
            .next()
        {
            Some(leaf) if !leaf.is_empty() && leaf != b"." && leaf != b".." => leaf,
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "expected an envelope file name",
                ))
            }
        };
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let directory = File::from(open(
            parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        let file = File::from(openat(
            &directory,
            std::ffi::OsStr::from_bytes(name),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        Ok((directory, file))
    })()
    .map_err(|source| failure(false, source))?;

    (|| {
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        let key = PoolEncryptionKey::from_bytes(key.as_bytes()).expect("fixed-length Store key");
        file.write_all(&key.seal(wrapping_key).to_bytes())?;
        file.sync_all()?;
        directory.sync_all()
    })()
    .map_err(|source| failure(true, source))
}

impl PoolCreator {
    /// Check the name before preparing a mount or starting provisioning.
    pub fn validate_name_length(name: &str) -> Result<(), CreateError> {
        if name.len() > POOL_NAME_MAX {
            return Err(CreateError::NameTooLong { byte_length: name.len() });
        }
        Ok(())
    }

    /// Create a new TideFS pool on the given block-device or regular-file paths.
    ///
    /// Writes dual-copy BLAKE3-verified pool labels (at offset 0 and at
    /// `capacity - POOL_LABEL_SIZE` on each device) and an initial
    /// committed-root region containing epoch 1 with no dirty objects.
    ///
    /// The pool is left in [`PoolState::Exported`] state so that a
    /// subsequent pool import will transition it to [`PoolState::Active`].
    ///
    /// # Errors
    ///
    /// Returns [`CreateError`] if any device is too small, already labeled
    /// with a conflicting pool GUID, missing, or experiences an I/O failure.
    pub fn create_pool(
        devices: &[PathBuf],
        config: &PoolCreateConfig,
    ) -> Result<PoolCreateOutcome, CreateError> {
        Self::create_pool_inner(devices, config, false, None, filesystem_uuid)
    }

    /// Write zeroes to all admitted fresh members before initializing the pool.
    /// Refuses members that already have TideFS labels or Store identity.
    pub fn create_pool_zeroed(
        devices: &[PathBuf],
        config: &PoolCreateConfig,
    ) -> Result<PoolCreateOutcome, CreateError> {
        Self::create_pool_inner(devices, config, true, None, filesystem_uuid)
    }

    /// Create an exported encrypted Pool, persisting its sealed key at a new
    /// envelope name before modifying any member. A later member error leaves
    /// the envelope available for recovery.
    pub fn create_pool_with_envelope(
        devices: &[PathBuf],
        config: &PoolCreateConfig,
        zero_devices: bool,
        envelope: &Path,
        wrapping_key: &[u8; 32],
    ) -> Result<PoolCreateOutcome, CreateError> {
        Self::create_pool_inner(
            devices, config, zero_devices, Some((envelope, wrapping_key)), filesystem_uuid,
        )
    }

    fn create_pool_inner(
        devices: &[PathBuf],
        config: &PoolCreateConfig,
        zero_devices: bool,
        envelope: Option<(&Path, &[u8; 32])>,
        mut next_device_guid: impl FnMut() -> Result<[u8; 16], std::io::Error>,
    ) -> Result<PoolCreateOutcome, CreateError> {
        // Operator authorization boundary: pool create requires local execution.
        let _guard = LocalOnlyGuard::new("pool create")?;
        Self::validate_name_length(&config.pool_name)?;
        if devices.is_empty() {
            return Err(CreateError::NoDevices);
        }

        if devices.len() > POOL_LABEL_V1_MAX_MEMBERS as usize {
            return Err(CreateError::Io {
                device_path: None,
                msg: format!(
                    "pool device count exceeds V1 label limit of {POOL_LABEL_V1_MAX_MEMBERS}"
                ),
            });
        }
        let device_count = devices.len() as u32;
        validate_redundancy_policy(config.redundancy, device_count)?;

        // Phase 1: open the exact roster and check that its write ranges do
        // not overlap before interpreting labels or mutating any member.
        let mut handles: Vec<CreationDevice> = Vec::with_capacity(device_count as usize);
        let mut seen_media = BTreeSet::new();
        for (i, path) in devices.iter().enumerate() {
            let handle = CreationDevice::open(path, i as u32)?;
            if !seen_media.insert(handle.media_identity) {
                return Err(CreateError::AmbiguousMedia {
                    device_path: path.clone(),
                    reason: "the same underlying device was supplied more than once".to_string(),
                });
            }
            handles.push(handle);
        }
        #[cfg(target_os = "linux")]
        validate_creation_ranges(&handles)?;
        let label_states: Vec<_> = handles
            .iter_mut()
            .map(inspect_creation_labels)
            .collect::<Result<_, _>>()?;

        let existing_label =
            label_states
                .iter()
                .enumerate()
                .find_map(|(index, state)| match state {
                    CreationLabelState::Retry { valid, .. } => Some((index, &valid.label)),
                    CreationLabelState::Blank => None,
                });
        if zero_devices {
            if let Some((index, _)) = existing_label {
                return Err(CreateError::AmbiguousMedia {
                    device_path: handles[index].device_path.clone(),
                    reason: "--zero refuses members that already have TideFS labels".into(),
                });
            }
        }
        if envelope.is_some() {
            for (handle, state) in handles.iter().zip(&label_states) {
                if matches!(state, CreationLabelState::Retry { valid, .. } if valid.label.is_encrypted()) {
                    return Err(CreateError::AmbiguousMedia {
                        device_path: handle.device_path.clone(),
                        reason: "already has an encrypted Pool label; keep the original envelope. Pool create cannot replace its key or resume encrypted creation".into(),
                    });
                }
            }
        }
        let pool_guid = if let Some((first_index, first)) = existing_label {
            if let Some(requested) = config.pool_guid {
                if requested != first.pool_guid {
                    return Err(CreateError::DeviceAlreadyLabeled {
                        device_path: handles[first_index].device_path.clone(),
                        existing_pool_guid: first.pool_guid,
                    });
                }
            }
            first.pool_guid
        } else {
            match config.pool_guid {
                Some(guid) => guid,
                None => filesystem_uuid().map_err(|e| CreateError::Io {
                    device_path: None,
                    msg: format!("generate pool GUID: {e}"),
                })?,
            }
        };

        // Phase 2: compute the exact intended label and layout for every
        // member, preserving all identity from a coherent retry.
        // Reserve every durable key first, even for a member after a blank one.
        let mut used_keys = BTreeSet::new();
        for (handle, state) in handles.iter().zip(&label_states) {
            if let CreationLabelState::Retry { valid, .. } = state {
                if !used_keys.insert(replay_key(&valid.label.device_guid)) {
                    return Err(CreateError::ReplayKeyConflict {
                        device_path: handle.device_path.clone(),
                        reason: "existing members share a device replay key",
                    });
                }
            }
        }
        let mut labels: Vec<PoolLabelV1> = Vec::with_capacity(device_count as usize);
        let mut device_layouts: Vec<DeviceLayoutV1Bytes> =
            Vec::with_capacity(device_count as usize);
        for (handle, state) in handles.iter().zip(&label_states) {
            let device_guid = match state {
                CreationLabelState::Blank => generate_device_guid(
                    &handle.device_path,
                    &mut used_keys,
                    &mut next_device_guid,
                )?,
                CreationLabelState::Retry { valid, .. } => valid.label.device_guid,
            };
            let mut label = initial_creation_label(
                pool_guid, device_guid, &config.pool_name, handle.capacity_bytes,
            );
            label.device_index = handle.device_index;
            label.device_count = device_count;
            label.redundancy_policy = config.redundancy;

            if config.clustered {
                label.set_clustered();
            }
            if config.encryption_key.is_some() {
                label.set_encrypted();
            }
            let layout = DeviceLayoutPolicy::Slice0Small
                .compute(handle.capacity_bytes)
                .map_err(|e| CreateError::Io {
                    device_path: Some(handle.device_path.clone()),
                    msg: format!("compute DeviceLayoutV1: {e}"),
                })?;
            let mut bytes = [0u8; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
            encode_device_layout_v1(&layout, &mut bytes);
            let label = canonical_creation_label(label, &bytes)?;

            if let CreationLabelState::Retry { valid, .. } = state {
                if valid.label != label || valid.layout != layout || valid.layout_bytes != bytes {
                    return Err(CreateError::AmbiguousMedia {
                        device_path: handle.device_path.clone(),
                        reason: "existing label does not match the exact requested fresh topology"
                            .to_string(),
                    });
                }
            }
            labels.push(label);
            device_layouts.push(bytes);
        }

        let bootstrap_config = PoolBootstrapConfig {
            pool_guid,
            members: handles
                .iter()
                .zip(&labels)
                .zip(&device_layouts)
                .map(|((handle, label), device_layout_v1)| {
                    Ok(PoolBootstrapMember {
                        file: handle.file.try_clone().map_err(|e| CreateError::Io {
                            device_path: Some(handle.device_path.clone()),
                            msg: format!("retain bootstrap device handle: {e}"),
                        })?,
                        path: handle.device_path.clone(),
                        backing: object_store_backing(handle.backing),
                        device_index: handle.device_index,
                        capacity_bytes: handle.capacity_bytes,
                        device_guid: label.device_guid,
                        expected_label: label.clone(),
                        device_layout_v1: *device_layout_v1,
                        label_was_present: matches!(
                            label_states[handle.device_index as usize],
                            CreationLabelState::Retry { .. }
                        ),
                    })
                })
                .collect::<Result<Vec<_>, CreateError>>()?,
            encryption: store_encryption_config(config),
        };
        let bootstrap_admission = preflight_labelled_pool_bootstrap(bootstrap_config)?;
        if let Some((path, wrapping_key)) = envelope {
            let key = config.encryption_key.as_ref().ok_or_else(|| CreateError::Io {
                device_path: None,
                msg: "cannot publish an envelope without a Pool encryption key".into(),
            })?;
            publish_pool_envelope(path, key, wrapping_key)?;
        }
        // A failed write or sync can leave a discoverable but incomplete Pool.
        let (root_pointer, commitment_hash) = (|| -> Result<_, CreateError> {
            if zero_devices {
                for handle in &mut handles {
                    handle.zero_all_bytes()?;
                }
            }

            // Phase 3: establish at least one valid topology label on each member.
            // A retry preserves an already-valid copy and fills only a blank peer;
            // it never overwrites a conflicting or corrupt copy.
            for (i, label) in labels.iter().enumerate() {
                let device_layout = &device_layouts[i];
                let label1_offset = handles[i]
                    .capacity_bytes
                    .saturating_sub(POOL_LABEL_SIZE as u64);
                match &label_states[i] {
                    CreationLabelState::Blank => {
                        handles[i].write_label_at(label, Some(device_layout), 0)?;
                        handles[i].write_label_at(label, Some(device_layout), label1_offset)?;
                    }
                    CreationLabelState::Retry {
                        leading_blank,
                        trailing_blank,
                        ..
                    } => {
                        if *leading_blank {
                            handles[i].write_label_at(label, Some(device_layout), 0)?;
                        }
                        if *trailing_blank {
                            handles[i].write_label_at(label, Some(device_layout), label1_offset)?;
                        }
                    }
                }
            }

            // Phase 4: Pool owns the immutable Store identity and generation-zero
            // marker. It rereads every exact label before mutation and every Store
            // copy after sync.
            bootstrap_labelled_pool(bootstrap_admission)?;

            // Phase 5: create initial committed root (epoch 1, txg 1).
            let (region_bytes, commitment_hash) = initial_commit_region();
            let root_pointer = RootPointer::new(CommitGroupId(INITIAL_TXG), 0);
            let system_area = encode_initial_system_area(&pool_guid)?;

            // Write the userspace VBCR region and kmod-readable committed-root
            // system area: VCRL, duplicate VCRP pointer records, and VRBT.
            for handle in &mut handles {
                handle.write_commit_region(&region_bytes)?;
                handle.write_system_area(&system_area)?;
            }

            // Phase 6: converge both label copies only after Store bootstrap and
            // initial fixed-region roots are durable.
            for (i, label) in labels.iter().enumerate() {
                let device_layout = &device_layouts[i];
                let label1_offset = handles[i].capacity_bytes - POOL_LABEL_SIZE as u64;
                handles[i].write_label_at(label, Some(device_layout), 0)?;
                handles[i].write_label_at(label, Some(device_layout), label1_offset)?;
            }
            Ok((root_pointer, commitment_hash))
        })()
        .map_err(|source| CreateError::MemberInitializationUnconfirmed {
            pool_guid,
            source: Box::new(source),
        })?;

        let committed_root = CommittedRoot::new(root_pointer, commitment_hash, INITIAL_TXG, 0);

        let device_guids: Vec<[u8; 16]> = labels.iter().map(|l| l.device_guid).collect();
        let device_backings: Vec<PoolDeviceBacking> = handles.iter().map(|h| h.backing).collect();

        Ok(PoolCreateOutcome {
            pool_guid,
            pool_name: config.pool_name.clone(),
            device_count,
            redundancy: config.redundancy,
            device_guids,
            device_backings,
            encrypted: config.encryption_key.is_some(),
            encryption_key_fingerprint: config.encryption_key.as_ref().map(|k| {
                let fp = blake3::keyed_hash(k.as_bytes(), b"tidefs-enc-fp");
                let mut hex = String::with_capacity(16);
                for b in &fp.as_bytes()[..8] {
                    use std::fmt::Write;
                    let _ = write!(hex, "{b:02x}");
                }
                hex
            }),
            state: PoolState::Exported,
            committed_root,
        })
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn validate_redundancy_policy(
    policy: RedundancyPolicy,
    device_count: u32,
) -> Result<(), CreateError> {
    if !policy.is_well_formed() {
        let reason = match policy {
            RedundancyPolicy::Replicated { copies } if copies == 0 => {
                "replicated copies must be at least 1".to_string()
            }
            RedundancyPolicy::Erasure {
                data_shards,
                parity_shards,
            } if data_shards == 0 || parity_shards == 0 => {
                "erasure data and parity shards must both be at least 1".to_string()
            }
            _ => "policy is not well formed".to_string(),
        };
        return Err(CreateError::InvalidRedundancyPolicy {
            policy,
            device_count,
            reason,
        });
    }

    let required = policy.target_width() as u32;
    if required > device_count {
        return Err(CreateError::InvalidRedundancyPolicy {
            policy,
            device_count,
            reason: format!("requires at least {required} distinct device(s)"),
        });
    }

    Ok(())
}

fn encode_initial_vcrp_pointer(
    sequence: u64,
    root_sector: u64,
    commit_group_id: CommitGroupId,
    root_hash: [u8; 32],
) -> [u8; INITIAL_VCRP_RECORD_SIZE] {
    let mut pointer = [0u8; INITIAL_VCRP_RECORD_SIZE];
    pointer[0..4].copy_from_slice(b"VCRP");
    pointer[4..8].copy_from_slice(&1u32.to_le_bytes());
    pointer[8..16].copy_from_slice(&sequence.to_le_bytes());
    pointer[16..24].copy_from_slice(&root_sector.to_le_bytes());
    pointer[24..32].copy_from_slice(&commit_group_id.0.to_le_bytes());
    pointer[32..64].copy_from_slice(&root_hash);
    let checksum: [u8; 32] = blake3::hash(&pointer[..INITIAL_VCRP_HEADER_SIZE]).into();
    pointer[INITIAL_VCRP_HASH_OFFSET..INITIAL_VCRP_RECORD_SIZE].copy_from_slice(&checksum);
    pointer
}

fn initial_commit_region() -> (Vec<u8>, [u8; 32]) {
    let commit_hash = seal_commit_hash(INITIAL_TXG, CommitGroupId(INITIAL_TXG), None, &[]);
    let record = ParsedCommitRecord {
        epoch_number: INITIAL_TXG,
        commit_group_id: INITIAL_TXG,
        commit_hash,
        prior_epoch_hash: None,
        dirty_object_ids: vec![],
    };
    (encode_commit_record_region(&[record]), commit_hash)
}

fn encode_initial_system_area(pool_guid: &[u8; 16]) -> Result<Vec<u8>, CreateError> {
    let vcrl_entry = VcrlEntry {
        root_ino: INITIAL_ROOT_INO,
        pool_uuid: pool_guid_to_uuid32(pool_guid),
        txg: INITIAL_TXG,
    };
    let vcrl_len = vcrl_required_len(1).ok_or_else(|| CreateError::Io {
        device_path: None,
        msg: "compute initial VCRL length".to_string(),
    })?;
    let mut vcrl_bytes = vec![0u8; vcrl_len];
    encode_vcrl_ledger_into(&[vcrl_entry], &mut vcrl_bytes).map_err(|e| CreateError::Io {
        device_path: None,
        msg: format!("encode VCRL system area: {e:?}"),
    })?;

    let committed_root = CommittedRootBlock::new(
        CommitGroupId(INITIAL_TXG),
        INITIAL_ROOT_INO,
        INITIAL_STATE_AREA_OFFSET,
        INITIAL_STATE_AREA_OFFSET,
        0,
    );
    let sealed_root = CommitGroupWriter::seal_root_block(committed_root);
    let root_bytes = sealed_root.to_bytes();
    let root_sector = (INITIAL_SYSTEM_AREA_OFFSET
        .saturating_add(3 * INITIAL_SYSTEM_AREA_BLOCK_SIZE))
        / INITIAL_SYSTEM_AREA_BLOCK_SIZE;
    let pointer = encode_initial_vcrp_pointer(
        INITIAL_TXG,
        root_sector,
        CommitGroupId(INITIAL_TXG),
        sealed_root.block_hash,
    );

    let mut area = vec![0u8; INITIAL_SYSTEM_AREA_SIZE as usize];
    area[..vcrl_bytes.len()].copy_from_slice(&vcrl_bytes);
    let pointer_a = INITIAL_SYSTEM_AREA_BLOCK_SIZE as usize;
    let pointer_b = 2 * INITIAL_SYSTEM_AREA_BLOCK_SIZE as usize;
    let root_off = 3 * INITIAL_SYSTEM_AREA_BLOCK_SIZE as usize;
    area[pointer_a..pointer_a + INITIAL_VCRP_RECORD_SIZE].copy_from_slice(&pointer);
    area[pointer_b..pointer_b + INITIAL_VCRP_RECORD_SIZE].copy_from_slice(&pointer);
    area[root_off..root_off + CommittedRootBlock::WIRE_SIZE].copy_from_slice(&root_bytes);
    Ok(area)
}

/// Read 16 random bytes from `/dev/urandom`.
fn filesystem_uuid() -> Result<[u8; 16], std::io::Error> {
    let mut buf = [0u8; 16];
    let mut f = File::open("/dev/urandom")?;
    f.read_exact(&mut buf)?;
    Ok(buf)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};
    use tempfile::TempDir;
    use tidefs_local_object_store::device_layout::decode_device_layout_v1;
    use tidefs_types_pool_label_core::verify_label_checksum;

    /// Create a temporary file of `size` bytes and return its path.
    fn temp_device(dir: &TempDir, name: &str, size: u64) -> PathBuf {
        let path = dir.path().join(name);
        let mut f = File::create(&path).unwrap();
        f.set_len(size).unwrap();
        f.flush().unwrap();
        path
    }

    /// Create a TempDir and a single temp device large enough for pool creation.
    fn setup_single_device(size: u64) -> (TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let dev = temp_device(&dir, "device0", size);
        (dir, dev)
    }

    fn read_raw_label_at(handle: &mut CreationDevice, offset: u64) -> Vec<u8> {
        let mut buf = vec![0u8; POOL_LABEL_SIZE];
        handle.file.seek(SeekFrom::Start(offset)).unwrap();
        handle.file.read_exact(&mut buf).unwrap();
        buf
    }

    // -- basic creation tests --

    #[test]
    fn create_pool_single_device() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "testpool".into(),
            pool_guid: Some([0xABu8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };

        let outcome = PoolCreator::create_pool(&[dev.clone()], &config).unwrap();
        assert_eq!(outcome.pool_name, "testpool");
        assert_eq!(outcome.pool_guid, [0xABu8; 16]);
        assert_eq!(outcome.device_count, 1);
        assert_eq!(
            outcome.device_backings,
            vec![PoolDeviceBacking::RegularFileDev]
        );
        assert_eq!(outcome.state, PoolState::Exported);
        assert!(outcome.committed_root.is_valid());
        assert_eq!(outcome.committed_root.epoch_number, 1);
    }

    #[test]
    fn create_pool_refuses_an_overlong_name_before_opening_members() {
        let dir = tempfile::tempdir().unwrap();
        let devices = [dir.path().join("absent")];
        let config = PoolCreateConfig {
            pool_name: "a".repeat(POOL_NAME_MAX + 1),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        assert!(matches!(
            PoolCreator::create_pool_zeroed(&devices, &config),
            Err(CreateError::NameTooLong { byte_length }) if byte_length == POOL_NAME_MAX + 1
        ));
        assert!(!devices[0].exists());
    }

    #[test]
    fn create_pool_refuses_unrepresentable_member_count_before_open() {
        let dir = tempfile::tempdir().unwrap();
        let devices = vec![dir.path().join("absent"); POOL_LABEL_V1_MAX_MEMBERS as usize + 1];
        let config = PoolCreateConfig {
            pool_name: "oversized".into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let refused = PoolCreator::create_pool_zeroed(&devices, &config).unwrap_err();
        assert!(refused.to_string().contains("pool device count exceeds V1 label limit"));
        assert!(!devices[0].exists());
    }

    #[test]
    fn create_pool_two_devices() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = temp_device(&dir, "dev0", MIN_DEVICE_BYTES);
        let dev1 = temp_device(&dir, "dev1", MIN_DEVICE_BYTES);

        let config = PoolCreateConfig {
            pool_name: "twodev".into(),
            pool_guid: Some([0xCDu8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };

        let outcome = PoolCreator::create_pool(&[dev0.clone(), dev1.clone()], &config).unwrap();
        assert_eq!(outcome.device_count, 2);
    }

    #[test]
    fn create_pool_retries_a_generated_replay_key_collision() {
        let dir = tempfile::tempdir().unwrap();
        let devices = [
            temp_device(&dir, "dev0", MIN_DEVICE_BYTES),
            temp_device(&dir, "dev1", MIN_DEVICE_BYTES),
        ];
        let config = PoolCreateConfig {
            pool_name: "replay-key-retry".into(),
            pool_guid: Some([0xA1; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let first = [1; 16];
        let mut collision = first;
        collision[15] = 2;
        let replacement = [3; 16];
        let mut draws = [first, collision, replacement].into_iter();
        let created = PoolCreator::create_pool_inner(&devices, &config, false, None, || {
            Ok(draws.next().expect("only three GUID draws needed"))
        })
        .unwrap();
        assert_eq!(created.device_guids, [first, replacement]);
        for (index, (path, guid)) in devices.iter().zip([first, replacement]).enumerate() {
            let mut handle = CreationDevice::open(path, index as u32).unwrap();
            for offset in [0, MIN_DEVICE_BYTES - POOL_LABEL_SIZE as u64] {
                assert_eq!(handle.read_label_at(offset).unwrap().device_guid, guid);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn guarded_singleton_publication_checks_roots_and_owned_label_bytes() {
        use std::os::unix::fs::FileTypeExt;
        use tidefs_types_pool_label_core::features;

        const CAPACITY: u64 = 64 << 20;
        const RAW_HEADER: u64 = 270_336;
        let dir = tempfile::tempdir().unwrap();
        let path = if let Some(path) = std::env::var_os("TIDEFS_TEST_GUARDED_PUBLICATION_MEMBER") {
            let path = PathBuf::from(path);
            assert!(std::fs::metadata(&path).unwrap().file_type().is_block_device());
            path
        } else {
            temp_device(&dir, "member", CAPACITY)
        };
        let name = "guarded-publication";
        let config = PoolCreateConfig {
            pool_name: name.into(),
            pool_guid: Some([0xa3; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let created = PoolCreator::create_pool(std::slice::from_ref(&path), &config).unwrap();
        let pool = created.pool_guid;
        let member = created.device_guids[0];
        let disk = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let mut reader = File::open(&path).unwrap();
        let trailing = CAPACITY - POOL_LABEL_SIZE as u64;
        let guard_at = trailing - 4096;
        let mut header = [0; 80];
        disk.read_exact_at(&mut header, RAW_HEADER).unwrap();
        assert_eq!(&header[..8], b"TFSBLK2\0");
        header[..8].copy_from_slice(b"TFSBLK3\0");
        header[8..12].copy_from_slice(&3u32.to_le_bytes());
        let checksum = blake3::derive_key("TideFS guarded raw member header v3", &header[..48]);
        header[48..].copy_from_slice(&checksum);
        disk.write_all_at(&header, RAW_HEADER).unwrap();
        let mut guard = [0; 4096];
        guard[..8].copy_from_slice(b"TFSRBG1\0");
        guard[8..12].copy_from_slice(&1u32.to_le_bytes());
        guard[16..24].copy_from_slice(&1u64.to_le_bytes());
        let mut checksum = blake3::Hasher::new_derive_key("TideFS rebake guard sector v1");
        checksum.update(&header);
        checksum.update(&guard_at.to_le_bytes());
        checksum.update(&guard[..4064]);
        guard[4064..].copy_from_slice(checksum.finalize().as_bytes());
        disk.write_all_at(&guard, guard_at).unwrap();

        // Keep the roots and Store bytes from the real legacy creator. Only
        // the fixture changes the format and labels; no guarded writer runs.
        let mut encoded = [0; POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE];
        disk.read_exact_at(&mut encoded, trailing).unwrap();
        let mut label = decode_label(&encoded).unwrap();
        let layout = decode_device_layout_v1_bytes(&encoded).unwrap().unwrap();
        label.features_incompat |= features::REBAKE_GUARD_INCOMPAT;
        let label = seal_label_with_device_layout(label, Some(&layout)).unwrap();
        encode_label_with_device_layout(&label, Some(&layout), &mut encoded).unwrap();

        let verify = |file: &mut File, name| verify_guarded_singleton_publication(file, &path, pool, member, name);
        let hash_media = || {
            let mut hasher = blake3::Hasher::new();
            let mut bytes = [0; 64 << 10];
            for offset in (0..CAPACITY).step_by(bytes.len()) {
                disk.read_exact_at(&mut bytes, offset).unwrap();
                hasher.update(&bytes);
            }
            hasher.finalize()
        };
        let check = |file: &mut File, name, expected: Result<GuardedSingletonPublication, &str>| {
            disk.sync_all().unwrap();
            let before = hash_media();
            let observed = verify(file, name);
            match expected {
                Ok(state) => assert_eq!(observed.unwrap(), state),
                Err(reason) => {
                    let error = observed.unwrap_err().to_string();
                    assert!(error.contains(reason), "expected {reason:?}: {error}");
                }
            }
            assert_eq!(hash_media(), before);
        };

        let blank = [0; POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE];
        disk.write_all_at(&encoded, 0).unwrap();
        disk.write_all_at(&blank, trailing).unwrap();
        check(&mut reader, name, Err("requires the exact trailing label"));
        disk.write_all_at(&blank, 0).unwrap();
        check(&mut reader, name, Err("requires the exact trailing label"));
        disk.write_all_at(&encoded, trailing).unwrap();
        check(&mut reader, name, Ok(GuardedSingletonPublication::TrailingOnly));
        disk.write_all_at(&encoded, 0).unwrap();
        check(&mut reader, name, Ok(GuardedSingletonPublication::BothExact));
        check(&mut reader, "other-pool", Err("requires the exact trailing label"));

        for (at, reason) in [
            (COMMIT_RECORD_REGION_OFFSET, "requires exact initial fixed roots"),
            (COMMIT_RECORD_REGION_OFFSET + 4096, "requires exact initial fixed roots"),
            (INITIAL_SYSTEM_AREA_OFFSET + 2 * INITIAL_SYSTEM_AREA_BLOCK_SIZE, "requires exact initial fixed roots"),
            (COMMIT_RECORD_REGION_OFFSET - 1, "requires a blank or exact leading label"),
            (CAPACITY - 1, "requires the exact trailing label"),
        ] {
            let mut byte = [0];
            disk.read_exact_at(&mut byte, at).unwrap();
            disk.write_all_at(&[byte[0] ^ 1], at).unwrap();
            check(&mut reader, name, Err(reason));
            disk.write_all_at(&byte, at).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn create_pool_refuses_partial_guarded_provisioning_before_writes() {
        use std::os::unix::fs::{FileExt, FileTypeExt};

        const CAPACITY: u64 = 64 << 20;
        const RAW_HEADER: u64 = 270_336;
        let dir = tempfile::tempdir().unwrap();
        let path = if let Some(path) = std::env::var_os("TIDEFS_TEST_GUARDED_CREATE_MEMBER") {
            let path = PathBuf::from(path);
            assert!(std::fs::metadata(&path).unwrap().file_type().is_block_device());
            path
        } else {
            temp_device(&dir, "member", CAPACITY)
        };
        let mut disk = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        assert_eq!(disk.seek(SeekFrom::End(0)).unwrap(), CAPACITY);
        let pool = [0xa2; 16];
        let config = PoolCreateConfig {
            pool_name: "guarded-create-cut".into(),
            pool_guid: Some(pool),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let hash_media = || {
            let mut hasher = blake3::Hasher::new();
            let mut bytes = [0; 64 << 10];
            for at in (0..CAPACITY).step_by(bytes.len()) {
                disk.read_exact_at(&mut bytes, at).unwrap();
                hasher.update(&bytes);
            }
            hasher.finalize()
        };
        let try_create = |reason| {
            disk.sync_all().unwrap();
            let before = hash_media();
            let paths = std::slice::from_ref(&path);
            for create in [PoolCreator::create_pool, PoolCreator::create_pool_zeroed] {
                let error = create(paths, &config).unwrap_err().to_string();
                assert!(error.contains(reason), "expected {reason:?}: {error}");
                assert_eq!(hash_media(), before);
            }
        };

        disk.write_all_at(b"preserve unused media", CAPACITY / 2).unwrap();
        let mut header = [0; 80];
        header[..8].copy_from_slice(b"TFSBLK3\0");
        header[8..12].copy_from_slice(&3u32.to_le_bytes());
        header[12..16].copy_from_slice(&80u32.to_le_bytes());
        header[16..32].copy_from_slice(&pool);
        header[32..48].fill(1);
        let digest = blake3::derive_key("TideFS guarded raw member header v3", &header[..48]);
        header[48..].copy_from_slice(&digest);
        disk.write_all_at(&header, RAW_HEADER).unwrap();
        try_create("guarded raw member has a missing rebake guard");

        let guard_at = CAPACITY - POOL_LABEL_SIZE as u64 - 4096;
        disk.write_all_at(&[0; 80], RAW_HEADER).unwrap();
        // Even a torn guard with only the magic left is contradictory.
        disk.write_all_at(b"TFSRBG1\0", guard_at).unwrap();
        try_create("rebake guard magic survives without a raw Store header");
    }

    #[test]
    fn create_pool_refuses_exhausted_replay_keys_before_label_or_zero_writes() {
        let dir = tempfile::tempdir().unwrap();
        let devices = [
            temp_device(&dir, "dev0", MIN_DEVICE_BYTES),
            temp_device(&dir, "dev1", MIN_DEVICE_BYTES),
        ];
        let config = PoolCreateConfig {
            pool_name: "replay-key-exhausted".into(),
            pool_guid: Some([0xA2; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        for path in &devices {
            let mut file = OpenOptions::new().write(true).open(path).unwrap();
            file.seek(SeekFrom::Start(MIN_DEVICE_BYTES / 2)).unwrap();
            file.write_all(b"leave unused media alone").unwrap();
        }
        let device_hash = |path: &PathBuf| blake3::hash(&std::fs::read(path).unwrap());
        let before: Vec<_> = devices.iter().map(device_hash).collect();
        for zero in [false, true] {
            let mut attempts = 0;
            let result = PoolCreator::create_pool_inner(&devices, &config, zero, None, || {
                let mut guid = [1; 16];
                guid[15] = attempts as u8;
                attempts += 1;
                Ok(guid)
            });
            assert!(
                matches!(result, Err(CreateError::ReplayKeyConflict { device_path, .. }) if device_path == devices[1])
            );
            assert_eq!(attempts, 1 + DEVICE_GUID_ATTEMPTS);
            assert_eq!(devices.iter().map(device_hash).collect::<Vec<_>>(), before);
        }
    }

    #[test]
    fn create_pool_auto_generated_guid() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "autoguid".into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };

        let outcome = PoolCreator::create_pool(&[dev.clone()], &config).unwrap();
        // GUID must not be zero.
        assert_ne!(outcome.pool_guid, [0u8; 16]);
    }

    // -- label round-trip tests --

    #[test]
    fn labels_are_readable_after_creation() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "roundtrip".into(),
            pool_guid: Some([0xEFu8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };

        PoolCreator::create_pool(&[dev.clone()], &config).unwrap();

        // Re-open and read Label 0.
        let mut handle = CreationDevice::open(&dev, 0).unwrap();
        let label0 = handle.read_label_at(0).unwrap();
        assert_eq!(label0.pool_guid, [0xEFu8; 16]);
        assert_eq!(label0.pool_name_str(), "roundtrip");
        assert_eq!(label0.pool_state, PoolState::Exported);
        assert_eq!(label0.device_count, 1);
        assert_eq!(label0.commit_group, INITIAL_TXG);
        assert_eq!(label0.label_commit_group, INITIAL_TXG);
        assert_eq!(label0.system_area_pointer, INITIAL_SYSTEM_AREA_OFFSET);
        assert_eq!(label0.system_area_size, INITIAL_SYSTEM_AREA_SIZE);
        assert!(verify_label_checksum(&label0));
    }

    #[test]
    fn create_pool_writes_kmod_readable_committed_root_system_area() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let pool_guid = [0x41u8; 16];
        let config = PoolCreateConfig {
            pool_name: "kmodroot".into(),
            pool_guid: Some(pool_guid),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };

        PoolCreator::create_pool(&[dev.clone()], &config).unwrap();

        let mut handle = CreationDevice::open(&dev, 0).unwrap();
        let label = handle.read_label_at(0).unwrap();
        let mut area = vec![0u8; label.system_area_size as usize];
        handle
            .file
            .seek(SeekFrom::Start(label.system_area_pointer))
            .unwrap();
        handle.file.read_exact(&mut area).unwrap();

        assert_eq!(&area[0..4], &tidefs_types_pool_label_core::VCRL_MAGIC);
        assert_eq!(u32::from_le_bytes(area[4..8].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(area[8..12].try_into().unwrap()), 1);

        let entry_off = 12;
        assert_eq!(
            u64::from_le_bytes(area[entry_off..entry_off + 8].try_into().unwrap()),
            INITIAL_ROOT_INO
        );
        assert_eq!(
            &area[entry_off + 8..entry_off + 40],
            &pool_guid_to_uuid32(&pool_guid)
        );
        assert_eq!(
            u64::from_le_bytes(area[entry_off + 40..entry_off + 48].try_into().unwrap()),
            INITIAL_TXG
        );
        let digest: [u8; 32] = area[entry_off + 48..entry_off + 80].try_into().unwrap();
        assert_eq!(
            digest,
            tidefs_types_pool_label_core::compute_vcrl_entry_digest(
                INITIAL_ROOT_INO,
                &pool_guid_to_uuid32(&pool_guid),
                INITIAL_TXG
            )
        );

        let payload_end = 12 + 80;
        let stored_footer = &area[payload_end..payload_end + 32];
        let mut hasher = blake3::Hasher::new();
        hasher.update(&area[..payload_end]);
        assert_eq!(stored_footer, hasher.finalize().as_bytes());

        let vrbt_off = (3 * INITIAL_SYSTEM_AREA_BLOCK_SIZE) as usize;
        let vrbt = CommittedRootBlock::from_bytes(
            &area[vrbt_off..vrbt_off + CommittedRootBlock::WIRE_SIZE],
        )
        .unwrap();
        assert!(CommitGroupWriter::verify_root_block(&vrbt));
        assert_eq!(vrbt.commit_group_id, CommitGroupId(INITIAL_TXG));
        assert_eq!(vrbt.namespace_root, INITIAL_ROOT_INO);
        assert_eq!(vrbt.inode_table_root, INITIAL_STATE_AREA_OFFSET);
        assert_eq!(vrbt.extent_map_root, INITIAL_STATE_AREA_OFFSET);
        assert_eq!(vrbt.intent_log_tail, 0);

        let root_sector = (INITIAL_SYSTEM_AREA_OFFSET + 3 * INITIAL_SYSTEM_AREA_BLOCK_SIZE)
            / INITIAL_SYSTEM_AREA_BLOCK_SIZE;
        for pointer_off in [
            INITIAL_SYSTEM_AREA_BLOCK_SIZE as usize,
            (2 * INITIAL_SYSTEM_AREA_BLOCK_SIZE) as usize,
        ] {
            let pointer = &area[pointer_off..pointer_off + INITIAL_VCRP_RECORD_SIZE];
            assert_eq!(&pointer[0..4], b"VCRP");
            assert_eq!(u32::from_le_bytes(pointer[4..8].try_into().unwrap()), 1);
            assert_eq!(
                u64::from_le_bytes(pointer[8..16].try_into().unwrap()),
                INITIAL_TXG
            );
            assert_eq!(
                u64::from_le_bytes(pointer[16..24].try_into().unwrap()),
                root_sector
            );
            assert_eq!(
                u64::from_le_bytes(pointer[24..32].try_into().unwrap()),
                INITIAL_TXG
            );
            assert_eq!(&pointer[32..64], &vrbt.block_hash);
            let pointer_hash: [u8; 32] = blake3::hash(&pointer[..INITIAL_VCRP_HEADER_SIZE]).into();
            assert_eq!(
                &pointer[INITIAL_VCRP_HASH_OFFSET..INITIAL_VCRP_RECORD_SIZE],
                &pointer_hash
            );
        }
    }

    #[test]
    fn dual_copy_labels_at_both_offsets() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "dualcopy".into(),
            pool_guid: Some([0x11u8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };

        PoolCreator::create_pool(&[dev.clone()], &config).unwrap();

        let mut handle = CreationDevice::open(&dev, 0).unwrap();

        // Label 0 at offset 0.
        let label0 = handle.read_label_at(0).unwrap();
        assert_eq!(label0.pool_guid, [0x11u8; 16]);
        assert!(verify_label_checksum(&label0));

        // Label 1 at capacity - POOL_LABEL_SIZE.
        let label1_offset = handle.capacity_bytes - POOL_LABEL_SIZE as u64;
        let label1 = handle.read_label_at(label1_offset).unwrap();
        assert_eq!(label1.pool_guid, [0x11u8; 16]);
        assert_eq!(label1.pool_name_str(), "dualcopy");
        assert!(verify_label_checksum(&label1));

        // Both labels must have identical content (except possibly checksum
        // — the checksum field itself is part of the hashed payload so
        // identical labels produce identical checksums).
        assert_eq!(label0.checksum, label1.checksum);
        assert_eq!(label0.magic, label1.magic);
        assert_eq!(label0.pool_guid, label1.pool_guid);
        assert_eq!(label0.device_guid, label1.device_guid);
    }

    #[test]
    fn dual_copy_recovery_when_label0_corrupted() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "recoverable".into(),
            pool_guid: Some([0x22u8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };

        PoolCreator::create_pool(&[dev.clone()], &config).unwrap();

        let mut handle = CreationDevice::open(&dev, 0).unwrap();

        // Corrupt Label 0 by overwriting its first byte.
        let mut buf = vec![0u8; POOL_LABEL_SIZE];
        {
            use std::io::Read;
            handle.file.seek(SeekFrom::Start(0)).unwrap();
            handle.file.read_exact(&mut buf).unwrap();
        }
        buf[0] ^= 0xFF;
        handle.file.seek(SeekFrom::Start(0)).unwrap();
        handle.file.write_all(&buf).unwrap();
        handle.file.flush().unwrap();

        // Label 0 should now fail checksum.
        let result0 = handle.read_label_at(0);
        assert!(result0.is_err());

        // Label 1 should still be intact.
        let label1_offset = handle.capacity_bytes - POOL_LABEL_SIZE as u64;
        let label1 = handle.read_label_at(label1_offset).unwrap();
        assert_eq!(label1.pool_guid, [0x22u8; 16]);
        assert!(verify_label_checksum(&label1));
    }

    // -- committed-root tests --

    #[test]
    fn committed_root_present_after_creation() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "withroot".into(),
            pool_guid: Some([0x33u8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };

        let outcome = PoolCreator::create_pool(&[dev.clone()], &config).unwrap();
        assert!(outcome.committed_root.is_valid());
        assert_eq!(outcome.committed_root.epoch_number, 1);
        assert_eq!(outcome.committed_root.root.commit_group_id.0, 1);
        assert_eq!(outcome.committed_root.dirty_object_count, 0);
    }

    #[test]
    fn committed_root_recoverable_from_disk() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "recoverroot".into(),
            pool_guid: Some([0x44u8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };

        PoolCreator::create_pool(&[dev.clone()], &config).unwrap();

        // Use the existing recovery function from committed_root.rs.
        let mut f = File::open(&dev).unwrap();
        let recovered = crate::committed_root::recover_committed_root_from_file(&mut f, None)
            .unwrap()
            .expect("committed root must be present after pool creation");

        assert_eq!(recovered.epoch_number, 1);
        assert_eq!(recovered.root.commit_group_id.0, 1);
        assert_eq!(recovered.dirty_object_count, 0);
        assert!(recovered.is_valid());
    }

    // -- error path tests --

    #[test]
    fn no_devices_error() {
        let config = PoolCreateConfig {
            pool_name: "empty".into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let result = PoolCreator::create_pool(&[], &config);
        assert!(matches!(result, Err(CreateError::NoDevices)));
    }

    #[test]
    fn device_too_small_rejected() {
        let dir = tempfile::tempdir().unwrap();
        // Create a file smaller than MIN_DEVICE_BYTES.
        let tiny = temp_device(&dir, "tiny", 1024);
        let config = PoolCreateConfig {
            pool_name: "tiny".into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let result = PoolCreator::create_pool(&[tiny], &config);
        assert!(matches!(result, Err(CreateError::DeviceTooSmall { .. })));
    }

    #[test]
    fn device_already_labeled_with_different_pool() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config_a = PoolCreateConfig {
            pool_name: "pool_a".into(),
            pool_guid: Some([0xAAu8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        PoolCreator::create_pool(&[dev.clone()], &config_a).unwrap();

        // Try to create a different pool on the same device.
        let config_b = PoolCreateConfig {
            pool_name: "pool_b".into(),
            pool_guid: Some([0xBBu8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let result = PoolCreator::create_pool(&[dev.clone()], &config_b);
        assert!(matches!(
            result,
            Err(CreateError::DeviceAlreadyLabeled { .. })
        ));
    }

    #[test]
    fn device_nonexistent() {
        let config = PoolCreateConfig {
            pool_name: "ghost".into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let result =
            PoolCreator::create_pool(&[PathBuf::from("/nonexistent/device/ghost")], &config);
        assert!(matches!(result, Err(CreateError::DeviceOpen { .. })));
    }

    #[test]
    fn directory_device_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let config = PoolCreateConfig {
            pool_name: "directory".into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let result = PoolCreator::create_pool(&[dir.path().to_path_buf()], &config);
        match result {
            Err(CreateError::DeviceOpen { msg, .. }) => assert!(msg.contains("directory")),
            other => panic!("expected directory DeviceOpen error, got {other:?}"),
        }
    }

    #[test]
    fn exact_min_size_device_succeeds() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "exact".into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let result = PoolCreator::create_pool(&[dev], &config);
        assert!(result.is_ok());
    }

    #[test]
    fn create_pool_bootstrap_refuses_second_creator_without_mutation() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let held = CreationDevice::open(&dev, 0).expect("hold first creator lock");
        let before = std::fs::read(&dev).expect("snapshot locked device");
        let config = PoolCreateConfig {
            pool_name: "second-creator".into(),
            pool_guid: Some([0xA6; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };

        match PoolCreator::create_pool(std::slice::from_ref(&dev), &config) {
            Err(CreateError::DeviceLockBusy { device_path }) => assert_eq!(device_path, dev),
            other => panic!("expected competing creator refusal, got {other:?}"),
        }
        assert_eq!(
            std::fs::read(&dev).expect("reread locked device"),
            before,
            "competing creator changed media"
        );
        drop(held);
    }

    // -- label content tests --

    #[test]
    fn label_contains_device_capacity() {
        let size = MIN_DEVICE_BYTES + 4096;
        let (_dir, dev) = setup_single_device(size);
        let config = PoolCreateConfig {
            pool_name: "capacity".into(),
            pool_guid: Some([0xCCu8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        PoolCreator::create_pool(&[dev.clone()], &config).unwrap();

        let mut handle = CreationDevice::open(&dev, 0).unwrap();
        let label = handle.read_label_at(0).unwrap();
        assert_eq!(label.device_capacity_bytes, size);
    }

    #[test]
    fn label_device_index_correct() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = temp_device(&dir, "dev0", MIN_DEVICE_BYTES);
        let dev1 = temp_device(&dir, "dev1", MIN_DEVICE_BYTES);

        let config = PoolCreateConfig {
            pool_name: "indexed".into(),
            pool_guid: Some([0xDDu8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        PoolCreator::create_pool(&[dev0.clone(), dev1.clone()], &config).unwrap();

        let mut h0 = CreationDevice::open(&dev0, 0).unwrap();
        let l0 = h0.read_label_at(0).unwrap();
        assert_eq!(l0.device_index, 0);
        assert_eq!(l0.device_count, 2);

        let mut h1 = CreationDevice::open(&dev1, 0).unwrap();
        let l1 = h1.read_label_at(0).unwrap();
        assert_eq!(l1.device_index, 1);
        assert_eq!(l1.device_count, 2);
    }

    #[test]
    fn replicated_policy_is_persisted_in_labels_and_outcome() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = temp_device(&dir, "dev0", MIN_DEVICE_BYTES);
        let dev1 = temp_device(&dir, "dev1", MIN_DEVICE_BYTES);

        let config = PoolCreateConfig {
            pool_name: "replicated".into(),
            pool_guid: Some([0xD0u8; 16]),
            redundancy: RedundancyPolicy::replicated(2),
            encryption_key: None,
            clustered: false,
        };
        let outcome = PoolCreator::create_pool(&[dev0.clone(), dev1.clone()], &config).unwrap();
        assert_eq!(outcome.redundancy, RedundancyPolicy::replicated(2));

        let mut h0 = CreationDevice::open(&dev0, 0).unwrap();
        let l0 = h0.read_label_at(0).unwrap();
        assert_eq!(l0.redundancy_policy, RedundancyPolicy::replicated(2));

        let mut h1 = CreationDevice::open(&dev1, 0).unwrap();
        let l1 = h1.read_label_at(0).unwrap();
        assert_eq!(l1.redundancy_policy, RedundancyPolicy::replicated(2));
    }

    #[test]
    fn erasure_policy_is_persisted_in_labels_and_outcome() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = temp_device(&dir, "dev0", MIN_DEVICE_BYTES);
        let dev1 = temp_device(&dir, "dev1", MIN_DEVICE_BYTES);
        let dev2 = temp_device(&dir, "dev2", MIN_DEVICE_BYTES);

        let config = PoolCreateConfig {
            pool_name: "erasure".into(),
            pool_guid: Some([0xD1u8; 16]),
            redundancy: RedundancyPolicy::erasure(2, 1),
            encryption_key: None,
            clustered: false,
        };
        let outcome =
            PoolCreator::create_pool(&[dev0.clone(), dev1.clone(), dev2.clone()], &config).unwrap();
        assert_eq!(outcome.redundancy, RedundancyPolicy::erasure(2, 1));

        for dev in [&dev0, &dev1, &dev2] {
            let mut handle = CreationDevice::open(dev, 0).unwrap();
            let label = handle.read_label_at(0).unwrap();
            assert_eq!(label.redundancy_policy, RedundancyPolicy::erasure(2, 1));
        }
    }

    #[test]
    fn replicated_policy_width_larger_than_device_count_is_rejected() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "too-wide".into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(2),
            encryption_key: None,
            clustered: false,
        };
        let result = PoolCreator::create_pool(&[dev], &config);
        match result {
            Err(CreateError::InvalidRedundancyPolicy { reason, .. }) => {
                assert!(reason.contains("requires at least 2"));
            }
            other => panic!("expected InvalidRedundancyPolicy, got {other:?}"),
        }
    }

    #[test]
    fn erasure_policy_width_larger_than_device_count_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = temp_device(&dir, "dev0", MIN_DEVICE_BYTES);
        let dev1 = temp_device(&dir, "dev1", MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "too-wide-erasure".into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::erasure(2, 1),
            encryption_key: None,
            clustered: false,
        };
        let result = PoolCreator::create_pool(&[dev0, dev1], &config);
        match result {
            Err(CreateError::InvalidRedundancyPolicy { reason, .. }) => {
                assert!(reason.contains("requires at least 3"));
            }
            other => panic!("expected InvalidRedundancyPolicy, got {other:?}"),
        }
    }

    #[test]
    fn labels_have_proper_feature_flags() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "features".into(),
            pool_guid: Some([0xEEu8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        PoolCreator::create_pool(&[dev.clone()], &config).unwrap();

        let mut handle = CreationDevice::open(&dev, 0).unwrap();
        let label = handle.read_label_at(0).unwrap();
        // features_incompat must include POOL_LABEL_V1 (0x01).
        assert_eq!(
            label.features_incompat & tidefs_types_pool_label_core::features::POOL_LABEL_V1,
            tidefs_types_pool_label_core::features::POOL_LABEL_V1
        );
        // features_compat must include DEVICE_CLASS_AWARE (0x01);
        // the encode path may also set DEVICE_HEALTH_STATE (0x80).
        assert_eq!(
            label.features_compat & tidefs_types_pool_label_core::features::DEVICE_CLASS_AWARE,
            tidefs_types_pool_label_core::features::DEVICE_CLASS_AWARE
        );
    }

    #[test]
    fn create_pool_persists_device_layout_sidecar_in_dual_labels() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "layout-sidecar".into(),
            pool_guid: Some([0x4Cu8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        PoolCreator::create_pool(&[dev.clone()], &config).unwrap();

        let mut handle = CreationDevice::open(&dev, 0).unwrap();
        let label1_offset = handle.capacity_bytes - POOL_LABEL_SIZE as u64;
        for offset in [0, label1_offset] {
            let raw = read_raw_label_at(&mut handle, offset);
            let label = decode_label(&raw).unwrap();
            assert_ne!(
                label.features_compat & tidefs_types_pool_label_core::features::DEVICE_LAYOUT_V1,
                0
            );

            let layout_bytes = tidefs_types_pool_label_core::decode_device_layout_v1_bytes(&raw)
                .unwrap()
                .expect("layout sidecar");
            let layout = decode_device_layout_v1(&layout_bytes).unwrap();
            assert_eq!(layout.device_size_bytes, handle.capacity_bytes);
        }
    }

    #[test]
    fn pool_state_is_exported_after_creation() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "exported".into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let outcome = PoolCreator::create_pool(&[dev.clone()], &config).unwrap();
        assert_eq!(outcome.state, PoolState::Exported);

        let mut handle = CreationDevice::open(&dev, 0).unwrap();
        let label = handle.read_label_at(0).unwrap();
        assert_eq!(label.pool_state, PoolState::Exported);
    }

    // -- strict fresh-bootstrap retry tests --

    #[test]
    fn create_pool_bootstrap_fresh_retry_adopts_generated_pool_and_device_guids() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "fresh-retry".into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };

        let outcome1 = PoolCreator::create_pool(&[dev.clone()], &config).unwrap();
        let outcome2 = PoolCreator::create_pool(&[dev.clone()], &config).unwrap();

        assert_eq!(outcome2.pool_guid, outcome1.pool_guid);
        assert_eq!(outcome2.device_guids, outcome1.device_guids);
    }

    #[test]
    fn create_pool_bootstrap_accepts_valid_and_blank_interrupted_label_pair() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "label-retry".into(),
            pool_guid: Some([0xA1; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let first = PoolCreator::create_pool(&[dev.clone()], &config).unwrap();

        // Simulate interruption while publishing the leading label header.
        // Fixed-root bytes elsewhere in the overlapping reservation remain.
        let mut file = OpenOptions::new().write(true).open(&dev).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(&vec![0; POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE])
            .unwrap();
        file.sync_all().unwrap();

        let retried = PoolCreator::create_pool(&[dev.clone()], &config).unwrap();
        assert_eq!(retried.pool_guid, first.pool_guid);
        assert_eq!(retried.device_guids, first.device_guids);

        let mut handle = CreationDevice::open(&dev, 0).unwrap();
        let leading = handle.read_label_at(0).unwrap();
        let trailing = handle
            .read_label_at(handle.capacity_bytes - POOL_LABEL_SIZE as u64)
            .unwrap();
        assert_eq!(leading, trailing);
    }

    #[test]
    fn create_pool_bootstrap_converges_partially_labelled_member_set() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = temp_device(&dir, "dev0", MIN_DEVICE_BYTES);
        let dev1 = temp_device(&dir, "dev1", MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "member-label-retry".into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let first = PoolCreator::create_pool(&[dev0.clone(), dev1.clone()], &config).unwrap();

        let (leading, trailing) = {
            let mut member1 = CreationDevice::open(&dev1, 1).unwrap();
            let trailing_offset = member1.capacity_bytes - POOL_LABEL_SIZE as u64;
            (
                read_raw_label_at(&mut member1, 0),
                read_raw_label_at(&mut member1, trailing_offset),
            )
        };
        for path in [&dev0, &dev1] {
            let file = OpenOptions::new().write(true).open(path).unwrap();
            file.set_len(0).unwrap();
            file.set_len(MIN_DEVICE_BYTES).unwrap();
            file.sync_all().unwrap();
        }
        let mut member1 = OpenOptions::new().write(true).open(&dev1).unwrap();
        member1
            .write_all(&leading[..POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE])
            .unwrap();
        member1
            .seek(SeekFrom::Start(MIN_DEVICE_BYTES - POOL_LABEL_SIZE as u64))
            .unwrap();
        member1
            .write_all(&trailing[..POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE])
            .unwrap();
        member1.sync_all().unwrap();

        // The blank first member cannot take the key of the durable second one.
        let mut collision = first.device_guids[1];
        collision[15] ^= 1;
        let mut draws = [collision, first.device_guids[0]].into_iter();
        let retried =
            PoolCreator::create_pool_inner(&[dev0.clone(), dev1.clone()], &config, false, None, || {
                Ok(draws.next().expect("only two GUID draws needed"))
            })
            .unwrap();
        assert_eq!(retried.pool_guid, first.pool_guid);
        assert_eq!(retried.device_guids, first.device_guids);

        let converged = PoolCreator::create_pool(&[dev0, dev1], &config).unwrap();
        assert_eq!(converged.pool_guid, retried.pool_guid);
        assert_eq!(converged.device_guids, retried.device_guids);
    }

    #[test]
    fn create_pool_bootstrap_encrypted_fresh_retry_converges() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "encrypted-bootstrap".into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: Some(StoreKey::generate()),
            clustered: false,
        };

        let first = PoolCreator::create_pool(&[dev.clone()], &config).unwrap();
        let retried = PoolCreator::create_pool(&[dev], &config).unwrap();

        assert!(retried.encrypted);
        assert_eq!(retried.pool_guid, first.pool_guid);
        assert_eq!(retried.device_guids, first.device_guids);
        assert_eq!(
            retried.encryption_key_fingerprint,
            first.encryption_key_fingerprint
        );
    }

    #[test]
    fn create_pool_bootstrap_refuses_used_same_guid_pool() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "used-pool".into(),
            pool_guid: Some([0xA2; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        PoolCreator::create_pool(&[dev.clone()], &config).unwrap();

        let pool_config = tidefs_local_object_store::PoolConfig {
            name: config.pool_name.clone(),
            root_path: _dir.path().join("metadata"),
            devices: vec![tidefs_local_object_store::DeviceConfig {
                path: dev.clone(),
                backing: tidefs_local_object_store::DeviceBacking::RegularFileDev,
                class: tidefs_local_object_store::DeviceClass::Data,
                media_class: Default::default(),
                kind: tidefs_local_object_store::DeviceKind::Block { path: dev.clone() },
                compression: None,
                encryption: None,
            }],
        };
        let mut pool_properties = tidefs_local_object_store::PoolProperties::default();
        pool_properties.redundancy_policy =
            tidefs_local_object_store::PoolRedundancyPolicy::replicated(1);
        let mut pool = tidefs_local_object_store::Pool::open(
            pool_config,
            pool_properties,
            &tidefs_local_object_store::StoreOptions::default(),
        )
        .unwrap();
        pool.put(
            tidefs_local_object_store::DeviceIoClass::Data,
            tidefs_local_object_store::ObjectKey::from_name(b"used-pool"),
            b"live payload",
        )
        .unwrap();
        pool.sync_all().unwrap();
        drop(pool);

        let before = std::fs::read(&dev).unwrap();
        let result = PoolCreator::create_pool(std::slice::from_ref(&dev), &config);
        assert!(
            matches!(
                &result,
                Err(CreateError::Store(StoreError::InvalidOptions { .. }))
            ) || matches!(&result, Err(CreateError::AmbiguousMedia { reason, .. }) if reason.contains("label has unexpected extension bytes")),
            "{result:?}"
        );
        assert!(
            std::fs::read(&dev).unwrap() == before,
            "refusal modified a used member"
        );
    }

    #[test]
    fn create_pool_bootstrap_refuses_stale_label_extension_bytes() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "stale-label-extension".into(),
            pool_guid: Some([0xA4; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        PoolCreator::create_pool(&[dev.clone()], &config).unwrap();

        let mut file = OpenOptions::new().write(true).open(&dev).unwrap();
        file.seek(SeekFrom::Start(
            MIN_DEVICE_BYTES - POOL_LABEL_SIZE as u64
                + POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE as u64,
        ))
        .unwrap();
        file.write_all(&[0xA5]).unwrap();
        file.sync_all().unwrap();

        assert!(matches!(
            PoolCreator::create_pool(&[dev], &config),
            Err(CreateError::AmbiguousMedia { reason, .. })
                if reason.contains("extension bytes")
        ));
    }

    #[test]
    fn create_pool_bootstrap_refuses_reordered_missing_and_extra_members() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = temp_device(&dir, "dev0", MIN_DEVICE_BYTES);
        let dev1 = temp_device(&dir, "dev1", MIN_DEVICE_BYTES);
        let dev2 = temp_device(&dir, "dev2", MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "exact-topology".into(),
            pool_guid: Some([0xA3; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        PoolCreator::create_pool(&[dev0.clone(), dev1.clone()], &config).unwrap();

        for attempted in [
            vec![dev1.clone(), dev0.clone()],
            vec![dev0.clone()],
            vec![dev0, dev1, dev2],
        ] {
            assert!(matches!(
                PoolCreator::create_pool(&attempted, &config),
                Err(CreateError::AmbiguousMedia { .. })
            ));
        }
    }

    // -- CreateError Display test --

    #[test]
    fn create_error_display() {
        let err = CreateError::NoDevices;
        assert!(format!("{err}").contains("no devices"));

        let err = CreateError::DeviceOpen {
            device_path: PathBuf::from("/dev/sda"),
            msg: "permission denied".into(),
        };
        let s = format!("{err}");
        assert!(s.contains("/dev/sda"));
        assert!(s.contains("permission denied"));

        let err = CreateError::DeviceTooSmall {
            device_path: PathBuf::from("/dev/sdb"),
            capacity_bytes: 1000,
            required_bytes: 500000,
        };
        let s = format!("{err}");
        assert!(s.contains("/dev/sdb"));
        assert!(s.contains("1000"));
        assert!(s.contains("500000"));

        let err = CreateError::DeviceAlreadyLabeled {
            device_path: PathBuf::from("/dev/sdc"),
            existing_pool_guid: [0xABu8; 16],
        };
        let s = format!("{err}");
        assert!(s.contains("/dev/sdc"));
        assert!(s.contains("already labeled"));
    }

    #[test]
    fn clustered_pool_labels_have_clustered_feature_flags() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "clustered".into(),
            pool_guid: Some([0x77u8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: true,
        };
        let outcome = PoolCreator::create_pool(&[dev.clone()], &config).unwrap();
        assert_eq!(outcome.device_guids.len(), 1);
        assert_ne!(outcome.device_guids[0], [0u8; 16]);

        let mut handle = CreationDevice::open(&dev, 0).unwrap();
        let label = handle.read_label_at(0).unwrap();
        assert!(label.is_clustered(), "clustered feature flags must be set");
    }

    #[test]
    fn non_clustered_pool_labels_missing_clustered_flags() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "nonclustered".into(),
            pool_guid: Some([0x88u8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let outcome = PoolCreator::create_pool(&[dev.clone()], &config).unwrap();
        assert_eq!(outcome.device_guids.len(), 1);
        let mut handle = CreationDevice::open(&dev, 0).unwrap();
        let label = handle.read_label_at(0).unwrap();
        assert!(
            !label.is_clustered(),
            "clustered flags must not be set for non-clustered pool"
        );
    }

    #[test]
    fn outcome_device_guids_match_label_device_guids() {
        let (_dir, dev) = setup_single_device(MIN_DEVICE_BYTES);
        let config = PoolCreateConfig {
            pool_name: "guids".into(),
            pool_guid: Some([0x99u8; 16]),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        let outcome = PoolCreator::create_pool(&[dev.clone()], &config).unwrap();
        let mut handle = CreationDevice::open(&dev, 0).unwrap();
        let label = handle.read_label_at(0).unwrap();
        assert_eq!(
            outcome.device_guids[0], label.device_guid,
            "PoolCreateOutcome.device_guids must match label device_guid"
        );
    }
}
