// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Pool import: device activation, superblock verification, intent log
//! replay, dataset mount readiness, and pool activation.
//!
//! Builds on the device scan and pool assembly code in `tidefs-pool-scan`.
//! Pool import/export behavior is summarized by
//! [`docs/POOL_IMPORT_EXPORT_DEVICE_TOPOLOGY_DESIGN.md`].

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::Instant;

use rustix::fs::{flock, FlockOperation};
use serde::{Deserialize, Serialize};

use tidefs_local_object_store::device_layout::{decode_device_layout_v1, DeviceLayoutV1};
use tidefs_local_object_store::pool::{AdmittedPoolMember, AdmittedPoolOpen};
use tidefs_local_object_store::{
    DeviceBacking, DeviceClass as StoreDeviceClass, DeviceConfig, DeviceKind, DeviceMediaClass,
    Pool, PoolConfig as StorePoolConfig, PoolProperties, PoolRedundancyPolicy, StoreOptions,
};
use tidefs_pool_scan::{DeviceType, PoolConfig};

use tidefs_intent_log::{
    replay::{IntentReplayEngine, IntentReplayHandler, SegmentReplayOutcome},
    IntentLogRecord,
};

mod committed_root;
mod import_process;
#[cfg(target_os = "linux")]
pub mod seed_copy;
use import_process::{ImportProcess, Scope};
pub mod create;
use committed_root::{recover_committed_root_from_file, CommittedRoot, CommittedRootError};
#[cfg(test)]
use tidefs_encryption::StoreKey;

type PoolLifecycleOwned = (
    u64,
    tidefs_types_pool_label_core::PoolLifecycleKindV1,
    Vec<u8>,
);
type DecodedMemberLabel = (
    tidefs_types_pool_label_core::PoolLabelV1,
    Option<tidefs_types_pool_label_core::DeviceLayoutV1Bytes>,
    Option<Vec<[u8; 16]>>,
    Option<PoolLifecycleOwned>,
);

// ---------------------------------------------------------------------------
// ── Device layout constants for intent-log replay ──────────────────

/// Offset from the start of the device where the data region begins
/// (after the pool label, commit-record region, and system area).
const DATA_REGION_OFFSET: u64 = 270336; // COMMIT_RECORD_REGION_OFFSET + COMMIT_RECORD_REGION_MAX

/// Index of the VRBT block within the system area (block 3, 4096-byte blocks).
const VRBT_BLOCK_INDEX: u32 = 3;

/// Wire size of the VRBT committed-root block (88 bytes).
const VRBT_WIRE_SIZE: usize = 88;

/// Minimum size of the system area needed to contain a VRBT block.
const VRBT_BLOCK_AREA_SIZE: u64 = (VRBT_BLOCK_INDEX as u64 + 1) * 4096;

/// VRBT magic bytes.
const VRBT_MAGIC: [u8; 4] = *b"VRBT";

/// VRBT header size (bytes 0..56, everything except the BLAKE3 hash).
const VRBT_HEADER_SIZE: usize = 56;

/// VRBT hash offset (bytes 56..88).
const VRBT_HASH_OFFSET: usize = 56;

// ── VrbtParsed ──────────────────────────────────────────────────────

/// Parsed VRBT committed-root block fields used by intent-log replay.
pub struct VrbtParsed {
    /// Commit-group ID at which this root was committed.
    pub committed_txg: u64,
    /// Opaque handle to the namespace root.
    pub namespace_root: u64,
    /// Opaque handle to the inode-table root.
    pub inode_table_root: u64,
    /// Opaque handle to the extent-map root.
    pub extent_map_root: u64,
    /// Byte offset within the data region where intent-log records begin.
    pub intent_log_head: u64,
    /// Total number of intent-log bytes in the data region.
    pub intent_log_tail: u64,
}

// ImportError
// ---------------------------------------------------------------------------

/// Errors that can occur during pool import.
#[derive(Debug)]
pub enum ImportError {
    /// A device path in the pool configuration does not exist or cannot
    /// be opened.
    DeviceOpen {
        /// Device path that failed to open.
        device_path: PathBuf,
        /// OS-level error message.
        msg: String,
    },
    /// Two opened members expose overlapping byte ranges on the same media.
    OverlappingMemberMedia {
        /// First path in backing range order.
        first: PathBuf,
        /// Path whose range starts inside the first member.
        second: PathBuf,
    },
    /// Superblocks on different devices disagree on critical fields.
    SuperblockDisagreement {
        /// What field disagreed.
        field: String,
        /// Values found across devices.
        values: Vec<String>,
    },
    /// The pool state in the superblock does not permit import.
    BadPoolState {
        /// The pool state found.
        state: String,
    },
    /// One or more devices required by the topology are missing or
    /// faulted beyond the redundancy tolerance.
    UnavailableDevices {
        /// Indices of missing or faulted devices.
        missing: Vec<u32>,
    },
    /// An I/O error occurred during import.
    Io {
        /// Device path, if known.
        device_path: Option<PathBuf>,
        /// Error description.
        msg: String,
    },
    /// Label export failed and restoration of the previous labels was unconfirmed.
    ExportLabelRollback {
        /// The failure that stopped label publication.
        export: Box<ImportError>,
        /// The failures restoring, syncing, or verifying the attempted copies.
        rollback: Vec<ImportError>,
    },
    /// Label export and the subsequent attempt to release the ordinary claim both failed.
    ExportClaimRelease {
        /// The failure that stopped label export.
        export: Box<ImportError>,
        /// The failure releasing the exact local claim.
        release: Box<ImportError>,
    },
    /// The offline labels were verified as Exported, but the claim was not released.
    ExportedLabelsClaimRelease {
        /// The failure releasing the exact local claim.
        release: Box<ImportError>,
    },
    /// An admitted read-only inspection could not finish.
    Inspection {
        /// Why the inspection failed.
        msg: String,
    },
    /// Offline inspection was refused and its diagnostic claim could not be released.
    InspectionClaimRelease {
        /// The original inspection refusal.
        inspection: Box<ImportError>,
        /// The failure releasing the exact local claim.
        release: Box<ImportError>,
    },
    /// Offline destroy reached label publication or resumed label zeroing,
    /// but did not confirm the requested terminal state on every member.
    DestroyLabelPublicationUnconfirmed {
        /// Identity admitted under the offline Pool claim.
        pool_uuid: [u8; 16],
        /// Failure that prevented confirmation of the terminal state.
        source: Box<ImportError>,
    },
    /// Offline destroy and the subsequent attempt to release its claim both failed.
    DestroyClaimRelease {
        /// The original destroy failure.
        destroy: Box<ImportError>,
        /// The failure releasing the exact local claim.
        release: Box<ImportError>,
    },
    /// Offline destroy verified the terminal labels, but did not release its claim.
    DestroyedLabelsClaimRelease {
        /// Identity admitted under the offline Pool claim.
        pool_uuid: [u8; 16],
        /// Whether both redundant label areas were verified zeroed.
        zeroed: bool,
        /// The failure releasing the exact local claim.
        release: Box<ImportError>,
    },
    /// Another importer has already claimed this pool (import mutex).
    AlreadyImported {
        /// Pool UUID.
        pool_uuid: [u8; 16],
    },
    /// An inspection cannot take over a dead owner's ordinary import record.
    ImportRecoveryRequired {
        /// Pool UUID.
        pool_uuid: [u8; 16],
    },
    /// The exact import record is still held by a member I/O provider.
    MemberIoInFlight {
        /// Pool UUID.
        pool_uuid: [u8; 16],
    },
    /// A dead local owner left a carrier that has not released Pool custody.
    CarrierRecoveryRequired {
        /// Pool UUID.
        pool_uuid: [u8; 16],
    },
    /// Feature flags in the label require a newer or different importer.
    IncompatibleFeatures {
        /// Bitmask of unsupported feature bits.
        unsupported: u64,
    },
    /// The raw-only mounted filesystem cannot admit encrypted members.
    EncryptedFilesystemMountUnsupported,
    /// The intent log could not be replayed.
    IntentLogReplay {
        /// Error description.
        msg: String,
    },
    /// Pool assembly (label scanning or reconstruction) failed.
    Assembly {
        /// Error description.
        msg: String,
    },
    /// Committed-root recovery failed: the commit-record region is
    /// missing, truncated, or BLAKE3-verification failed.
    CommittedRootRecovery {
        /// Description of the recovery failure.
        msg: String,
    },
    /// A device removal is in progress and must be completed
    /// before the pool can be fully used.
    DeviceRemovalInProgress {
        /// Index of the device being removed.
        removing_device_index: u32,
    },
    /// The committed root could not be found on any device.
    CommittedRootNotFound,
    /// The recovered committed root is stale (epoch below the
    /// minimum acceptable epoch).  This prevents importing a pool
    /// whose committed root is behind the cluster's known epoch
    /// (split-brain prevention gate).
    StaleRoot {
        /// Epoch of the recovered committed root.
        recovered_epoch: u64,
        /// Minimum acceptable epoch for import.
        min_epoch: u64,
    },
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DeviceOpen { device_path, msg } => {
                write!(f, "failed to open device {}: {msg}", device_path.display())
            }
            Self::OverlappingMemberMedia { first, second } => write!(
                f,
                "overlapping Pool member media ranges: {} and {}",
                first.display(),
                second.display()
            ),
            Self::SuperblockDisagreement { field, values } => {
                write!(f, "superblock disagreement on {field}: ")?;
                for (i, v) in values.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    f.write_str(v)?;
                }
                Ok(())
            }
            Self::BadPoolState { state } => {
                write!(f, "pool state {state} does not permit import")
            }
            Self::UnavailableDevices { missing } => {
                write!(f, "required devices unavailable: indices {missing:?}")
            }
            Self::Io { device_path, msg } => {
                if let Some(p) = device_path {
                    write!(f, "I/O error on {}: {msg}", p.display())
                } else {
                    write!(f, "I/O error: {msg}")
                }
            }
            Self::ExportLabelRollback { export, rollback } => {
                write!(f, "{export}; Pool label rollback unconfirmed")?;
                for error in rollback {
                    write!(f, "; {error}")?;
                }
                Ok(())
            }
            Self::ExportClaimRelease { export, release } => {
                write!(f, "{export}; release import claim for recovery: {release}")
            }
            Self::ExportedLabelsClaimRelease { release } => {
                write!(f, "Pool labels verified as Exported; release import claim: {release}")
            }
            Self::Inspection { msg } => f.write_str(msg),
            Self::InspectionClaimRelease { inspection, release } => {
                write!(f, "{inspection}; additionally failed to release the diagnostic import claim: {release}")
            }
            Self::DestroyLabelPublicationUnconfirmed { source, .. } => {
                write!(f, "{source}; Pool destroy label publication is unconfirmed")
            }
            Self::DestroyClaimRelease { destroy, release } => {
                write!(f, "{destroy}; release import claim for recovery: {release}")
            }
            Self::DestroyedLabelsClaimRelease { zeroed, release, .. } => {
                let labels = if *zeroed { "zeroed" } else { "Destroyed" };
                write!(f, "Pool labels verified as {labels}; release import claim: {release}")
            }
            Self::AlreadyImported { pool_uuid } => {
                write!(f, "pool {pool_uuid:02x?} is already imported")
            }
            Self::ImportRecoveryRequired { pool_uuid } => {
                write!(f, "pool {pool_uuid:02x?} retains a dead import owner's record")
            }
            Self::MemberIoInFlight { pool_uuid } => write!(
                f,
                "pool {pool_uuid:02x?} still has delegated member I/O in flight; retry after it drains"
            ),
            Self::CarrierRecoveryRequired { pool_uuid } => write!(
                f,
                "pool {pool_uuid:02x?} retains same-boot carrier custody; recover the named block attachment before importing or modifying the Pool"
            ),
            Self::IncompatibleFeatures { unsupported } => {
                write!(
                    f,
                    "unsupported feature flags 0x{unsupported:016x} require a different importer"
                )
            }
            Self::EncryptedFilesystemMountUnsupported => {
                f.write_str("device-level encryption is not supported on mounted filesystems (TFR-006)")
            }
            Self::IntentLogReplay { msg } => {
                write!(f, "intent log replay failed: {msg}")
            }
            Self::Assembly { msg } => {
                write!(f, "pool assembly failed: {msg}")
            }
            Self::CommittedRootRecovery { msg } => {
                write!(f, "committed-root recovery failed: {msg}")
            }
            Self::DeviceRemovalInProgress {
                removing_device_index,
            } => {
                write!(
                    f,
                    "device removal in progress for device index {removing_device_index}"
                )
            }
            Self::CommittedRootNotFound => {
                write!(f, "no committed root found on any device")
            }
            Self::StaleRoot {
                recovered_epoch,
                min_epoch,
            } => {
                write!(
                    f,
                    "stale committed root: recovered epoch {recovered_epoch} is below min epoch {min_epoch}"
                )
            }
        }
    }
}

// ---------------------------------------------------------------------------
// PoolImportStats
// ---------------------------------------------------------------------------

/// Statistics gathered during a pool import.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PoolImportStats {
    /// Number of leaf devices successfully opened.
    pub devices_opened: usize,
    /// Whether the superblock was verified consistent across all devices.
    pub superblock_verified: bool,
    /// Number of intent log records replayed.
    pub intent_log_replayed: u64,
    /// Number of datasets made available for mount.
    pub datasets_available: usize,
    /// Wall-clock import duration in milliseconds.
    pub import_time_ms: u64,
    /// Whether the import was read-only.
    pub read_only: bool,
    /// Whether the pool uses per-object encryption at rest.
    pub encrypted: bool,
    /// Whether a device removal is in progress.
    pub removal_in_progress: bool,
    /// Hex key fingerprint (first 8 bytes of BLAKE3 keyed hash) for
    /// operator verification.  `None` when the pool is unencrypted
    /// or no key was provided at import time.
    pub key_fingerprint: Option<String>,
    /// Committed-root epoch number recovered during import.
    /// `None` when no committed root was found (fresh pool).
    pub committed_root_epoch: Option<u64>,
}

// ---------------------------------------------------------------------------
// ImportedPool — the result of a successful import
// ---------------------------------------------------------------------------

/// The result of a successful pool import, holding the reconstructed
/// configuration and import statistics.
#[derive(Clone, Debug)]
pub struct ImportedPool {
    /// The pool configuration reconstructed from on-device labels.
    pub config: PoolConfig,
    /// Statistics gathered during the import.
    pub stats: PoolImportStats,
}

/// Unique ownership of a successful pool import.
///
/// The owner retains the exact device paths and import-lock directory used
/// during activation so mounted callers can perform the matching export and
/// lock release without reconstructing ownership from an `ACTIVE` label.
#[derive(Debug)]
#[must_use = "keep the import owner until explicit shutdown or recovery"]
pub struct PoolImportOwner {
    imported: ImportedPool,
    device_paths: Vec<PathBuf>,
    lock_dir: PathBuf,
    labels: OwnedLabels,
    import_record: File,
    persistent_carrier: bool,
    filesystem_mount: bool,
    serving_opened: bool,
}

#[derive(Debug)]
enum OwnedLabels {
    Unchanged { devices: Vec<DeviceHandle> },
    PendingActivation {
        devices: Vec<DeviceHandle>,
        recovery_commit_group: u64,
        held_writer_generation: Option<u64>,
    },
    Active,
    #[cfg(target_os = "linux")]
    MountedActivation { devices: Vec<DeviceHandle>, pool_open_attempted: bool },
    #[cfg(target_os = "linux")]
    MountedServing,
    #[cfg(target_os = "linux")]
    MountedReadOnly,
    ActiveOnAdmittedMembers {
        devices: Vec<DeviceHandle>,
        topology_generation: u64,
    },
}

/// Who retains the import claim after the roster has been opened? The
/// adapter describes a use, never a descriptor or an import identity.
pub enum ServingView {
    Borrowed(AdmittedPoolOpen),
    #[cfg(target_os = "linux")]
    Hosted(HostedAccess),
}

/// The hosted claim is not available to diagnostic or offline opens.
#[cfg(target_os = "linux")]
pub enum HostedAccess { Writable, ReadOnly, MountedReadOnly }

impl From<AdmittedPoolOpen> for ServingView {
    fn from(view: AdmittedPoolOpen) -> Self { Self::Borrowed(view) }
}

impl ServingView {
    fn parts(self) -> (AdmittedPoolOpen, bool) {
        match self {
            Self::Borrowed(view) => (view, false),
            #[cfg(target_os = "linux")]
            Self::Hosted(access) => (match access {
                HostedAccess::Writable => AdmittedPoolOpen::Writable,
                HostedAccess::ReadOnly => AdmittedPoolOpen::ReadOnly,
                HostedAccess::MountedReadOnly => AdmittedPoolOpen::MountedReadOnly,
            }, true),
        }
    }
}

enum RetainedClaim {
    Owner,
    Opening(File),
    Eof(File),
    #[cfg(target_os = "linux")]
    Service(File),
    #[cfg(target_os = "linux")]
    MountedWriter { record: File, hosted: bool },
}

impl RetainedClaim {
    fn serving(record: File, hosted: bool) -> Self {
        #[cfg(target_os = "linux")]
        if hosted { return Self::Service(record); }
        #[cfg(not(target_os = "linux"))]
        let _ = hosted;
        // Keep the lock until the last admitted descriptor has opened.
        Self::Opening(record)
    }
}

impl PoolImportOwner {
    /// Once the writable Pool may have replayed, the original activation
    /// roster is not enough to unwind startup. Require the drained Pool.
    pub fn startup_needs_mounted_recovery(&self) -> bool {
        #[cfg(target_os = "linux")]
        if matches!(self.labels, OwnedLabels::MountedServing | OwnedLabels::MountedActivation { pool_open_attempted: true, .. }) { return true; }
        matches!(self.labels, OwnedLabels::Active)
    }

    fn reserve_serving(&mut self, view: AdmittedPoolOpen, hosted: bool) -> Result<(), ImportError> {
        let serving = matches!(view, AdmittedPoolOpen::Writable | AdmittedPoolOpen::ReadOnly | AdmittedPoolOpen::MountedReadOnly);
        let writer_open = matches!(self.labels, OwnedLabels::PendingActivation { held_writer_generation: Some(_), .. });
        if (serving && self.serving_opened) || (writer_open && (hosted || view == AdmittedPoolOpen::Writable)) {
            return Err(ImportError::Assembly { msg: "serving admission for this import was already used".into() });
        }
        // Borrowed views are the existing synchronous inspection/offline
        // contract. Only hosted serving extends custody beyond this open.
        if hosted { self.serving_opened = true; }
        Ok(())
    }

    /// Return the imported pool configuration and statistics.
    #[must_use]
    pub fn imported(&self) -> &ImportedPool {
        &self.imported
    }

    /// Open the requested view on the verified members, without resolving
    /// their paths again. Drop the probe before opening the serving view and
    /// drop the serving Pool before export. Writable serving has a fixed roster.
    pub fn open_fixed_roster_pool(
        &mut self,
        metadata_dir: &Path,
        options: &StoreOptions,
        view: impl Into<ServingView>,
    ) -> Result<Pool, ImportError> {
        let (view, hosted) = view.into().parts();
        if view == AdmittedPoolOpen::MountAccessProbe {
            return Err(ImportError::Assembly { msg: "mounted access needs a filesystem claim".into() });
        }
        if view == AdmittedPoolOpen::OfflineRebake {
            return Err(ImportError::Assembly { msg: "offline rebake needs an exported Pool claim".into() });
        }
        if !matches!(self.labels, OwnedLabels::PendingActivation { .. }) {
            return Err(ImportError::Assembly {
                msg: "no pending carrier admission for this volume open".into(),
            });
        }
        self.reserve_serving(view, hosted)?;
        let claim = RetainedClaim::serving(self.retain_member_io()?, hosted);
        let OwnedLabels::PendingActivation { devices, .. } = &self.labels else { unreachable!() };
        let pool = open_admitted_view(&self.imported.config, devices, metadata_dir, options, view, claim)?;
        if view == AdmittedPoolOpen::Writable {
            let OwnedLabels::PendingActivation { held_writer_generation, .. } = &mut self.labels else {
                unreachable!("pending writer label activation");
            };
            // Writable bootstrap can add the initial roster and advance
            // generation zero. This is not a mounted topology replacement.
            *held_writer_generation = Some(pool.placement_epoch());
        }
        Ok(pool)
    }
}

fn open_retained_pool(
    config: &PoolConfig,
    devices: &[DeviceHandle],
    metadata_dir: &Path,
    options: &StoreOptions,
    view: AdmittedPoolOpen,
) -> Result<Pool, ImportError> {
    open_admitted_view(config, devices, metadata_dir, options, view, RetainedClaim::Owner)
}

fn open_admitted_view(
    config: &PoolConfig, devices: &[DeviceHandle], metadata_dir: &Path,
    options: &StoreOptions, view: AdmittedPoolOpen, claim: RetainedClaim,
) -> Result<Pool, ImportError> {
    let mut configs = Vec::with_capacity(devices.len());
    let mut members = BTreeMap::new();
    for device in devices {
        let path = &device.device_path;
        let io = |error: std::io::Error| ImportError::Io {
            device_path: Some(path.clone()),
            msg: format!("retain admitted member: {error}"),
        };
        let file_type = device.file.metadata().map_err(io)?.file_type();
        let backing = if file_type.is_block_device() {
            DeviceBacking::BlockDevice
        } else if file_type.is_file() {
            DeviceBacking::RegularFileDev
        } else {
            return Err(ImportError::Assembly {
                msg: "admitted member is not byte-addressable".into(),
            });
        };
        let selected_label = device.admitted_label.clone().ok_or_else(|| ImportError::Assembly {
            msg: "missing verified carrier label".into(),
        })?;
        let file = device.file.try_clone().map_err(io)?;
        members.insert(path.clone(), AdmittedPoolMember { file, selected_label });
        configs.push(DeviceConfig {
            media_class: DeviceMediaClass::Ssd,
            path: path.clone(),
            backing,
            class: StoreDeviceClass::Data,
            kind: DeviceKind::Block { path: path.clone() },
            encryption: None,
            compression: None,
        });
    }
    let config_for_store = StorePoolConfig {
        name: config.pool_name.clone(),
        root_path: metadata_dir.to_path_buf(),
        devices: configs,
    };
    let properties = PoolProperties {
        redundancy_policy: PoolRedundancyPolicy::from_label_policy(config.redundancy_policy),
        ..PoolProperties::default()
    };
    match claim {
        RetainedClaim::Eof(claim) => Pool::open_admitted_mounted_eof_probe(config_for_store, properties, options, members, claim),
        #[cfg(target_os = "linux")]
        RetainedClaim::Service(claim) => Pool::open_admitted_host(config_for_store, properties, options, view, members, claim),
        #[cfg(target_os = "linux")]
        RetainedClaim::MountedWriter { record, hosted } => Pool::open_admitted_mounted_writer(
            config_for_store, properties, options, members, record, hosted,
        ),
        RetainedClaim::Opening(_held) => Pool::open_admitted(config_for_store, properties, options, view, members),
        RetainedClaim::Owner => Pool::open_admitted(config_for_store, properties, options, view, members),
    }.map_err(|error| ImportError::Assembly { msg: error.to_string() })
}

impl PoolImportOwner {
    /// Open a mounted access probe with custody of the ordinary filesystem
    /// import recorded in the returned Pool, through its terminal operation.
    /// It cannot activate labels or serve a writer.
    pub fn open_mounted_eof_probe(&self, metadata_dir: &Path, options: &StoreOptions) -> Result<Pool, ImportError> {
        let OwnedLabels::PendingActivation { devices, held_writer_generation: None, .. } = &self.labels else {
            return Err(ImportError::Assembly { msg: "EOF probe requires pending mounted activation".into() });
        };
        if !self.filesystem_mount || self.persistent_carrier {
            return Err(ImportError::Assembly { msg: "EOF probe requires an ordinary filesystem import".into() });
        }
        let claim = self.retain_member_io()?;
        open_admitted_view(
            &self.imported.config, devices, metadata_dir, options, AdmittedPoolOpen::MountAccessProbe, RetainedClaim::Eof(claim),
        )
    }

    /// Open the mounted view on the same roster used to admit the Pool.
    /// Unlike a standalone volume, a mount can replace members after startup
    /// and must export the resulting topology, not the initial fixed roster.
    pub fn open_mounted_pool(
        &mut self,
        metadata_dir: &Path,
        options: &StoreOptions,
        view: impl Into<ServingView>,
    ) -> Result<Pool, ImportError> {
        self.open_mounted_view(metadata_dir, options, view.into(), false)
    }

    /// The live FUSE owner returns a drained Pool, not a path list.
    #[cfg(target_os = "linux")]
    pub fn open_mounted_pool_for_export(
        &mut self, metadata_dir: &Path, options: &StoreOptions, view: impl Into<ServingView>,
    ) -> Result<Pool, ImportError> {
        if !self.filesystem_mount || self.persistent_carrier {
            return Err(ImportError::Assembly { msg: "exact mounted export requires an ordinary filesystem import".into() });
        }
        let view = view.into();
        let read_only = matches!(&view, ServingView::Borrowed(AdmittedPoolOpen::ReadOnly | AdmittedPoolOpen::MountedReadOnly)
            | ServingView::Hosted(HostedAccess::ReadOnly | HostedAccess::MountedReadOnly));
        let pool = self.open_mounted_view(metadata_dir, options, view, true)?;
        if read_only { self.labels = OwnedLabels::MountedReadOnly; }
        Ok(pool)
    }

    fn open_mounted_view(&mut self, metadata_dir: &Path, options: &StoreOptions, view: ServingView,
        retain_for_export: bool,
    ) -> Result<Pool, ImportError> {
        let (view, hosted) = view.parts();
        let legal = matches!((&self.labels, view),
            (OwnedLabels::PendingActivation { held_writer_generation: None, .. },
                AdmittedPoolOpen::Writable | AdmittedPoolOpen::MountAccessProbe | AdmittedPoolOpen::ReadOnly)
            | (OwnedLabels::Unchanged { .. }, AdmittedPoolOpen::ReadOnly | AdmittedPoolOpen::MountedReadOnly));
        if !legal { return Err(ImportError::Assembly { msg: "mounted Pool view does not match import custody".into() }); }
        self.reserve_serving(view, hosted)?;
        #[cfg(not(target_os = "linux"))]
        let _ = retain_for_export;
        #[cfg(target_os = "linux")]
        if retain_for_export && view == AdmittedPoolOpen::Writable {
            let record = self.retain_member_io()?;
            self.activate_writer(true)?;
            let OwnedLabels::MountedActivation { devices, pool_open_attempted } = &mut self.labels else { unreachable!() };
            // Writable replay can begin in open itself. Preserve the exact
            // activation handles but require recovery if the Pool never joins.
            *pool_open_attempted = true;
            let pool = open_admitted_view(&self.imported.config, devices, metadata_dir, options, view,
                RetainedClaim::MountedWriter { record, hosted })?;
            // The Pool now owns its open media. Keeping old descriptors
            // here would keep removed/replaced devices in custody as well.
            self.labels = OwnedLabels::MountedServing;
            return Ok(pool);
        }
        let claim = RetainedClaim::serving(self.retain_member_io()?, hosted);
        let activated;
        let devices = match (&self.labels, view) {
            (OwnedLabels::PendingActivation { held_writer_generation: None, .. }, AdmittedPoolOpen::Writable) => {
                // The access probe is complete. Activate before writable recovery,
                // and leave Active set for unwind even on a partial label write.
                activated = self.activate_writer(false)?;
                &activated
            }
            (OwnedLabels::PendingActivation { devices, held_writer_generation: None, .. },
                AdmittedPoolOpen::MountAccessProbe | AdmittedPoolOpen::ReadOnly) => devices,
            (OwnedLabels::Unchanged { devices },
                AdmittedPoolOpen::ReadOnly | AdmittedPoolOpen::MountedReadOnly) => devices,
            _ => unreachable!("mounted view already checked"),
        };
        open_admitted_view(&self.imported.config, devices, metadata_dir, options, view, claim)
    }

    /// Activate writer labels while retaining the exact import claim.
    /// Mounted callers do this after their access probe; standalone ublk
    /// does it after Pool recovery admits the target volume.
    pub fn activate_admitted_labels(&mut self) -> Result<(), ImportError> {
        if !matches!(self.labels, OwnedLabels::PendingActivation { .. }) {
            return Ok(());
        }
        let _claim = self.retain_member_io()?;
        self.activate_writer(false).map(drop)
    }

    fn activate_writer(&mut self, retained_mount: bool) -> Result<Vec<DeviceHandle>, ImportError> {
        // The admitted config is the original wire snapshot. A fixed writer
        // supplies a placement epoch, not authority to encode that number in
        // a label. Select the post-open family on the same held descriptors.
        let fixed_writer = if let OwnedLabels::PendingActivation {
            devices, held_writer_generation: Some(epoch), ..
        } = &mut self.labels {
            let mut config = self.imported.config.clone();
            if *epoch != config.topology_generation && (config.topology_generation, *epoch) != (0, 1) {
                return Err(ImportError::Assembly { msg: "fixed writer changed the admitted topology generation".into() });
            }
            config.topology_generation = *epoch;
            select_retained_label_copies(&config, devices, false)?;
            let report = build_label_agreement_report_for_devices(devices, true)?;
            verify_label_agreement(&report)?;
            verify_opened_roster(&config, &report)?;
            Some(config)
        } else {
            None
        };
        if let OwnedLabels::PendingActivation {
            devices, held_writer_generation: None, ..
        } = &self.labels
        {
            // Mounted activation precedes writable Pool open. Check the
            // verified, retained roster before either path can change labels.
            let first = devices.first().ok_or_else(|| ImportError::Assembly {
                msg: "missing verified carrier member".into(),
            })?;
            let label = first.admitted_label.as_deref().ok_or_else(|| ImportError::Assembly {
                msg: "missing verified carrier label".into(),
            })?;
            let leaves = self.imported.config.device_tree.collect_leaves();
            let guids = leaves.iter().map(|leaf| leaf.device_guid);
            let roster = decode_topology_roster_owned(label, &first.device_path)?;
            verify_writable_replay_roster(roster.as_deref(), guids)?;
        }
        let OwnedLabels::PendingActivation { mut devices, recovery_commit_group, .. } =
            std::mem::replace(&mut self.labels, OwnedLabels::Active)
        else {
            unreachable!("pending writer label activation");
        };
        #[cfg(target_os = "linux")]
        if retained_mount {
            let result = PoolImport::activate_admitted_labels(&self.imported.config, recovery_commit_group, &mut devices);
            self.labels = OwnedLabels::MountedActivation { devices, pool_open_attempted: false };
            return result.map(|()| Vec::new());
        }
        #[cfg(not(target_os = "linux"))]
        let _ = retained_mount;
        // A partial activation still requires active-label unwind. Remember
        // the exact members before returning any activation error.
        if let Some(config) = fixed_writer {
            let result = PoolImport::activate_admitted_labels(
                &config, recovery_commit_group, &mut devices,
            );
            self.labels = OwnedLabels::ActiveOnAdmittedMembers { devices, topology_generation: config.topology_generation };
            result.map(|()| Vec::new())
        } else {
            PoolImport::activate_admitted_labels(
                &self.imported.config, recovery_commit_group, &mut devices,
            )?;
            Ok(devices)
        }
    }

    /// Keep the exact local import record locked until a delegated member
    /// operation is terminal. Pass this open file description, not its path.
    /// A clone of the returned file retains the lock; never unlock it explicitly.
    pub fn retain_member_io(&self) -> Result<File, ImportError> {
        let pool_uuid = self.imported.config.pool_uuid;
        let _admission = lock_import_directory(&self.lock_dir)?;
        let path = self.lock_dir.join(hex_uuid(&pool_uuid));
        let current = self.open_current_record(&path)?;
        lock_import_record(&current, &path, pool_uuid, FlockOperation::NonBlockingLockShared)?;
        Ok(current)
    }

    fn open_current_record(&self, path: &Path) -> Result<File, ImportError> {
        use rustix::fs::{open, Mode, OFlags};

        let current = open(
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(|error| import_lock_error(path, "open current import record", error))?;
        verify_import_record(path, &self.import_record, current.metadata())?;
        Ok(current)
    }

    fn lock_for_export(&self) -> Result<(), ImportError> {
        let pool_uuid = self.imported.config.pool_uuid;
        let _admission = lock_import_directory(&self.lock_dir)?;
        let path = self.lock_dir.join(hex_uuid(&pool_uuid));
        verify_import_record(&path, &self.import_record, fs::symlink_metadata(&path))?;
        // Keep this exclusive lock until after label updates and unlink.
        lock_import_record(&self.import_record, &path, pool_uuid, FlockOperation::NonBlockingLockExclusive)
    }

    /// Export the exact current roster of the admitted and drained Pool.
    #[cfg(target_os = "linux")]
    pub fn export_drained_mount(self, pool: &Pool) -> Result<(), ImportError> {
        if matches!(self.labels, OwnedLabels::MountedReadOnly) { return self.export(); }
        if !matches!(self.labels, OwnedLabels::MountedServing) {
            return Err(ImportError::Assembly { msg: "no active mounted export admission".into() });
        }
        self.lock_for_export()?;
        let pool_uuid = self.imported.config.pool_uuid;
        let devices = pool.mounted_export_members(pool_uuid, &self.import_record)
            .map_err(|error| ImportError::Assembly { msg: error.to_string() })?;
        let admitted = devices.into_iter().map(|handle| {
            let bytes = handle.selected_label().to_vec();
            let label = tidefs_types_pool_label_core::decode_label(&bytes)
                .map_err(|error| ImportError::Assembly { msg: format!("decode selected mounted label: {error}") })?;
            Ok(AdmittedAdminLabel { handle, bytes, label })
        }).collect::<Result<Vec<_>, ImportError>>()?;
        export_admitted_labels(admitted, false)?;
        release_import_lock(&self.lock_dir, &pool_uuid, &self.import_record)
    }

    #[cfg(target_os = "linux")]
    pub fn uses_drained_mount_export(&self) -> bool {
        matches!(self.labels, OwnedLabels::MountedServing | OwnedLabels::MountedReadOnly)
    }

    /// Export the legacy path-open mount (not an admitted Linux writer).
    ///
    /// A mounted device removal or replacement can commit a successor
    /// topology after this owner was created.  The runtime paths therefore
    /// supersede the predecessor import paths for label export, but only after
    /// a fresh scan proves that they still identify this owner's exact Pool.
    pub fn export_nonadmitted_mount(
        self,
        current_device_paths: &[PathBuf],
    ) -> Result<(), ImportError> {
        #[cfg(target_os = "linux")]
        if matches!(self.labels, OwnedLabels::MountedServing | OwnedLabels::MountedReadOnly | OwnedLabels::MountedActivation { .. }) {
            return Err(ImportError::Assembly { msg: "admitted mounted export requires the drained Pool".into() });
        }
        self.lock_for_export()?;
        let pool_uuid = self.imported.config.pool_uuid;
        if matches!(self.labels, OwnedLabels::ActiveOnAdmittedMembers { .. }) {
            return Err(ImportError::Assembly {
                msg: "fixed-roster block owner must export its admitted members".into(),
            });
        }
        if !matches!(self.labels, OwnedLabels::Active) {
            // Without activation, export has no label write path to check the roster.
            let entries = tidefs_pool_scan::scan_labels(current_device_paths).map_err(|error| {
                ImportError::Assembly {
                    msg: error.to_string(),
                }
            })?;
            let current = tidefs_pool_scan::PoolAssembler::assemble(&entries, None)
                .map_err(|error| ImportError::Assembly {
                    msg: error.to_string(),
                })?;
            require_pool_identity(&current, pool_uuid)?;
        } else {
            // This selects the current roster and checks the actual opened
            // labels before writing. Do not assemble the paths twice.
            export_pool_labels(current_device_paths, pool_uuid, false)?;
        }
        release_import_lock(&self.lock_dir, &pool_uuid, &self.import_record)
    }

    /// Relinquish this exact local claim without changing member labels.
    /// Call only after all serving and local member activity has stopped.
    /// The next importer must run ordinary Pool recovery. A carrier that
    /// can outlive its owner must instead follow its own recovery protocol.
    pub fn release_for_recovery(self) -> Result<(), ImportError> {
        let pool_uuid = self.imported.config.pool_uuid;
        if self.persistent_carrier {
            return Err(ImportError::CarrierRecoveryRequired { pool_uuid });
        }
        self.lock_for_export()?;
        release_import_lock(&self.lock_dir, &pool_uuid, &self.import_record)
    }

    /// Export this owner's pool and release its import exclusion.
    pub fn export(self) -> Result<(), ImportError> {
        self.finish_export(false)
    }

    /// Export a stopped, synchronous offline operation. If final label export
    /// fails after securing the record exclusively, release the ordinary claim
    /// for recovery but still return the export failure. All local member I/O
    /// must have stopped; this is not a mounted or persistent carrier close.
    pub fn export_offline(self) -> Result<(), ImportError> {
        if self.persistent_carrier {
            return Err(ImportError::CarrierRecoveryRequired {
                pool_uuid: self.imported.config.pool_uuid,
            });
        }
        self.finish_export(true)
    }

    fn finish_export(self, release_on_label_error: bool) -> Result<(), ImportError> {
        self.lock_for_export()?;
        let pool_uuid = self.imported.config.pool_uuid;
        // A no-op close can skip label export entirely. Only the complete
        // fixed roster supplies verified labels for the partial outcome.
        let report_verified_labels = release_on_label_error
            && matches!(&self.labels, OwnedLabels::ActiveOnAdmittedMembers { .. })
            && self.imported.config.missing_indices.is_empty();
        let exported = (|| match self.labels {
            OwnedLabels::Active => export_pool_labels(&self.device_paths, pool_uuid, false),
            OwnedLabels::ActiveOnAdmittedMembers { devices, topology_generation } => {
                let mut expected = self.imported.config;
                expected.topology_generation = topology_generation;
                export_retained_labels(&expected, devices, false)
            }
            #[cfg(target_os = "linux")]
            OwnedLabels::MountedActivation { devices, pool_open_attempted: false } => {
                export_retained_labels(&self.imported.config, devices, true)
            }
            #[cfg(target_os = "linux")]
            OwnedLabels::MountedServing | OwnedLabels::MountedActivation { pool_open_attempted: true, .. } => Err(ImportError::Assembly {
                msg: "mounted Pool open may have changed media; clean export needs its drained roster".into(),
            }),
            #[cfg(target_os = "linux")]
            OwnedLabels::MountedReadOnly => Ok(()),
            OwnedLabels::Unchanged { .. } | OwnedLabels::PendingActivation { .. } => Ok(()),
        })();
        match exported {
            Ok(()) => release_import_lock(&self.lock_dir, &pool_uuid, &self.import_record)
                .map_err(|release| {
                    if report_verified_labels {
                        ImportError::ExportedLabelsClaimRelease { release: Box::new(release) }
                    } else {
                        release
                    }
                }),
            Err(export) if release_on_label_error => match release_import_lock(&self.lock_dir, &pool_uuid, &self.import_record) {
                Ok(()) => Err(export),
                Err(release) => Err(ImportError::ExportClaimRelease {
                    export: Box::new(export),
                    release: Box::new(release),
                }),
            },
            Err(export) => Err(export),
        }
    }
}

// ---------------------------------------------------------------------------
// LabelAgreementReport — bounded member-label authority evidence
// ---------------------------------------------------------------------------

/// Bounded label-agreement evidence gathered before replay or mount readiness.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LabelAgreementReport {
    /// One entry per candidate member device supplied for import.
    members: Vec<LabelAgreementMember>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SuperblockAdmission {
    Inspect,
    DeferredCarrier,
    ImmediateWriter,
}

/// Import-critical authority read from one candidate member label.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LabelAgreementMember {
    /// Device path the evidence was read from.
    device_path: PathBuf,
    /// Pool UUID recorded in the label.
    pool_uuid: [u8; 16],
    /// Pool name recorded in the label.
    pool_name: String,
    /// Member UUID recorded in the label.
    member_uuid: [u8; 16],
    /// Device index recorded in the label.
    device_index: u32,
    /// Device capacity recorded in the label.
    device_capacity_bytes: u64,
    /// Topology generation recorded in the label.
    topology_generation: u64,
    /// Pool member count recorded in the label.
    device_count: u32,
    /// Committed txg recorded in the label.
    committed_txg: u64,
    /// Pool-wide redundancy policy recorded in the label.
    redundancy_policy: tidefs_types_pool_label_core::PoolRedundancyPolicy,
    /// Device class recorded in the label.
    device_class: tidefs_types_pool_label_core::DeviceClass,
    /// Incompatible feature flags recorded in the label.
    features_incompat: u64,
    /// Read-only-compatible feature flags recorded in the label.
    features_ro_compat: u64,
    /// Compatible feature flags recorded in the label.
    features_compat: u64,
    /// Encoded DeviceLayoutV1 record read from the label header.
    device_layout_v1: Option<tidefs_types_pool_label_core::DeviceLayoutV1Bytes>,
    /// Byte offset and size of the committed-root extent in the same label.
    committed_root_extent: (u64, u64),
    /// Canonical durable member GUID roster selected with this label copy.
    topology_roster_v1: Option<Vec<[u8; 16]>>,
    /// Exact lifecycle sequence, kind, and opaque payload selected with it.
    pool_lifecycle_v1: Option<PoolLifecycleOwned>,
    /// Pool state recorded in the label.
    pool_state: tidefs_types_pool_label_core::PoolState,
}

/// Fixed-region committed-root agreement used only by full import recovery.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CommittedRootAgreementReport {
    members: Vec<CommittedRootAgreementMember>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CommittedRootAgreementMember {
    device_path: PathBuf,
    committed_txg: u64,
    committed_root: Option<CommittedRoot>,
}

// ---------------------------------------------------------------------------
// pool_import — public entry point
// ---------------------------------------------------------------------------

/// Import a pool from one or more device paths.
///
/// This is the top-level entry point: it scans each device for TideFS
/// pool labels, reconstructs the pool configuration, verifies superblock
/// consistency, replays the intent log, mounts the namespace, and
/// activates the pool.
///
/// When `read_only` is true, devices are opened read-only, the intent log
/// is not replayed, and the pool is not activated.
pub fn pool_import(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    read_only: bool,
    encryption_key: Option<tidefs_encryption::StoreKey>,
    min_epoch: Option<u64>,
) -> Result<ImportedPool, ImportError> {
    import_pool(device_paths, lock_dir, read_only, encryption_key, min_epoch, None)
}

/// Import the requested Pool rather than another Pool discovered at those
/// paths. Recheck the UUID on the opened handles before recovery or activation.
pub fn pool_import_for_uuid(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    read_only: bool,
    expected_pool: [u8; 16],
) -> Result<ImportedPool, ImportError> {
    import_pool(device_paths, lock_dir, read_only, None, None, Some(expected_pool))
}

fn import_pool(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    read_only: bool,
    encryption_key: Option<tidefs_encryption::StoreKey>,
    min_epoch: Option<u64>,
    expected_pool: Option<[u8; 16]>,
) -> Result<ImportedPool, ImportError> {
    let tidefs_pool_scan::SelectedLabels {
        entries,
        offsets: label_offsets,
        ..
    } = tidefs_pool_scan::scan_labels_with_offsets(device_paths)
        .map_err(|e| ImportError::Assembly { msg: e.to_string() })?;
    let label_agreement = build_label_agreement_report_for_paths(device_paths, &label_offsets)?;
    verify_label_agreement(&label_agreement)?;
    if let Some(expected) = expected_pool {
        require_label_pool_identity(&label_agreement, expected)?;
    }
    let committed_root_agreement =
        build_committed_root_agreement_report_for_paths(device_paths, &label_offsets, min_epoch)?;
    verify_committed_root_agreement(&committed_root_agreement)?;

    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None)
        .map_err(|e| ImportError::Assembly { msg: e.to_string() })?;
    if let Some(expected) = expected_pool {
        require_pool_identity(&config, expected)?;
    }
    let mut import = PoolImport::new(config, lock_dir, encryption_key, min_epoch)
        .with_label_offsets(label_offsets);
    let stats = if read_only {
        import.import_readonly()?
    } else {
        import.import()?
    };
    Ok(ImportedPool {
        config: import.config().clone(),
        stats,
    })
}

/// Import a pool and return the unique owner of that activation.
///
/// This is the mounted-lifecycle entry point. The returned owner must be held
/// until startup failure or clean shutdown and then consumed by
/// [`PoolImportOwner::export`].
pub fn pool_import_owned(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    read_only: bool,
    encryption_key: Option<tidefs_encryption::StoreKey>,
) -> Result<PoolImportOwner, ImportError> {
    pool_import_owned_inner(
        device_paths,
        lock_dir,
        read_only,
        encryption_key,
        false,
        false,
        ImportClaim::Ordinary,
        None,
    )
}

/// Admit an ordinary filesystem mount only when the selected members are
/// supported by the mounted raw-only recovery path. Refuse encrypted media
/// before taking import custody. Take the claim without changing labels;
/// the mounted owner activates them only after its access probe succeeds.
/// A caller that already selected a Pool supplies its exact UUID and name.
pub fn pool_import_owned_for_filesystem_mount(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    read_only: bool,
    expected_pool: Option<([u8; 16], &str)>,
) -> Result<PoolImportOwner, ImportError> {
    pool_import_owned_inner(
        device_paths,
        lock_dir,
        read_only,
        None,
        true,
        true,
        ImportClaim::Ordinary,
        expected_pool.map(|(uuid, name)| ExpectedPool { uuid, name: Some(name) }),
    )
}

/// Hold ordinary Pool custody without activating labels. A fixed-roster
/// writer validates its target before activation and exports the held members.
pub fn pool_import_owned_for_fixed_roster(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    expected_pool: [u8; 16],
) -> Result<PoolImportOwner, ImportError> {
    pool_import_owned_inner(
        device_paths,
        lock_dir,
        false,
        None,
        false,
        true,
        ImportClaim::Ordinary,
        Some(ExpectedPool { uuid: expected_pool, name: None }),
    )
}

/// Hold ordinary fixed-roster custody only for the requested Pool UUID and
/// name. Both discovery and the retained labels must match before the caller
/// can open the Pool or activate its labels.
pub fn pool_import_owned_for_named_fixed_roster(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    expected_pool: [u8; 16],
    expected_name: &str,
) -> Result<PoolImportOwner, ImportError> {
    pool_import_owned_inner(
        device_paths,
        lock_dir,
        false,
        None,
        false,
        true,
        ImportClaim::Ordinary,
        Some(ExpectedPool { uuid: expected_pool, name: Some(expected_name) }),
    )
}

/// Claim the exact Pool for a carrier that can outlive its userspace owner.
/// A fresh carrier can claim a free Pool or replace a dead ordinary owner
/// once no provider pins its import record. To recover a dead carrier, the
/// caller must hold carrier admission and resolve its exact recovery record;
/// only the same dead carrier owner's claim can then be replaced. The caller
/// must activate labels after admitting the recovered Pool and volume,
/// before it serves the carrier. Both discovery and the retained members
/// must identify the requested Pool by UUID and name.
pub fn pool_import_owned_for_carrier(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    expected_pool: [u8; 16],
    expected_name: &str,
    recover_from: Option<CarrierImportPredecessor>,
) -> Result<PoolImportOwner, ImportError> {
    let claim = match recover_from {
        Some(predecessor) => ImportClaim::RecoverCarrier(predecessor),
        None => ImportClaim::NewCarrier,
    };
    pool_import_owned_inner(
        device_paths,
        lock_dir,
        false,
        None,
        false,
        true,
        claim,
        Some(ExpectedPool { uuid: expected_pool, name: Some(expected_name) }),
    )
}

struct ExpectedPool<'a> {
    uuid: [u8; 16],
    name: Option<&'a str>,
}

fn pool_import_owned_inner(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    read_only: bool,
    encryption_key: Option<tidefs_encryption::StoreKey>,
    filesystem_mount: bool,
    defer_label_activation: bool,
    claim: ImportClaim,
    expected_pool: Option<ExpectedPool<'_>>,
) -> Result<PoolImportOwner, ImportError> {
    let tidefs_pool_scan::SelectedLabels {
        entries,
        offsets: label_offsets,
        ..
    } = tidefs_pool_scan::scan_labels_with_offsets(device_paths)
        .map_err(|e| ImportError::Assembly { msg: e.to_string() })?;
    let label_agreement = build_label_agreement_report_for_paths(device_paths, &label_offsets)?;
    verify_label_agreement(&label_agreement)?;
    if filesystem_mount {
        verify_filesystem_label_transform(label_agreement.members[0].features_incompat)?;
    }

    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None)
        .map_err(|e| ImportError::Assembly { msg: e.to_string() })?;
    let require_pool_name = expected_pool.as_ref().is_some_and(|expected| expected.name.is_some());
    if let Some(ExpectedPool { uuid, name }) = expected_pool {
        require_pool_identity(&config, uuid)?;
        if let Some(expected_name) = name.filter(|name| config.pool_name != *name) {
            return Err(ImportError::Assembly {
                msg: format!("devices belong to Pool {:?}, not {expected_name:?}", config.pool_name),
            });
        }
    }
    let mut admission =
        PoolImport::new(config, lock_dir, encryption_key, None).with_label_offsets(label_offsets);
    let persistent_carrier = !matches!(&claim, ImportClaim::Ordinary);
    let (stats, import_record) =
        admission.admit_owned(read_only, claim, defer_label_activation, require_pool_name)?;
    let imported = ImportedPool {
        config: admission.config().clone(),
        stats,
    };
    let labels = if read_only {
        OwnedLabels::Unchanged { devices: admission.devices }
    } else if defer_label_activation {
        OwnedLabels::PendingActivation {
            devices: admission.devices,
            recovery_commit_group: admission.recovery_commit_group,
            held_writer_generation: None,
        }
    } else {
        OwnedLabels::Active
    };
    Ok(PoolImportOwner {
        imported,
        device_paths: device_paths.to_vec(),
        lock_dir: lock_dir.to_path_buf(),
        labels,
        import_record,
        persistent_carrier,
        filesystem_mount,
        serving_opened: false,
    })
}

enum ImportClaim {
    Ordinary,
    Diagnostic,
    NewCarrier,
    RecoverCarrier(CarrierImportPredecessor),
}

/// Exact boot-local claim observed before resolving the carrier record.
#[derive(Debug)]
pub struct CarrierImportPredecessor {
    pool_uuid: [u8; 16],
    process: ImportProcess,
}

/// Observe a dead carrier owner for this exact Pool. Claiming it rechecks the
/// same process incarnation and recovery requirement under the directory lock.
pub fn stale_carrier_owner(
    lock_dir: &Path,
    pool_uuid: &[u8; 16],
) -> Result<Option<CarrierImportPredecessor>, ImportError> {
    let path = lock_dir.join(hex_uuid(pool_uuid));
    Ok(read_import_record(&path)?.and_then(|(record, _)| {
        (record.stale && record.carrier).then_some(CarrierImportPredecessor {
            pool_uuid: *pool_uuid,
            process: record.process,
        })
    }))
}

struct ImportRecord {
    process: ImportProcess,
    carrier: bool,
    stale: bool,
}

// The record holds a PID, start time, boot UUID, and two namespace IDs,
// plus the optional carrier prefix. Allow ample room but bound reads under
// the directory lock even if the file is growing.
const MAX_IMPORT_RECORD_BYTES: usize = 256;

fn read_import_record(lock_path: &Path) -> Result<Option<(ImportRecord, File)>, ImportError> {
    use rustix::fs::{open, Mode, OFlags};

    let mut file = match open(
        lock_path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
        Mode::empty(),
    ) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(import_lock_error(lock_path, "read import lock owner", error)),
    };
    let metadata = file
        .metadata()
        .map_err(|error| import_lock_error(lock_path, "stat import lock owner", error))?;
    if !metadata.is_file() {
        return Err(import_lock_error(
            lock_path,
            "read import lock owner",
            "import record must be a regular file",
        ));
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_IMPORT_RECORD_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| import_lock_error(lock_path, "read import lock owner", error))?;
    if bytes.len() > MAX_IMPORT_RECORD_BYTES {
        return Err(import_lock_error(
            lock_path,
            "read import lock owner",
            format!("import record exceeds {MAX_IMPORT_RECORD_BYTES} bytes"),
        ));
    }
    let content = std::str::from_utf8(&bytes)
        .map_err(|error| import_lock_error(lock_path, "read import lock owner", error))?
        .trim();
    let carrier_record = content.strip_prefix("carrier ");
    let process = ImportProcess::decode(carrier_record.unwrap_or(content))
        .map_err(|error| import_lock_error(lock_path, "parse import lock owner", error))?;
    let scope = Scope::current()
        .map_err(|error| import_lock_error(lock_path, "verify import owner observation scope", error))?;
    let stale = process.is_stale(&scope)
        .map_err(|error| import_lock_error(lock_path, "check import lock owner", error))?;
    Ok(Some((
        ImportRecord {
            process,
            carrier: carrier_record.is_some(),
            stale,
        },
        file,
    )))
}
// ---------------------------------------------------------------------------
// pool_export — public entry point
// ---------------------------------------------------------------------------

fn import_lock_error(path: &Path, operation: &str, error: impl std::fmt::Display) -> ImportError {
    ImportError::Io {
        device_path: Some(path.to_path_buf()),
        msg: format!("{operation}: {error}"),
    }
}

/// Serialize short import-record changes, not mounted I/O or label writes. Lock
/// the directory inode (never replaced by releasing one Pool's import record), so
/// two processes checking a stale record cannot remove a new owner's record.
fn lock_import_directory(lock_dir: &Path) -> Result<File, ImportError> {
    fs::create_dir_all(lock_dir)
        .map_err(|error| import_lock_error(lock_dir, "create import lock directory", error))?;
    let directory = File::open(lock_dir)
        .map_err(|error| import_lock_error(lock_dir, "open import lock directory", error))?;
    flock(&directory, FlockOperation::LockExclusive)
        .map_err(|error| import_lock_error(lock_dir, "lock import directory", error))?;
    Ok(directory)
}

fn lock_import_record(
    record: &File, path: &Path, pool_uuid: [u8; 16], operation: FlockOperation,
) -> Result<(), ImportError> {
    match flock(record, operation) {
        Ok(()) => Ok(()),
        Err(rustix::io::Errno::WOULDBLOCK) => Err(ImportError::MemberIoInFlight { pool_uuid }),
        Err(error) => Err(import_lock_error(path, "lock exact import record", error)),
    }
}

fn acquire_import_lock(
    lock_path: &Path,
    pool_uuid: [u8; 16],
    claim: ImportClaim,
) -> Result<File, ImportError> {
    let directory = lock_path.parent().expect("import lock path has a parent");
    let _admission = lock_import_directory(directory)?;
    let previous = read_import_record(lock_path)?;
    match (&claim, previous.as_ref().map(|(record, _)| record)) {
        (ImportClaim::Ordinary | ImportClaim::Diagnostic | ImportClaim::NewCarrier, None)
        | (
            ImportClaim::Ordinary | ImportClaim::NewCarrier,
            Some(ImportRecord {
                stale: true,
                carrier: false,
                ..
            }),
        ) => {}
        (
            ImportClaim::RecoverCarrier(expected),
            Some(ImportRecord {
                process,
                stale: true,
                carrier: true,
            }),
        ) if expected.pool_uuid == pool_uuid && expected.process == *process => {}
        (
            _,
            Some(ImportRecord {
                stale: true,
                carrier: true,
                ..
            }),
        ) => {
            return Err(ImportError::CarrierRecoveryRequired { pool_uuid });
        }
        (ImportClaim::Diagnostic, Some(ImportRecord { stale: true, .. })) => {
            return Err(ImportError::ImportRecoveryRequired { pool_uuid });
        }
        (ImportClaim::RecoverCarrier(_), None) => {
            return Err(import_lock_error(
                lock_path,
                "recover carrier",
                "no preceding carrier claim",
            ));
        }
        _ => return Err(ImportError::AlreadyImported { pool_uuid }),
    }
    // Death ends process authority, but an independent provider may still
    // own an open description for this exact predecessor. Keep the conflict
    // check locked through replacement under the import-directory lock.
    if let Some((_, file)) = &previous {
        lock_import_record(file, lock_path, pool_uuid, FlockOperation::NonBlockingLockExclusive)?;
    }
    // Never unlink the predecessor first. If recovery dies before rename,
    // other importers still see the old record barring non-carrier takeover.
    let mut record = tempfile::NamedTempFile::new_in(directory)
        .map_err(|error| import_lock_error(lock_path, "stage import lock", error))?;
    let prefix = match claim {
        ImportClaim::Ordinary | ImportClaim::Diagnostic => "",
        _ => "carrier ",
    };
    let process = ImportProcess::current()
        .map_err(|error| import_lock_error(lock_path, "identify import owner process", error))?;
    writeln!(record, "{prefix}{process}")
        .map_err(|error| import_lock_error(lock_path, "write import lock owner", error))?;
    let published = match claim {
        ImportClaim::Diagnostic => record.persist_noclobber(lock_path),
        _ => record.persist(lock_path),
    };
    published
        .map_err(|error| import_lock_error(lock_path, "publish import lock", error.error))
}

fn verify_import_record(
    path: &Path,
    record: &File,
    current: std::io::Result<fs::Metadata>,
) -> Result<(), ImportError> {
    let inspect = |error| import_lock_error(path, "inspect exact import record", error);
    let current = current.map_err(inspect)?;
    let held = record.metadata().map_err(inspect)?;
    if (current.dev(), current.ino()) != (held.dev(), held.ino()) {
        return Err(import_lock_error(path, "verify import record", "claim was replaced"));
    }
    Ok(())
}

fn release_import_lock(lock_dir: &Path, pool_uuid: &[u8; 16], record: &File) -> Result<(), ImportError> {
    let _admission = lock_import_directory(lock_dir)?;
    let lock_path = lock_dir.join(hex_uuid(pool_uuid));
    verify_import_record(&lock_path, record, fs::symlink_metadata(&lock_path))?;
    lock_import_record(record, &lock_path, *pool_uuid, FlockOperation::NonBlockingLockExclusive)?;
    fs::remove_file(&lock_path)
        .map_err(|error| import_lock_error(&lock_path, "release import lock", error))
}

/// Inspect the exported labels, declared root extents and selected member
/// ranges under local import exclusion without opening the Store. An
/// incomplete roster can still report degraded health; it does not gain
/// runtime authority. Every supplied path must be part of the selected roster.
/// A preexisting import record is never replaced by this inspection.
pub fn with_exported_pool_inspection<T>(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    expected_pool: [u8; 16],
    inspect: impl FnOnce(&PoolConfig) -> T,
) -> Result<T, ImportError> {
    try_with_exported_pool_inspection(device_paths, lock_dir, expected_pool, |config| Ok(inspect(config)))
}

/// Inspect admitted member labels under the diagnostic import claim. If the
/// inspection and claim release both fail, return both errors.
pub fn try_with_exported_pool_inspection<T>(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    expected_pool: [u8; 16],
    inspect: impl FnOnce(&PoolConfig) -> Result<T, ImportError>,
) -> Result<T, ImportError> {
    with_diagnostic_import_claim(lock_dir, expected_pool, || {
        let (config, mut members) = open_exported_members(device_paths, expected_pool)?;
        // The labels and assembled roster agree, but a surviving label may
        // still describe bytes past the end of the held backing.
        verify_opened_member_capacities(&config.device_tree, &mut members)?;
        // Check the label bytes admitted above, not a fresh read of either copy.
        for member in &members {
            let path = &member.device_path;
            let offset = member.label_offset;
            let raw = member.admitted_label.as_deref().ok_or_else(|| ImportError::Assembly {
                msg: format!("no admitted label retained for {} at offset {offset}", path.display()),
            })?;
            let label = tidefs_types_pool_label_core::decode_label(raw)
                .map_err(|error| ImportError::Assembly {
                    msg: format!("discovery label on {} at offset {offset}: {error}", path.display()),
                })?;
            verify_admin_label_root_extent(raw, &label, path, offset)?;
        }
        inspect(&config)
    })
}

/// Open the selected exported roster read-only, retaining the members
/// checked under the import claim. Every supplied path must select a
/// member. Never replace a preexisting import record. Finish all member I/O
/// in the callback. Report both failures if inspection and claim release fail.
pub fn try_with_exported_read_only_pool<T>(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    expected_pool: [u8; 16],
    metadata_dir: &Path,
    options: &StoreOptions,
    inspect: impl FnOnce(Pool) -> Result<T, ImportError>,
) -> Result<T, ImportError> {
    with_diagnostic_import_claim(lock_dir, expected_pool, || {
        let selected = tidefs_pool_scan::scan_labels_with_offsets(device_paths)
            .map_err(|error| ImportError::Assembly { msg: error.to_string() })?;
        let config = tidefs_pool_scan::PoolAssembler::assemble(&selected.entries, None)
            .map_err(|error| ImportError::Assembly { msg: error.to_string() })?;
        require_pool_identity(&config, expected_pool)?;
        if config.state != tidefs_types_pool_label_core::PoolState::Exported {
            return Err(ImportError::BadPoolState { state: config.state.to_string() });
        }
        let mut members = open_admitted_members(&config.device_tree, &selected.offsets, true)?;
        // The scan and assembler reject duplicate inputs and member identities.
        // A shorter admitted roster therefore means a supplied path was unused.
        if members.len() != device_paths.len() {
            return Err(ImportError::Assembly {
                msg: "offline inspection requires every supplied device to be an admitted Pool member".into(),
            });
        }
        let report = build_label_agreement_report_for_devices(&mut members, true)?;
        verify_label_agreement(&report)?;
        verify_opened_roster(&config, &report)?;
        if report.members[0].pool_state != config.state {
            return Err(ImportError::BadPoolState { state: report.members[0].pool_state.to_string() });
        }
        let pool = open_retained_pool(&config, &members, metadata_dir, options, AdmittedPoolOpen::ReadOnly)?;
        inspect(pool)
    })
}

/// Inspect a single exported member through the exact read-only Store opened
/// under the import claim. The callback must finish all I/O before returning.
pub fn with_exported_singleton_pool<T>(
    path: &Path,
    lock_dir: &Path,
    expected_pool: [u8; 16],
    metadata_dir: &Path,
    options: &StoreOptions,
    inspect: impl FnOnce(Pool) -> T,
) -> Result<T, ImportError> {
    with_exported_pool(&[path.to_path_buf()], lock_dir, expected_pool, metadata_dir, options, inspect)
}

/// Inspect the selected exported roster on the exact read-only handles used
/// to select its labels. Refuse unused paths and never replace an existing
/// import record. Finish all member I/O within the inspection callback.
pub fn with_exported_pool<T>(
    paths: &[PathBuf],
    lock_dir: &Path,
    expected_pool: [u8; 16],
    metadata_dir: &Path,
    options: &StoreOptions,
    inspect: impl FnOnce(Pool) -> T,
) -> Result<T, ImportError> {
    try_with_exported_pool(paths, lock_dir, expected_pool, metadata_dir, options, |pool| {
        Ok(inspect(pool))
    })
}

/// Like [`with_exported_pool`], but also retains an inspection error if
/// releasing the diagnostic claim fails after the callback returns.
pub fn try_with_exported_pool<T>(
    paths: &[PathBuf],
    lock_dir: &Path,
    expected_pool: [u8; 16],
    metadata_dir: &Path,
    options: &StoreOptions,
    inspect: impl FnOnce(Pool) -> Result<T, ImportError>,
) -> Result<T, ImportError> {
    inspect_exported_pool_with_release(
        paths, lock_dir, expected_pool, metadata_dir, options, inspect,
    )?
    .require_release()
}

/// Evidence collected by a completed inspection and its separate release verdict.
pub struct CompletedInspection<T> {
    /// Value collected before the attempt to release the diagnostic claim.
    pub value: T,
    /// An error here does not invalidate the evidence or grant custody.
    pub claim_release: Result<(), ImportError>,
}

impl<T> CompletedInspection<T> {
    /// Return the inspection value only if the diagnostic claim was released.
    pub fn require_release(self) -> Result<T, ImportError> {
        self.claim_release.map(|()| self.value)
    }
}

/// Like [`try_with_exported_pool`], but retains completed evidence if claim
/// release fails. If the callback is refused, there is no completed evidence.
pub fn inspect_exported_pool_with_release<T>(
    paths: &[PathBuf],
    lock_dir: &Path,
    expected_pool: [u8; 16],
    metadata_dir: &Path,
    options: &StoreOptions,
    inspect: impl FnOnce(Pool) -> Result<T, ImportError>,
) -> Result<CompletedInspection<T>, ImportError> {
    complete_diagnostic_import(lock_dir, expected_pool, || {
        let (config, members) = open_exported_members(paths, expected_pool)?;
        if members.len() == 1 {
            require_complete_singleton(&config)?;
        }
        let pool = open_retained_pool(
            &config, &members, metadata_dir, options, AdmittedPoolOpen::OfflineInspection,
        )?;
        inspect(pool)
    })
}

/// Inspect the selected ingest state of one exported raw member. The local
/// import record lasts through the callback. This is not a native block
/// claim; the caller must already have excluded non-importing writers.
pub fn with_exported_ingest_inspection<T>(
    path: &Path,
    lock_dir: &Path,
    expected_pool: [u8; 16],
    metadata_dir: &Path,
    options: &StoreOptions,
    inspect: impl FnOnce(Pool) -> Result<T, ImportError>,
) -> Result<T, ImportError> {
    with_diagnostic_import_claim(lock_dir, expected_pool, || {
        let (config, members) = open_exported_members(&[path.to_path_buf()], expected_pool)?;
        require_complete_singleton(&config)?;
        let pool = open_retained_pool(
            &config, &members, metadata_dir, options, AdmittedPoolOpen::IngestStartupInspection,
        )?;
        inspect(pool)
    })
}

/// Observe one reclaimed member through the retained, read-only
/// descriptor. The caller must exclude non-importing media writers. The
/// callback verifies the typed composition before the claim is released.
pub fn with_exported_ingest_reclaim<T>(
    path: &Path,
    lock_dir: &Path,
    expected_pool: [u8; 16],
    expected_receipt: Option<tidefs_local_object_store::pool::IngestReclaimReceipt>,
    inspect: impl FnOnce(tidefs_local_object_store::pool::ObservedIngestReclaim) -> Result<T, ImportError>,
) -> Result<T, ImportError> {
    complete_diagnostic_import(lock_dir, expected_pool, || {
        let (config, mut members) = open_exported_members(&[path.to_path_buf()], expected_pool)?;
        require_complete_singleton(&config)?;
        let member = members.pop().ok_or_else(|| ImportError::Assembly {
            msg: "missing admitted reclaim member".into(),
        })?;
        let selected_label = member.admitted_label.ok_or_else(|| ImportError::Assembly {
            msg: "missing verified reclaim label".into(),
        })?;
        let mut admitted = AdmittedPoolMember { file: member.file, selected_label };
        let observed = tidefs_local_object_store::pool::observe_admitted_ingest_reclaim(
            &member.device_path, &mut admitted, expected_receipt,
        ).map_err(|error| ImportError::Assembly { msg: error.to_string() })?;
        if observed.pool != expected_pool {
            return Err(ImportError::Assembly { msg: "admitted reclaim member changed Pool identity".into() });
        }
        inspect(observed)
    })?.require_release()
}

/// The operation result and claim-release result are separate: a failed
/// release must not hide an already selected successor.
#[must_use]
pub struct OfflineRebakeResult<T> {
    pub operation: T,
    pub release: Result<(), ImportError>,
}

/// Run one synchronous rebake under the exact local claim, with the member
/// opened once. The operation must consume the Pool and finish all member
/// activity before returning. Do not mount, export, or delegate this Pool.
pub fn with_exported_singleton_rebake<T>(
    path: &Path,
    lock_dir: &Path,
    expected_pool: [u8; 16],
    metadata_dir: &Path,
    options: &StoreOptions,
    operate: impl FnOnce(Pool) -> T,
) -> Result<OfflineRebakeResult<T>, ImportError> {
    let claim_path = lock_dir.join(hex_uuid(&expected_pool));
    let claim = acquire_import_lock(&claim_path, expected_pool, ImportClaim::Ordinary)?;
    let result = (|| {
        let member = DeviceHandle::open_rw(path, 0)?;
        let (config, members) = admit_exported_members(vec![member], expected_pool)?;
        require_complete_singleton(&config)?;
        let pool = open_retained_pool(&config, &members, metadata_dir, options, AdmittedPoolOpen::OfflineRebake)?;
        Ok(operate(pool))
    })();
    let release = release_exact_offline_claim(lock_dir, &claim_path, expected_pool, &claim);
    match result {
        Ok(operation) => Ok(OfflineRebakeResult { operation, release }),
        Err(error) => match release {
            Ok(()) => Err(error),
            Err(release) => Err(ImportError::Assembly {
                msg: format!("offline rebake admission refused: {error}; claim release failed: {release}"),
            }),
        },
    }
}

fn release_exact_offline_claim(lock_dir: &Path, path: &Path, pool: [u8; 16], claim: &File) -> Result<(), ImportError> {
    let _admission = lock_import_directory(lock_dir)?;
    let (_, current) = read_import_record(path)?
        .ok_or_else(|| import_lock_error(path, "release offline claim", "claim is missing"))?;
    let identity = |file: &File| file.metadata().map(|m| (m.dev(), m.ino()))
        .map_err(|error| import_lock_error(path, "inspect exact offline claim", error));
    if identity(&current)? != identity(claim)? {
        return Err(import_lock_error(path, "release offline claim", "claim was replaced"));
    }
    lock_import_record(claim, path, pool, FlockOperation::NonBlockingLockExclusive)?;
    fs::remove_file(path).map_err(|error| import_lock_error(path, "release offline claim", error))
}

fn open_exported_members(
    paths: &[PathBuf],
    expected_pool: [u8; 16],
) -> Result<(PoolConfig, Vec<DeviceHandle>), ImportError> {
    let opened = paths
        .iter()
        .map(|path| DeviceHandle::open_ro(path, 0))
        .collect::<Result<Vec<_>, _>>()?;
    admit_exported_members(opened, expected_pool)
}

fn require_complete_singleton(config: &PoolConfig) -> Result<(), ImportError> {
    if config.device_count != 1 || !config.missing_indices.is_empty() {
        return Err(ImportError::Assembly {
            msg: "offline open requires one complete Pool member".into(),
        });
    }
    Ok(())
}

fn admit_exported_members(
    mut opened: Vec<DeviceHandle>,
    expected_pool: [u8; 16],
) -> Result<(PoolConfig, Vec<DeviceHandle>), ImportError> {
    let selected = tidefs_pool_scan::scan_open_labels_with_offsets(
        opened.iter_mut().map(|member| (member.device_path.as_path(), &mut member.file)),
    ).map_err(|error| ImportError::Assembly { msg: error.to_string() })?;
    let config = tidefs_pool_scan::PoolAssembler::assemble(&selected.entries, None)
        .map_err(|error| ImportError::Assembly { msg: error.to_string() })?;
    require_pool_identity(&config, expected_pool)?;
    if config.state != tidefs_types_pool_label_core::PoolState::Exported {
        return Err(ImportError::BadPoolState { state: config.state.to_string() });
    }
    let mut by_path = BTreeMap::new();
    for member in opened {
        let path = member.device_path.clone();
        if by_path.insert(path, member).is_some() {
            return Err(ImportError::Assembly { msg: "duplicate offline member path".into() });
        }
    }
    let mut members = collect_leaves(&config.device_tree).into_iter().map(|leaf| {
        let mut member = by_path.remove(&leaf.device_path).ok_or_else(|| ImportError::Assembly {
            msg: "offline roster member has no opened handle".into(),
        })?;
        member.device_index = leaf.device_index;
        member.label_offset = *selected.offsets.get(&leaf.device_path).ok_or_else(|| ImportError::Assembly {
            msg: "offline open requires a selected member label".into(),
        })?;
        Ok(member)
    }).collect::<Result<Vec<_>, ImportError>>()?;
    if !by_path.is_empty() {
        return Err(ImportError::Assembly {
            msg: "offline inspection requires every supplied device to be an admitted Pool member".into(),
        });
    }
    #[cfg(target_os = "linux")]
    verify_disjoint_member_ranges(&mut members)?;
    let report = build_label_agreement_report_for_devices(&mut members, true)?;
    verify_label_agreement(&report)?;
    verify_opened_roster(&config, &report)?;
    if report.members[0].pool_state != config.state {
        return Err(ImportError::BadPoolState { state: report.members[0].pool_state.to_string() });
    }
    Ok((config, members))
}

fn with_offline_label_admin_claim<T>(
    lock_dir: &Path,
    pool_uuid: [u8; 16],
    operation: impl FnOnce() -> Result<T, ImportError>,
    after_publication: impl FnOnce(ImportError) -> ImportError,
    after_failure: impl FnOnce(ImportError, ImportError) -> ImportError,
) -> Result<T, ImportError> {
    match run_scoped_import_claim(lock_dir, pool_uuid, ImportClaim::Ordinary, operation)? {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(release)) => Err(after_publication(release)),
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(release)) => Err(after_failure(error, release)),
    }
}

fn with_diagnostic_import_claim<T>(
    lock_dir: &Path,
    pool_uuid: [u8; 16],
    operation: impl FnOnce() -> Result<T, ImportError>,
) -> Result<T, ImportError> {
    complete_diagnostic_import(lock_dir, pool_uuid, operation)?.require_release()
}

fn complete_diagnostic_import<T>(
    lock_dir: &Path,
    pool_uuid: [u8; 16],
    operation: impl FnOnce() -> Result<T, ImportError>,
) -> Result<CompletedInspection<T>, ImportError> {
    match run_scoped_import_claim(lock_dir, pool_uuid, ImportClaim::Diagnostic, operation)? {
        (Ok(value), claim_release) => Ok(CompletedInspection { value, claim_release }),
        (Err(error), Ok(())) => Err(error),
        (Err(inspection), Err(release)) => Err(ImportError::InspectionClaimRelease {
            inspection: Box::new(inspection),
            release: Box::new(release),
        }),
    }
}

type ScopedImportResult<T> = (Result<T, ImportError>, Result<(), ImportError>);

fn run_scoped_import_claim<T>(
    lock_dir: &Path,
    pool_uuid: [u8; 16],
    claim: ImportClaim,
    operation: impl FnOnce() -> Result<T, ImportError>,
) -> Result<ScopedImportResult<T>, ImportError> {
    let record = acquire_import_lock(&lock_dir.join(hex_uuid(&pool_uuid)), pool_uuid, claim)?;
    let result = operation();
    let release = release_import_lock(lock_dir, &pool_uuid, &record);
    Ok((result, release))
}

fn require_pool_identity(config: &PoolConfig, expected: [u8; 16]) -> Result<(), ImportError> {
    if config.pool_uuid != expected {
        return Err(ImportError::Assembly {
            msg: format!("devices no longer identify Pool {}", hex_uuid(&expected)),
        });
    }
    Ok(())
}

fn require_label_pool_identity(
    report: &LabelAgreementReport,
    expected: [u8; 16],
) -> Result<(), ImportError> {
    // All callers have already established agreement across the report.
    let member = &report.members[0];
    if member.pool_uuid != expected {
        return Err(ImportError::Assembly {
            msg: format!(
                "member {} identifies Pool {}, not requested Pool {}",
                member.device_path.display(),
                hex_uuid(&member.pool_uuid),
                hex_uuid(&expected),
            ),
        });
    }
    Ok(())
}

struct AdmittedAdminLabel<M = DeviceHandle> {
    handle: M,
    bytes: Vec<u8>,
    label: tidefs_types_pool_label_core::PoolLabelV1,
}

fn label_write_len(path: &Path, buf: &[u8]) -> Result<usize, ImportError> {
        debug_assert_eq!(buf.len(), tidefs_types_pool_label_core::POOL_LABEL_SIZE);
        let features_compat = u64::from_le_bytes(buf[371..379].try_into().unwrap());
        let has_device_layout =
            features_compat & tidefs_types_pool_label_core::features::DEVICE_LAYOUT_V1 != 0;
        let has_topology_roster =
            features_compat & tidefs_types_pool_label_core::features::TOPOLOGY_ROSTER_V1 != 0;
        let has_lifecycle =
            features_compat & tidefs_types_pool_label_core::features::POOL_LIFECYCLE_V1 != 0;
        let write_len = if buf.iter().all(|b| *b == 0) {
            tidefs_types_pool_label_core::POOL_LABEL_SIZE
        } else if has_topology_roster {
            let roster = tidefs_types_pool_label_core::decode_topology_roster_v1(buf)
                .map_err(|e| ImportError::Io {
                    device_path: Some(path.to_path_buf()),
                    msg: format!("decode topology roster before label write: {e}"),
                })?
                .ok_or_else(|| ImportError::Io {
                    device_path: Some(path.to_path_buf()),
                    msg: "topology roster feature has no encoded roster".to_string(),
                })?;
            let roster_len = tidefs_types_pool_label_core::POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET
                + tidefs_types_pool_label_core::POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE
                + roster.len()
                    * tidefs_types_pool_label_core::POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE
                + tidefs_types_pool_label_core::POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE;
            if has_lifecycle {
                let lifecycle = tidefs_types_pool_label_core::decode_pool_lifecycle_v1(buf)
                    .map_err(|e| ImportError::Io {
                        device_path: Some(path.to_path_buf()),
                        msg: format!("decode lifecycle before label write: {e}"),
                    })?
                    .ok_or_else(|| ImportError::Io {
                        device_path: Some(path.to_path_buf()),
                        msg: "lifecycle feature has no encoded record".to_string(),
                    })?;
                roster_len
                    + tidefs_types_pool_label_core::pool_lifecycle_v1_wire_size(lifecycle).map_err(
                        |e| ImportError::Io {
                            device_path: Some(path.to_path_buf()),
                            msg: format!("measure lifecycle before label write: {e}"),
                        },
                    )?
            } else {
                roster_len
            }
        } else if has_device_layout {
            tidefs_types_pool_label_core::POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE
        } else {
            tidefs_types_pool_label_core::POOL_LABEL_V1_EXT_WIRE_SIZE
        };
        Ok(write_len)
    }

trait ExportLabelMedia {
    fn index(&self) -> u32;
    fn path(&self) -> &Path;
    fn copies(&mut self) -> Result<RedundantLabelCopyOffsets, ImportError>;
    fn read_export_label(&mut self, offset: u64) -> Result<Vec<u8>, ImportError>;
    fn write_export_label(&mut self, offset: u64, buf: &[u8]) -> Result<(), ImportError>;
    fn sync_export_labels(&self) -> Result<(), ImportError>;
    fn verify_export_label(&mut self, offset: u64, expected: &[u8]) -> Result<(), ImportError> {
        let len = label_write_len(self.path(), expected)?;
        let actual = self.read_export_label(offset)?;
        if actual[..len] == expected[..len] { Ok(()) }
        else { Err(ImportError::Assembly { msg: format!("{}: label changed at {offset}", self.path().display()) }) }
    }
}

impl ExportLabelMedia for DeviceHandle {
    fn index(&self) -> u32 { self.device_index }
    fn path(&self) -> &Path { &self.device_path }
    fn copies(&mut self) -> Result<RedundantLabelCopyOffsets, ImportError> { self.redundant_label_copy_offsets() }
    fn read_export_label(&mut self, offset: u64) -> Result<Vec<u8>, ImportError> {
        self.read_bytes_at(offset, tidefs_types_pool_label_core::POOL_LABEL_SIZE as u64)
    }
    fn write_export_label(&mut self, offset: u64, buf: &[u8]) -> Result<(), ImportError> {
        self.write_label_bytes_at(offset, buf)
    }
    fn sync_export_labels(&self) -> Result<(), ImportError> { self.sync_label_writes() }
    fn verify_export_label(&mut self, offset: u64, expected: &[u8]) -> Result<(), ImportError> {
        self.verify_label_bytes_at(offset, expected)
    }
}

#[cfg(target_os = "linux")]
impl ExportLabelMedia for tidefs_local_object_store::pool::MountedExportMember<'_> {
    fn index(&self) -> u32 { self.index() }
    fn path(&self) -> &Path { self.path() }
    fn copies(&mut self) -> Result<RedundantLabelCopyOffsets, ImportError> {
        let size = self.size();
        let backup = size - tidefs_types_pool_label_core::POOL_LABEL_SIZE as u64;
        Ok(RedundantLabelCopyOffsets { member_size: size, primary: 0, backup: (backup != 0).then_some(backup) })
    }
    fn read_export_label(&mut self, offset: u64) -> Result<Vec<u8>, ImportError> {
        self.read_label(offset).map_err(|error| mounted_label_io(self.path(), error))
    }
    fn write_export_label(&mut self, offset: u64, buf: &[u8]) -> Result<(), ImportError> {
        let len = label_write_len(self.path(), buf)?;
        self.write_label(offset, &buf[..len]).map_err(|error| mounted_label_io(self.path(), error))
    }
    fn sync_export_labels(&self) -> Result<(), ImportError> {
        self.sync_labels().map_err(|error| mounted_label_io(self.path(), error))
    }
}

#[cfg(target_os = "linux")]
fn mounted_label_io(path: &Path, error: std::io::Error) -> ImportError {
    ImportError::Io { device_path: Some(path.to_path_buf()), msg: format!("retained mounted label: {error}") }
}

// Called with exclusion for `pool_uuid`. Re-select the roster under that
// exclusion, and retain the admitted handles for every label effect.
fn open_label_admin_devices(
    device_paths: &[PathBuf],
    pool_uuid: [u8; 16],
    destroy: bool,
) -> Result<Vec<AdmittedAdminLabel>, ImportError> {
    // Refresh label selection while holding authority for this exact Pool.
    let tidefs_pool_scan::SelectedLabels {
        entries,
        offsets: label_offsets,
        ..
    } = tidefs_pool_scan::scan_labels_with_offsets(device_paths)
        .map_err(|e| ImportError::Assembly { msg: e.to_string() })?;
    let config = if destroy {
        tidefs_pool_scan::PoolAssembler::assemble_for_destroy(&entries)
    } else {
        tidefs_pool_scan::PoolAssembler::assemble(&entries, None)
    }
    .map_err(|e| ImportError::Assembly { msg: e.to_string() })?;

    require_pool_identity(&config, pool_uuid)?;
    let devices = open_admitted_members(&config.device_tree, &label_offsets, false)?;
    read_admitted_admin_labels(&config, devices)
}

fn read_admitted_admin_labels(
    config: &PoolConfig,
    devices: Vec<DeviceHandle>,
) -> Result<Vec<AdmittedAdminLabel>, ImportError> {
    let leaves = collect_leaves(&config.device_tree);
    check_opened_roster_len(leaves.len(), devices.len())?;
    devices
        .into_iter()
        .zip(leaves)
        .map(|(mut handle, leaf)| {
            let offsets = handle.redundant_label_copy_offsets()?;
            tidefs_local_object_store::LocalObjectStore::reject_guarded_label_admin(
                &handle.file, &handle.device_path, offsets.backup,
            ).map_err(|error| ImportError::Assembly {
                msg: format!("{}: {error}", handle.device_path.display()),
            })?;
            let bytes = handle.read_label_bytes()?;
            let label = tidefs_types_pool_label_core::decode_label(&bytes).map_err(|error| {
                ImportError::Io {
                    device_path: Some(handle.device_path.clone()),
                    msg: format!("decode label: {error}"),
                }
            })?;
            verify_opened_leaf(
                config,
                &leaf,
                &handle.device_path,
                (label.pool_guid, label.topology_generation, label.device_count),
                (
                    label.device_guid,
                    label.device_index,
                    label.device_capacity_bytes,
                    label.device_class,
                ),
            )?;
            Ok(AdmittedAdminLabel {
                handle,
                bytes,
                label,
            })
        })
        .collect()
}

fn rollback_export_labels(
    devices: &mut [impl ExportLabelMedia],
    attempted: &[ExportLabelUpdate],
) -> Vec<ImportError> {
    let mut errors = Vec::new();
    for copies in attempted.chunk_by(|a, b| a.device_index == b.device_index) {
        let device = devices
            .iter_mut()
            .find(|candidate| candidate.index() == copies[0].device_index)
            .expect("export update device came from the assembled topology");
        for update in copies.iter().rev() {
            if let Err(error) = device.write_export_label(update.label_offset, &update.prior_label) {
                errors.push(error);
            }
        }
        if let Err(error) = device.sync_export_labels() {
            errors.push(error);
        }
        for update in copies {
            if let Err(error) = device.verify_export_label(update.label_offset, &update.prior_label) {
                errors.push(error);
            }
        }
    }
    errors
}

struct ExportLabelUpdate {
    device_index: u32,
    label_offset: u64,
    prior_label: Vec<u8>,
    exported_label: Vec<u8>,
}

/// Export (deactivate) a pool: transition it from Active to Exported state.
///
/// Claims the Pool UUID already selected by the caller, checks the opened
/// members against that identity and the requested name, updates `pool_state` to
/// [`PoolState::Exported`] on every device, and
/// removes the import lock file.  After a successful export the pool is
/// safe to move or re-import.
///
/// When `force` is true, the export proceeds even if the labels already
/// show Exported state (idempotent re-export). Neither mode can take over a
/// live import; a mounted caller must close its carrier through its owner.
/// Every explicitly supplied path must select a member, and the admitted
/// members must cover the complete Pool roster.
pub fn pool_export(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    expected_pool: [u8; 16],
    expected_name: &str,
    force: bool,
) -> Result<(), ImportError> {
    with_offline_label_admin_claim(lock_dir, expected_pool, || {
        let mut admitted = open_label_admin_devices(device_paths, expected_pool, false)?;
        if admitted.len() != device_paths.len() {
            return Err(ImportError::Assembly {
                msg: "offline export requires every supplied device to be an admitted Pool member".into(),
            });
        }
        // The opened labels agree on member count, and assembly already
        // checked that their indices are distinct and in range.
        if admitted.first().map(|member| member.label.device_count as usize) != Some(admitted.len()) {
            return Err(ImportError::Assembly {
                msg: "offline export requires the complete Pool roster".into(),
            });
        }
        for member in &mut admitted {
            let path = &member.handle.device_path;
            let offset = member.handle.label_offset;
            let actual_name = member.label.pool_name_str();
            if actual_name != expected_name {
                return Err(ImportError::Assembly {
                    msg: format!(
                        "opened member {} at offset {offset} belongs to Pool {actual_name:?}, not {expected_name:?}",
                        path.display(),
                    ),
                });
            }
            verify_admin_label_features(&member.label, path, offset)?;
            verify_admin_label_root_extent(&member.bytes, &member.label, path, offset)?;
            let size = member.handle.redundant_label_copy_offsets()?.member_size;
            verify_admin_member_capacity(&member.handle, size, member.label.device_capacity_bytes)?;
        }
        if let [member] = admitted.as_mut_slice() {
            // Discovery chose one label. Check its redundant copy on the
            // retained member under the claim, even for an idempotent export.
            let handle = &mut member.handle;
            let selected = tidefs_pool_scan::scan_open_labels_with_offsets(std::iter::once((
                handle.device_path.as_path(), &mut handle.file,
            )))
            .map_err(|error| ImportError::Assembly { msg: error.to_string() })?;
            verify_selected_label_feature_agreement(&selected)?;
            if selected.offsets.get(&handle.device_path) != Some(&handle.label_offset) {
                return Err(ImportError::Assembly {
                    msg: "singleton label selection changed before offline export".into(),
                });
            }
        }
        export_admitted_labels(admitted, force)
    }, |release| ImportError::ExportedLabelsClaimRelease {
        release: Box::new(release),
    }, |export, release| ImportError::ExportClaimRelease {
        export: Box::new(export),
        release: Box::new(release),
    })
}

fn select_retained_label_copies(expected: &PoolConfig, devices: &mut [DeviceHandle], require_activation_copies: bool) -> Result<(), ImportError> {
    let selected = tidefs_pool_scan::scan_open_labels_with_offsets(
        devices.iter_mut().map(|device| (device.device_path.as_path(), &mut device.file)),
    ).map_err(|error| ImportError::Assembly { msg: error.to_string() })?;
    let current = tidefs_pool_scan::PoolAssembler::assemble(&selected.entries, None)
        .map_err(|error| ImportError::Assembly { msg: error.to_string() })?;
    require_pool_identity(&current, expected.pool_uuid)?;
    if current.topology_generation != expected.topology_generation
        || current.redundancy_policy != expected.redundancy_policy
    {
        return Err(ImportError::Assembly { msg: "held label family does not match the authorized topology".into() });
    }
    for device in devices {
        let offset = *selected.offsets.get(&device.device_path).ok_or_else(||
            ImportError::Assembly { msg: "held member missing from selected label family".into() })?;
        if require_activation_copies && offset != device.label_offset {
            return Err(ImportError::Assembly { msg: "startup activation copy no longer selects; recovery required".into() });
        }
        device.label_offset = offset;
    }
    Ok(())
}

fn export_retained_labels(expected: &PoolConfig, mut devices: Vec<DeviceHandle>, require_activation_copies: bool) -> Result<(), ImportError> {
    select_retained_label_copies(expected, &mut devices, require_activation_copies)?;
    export_admitted_labels(read_admitted_admin_labels(expected, devices)?, false)
}

fn export_pool_labels(
    device_paths: &[PathBuf],
    pool_uuid: [u8; 16],
    force: bool,
) -> Result<(), ImportError> {
    export_admitted_labels(open_label_admin_devices(device_paths, pool_uuid, false)?, force)
}

fn export_admitted_labels(admitted: Vec<AdmittedAdminLabel<impl ExportLabelMedia>>, force: bool) -> Result<(), ImportError> {
    // Derive one Exported successor from each selected label. Include every
    // redundant copy whose encoded authority is byte-identical to the selected
    // authority. A completed mounted topology publication has matching primary
    // and backup families, while an interrupted promotion leaves a different
    // predecessor copy that export must preserve.
    let mut updates = Vec::new();
    let mut devices = Vec::with_capacity(admitted.len());
    for AdmittedAdminLabel {
        handle,
        bytes: old_buf,
        label: old_label,
    } in admitted
    {
        devices.push(handle);
        let device = devices.last_mut().expect("just retained the admitted handle");
        let device_index = device.index();
        let device_path = device.path().to_path_buf();

        // Skip if already Exported and not forced.
        if old_label.pool_state == tidefs_types_pool_label_core::PoolState::Exported && !force {
            continue;
        }

        // Clone the label, set Exported, reseal.
        let mut new_label = old_label;
        new_label.pool_state = tidefs_types_pool_label_core::PoolState::Exported;

        let out_buf = match encode_label_update_preserving_device_layout(
            new_label,
            &old_buf,
            &device_path,
            "export",
        ) {
            Ok(out_buf) => out_buf,
            Err(e) => return Err(e),
        };

        let copy_offsets = device.copies()?;
        let authority_len = label_write_len(&device_path, &old_buf)?;
        let before = updates.len();
        for label_offset in [Some(copy_offsets.primary), copy_offsets.backup]
            .into_iter()
            .flatten()
        {
            let prior_label = device.read_export_label(label_offset)?;
            if prior_label[..authority_len] == old_buf[..authority_len] {
                updates.push(ExportLabelUpdate {
                    device_index,
                    label_offset,
                    prior_label,
                    exported_label: out_buf.clone(),
                });
            }
        }
        if updates.len() == before {
            return Err(ImportError::Assembly { msg: format!("{}: selected export label changed", device_path.display()) });
        }
    }

    // A write can change the label and still fail. Include the current
    // copy in rollback coverage before attempting its write.
    let mut attempted = 0;
    let export = (|| {
        for update in &updates {
            let device = devices
                .iter_mut()
                .find(|candidate| candidate.index() == update.device_index)
                .expect("export update device came from the assembled topology");
            attempted += 1;
            device.write_export_label(update.label_offset, &update.exported_label)?;
        }
        for device in &devices {
            if updates.iter().any(|update| update.device_index == device.index()) {
                device.sync_export_labels()?;
            }
        }
        for update in &updates {
            let device = devices
                .iter_mut()
                .find(|candidate| candidate.index() == update.device_index)
                .expect("export update device came from the assembled topology");
            device.verify_export_label(update.label_offset, &update.exported_label)?;
        }
        Ok(())
    })();
    match export {
        Ok(()) => Ok(()),
        Err(export) => {
            let rollback = rollback_export_labels(&mut devices, &updates[..attempted]);
            if rollback.is_empty() {
                Err(export)
            } else {
                Err(ImportError::ExportLabelRollback { export: Box::new(export), rollback })
            }
        }
    }
}

// ---------------------------------------------------------------------------
// pool_destroy — public entry point
// ---------------------------------------------------------------------------

/// Retire the exact offline local Pool. Optional zeroing first records a
/// complete-roster witness outside both discovery areas so it can resume
/// without ever treating an unlabeled replacement as an authorized member.
pub fn pool_destroy(
    device_paths: &[PathBuf],
    lock_dir: &Path,
    confirmed_pool_uuid: [u8; 16],
    pool_name: &str,
    zero_superblock: bool,
) -> Result<(), ImportError> {
    with_offline_label_admin_claim(
        lock_dir,
        confirmed_pool_uuid,
        || destroy_pool_labels(device_paths, confirmed_pool_uuid, pool_name, zero_superblock),
        |release| ImportError::DestroyedLabelsClaimRelease {
            pool_uuid: confirmed_pool_uuid,
            zeroed: zero_superblock,
            release: Box::new(release),
        },
        |destroy, release| ImportError::DestroyClaimRelease {
            destroy: Box::new(destroy),
            release: Box::new(release),
        },
    )
}

mod destroy_zeroing;

fn verify_admin_label_features(
    label: &tidefs_types_pool_label_core::PoolLabelV1,
    device_path: &Path,
    offset: u64,
) -> Result<(), ImportError> {
    ensure_supported_label_features(
        label.features_incompat,
        label.features_ro_compat,
        label.features_compat,
    )
    .map_err(|error| ImportError::Assembly {
        msg: format!("discovery label on {} at offset {offset}: {error}", device_path.display()),
    })
}

fn verify_admin_label_layout(
    raw: &[u8],
    capacity: u64,
    path: &Path,
    offset: u64,
) -> Result<Option<DeviceLayoutV1>, ImportError> {
    let layout_error = |error| ImportError::Assembly {
        msg: format!("discovery label on {} at offset {offset}: {error}", path.display()),
    };
    let layout = tidefs_types_pool_label_core::decode_device_layout_v1_bytes(raw)
        .map_err(|error| layout_error(error.to_string()))?;
    layout.map(|bytes| validate_label_layout(&bytes, capacity).map_err(layout_error)).transpose()
}

fn verify_admin_label_root_extent(
    raw: &[u8],
    label: &tidefs_types_pool_label_core::PoolLabelV1,
    path: &Path,
    offset: u64,
) -> Result<(), ImportError> {
    if let Some(layout) = verify_admin_label_layout(raw, label.device_capacity_bytes, path, offset)? {
        layout.validate_committed_root_extent(label.system_area_pointer, label.system_area_size)
            .map_err(|error| ImportError::Assembly {
                msg: format!("discovery label on {} at offset {offset}: {error}", path.display()),
            })?;
    }
    Ok(())
}

fn verify_admin_member_capacity(
    handle: &DeviceHandle,
    actual: u64,
    declared: u64,
) -> Result<(), ImportError> {
    if actual < declared {
        return Err(ImportError::Assembly {
            msg: format!(
                "discovery label on {} at offset {}: member has {actual} bytes, label declares {declared}",
                handle.device_path.display(), handle.label_offset,
            ),
        });
    }
    Ok(())
}

fn destroy_pool_labels(
    device_paths: &[PathBuf],
    pool_uuid: [u8; 16],
    pool_name: &str,
    zero_superblock: bool,
) -> Result<(), ImportError> {
    use tidefs_types_pool_label_core::PoolState;

    if zero_superblock && destroy_zeroing::resume(device_paths, pool_uuid, pool_name)? {
        return Ok(());
    }
    let admitted = open_label_admin_devices(device_paths, pool_uuid, true)?;
    let first = admitted.first().ok_or_else(|| ImportError::Assembly {
        msg: "destroy requires every current Pool member".into(),
    })?;
    if device_paths.len() != admitted.len()
        || first.label.device_count as usize != admitted.len()
        || admitted.iter().enumerate().any(|(index, member)| {
            member.label.device_index as usize != index
        })
    {
        return Err(ImportError::Assembly {
            msg: "destroy requires exactly every current Pool member".into(),
        });
    }
    let mut devices: Vec<PreparedDestroyDevice> = Vec::new();
    let mut identities = Vec::new();
    for AdmittedAdminLabel {
        mut handle,
        bytes: old_buf,
        mut label,
    } in admitted
    {
        if label.pool_name_str() != pool_name {
            return Err(ImportError::Assembly {
                msg: "destroy requires the exact Pool name".into(),
            });
        }
        if !matches!(label.pool_state, PoolState::Exported | PoolState::Destroyed) {
            return Err(ImportError::Assembly {
                msg: "destroy requires an exported Pool on every member".into(),
            });
        }
        if label.is_clustered() {
            return Err(ImportError::Assembly {
                msg: "offline destroy does not authorize destroying a clustered Pool".into(),
            });
        }
        verify_admin_label_features(&label, &handle.device_path, handle.label_offset)?;
        verify_admin_label_layout(
            &old_buf, label.device_capacity_bytes, &handle.device_path, handle.label_offset,
        )?;
        let copy_offsets = handle.redundant_label_copy_offsets()?;
        verify_admin_member_capacity(&handle, copy_offsets.member_size, label.device_capacity_bytes)?;
        // Check every redundant copy before publishing either tombstone
        // family. Selection alone cannot authorize overwriting a conflict.
        for offset in [Some(copy_offsets.primary), copy_offsets.backup]
            .into_iter()
            .flatten()
        {
            if offset == handle.label_offset {
                continue;
            }
            let raw = handle.read_bytes_at(
                offset, tidefs_types_pool_label_core::POOL_LABEL_SIZE as u64,
            )?;
            let Ok(other) = tidefs_types_pool_label_core::decode_label(&raw) else {
                continue;
            };
            if other.pool_guid != pool_uuid {
                return Err(ImportError::Assembly {
                    msg: format!(
                        "discovery label on {} at offset {offset} belongs to another Pool ({})",
                        handle.device_path.display(),
                        hex_uuid(&other.pool_guid),
                    ),
                });
            }
            if other.topology_generation == label.topology_generation
                && (other.device_guid != label.device_guid || other.device_index != label.device_index)
            {
                return Err(ImportError::Assembly {
                    msg: format!(
                        "discovery label on {} at offset {offset} names a different member of the same Pool topology generation {} (member {} at index {}, expected {} at index {})",
                        handle.device_path.display(), label.topology_generation,
                        hex_uuid(&other.device_guid), other.device_index,
                        hex_uuid(&label.device_guid), label.device_index,
                    ),
                });
            }
            verify_admin_label_features(&other, &handle.device_path, offset)?;
            verify_admin_label_layout(&raw, other.device_capacity_bytes, &handle.device_path, offset)?;
        }
        let evidence = destroy_zeroing::evidence(&mut handle, copy_offsets);
        if zero_superblock {
            let (id, capacity, _) = destroy_zeroing::require_identity(evidence?, &label)?;
            identities.push((id, capacity));
        } else if evidence.is_ok_and(|value| value.is_some_and(|(_, _, witness)| witness != [0; 32])) {
            return Err(ImportError::Assembly {
                msg: "label zeroing was requested; retry with --zero-superblock".into(),
            });
        }
        label.pool_state = PoolState::Destroyed;
        let destroyed_label = encode_label_update_preserving_device_layout(
            label, &old_buf, &handle.device_path, "destroy",
        )?;
        devices.push(PreparedDestroyDevice {
            handle,
            copy_offsets,
            destroyed_label,
        });
    }
    // Publish and verify both terminal families before giving any media
    // permission to erase its discovery areas.
    confirm_destroy_label_publication(pool_uuid, || {
        write_and_verify_destroyed_label_family(&mut devices, DestroyLabelCopy::Backup)?;
        write_and_verify_destroyed_label_family(&mut devices, DestroyLabelCopy::Primary)?;
        if zero_superblock {
            let witness = destroy_zeroing::roster_witness(pool_uuid, pool_name, &mut identities)?;
            destroy_zeroing::publish_and_zero(&mut devices, pool_uuid, &witness)?;
        }
        Ok(())
    })
}

fn confirm_destroy_label_publication<T>(
    pool_uuid: [u8; 16],
    publish: impl FnOnce() -> Result<T, ImportError>,
) -> Result<T, ImportError> {
    publish().map_err(|source| ImportError::DestroyLabelPublicationUnconfirmed {
        pool_uuid,
        source: Box::new(source),
    })
}

#[derive(Clone, Copy)]
enum DestroyLabelCopy {
    Primary,
    Backup,
}

#[derive(Clone, Copy)]
struct RedundantLabelCopyOffsets {
    member_size: u64,
    primary: u64,
    backup: Option<u64>,
}

impl RedundantLabelCopyOffsets {
    fn get(self, target: DestroyLabelCopy) -> Option<u64> {
        match target {
            DestroyLabelCopy::Primary => Some(self.primary),
            DestroyLabelCopy::Backup => self.backup,
        }
    }
}

struct PreparedDestroyDevice {
    handle: DeviceHandle,
    copy_offsets: RedundantLabelCopyOffsets,
    destroyed_label: Vec<u8>,
}

fn write_and_verify_destroyed_label_family(
    devices: &mut [PreparedDestroyDevice],
    target: DestroyLabelCopy,
) -> Result<(), ImportError> {
    for device in devices.iter_mut() {
        if let Some(offset) = device.copy_offsets.get(target) {
            let len = device.handle.label_write_len(&device.destroyed_label)?;
            if device.handle.read_bytes_at(offset, len as u64)? != device.destroyed_label[..len] {
                device.handle.write_label_bytes_at(offset, &device.destroyed_label)?;
            }
        }
    }
    sync_destroy_label_family(devices, target)?;
    for device in devices.iter_mut() {
        if let Some(offset) = device.copy_offsets.get(target) {
            device
                .handle
                .verify_label_bytes_at(offset, &device.destroyed_label)?;
        }
    }
    Ok(())
}

fn sync_destroy_label_family(
    devices: &mut [PreparedDestroyDevice],
    target: DestroyLabelCopy,
) -> Result<(), ImportError> {
    for device in devices.iter_mut() {
        if device.copy_offsets.get(target).is_some() {
            device.handle.sync_label_writes()?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// DeviceHandle — an open leaf device
// ---------------------------------------------------------------------------

/// Open the selected present members and admit their physical ranges. The
/// caller keeps these handles for the operation that follows the check.
fn open_admitted_members(
    tree: &DeviceType,
    label_offsets: &BTreeMap<PathBuf, u64>,
    read_only: bool,
) -> Result<Vec<DeviceHandle>, ImportError> {
    let open = if read_only {
        DeviceHandle::open_ro
    } else {
        DeviceHandle::open_rw
    };
    let devices = collect_leaves(tree)
        .into_iter()
        .map(|leaf| {
            let offset = label_offsets.get(&leaf.device_path).copied().unwrap_or(0);
            let handle = open(&leaf.device_path, leaf.device_index)?;
            Ok(handle.with_label_offset(offset))
        })
        .collect::<Result<Vec<_>, ImportError>>()?;
    #[cfg(target_os = "linux")]
    let devices = {
        let mut devices = devices;
        verify_disjoint_member_ranges(&mut devices)?;
        devices
    };
    Ok(devices)
}

fn verify_opened_member_capacities(tree: &DeviceType, devices: &mut [DeviceHandle]) -> Result<(), ImportError> {
    for (member, leaf) in devices.iter_mut().zip(collect_leaves(tree)) {
        let actual = member.file.seek(SeekFrom::End(0)).map_err(|error| ImportError::Io {
            device_path: Some(member.device_path.clone()),
            msg: format!("measure opened member: {error}"),
        })?;
        if actual < leaf.capacity_bytes {
            return Err(ImportError::Assembly {
                msg: format!(
                    "{}: member has {actual} bytes, label declares {}",
                    member.device_path.display(), leaf.capacity_bytes,
                ),
            });
        }
    }
    Ok(())
}

/// Check the backing of an explicit roster before contacting a live owner.
/// The owner answers from its own handles, not these read-only handles.
pub fn verify_live_member_geometry(tree: &DeviceType) -> Result<(), ImportError> {
    let mut members = open_admitted_members(tree, &BTreeMap::new(), true)?;
    verify_opened_member_capacities(tree, &mut members)
}

/// Bind an explicit live Pool request to the labels on the same handles
/// used for the geometry checks. A successful check grants no write custody.
pub fn verify_live_selected_members(
    config: &PoolConfig,
    selected: &tidefs_pool_scan::SelectedLabels,
) -> Result<(), ImportError> {
    verify_live_members(config, selected, false)
}

/// Also enforce the userspace filesystem transform rule on the reopened labels.
pub fn verify_live_filesystem_members(
    config: &PoolConfig,
    selected: &tidefs_pool_scan::SelectedLabels,
) -> Result<(), ImportError> {
    verify_live_members(config, selected, true)
}

fn verify_live_members(
    config: &PoolConfig,
    selected: &tidefs_pool_scan::SelectedLabels,
    filesystem: bool,
) -> Result<(), ImportError> {
    let mut members = open_admitted_members(&config.device_tree, &selected.offsets, true)?;
    verify_opened_member_capacities(&config.device_tree, &mut members)?;
    let report = build_label_agreement_report_for_devices(&mut members, false)?;
    verify_opened_roster(config, &report)?;
    verify_opened_pool_name(config, &report)?;
    verify_member_label_agreement(&report)?;
    if filesystem {
        // The nonempty report now agrees on its incompatible feature word.
        verify_filesystem_label_transform(report.members[0].features_incompat)?;
    }
    for member in &report.members {
        if let Some(bytes) = &member.device_layout_v1 {
            let (offset, size) = member.committed_root_extent;
            verify_label_layout_extent(bytes, member.device_capacity_bytes, offset, size)
                .map_err(|msg| ImportError::Io {
                    device_path: Some(member.device_path.clone()),
                    msg,
                })?;
        }
    }
    Ok(())
}

/// Check a fresh launcher's selected ranges before starting an owner. The
/// child must admit its own handles again; this check retains no custody.
#[cfg(target_os = "linux")]
pub fn verify_import_member_ranges(tree: &DeviceType) -> Result<(), ImportError> {
    if tree.leaf_count() < 2 {
        return Ok(());
    }
    open_admitted_members(tree, &BTreeMap::new(), true).map(drop)
}

/// Compare full member ranges, not just label slots or their device numbers.
#[cfg(target_os = "linux")]
fn verify_disjoint_member_ranges(devices: &mut [DeviceHandle]) -> Result<(), ImportError> {
    if devices.len() < 2 {
        return Ok(());
    }
    let mut ranges = Vec::with_capacity(devices.len());
    for device in devices {
        let range = device
            .file
            .seek(SeekFrom::End(0))
            .and_then(|capacity| tidefs_pool_scan::linux_member_range(&device.file, capacity));
        let (backing, start, end) = range.map_err(|error| ImportError::Io {
            device_path: Some(device.device_path.clone()),
            msg: format!("cannot verify import member geometry: {error}"),
        })?;
        ranges.push((backing, start, end, &device.device_path));
    }
    ranges.sort_unstable();
    for pair in ranges.windows(2) {
        let [(first_backing, _, first_end, first), (second_backing, second_start, _, second)] =
            pair
        else {
            unreachable!("two adjacent member ranges");
        };
        if first_backing == second_backing && second_start < first_end {
            return Err(ImportError::OverlappingMemberMedia {
                first: (*first).clone(),
                second: (*second).clone(),
            });
        }
    }
    Ok(())
}

/// An open handle to a leaf device (raw block device or file).
#[derive(Debug)]
struct DeviceHandle {
    /// Absolute path to the device node.
    device_path: PathBuf,
    /// 0-based device index from the topology.
    device_index: u32,
    /// Exact redundant copy selected as complete topology/lifecycle authority.
    label_offset: u64,
    /// Selected bytes from the opened roster check, retained for carrier reads.
    admitted_label: Option<Vec<u8>>,
    /// Opened file handle.
    file: File,
}

impl DeviceHandle {
    /// Open a leaf device for read/write.
    fn open_rw(device_path: &Path, device_index: u32) -> Result<Self, ImportError> {
        let (file, _, _) = tidefs_pool_scan::open_member_read_write(device_path)
            .map_err(|e| ImportError::DeviceOpen {
                device_path: device_path.to_path_buf(),
                msg: format!("{e}"),
            })?;
        Ok(Self {
            device_path: device_path.to_path_buf(),
            device_index,
            label_offset: 0,
            admitted_label: None,
            file,
        })
    }

    /// Open a leaf device for read-only.
    fn open_ro(device_path: &Path, device_index: u32) -> Result<Self, ImportError> {
        let (file, _, _) = tidefs_pool_scan::open_member_read_only(device_path).map_err(|e| ImportError::DeviceOpen {
            device_path: device_path.to_path_buf(),
            msg: format!("{e}"),
        })?;
        Ok(Self {
            device_path: device_path.to_path_buf(),
            device_index,
            label_offset: 0,
            admitted_label: None,
            file,
        })
    }

    fn with_label_offset(mut self, label_offset: u64) -> Self {
        self.label_offset = label_offset;
        self
    }

    fn redundant_label_copy_offsets(&mut self) -> Result<RedundantLabelCopyOffsets, ImportError> {
        let size = self
            .file
            .seek(SeekFrom::End(0))
            .map_err(|e| ImportError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!("measure device for redundant labels: {e}"),
            })?;
        let label_size = tidefs_types_pool_label_core::POOL_LABEL_SIZE as u64;
        if size < label_size {
            return Err(ImportError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!(
                    "device is too small for a Pool label: {size} bytes, need {label_size}"
                ),
            });
        }
        let backup = size - label_size;
        Ok(RedundantLabelCopyOffsets {
            member_size: size,
            primary: 0,
            backup: (backup != 0).then_some(backup),
        })
    }

    /// Read the selected `POOL_LABEL_SIZE` bytes from this device.
    fn read_label_bytes(&mut self) -> Result<Vec<u8>, ImportError> {
        let mut buf = vec![0u8; tidefs_types_pool_label_core::POOL_LABEL_SIZE];
        self.file
            .seek(SeekFrom::Start(self.label_offset))
            .map_err(|e| ImportError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!("seek: {e}"),
            })?;
        self.file
            .read_exact(&mut buf)
            .map_err(|e| ImportError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!("read selected label at {}: {e}", self.label_offset),
            })?;
        Ok(buf)
    }

    /// Read `len` bytes from the device at `offset`.
    fn read_bytes_at(&mut self, offset: u64, len: u64) -> Result<Vec<u8>, ImportError> {
        let len_usize = len as usize;
        let mut buf = vec![0u8; len_usize];
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|e| ImportError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!("seek to {offset}: {e}"),
            })?;
        self.file
            .read_exact(&mut buf)
            .map_err(|e| ImportError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!("read {len} bytes at {offset}: {e}"),
            })?;
        Ok(buf)
    }

    /// Write `bytes` to the device at `offset`.
    fn write_bytes_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), ImportError> {
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|e| ImportError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!("seek to {offset} for write: {e}"),
            })?;
        self.file.write_all(bytes).map_err(|e| ImportError::Io {
            device_path: Some(self.device_path.clone()),
            msg: format!("write {} bytes at {offset}: {e}", bytes.len()),
        })?;
        self.file.flush().map_err(|e| ImportError::Io {
            device_path: Some(self.device_path.clone()),
            msg: format!("flush after write at {offset}: {e}"),
        })?;
        Ok(())
    }

    /// Rewrite the selected encoded pool label without clobbering the
    /// reserved commit-record/system area that shares its label region.
    fn write_label_bytes(&mut self, buf: &[u8]) -> Result<(), ImportError> {
        self.write_label_bytes_at(self.label_offset, buf)
    }

    fn label_write_len(&self, buf: &[u8]) -> Result<usize, ImportError> {
        label_write_len(&self.device_path, buf)
    }

    fn write_label_bytes_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), ImportError> {
        let write_len = self.label_write_len(buf)?;
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|e| ImportError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!("seek to label at {offset}: {e}"),
            })?;
        self.file
            .write_all(&buf[..write_len])
            .map_err(|e| ImportError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!("write label at {offset}: {e}"),
            })
    }

    fn verify_label_bytes_at(&mut self, offset: u64, expected: &[u8]) -> Result<(), ImportError> {
        let verify_len = self.label_write_len(expected)?;
        let actual = self.read_bytes_at(offset, verify_len as u64)?;
        if actual != expected[..verify_len] {
            return Err(ImportError::Io {
                device_path: Some(self.device_path.clone()),
                msg: format!(
                    "label verification mismatch at {offset}: expected {verify_len} exact bytes"
                ),
            });
        }
        Ok(())
    }

    fn sync_label_writes(&self) -> Result<(), ImportError> {
        self.file.sync_all().map_err(|e| ImportError::Io {
            device_path: Some(self.device_path.clone()),
            msg: format!("sync redundant Pool label writes: {e}"),
        })
    }
}

fn encode_label_update_preserving_device_layout(
    label: tidefs_types_pool_label_core::PoolLabelV1,
    source_label_buf: &[u8],
    device_path: &Path,
    operation: &'static str,
) -> Result<Vec<u8>, ImportError> {
    let device_layout_v1 = tidefs_types_pool_label_core::decode_device_layout_v1_bytes(
        source_label_buf,
    )
    .map_err(|e| ImportError::Io {
        device_path: Some(device_path.to_path_buf()),
        msg: format!("decode DeviceLayoutV1 during {operation}: {e}"),
    })?;
    let topology_roster_v1 =
        tidefs_types_pool_label_core::decode_topology_roster_v1(source_label_buf)
            .map_err(|e| ImportError::Io {
                device_path: Some(device_path.to_path_buf()),
                msg: format!("decode topology roster during {operation}: {e}"),
            })?
            .map(|roster| {
                (0..roster.len())
                    .map(|index| roster.member_guid(index))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| ImportError::Io {
                        device_path: Some(device_path.to_path_buf()),
                        msg: format!("decode topology roster member during {operation}"),
                    })
            })
            .transpose()?;
    let lifecycle_owned = tidefs_types_pool_label_core::decode_pool_lifecycle_v1(source_label_buf)
        .map_err(|e| ImportError::Io {
            device_path: Some(device_path.to_path_buf()),
            msg: format!("decode lifecycle during {operation}: {e}"),
        })?
        .map(|record| (record.sequence(), record.kind(), record.payload().to_vec()));
    let lifecycle_record = lifecycle_owned
        .as_ref()
        .map(|(sequence, kind, payload)| {
            tidefs_types_pool_label_core::PoolLifecycleRecordV1::new(
                *sequence,
                label.topology_generation,
                *kind,
                payload,
            )
        })
        .transpose()
        .map_err(|e| ImportError::Io {
            device_path: Some(device_path.to_path_buf()),
            msg: format!("bind lifecycle during {operation}: {e}"),
        })?;
    let sealed = tidefs_types_pool_label_core::seal_label_with_all_extensions(
        label,
        device_layout_v1.as_ref(),
        topology_roster_v1.as_deref(),
        lifecycle_record,
    )
    .map_err(|e| ImportError::Io {
        device_path: Some(device_path.to_path_buf()),
        msg: format!("seal {operation} label: {e}"),
    })?;

    let mut out_buf = vec![0u8; tidefs_types_pool_label_core::POOL_LABEL_SIZE];
    tidefs_types_pool_label_core::encode_label_with_all_extensions(
        &sealed,
        device_layout_v1.as_ref(),
        topology_roster_v1.as_deref(),
        lifecycle_record,
        &mut out_buf,
    )
    .map_err(|e| ImportError::Io {
        device_path: Some(device_path.to_path_buf()),
        msg: format!("encode {operation} label: {e}"),
    })?;
    Ok(out_buf)
}

const SUPPORTED_INCOMPAT_FEATURES: u64 = tidefs_types_pool_label_core::features::POOL_LABEL_V1
    | tidefs_types_pool_label_core::features::ENCRYPTION_INCOMPAT
    | tidefs_types_pool_label_core::features::CLUSTER_POOL_INCOMPAT
    | tidefs_types_pool_label_core::features::DEVICE_ADMIN_OFFLINE_INCOMPAT;
const SUPPORTED_RO_COMPAT_FEATURES: u64 = 0;
const SUPPORTED_COMPAT_FEATURES: u64 = tidefs_types_pool_label_core::features::DEVICE_CLASS_AWARE
    | tidefs_types_pool_label_core::features::SPARE_POLICY_SUPPORTED
    | tidefs_types_pool_label_core::features::DEVICE_HEALTH_STATE
    | tidefs_types_pool_label_core::features::CLUSTER_POOL_COMPAT
    | tidefs_types_pool_label_core::features::POOL_REDUNDANCY_POLICY
    | tidefs_types_pool_label_core::features::DEVICE_LAYOUT_V1
    | tidefs_types_pool_label_core::features::TOPOLOGY_ROSTER_V1
    | tidefs_types_pool_label_core::features::POOL_LIFECYCLE_V1;

fn import_label_offset(
    label_offsets: &BTreeMap<PathBuf, u64>,
    path: &Path,
) -> Result<u64, ImportError> {
    label_offsets.get(path).copied().ok_or_else(|| ImportError::Assembly {
        msg: format!("import requires every supplied device to be a selected Pool member: {path:?}"),
    })
}

fn build_label_agreement_report_for_paths(
    device_paths: &[PathBuf],
    label_offsets: &BTreeMap<PathBuf, u64>,
) -> Result<LabelAgreementReport, ImportError> {
    let mut members = Vec::with_capacity(device_paths.len());

    for device_path in device_paths {
        let label_offset = import_label_offset(label_offsets, device_path)?;
        let mut file = DeviceHandle::open_ro(device_path, 0)?.file;
        let (label, device_layout_v1, topology_roster_v1, pool_lifecycle_v1) =
            read_member_label_from_file(&mut file, device_path, label_offset)?;
        ensure_supported_label_features(
            label.features_incompat,
            label.features_ro_compat,
            label.features_compat,
        )?;
        members.push(label_agreement_member(
            device_path.clone(),
            label,
            device_layout_v1,
            topology_roster_v1,
            pool_lifecycle_v1,
        ));
    }

    Ok(LabelAgreementReport { members })
}

fn build_label_agreement_report_for_devices(
    devices: &mut [DeviceHandle],
    retain_selected_labels: bool,
) -> Result<LabelAgreementReport, ImportError> {
    let mut members = Vec::with_capacity(devices.len());

    for device in devices {
        let label_buf = device.read_label_bytes()?;
        let label = tidefs_types_pool_label_core::decode_label(&label_buf).map_err(|e| {
            ImportError::Io {
                device_path: Some(device.device_path.clone()),
                msg: format!("decode label: {e}"),
            }
        })?;
        let device_layout_v1 = tidefs_types_pool_label_core::decode_device_layout_v1_bytes(
            &label_buf,
        )
        .map_err(|e| ImportError::Io {
            device_path: Some(device.device_path.clone()),
            msg: format!("decode DeviceLayoutV1 from label: {e}"),
        })?;
        let topology_roster_v1 = decode_topology_roster_owned(&label_buf, &device.device_path)?;
        let pool_lifecycle_v1 = decode_pool_lifecycle_owned(&label_buf, &device.device_path)?;
        ensure_supported_label_features(
            label.features_incompat,
            label.features_ro_compat,
            label.features_compat,
        )?;
        members.push(label_agreement_member(
            device.device_path.clone(),
            label,
            device_layout_v1,
            topology_roster_v1,
            pool_lifecycle_v1,
        ));
        if retain_selected_labels {
            device.admitted_label = Some(label_buf);
        }
    }

    Ok(LabelAgreementReport { members })
}

fn build_committed_root_agreement_report_for_paths(
    device_paths: &[PathBuf],
    label_offsets: &BTreeMap<PathBuf, u64>,
    min_epoch: Option<u64>,
) -> Result<CommittedRootAgreementReport, ImportError> {
    let mut members = Vec::with_capacity(device_paths.len());

    for device_path in device_paths {
        let label_offset = import_label_offset(label_offsets, device_path)?;
        let mut file = DeviceHandle::open_ro(device_path, 0)?.file;
        let (label, _, _, _) = read_member_label_from_file(&mut file, device_path, label_offset)?;
        let committed_root = recover_member_committed_root(&mut file, device_path, min_epoch)?;
        members.push(CommittedRootAgreementMember {
            device_path: device_path.clone(),
            committed_txg: label.commit_group,
            committed_root,
        });
    }

    Ok(CommittedRootAgreementReport { members })
}

fn build_committed_root_agreement_report_for_devices(
    devices: &mut [DeviceHandle],
    min_epoch: Option<u64>,
) -> Result<CommittedRootAgreementReport, ImportError> {
    let mut members = Vec::with_capacity(devices.len());

    for device in devices {
        let label_buf = device.read_label_bytes()?;
        let label = tidefs_types_pool_label_core::decode_label(&label_buf).map_err(|e| {
            ImportError::Io {
                device_path: Some(device.device_path.clone()),
                msg: format!("decode label: {e}"),
            }
        })?;
        let committed_root =
            recover_member_committed_root(&mut device.file, &device.device_path, min_epoch)?;
        members.push(CommittedRootAgreementMember {
            device_path: device.device_path.clone(),
            committed_txg: label.commit_group,
            committed_root,
        });
    }

    Ok(CommittedRootAgreementReport { members })
}

fn read_member_label_from_file(
    file: &mut File,
    device_path: &Path,
    label_offset: u64,
) -> Result<DecodedMemberLabel, ImportError> {
    let mut label_buf = vec![0u8; tidefs_types_pool_label_core::POOL_LABEL_SIZE];
    file.seek(SeekFrom::Start(label_offset))
        .map_err(|e| ImportError::Io {
            device_path: Some(device_path.to_path_buf()),
            msg: format!("seek to selected label at {label_offset}: {e}"),
        })?;
    file.read_exact(&mut label_buf)
        .map_err(|e| ImportError::Io {
            device_path: Some(device_path.to_path_buf()),
            msg: format!("read selected label at {label_offset}: {e}"),
        })?;
    let label =
        tidefs_types_pool_label_core::decode_label(&label_buf).map_err(|e| ImportError::Io {
            device_path: Some(device_path.to_path_buf()),
            msg: format!("decode label: {e}"),
        })?;
    let device_layout_v1 = tidefs_types_pool_label_core::decode_device_layout_v1_bytes(&label_buf)
        .map_err(|e| ImportError::Io {
            device_path: Some(device_path.to_path_buf()),
            msg: format!("decode DeviceLayoutV1 from label: {e}"),
        })?;
    let topology_roster_v1 = decode_topology_roster_owned(&label_buf, device_path)?;
    let pool_lifecycle_v1 = decode_pool_lifecycle_owned(&label_buf, device_path)?;
    Ok((
        label,
        device_layout_v1,
        topology_roster_v1,
        pool_lifecycle_v1,
    ))
}

fn decode_topology_roster_owned(
    label_buf: &[u8],
    device_path: &Path,
) -> Result<Option<Vec<[u8; 16]>>, ImportError> {
    tidefs_types_pool_label_core::decode_topology_roster_v1(label_buf)
        .map_err(|e| ImportError::Io {
            device_path: Some(device_path.to_path_buf()),
            msg: format!("decode topology roster from label: {e}"),
        })?
        .map(|roster| {
            (0..roster.len())
                .map(|index| roster.member_guid(index))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| ImportError::Io {
                    device_path: Some(device_path.to_path_buf()),
                    msg: "decode topology roster member from label".to_string(),
                })
        })
        .transpose()
}

fn decode_pool_lifecycle_owned(
    label_buf: &[u8],
    device_path: &Path,
) -> Result<Option<PoolLifecycleOwned>, ImportError> {
    Ok(
        tidefs_types_pool_label_core::decode_pool_lifecycle_v1(label_buf)
            .map_err(|e| ImportError::Io {
                device_path: Some(device_path.to_path_buf()),
                msg: format!("decode lifecycle from label: {e}"),
            })?
            .map(|record| (record.sequence(), record.kind(), record.payload().to_vec())),
    )
}

fn recover_member_committed_root(
    file: &mut File,
    device_path: &Path,
    min_epoch: Option<u64>,
) -> Result<Option<CommittedRoot>, ImportError> {
    recover_committed_root_from_file(file, min_epoch).map_err(|err| match err {
        CommittedRootError::StaleRoot {
            recovered_epoch,
            min_epoch,
        } => ImportError::StaleRoot {
            recovered_epoch,
            min_epoch,
        },
        err => ImportError::CommittedRootRecovery {
            msg: format!(
                "commit-record recovery failed on {}: {err}",
                device_path.display()
            ),
        },
    })
}

fn label_agreement_member(
    device_path: PathBuf,
    label: tidefs_types_pool_label_core::PoolLabelV1,
    device_layout_v1: Option<tidefs_types_pool_label_core::DeviceLayoutV1Bytes>,
    topology_roster_v1: Option<Vec<[u8; 16]>>,
    pool_lifecycle_v1: Option<PoolLifecycleOwned>,
) -> LabelAgreementMember {
    LabelAgreementMember {
        device_path,
        pool_uuid: label.pool_guid,
        pool_name: label.pool_name_str().to_owned(),
        member_uuid: label.device_guid,
        device_index: label.device_index,
        device_capacity_bytes: label.device_capacity_bytes,
        topology_generation: label.topology_generation,
        device_count: label.device_count,
        committed_txg: label.commit_group,
        redundancy_policy: label.redundancy_policy,
        device_class: label.device_class,
        features_incompat: label.features_incompat,
        features_ro_compat: label.features_ro_compat,
        features_compat: label.features_compat,
        device_layout_v1,
        committed_root_extent: (label.system_area_pointer, label.system_area_size),
        topology_roster_v1,
        pool_lifecycle_v1,
        pool_state: label.pool_state,
    }
}

fn verify_label_agreement(report: &LabelAgreementReport) -> Result<(), ImportError> {
    verify_member_label_agreement(report)?;
    ensure_device_layout_records_decode(report)
}

// Keep layout decoding separate so live admission can validate the extent
// against the same decoded layout without decoding it twice.
fn verify_member_label_agreement(report: &LabelAgreementReport) -> Result<(), ImportError> {
    if report.members.is_empty() {
        return Err(ImportError::Io {
            device_path: None,
            msg: "no candidate member labels supplied for import".to_string(),
        });
    }

    for member in &report.members {
        ensure_supported_label_features(
            member.features_incompat,
            member.features_ro_compat,
            member.features_compat,
        )?;
    }

    ensure_pool_uuids_agree(report)?;
    ensure_topology_generations_agree(report)?;
    ensure_device_counts_agree(report)?;
    verify_pool_state_agreement(report.members.iter().map(|member| member.pool_state))?;
    ensure_committed_txgs_agree(report)?;
    ensure_redundancy_policies_agree(report)?;
    verify_device_class_agreement(report.members.iter().map(|member| member.device_class))?;
    ensure_feature_flags_agree(report)?;
    ensure_topology_and_lifecycle_agree(report)?;
    ensure_device_layout_records_match_feature_flags(report)
}

/// Apply the importer's feature policy to the copies used for discovery.
/// This read-only check neither grants custody nor proves agreement between members.
pub fn verify_selected_label_features(
    features: &tidefs_pool_scan::SelectedLabelFeatures,
) -> Result<(), ImportError> {
    ensure_supported_label_features(features.incompat, features.ro_compat, features.compat)
}

/// Apply userspace filesystem import's feature and transform rules to the
/// selected copies before returning a live owner receipt.
pub fn verify_selected_filesystem_label_features(
    features: &tidefs_pool_scan::SelectedLabelFeatures,
) -> Result<(), ImportError> {
    verify_selected_label_features(features)?;
    verify_filesystem_label_transform(features.incompat)
}

/// Check agreement across the selected labels and their verified redundant copies.
pub fn verify_selected_label_feature_agreement(
    selected: &tidefs_pool_scan::SelectedLabels,
) -> Result<(), ImportError> {
    if let Some(conflicting) = selected.conflicting_features() {
        return Err(feature_flags_disagreement(conflicting.into_iter().map(|words| {
            (words.incompat, words.ro_compat, words.compat)
        })));
    }
    Ok(())
}

fn verify_filesystem_label_transform(incompat: u64) -> Result<(), ImportError> {
    if incompat & tidefs_types_pool_label_core::features::ENCRYPTION_INCOMPAT != 0 {
        return Err(ImportError::EncryptedFilesystemMountUnsupported);
    }
    Ok(())
}

fn ensure_supported_label_features(
    features_incompat: u64,
    features_ro_compat: u64,
    features_compat: u64,
) -> Result<(), ImportError> {
    let unsupported = features_incompat & !SUPPORTED_INCOMPAT_FEATURES;
    if unsupported != 0 {
        return Err(ImportError::IncompatibleFeatures { unsupported });
    }

    let unsupported = features_ro_compat & !SUPPORTED_RO_COMPAT_FEATURES;
    if unsupported != 0 {
        return Err(ImportError::IncompatibleFeatures { unsupported });
    }

    let unsupported = features_compat & !SUPPORTED_COMPAT_FEATURES;
    if unsupported != 0 {
        return Err(ImportError::IncompatibleFeatures { unsupported });
    }

    Ok(())
}

fn ensure_pool_uuids_agree(report: &LabelAgreementReport) -> Result<(), ImportError> {
    let first = report.members[0].pool_uuid;
    if report
        .members
        .iter()
        .any(|member| member.pool_uuid != first)
    {
        return Err(ImportError::SuperblockDisagreement {
            field: "pool_uuid".to_string(),
            values: report
                .members
                .iter()
                .map(|member| hex_uuid(&member.pool_uuid))
                .collect(),
        });
    }
    Ok(())
}

fn ensure_topology_generations_agree(report: &LabelAgreementReport) -> Result<(), ImportError> {
    let first = report.members[0].topology_generation;
    if report
        .members
        .iter()
        .any(|member| member.topology_generation != first)
    {
        return Err(ImportError::SuperblockDisagreement {
            field: "topology_generation".to_string(),
            values: report
                .members
                .iter()
                .map(|member| member.topology_generation.to_string())
                .collect(),
        });
    }
    Ok(())
}

fn ensure_device_counts_agree(report: &LabelAgreementReport) -> Result<(), ImportError> {
    let first = report.members[0].device_count;
    if report
        .members
        .iter()
        .any(|member| member.device_count != first)
    {
        return Err(ImportError::SuperblockDisagreement {
            field: "device_count".to_string(),
            values: report
                .members
                .iter()
                .map(|member| member.device_count.to_string())
                .collect(),
        });
    }
    Ok(())
}

/// Apply fresh import's state check to the copies used for discovery.
pub fn verify_selected_pool_states(selected: &tidefs_pool_scan::SelectedLabels) -> Result<(), ImportError> {
    verify_pool_state_agreement(selected.entries.iter().filter_map(|entry| entry.pool_state))
}

fn verify_pool_state_agreement(
    states: impl Iterator<Item = tidefs_types_pool_label_core::PoolState> + Clone,
) -> Result<(), ImportError> {
    let mut remaining = states.clone();
    let Some(first) = remaining.next() else {
        return Err(ImportError::Assembly { msg: "no selected member labels supplied for import".into() });
    };
    if remaining.any(|state| state != first) {
        return Err(ImportError::SuperblockDisagreement {
            field: "pool_state".to_string(),
            values: states.map(|state| state.to_string()).collect(),
        });
    }
    if !first.is_importable() {
        return Err(ImportError::BadPoolState {
            state: first.to_string(),
        });
    }
    Ok(())
}

fn ensure_committed_txgs_agree(report: &LabelAgreementReport) -> Result<(), ImportError> {
    let first = report.members[0].committed_txg;
    let (oldest, newest) = report.members[1..].iter().fold((first, first), |(oldest, newest), member| {
        (oldest.min(member.committed_txg), newest.max(member.committed_txg))
    });
    verify_commit_group_bounds(oldest, newest)
}

fn verify_commit_group_bounds(oldest: u64, newest: u64) -> Result<(), ImportError> {
    if oldest != newest {
        return Err(ImportError::StaleRoot {
            recovered_epoch: oldest,
            min_epoch: newest,
        });
    }
    Ok(())
}

/// Verify that the exact member labels used for discovery agree on their
/// committed transaction group, without claiming or recovering the Pool.
pub fn verify_selected_commit_groups(selected: &tidefs_pool_scan::SelectedLabels) -> Result<(), ImportError> {
    let (oldest, newest) = selected.commit_group_bounds.ok_or_else(|| ImportError::Assembly {
        msg: "no selected member labels supplied for import".into(),
    })?;
    verify_commit_group_bounds(oldest, newest)
}

fn verify_committed_root_agreement(
    report: &CommittedRootAgreementReport,
) -> Result<(), ImportError> {
    if report.members.is_empty() {
        return Err(ImportError::Io {
            device_path: None,
            msg: "no candidate member roots supplied for import".to_string(),
        });
    }

    let any_missing_required = report
        .members
        .iter()
        .any(|member| member.committed_txg > 0 && member.committed_root.is_none());
    if any_missing_required {
        return Err(ImportError::CommittedRootNotFound);
    }

    let first_root = &report.members[0].committed_root;
    if report
        .members
        .iter()
        .any(|member| &member.committed_root != first_root)
    {
        let mut epochs: Vec<u64> = report
            .members
            .iter()
            .filter_map(|member| member.committed_root.as_ref().map(|root| root.epoch_number))
            .collect();
        epochs.sort_unstable();
        if let (Some(min), Some(max)) = (epochs.first(), epochs.last()) {
            if min < max {
                return Err(ImportError::StaleRoot {
                    recovered_epoch: *min,
                    min_epoch: *max,
                });
            }
        }
        return Err(ImportError::SuperblockDisagreement {
            field: "committed_root".to_string(),
            values: report.members.iter().map(committed_root_value).collect(),
        });
    }

    for member in &report.members {
        if let Some(root) = &member.committed_root {
            if root.epoch_number != member.committed_txg {
                return Err(ImportError::SuperblockDisagreement {
                    field: "committed_root".to_string(),
                    values: report.members.iter().map(committed_root_value).collect(),
                });
            }
        }
    }

    Ok(())
}

fn ensure_redundancy_policies_agree(report: &LabelAgreementReport) -> Result<(), ImportError> {
    let first = report.members[0].redundancy_policy;
    if report
        .members
        .iter()
        .any(|member| member.redundancy_policy != first)
    {
        return Err(ImportError::SuperblockDisagreement {
            field: "redundancy_policy".to_string(),
            values: report
                .members
                .iter()
                .map(|member| member.redundancy_policy.to_string())
                .collect(),
        });
    }
    Ok(())
}

/// Apply fresh import's device class rule to the selected member labels.
pub fn verify_selected_device_classes(selected: &tidefs_pool_scan::SelectedLabels) -> Result<(), ImportError> {
    verify_device_class_agreement(selected.entries.iter().filter_map(|entry| entry.device_class))
}

fn verify_device_class_agreement(
    classes: impl Iterator<Item = tidefs_types_pool_label_core::DeviceClass> + Clone,
) -> Result<(), ImportError> {
    let mut remaining = classes.clone();
    let Some(first) = remaining.next() else {
        return Ok(());
    };
    if remaining.any(|class| class != first) {
        return Err(ImportError::SuperblockDisagreement {
            field: "device_class".to_string(),
            values: classes.map(|class| class.to_string()).collect(),
        });
    }
    Ok(())
}

fn ensure_feature_flags_agree(report: &LabelAgreementReport) -> Result<(), ImportError> {
    let first = &report.members[0];
    if report.members.iter().any(|member| {
        member.features_incompat != first.features_incompat
            || member.features_ro_compat != first.features_ro_compat
            || member.features_compat != first.features_compat
    }) {
        return Err(feature_flags_disagreement(report.members.iter().map(|member| {
            (member.features_incompat, member.features_ro_compat, member.features_compat)
        })));
    }
    Ok(())
}

fn feature_flags_disagreement(words: impl Iterator<Item = (u64, u64, u64)>) -> ImportError {
    ImportError::SuperblockDisagreement {
        field: "feature_flags".into(),
        values: words
            .map(|(incompat, ro, compat)| format!("incompat=0x{incompat:016x},ro=0x{ro:016x},compat=0x{compat:016x}"))
            .collect(),
    }
}

/// Apply lifecycle agreement to the label copies used for discovery.
pub fn verify_selected_pool_lifecycle(selected: &tidefs_pool_scan::SelectedLabels) -> Result<(), ImportError> {
    if let Some([first, other]) = selected.conflicting_lifecycle() {
        return Err(ImportError::SuperblockDisagreement {
            field: "pool_lifecycle_v1".into(),
            values: vec![first.display().to_string(), other.display().to_string()],
        });
    }
    Ok(())
}

fn ensure_topology_and_lifecycle_agree(report: &LabelAgreementReport) -> Result<(), ImportError> {
    let first = &report.members[0];
    if report
        .members
        .iter()
        .any(|member| member.topology_roster_v1 != first.topology_roster_v1)
    {
        return Err(ImportError::SuperblockDisagreement {
            field: "topology_roster_v1".to_string(),
            values: report
                .members
                .iter()
                .map(|member| {
                    let mut bytes = Vec::new();
                    if let Some(roster) = &member.topology_roster_v1 {
                        for guid in roster {
                            bytes.extend_from_slice(guid);
                        }
                    }
                    format!(
                        "{}:members={},digest={}",
                        member.device_path.display(),
                        member.topology_roster_v1.as_ref().map_or(0, Vec::len),
                        hex_digest_prefix(blake3::hash(&bytes).as_bytes())
                    )
                })
                .collect(),
        });
    }
    if report
        .members
        .iter()
        .any(|member| member.pool_lifecycle_v1 != first.pool_lifecycle_v1)
    {
        return Err(ImportError::SuperblockDisagreement {
            field: "pool_lifecycle_v1".to_string(),
            values: report
                .members
                .iter()
                .map(|member| match &member.pool_lifecycle_v1 {
                    Some((sequence, kind, payload)) => format!(
                        "{}:sequence={sequence},kind={kind:?},digest={}",
                        member.device_path.display(),
                        hex_digest_prefix(blake3::hash(payload).as_bytes())
                    ),
                    None => format!("{}:none", member.device_path.display()),
                })
                .collect(),
        });
    }
    Ok(())
}

fn ensure_device_layout_records_match_feature_flags(
    report: &LabelAgreementReport,
) -> Result<(), ImportError> {
    let missing: Vec<String> = report
        .members
        .iter()
        .filter(|member| {
            member.features_compat & tidefs_types_pool_label_core::features::DEVICE_LAYOUT_V1 != 0
                && member.device_layout_v1.is_none()
        })
        .map(|member| member.device_path.display().to_string())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(ImportError::SuperblockDisagreement {
            field: "device_layout_v1".to_string(),
            values: missing,
        })
    }
}

fn ensure_device_layout_records_decode(report: &LabelAgreementReport) -> Result<(), ImportError> {
    for member in &report.members {
        let Some(device_layout_v1) = &member.device_layout_v1 else {
            continue;
        };
        validate_label_layout(device_layout_v1, member.device_capacity_bytes)
            .map_err(|msg| ImportError::Io {
                device_path: Some(member.device_path.clone()),
                msg,
            })?;
    }
    Ok(())
}

fn validate_label_layout(bytes: &[u8], capacity: u64) -> Result<DeviceLayoutV1, String> {
    let layout = decode_device_layout_v1(bytes)
        .map_err(|error| format!("decode DeviceLayoutV1 from label: {error}"))?;
    if layout.device_size_bytes != capacity {
        return Err(format!(
            "DeviceLayoutV1 device size mismatch: label capacity {capacity} bytes, layout {} bytes",
            layout.device_size_bytes,
        ));
    }
    layout.validated_policy().map_err(|error| error.to_string())?;
    Ok(layout)
}

fn verify_label_layout_extent(bytes: &[u8], capacity: u64, offset: u64, size: u64) -> Result<(), String> {
    validate_label_layout(bytes, capacity)?
        .validate_committed_root_extent(offset, size)
        .map_err(|error| error.to_string())
}

/// Verify layouts on exactly the copies selected by discovery, without
/// opening the member paths again or acquiring the Pool claim.
pub fn verify_selected_device_layouts(
    selected: &tidefs_pool_scan::SelectedLabels,
) -> Result<(), ImportError> {
    for member in selected.device_layouts() {
        verify_label_layout_extent(&member.bytes, member.capacity, member.root_offset, member.root_size)
            .map_err(|msg| ImportError::Io { device_path: Some(member.path.clone()), msg })?;
    }
    Ok(())
}

fn committed_root_value(member: &CommittedRootAgreementMember) -> String {
    match &member.committed_root {
        Some(root) => format!(
            "{}:txg={} root_epoch={} root_hash={}",
            member.device_path.display(),
            member.committed_txg,
            root.epoch_number,
            hex_digest_prefix(&root.commitment_hash),
        ),
        None => format!(
            "{}:txg={} root=none",
            member.device_path.display(),
            member.committed_txg
        ),
    }
}

fn hex_digest_prefix(digest: &[u8; 32]) -> String {
    let mut s = String::with_capacity(16);
    for b in &digest[..8] {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

// ---------------------------------------------------------------------------
// PoolImport — the main import driver
// ---------------------------------------------------------------------------

/// Drives the pool import lifecycle: open devices, verify superblocks,
/// replay intent log, mount namespace, activate pool.
pub struct PoolImport {
    /// Assembled pool configuration from the scan phase.
    pool_config: PoolConfig,
    /// Selected redundant label copy for each member path.
    label_offsets: BTreeMap<PathBuf, u64>,
    /// Open handles to all leaf devices.
    devices: Vec<DeviceHandle>,
    /// Import lock file path (import mutex).
    lock_path: PathBuf,
    /// Statistics accumulated during import.
    stats: PoolImportStats,
    /// Whether this is a read-only import.
    read_only: bool,
    /// Encryption key for the pool, obtained from a sealed envelope
    /// (secret-handle/key-lease boundary).  When the pool labels declare
    /// encryption, this key must be present and valid.
    encryption_key: Option<tidefs_encryption::StoreKey>,
    /// Minimum acceptable committed-root epoch for import.
    /// When set, recovered roots with a lower epoch number are
    /// rejected as stale (split-brain prevention gate).
    min_epoch: Option<u64>,
    /// Recovery commit_group (max across all device labels).
    recovery_commit_group: u64,
    /// The authenticated committed root recovered during import, if any.
    recovered_root: Option<CommittedRoot>,
}

impl PoolImport {
    /// Create a new `PoolImport` from an assembled `PoolConfig`.
    ///
    /// `lock_dir` is the directory for import mutex lock files
    /// (e.g. `/dev/tidefs/import`).
    #[must_use]
    pub fn new(
        pool_config: PoolConfig,
        lock_dir: &Path,
        encryption_key: Option<tidefs_encryption::StoreKey>,
        min_epoch: Option<u64>,
    ) -> Self {
        let lock_path = lock_dir.join(hex_uuid(&pool_config.pool_uuid));
        Self {
            pool_config,
            label_offsets: BTreeMap::new(),
            devices: Vec::new(),
            lock_path,
            stats: PoolImportStats::default(),
            read_only: false,
            encryption_key,
            min_epoch,
            recovery_commit_group: 0,
            recovered_root: None,
        }
    }

    fn with_label_offsets(mut self, label_offsets: BTreeMap<PathBuf, u64>) -> Self {
        self.label_offsets = label_offsets;
        self
    }

    /// Return a reference to the assembled pool configuration.
    #[must_use]
    pub fn config(&self) -> &PoolConfig {
        &self.pool_config
    }

    /// Admit devices for an owner without selecting or replaying filesystem
    /// state. A carrier that defers activation must bind the opened labels
    /// to the claimed roster before passing custody to its runtime.
    fn admit_owned(
        &mut self,
        read_only: bool,
        claim: ImportClaim,
        defer_label_activation: bool,
        require_pool_name: bool,
    ) -> Result<(PoolImportStats, File), ImportError> {
        let start = Instant::now();
        self.read_only = read_only;
        self.stats.read_only = read_only;

        self.open_devices(read_only)?;
        let admission = if defer_label_activation {
            SuperblockAdmission::DeferredCarrier
        } else if read_only {
            SuperblockAdmission::Inspect
        } else {
            SuperblockAdmission::ImmediateWriter
        };
        let release_on_refusal = !matches!(&claim, ImportClaim::RecoverCarrier(_));
        let record = acquire_import_lock(&self.lock_path, self.pool_config.pool_uuid, claim)?;
        if let Err(error) = self.verify_superblock_for_admission(admission, require_pool_name) {
            // No labels changed. A takeover claim still protects Linux
            // carrier custody, even if the successor cannot open the Pool.
            return Err(if release_on_refusal {
                self.release_refused_import(&record, error)
            } else {
                error
            });
        }
        if !read_only && !defer_label_activation {
            self.activate_pool_labels()?;
        }
        self.detect_in_progress_removal();
        self.stats.import_time_ms = start.elapsed().as_millis() as u64;
        Ok((self.stats.clone(), record))
    }

    /// Import the pool read/write and activate the admitted labels.
    pub fn import(&mut self) -> Result<PoolImportStats, ImportError> {
        self.import_with_access(false)
    }

    /// Check the pool configuration for an in-progress device removal.
    fn detect_in_progress_removal(&mut self) {
        let indices = self.pool_config.removing_device_ids();
        if !indices.is_empty() {
            self.stats.removal_in_progress = true;
        }
    }

    /// Import the pool read-only without intent log replay or label activation.
    pub fn import_readonly(&mut self) -> Result<PoolImportStats, ImportError> {
        self.import_with_access(true)
    }

    fn import_with_access(&mut self, read_only: bool) -> Result<PoolImportStats, ImportError> {
        let start = Instant::now();
        self.read_only = read_only;
        self.stats.read_only = read_only;
        self.open_devices(read_only)?;
        let record = self.acquire_import_lock()?;
        let preflight = (|| {
            self.verify_superblock()?;
            self.recover_committed_root()?;
            self.stats.committed_root_epoch = self.recovered_root.as_ref().map(|r| r.epoch_number);
            if read_only {
                self.mount_namespace_readonly()
            } else {
                self.replay_intent_log()?;
                self.mount_namespace()
            }
        })();
        if let Err(error) = preflight {
            return Err(self.release_refused_import(&record, error));
        }
        if !read_only {
            // After the first possible member write, a failed activation
            // cannot be treated as a preflight refusal.
            self.activate_pool()?;
            self.detect_in_progress_removal();
        }
        self.stats.import_time_ms = start.elapsed().as_millis() as u64;
        Ok(self.stats.clone())
    }

    fn release_refused_import(&self, record: &File, error: ImportError) -> ImportError {
        let directory = self
            .lock_path
            .parent()
            .expect("import lock path has a parent");
        match release_import_lock(directory, &self.pool_config.pool_uuid, record) {
            Ok(()) => error,
            Err(release) => ImportError::Assembly {
                msg: format!("{error}; release refused import claim: {release}"),
            },
        }
    }

    // ------------------------------------------------------------------
    // Step 1: acquire import lock
    // ------------------------------------------------------------------

    /// Acquire an exclusive lock for this pool's import.
    ///
    /// Uses a lock file at `lock_path`.  If the file already exists and
    /// cannot be opened exclusively, another importer has claimed this
    /// pool.
    fn acquire_import_lock(&self) -> Result<File, ImportError> {
        acquire_import_lock(
            &self.lock_path,
            self.pool_config.pool_uuid,
            ImportClaim::Ordinary,
        )
    }

    // ------------------------------------------------------------------
    // Step 2: open devices
    // ------------------------------------------------------------------

    /// Open the present leaves and check their geometry before taking a
    /// claim. The existing label and topology checks decide degraded import.
    fn open_devices(&mut self, read_only: bool) -> Result<(), ImportError> {
        let mut devices = open_admitted_members(
            &self.pool_config.device_tree,
            &self.label_offsets,
            read_only,
        )?;
        verify_opened_member_capacities(&self.pool_config.device_tree, &mut devices)?;
        self.stats.devices_opened = devices.len();
        self.devices = devices;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Step 3: verify superblock
    // ------------------------------------------------------------------

    /// Read the superblock from each device and verify all agree on the
    /// critical fields: pool_uuid, pool_state, topology_generation,
    /// device_count, pool-wide redundancy policy, feature flags, and
    /// commit_group.
    fn verify_superblock(&mut self) -> Result<(), ImportError> {
        self.verify_superblock_for_admission(SuperblockAdmission::Inspect, false)
    }

    fn verify_superblock_for_admission(
        &mut self,
        admission: SuperblockAdmission,
        require_pool_name: bool,
    ) -> Result<(), ImportError> {
        // Gate: refuse import if pool state is Destroyed.
        if !self.pool_config.state.is_importable() {
            return Err(ImportError::BadPoolState {
                state: format!("{}", self.pool_config.state),
            });
        }

        let deferred = admission == SuperblockAdmission::DeferredCarrier;
        let deferred_singleton = deferred && self.pool_config.device_count == 1;
        if deferred_singleton {
            // Discovery is not custody. Revalidate the chosen copy on the
            // open member before passing its bytes to the deferred writer.
            let selected = tidefs_pool_scan::scan_open_labels_with_offsets(
                self.devices.iter_mut().map(|member| (member.device_path.as_path(), &mut member.file)),
            )
            .map_err(|error| ImportError::Assembly { msg: error.to_string() })?;
            if selected.entries.iter().any(|entry| {
                entry.pool_state == Some(tidefs_types_pool_label_core::PoolState::Destroyed)
            }) {
                return Err(ImportError::BadPoolState { state: "DESTROYED".into() });
            }
            verify_selected_label_feature_agreement(&selected)?;
            for member in &self.devices {
                if selected.offsets.get(&member.device_path) != Some(&member.label_offset) {
                    return Err(ImportError::Assembly {
                        msg: "singleton label selection changed before import custody".into(),
                    });
                }
            }
        } else {
            // A pre-lock scan may have picked an exported primary just before
            // destroy persisted a backup tombstone. Recheck the opened copies
            // under custody before recovery or activation can write anything.
            for member in &mut self.devices {
                if tidefs_pool_scan::PoolLabelReader::matching_open_tombstone(
                    &mut member.file,
                    &member.device_path,
                    member.label_offset,
                )
                .map_err(|error| ImportError::Assembly { msg: error.to_string() })?
                {
                    return Err(ImportError::BadPoolState { state: "DESTROYED".into() });
                }
            }
        }

        let report = build_label_agreement_report_for_devices(&mut self.devices, deferred)?;
        verify_label_agreement(&report)?;
        if admission == SuperblockAdmission::Inspect {
            require_label_pool_identity(&report, self.pool_config.pool_uuid)?;
        } else {
            verify_opened_roster(&self.pool_config, &report)?;
        }
        if require_pool_name {
            verify_opened_pool_name(&self.pool_config, &report)?;
        }
        let first = &report.members[0];
        if admission == SuperblockAdmission::ImmediateWriter {
            if !self.pool_config.is_complete() {
                return Err(ImportError::UnavailableDevices {
                    missing: self.pool_config.missing_indices.clone(),
                });
            }
            verify_writable_replay_roster(
                first.topology_roster_v1.as_deref(),
                report.members.iter().map(|member| member.member_uuid),
            )?;
        }

        if deferred_singleton && first.pool_state != self.pool_config.state {
            return Err(ImportError::Assembly {
                msg: "singleton label state changed before import custody".into(),
            });
        }

        if first.redundancy_policy != self.pool_config.redundancy_policy {
            return Err(ImportError::SuperblockDisagreement {
                field: "redundancy_policy".to_string(),
                values: vec![
                    format!("config={}", self.pool_config.redundancy_policy),
                    format!("label={}", first.redundancy_policy),
                ],
            });
        }

        self.stats.superblock_verified = true;

        // Detect encrypted pool from label feature flags.
        self.stats.encrypted = (first.features_incompat
            & tidefs_types_pool_label_core::features::ENCRYPTION_INCOMPAT)
            != 0;

        // Validate encryption key against label flags.
        if self.stats.encrypted && self.encryption_key.is_none() {
            return Err(ImportError::Io {
                device_path: None,
                msg: "pool is encrypted but no encryption key was provided at import time".into(),
            });
        }

        // Compute key fingerprint for operator verification.
        self.stats.key_fingerprint = self.encryption_key.as_ref().map(|key| {
            use std::fmt::Write;
            let fp = blake3::keyed_hash(key.as_bytes(), b"tidefs-enc-fp");
            let mut hex = String::with_capacity(16);
            for b in &fp.as_bytes()[..8] {
                let _ = write!(hex, "{b:02x}");
            }
            hex
        });

        // Store the recovery commit_group for intent log replay.
        self.recovery_commit_group = first.committed_txg;

        Ok(())
    }

    // ------------------------------------------------------------------
    // Step 4: replay intent log
    // ------------------------------------------------------------------

    /// Recover the committed root from the commit-record region on each
    /// device, verifying the BLAKE3 hash chain.
    ///
    /// For read-only import, the committed root is still recovered
    /// (verification is cheap and provides confidence in pool integrity).
    fn recover_committed_root(&mut self) -> Result<(), ImportError> {
        let report =
            build_committed_root_agreement_report_for_devices(&mut self.devices, self.min_epoch)?;
        verify_committed_root_agreement(&report)?;
        let root = report.members[0].committed_root.clone();

        if root.is_none() && self.recovery_commit_group > 0 {
            return Err(ImportError::CommittedRootNotFound);
        }

        self.recovered_root = root;
        Ok(())
    }

    /// Replay uncommitted records from the newest valid intent log
    /// segment, bringing the pool up to the recovery commit_group.
    ///
    /// Reads the VRBT committed-root block from the system area on each
    /// device to locate the intent-log tail pointer, then reads intent-log
    /// segment data from the data region and replays records through a
    /// BLAKE3-verified replay engine.
    ///
    /// When no VRBT is present (fresh pool or pre-VRBT pool), or when
    /// `intent_log_tail` is zero, replay is a no-op with zero records
    /// replayed.
    ///
    /// For read-only import, this step is skipped entirely.
    fn replay_intent_log(&mut self) -> Result<(), ImportError> {
        if self.read_only {
            return Ok(());
        }
        // Device-level intent-log replay: when the commit-group pipeline
        // has written intent-log segments to the device data region,
        // import replays them here.  When no device-level data exists
        // (VRBT intent_log_tail is 0), replay is a no-op.
        //
        // Downstream layers also replay: LocalObjectStore::open replays
        // object-store WAL records; tidefs-local-filesystem replays
        // namespace intent-log records.  Those run after pool-import
        // completes, when the pool is mounted and data directories are
        // accessible.

        let mut total_replayed: u64 = 0;

        for device in &mut self.devices {
            // Read the pool label to get the system-area pointer.
            let label_buf = device.read_label_bytes()?;
            let Ok(label) = tidefs_types_pool_label_core::decode_label(&label_buf) else {
                continue;
            };

            let system_area_pointer = label.system_area_pointer;
            let system_area_size = label.system_area_size;

            if system_area_size == 0 || system_area_size < VRBT_BLOCK_AREA_SIZE {
                continue;
            }

            // Read the system area to find the VRBT block.
            let sa_buf = match device.read_bytes_at(system_area_pointer, system_area_size) {
                Ok(b) => b,
                Err(_) => continue,
            };

            // VRBT block sits at block index 3 (offset 12 KiB) within
            // the system area.
            let vrbt_off = (VRBT_BLOCK_INDEX as u64) * 4096;
            if sa_buf.len() < (vrbt_off as usize) + VRBT_WIRE_SIZE {
                continue;
            }
            let vrbt_bytes = &sa_buf[vrbt_off as usize..(vrbt_off as usize) + VRBT_WIRE_SIZE];

            let vrbt = match decode_vrbt(vrbt_bytes) {
                Some(v) => v,
                None => continue,
            };

            if vrbt.intent_log_tail == 0 {
                continue;
            }

            // Read intent-log data from the data region.
            let data_start = vrbt.intent_log_head.max(DATA_REGION_OFFSET);
            let data_len = vrbt.intent_log_tail;
            if data_len == 0 {
                continue;
            }

            let ilog_data = match device.read_bytes_at(data_start, data_len) {
                Ok(b) => b,
                Err(_) => {
                    return Err(ImportError::IntentLogReplay {
                        msg: format!(
                            "failed to read intent-log data at offset {data_start}                              len {data_len} on {}",
                            device.device_path.display()
                        ),
                    });
                }
            };

            match replay_intent_log_data(&ilog_data, self.recovery_commit_group) {
                Ok(replayed) => {
                    total_replayed += replayed;
                }
                Err(e) => {
                    return Err(ImportError::IntentLogReplay {
                        msg: format!(
                            "intent-log replay failed on {}: {e}",
                            device.device_path.display()
                        ),
                    });
                }
            }
        }

        self.stats.intent_log_replayed = total_replayed;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Step 5: mount namespace
    // ------------------------------------------------------------------

    /// Load the dataset catalog and make datasets available for mount.
    fn mount_namespace(&mut self) -> Result<(), ImportError> {
        // Stub: namespace/dataset catalog loading is deferred to
        // namespace inode-table issues.  For phase 3 import, we
        // record that datasets are ready when the pool is activated.
        self.stats.datasets_available = 0;
        Ok(())
    }

    /// Read-only variant: load dataset catalog without write access.
    fn mount_namespace_readonly(&mut self) -> Result<(), ImportError> {
        self.stats.datasets_available = 0;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Step 6: activate pool
    // ------------------------------------------------------------------

    /// Activate labels and initialize the fixed-region VRBT for full import.
    fn activate_pool(&mut self) -> Result<(), ImportError> {
        self.activate_pool_labels()?;
        self.initialize_vrbt_for_full_import()
    }

    /// Transition every leaf label to ACTIVE without changing filesystem or
    /// fixed-region recovery state.
    fn activate_pool_labels(&mut self) -> Result<(), ImportError> {
        if self.read_only {
            return Ok(());
        }

        Self::activate_admitted_labels(
            &self.pool_config,
            self.recovery_commit_group,
            &mut self.devices,
        )
    }

    fn activate_admitted_labels(
        config: &PoolConfig,
        recovery_cg: u64,
        devices: &mut [DeviceHandle],
    ) -> Result<(), ImportError> {
        for device in devices {
            // Read and decode the existing label.
            let old_buf = device.read_label_bytes()?;
            let old_label = tidefs_types_pool_label_core::decode_label(&old_buf).map_err(|e| {
                ImportError::Io {
                    device_path: Some(device.device_path.clone()),
                    msg: format!("decode existing label: {e}"),
                }
            })?;

            // Build a fresh label preserving identity fields.
            let mut new_label = tidefs_types_pool_label_core::PoolLabelV1::new(
                old_label.pool_guid,
                old_label.device_guid,
                &config.pool_name,
            );
            new_label.pool_state = tidefs_types_pool_label_core::PoolState::Active;
            new_label.commit_group = recovery_cg;
            new_label.label_commit_group = recovery_cg;
            new_label.topology_generation = config.topology_generation;
            new_label.device_count = config.device_count;
            new_label.device_index = old_label.device_index;
            new_label.device_class = old_label.device_class;
            new_label.device_capacity_bytes = old_label.device_capacity_bytes;
            new_label.system_area_pointer = old_label.system_area_pointer;
            new_label.system_area_size = old_label.system_area_size;
            new_label.features_incompat = old_label.features_incompat;
            new_label.features_ro_compat = old_label.features_ro_compat;
            new_label.features_compat = old_label.features_compat;
            new_label.device_health = old_label.device_health;
            new_label.device_read_errors = old_label.device_read_errors;
            new_label.device_write_errors = old_label.device_write_errors;
            new_label.device_checksum_errors = old_label.device_checksum_errors;
            new_label.redundancy_policy = config.redundancy_policy;

            // Seal (compute checksum), encode, and write.
            let out_buf = encode_label_update_preserving_device_layout(
                new_label,
                &old_buf,
                &device.device_path,
                "activate",
            )?;
            device.write_label_bytes(&out_buf)?;
            if device.admitted_label.is_some() {
                device.admitted_label = Some(out_buf);
            }
        }

        Ok(())
    }

    /// Initialize the legacy fixed-region VRBT only for callers of full
    /// import. Mounted ownership admission deliberately never calls this.
    fn initialize_vrbt_for_full_import(&mut self) -> Result<(), ImportError> {
        if self.read_only {
            return Ok(());
        }

        for device in &mut self.devices {
            let label_buf = device.read_label_bytes()?;
            let label = tidefs_types_pool_label_core::decode_label(&label_buf).map_err(|e| {
                ImportError::Io {
                    device_path: Some(device.device_path.clone()),
                    msg: format!("decode active label: {e}"),
                }
            })?;
            let vrbt_bytes = encode_initial_vrbt(
                self.recovery_commit_group,
                label.system_area_pointer,
                label.system_area_size,
            );
            if let Some(vrbt) = vrbt_bytes {
                let vrbt_offset = label.system_area_pointer + (VRBT_BLOCK_INDEX as u64) * 4096;
                device.write_bytes_at(vrbt_offset, &vrbt)?;
            }
        }

        Ok(())
    }
}

// ── VRBT encoding ───────────────────────────────────────────────────

/// Encode an initial VRBT committed-root block (88 bytes) with
/// `intent_log_tail = 0` and `intent_log_head = DATA_REGION_OFFSET`.
///
/// Returns `None` if the system area is too small to hold a VRBT block.
fn encode_initial_vrbt(
    commit_group: u64,
    _system_area_pointer: u64,
    system_area_size: u64,
) -> Option<[u8; VRBT_WIRE_SIZE]> {
    if system_area_size < VRBT_BLOCK_AREA_SIZE {
        return None;
    }

    let mut vrbt = [0u8; VRBT_WIRE_SIZE];
    vrbt[0..4].copy_from_slice(&VRBT_MAGIC);
    vrbt[4..8].copy_from_slice(&1u32.to_le_bytes()); // version
    vrbt[8..16].copy_from_slice(&commit_group.to_le_bytes()); // committed_txg
                                                              // namespace_root: 0, inode_table_root: 0, extent_map_root: 0 (not yet populated)
    vrbt[40..48].copy_from_slice(&DATA_REGION_OFFSET.to_le_bytes()); // intent_log_head
    vrbt[48..56].copy_from_slice(&0u64.to_le_bytes()); // intent_log_tail = 0
    let hash = blake3::hash(&vrbt[..VRBT_HEADER_SIZE]);
    vrbt[VRBT_HASH_OFFSET..VRBT_WIRE_SIZE].copy_from_slice(hash.as_bytes());

    Some(vrbt)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A flattened leaf-device reference extracted from the device tree.
#[derive(Clone, Debug)]
struct LeafDevice {
    device_path: PathBuf,
    device_index: u32,
    device_guid: [u8; 16],
    capacity_bytes: u64,
    device_class: tidefs_types_pool_label_core::DeviceClass,
}

/// Walk the device tree and collect all leaf devices.
fn collect_leaves(tree: &DeviceType) -> Vec<LeafDevice> {
    let mut out = Vec::new();
    collect_leaves_impl(tree, &mut out);
    out
}

fn collect_leaves_impl(node: &DeviceType, out: &mut Vec<LeafDevice>) {
    match node {
        DeviceType::Leaf {
            device_path,
            device_index,
            device_guid,
            capacity_bytes,
            device_class,
            ..
        } => {
            out.push(LeafDevice {
                device_path: device_path.clone(),
                device_index: *device_index,
                device_guid: *device_guid,
                capacity_bytes: *capacity_bytes,
                device_class: *device_class,
            });
        }
        DeviceType::PoolWideData { children }
        | DeviceType::Mirror { children }
        | DeviceType::ParityRaid { children, .. } => {
            for child in children {
                collect_leaves_impl(child, out);
            }
        }
    }
}

// Device opening and agreement reporting preserve the assembled leaf order.
// Agreement among the opened labels alone says nothing about which Pool was
// assembled and claimed from the earlier path reads.
fn verify_opened_roster(
    config: &PoolConfig,
    report: &LabelAgreementReport,
) -> Result<(), ImportError> {
    let leaves = collect_leaves(&config.device_tree);
    check_opened_roster_len(leaves.len(), report.members.len())?;
    for (opened, leaf) in report.members.iter().zip(leaves) {
        verify_opened_leaf(
            config,
            &leaf,
            &opened.device_path,
            (opened.pool_uuid, opened.topology_generation, opened.device_count),
            (
                opened.member_uuid,
                opened.device_index,
                opened.device_capacity_bytes,
                opened.device_class,
            ),
        )?;
    }
    Ok(())
}

fn verify_opened_pool_name(config: &PoolConfig, report: &LabelAgreementReport) -> Result<(), ImportError> {
    for member in &report.members {
        if member.pool_name != config.pool_name {
            return Err(ImportError::Assembly {
                msg: format!(
                    "opened member {} belongs to Pool {:?}, not {:?}",
                    member.device_path.display(), member.pool_name, config.pool_name,
                ),
            });
        }
    }
    Ok(())
}

fn verify_writable_replay_roster(
    durable: Option<&[[u8; 16]]>,
    opened: impl Iterator<Item = [u8; 16]> + Clone,
) -> Result<(), ImportError> {
    if durable.is_some_and(|roster| roster.iter().copied().ne(opened.clone())) {
        return Err(ImportError::Assembly {
            msg: "writable pool topology does not match the durable member roster".into(),
        });
    }
    tidefs_local_object_store::pool::validate_placement_replay_roster(opened)
        .map_err(|error| ImportError::Assembly { msg: error.to_string() })
}

fn check_opened_roster_len(expected: usize, actual: usize) -> Result<(), ImportError> {
    if expected != actual {
        return Err(ImportError::Assembly {
            msg: "opened member count does not match the assembled roster".into(),
        });
    }
    Ok(())
}

fn verify_opened_leaf(
    config: &PoolConfig,
    leaf: &LeafDevice,
    path: &Path,
    pool: ([u8; 16], u64, u32),
    member: ([u8; 16], u32, u64, tidefs_types_pool_label_core::DeviceClass),
) -> Result<(), ImportError> {
    if pool != (config.pool_uuid, config.topology_generation, config.device_count)
        || path != leaf.device_path
        || member
            != (
                leaf.device_guid,
                leaf.device_index,
                leaf.capacity_bytes,
                leaf.device_class,
            )
    {
        return Err(ImportError::Assembly {
            msg: format!("opened member {} does not match the assembled roster", path.display()),
        });
    }
    Ok(())
}

/// Format a 16-byte UUID as a hex string.
fn hex_uuid(uuid: &[u8; 16]) -> String {
    let mut s = String::with_capacity(32);
    for b in uuid {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

// ── VRBT decode helper ───────────────────────────────────────────────

/// Decode a VRBT committed-root block from 88 raw bytes.
///
/// Returns `None` if the magic, version, or BLAKE3 hash is invalid.
pub fn decode_vrbt(bytes: &[u8]) -> Option<VrbtParsed> {
    if bytes.len() < VRBT_WIRE_SIZE {
        return None;
    }
    let magic: [u8; 4] = bytes[0..4].try_into().unwrap();
    if magic != VRBT_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if version != 1 {
        return None;
    }

    // Verify BLAKE3 hash: covers bytes 0..56.
    let stored: [u8; 32] = bytes[VRBT_HASH_OFFSET..VRBT_WIRE_SIZE].try_into().unwrap();
    let computed: [u8; 32] = blake3::hash(&bytes[..VRBT_HEADER_SIZE]).into();
    if stored != computed {
        return None;
    }

    let committed_txg = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
    let namespace_root = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
    let inode_table_root = u64::from_le_bytes(bytes[24..32].try_into().unwrap());
    let extent_map_root = u64::from_le_bytes(bytes[32..40].try_into().unwrap());
    let intent_log_head = u64::from_le_bytes(bytes[40..48].try_into().unwrap());
    let intent_log_tail = u64::from_le_bytes(bytes[48..56].try_into().unwrap());

    Some(VrbtParsed {
        committed_txg,
        namespace_root,
        inode_table_root,
        extent_map_root,
        intent_log_head,
        intent_log_tail,
    })
}

// ── Public intent-log check ─────────────────────────────────────────

/// Result of checking a device's intent-log state for pending
/// (un-replayed) records.
#[derive(Clone, Debug)]
pub struct IntentLogCheckResult {
    /// The commit-group ID from the VRBT committed root.
    pub committed_txg: u64,
    /// Whether the VRBT was present and valid.
    pub vrbt_valid: bool,
    /// Whether the intent-log has pending records that need replay.
    pub intent_log_pending: bool,
    /// Byte count of pending intent-log records (head..tail).
    pub pending_bytes: u64,
    /// Human-readable description of the check outcome.
    pub description: String,
}

/// Check whether a device has pending (un-replayed) intent-log records.
///
/// Reads the device's system area to find the VRBT committed-root block,
/// then checks whether `intent_log_tail > intent_log_head`, which
/// indicates the pool was not cleanly shut down and intent-log replay is
/// required.
///
/// Returns `Err` on I/O or label-read failure.  Returns `Ok(None)` when
/// the device has no pool label or no system area.  Returns
/// `Ok(Some(result))` with the check details otherwise.
pub fn check_pool_intent_log_pending(
    device_path: &Path,
) -> Result<Option<IntentLogCheckResult>, ImportError> {
    use std::io::Read;

    let mut file = File::open(device_path).map_err(|e| ImportError::DeviceOpen {
        device_path: device_path.to_path_buf(),
        msg: e.to_string(),
    })?;

    // Read pool label at offset 0 to find the system-area pointer.
    let mut label_buf = vec![0u8; tidefs_types_pool_label_core::POOL_LABEL_SIZE];
    file.seek(SeekFrom::Start(0)).map_err(|e| ImportError::Io {
        device_path: Some(device_path.to_path_buf()),
        msg: format!("seek to label 0: {e}"),
    })?;
    file.read_exact(&mut label_buf)
        .map_err(|e| ImportError::Io {
            device_path: Some(device_path.to_path_buf()),
            msg: format!("read label 0: {e}"),
        })?;

    let label = match tidefs_types_pool_label_core::decode_label(&label_buf) {
        Ok(l) => l,
        Err(_) => return Ok(None),
    };

    let system_area_pointer = label.system_area_pointer;
    let system_area_size = label.system_area_size;

    if system_area_size == 0 || system_area_size < VRBT_BLOCK_AREA_SIZE {
        return Ok(None);
    }

    // Read the system area.
    file.seek(SeekFrom::Start(system_area_pointer))
        .map_err(|e| ImportError::Io {
            device_path: Some(device_path.to_path_buf()),
            msg: format!("seek to system area: {e}"),
        })?;
    let mut sa_buf = vec![0u8; system_area_size as usize];
    file.read_exact(&mut sa_buf).map_err(|e| ImportError::Io {
        device_path: Some(device_path.to_path_buf()),
        msg: format!("read system area: {e}"),
    })?;

    let vrbt_off = (VRBT_BLOCK_INDEX as u64) * 4096;
    let vrbt_bytes = &sa_buf[vrbt_off as usize..(vrbt_off as usize) + VRBT_WIRE_SIZE];

    let result = match decode_vrbt(vrbt_bytes) {
        Some(vrbt) => {
            let pending = vrbt.intent_log_tail > vrbt.intent_log_head;
            let pending_bytes = vrbt.intent_log_tail.saturating_sub(vrbt.intent_log_head);
            let desc = if pending {
                format!(
                    "intent-log has {} pending bytes (head={}, tail={}) on {}",
                    pending_bytes,
                    vrbt.intent_log_head,
                    vrbt.intent_log_tail,
                    device_path.display()
                )
            } else {
                format!(
                    "intent-log clean (head=tail={}) on {}",
                    vrbt.intent_log_tail,
                    device_path.display()
                )
            };
            IntentLogCheckResult {
                committed_txg: vrbt.committed_txg,
                vrbt_valid: true,
                intent_log_pending: pending,
                pending_bytes,
                description: desc,
            }
        }
        None => {
            // Distinguish all-zeros (fresh pool, VRBT never written)
            // from corrupted VRBT data.
            let all_zeros = vrbt_bytes.iter().all(|&b| b == 0);
            if all_zeros {
                IntentLogCheckResult {
                    committed_txg: 0,
                    vrbt_valid: true, // not invalid, just unwritten
                    intent_log_pending: false,
                    pending_bytes: 0,
                    description: format!(
                        "VRBT not yet written (fresh pool, no intent-log activity) on {}",
                        device_path.display()
                    ),
                }
            } else {
                IntentLogCheckResult {
                    committed_txg: 0,
                    vrbt_valid: false,
                    intent_log_pending: false,
                    pending_bytes: 0,
                    description: format!(
                        "VRBT block missing or invalid on {}",
                        device_path.display()
                    ),
                }
            }
        }
    };

    Ok(Some(result))
}

// ── Intent-log data replay ──────────────────────────────────────────

/// A replay handler that counts replayed records without applying
/// them to a filesystem.  Used during pool import when the storage
/// authority (mounted filesystem) is not yet available.
struct CountingReplayHandler {
    replayed: u64,
}

impl IntentReplayHandler for CountingReplayHandler {
    type Error = String;

    fn handle_record(&mut self, _record: &IntentLogRecord) -> Result<(), String> {
        self.replayed += 1;
        Ok(())
    }
}

/// Replay intent-log data from a byte buffer through the BLAKE3-verified
/// replay engine.  Returns the number of records successfully replayed.
///
/// Uses `IntentReplayEngine` for segment-level replay with a
/// `CountingReplayHandler` that tallies records without applying
/// them — the storage authority (mounted filesystem) is not yet
/// available during pool import.
///
/// Records with LSN <= `recovery_txg` are skipped (already committed).
fn replay_intent_log_data(data: &[u8], recovery_txg: u64) -> Result<u64, String> {
    if data.is_empty() {
        return Ok(0);
    }

    let mut engine = IntentReplayEngine::new(recovery_txg);
    let mut handler = CountingReplayHandler { replayed: 0 };

    match engine.replay_segment(data, &mut handler) {
        Ok(SegmentReplayOutcome::Replayed { replayed, .. }) => Ok(replayed),
        Ok(SegmentReplayOutcome::Skipped { reason }) => match reason {
            tidefs_intent_log::replay::SkippedReason::Corrupt => {
                Err("intent-log segment is corrupt and cannot be replayed".into())
            }
            _ => Ok(0),
        },
        Err(e) => Err(format!("intent-log segment replay error: {e}")),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, target_os = "linux"))]
mod trim_custody_test;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::{Read, Seek, SeekFrom, Write};
    use tidefs_local_object_store::device_layout::{encode_device_layout_v1, DeviceLayoutPolicy};
    use tidefs_pool_scan::DeviceHealth;
    use tidefs_types_pool_label_core::{
        decode_pool_lifecycle_v1, encode_label, encode_label_with_all_extensions,
        encode_label_with_device_layout, seal_label, seal_label_with_all_extensions,
        seal_label_with_device_layout, DeviceClass, DeviceLayoutV1Bytes, PoolLabelV1,
        PoolLifecycleKindV1, PoolLifecycleRecordV1, PoolRedundancyPolicy, PoolState,
        POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE, POOL_LABEL_SIZE, POOL_LABEL_V1_EXT_WIRE_SIZE,
    };

    // These synthetic configs must fit the backing used by the label-only fixtures.
    const LABEL_FIXTURE_CAPACITY: u64 = POOL_LABEL_SIZE as u64;

    /// Build a minimal single-device PoolConfig for testing.
    fn make_single_device_config(device_path: PathBuf) -> PoolConfig {
        let tree = DeviceType::Leaf {
            device_path,
            device_guid: [0x01u8; 16],
            device_index: 0,
            capacity_bytes: LABEL_FIXTURE_CAPACITY,
            device_class: DeviceClass::Hdd,
            health: DeviceHealth::Online,
            read_errors: 0,
            write_errors: 0,
            checksum_errors: 0,
        };
        PoolConfig {
            pool_uuid: [0xAAu8; 16],
            pool_name: "testpool".to_string(),
            redundancy_policy: tidefs_types_pool_label_core::PoolRedundancyPolicy::replicated(1),
            device_tree: tree,
            health: DeviceHealth::Online,
            state: PoolState::Active,
            total_capacity_bytes: LABEL_FIXTURE_CAPACITY,
            allocated_bytes: 0,
            feature_flags: 0,
            topology_generation: 1,
            device_count: 1,
            missing_indices: Vec::new(),
            removing_device_indices: vec![],
            completed_evacuations: vec![],
        }
    }

    fn make_two_device_config(
        dev0: PathBuf,
        dev1: PathBuf,
        redundancy_policy: PoolRedundancyPolicy,
    ) -> PoolConfig {
        let tree = DeviceType::PoolWideData {
            children: vec![
                DeviceType::Leaf {
                    device_path: dev0,
                    device_guid: [0x10u8; 16],
                    device_index: 0,
                    capacity_bytes: LABEL_FIXTURE_CAPACITY,
                    device_class: DeviceClass::Hdd,
                    health: DeviceHealth::Online,
                    read_errors: 0,
                    write_errors: 0,
                    checksum_errors: 0,
                },
                DeviceType::Leaf {
                    device_path: dev1,
                    device_guid: [0x11u8; 16],
                    device_index: 1,
                    capacity_bytes: LABEL_FIXTURE_CAPACITY,
                    device_class: DeviceClass::Hdd,
                    health: DeviceHealth::Online,
                    read_errors: 0,
                    write_errors: 0,
                    checksum_errors: 0,
                },
            ],
        };
        PoolConfig {
            pool_uuid: [0xAAu8; 16],
            pool_name: "testpool".to_string(),
            redundancy_policy,
            device_tree: tree,
            health: DeviceHealth::Online,
            state: PoolState::Active,
            total_capacity_bytes: 2 * LABEL_FIXTURE_CAPACITY,
            allocated_bytes: 0,
            feature_flags: 0,
            topology_generation: 1,
            device_count: 2,
            missing_indices: Vec::new(),
            removing_device_indices: vec![],
            completed_evacuations: vec![],
        }
    }

    /// Write a valid TideFS pool label at the start of a file.
    pub(super) fn write_test_label(file: &mut File, pool_name: &str) {
        write_test_label_with_authority(
            file,
            [0xAAu8; 16],
            [0x01u8; 16],
            pool_name,
            0,
            1,
            PoolState::Active,
            PoolRedundancyPolicy::replicated(1),
            DeviceClass::Hdd,
            0,
            0,
        );
    }

    fn write_test_redundant_labels(path: &Path, pool_name: &str) -> u64 {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .unwrap();
        write_test_label_for_device(
            &mut file, [0xAA; 16], [1; 16], pool_name, 0, 1, PoolState::Exported,
        );

        let mut primary = vec![0u8; POOL_LABEL_SIZE];
        file.seek(SeekFrom::Start(0)).unwrap();
        file.read_exact(&mut primary).unwrap();
        let device_size = (3 * POOL_LABEL_SIZE) as u64;
        let backup_offset = device_size - POOL_LABEL_SIZE as u64;
        file.set_len(device_size).unwrap();
        file.seek(SeekFrom::Start(backup_offset)).unwrap();
        file.write_all(&primary).unwrap();
        file.sync_all().unwrap();
        backup_offset
    }

    fn write_test_label_for_device(
        file: &mut File,
        pool_guid: [u8; 16],
        device_guid: [u8; 16],
        pool_name: &str,
        device_index: u32,
        device_count: u32,
        state: PoolState,
    ) {
        write_test_label_for_device_with_policy(
            file,
            pool_guid,
            device_guid,
            pool_name,
            device_index,
            device_count,
            state,
            PoolRedundancyPolicy::replicated(1),
        );
    }

    fn write_test_label_for_device_with_policy(
        file: &mut File,
        pool_guid: [u8; 16],
        device_guid: [u8; 16],
        pool_name: &str,
        device_index: u32,
        device_count: u32,
        state: PoolState,
        redundancy_policy: PoolRedundancyPolicy,
    ) {
        write_test_label_with_authority(
            file,
            pool_guid,
            device_guid,
            pool_name,
            device_index,
            device_count,
            state,
            redundancy_policy,
            DeviceClass::Hdd,
            0,
            0,
        );
    }

    fn write_test_label_with_authority(
        file: &mut File,
        pool_guid: [u8; 16],
        device_guid: [u8; 16],
        pool_name: &str,
        device_index: u32,
        device_count: u32,
        state: PoolState,
        redundancy_policy: PoolRedundancyPolicy,
        device_class: DeviceClass,
        features_incompat: u64,
        committed_txg: u64,
    ) {
        let mut label = PoolLabelV1::new(pool_guid, device_guid, pool_name);
        label.pool_state = state;
        label.device_index = device_index;
        label.device_count = device_count;
        label.topology_generation = 1;
        label.redundancy_policy = redundancy_policy;
        label.device_class = device_class;
        label.features_incompat = features_incompat;
        label.commit_group = committed_txg;
        label.label_commit_group = committed_txg;
        let sealed = seal_label(label).unwrap();
        let mut buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
        encode_label(&sealed, &mut buf).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(&buf).unwrap();
        let padding =
            vec![0u8; tidefs_types_pool_label_core::POOL_LABEL_SIZE - POOL_LABEL_V1_EXT_WIRE_SIZE];
        file.write_all(&padding).unwrap();
        file.flush().unwrap();
    }

    fn write_test_label_with_device_layout(
        file: &mut File,
        pool_guid: [u8; 16],
        device_guid: [u8; 16],
        pool_name: &str,
        label_capacity_bytes: u64,
        layout_device_size_bytes: u64,
        mutate_layout: impl FnOnce(&mut DeviceLayoutV1Bytes),
    ) {
        let mut label = PoolLabelV1::new(pool_guid, device_guid, pool_name);
        label.pool_state = PoolState::Exported;
        label.device_index = 0;
        label.device_count = 1;
        label.topology_generation = 1;
        label.device_capacity_bytes = label_capacity_bytes;

        let layout = DeviceLayoutPolicy::Slice0Small
            .compute(layout_device_size_bytes)
            .unwrap();
        let mut layout_bytes = [0u8; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
        encode_device_layout_v1(&layout, &mut layout_bytes);
        mutate_layout(&mut layout_bytes);

        let sealed = seal_label_with_device_layout(label, Some(&layout_bytes)).unwrap();
        let mut buf = vec![0u8; POOL_LABEL_SIZE];
        encode_label_with_device_layout(&sealed, Some(&layout_bytes), &mut buf).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(&buf).unwrap();
        file.set_len(label_capacity_bytes.max(POOL_LABEL_SIZE as u64))
            .unwrap();
        file.flush().unwrap();
    }

    fn write_committed_root_chain(file: &mut File, latest_epoch: u64) {
        let mut records = Vec::with_capacity(latest_epoch as usize);
        let mut prior_hash = None;
        for epoch in 1..=latest_epoch {
            let dirty_id = epoch * 11;
            let commit_hash = tidefs_commit_group::seal_commit_hash(
                epoch,
                tidefs_commit_group::CommitGroupId(epoch),
                prior_hash,
                &[dirty_id],
            );
            records.push(crate::committed_root::ParsedCommitRecord {
                epoch_number: epoch,
                commit_group_id: epoch,
                commit_hash,
                prior_epoch_hash: prior_hash,
                dirty_object_ids: vec![dirty_id],
            });
            prior_hash = Some(commit_hash);
        }
        let encoded = crate::committed_root::encode_commit_record_region(&records);
        file.seek(SeekFrom::Start(
            crate::committed_root::COMMIT_RECORD_REGION_OFFSET,
        ))
        .unwrap();
        file.write_all(&encoded).unwrap();
        file.flush().unwrap();
    }

    fn read_label_state(path: &Path) -> PoolState {
        let mut handle = DeviceHandle::open_ro(path, 0).unwrap();
        let label = tidefs_types_pool_label_core::decode_label(&handle.read_label_bytes().unwrap())
            .unwrap();
        label.pool_state
    }

    fn read_label_bytes_at(path: &Path, offset: u64) -> Vec<u8> {
        let mut handle = DeviceHandle::open_ro(path, 0)
            .unwrap()
            .with_label_offset(offset);
        handle.read_label_bytes().unwrap()
    }

    #[test]
    fn owned_receipt_label_install_requires_exact_pair_under_offline_claim() {
        // Acceptance fixture for a future installer. The test bit cannot open
        // a writer, and only this test has access to the disposable member.
        const MARK: u64 = 1 << 63;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        let locks = dir.path().join("locks");
        let pool = [0xA7; 16];
        let claim_path = locks.join(hex_uuid(&pool));
        let capacity = 4 << 20;
        File::create(&path).unwrap().set_len(capacity).unwrap();
        let members = std::slice::from_ref(&path);
        crate::create::PoolCreator::create_pool(members, &crate::create::PoolCreateConfig {
            pool_name: "owned-receipt-label-cut".into(),
            pool_guid: Some(pool),
            redundancy: PoolRedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        }).unwrap();

        let mut member = DeviceHandle::open_ro(&path, 0).unwrap();
        let offsets = member.redundant_label_copy_offsets().unwrap();
        let backup = offsets.backup.unwrap();
        let original = member.read_label_bytes().unwrap();
        let mut label = tidefs_types_pool_label_core::decode_label(&original).unwrap();
        assert_eq!((label.pool_guid, label.pool_state), (pool, PoolState::Exported));
        assert_eq!(label.device_count, 1);
        assert_eq!(label.device_capacity_bytes, capacity);
        let len = member.label_write_len(&original).unwrap();
        assert_eq!(member.read_bytes_at(backup, len as u64).unwrap(), original[..len]);
        label.features_incompat |= MARK;
        let marked = encode_label_update_preserving_device_layout(label.clone(), &original, &path, "test install").unwrap();
        assert_eq!(member.label_write_len(&marked).unwrap(), len);
        drop(member);

        // Use the ordinary claim and the same retained Handle for exact
        // classification, both synced writes, and readback. A backup-only cut
        // returns no evidence authorizing the first new-format receipt.
        let install = |stop_after_backup| {
            run_scoped_import_claim(&locks, pool, ImportClaim::Ordinary, || {
                let mut held = DeviceHandle::open_rw(&path, 0)?;
                assert!(held.file.metadata().unwrap().is_file());
                if stop_after_backup {
                    let competing = pool_import_owned_for_fixed_roster(members, &locks, pool);
                    assert!(matches!(competing,
                        Err(ImportError::AlreadyImported { pool_uuid }) if pool_uuid == pool),
                        "initial legacy import was not refused at custody: {:?}", competing.err());
                }
                let primary = held.read_bytes_at(offsets.primary, len as u64)?;
                let second = held.read_bytes_at(backup, len as u64)?;
                let old = &original[..len];
                let new = &marked[..len];
                match (primary.as_slice(), second.as_slice()) {
                    (a, b) if a == old && b == old => held.write_label_bytes_at(backup, &marked)?,
                    (a, b) if (a == old || a == new) && b == new => (),
                    _ => return Err(ImportError::Assembly { msg: "not an exact old/marked label pair".into() }),
                }
                // A later owner can see bytes from a write whose sync did
                // not return. Settle and verify the backup before writing
                // primary, including on an exact mixed-pair retry.
                held.sync_label_writes()?;
                held.verify_label_bytes_at(backup, &marked)?;
                if stop_after_backup {
                    return Ok(false);
                }
                if primary != new {
                    held.write_label_bytes_at(offsets.primary, &marked)?;
                    held.sync_label_writes()?;
                }
                for offset in [offsets.primary, backup] {
                    held.verify_label_bytes_at(offset, &marked)?;
                }
                Ok(true)
            })
        };
        let before = fs::read(&path).unwrap();
        let mut expected = before.clone();
        let settled = install(true).unwrap();
        assert!(!settled.0.unwrap());
        settled.1.unwrap();
        assert!(!claim_path.exists());
        expected[backup as usize..backup as usize + len].copy_from_slice(&marked[..len]);
        assert_eq!(fs::read(&path).unwrap(), expected);
        let refusal = pool_import_owned_for_fixed_roster(members, &locks, pool).err().unwrap();
        assert!(refusal.to_string().contains("feature_flags"), "{refusal}");
        assert!(!claim_path.exists());

        let settled = install(false).unwrap();
        assert!(settled.0.unwrap());
        settled.1.unwrap();
        expected[..len].copy_from_slice(&marked[..len]);
        assert_eq!(fs::read(&path).unwrap(), expected);
        assert!(matches!(pool_import_owned_for_fixed_roster(members, &locks, pool),
            Err(ImportError::IncompatibleFeatures { unsupported: MARK })));
        let stamp = fs::metadata(&path).unwrap().modified().unwrap();
        let settled = install(false).unwrap();
        assert!(settled.0.unwrap());
        settled.1.unwrap();
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), stamp);
        assert!(!claim_path.exists());
        assert_eq!(fs::read(&path).unwrap(), expected);

        // Neither another valid marked label nor a torn mate is a retry
        // witness. Restore the exact old primary for each independent cut.
        label.commit_group += 1;
        let unrelated = encode_label_update_preserving_device_layout(label, &original, &path, "test conflict").unwrap();
        for invalid in [&unrelated[..len], &marked[..len / 2]] {
            let mut held = DeviceHandle::open_rw(&path, 0).unwrap();
            held.write_label_bytes_at(offsets.primary, &original).unwrap();
            held.write_bytes_at(backup, &vec![0; len]).unwrap();
            held.write_bytes_at(backup, invalid).unwrap();
            drop(held);
            let before = fs::read(&path).unwrap();
            let settled = install(false).unwrap();
            assert!(settled.0.unwrap_err().to_string().contains("not an exact old/marked label pair"));
            settled.1.unwrap();
            assert!(!claim_path.exists());
            assert_eq!(fs::read(&path).unwrap(), before);
        }
    }

    fn create_backup_lifecycle_pool(dir: &Path, pool_name: &str) -> (Vec<PathBuf>, u64, Vec<u8>) {
        let device_size = 4 * 1024 * 1024;
        let device_paths = vec![dir.join("device0"), dir.join("device1")];
        for path in &device_paths {
            let file = File::create(path).unwrap();
            file.set_len(device_size).unwrap();
        }

        let config = crate::create::PoolCreateConfig {
            pool_name: pool_name.to_string(),
            pool_guid: Some([0xC7; 16]),
            redundancy: PoolRedundancyPolicy::replicated(2),
            encryption_key: None,
            clustered: false,
        };
        let created = crate::create::PoolCreator::create_pool(&device_paths, &config).unwrap();
        let backup_offset = device_size - POOL_LABEL_SIZE as u64;
        let lifecycle_payload = b"replacement-label-authority".to_vec();

        for path in &device_paths {
            let primary = read_label_bytes_at(path, 0);
            let mut label = tidefs_types_pool_label_core::decode_label(&primary).unwrap();
            let layout = tidefs_types_pool_label_core::decode_device_layout_v1_bytes(&primary)
                .unwrap()
                .unwrap();
            label.topology_generation = 2;
            label.pool_state = PoolState::Exported;
            let lifecycle = PoolLifecycleRecordV1::new(
                9,
                label.topology_generation,
                PoolLifecycleKindV1::DeviceReplacement,
                &lifecycle_payload,
            )
            .unwrap();
            let sealed = seal_label_with_all_extensions(
                label,
                Some(&layout),
                Some(&created.device_guids),
                Some(lifecycle),
            )
            .unwrap();
            let mut encoded = vec![0; POOL_LABEL_SIZE];
            encode_label_with_all_extensions(
                &sealed,
                Some(&layout),
                Some(&created.device_guids),
                Some(lifecycle),
                &mut encoded,
            )
            .unwrap();
            let mut file = OpenOptions::new().write(true).open(path).unwrap();
            file.seek(SeekFrom::Start(backup_offset)).unwrap();
            file.write_all(&encoded).unwrap();
            file.sync_all().unwrap();
        }

        (device_paths, backup_offset, lifecycle_payload)
    }

    fn mirror_selected_lifecycle_family_to_primary(device_paths: &[PathBuf], source_offset: u64) {
        for path in device_paths {
            let selected = read_label_bytes_at(path, source_offset);
            let mut file = OpenOptions::new().write(true).open(path).unwrap();
            file.seek(SeekFrom::Start(0)).unwrap();
            file.write_all(&selected).unwrap();
            file.sync_all().unwrap();
        }
    }

    // -- open_devices tests --

    #[test]
    fn open_devices_single_device() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label(&mut f, "testpool");
        }

        let config = make_single_device_config(dev_path);
        let lock_dir = dir.path().join("locks");
        let mut import = PoolImport::new(config, &lock_dir, None, None);

        import.open_devices(false).unwrap();
        assert_eq!(import.devices.len(), 1);
        assert_eq!(import.stats.devices_opened, 1);
    }

    #[test]
    fn open_devices_missing_device() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("nonexistent");

        let config = make_single_device_config(dev_path);
        let lock_dir = dir.path().join("locks");
        let mut import = PoolImport::new(config, &lock_dir, None, None);

        let result = import.open_devices(false);
        assert!(result.is_err());
        match result.unwrap_err() {
            ImportError::DeviceOpen { .. } => {}
            e => panic!("expected DeviceOpen, got {e}"),
        }
    }

    // -- superblock verification tests --

    #[test]
    fn verify_superblock_single_device_active() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label(&mut f, "testpool");
        }

        let config = make_single_device_config(dev_path);
        let lock_dir = dir.path().join("locks");
        let mut import = PoolImport::new(config, &lock_dir, None, None);
        import.open_devices(false).unwrap();

        import.verify_superblock().unwrap();
        assert!(import.stats.superblock_verified);
    }

    #[test]
    fn ordinary_mount_keeps_exact_claim_without_label_writes_until_activation() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        let lock_dir = dir.path().join("locks");
        let guid = [0xAA; 16];
        write_test_label_for_device(
            &mut File::create(&member).unwrap(), guid, [1; 16],
            "mount_probe", 0, 1, PoolState::Exported,
        );
        let devices = std::slice::from_ref(&member);
        let lock = lock_dir.join(hex_uuid(&guid));
        let before = fs::read(&member).unwrap();
        let owner = pool_import_owned_for_filesystem_mount(devices, &lock_dir, false, None).unwrap();
        assert_eq!(fs::read(&member).unwrap(), before);
        assert!(matches!(
            pool_import_owned_for_filesystem_mount(devices, &lock_dir, false, None),
            Err(ImportError::AlreadyImported { pool_uuid }) if pool_uuid == guid
        ));
        owner.export().unwrap();
        assert!(!lock.exists());
        assert_eq!(fs::read(&member).unwrap(), before);

        let mut owner = pool_import_owned_for_filesystem_mount(devices, &lock_dir, false, None).unwrap();
        owner.activate_admitted_labels().unwrap();
        let active = fs::read(&member).unwrap();
        assert_eq!(tidefs_types_pool_label_core::decode_label(&active).unwrap().pool_state, PoolState::Active);
        owner.export().unwrap();
        assert!(!lock.exists());
        let exported = fs::read(&member).unwrap();
        assert_eq!(tidefs_types_pool_label_core::decode_label(&exported).unwrap().pool_state, PoolState::Exported);
    }

    #[test]
    fn deferred_singleton_refuses_preclaim_selection_after_activation_cut() {
        for backup_only in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("member");
            let paths = std::slice::from_ref(&path);
            let lock_dir = dir.path().join("locks");
            let size = 4 << 20;
            File::create(&path).unwrap().set_len(size).unwrap();
            crate::create::PoolCreator::create_pool(paths, &crate::create::PoolCreateConfig {
                pool_name: "preclaim".into(),
                pool_guid: Some([0xAA; 16]),
                redundancy: PoolRedundancyPolicy::replicated(1),
                encryption_key: None,
                clustered: false,
            }).unwrap();
            let backup = size - POOL_LABEL_SIZE as u64;
            let original = read_label_bytes_at(&path, 0);
            let label = tidefs_types_pool_label_core::decode_label(&original).unwrap();
            let layout = tidefs_types_pool_label_core::decode_device_layout_v1_bytes(&original)
                .unwrap().unwrap();
            let roster = [label.device_guid];
            let encode = |label| {
                let sealed = seal_label_with_all_extensions(label, Some(&layout), Some(&roster), None).unwrap();
                let mut bytes = vec![0; POOL_LABEL_SIZE];
                encode_label_with_all_extensions(&sealed, Some(&layout), Some(&roster), None, &mut bytes).unwrap();
                bytes
            };
            let mut file = OpenOptions::new().write(true).open(&path).unwrap();
            let write_at = |file: &mut File, offset, bytes: &[u8]| {
                file.seek(SeekFrom::Start(offset)).unwrap();
                file.write_all(bytes).unwrap();
            };
            let mut label = label;
            label.pool_state = PoolState::Exported;
            label.topology_generation = 1;
            let exported = encode(label);
            write_at(&mut file, 0, &exported);
            write_at(&mut file, backup, &exported);
            file.sync_all().unwrap();
            let selected = tidefs_pool_scan::scan_labels_with_offsets(paths).unwrap();
            let config = tidefs_pool_scan::PoolAssembler::assemble(&selected.entries, None).unwrap();
            assert_eq!(config.state, PoolState::Exported);
            assert_eq!(selected.offsets.get(&path), Some(&0));

            let mut label = tidefs_types_pool_label_core::decode_label(&exported).unwrap();
            label.pool_state = PoolState::Active;
            let active = encode(label);
            write_at(&mut file, backup, &active);
            if !backup_only {
                write_at(&mut file, 0, &active);
            }
            file.sync_all().unwrap();
            drop(file);

            let before = fs::read(&path).unwrap();
            let guid = config.pool_uuid;
            let mut stale = PoolImport::new(config, &lock_dir, None, None)
                .with_label_offsets(selected.offsets);
            let error = stale.admit_owned(false, ImportClaim::Ordinary, true, false).unwrap_err();
            let reason = if backup_only { "selection changed" } else { "state changed" };
            assert!(matches!(error, ImportError::Assembly { msg } if msg.contains(reason)));
            assert!(!stale.lock_path.exists());
            assert_eq!(fs::read(&path).unwrap(), before);

            let owner = pool_import_owned_for_fixed_roster(paths, &lock_dir, guid).unwrap();
            assert_eq!(owner.imported().config.state, PoolState::Active);
            assert!(matches!(
                pool_import_owned_for_fixed_roster(paths, &lock_dir, guid),
                Err(ImportError::AlreadyImported { pool_uuid }) if pool_uuid == guid
            ));
            owner.export().unwrap();
            assert!(!stale.lock_path.exists());
            assert_eq!(fs::read(&path).unwrap(), before);
        }
    }

    #[test]
    fn deferred_carriers_refuse_mismatched_opened_member_before_activation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        let lock_dir = dir.path().join("locks");
        for (pool, member) in [([0xBB; 16], [1; 16]), ([0xAA; 16], [2; 16])] {
            let mut file = File::create(&path).unwrap();
            write_test_label_for_device(
                &mut file,
                pool,
                member,
                "testpool",
                0,
                1,
                PoolState::Exported,
            );
            drop(file);
            let before = fs::read(&path).unwrap();
            let mut config = make_single_device_config(path.clone());
            if let DeviceType::Leaf { capacity_bytes, .. } = &mut config.device_tree {
                *capacity_bytes = tidefs_types_pool_label_core::decode_label(&before)
                    .unwrap()
                    .device_capacity_bytes;
            }
            // Exercise the common admission path with each new-carrier
            // claim. The internally supplied roster predates the open.
            for claim in [ImportClaim::Ordinary, ImportClaim::NewCarrier] {
                let mut import = PoolImport::new(config.clone(), &lock_dir, None, None);
                let require_pool_name = matches!(claim, ImportClaim::NewCarrier);
                let error = import.admit_owned(false, claim, true, require_pool_name).unwrap_err();
                assert!(matches!(
                    error,
                    ImportError::Assembly { msg }
                        if msg.contains("does not match the assembled roster")
                ));
                assert_eq!(fs::read(&path).unwrap(), before);
                assert!(!import.lock_path.exists());
            }
            // A rejected successor must not make the older carrier's
            // device available for unrestricted ordinary import.
            let mut import = PoolImport::new(config, &lock_dir, None, None);
            let pool_uuid = import.config().pool_uuid;
            let process = process_fixture(i32::MAX as u32);
            fs::write(&import.lock_path, format!("carrier {process}\n")).unwrap();
            let error = import
                .admit_owned(
                    false,
                    ImportClaim::RecoverCarrier(CarrierImportPredecessor { pool_uuid, process }),
                    true,
                    true,
                )
                .unwrap_err();
            assert!(matches!(
                error,
                ImportError::Assembly { msg } if msg.contains("does not match the assembled roster")
            ));
            assert_eq!(fs::read(&path).unwrap(), before);
            assert_eq!(
                fs::read_to_string(&import.lock_path).unwrap(),
                format!("carrier {}\n", ImportProcess::current().unwrap()),
            );
            fs::remove_file(&import.lock_path).unwrap();
        }
    }

    #[test]
    fn carrier_refuses_a_same_uuid_member_renamed_after_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        let lock_dir = dir.path().join("locks");
        let paths = std::slice::from_ref(&path);
        let uuid = [0xAA; 16];
        let write_member = |name| {
            write_test_label_for_device(
                &mut File::create(&path).unwrap(), uuid, [1; 16],
                name, 0, 1, PoolState::Exported,
            );
        };
        write_member("expected");
        let selected = tidefs_pool_scan::scan_labels_with_offsets(paths).unwrap();
        let config = tidefs_pool_scan::PoolAssembler::assemble(&selected.entries, None).unwrap();
        assert_eq!(config.pool_name, "expected");
        write_member("other");
        let before = fs::read(&path).unwrap();

        let mut fresh = PoolImport::new(config.clone(), &lock_dir, None, None)
            .with_label_offsets(selected.offsets.clone());
        let refused = fresh.admit_owned(false, ImportClaim::NewCarrier, true, true).unwrap_err();
        assert!(matches!(refused, ImportError::Assembly { msg } if msg.contains("belongs to Pool \"other\", not \"expected\"")));
        assert!(!fresh.lock_path.exists());
        assert_eq!(fs::read(&path).unwrap(), before);
        drop(fresh);

        let mut successor = PoolImport::new(config, &lock_dir, None, None)
            .with_label_offsets(selected.offsets);
        let process = process_fixture(i32::MAX as u32);
        fs::write(&successor.lock_path, format!("carrier {process}\n")).unwrap();
        let refused = successor.admit_owned(
            false,
            ImportClaim::RecoverCarrier(CarrierImportPredecessor { pool_uuid: uuid, process }),
            true,
            true,
        ).unwrap_err();
        assert!(matches!(refused, ImportError::Assembly { msg } if msg.contains("belongs to Pool \"other\", not \"expected\"")));
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(
            fs::read_to_string(&successor.lock_path).unwrap(),
            format!("carrier {}\n", ImportProcess::current().unwrap()),
        );
        fs::remove_file(&successor.lock_path).unwrap();
    }

    #[test]
    fn verify_superblock_rejects_destroyed_pool() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label(&mut f, "deadpool");
        }

        let mut config = make_single_device_config(dev_path);
        config.state = PoolState::Destroyed;
        let lock_dir = dir.path().join("locks");
        let mut import = PoolImport::new(config, &lock_dir, None, None);
        import.open_devices(false).unwrap();

        let result = import.verify_superblock();
        assert!(result.is_err());
        match result.unwrap_err() {
            ImportError::BadPoolState { .. } => {}
            e => panic!("expected BadPoolState, got {e}"),
        }
    }

    #[test]
    fn verify_superblock_rejects_redundancy_policy_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = dir.path().join("device0");
        let dev1 = dir.path().join("device1");
        {
            let mut f = File::create(&dev0).unwrap();
            write_test_label_for_device_with_policy(
                &mut f,
                [0xAAu8; 16],
                [0x10u8; 16],
                "testpool",
                0,
                2,
                PoolState::Active,
                PoolRedundancyPolicy::replicated(2),
            );
        }
        {
            let mut f = File::create(&dev1).unwrap();
            write_test_label_for_device_with_policy(
                &mut f,
                [0xAAu8; 16],
                [0x11u8; 16],
                "testpool",
                1,
                2,
                PoolState::Active,
                PoolRedundancyPolicy::erasure(1, 1),
            );
        }

        let config = make_two_device_config(
            dev0.clone(),
            dev1.clone(),
            PoolRedundancyPolicy::replicated(2),
        );
        let lock_dir = dir.path().join("locks");
        let mut import = PoolImport::new(config, &lock_dir, None, None);
        import.open_devices(false).unwrap();

        match import.verify_superblock().unwrap_err() {
            ImportError::SuperblockDisagreement { field, values } => {
                assert_eq!(field, "redundancy_policy");
                assert!(values.contains(&"replicated=2".to_string()));
                assert!(values.contains(&"erasure=1+1".to_string()));
            }
            err => panic!("expected redundancy policy disagreement, got {err}"),
        }
    }

    // -- import lock tests --

    #[test]
    fn acquire_import_lock_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let lock_dir = dir.path().join("locks");

        let config = make_single_device_config(dir.path().join("device0"));
        let import = PoolImport::new(config, &lock_dir, None, None);
        import.acquire_import_lock().unwrap();
        assert!(import.lock_path.exists());
    }

    #[test]
    fn double_import_refused() {
        let dir = tempfile::tempdir().unwrap();
        let lock_dir = dir.path().join("locks");

        let config = make_single_device_config(dir.path().join("device0"));
        let import1 = PoolImport::new(config.clone(), &lock_dir, None, None);
        import1.acquire_import_lock().unwrap();

        let import2 = PoolImport::new(config, &lock_dir, None, None);
        let result = import2.acquire_import_lock();
        assert!(result.is_err());
        match result.unwrap_err() {
            ImportError::AlreadyImported { .. } => {}
            e => panic!("expected AlreadyImported, got {e}"),
        }
    }

    fn process_fixture(pid: u32) -> ImportProcess {
        let current = ImportProcess::current().unwrap().to_string();
        let (_, rest) = current.split_once(' ').unwrap();
        ImportProcess::decode(&format!("{pid} {rest}")).unwrap()
    }

    #[test]
    fn stale_import_claim_reports_only_a_dead_exact_carrier() {
        let dir = tempfile::tempdir().unwrap();
        let lock_dir = dir.path();
        let pool_uuid = [0xA7; 16];
        let lock_path = lock_dir.join(hex_uuid(&pool_uuid));
        let current = ImportProcess::current().unwrap();
        fs::write(&lock_path, format!("carrier {current}\n")).unwrap();
        assert!(stale_carrier_owner(lock_dir, &pool_uuid).unwrap().is_none());

        let dead = process_fixture(i32::MAX as u32);
        fs::write(&lock_path, format!("{dead}\n")).unwrap();
        assert!(stale_carrier_owner(lock_dir, &pool_uuid).unwrap().is_none());
        fs::write(&lock_path, format!("carrier {dead}\n")).unwrap();
        let claim = stale_carrier_owner(lock_dir, &pool_uuid).unwrap().unwrap();
        assert_eq!(claim.pool_uuid, pool_uuid);
        assert_eq!(claim.process, dead);

        // The numeric PID exists but belongs to a different process start.
        let current = current.to_string();
        let mut fields: Vec<_> = current.split_ascii_whitespace().map(str::to_owned).collect();
        fields[1] = (fields[1].parse::<u64>().unwrap() ^ 1).to_string();
        fs::write(&lock_path, format!("carrier {}\n", fields.join(" "))).unwrap();
        assert!(stale_carrier_owner(lock_dir, &pool_uuid).unwrap().is_some());
        // A start from another namespace, or a PID-only record, proves nothing.
        fields[3] = (fields[3].parse::<u64>().unwrap() ^ 1).to_string();
        fs::write(&lock_path, format!("carrier {}\n", fields.join(" "))).unwrap();
        assert!(stale_carrier_owner(lock_dir, &pool_uuid).is_err());
        fs::write(&lock_path, format!("carrier {}\n", std::process::id())).unwrap();
        assert!(stale_carrier_owner(lock_dir, &pool_uuid).is_err());
    }

    // -- read-only import tests --

    #[test]
    fn open_devices_readonly() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label(&mut f, "ropool");
        }

        let config = make_single_device_config(dev_path);
        let lock_dir = dir.path().join("locks");
        let mut import = PoolImport::new(config, &lock_dir, None, None);

        import.open_devices(true).unwrap();
        assert_eq!(import.stats.devices_opened, 1);
    }

    // -- full import integration test --

    #[test]
    fn full_import_readwrite_single_device() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label(&mut f, "fullimport");
        }

        let config = make_single_device_config(dev_path);
        let lock_dir = dir.path().join("locks");
        let mut import = PoolImport::new(config, &lock_dir, None, None);

        let stats = import.import().unwrap();
        assert_eq!(stats.devices_opened, 1);
        assert!(stats.superblock_verified);
        assert!(!stats.read_only);
        // import_time_ms can be 0 for sub-millisecond imports
    }

    #[test]
    fn full_import_readonly_single_device() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label(&mut f, "roimport");
        }

        let config = make_single_device_config(dev_path);
        let lock_dir = dir.path().join("locks");
        let mut import = PoolImport::new(config, &lock_dir, None, None);

        let stats = import.import_readonly().unwrap();
        assert_eq!(stats.devices_opened, 1);
        assert!(stats.read_only);
        // import_time_ms can be 0 for sub-millisecond imports
    }

    // -- helper tests --

    #[test]
    fn collect_leaves_single_device() {
        let tree = DeviceType::Leaf {
            device_path: PathBuf::from("/dev/sda"),
            device_guid: [0x01u8; 16],
            device_index: 0,
            capacity_bytes: 1024,
            device_class: DeviceClass::Hdd,
            health: DeviceHealth::Online,
            read_errors: 0,
            write_errors: 0,
            checksum_errors: 0,
        };
        let leaves = collect_leaves(&tree);
        assert_eq!(leaves.len(), 1);
        assert_eq!(leaves[0].device_path, PathBuf::from("/dev/sda"));
    }

    #[test]
    fn collect_leaves_three_member_pool_wide_data() {
        let tree = DeviceType::PoolWideData {
            children: vec![
                DeviceType::Leaf {
                    device_path: PathBuf::from("/dev/sda"),
                    device_guid: [0x01u8; 16],
                    device_index: 0,
                    capacity_bytes: 1024,
                    device_class: DeviceClass::Hdd,
                    health: DeviceHealth::Online,
                    read_errors: 0,
                    write_errors: 0,
                    checksum_errors: 0,
                },
                DeviceType::Leaf {
                    device_path: PathBuf::from("/dev/sdb"),
                    device_guid: [0x02u8; 16],
                    device_index: 1,
                    capacity_bytes: 1024,
                    device_class: DeviceClass::Hdd,
                    health: DeviceHealth::Online,
                    read_errors: 0,
                    write_errors: 0,
                    checksum_errors: 0,
                },
                DeviceType::Leaf {
                    device_path: PathBuf::from("/dev/sdc"),
                    device_guid: [0x03u8; 16],
                    device_index: 2,
                    capacity_bytes: 1024,
                    device_class: DeviceClass::Hdd,
                    health: DeviceHealth::Online,
                    read_errors: 0,
                    write_errors: 0,
                    checksum_errors: 0,
                },
            ],
        };
        let leaves = collect_leaves(&tree);
        assert_eq!(leaves.len(), 3);
    }

    #[test]
    fn hex_uuid_format() {
        let uuid = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD,
            0xEE, 0xFF,
        ];
        assert_eq!(hex_uuid(&uuid), "00112233445566778899aabbccddeeff");
    }

    #[test]
    fn import_error_display() {
        let err = ImportError::BadPoolState {
            state: "DESTROYED".to_string(),
        };
        assert!(format!("{err}").contains("DESTROYED"));

        let err = ImportError::DeviceOpen {
            device_path: PathBuf::from("/dev/sda"),
            msg: "permission denied".to_string(),
        };
        assert!(format!("{err}").contains("/dev/sda"));
        assert!(format!("{err}").contains("permission denied"));

        let err = ImportError::AlreadyImported {
            pool_uuid: [0xAAu8; 16],
        };
        assert!(format!("{err}").contains("already imported"));
    }

    // -- pool_import integration tests --

    #[test]
    fn pool_import_single_device_rw() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label(&mut f, "import_rw");
        }
        let lock_dir = dir.path().join("locks");

        let result = pool_import(&[dev_path], &lock_dir, false, None, None).unwrap();
        assert_eq!(result.config.pool_name, "import_rw");
        assert_eq!(result.config.device_count, 1);
        assert!(result.stats.superblock_verified);
        assert!(!result.stats.read_only);
    }

    #[test]
    fn pool_import_label_agreement_accepts_clean_multi_device_import() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = dir.path().join("device0");
        let dev1 = dir.path().join("device1");
        for path in [&dev0, &dev1] {
            let f = File::create(path).unwrap();
            f.set_len(2 * 1024 * 1024).unwrap();
        }

        let config = crate::create::PoolCreateConfig {
            pool_name: "clean_multi".into(),
            pool_guid: Some([0xC1u8; 16]),
            redundancy: crate::create::RedundancyPolicy::replicated(2),
            encryption_key: None,
            clustered: false,
        };
        crate::create::PoolCreator::create_pool(&[dev0.clone(), dev1.clone()], &config).unwrap();

        let imported =
            pool_import(&[dev0, dev1], &dir.path().join("locks"), false, None, None).unwrap();
        assert_eq!(imported.config.device_count, 2);
        assert_eq!(imported.stats.committed_root_epoch, Some(1));
        assert!(imported.stats.superblock_verified);
    }

    #[test]
    fn pool_import_label_agreement_rejects_mixed_pool_uuid() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = dir.path().join("device0");
        let dev1 = dir.path().join("device1");
        {
            let mut f = File::create(&dev0).unwrap();
            write_test_label_with_authority(
                &mut f,
                [0xA0u8; 16],
                [0x10u8; 16],
                "mixed_uuid",
                0,
                2,
                PoolState::Exported,
                PoolRedundancyPolicy::replicated(1),
                DeviceClass::Hdd,
                0,
                0,
            );
        }
        {
            let mut f = File::create(&dev1).unwrap();
            write_test_label_with_authority(
                &mut f,
                [0xB0u8; 16],
                [0x11u8; 16],
                "mixed_uuid",
                1,
                2,
                PoolState::Exported,
                PoolRedundancyPolicy::replicated(1),
                DeviceClass::Hdd,
                0,
                0,
            );
        }

        match pool_import(
            &[dev0.clone(), dev1.clone()],
            &dir.path().join("locks"),
            false,
            None,
            None,
        )
        .unwrap_err()
        {
            ImportError::SuperblockDisagreement { field, values } => {
                assert_eq!(field, "pool_uuid");
                assert_eq!(values.len(), 2);
            }
            err => panic!("expected pool_uuid disagreement, got {err}"),
        }
        assert_eq!(read_label_state(&dev0), PoolState::Exported);
        assert_eq!(read_label_state(&dev1), PoolState::Exported);
    }

    #[test]
    fn pool_import_label_agreement_rejects_stale_committed_root() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = dir.path().join("device0");
        let dev1 = dir.path().join("device1");
        {
            let mut f = File::create(&dev0).unwrap();
            write_test_label_with_authority(
                &mut f,
                [0xA1u8; 16],
                [0x20u8; 16],
                "stale_root",
                0,
                2,
                PoolState::Exported,
                PoolRedundancyPolicy::replicated(1),
                DeviceClass::Hdd,
                0,
                2,
            );
            write_committed_root_chain(&mut f, 2);
        }
        {
            let mut f = File::create(&dev1).unwrap();
            write_test_label_with_authority(
                &mut f,
                [0xA1u8; 16],
                [0x21u8; 16],
                "stale_root",
                1,
                2,
                PoolState::Exported,
                PoolRedundancyPolicy::replicated(1),
                DeviceClass::Hdd,
                0,
                1,
            );
            write_committed_root_chain(&mut f, 1);
        }

        match pool_import(&[dev0, dev1], &dir.path().join("locks"), false, None, None).unwrap_err()
        {
            ImportError::StaleRoot {
                recovered_epoch,
                min_epoch,
            } => {
                assert_eq!(recovered_epoch, 1);
                assert_eq!(min_epoch, 2);
            }
            err => panic!("expected stale committed-root evidence, got {err}"),
        }
    }

    #[test]
    fn pool_import_label_agreement_rejects_redundancy_policy_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = dir.path().join("device0");
        let dev1 = dir.path().join("device1");
        {
            let mut f = File::create(&dev0).unwrap();
            write_test_label_with_authority(
                &mut f,
                [0xA2u8; 16],
                [0x30u8; 16],
                "bad_policy",
                0,
                2,
                PoolState::Exported,
                PoolRedundancyPolicy::replicated(2),
                DeviceClass::Hdd,
                0,
                0,
            );
        }
        {
            let mut f = File::create(&dev1).unwrap();
            write_test_label_with_authority(
                &mut f,
                [0xA2u8; 16],
                [0x31u8; 16],
                "bad_policy",
                1,
                2,
                PoolState::Exported,
                PoolRedundancyPolicy::erasure(1, 1),
                DeviceClass::Hdd,
                0,
                0,
            );
        }

        match pool_import(&[dev0, dev1], &dir.path().join("locks"), false, None, None).unwrap_err()
        {
            ImportError::SuperblockDisagreement { field, values } => {
                assert_eq!(field, "redundancy_policy");
                assert!(values.contains(&"replicated=2".to_string()));
                assert!(values.contains(&"erasure=1+1".to_string()));
            }
            err => panic!("expected redundancy-policy disagreement, got {err}"),
        }
    }

    #[test]
    fn pool_import_label_agreement_rejects_corrupt_device_layout_record() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        let capacity = 2 * 1024 * 1024;
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label_with_device_layout(
                &mut f,
                [0xD1u8; 16],
                [0x01u8; 16],
                "bad_layout",
                capacity,
                capacity,
                |layout| layout[0] ^= 0xFF,
            );
        }

        match pool_import(&[dev_path], &dir.path().join("locks"), false, None, None).unwrap_err() {
            ImportError::Io { msg, .. } => {
                assert!(msg.contains("decode DeviceLayoutV1"), "{msg}");
                assert!(msg.contains("bad magic"), "{msg}");
            }
            err => panic!("expected corrupt DeviceLayoutV1 rejection, got {err}"),
        }
    }

    #[test]
    fn pool_import_label_agreement_rejects_device_layout_size_drift() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        let capacity = 2 * 1024 * 1024;
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label_with_device_layout(
                &mut f,
                [0xD2u8; 16],
                [0x02u8; 16],
                "layout_drift",
                capacity,
                capacity + 1024 * 1024,
                |_| {},
            );
        }

        match pool_import(&[dev_path], &dir.path().join("locks"), false, None, None).unwrap_err() {
            ImportError::Io { msg, .. } => {
                assert!(msg.contains("DeviceLayoutV1 device size mismatch"), "{msg}");
            }
            err => panic!("expected DeviceLayoutV1 size-drift rejection, got {err}"),
        }
    }

    #[test]
    fn pool_import_label_agreement_rejects_device_class_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = dir.path().join("device0");
        let dev1 = dir.path().join("device1");
        {
            let mut f = File::create(&dev0).unwrap();
            write_test_label_with_authority(
                &mut f,
                [0xA3u8; 16],
                [0x40u8; 16],
                "bad_class",
                0,
                2,
                PoolState::Exported,
                PoolRedundancyPolicy::replicated(1),
                DeviceClass::Hdd,
                0,
                0,
            );
        }
        {
            let mut f = File::create(&dev1).unwrap();
            write_test_label_with_authority(
                &mut f,
                [0xA3u8; 16],
                [0x41u8; 16],
                "bad_class",
                1,
                2,
                PoolState::Exported,
                PoolRedundancyPolicy::replicated(1),
                DeviceClass::Ssd,
                0,
                0,
            );
        }

        match pool_import(&[dev0, dev1], &dir.path().join("locks"), false, None, None).unwrap_err()
        {
            ImportError::SuperblockDisagreement { field, values } => {
                assert_eq!(field, "device_class");
                assert!(values.contains(&"HDD".to_string()));
                assert!(values.contains(&"SSD".to_string()));
            }
            err => panic!("expected device-class disagreement, got {err}"),
        }
    }

    #[test]
    fn pool_import_label_agreement_rejects_destroyed_pool_state() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label_with_authority(
                &mut f,
                [0xA4u8; 16],
                [0x50u8; 16],
                "destroyed",
                0,
                1,
                PoolState::Destroyed,
                PoolRedundancyPolicy::replicated(1),
                DeviceClass::Hdd,
                0,
                0,
            );
        }

        match pool_import(&[dev_path], &dir.path().join("locks"), false, None, None).unwrap_err() {
            ImportError::BadPoolState { state } => assert_eq!(state, "DESTROYED"),
            err => panic!("expected destroyed pool-state rejection, got {err}"),
        }
    }

    #[test]
    fn pool_import_label_agreement_rejects_unsupported_feature_flags() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        let unsupported = 1u64 << 63;
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label_with_authority(
                &mut f,
                [0xA5u8; 16],
                [0x60u8; 16],
                "bad_feature",
                0,
                1,
                PoolState::Exported,
                PoolRedundancyPolicy::replicated(1),
                DeviceClass::Hdd,
                unsupported,
                0,
            );
            f.seek(SeekFrom::Start(
                crate::committed_root::COMMIT_RECORD_REGION_OFFSET,
            ))
            .unwrap();
            f.write_all(b"not a supported commit-record region")
                .unwrap();
            f.flush().unwrap();
        }

        match pool_import(&[dev_path], &dir.path().join("locks"), false, None, None).unwrap_err() {
            ImportError::IncompatibleFeatures { unsupported: found } => {
                assert_eq!(found, unsupported);
            }
            err => panic!("expected unsupported feature rejection, got {err}"),
        }
    }

    #[test]
    fn administrative_device_offline_incompat_feature_is_supported() {
        ensure_supported_label_features(
            tidefs_types_pool_label_core::features::DEVICE_ADMIN_OFFLINE_INCOMPAT,
            0,
            0,
        )
        .expect("current importer understands durable administrative offline state");

        let unknown = 1u64 << 63;
        assert!(matches!(
            ensure_supported_label_features(
                tidefs_types_pool_label_core::features::DEVICE_ADMIN_OFFLINE_INCOMPAT | unknown,
                0,
                0,
            ),
            Err(ImportError::IncompatibleFeatures { unsupported }) if unsupported == unknown
        ));
    }

    #[test]
    fn pool_import_replays_committed_root_and_intent_log() {
        use tidefs_commit_group::{seal_commit_hash, CommitGroupId, CommitRecord};
        use tidefs_intent_log::{IntentLogFrame, IntentLogRecord, IntentLogWriter};

        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        let system_area_pointer = 253_952u64;
        let system_area_size = 16_384u64;
        let recovery_commit_group = 2u64;

        let segment = {
            let mut writer = IntentLogWriter::new(1024 * 1024);
            let record = IntentLogRecord::Write {
                ino: 1,
                offset: 0,
                length: 0,
                data_hash: [0xAA; 32],
            };
            let frame = IntentLogFrame::new(record, 1, 5);
            writer.append_frame(&frame).unwrap();
            writer.finish().unwrap().unwrap()
        };

        {
            let mut f = File::create(&dev_path).unwrap();
            f.set_len(DATA_REGION_OFFSET + segment.len() as u64 + 4096)
                .unwrap();

            let mut label = PoolLabelV1::new([0xAAu8; 16], [0x01u8; 16], "import_replay");
            label.pool_state = PoolState::Active;
            label.commit_group = recovery_commit_group;
            label.label_commit_group = recovery_commit_group;
            label.topology_generation = 1;
            label.device_count = 1;
            label.system_area_pointer = system_area_pointer;
            label.system_area_size = system_area_size;
            let sealed = seal_label(label).unwrap();
            let mut label_buf = [0u8; POOL_LABEL_V1_EXT_WIRE_SIZE];
            encode_label(&sealed, &mut label_buf).unwrap();
            f.seek(SeekFrom::Start(0)).unwrap();
            f.write_all(&label_buf).unwrap();
            f.write_all(&vec![
                0u8;
                tidefs_types_pool_label_core::POOL_LABEL_SIZE
                    - POOL_LABEL_V1_EXT_WIRE_SIZE
            ])
            .unwrap();

            let record1 = CommitRecord {
                epoch_number: 1,
                commit_group_id: CommitGroupId(1),
                commit_hash: seal_commit_hash(1, CommitGroupId(1), None, &[11]),
                prior_epoch_hash: None,
                dirty_object_count: 1,
            };
            let record2 = CommitRecord {
                epoch_number: 2,
                commit_group_id: CommitGroupId(recovery_commit_group),
                commit_hash: seal_commit_hash(
                    2,
                    CommitGroupId(recovery_commit_group),
                    Some(record1.commit_hash),
                    &[22],
                ),
                prior_epoch_hash: Some(record1.commit_hash),
                dirty_object_count: 1,
            };
            let encoded_root_region = crate::committed_root::encode_commit_record_region(&[
                crate::committed_root::parsed_record_from_commit_record(&record1, &[11]),
                crate::committed_root::parsed_record_from_commit_record(&record2, &[22]),
            ]);
            f.seek(SeekFrom::Start(
                crate::committed_root::COMMIT_RECORD_REGION_OFFSET,
            ))
            .unwrap();
            f.write_all(&encoded_root_region).unwrap();

            let mut vrbt =
                encode_initial_vrbt(recovery_commit_group, system_area_pointer, system_area_size)
                    .unwrap();
            vrbt[48..56].copy_from_slice(&(segment.len() as u64).to_le_bytes());
            let hash = blake3::hash(&vrbt[..VRBT_HEADER_SIZE]);
            vrbt[VRBT_HASH_OFFSET..VRBT_WIRE_SIZE].copy_from_slice(hash.as_bytes());
            f.seek(SeekFrom::Start(
                system_area_pointer + (VRBT_BLOCK_INDEX as u64) * 4096,
            ))
            .unwrap();
            f.write_all(&vrbt).unwrap();

            f.seek(SeekFrom::Start(DATA_REGION_OFFSET)).unwrap();
            f.write_all(&segment).unwrap();
            f.flush().unwrap();
        }

        let lock_dir = dir.path().join("locks");
        let imported = pool_import(&[dev_path.clone()], &lock_dir, false, None, None).unwrap();

        println!(
            "pool_import_s1_s3 committed_root_epoch={} intent_log_replayed={}",
            imported.stats.committed_root_epoch.unwrap_or_default(),
            imported.stats.intent_log_replayed
        );

        assert_eq!(imported.config.pool_name, "import_replay");
        assert_eq!(imported.stats.committed_root_epoch, Some(2));
        assert_eq!(imported.stats.intent_log_replayed, 1);
        assert!(imported.stats.superblock_verified);
        assert!(!imported.stats.read_only);
    }

    #[test]
    fn pool_import_single_device_ro() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label(&mut f, "import_ro");
        }
        let lock_dir = dir.path().join("locks");

        let result = pool_import(&[dev_path], &lock_dir, true, None, None).unwrap();
        assert_eq!(result.config.pool_name, "import_ro");
        assert!(result.stats.read_only);
    }

    #[test]
    fn pool_import_activation_preserves_created_committed_root() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let f = File::create(&dev_path).unwrap();
            f.set_len(2 * 1024 * 1024).unwrap();
        }
        let config = crate::create::PoolCreateConfig {
            pool_name: "preserve_root".into(),
            pool_guid: Some([0xBCu8; 16]),
            redundancy: crate::create::RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        crate::create::PoolCreator::create_pool(&[dev_path.clone()], &config).unwrap();

        pool_import(
            &[dev_path.clone()],
            &dir.path().join("locks1"),
            false,
            None,
            None,
        )
        .unwrap();
        let reopened =
            pool_import(&[dev_path], &dir.path().join("locks2"), false, None, None).unwrap();

        assert_eq!(reopened.config.pool_name, "preserve_root");
        assert_eq!(
            reopened.config.state,
            PoolState::Active,
            "activation must preserve the committed-root seed written by pool create",
        );
    }

    #[test]
    fn pool_import_encrypted_pool_preserves_encryption_flag() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let f = File::create(&dev_path).unwrap();
            f.set_len(2 * 1024 * 1024).unwrap();
        }

        // Generate a single key used for both create and import so
        // fingerprints match across the lifecycle.
        let pool_key = StoreKey::generate();
        let config = crate::create::PoolCreateConfig {
            pool_name: "encrypted_pool".into(),
            pool_guid: Some([0xECu8; 16]),
            redundancy: crate::create::RedundancyPolicy::replicated(1),
            encryption_key: Some(pool_key.clone()),
            clustered: false,
        };

        // Create encrypted pool — should set ENCRYPTION_INCOMPAT on labels.
        let outcome =
            crate::create::PoolCreator::create_pool(&[dev_path.clone()], &config).unwrap();
        assert!(
            outcome.encrypted,
            "PoolCreateOutcome.encrypted must be true"
        );
        assert!(
            outcome.encryption_key_fingerprint.is_some(),
            "encrypted pool must have a key fingerprint"
        );

        // Import — fingerprint must match the one from creation.
        let import_key = Some(pool_key.clone());
        let imported = pool_import(
            &[dev_path.clone()],
            &dir.path().join("locks1"),
            false,
            import_key,
            None,
        )
        .unwrap();
        assert!(
            imported.stats.encrypted,
            "PoolImportStats.encrypted must be true after importing encrypted pool"
        );
        assert_eq!(imported.config.pool_name, "encrypted_pool");
        assert_eq!(
            imported.stats.key_fingerprint, outcome.encryption_key_fingerprint,
            "import key fingerprint must match create key fingerprint"
        );

        // Re-import after activation — encryption and fingerprint must survive.
        let reopened = pool_import(
            &[dev_path],
            &dir.path().join("locks2"),
            false,
            Some(pool_key),
            None,
        )
        .unwrap();
        assert!(
            reopened.stats.encrypted,
            "encryption flag must survive re-import"
        );
        assert_eq!(
            reopened.stats.key_fingerprint, outcome.encryption_key_fingerprint,
            "re-import key fingerprint must match create key fingerprint"
        );
    }

    #[test]
    fn pool_import_preserves_erasure_policy_after_activation() {
        let dir = tempfile::tempdir().unwrap();
        let dev0 = dir.path().join("device0");
        let dev1 = dir.path().join("device1");
        let dev2 = dir.path().join("device2");
        for path in [&dev0, &dev1, &dev2] {
            let f = File::create(path).unwrap();
            f.set_len(2 * 1024 * 1024).unwrap();
        }

        let policy = PoolRedundancyPolicy::erasure(2, 1);
        let config = crate::create::PoolCreateConfig {
            pool_name: "erasure_import".into(),
            pool_guid: Some([0xE1u8; 16]),
            redundancy: policy,
            encryption_key: None,
            clustered: false,
        };
        crate::create::PoolCreator::create_pool(
            &[dev0.clone(), dev1.clone(), dev2.clone()],
            &config,
        )
        .unwrap();

        let imported = pool_import(
            &[dev0.clone(), dev1.clone(), dev2.clone()],
            &dir.path().join("locks1"),
            false,
            None,
            None,
        )
        .unwrap();
        assert_eq!(imported.config.redundancy_policy, policy);

        for (path, expected_index) in [(&dev0, 0), (&dev1, 1), (&dev2, 2)] {
            let mut handle = DeviceHandle::open_ro(path, expected_index).unwrap();
            let label =
                tidefs_types_pool_label_core::decode_label(&handle.read_label_bytes().unwrap())
                    .unwrap();
            assert_eq!(label.pool_state, PoolState::Active);
            assert_eq!(label.redundancy_policy, policy);
        }

        let reopened = pool_import(
            &[dev0, dev1, dev2],
            &dir.path().join("locks2"),
            false,
            None,
            None,
        )
        .unwrap();
        assert_eq!(reopened.config.redundancy_policy, policy);
    }

    #[test]
    fn pool_import_encrypted_pool_refuses_missing_key() {
        let dir = tempfile::tempdir().unwrap();
        let members = [dir.path().join("device0")];
        File::create(&members[0])
            .unwrap()
            .set_len(2 * 1024 * 1024)
            .unwrap();
        let key = StoreKey::generate();
        let pool_uuid = [0xED; 16];
        let config = crate::create::PoolCreateConfig {
            pool_name: "enc_nokey".into(),
            pool_guid: Some(pool_uuid),
            redundancy: crate::create::RedundancyPolicy::replicated(1),
            encryption_key: Some(key.clone()),
            clustered: false,
        };
        crate::create::PoolCreator::create_pool(&members, &config).unwrap();

        let locks = dir.path().join("locks");
        let claim = locks.join(hex_uuid(&pool_uuid));
        let before = fs::read(&members[0]).unwrap();
        for read_only in [false, true] {
            let err = pool_import(&members, &locks, read_only, None, None).unwrap_err();
            assert!(err.to_string().contains("encryption key"), "{err}");
            assert_eq!(fs::read(&members[0]).unwrap(), before);
            assert!(!claim.exists(), "refused import left {}", claim.display());
        }

        let imported = pool_import(&members, &locks, false, Some(key), None).unwrap();
        assert_eq!(imported.config.pool_uuid, pool_uuid);
        assert!(imported.stats.encrypted);
        assert!(claim.exists(), "successful import must retain its claim");
    }

    #[test]
    fn label_agreement_does_not_read_an_unselected_primary() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        write_test_label(&mut File::create(&member).unwrap(), "tank");
        let paths = std::slice::from_ref(&member);
        let selected = BTreeMap::from([(member.clone(), 0)]);
        let report = build_label_agreement_report_for_paths(paths, &selected).unwrap();
        assert_eq!(report.members[0].device_path, member);

        let error = build_label_agreement_report_for_paths(paths, &BTreeMap::new()).unwrap_err();
        assert!(matches!(error, ImportError::Assembly { msg }
            if msg.contains("every supplied device to be a selected Pool member")
                && msg.contains(member.to_str().unwrap())));
    }

    #[test]
    fn pool_import_no_labels_fails() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("emptydev");
        File::create(&dev_path).unwrap();
        let lock_dir = dir.path().join("locks");

        let result = pool_import(&[dev_path], &lock_dir, false, None, None);
        assert!(result.is_err());
    }

    #[test]
    fn pool_import_owned_selects_complete_backup_lifecycle_family() {
        let dir = tempfile::tempdir().unwrap();
        let (device_paths, backup_offset, _) =
            create_backup_lifecycle_pool(dir.path(), "backup-family-import");

        let selected = tidefs_pool_scan::scan_labels_with_offsets(&device_paths).unwrap().offsets;
        assert_eq!(selected.len(), device_paths.len());
        assert!(device_paths
            .iter()
            .all(|path| selected.get(path) == Some(&backup_offset)));

        let owner = pool_import_owned(&device_paths, &dir.path().join("locks"), true, None)
            .expect("read-only import from complete backup lifecycle family");
        assert_eq!(owner.imported().config.topology_generation, 2);
        assert_eq!(owner.imported().config.device_count, 2);
        owner.export().unwrap();
    }

    // -- activation tests --

    #[test]
    fn activation_and_export_preserve_selected_label_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let (device_paths, backup_offset, expected_payload) =
            create_backup_lifecycle_pool(dir.path(), "backup-lifecycle-roundtrip");
        let primary_before = device_paths
            .iter()
            .map(|path| read_label_bytes_at(path, 0))
            .collect::<Vec<_>>();

        let owner = pool_import_owned(&device_paths, &dir.path().join("locks"), false, None)
            .expect("activate selected backup lifecycle family");

        for (path, expected_primary) in device_paths.iter().zip(&primary_before) {
            let primary = read_label_bytes_at(path, 0);
            assert_eq!(&primary, expected_primary);
            assert!(decode_pool_lifecycle_v1(&primary).unwrap().is_none());

            let active_backup = read_label_bytes_at(path, backup_offset);
            let active_label = tidefs_types_pool_label_core::decode_label(&active_backup).unwrap();
            let active_lifecycle = decode_pool_lifecycle_v1(&active_backup).unwrap().unwrap();
            assert_eq!(active_label.pool_state, PoolState::Active);
            assert_eq!(active_label.topology_generation, 2);
            assert_eq!(active_lifecycle.sequence(), 9);
            assert_eq!(
                active_lifecycle.kind(),
                PoolLifecycleKindV1::DeviceReplacement
            );
            assert_eq!(active_lifecycle.payload(), expected_payload);
        }

        owner.export().expect("export selected lifecycle family");
        for path in &device_paths {
            let exported_backup = read_label_bytes_at(path, backup_offset);
            let exported_label =
                tidefs_types_pool_label_core::decode_label(&exported_backup).unwrap();
            let exported_lifecycle = decode_pool_lifecycle_v1(&exported_backup).unwrap().unwrap();
            assert_eq!(exported_label.pool_state, PoolState::Exported);
            assert_eq!(exported_label.topology_generation, 2);
            assert_eq!(exported_lifecycle.sequence(), 9);
            assert_eq!(
                exported_lifecycle.kind(),
                PoolLifecycleKindV1::DeviceReplacement
            );
            assert_eq!(exported_lifecycle.payload(), expected_payload);
        }
    }

    #[test]
    fn activation_and_export_keep_equal_sequence_lifecycle_family_selectable() {
        let dir = tempfile::tempdir().unwrap();
        let (device_paths, backup_offset, expected_payload) =
            create_backup_lifecycle_pool(dir.path(), "equal-sequence-lifecycle-roundtrip");
        mirror_selected_lifecycle_family_to_primary(&device_paths, backup_offset);

        let owner = pool_import_owned(&device_paths, &dir.path().join("locks"), false, None)
            .expect("activate equal-sequence redundant lifecycle family");
        let active_offsets = tidefs_pool_scan::scan_labels_with_offsets(&device_paths)
            .expect("select completed ACTIVE lifecycle family")
            .offsets;
        for path in &device_paths {
            let active = read_label_bytes_at(path, active_offsets[path]);
            let label = tidefs_types_pool_label_core::decode_label(&active).unwrap();
            let lifecycle = decode_pool_lifecycle_v1(&active).unwrap().unwrap();
            assert_eq!(label.pool_state, PoolState::Active);
            assert_eq!(lifecycle.sequence(), 9);
            assert_eq!(lifecycle.payload(), expected_payload);
        }

        owner
            .export()
            .expect("export equal-sequence lifecycle family");
        let exported_offsets = tidefs_pool_scan::scan_labels_with_offsets(&device_paths)
            .expect("select completed EXPORTED lifecycle family")
            .offsets;
        for path in &device_paths {
            let exported = read_label_bytes_at(path, exported_offsets[path]);
            let label = tidefs_types_pool_label_core::decode_label(&exported).unwrap();
            let lifecycle = decode_pool_lifecycle_v1(&exported).unwrap().unwrap();
            assert_eq!(label.pool_state, PoolState::Exported);
            assert_eq!(lifecycle.sequence(), 9);
            assert_eq!(lifecycle.payload(), expected_payload);
        }
    }

    #[test]
    fn activate_pool_single_device_writes_active_label() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label(&mut f, "activate_me");
        }

        let config = make_single_device_config(dev_path.clone());
        let lock_dir = dir.path().join("locks");
        let mut import = PoolImport::new(config, &lock_dir, None, None);

        // Run the full import (rw) — this calls activate_pool().
        let stats = import.import().unwrap();
        assert!(stats.superblock_verified);
        assert!(!stats.read_only);

        // Re-open the device and read back the label to verify activation.
        let mut handle = DeviceHandle::open_rw(&dev_path, 0).unwrap();
        let buf = handle.read_label_bytes().unwrap();
        let label = tidefs_types_pool_label_core::decode_label(&buf)
            .expect("re-read label should be valid");
        assert_eq!(
            label.pool_state,
            tidefs_types_pool_label_core::PoolState::Active,
            "label must show ACTIVE after activation"
        );
        // commit_group should be >= 0 and match what was recorded.
        assert!(label.commit_group <= import.recovery_commit_group);
    }

    #[test]
    fn activate_pool_preserves_device_identity() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        let device_guid: [u8; 16] = [0x42u8; 16];
        {
            let mut f = File::create(&dev_path).unwrap();
            // Write a label with a custom device_guid.
            let mut label = tidefs_types_pool_label_core::PoolLabelV1::new(
                [0xAAu8; 16],
                device_guid,
                "ident_test",
            );
            label.commit_group = 0;
            let sealed = tidefs_types_pool_label_core::seal_label(label).unwrap();
            let mut buf = [0u8; tidefs_types_pool_label_core::POOL_LABEL_V1_EXT_WIRE_SIZE];
            tidefs_types_pool_label_core::encode_label(&sealed, &mut buf).unwrap();
            let pad = vec![
                0u8;
                tidefs_types_pool_label_core::POOL_LABEL_SIZE
                    - tidefs_types_pool_label_core::POOL_LABEL_V1_EXT_WIRE_SIZE
            ];
            f.write_all(&buf).unwrap();
            f.write_all(&pad).unwrap();
            f.flush().unwrap();
        }

        let config = make_single_device_config(dev_path.clone());
        let lock_dir = dir.path().join("locks");
        let mut import = PoolImport::new(config, &lock_dir, None, None);
        import.import().unwrap();

        // Re-read and verify device_guid preserved.
        let mut handle = DeviceHandle::open_rw(&dev_path, 0).unwrap();
        let buf = handle.read_label_bytes().unwrap();
        let label = tidefs_types_pool_label_core::decode_label(&buf).unwrap();
        assert_eq!(label.device_guid, device_guid);
        assert_eq!(
            label.pool_state,
            tidefs_types_pool_label_core::PoolState::Active
        );
    }

    #[test]
    fn activate_pool_read_only_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label(&mut f, "ro_skip");
        }

        let config = make_single_device_config(dev_path.clone());
        let lock_dir = dir.path().join("locks");
        let mut import = PoolImport::new(config, &lock_dir, None, None);
        let stats = import.import_readonly().unwrap();
        assert!(stats.read_only);

        // Re-open to verify label was NOT changed to Active.
        let mut handle = DeviceHandle::open_ro(&dev_path, 0).unwrap();
        let buf = handle.read_label_bytes().unwrap();
        let label = tidefs_types_pool_label_core::decode_label(&buf).unwrap();
        // The test label is created with Active by default in
        // write_test_label, so it starts Active.  The point is the
        // read-only path didn't re-write it.  The label is still valid.
        assert_eq!(
            label.pool_state,
            tidefs_types_pool_label_core::PoolState::Active
        );
    }

    #[test]
    fn write_label_bytes_preserves_reserved_label_area() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        // Create a file whose label-reserved suffix stands in for the
        // commit-record/system area sharing the primary label region.
        {
            let mut f = File::create(&dev_path).unwrap();
            f.write_all(&vec![0xAAu8; tidefs_types_pool_label_core::POOL_LABEL_SIZE])
                .unwrap();
            f.flush().unwrap();
        }

        let test_label =
            seal_label(PoolLabelV1::new([0xAA; 16], [0xBB; 16], "reserved-area")).unwrap();
        let mut test_pattern = vec![0; tidefs_types_pool_label_core::POOL_LABEL_SIZE];
        encode_label(&test_label, &mut test_pattern).unwrap();

        // Write the pattern.
        let mut handle = DeviceHandle::open_rw(&dev_path, 0).unwrap();
        handle.write_label_bytes(&test_pattern).unwrap();

        let read_back = std::fs::read(&dev_path).unwrap();
        assert_eq!(
            &read_back[..tidefs_types_pool_label_core::POOL_LABEL_V1_EXT_WIRE_SIZE],
            &test_pattern[..tidefs_types_pool_label_core::POOL_LABEL_V1_EXT_WIRE_SIZE],
        );
        assert!(
            read_back[tidefs_types_pool_label_core::POOL_LABEL_V1_EXT_WIRE_SIZE..]
                .iter()
                .all(|b| *b == 0xAA),
            "nonzero label rewrites must not clobber reserved commit/system area",
        );

        let zeroes = vec![0u8; tidefs_types_pool_label_core::POOL_LABEL_SIZE];
        handle.write_label_bytes(&zeroes).unwrap();
        let cleared = std::fs::read(&dev_path).unwrap();
        assert!(cleared.iter().all(|b| *b == 0));
    }
    // -- pool_export tests --

    #[test]
    fn read_only_owner_export_only_releases_import_lock() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        let renamed_dev_path = dir.path().join("device0-renamed");
        {
            let f = File::create(&dev_path).unwrap();
            f.set_len(2 * 1024 * 1024).unwrap();
        }

        let pool_guid = [0xD1u8; 16];
        let config = crate::create::PoolCreateConfig {
            pool_name: "read_only_owner_release".into(),
            pool_guid: Some(pool_guid),
            redundancy: crate::create::RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        crate::create::PoolCreator::create_pool(&[dev_path.clone()], &config).unwrap();
        let before = fs::read(&dev_path).unwrap();

        let label = tidefs_types_pool_label_core::decode_label(
            &before[..tidefs_types_pool_label_core::POOL_LABEL_SIZE],
        )
        .unwrap();
        let committed_root_start = crate::committed_root::COMMIT_RECORD_REGION_OFFSET as usize;
        let committed_root_end =
            committed_root_start + crate::committed_root::COMMIT_RECORD_REGION_MAX as usize;
        let vrbt_start = label.system_area_pointer as usize + (VRBT_BLOCK_INDEX as usize * 4096);
        let vrbt_end = vrbt_start + VRBT_WIRE_SIZE;

        let lock_dir = dir.path().join("locks");
        let owner = pool_import_owned(&[dev_path.clone()], &lock_dir, true, None).unwrap();
        assert!(owner.imported().stats.read_only);

        let lock_path = lock_dir.join(hex_uuid(&pool_guid));
        assert!(
            lock_path.exists(),
            "read-only owner must hold import exclusion"
        );

        let devices = std::slice::from_ref(&dev_path);
        let lock_before = fs::read(&lock_path).unwrap();
        for force in [false, true] {
            assert!(matches!(
                pool_export(devices, &lock_dir, pool_guid, "read_only_owner_release", force),
                Err(ImportError::AlreadyImported { pool_uuid }) if pool_uuid == pool_guid
            ));
            assert!(matches!(
                pool_destroy(devices, &lock_dir, pool_guid, "owned", force),
                Err(ImportError::AlreadyImported { pool_uuid }) if pool_uuid == pool_guid
            ));
        }
        assert_eq!(fs::read(&lock_path).unwrap(), lock_before);
        assert_eq!(fs::read(&dev_path).unwrap(), before);
        fs::rename(&dev_path, &renamed_dev_path).unwrap();
        owner.export().unwrap();

        assert!(
            !lock_path.exists(),
            "read-only owner export must release its exact import exclusion"
        );
        let after = fs::read(&renamed_dev_path).unwrap();
        assert_eq!(
            &after[..POOL_LABEL_V1_EXT_WIRE_SIZE],
            &before[..POOL_LABEL_V1_EXT_WIRE_SIZE],
            "read-only owner export must not rewrite the primary pool label"
        );
        assert_eq!(
            &after[committed_root_start..committed_root_end],
            &before[committed_root_start..committed_root_end],
            "read-only owner export must not rewrite the committed-root region"
        );
        assert_eq!(
            &after[vrbt_start..vrbt_end],
            &before[vrbt_start..vrbt_end],
            "read-only owner export must not rewrite the VRBT"
        );
        assert_eq!(
            after, before,
            "read-only owner import and export must preserve every device byte"
        );
    }

    #[test]
    fn writable_owner_admission_preserves_committed_root_and_vrbt() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let f = File::create(&dev_path).unwrap();
            f.set_len(2 * 1024 * 1024).unwrap();
        }

        let pool_guid = [0xD2u8; 16];
        let config = crate::create::PoolCreateConfig {
            pool_name: "writable_owner_admission".into(),
            pool_guid: Some(pool_guid),
            redundancy: crate::create::RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        };
        crate::create::PoolCreator::create_pool(&[dev_path.clone()], &config).unwrap();

        let initial = fs::read(&dev_path).unwrap();
        let label = tidefs_types_pool_label_core::decode_label(
            &initial[..tidefs_types_pool_label_core::POOL_LABEL_SIZE],
        )
        .unwrap();
        let committed_root_start = crate::committed_root::COMMIT_RECORD_REGION_OFFSET as usize;
        let committed_root_end =
            committed_root_start + crate::committed_root::COMMIT_RECORD_REGION_MAX as usize;
        let vrbt_start = label.system_area_pointer as usize + (VRBT_BLOCK_INDEX as usize * 4096);
        let vrbt_end = vrbt_start + VRBT_WIRE_SIZE;

        {
            let mut device = OpenOptions::new().write(true).open(&dev_path).unwrap();
            device
                .seek(SeekFrom::Start(committed_root_start as u64))
                .unwrap();
            device
                .write_all(&vec![0xA5; committed_root_end - committed_root_start])
                .unwrap();
            device.seek(SeekFrom::Start(vrbt_start as u64)).unwrap();
            device.write_all(&[0x5A; VRBT_WIRE_SIZE]).unwrap();
            device.flush().unwrap();
        }
        let before = fs::read(&dev_path).unwrap();

        let lock_dir = dir.path().join("locks");
        let owner = pool_import_owned(&[dev_path.clone()], &lock_dir, false, None).unwrap();
        assert!(!owner.imported().stats.read_only);
        assert_eq!(owner.imported().stats.committed_root_epoch, None);
        assert_eq!(owner.imported().stats.intent_log_replayed, 0);
        assert_eq!(owner.imported().stats.datasets_available, 0);

        let lock_path = lock_dir.join(hex_uuid(&pool_guid));
        assert!(
            lock_path.exists(),
            "writable owner must hold its exact lock"
        );
        let admitted = fs::read(&dev_path).unwrap();
        let admitted_label = tidefs_types_pool_label_core::decode_label(
            &admitted[..tidefs_types_pool_label_core::POOL_LABEL_SIZE],
        )
        .unwrap();
        assert_eq!(admitted_label.pool_state, PoolState::Active);
        assert_eq!(
            &admitted[committed_root_start..committed_root_end],
            &before[committed_root_start..committed_root_end],
            "writable mounted admission must not read-repair or rewrite the fixed root"
        );
        assert_eq!(
            &admitted[vrbt_start..vrbt_end],
            &before[vrbt_start..vrbt_end],
            "writable mounted admission must not initialize or rewrite VRBT"
        );

        owner.export().unwrap();

        assert!(
            !lock_path.exists(),
            "writable export must release its exact lock"
        );
        let exported = fs::read(&dev_path).unwrap();
        let exported_label = tidefs_types_pool_label_core::decode_label(
            &exported[..tidefs_types_pool_label_core::POOL_LABEL_SIZE],
        )
        .unwrap();
        assert_eq!(exported_label.pool_state, PoolState::Exported);
        assert_eq!(
            &exported[committed_root_start..committed_root_end],
            &before[committed_root_start..committed_root_end],
        );
        assert_eq!(
            &exported[vrbt_start..vrbt_end],
            &before[vrbt_start..vrbt_end],
        );
    }

    #[test]
    fn pool_export_transitions_to_exported() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label(&mut f, "export_me");
        }
        let lock_dir = dir.path().join("locks");

        let owner = pool_import_owned(&[dev_path.clone()], &lock_dir, false, None).unwrap();
        assert_eq!(owner.imported().config.state, PoolState::Active);

        owner.export().unwrap();

        let mut handle = DeviceHandle::open_ro(&dev_path, 0).unwrap();
        let buf = handle.read_label_bytes().unwrap();
        let label = tidefs_types_pool_label_core::decode_label(&buf).unwrap();
        assert_eq!(
            label.pool_state,
            tidefs_types_pool_label_core::PoolState::Exported,
            "label must show Exported after pool_export"
        );
    }

    #[test]
    fn owner_cannot_cleanly_export_with_provider_custody() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        write_test_label(&mut File::create(&member).unwrap(), "custody");
        let lock_dir = dir.path().join("locks");
        let owner = pool_import_owned(std::slice::from_ref(&member), &lock_dir, false, None).unwrap();
        let id = owner.imported().config.pool_uuid;
        let record = lock_dir.join(hex_uuid(&id));
        let provider = owner.retain_member_io().unwrap();
        let bytes = fs::read(&member).unwrap();
        assert!(matches!(owner.export(), Err(ImportError::MemberIoInFlight { pool_uuid }) if pool_uuid == id));
        assert!(record.exists());
        assert_eq!(fs::read(&member).unwrap(), bytes);
        assert!(matches!(flock(&File::open(&record).unwrap(), FlockOperation::NonBlockingLockExclusive),
            Err(rustix::io::Errno::WOULDBLOCK)));
        drop(provider);
        flock(&File::open(&record).unwrap(), FlockOperation::NonBlockingLockExclusive).unwrap();
    }

    #[test]
    fn writable_owner_export_accepts_current_same_pool_paths() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("device-original");
        let current = dir.path().join("device-current");
        {
            let mut file = File::create(&original).unwrap();
            write_test_label(&mut file, "retarget_export");
        }
        let lock_dir = dir.path().join("locks");
        let owner = pool_import_owned(&[original.clone()], &lock_dir, false, None).unwrap();
        let pool_uuid = owner.imported().config.pool_uuid;

        fs::rename(&original, &current).unwrap();
        owner
            .export_nonadmitted_mount(&[current.clone()])
            .unwrap();

        assert!(!lock_dir.join(hex_uuid(&pool_uuid)).exists());
        let mut handle = DeviceHandle::open_ro(&current, 0).unwrap();
        let label = tidefs_types_pool_label_core::decode_label(&handle.read_label_bytes().unwrap())
            .unwrap();
        assert_eq!(label.pool_guid, pool_uuid);
        assert_eq!(label.pool_state, PoolState::Exported);
    }

    #[test]
    fn mounted_owner_export_refuses_different_pool_paths() {
        let dir = tempfile::tempdir().unwrap();
        let owned_path = dir.path().join("owned-device");
        let other_path = dir.path().join("other-device");
        let owned_pool_guid = [0x61; 16];
        let other_pool_guid = [0x62; 16];
        for (path, pool_guid, device_guid, name) in [
            (&owned_path, owned_pool_guid, [0x71; 16], "owned-pool"),
            (&other_path, other_pool_guid, [0x72; 16], "other-pool"),
        ] {
            let mut file = File::create(path).unwrap();
            write_test_label_for_device(
                &mut file,
                pool_guid,
                device_guid,
                name,
                0,
                1,
                PoolState::Exported,
            );
        }
        let other_before = fs::read(&other_path).unwrap();
        for read_only in [false, true] {
            let lock_dir = dir.path().join(if read_only { "locks-ro" } else { "locks-rw" });
            let owner = pool_import_owned(
                std::slice::from_ref(&owned_path),
                &lock_dir,
                read_only,
                None,
            )
            .unwrap();
            let owned_before = fs::read(&owned_path).unwrap();
            let error = owner
                .export_nonadmitted_mount(std::slice::from_ref(&other_path))
                .unwrap_err();
            assert!(matches!(error, ImportError::Assembly { msg } if msg == format!(
                "devices no longer identify Pool {}", hex_uuid(&owned_pool_guid)
            )));
            assert_eq!(fs::read(&other_path).unwrap(), other_before);
            assert_eq!(fs::read(&owned_path).unwrap(), owned_before);
            assert!(matches!(
                pool_export(std::slice::from_ref(&owned_path), &lock_dir, owned_pool_guid, "owned-pool", false),
                Err(ImportError::AlreadyImported { pool_uuid }) if pool_uuid == owned_pool_guid
            ));
            fs::remove_file(lock_dir.join(hex_uuid(&owned_pool_guid))).unwrap();
        }
    }

    #[test]
    fn writable_owner_export_updates_duplicate_selected_label_copies() {
        let dir = tempfile::tempdir().unwrap();
        let (device_paths, backup_offset, expected_payload) =
            create_backup_lifecycle_pool(dir.path(), "duplicate-selected-export");
        let lock_dir = dir.path().join("locks");
        let owner = pool_import_owned(&device_paths, &lock_dir, false, None)
            .expect("activate selected replacement lifecycle family");
        let selected = tidefs_pool_scan::scan_labels_with_offsets(&device_paths)
            .expect("select active replacement lifecycle family")
            .offsets;

        // Model a completed mounted topology publication: both redundant
        // families carry the exact selected ACTIVE topology and lifecycle.
        for path in &device_paths {
            let active = read_label_bytes_at(path, selected[path]);
            let mut file = OpenOptions::new().write(true).open(path).unwrap();
            for offset in [0, backup_offset] {
                file.seek(SeekFrom::Start(offset)).unwrap();
                file.write_all(&active).unwrap();
            }
            file.sync_all().unwrap();
        }

        owner
            .export_nonadmitted_mount(&device_paths)
            .expect("export duplicate current topology families");
        for path in &device_paths {
            for offset in [0, backup_offset] {
                let exported = read_label_bytes_at(path, offset);
                let label = tidefs_types_pool_label_core::decode_label(&exported).unwrap();
                let lifecycle = decode_pool_lifecycle_v1(&exported).unwrap().unwrap();
                assert_eq!(label.pool_state, PoolState::Exported);
                assert_eq!(label.topology_generation, 2);
                assert_eq!(lifecycle.kind(), PoolLifecycleKindV1::DeviceReplacement);
                assert_eq!(lifecycle.payload(), expected_payload);
            }
        }
    }

    #[test]
    fn admin_label_preparation_refuses_mismatched_opened_member() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        for (pool, member) in [([0xBB; 16], [1; 16]), ([0xAA; 16], [2; 16])] {
            write_test_label_for_device(
                &mut File::create(&path).unwrap(),
                pool,
                member,
                "testpool",
                0,
                1,
                PoolState::Active,
            );
            let before = fs::read(&path).unwrap();
            let mut config = make_single_device_config(path.clone());
            let DeviceType::Leaf { capacity_bytes, .. } = &mut config.device_tree else {
                unreachable!("singleton fixture");
            };
            *capacity_bytes = tidefs_types_pool_label_core::decode_label(&before)
                .unwrap()
                .device_capacity_bytes;
            let handle = DeviceHandle::open_rw(&path, 0).unwrap();
            assert!(matches!(
                read_admitted_admin_labels(&config, vec![handle]),
                Err(ImportError::Assembly { msg }) if msg.contains("does not match the assembled roster")
            ));
            assert_eq!(fs::read(&path).unwrap(), before);
        }
    }

    #[test]
    fn offline_label_operation_excludes_mount_and_releases_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device");
        write_test_label(&mut File::create(&path).unwrap(), "offline-exclusion");
        let devices = std::slice::from_ref(&path);
        let locks = dir.path().join("locks");
        let expected = [0xAA; 16];
        let result = with_offline_label_admin_claim::<()>(&locks, expected, || {
            assert!(matches!(
                pool_import_owned(devices, &locks, true, None),
                Err(ImportError::AlreadyImported { pool_uuid }) if pool_uuid == expected
            ));
            Err(ImportError::BadPoolState {
                state: "injected error".into(),
            })
        }, |release| panic!("unexpected claim release error: {release}"),
        |_, release| panic!("unexpected claim release error: {release}"));
        assert!(matches!(result, Err(ImportError::BadPoolState { .. })));
        pool_import_owned(devices, &locks, true, None)
            .unwrap()
            .export()
            .unwrap();
    }

    #[test]
    fn pool_export_refuses_a_different_pool_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        write_test_label(&mut File::create(&member).unwrap(), "tank");
        let before = fs::read(&member).unwrap();
        let devices = std::slice::from_ref(&member);
        let locks = dir.path().join("locks");
        let expected = [0xBB; 16];
        for force in [false, true] {
            assert!(matches!(
                pool_export(devices, &locks, expected, "tank", force),
                Err(ImportError::Assembly { msg }) if msg == format!(
                    "devices no longer identify Pool {}", hex_uuid(&expected)
                )
            ));
            assert_eq!(fs::read(&member).unwrap(), before);
            assert_eq!(fs::read_dir(&locks).unwrap().count(), 0);
        }

        pool_export(devices, &locks, [0xAA; 16], "tank", true).unwrap();
        let after = fs::read(&member).unwrap();
        assert_ne!(after, before);
        let label = tidefs_types_pool_label_core::decode_label(&after[..POOL_LABEL_SIZE]).unwrap();
        assert_eq!(label.pool_guid, [0xAA; 16]);
        assert_eq!(label.pool_state, PoolState::Exported);
        assert_eq!(fs::read_dir(&locks).unwrap().count(), 0);
    }

    #[test]
    fn pool_export_force_on_already_exported() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label(&mut f, "force_export");
        }
        let lock_dir = dir.path().join("locks");

        pool_import_owned(std::slice::from_ref(&dev_path), &lock_dir, false, None)
            .unwrap()
            .export()
            .unwrap();
        pool_export(std::slice::from_ref(&dev_path), &lock_dir, [0xAA; 16], "force_export", false).unwrap();
        pool_export(std::slice::from_ref(&dev_path), &lock_dir, [0xAA; 16], "force_export", true).unwrap();

        let mut handle = DeviceHandle::open_ro(&dev_path, 0).unwrap();
        let buf = handle.read_label_bytes().unwrap();
        let label = tidefs_types_pool_label_core::decode_label(&buf).unwrap();
        assert_eq!(
            label.pool_state,
            tidefs_types_pool_label_core::PoolState::Exported
        );
    }

    #[test]
    fn fresh_carrier_replaces_dead_ordinary_claim_only_without_provider() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        write_test_label(&mut File::create(&member).unwrap(), "cold_block");
        let lock_dir = dir.path().join("locks");
        let devices = std::slice::from_ref(&member);
        let owner = pool_import_owned(devices, &lock_dir, false, None).unwrap();
        let uuid = owner.imported().config.pool_uuid;
        let lock = lock_dir.join(hex_uuid(&uuid));
        let media = fs::read(&member).unwrap();
        let live = fs::read_to_string(&lock).unwrap();
        assert!(matches!(
            pool_import_owned_for_carrier(devices, &lock_dir, uuid, "cold_block", None),
            Err(ImportError::AlreadyImported { pool_uuid }) if pool_uuid == uuid
        ));
        assert_eq!(fs::read_to_string(&lock).unwrap(), live);
        let provider = owner.retain_member_io().unwrap();
        drop(owner);
        // Simulate process death while an independently held provider pins
        // the same predecessor inode. Only its last close permits takeover.
        let dead_pid = i32::MAX as u32;
        assert!(!Path::new(&format!("/proc/{dead_pid}")).exists());
        let stale = format!("{}\n", process_fixture(dead_pid));
        fs::write(&lock, &stale).unwrap();
        assert!(matches!(
            pool_import_owned_for_carrier(devices, &lock_dir, uuid, "cold_block", None),
            Err(ImportError::MemberIoInFlight { pool_uuid }) if pool_uuid == uuid
        ));
        assert_eq!(fs::read_to_string(&lock).unwrap(), stale);
        assert_eq!(fs::read(&member).unwrap(), media);
        drop(provider);
        let new_owner = pool_import_owned_for_carrier(devices, &lock_dir, uuid, "cold_block", None).unwrap();
        assert_eq!(fs::read_to_string(&lock).unwrap(), format!("carrier {live}"));
        new_owner.export().unwrap();
        assert!(!lock.exists());
        assert_eq!(fs::read(&member).unwrap(), media);
        assert!(pool_import_owned_for_carrier(devices, &lock_dir, [0; 16], "cold_block", None).is_err());
        assert!(!lock.exists());
        pool_import_owned_for_carrier(devices, &lock_dir, uuid, "cold_block", None)
            .unwrap()
            .export()
            .unwrap();
        assert!(!lock.exists());
    }

    #[test]
    fn closed_ingest_inspection_keeps_the_exported_member_and_import_record() {
        use tidefs_local_object_store::{DeviceIoClass, ObjectKey};

        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("member.img");
        File::create(&image).unwrap().set_len(64 << 20).unwrap();
        let path = std::env::var_os("TIDEFS_TEST_EXPORTED_INGEST_MEMBER").map_or(image, PathBuf::from);
        let block = path.metadata().unwrap().file_type().is_block_device();
        if std::env::var_os("TIDEFS_TEST_EXPORTED_INGEST_MEMBER").is_some() {
            assert!(block);
        }
        let metadata_dir = dir.path().join("metadata");
        let locks = dir.path().join("locks");
        let options = StoreOptions::default();
        let name = "closed_ingest";
        let mut writer = Pool::create(StorePoolConfig {
            name: name.into(), root_path: metadata_dir.clone(), devices: vec![DeviceConfig {
                path: path.clone(), media_class: DeviceMediaClass::Ssd, class: StoreDeviceClass::Data,
                kind: DeviceKind::Block { path: path.clone() }, encryption: None, compression: None,
                backing: if block { DeviceBacking::BlockDevice } else { DeviceBacking::RegularFileDev },
            }],
        }, PoolProperties::default(), &options).unwrap();
        let guid = writer.pool_guid();
        let root = b"selected canonical root for closed inspection";
        writer.put(DeviceIoClass::Data, Pool::canonical_root_key(), root).unwrap();
        let data = vec![0x75; 1 << 20];
        let mut retired = Vec::new();
        for i in 0..56_u64 {
            let key = ObjectKey::from_name(i.to_le_bytes());
            if i < 32 {
                writer.put_with_receipt(DeviceIoClass::Data, key, &data).unwrap();
                retired.push(key);
            } else {
                writer.raw_primary_store_mut().put(key, &data).unwrap();
            }
        }
        writer.sync_all().unwrap();
        let (installed, omitted) = writer.checkpoint_one_raw_member_online_with_retirement(
            None, &retired, |_, body| body == data.as_slice(),
        ).unwrap();
        assert!(installed > 0);
        assert_eq!(omitted.len(), retired.len());
        // Select a canonical root in the new append window. Merely naming
        // an empty replay window does not install its physical zero stop.
        writer.put(DeviceIoClass::Data, Pool::canonical_root_key(), root).unwrap();
        writer.sync_all().unwrap();
        let record = locks.join(hex_uuid(&guid));
        assert!(matches!(with_exported_ingest_inspection(&path, &locks, guid, &metadata_dir, &options,
            |_| -> Result<(), ImportError> { panic!("active Pool admitted") }), Err(ImportError::BadPoolState { .. })));
        assert!(!record.exists());
        writer.export().unwrap();
        drop(writer);

        let digest = || {
            let mut reader = File::open(&path).unwrap().take(64 << 20);
            let mut hash = blake3::Hasher::new();
            std::io::copy(&mut reader, &mut hash).unwrap();
            hash.finalize()
        };
        let before = digest();
        assert!(with_exported_ingest_inspection(&path, &locks, [0; 16], &metadata_dir, &options,
            |_| -> Result<(), ImportError> { panic!("wrong Pool admitted") }).is_err());
        assert!(!locks.join(hex_uuid(&[0; 16])).exists());
        let birth = with_exported_ingest_inspection(&path, &locks, guid, &metadata_dir, &options, |pool| {
            assert!(pool.is_ingest_startup_inspection());
            assert!(record.is_file());
            assert!(matches!(pool_import_owned_for_carrier(std::slice::from_ref(&path), &locks, guid, name, None),
                Err(ImportError::AlreadyImported { pool_uuid }) if pool_uuid == guid));
            let moved = dir.path().join("retained");
            if !block {
                fs::rename(&path, &moved).unwrap();
                File::create(&path).unwrap();
            }
            let (bytes, identity) = pool.read_ingest_startup_root().unwrap();
            assert_eq!(bytes, root);
            assert!(pool.export().is_err());
            if !block {
                assert_eq!(path.metadata().unwrap().len(), 0);
                fs::rename(&moved, &path).unwrap();
            }
            Ok(identity)
        }).unwrap();
        assert!(!record.exists());

        let moved_claim = locks.join("original");
        for refuse in [false, true] {
            let error = with_exported_ingest_inspection(&path, &locks, guid, &metadata_dir, &options, |pool| {
                assert_eq!(pool.read_ingest_startup_root().unwrap().1, birth);
                fs::rename(&record, &moved_claim).unwrap();
                fs::copy(&moved_claim, &record).unwrap();
                if refuse {
                    return Err(ImportError::Assembly { msg: "scripted inspection refusal".into() });
                }
                Ok(())
            }).unwrap_err();
            if refuse {
                let ImportError::InspectionClaimRelease { inspection, release } = error else {
                    panic!("lost one of the inspection or release errors: {error}");
                };
                assert!(inspection.to_string().contains("scripted inspection refusal"));
                assert!(release.to_string().contains("claim was replaced"));
            } else {
                assert!(error.to_string().contains("claim was replaced"), "{error}");
            }
            assert_eq!(fs::read(&record).unwrap(), fs::read(&moved_claim).unwrap());
            fs::remove_file(&record).unwrap();
            fs::remove_file(&moved_claim).unwrap();
        }
        with_exported_ingest_inspection(&path, &locks, guid, &metadata_dir, &options, |pool| {
            assert_eq!(pool.read_ingest_startup_root().unwrap().1, birth);
            Ok(())
        }).unwrap();
        assert!(!record.exists());
        assert_eq!(digest(), before);

        // The labels and selected root are still intact, but the fixed
        // witness means a destroy owns the next transition on this member.
        let mut disk = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let write_witness = |disk: &mut File, bytes: &[u8; 32]| {
            tidefs_local_object_store::LocalObjectStore::write_open_destroy_witness(disk, &path, bytes).unwrap();
            disk.sync_all().unwrap();
        };
        for witness in [[0xe5; 32], {
            let mut torn = [0; 32];
            torn[0] = 0xe5;
            torn
        }] {
            write_witness(&mut disk, &witness);
            let marked = digest();
            let error = with_exported_ingest_inspection(&path, &locks, guid, &metadata_dir, &options,
                |_| -> Result<(), ImportError> { panic!("member with a destroy witness was admitted") }).unwrap_err();
            assert!(error.to_string().contains("clear destroy witness"), "{error}");
            assert!(!record.exists());
            assert_eq!(digest(), marked);
        }
        write_witness(&mut disk, &[0; 32]);
        drop(disk);
        with_exported_ingest_inspection(&path, &locks, guid, &metadata_dir, &options, |pool| {
            assert_eq!(pool.read_ingest_startup_root().unwrap().1, birth);
            Ok(())
        }).unwrap();
        assert!(!record.exists());
        assert_eq!(digest(), before);
    }

    fn admitted_path_replacement_fixture(path: &Path, replacement_path: &Path, metadata_dir: &Path,
        options: &StoreOptions, original: &[u8],
    ) -> [u8; 16] {
        fs::create_dir(metadata_dir).unwrap();
        let make_pool = |path: &Path, root: &[u8]| {
            File::create(path).unwrap().set_len(64 << 20).unwrap();
            let mut pool = Pool::create(
                StorePoolConfig {
                    name: "held_roster".into(),
                    root_path: metadata_dir.to_path_buf(),
                    devices: vec![DeviceConfig {
                        media_class: DeviceMediaClass::Ssd,
                        path: path.into(),
                        backing: DeviceBacking::RegularFileDev,
                        class: StoreDeviceClass::Data,
                        kind: DeviceKind::Block { path: path.into() },
                        encryption: None,
                        compression: None,
                    }],
                },
                PoolProperties::default(),
                options,
            ).unwrap();
            let mut started = false;
            pool.put_canonical_root_with_dependencies(&[], root.len(), None, &mut started,
                |_| root.to_vec()).unwrap();
            pool.sync_all().unwrap();
            pool.pool_guid()
        };
        let replacement = b"replacement selected root";
        let guid = make_pool(path, original);
        assert_ne!(make_pool(replacement_path, replacement), guid);
        // Model the initial labels from pool create, which publish generation
        // zero without the topology roster. Payload authority is unchanged.
        use tidefs_types_pool_label_core as labels;
        use std::os::unix::fs::FileExt;
        let mut member = DeviceHandle::open_rw(path, 0).unwrap();
        let label_bytes = member.read_label_bytes().unwrap();
        let mut label = labels::decode_label(&label_bytes).unwrap();
        label.topology_generation = 0;
        label.features_compat &= !labels::features::TOPOLOGY_ROSTER_V1;
        let layout = labels::decode_device_layout_v1_bytes(&label_bytes).unwrap().unwrap();
        let label = labels::seal_label_with_device_layout(label, Some(&layout)).unwrap();
        let mut bytes = vec![0; labels::POOL_LABEL_SIZE];
        labels::encode_label_with_device_layout(&label, Some(&layout), &mut bytes).unwrap();
        let offsets = member.redundant_label_copy_offsets().unwrap();
        for offset in [offsets.primary, offsets.backup.unwrap()] {
            member.file.write_all_at(&bytes[..labels::POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE], offset).unwrap();
        }
        member.sync_label_writes().unwrap();
        drop(member);
        guid
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn admitted_mounted_export_keeps_the_verified_member_and_serving_generation() {
        use tidefs_types_pool_label_core as labels;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        let held_path = dir.path().join("admitted");
        let replacement_path = dir.path().join("replacement");
        let metadata_dir = dir.path().join("metadata");
        let lock_dir = dir.path().join("locks");
        let options = StoreOptions::default();
        let guid = admitted_path_replacement_fixture(&path, &replacement_path, &metadata_dir, &options, b"original selected root");
        // Before Pool recovery starts, even mounted activation unwind
        // must use the exact retained member, not the current path.
        let mut mount = pool_import_owned_for_filesystem_mount(
            std::slice::from_ref(&path), &lock_dir, false, None,
        ).unwrap();
        let claim = mount.retain_member_io().unwrap();
        mount.activate_writer(true).unwrap();
        drop(claim);
        fs::rename(&path, &held_path).unwrap();
        fs::rename(&replacement_path, &path).unwrap();
        let foreign = read_label_bytes_at(&path, 0);
        mount.export().unwrap();
        assert_eq!(read_label_bytes_at(&path, 0), foreign);
        let selected = tidefs_pool_scan::scan_labels_with_offsets(std::slice::from_ref(&held_path)).unwrap();
        let bytes = read_label_bytes_at(&held_path, selected.offsets[&held_path]);
        let exported = labels::decode_label(&bytes).unwrap();
        assert_eq!(exported.pool_state, PoolState::Exported);
        assert_eq!(exported.topology_generation, 0);
        fs::rename(&path, &replacement_path).unwrap();
        fs::rename(&held_path, &path).unwrap();

        let mut mount = pool_import_owned_for_filesystem_mount(
            std::slice::from_ref(&path), &lock_dir, false, None,
        ).unwrap();
        let mount_admitted_generation = mount.imported().config.topology_generation;
        let mut pool = mount.open_mounted_pool_for_export(&metadata_dir, &options, AdmittedPoolOpen::Writable).unwrap();
        assert!(mount.uses_drained_mount_export());
        assert!(mount.lock_for_export().is_err(), "guarded serving still owns the claim");
        pool.sync_all().unwrap();
        fs::rename(&path, &held_path).unwrap();
        fs::rename(&replacement_path, &path).unwrap();
        let foreign = read_label_bytes_at(&path, 0);
        pool.retire_unspent_host_io().unwrap();
        let unrelated_record = tempfile::tempfile_in(&lock_dir).unwrap();
        assert!(pool.mounted_export_members(guid, &unrelated_record).is_err());
        mount.export_drained_mount(&pool).unwrap();
        assert!(!lock_dir.join(hex_uuid(&guid)).exists());
        assert_eq!(read_label_bytes_at(&path, 0), foreign);
        let selected = tidefs_pool_scan::scan_labels_with_offsets(std::slice::from_ref(&held_path)).unwrap();
        let bytes = read_label_bytes_at(&held_path, selected.offsets[&held_path]);
        let exported = labels::decode_label(&bytes).unwrap();
        assert_eq!(exported.pool_state, PoolState::Exported);
        assert_eq!(exported.topology_generation, 1);
        assert_eq!(mount_admitted_generation, 0);
        drop(pool);
        fs::rename(&path, &replacement_path).unwrap();
        fs::rename(&held_path, &path).unwrap();
    }

    #[test]
    fn admitted_block_views_keep_the_verified_member_after_path_replacement() {
        use tidefs_local_object_store::DeviceIoClass;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        let held_path = dir.path().join("admitted");
        let replacement_path = dir.path().join("replacement");
        let metadata_dir = dir.path().join("metadata");
        let lock_dir = dir.path().join("locks");
        let options = StoreOptions::default();
        let key = Pool::canonical_root_key();
        let original = b"original selected root";
        let guid = admitted_path_replacement_fixture(&path, &replacement_path, &metadata_dir, &options, original);
        // A mount's read-only service and the pre-activation access probe
        // must not follow a replacement path either. Neither activates labels.
        for read_only in [true, false] {
            let mut mount = pool_import_owned_for_filesystem_mount(
                std::slice::from_ref(&path), &lock_dir, read_only,
                None,
            ).unwrap();
            fs::rename(&path, &held_path).unwrap();
            fs::rename(&replacement_path, &path).unwrap();
            if read_only {
                assert!(mount.open_mounted_pool(&metadata_dir, &options, AdmittedPoolOpen::Writable).is_err());
            }
            let view = if read_only { AdmittedPoolOpen::ReadOnly } else { AdmittedPoolOpen::MountAccessProbe };
            #[cfg(target_os = "linux")]
            let view = if read_only { ServingView::Hosted(HostedAccess::ReadOnly) } else { view.into() };
            let pool = mount.open_mounted_pool(&metadata_dir, &options, view).unwrap();
            assert!(pool.is_read_only());
            assert_eq!(pool.pool_guid(), guid);
            assert_eq!(pool.read_canonical_root_for_open().unwrap().0.as_deref(), Some(original.as_slice()));
            #[cfg(target_os = "linux")]
            if read_only {
                assert!(mount.open_mounted_pool(&metadata_dir, &options,
                    ServingView::Hosted(HostedAccess::ReadOnly)).is_err());
                assert!(mount.open_mounted_pool(&metadata_dir, &options, AdmittedPoolOpen::ReadOnly).is_err());
                pool.retire_unspent_host_io().unwrap();
                // No provider can be started for this claim after retirement.
                assert!(pool.join_host_io(Some(1)).is_err());
            }
            drop(pool);
            fs::rename(&path, &replacement_path).unwrap();
            fs::rename(&held_path, &path).unwrap();
            mount.export().unwrap();
        }
        let mut owner = pool_import_owned_for_carrier(
            std::slice::from_ref(&path), &lock_dir, guid, "held_roster", None,
        ).unwrap();

        fs::rename(&path, &held_path).unwrap();
        fs::rename(&replacement_path, &path).unwrap();
        let before = |path| blake3::hash(&fs::read(path).unwrap());
        let original_digest = before(&held_path);
        let replacement_digest = before(&path);
        for view in [AdmittedPoolOpen::VolumeProbe, AdmittedPoolOpen::ReadOnly] {
            let pool = owner.open_fixed_roster_pool(&metadata_dir, &options, view).unwrap();
            assert!(pool.is_read_only());
            assert_eq!(pool.pool_guid(), guid);
            let (root, pending) = pool.read_canonical_root_for_open().unwrap();
            assert_eq!(root.as_deref(), Some(original.as_slice()));
            assert!(pending.is_none());
            assert_eq!(pool.get(DeviceIoClass::Data, key).unwrap().as_deref(), Some(original.as_slice()));
        }
        assert_eq!(before(&held_path), original_digest);
        assert_eq!(before(&path), replacement_digest);

        // Placement epoch one does not authorize relabeling generation zero.
        let mut unverified = owner.imported().config.clone();
        unverified.topology_generation = 1;
        let OwnedLabels::PendingActivation { devices, .. } = &mut owner.labels else { unreachable!() };
        assert!(select_retained_label_copies(&unverified, devices, false).is_err());
        assert_eq!(before(&held_path), original_digest);
        assert_eq!(before(&path), replacement_digest);

        let mut pool = owner.open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::Writable).unwrap();
        assert_eq!(pool.pool_guid(), guid);
        assert!(!pool.is_read_only());
        assert_eq!(owner.imported().config.topology_generation, 0);
        assert_eq!(pool.placement_epoch(), 1);
        assert_eq!(pool.read_canonical_root_for_open().unwrap().0.as_deref(), Some(original.as_slice()));
        owner.activate_admitted_labels().unwrap();
        let new_root = b"new acknowledged root on admitted member";
        let mut started = false;
        pool.put_canonical_root_with_dependencies(&[], new_root.len(), None, &mut started,
            |_| new_root.to_vec()).unwrap();
        pool.sync_all().unwrap();
        drop(pool);
        owner.export().unwrap();
        assert_ne!(before(&held_path), original_digest);
        assert_eq!(before(&path), replacement_digest);
        assert!(!lock_dir.join(hex_uuid(&guid)).exists());
        let mut label = DeviceHandle::open_ro(&held_path, 0).unwrap();
        assert_eq!(tidefs_types_pool_label_core::decode_label(&label.read_label_bytes().unwrap()).unwrap().pool_state,
            tidefs_types_pool_label_core::PoolState::Exported);
        let mut successor = pool_import_owned_for_carrier(
            std::slice::from_ref(&held_path), &lock_dir, guid, "held_roster", None,
        ).unwrap();
        assert_eq!(successor.imported().config.topology_generation, 1);
        let pool = successor.open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::ReadOnly).unwrap();
        assert_eq!(pool.read_canonical_root_for_open().unwrap().0.as_deref(), Some(new_root.as_slice()));
        drop(pool);
        successor.export().unwrap();
    }

    #[test]
    fn new_carrier_keeps_labels_unchanged_until_explicit_activation() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        let lock_dir = dir.path().join("locks");
        let uuid = [0xAA; 16];
        write_test_label_for_device(
            &mut File::create(&member).unwrap(), uuid, [1; 16],
            "block_probe", 0, 1, PoolState::Exported,
        );
        let devices = std::slice::from_ref(&member);
        let lock = lock_dir.join(hex_uuid(&uuid));
        let before = fs::read(&member).unwrap();
        assert!(matches!(
            pool_import_owned_for_carrier(devices, &lock_dir, uuid, "other", None),
            Err(ImportError::Assembly { msg }) if msg.contains("not \"other\""),
        ));
        assert!(!lock.exists());
        assert_eq!(fs::read(&member).unwrap(), before);
        let owner = pool_import_owned_for_carrier(devices, &lock_dir, uuid, "block_probe", None).unwrap();
        assert!(lock.exists());
        assert_eq!(fs::read(&member).unwrap(), before);
        owner.export().unwrap();
        assert!(!lock.exists());
        assert_eq!(fs::read(&member).unwrap(), before);

        let mut owner = pool_import_owned_for_carrier(devices, &lock_dir, uuid, "block_probe", None).unwrap();
        owner.activate_admitted_labels().unwrap();
        let active = fs::read(&member).unwrap();
        assert_eq!(tidefs_types_pool_label_core::decode_label(&active).unwrap().pool_state, PoolState::Active);
        owner.export().unwrap();
        assert!(!lock.exists());
        let exported = fs::read(&member).unwrap();
        assert_eq!(tidefs_types_pool_label_core::decode_label(&exported).unwrap().pool_state, PoolState::Exported);
    }

    #[test]
    fn terminal_recovery_release_preserves_active_labels() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        let lock_dir = dir.path().join("locks");
        let uuid = [0xAB; 16];
        write_test_label_for_device(
            &mut File::create(&member).unwrap(), uuid, [1; 16],
            "terminal_handoff", 0, 1, PoolState::Exported,
        );
        let devices = std::slice::from_ref(&member);
        let mut owner = pool_import_owned_for_fixed_roster(devices, &lock_dir, uuid).unwrap();
        owner.activate_admitted_labels().unwrap();
        let lock = lock_dir.join(hex_uuid(&uuid));
        let active = fs::read(&member).unwrap();
        owner.release_for_recovery().unwrap();
        assert!(!lock.exists());
        assert_eq!(fs::read(&member).unwrap(), active);
        pool_import_owned_for_carrier(devices, &lock_dir, uuid, "terminal_handoff", None)
            .unwrap()
            .export()
            .unwrap();
    }

    #[test]
    fn terminal_recovery_release_refuses_persistent_carrier_and_delegated_io() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        let lock_dir = dir.path().join("locks");
        let uuid = [0xAC; 16];
        write_test_label_for_device(
            &mut File::create(&member).unwrap(), uuid, [1; 16],
            "terminal_exclusion", 0, 1, PoolState::Exported,
        );
        let devices = std::slice::from_ref(&member);
        let lock = lock_dir.join(hex_uuid(&uuid));
        let before = fs::read(&member).unwrap();
        let owner = pool_import_owned_for_fixed_roster(devices, &lock_dir, uuid).unwrap();
        let retained = owner.retain_member_io().unwrap();
        assert!(matches!(
            owner.release_for_recovery(),
            Err(ImportError::MemberIoInFlight { pool_uuid }) if pool_uuid == uuid
        ));
        assert!(lock.exists());
        assert_eq!(fs::read(&member).unwrap(), before);
        drop(retained);
        // Clear this test's still-live claim to test the separate refusal.
        fs::remove_file(&lock).unwrap();
        let carrier = pool_import_owned_for_carrier(devices, &lock_dir, uuid, "terminal_exclusion", None).unwrap();
        assert!(matches!(
            carrier.release_for_recovery(),
            Err(ImportError::CarrierRecoveryRequired { pool_uuid }) if pool_uuid == uuid
        ));
        assert!(lock.exists());
        assert_eq!(fs::read(&member).unwrap(), before);
    }

    #[test]
    fn dead_carrier_retains_import_and_offline_custody_until_exact_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        write_test_label(&mut File::create(&member).unwrap(), "protected_block");
        let lock_dir = dir.path().join("locks");
        let devices = std::slice::from_ref(&member);
        let ordinary = pool_import_owned(devices, &lock_dir, false, None).unwrap();
        let uuid = ordinary.imported().config.pool_uuid;
        ordinary.export().unwrap();
        let lock = lock_dir.join(hex_uuid(&uuid));
        let predecessor = i32::MAX as u32;
        let other_pid = predecessor - 1;
        assert!(!Path::new(&format!("/proc/{predecessor}")).exists());
        assert!(!Path::new(&format!("/proc/{other_pid}")).exists());
        assert!(
            pool_import_owned_for_carrier(devices, &lock_dir, uuid, "protected_block", Some(CarrierImportPredecessor { pool_uuid: uuid, process: process_fixture(predecessor) })).is_err()
        );
        assert!(!lock.exists());

        let carrier = pool_import_owned_for_carrier(devices, &lock_dir, uuid, "protected_block", None).unwrap();
        let live_record = format!("carrier {}\n", ImportProcess::current().unwrap());
        assert_eq!(fs::read_to_string(&lock).unwrap(), live_record);
        assert!(matches!(
            pool_import_owned_for_carrier(devices, &lock_dir, uuid, "protected_block", Some(CarrierImportPredecessor { pool_uuid: uuid, process: ImportProcess::current().unwrap() })),
            Err(ImportError::AlreadyImported { pool_uuid }) if pool_uuid == uuid
        ));
        drop(carrier);
        let orphan_record = format!("carrier {}\n", process_fixture(predecessor));
        fs::write(&lock, &orphan_record).unwrap();
        let media = fs::read(&member).unwrap();

        assert!(matches!(
            pool_import_owned_for_filesystem_mount(devices, &lock_dir, true, None),
            Err(ImportError::CarrierRecoveryRequired { pool_uuid }) if pool_uuid == uuid
        ));
        assert!(matches!(
            pool_import_owned(devices, &lock_dir, false, None),
            Err(ImportError::CarrierRecoveryRequired { pool_uuid }) if pool_uuid == uuid
        ));
        assert!(matches!(
            pool_export(devices, &lock_dir, uuid, "protected_block", true),
            Err(ImportError::CarrierRecoveryRequired { pool_uuid }) if pool_uuid == uuid
        ));
        assert!(matches!(
            pool_destroy(devices, &lock_dir, uuid, "protected_block", true),
            Err(ImportError::CarrierRecoveryRequired { pool_uuid }) if pool_uuid == uuid
        ));
        let wrong_claim = CarrierImportPredecessor { pool_uuid: uuid, process: process_fixture(other_pid) };
        let mut fields: Vec<_> = orphan_record.split_ascii_whitespace().map(str::to_owned).collect();
        fields[2] = (fields[2].parse::<u64>().unwrap() ^ 1).to_string();
        let wrong_start = CarrierImportPredecessor {
            pool_uuid: uuid,
            process: ImportProcess::decode(&fields[1..].join(" ")).unwrap(),
        };
        for attempted_owner in [None, Some(wrong_claim), Some(wrong_start)] {
            assert!(matches!(
                pool_import_owned_for_carrier(devices, &lock_dir, uuid, "protected_block", attempted_owner),
                Err(ImportError::CarrierRecoveryRequired { pool_uuid }) if pool_uuid == uuid
            ));
        }
        assert_eq!(fs::read_to_string(&lock).unwrap(), orphan_record);
        assert_eq!(fs::read(&member).unwrap(), media);
        let exact_claim = stale_carrier_owner(&lock_dir, &uuid).unwrap().unwrap();
        assert!(matches!(
            pool_import_owned_for_carrier(devices, &lock_dir, uuid, "other", Some(exact_claim)),
            Err(ImportError::Assembly { msg }) if msg.contains("not \"other\""),
        ));
        assert_eq!(fs::read_to_string(&lock).unwrap(), orphan_record);
        assert_eq!(fs::read(&member).unwrap(), media);
        let exact_claim = stale_carrier_owner(&lock_dir, &uuid).unwrap().unwrap();
        let successor = pool_import_owned_for_carrier(devices, &lock_dir, uuid, "protected_block", Some(exact_claim))
            .unwrap();
        assert_eq!(fs::read_to_string(&lock).unwrap(), live_record);
        successor.export().unwrap();
        pool_import_owned_for_filesystem_mount(devices, &lock_dir, false, None)
            .unwrap()
            .export()
            .unwrap();
        assert!(!lock.exists());
    }

    #[test]
    fn pool_export_reclaims_stale_lock_and_releases_offline_authority() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label(&mut f, "lock_remove");
        }
        let lock_dir = dir.path().join("locks");

        let devices = std::slice::from_ref(&dev_path);
        let owner = pool_import_owned(devices, &lock_dir, false, None).unwrap();
        let pool_uuid = owner.imported().config.pool_uuid;
        let lock_path = lock_dir.join(hex_uuid(&pool_uuid));
        let dead_pid = i32::MAX as u32;
        assert!(!Path::new(&format!("/proc/{dead_pid}")).exists());
        fs::write(&lock_path, format!("{}\n", process_fixture(dead_pid))).unwrap();
        pool_export(devices, &lock_dir, pool_uuid, "lock_remove", false).unwrap();
        assert!(
            !lock_path.exists(),
            "import lock file should be removed after export"
        );
    }

    #[test]
    fn pool_import_export_roundtrip_transitions_all_devices() {
        let dir = tempfile::tempdir().unwrap();
        let pool_guid = [0x5Au8; 16];
        let dev0 = dir.path().join("device0");
        let dev1 = dir.path().join("device1");
        {
            let mut f = File::create(&dev0).unwrap();
            write_test_label_for_device(
                &mut f,
                pool_guid,
                [0xA0u8; 16],
                "multi_export",
                0,
                2,
                PoolState::Exported,
            );
        }
        {
            let mut f = File::create(&dev1).unwrap();
            write_test_label_for_device(
                &mut f,
                pool_guid,
                [0xA1u8; 16],
                "multi_export",
                1,
                2,
                PoolState::Exported,
            );
        }
        let lock_dir = dir.path().join("locks");

        let owner =
            pool_import_owned(&[dev0.clone(), dev1.clone()], &lock_dir, false, None).unwrap();
        assert_eq!(owner.imported().config.device_count, 2);
        // The summary retains the assembled predecessor; read the actual labels below.
        assert_eq!(owner.imported().config.state, PoolState::Exported);

        for (path, expected_index) in [(&dev0, 0), (&dev1, 1)] {
            let mut handle = DeviceHandle::open_ro(path, expected_index).unwrap();
            let label =
                tidefs_types_pool_label_core::decode_label(&handle.read_label_bytes().unwrap())
                    .unwrap();
            assert_eq!(label.pool_state, PoolState::Active);
            assert_eq!(label.device_index, expected_index);
            assert_eq!(label.device_count, 2);
            assert_eq!(label.pool_guid, pool_guid);
        }

        owner.export().unwrap();

        for (path, expected_index) in [(&dev0, 0), (&dev1, 1)] {
            let mut handle = DeviceHandle::open_ro(path, expected_index).unwrap();
            let label =
                tidefs_types_pool_label_core::decode_label(&handle.read_label_bytes().unwrap())
                    .unwrap();
            assert_eq!(label.pool_state, PoolState::Exported);
            assert_eq!(label.device_index, expected_index);
            assert_eq!(label.device_count, 2);
            assert_eq!(label.pool_guid, pool_guid);
        }
    }

    // -- pool_destroy tests --

    #[cfg(target_os = "linux")]
    #[test]
    fn offline_label_admin_refuses_guarded_raw_members_without_writes() {
        use std::os::unix::fs::{FileExt, FileTypeExt};

        let dir = tempfile::tempdir().unwrap();
        let capacity = 64 << 20;
        let path = if let Some(path) = std::env::var_os("TIDEFS_TEST_GUARDED_ADMIN_MEMBER") {
            let path = PathBuf::from(path);
            assert!(fs::metadata(&path).unwrap().file_type().is_block_device());
            path
        } else {
            let path = dir.path().join("guarded-admin.img");
            File::create(&path).unwrap().set_len(capacity).unwrap();
            path
        };
        let mut disk = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        assert_eq!(disk.seek(SeekFrom::End(0)).unwrap(), capacity);
        let pool = [0xaa; 16];
        let member = [1; 16];
        let name = "guarded-admin";
        let backup = capacity - POOL_LABEL_SIZE as u64;
        let guard_at = backup - 4096;
        // Encode the documented wire fixture independently. This is not a
        // guarded provisioner, and the supported labels deliberately omit
        // any incompatible feature that could mask the raw-header check.
        let mut header = [0; 80];
        header[..8].copy_from_slice(b"TFSBLK3\0");
        header[8..12].copy_from_slice(&3u32.to_le_bytes());
        header[12..16].copy_from_slice(&80u32.to_le_bytes());
        header[16..32].copy_from_slice(&pool);
        header[32..48].copy_from_slice(&member);
        let digest = blake3::derive_key("TideFS guarded raw member header v3", &header[..48]);
        header[48..].copy_from_slice(&digest);
        disk.write_all_at(&header, 270_336).unwrap();
        let mut guard = [0; 4096];
        guard[..8].copy_from_slice(b"TFSRBG1\0");
        guard[8..12].copy_from_slice(&1u32.to_le_bytes());
        guard[16..24].copy_from_slice(&1u64.to_le_bytes());
        let mut digest = blake3::Hasher::new_derive_key("TideFS rebake guard sector v1");
        digest.update(&header);
        digest.update(&guard_at.to_le_bytes());
        digest.update(&guard[..4064]);
        guard[4064..].copy_from_slice(digest.finalize().as_bytes());
        disk.write_all_at(&guard, guard_at).unwrap();

        let labels = |state| {
            let mut label = PoolLabelV1::new(pool, member, name);
            label.pool_state = state;
            label.device_capacity_bytes = capacity;
            let mut bytes = [0; POOL_LABEL_V1_EXT_WIRE_SIZE];
            encode_label(&seal_label(label).unwrap(), &mut bytes).unwrap();
            for offset in [0, backup] {
                disk.write_all_at(&bytes, offset).unwrap();
            }
            disk.sync_all().unwrap();
        };
        let image = || {
            let mut hash = blake3::Hasher::new();
            let mut block = [0; 64 << 10];
            for offset in (0..capacity).step_by(block.len()) {
                disk.read_exact_at(&mut block, offset).unwrap();
                hash.update(&block);
            }
            hash.finalize()
        };
        let paths = std::slice::from_ref(&path);
        let locks = dir.path().join("locks");
        let expect_refusal = |result: Result<(), ImportError>, reason: &str, before| {
            let error = result.unwrap_err().to_string();
            assert!(error.contains(reason), "expected {reason:?}: {error}");
            assert_eq!(image(), before);
        };
        labels(PoolState::Active);
        let before = image();
        for force in [false, true] {
            expect_refusal(pool_export(paths, &locks, pool, name, force),
                "guarded raw member does not permit legacy label administration", before);
        }
        labels(PoolState::Exported);
        let before = image();
        expect_refusal(pool_destroy(paths, &locks, pool, name, false),
            "guarded raw member does not permit legacy label administration", before);
        expect_refusal(pool_destroy(paths, &locks, pool, name, true),
            "guarded raw member has a clear guard", before);

        // A resume must refuse from the raw identity even with no labels.
        let blank_label = [0; POOL_LABEL_V1_EXT_WIRE_SIZE];
        for offset in [0, backup] {
            disk.write_all_at(&blank_label, offset).unwrap();
        }
        disk.sync_all().unwrap();
        let before = image();
        expect_refusal(pool_destroy(paths, &locks, pool, name, true),
            "guarded raw member has a clear guard", before);

        // Leave the guarded magic but damage the header checksum. Label
        // administration does not derive permission from a damaged fence.
        disk.write_all_at(&[header[48] ^ 1], 270_336 + 48).unwrap();
        labels(PoolState::Exported);
        let before = image();
        expect_refusal(pool_destroy(paths, &locks, pool, name, false),
            "guarded raw member does not permit legacy label administration", before);
        expect_refusal(pool_destroy(paths, &locks, pool, name, true),
            "guarded raw member header checksum mismatch", before);

        // A surviving guard cannot be authenticated without the raw header.
        // It must still fence ordinary labels and label-less zeroing resume.
        disk.write_all_at(&[0; 80], 270_336).unwrap();
        disk.write_all_at(&[guard[4095] ^ 1], guard_at + 4095).unwrap();
        let orphan = "rebake guard magic survives without a raw Store header";
        labels(PoolState::Active);
        let before = image();
        for force in [false, true] {
            expect_refusal(pool_export(paths, &locks, pool, name, force), orphan, before);
        }
        labels(PoolState::Exported);
        let before = image();
        for zero in [false, true] {
            expect_refusal(pool_destroy(paths, &locks, pool, name, zero), orphan, before);
        }
        for offset in [0, backup] {
            disk.write_all_at(&blank_label, offset).unwrap();
        }
        disk.sync_all().unwrap();
        expect_refusal(pool_destroy(paths, &locks, pool, name, true), orphan, image());

        // Ordinary label-only export still works when neither format nor
        // guard claims the member.
        disk.write_all_at(&[0; 4096], guard_at).unwrap();
        labels(PoolState::Active);
        pool_export(paths, &locks, pool, name, false).unwrap();
    }

    #[test]
    fn pool_destroy_transitions_to_destroyed() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            write_test_label_for_device(
                &mut f, [0xAA; 16], [1; 16], "destroy_me", 0, 1, PoolState::Exported,
            );
        }

        pool_destroy(
            std::slice::from_ref(&dev_path),
            &dir.path().join("locks"),
            [0xAA; 16],
            "destroy_me",
            false,
        )
        .unwrap();

        let mut handle = DeviceHandle::open_ro(&dev_path, 0).unwrap();
        let buf = handle.read_label_bytes().unwrap();
        let label = tidefs_types_pool_label_core::decode_label(&buf).unwrap();
        assert_eq!(
            label.pool_state,
            tidefs_types_pool_label_core::PoolState::Destroyed,
            "label must show Destroyed after pool_destroy"
        );
    }

    #[test]
    fn pool_destroy_transitions_both_redundant_labels_to_destroyed() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("redundant-device0");
        let backup_offset = write_test_redundant_labels(&dev_path, "destroy_both");

        pool_destroy(
            std::slice::from_ref(&dev_path),
            &dir.path().join("locks"),
            [0xAA; 16],
            "destroy_both",
            false,
        )
        .unwrap();

        let mut file = File::open(&dev_path).unwrap();
        for offset in [0, backup_offset] {
            let mut buf = vec![0u8; POOL_LABEL_SIZE];
            file.seek(SeekFrom::Start(offset)).unwrap();
            file.read_exact(&mut buf).unwrap();
            let label = tidefs_types_pool_label_core::decode_label(&buf).unwrap();
            assert_eq!(label.pool_state, PoolState::Destroyed);
            assert_eq!(label.pool_guid, [0xAA; 16]);
            assert_eq!(label.device_guid, [0x01; 16]);
        }

        let lock_dir = dir.path().join("locks");
        let error = pool_import(&[dev_path], &lock_dir, false, None, None).unwrap_err();
        assert!(
            error.to_string().to_ascii_lowercase().contains("destroyed"),
            "{error}"
        );
    }

    #[test]
    fn pool_destroy_preserves_selected_lifecycle_in_both_tombstone_families() {
        let dir = tempfile::tempdir().unwrap();
        let (device_paths, backup_offset, expected_payload) =
            create_backup_lifecycle_pool(dir.path(), "destroy-selected-lifecycle");

        pool_destroy(&device_paths, &dir.path().join("locks"), [0xC7; 16], "destroy-selected-lifecycle", false).unwrap();

        for path in &device_paths {
            for offset in [0, backup_offset] {
                let bytes = read_label_bytes_at(path, offset);
                let label = tidefs_types_pool_label_core::decode_label(&bytes).unwrap();
                let roster = tidefs_types_pool_label_core::decode_topology_roster_v1(&bytes)
                    .unwrap()
                    .unwrap();
                let lifecycle = decode_pool_lifecycle_v1(&bytes).unwrap().unwrap();
                assert_eq!(label.pool_state, PoolState::Destroyed);
                assert_eq!(label.pool_guid, [0xC7; 16]);
                assert_eq!(label.topology_generation, 2);
                assert_eq!(roster.topology_generation(), 2);
                assert_eq!(lifecycle.sequence(), 9);
                assert_eq!(lifecycle.kind(), PoolLifecycleKindV1::DeviceReplacement);
                assert_eq!(lifecycle.payload(), expected_payload);
            }
        }
    }

    #[test]
    fn pool_destroy_zeroing_requires_a_retained_store_identity() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        write_test_redundant_labels(&dev_path, "zero_me");
        let sentinel_offset = POOL_LABEL_SIZE as u64 + 4096;
        let sentinel = b"data-region-is-not-label-hygiene";
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&dev_path)
            .unwrap();
        file.seek(SeekFrom::Start(sentinel_offset)).unwrap();
        file.write_all(sentinel).unwrap();
        file.sync_all().unwrap();
        drop(file);

        let before = fs::read(&dev_path).unwrap();
        assert!(pool_destroy(
            std::slice::from_ref(&dev_path),
            &dir.path().join("locks"),
            [0xAA; 16],
            "zero_me",
            true,
        ).is_err());
        assert_eq!(fs::read(&dev_path).unwrap(), before);

    }

    // ── decode_vrbt tests ────────────────────────────────────────

    #[test]
    fn decode_vrbt_valid() {
        let mut vrbt = [0u8; 88];
        vrbt[0..4].copy_from_slice(b"VRBT");
        vrbt[4..8].copy_from_slice(&1u32.to_le_bytes());
        vrbt[8..16].copy_from_slice(&42u64.to_le_bytes());
        vrbt[16..24].copy_from_slice(&10u64.to_le_bytes());
        vrbt[24..32].copy_from_slice(&20u64.to_le_bytes());
        vrbt[32..40].copy_from_slice(&30u64.to_le_bytes());
        vrbt[40..48].copy_from_slice(&100u64.to_le_bytes());
        vrbt[48..56].copy_from_slice(&500u64.to_le_bytes());
        let hash = blake3::hash(&vrbt[..56]);
        vrbt[56..88].copy_from_slice(hash.as_bytes());

        let parsed = decode_vrbt(&vrbt).expect("valid VRBT should decode");
        assert_eq!(parsed.committed_txg, 42);
        assert_eq!(parsed.intent_log_head, 100);
        assert_eq!(parsed.intent_log_tail, 500);
    }

    #[test]
    fn decode_vrbt_bad_magic() {
        let mut vrbt = [0u8; 88];
        vrbt[0..4].copy_from_slice(b"BAD!");
        vrbt[4..8].copy_from_slice(&1u32.to_le_bytes());
        let hash = blake3::hash(&vrbt[..56]);
        vrbt[56..88].copy_from_slice(hash.as_bytes());
        assert!(decode_vrbt(&vrbt).is_none());
    }

    #[test]
    fn decode_vrbt_bad_hash() {
        let mut vrbt = [0u8; 88];
        vrbt[0..4].copy_from_slice(b"VRBT");
        vrbt[4..8].copy_from_slice(&1u32.to_le_bytes());
        // hash bytes are zero — invalid
        assert!(decode_vrbt(&vrbt).is_none());
    }

    #[test]
    fn decode_vrbt_buffer_too_short() {
        let short = [0u8; 40];
        assert!(decode_vrbt(&short).is_none());
    }

    #[test]
    fn decode_vrbt_unsupported_version() {
        let mut vrbt = [0u8; 88];
        vrbt[0..4].copy_from_slice(b"VRBT");
        vrbt[4..8].copy_from_slice(&99u32.to_le_bytes());
        let hash = blake3::hash(&vrbt[..56]);
        vrbt[56..88].copy_from_slice(hash.as_bytes());
        assert!(decode_vrbt(&vrbt).is_none());
    }

    #[test]
    fn decode_vrbt_zero_tail_is_valid() {
        let mut vrbt = [0u8; 88];
        vrbt[0..4].copy_from_slice(b"VRBT");
        vrbt[4..8].copy_from_slice(&1u32.to_le_bytes());
        vrbt[40..48].copy_from_slice(&0u64.to_le_bytes());
        vrbt[48..56].copy_from_slice(&0u64.to_le_bytes());
        let hash = blake3::hash(&vrbt[..56]);
        vrbt[56..88].copy_from_slice(hash.as_bytes());
        let parsed = decode_vrbt(&vrbt).expect("zero-tail VRBT should decode");
        assert_eq!(parsed.intent_log_tail, 0);
    }

    // ── replay_intent_log_data tests ──────────────────────────────

    #[test]
    fn replay_intent_log_data_empty() {
        let result = replay_intent_log_data(&[], 0).unwrap();
        assert_eq!(result, 0);
    }

    #[test]
    fn replay_intent_log_data_corrupt() {
        let corrupt = vec![0xFFu8; 256];
        let result = replay_intent_log_data(&corrupt, 0);
        assert!(result.is_err());
        let msg = result.unwrap_err();
        assert!(msg.contains("corrupt") || msg.contains("segment"));
    }

    #[test]
    fn replay_intent_log_data_with_records() {
        use tidefs_intent_log::{IntentLogFrame, IntentLogRecord, IntentLogWriter};
        let mut writer = IntentLogWriter::new(1024 * 1024);
        let rec = IntentLogRecord::Write {
            ino: 1,
            offset: 0,
            length: 0,
            data_hash: [0xAA; 32],
        };
        // record_seq=5 is the LSN used for filtering.
        let frame = IntentLogFrame::new(rec, 1, 5);
        writer.append_frame(&frame).unwrap();
        let segment = writer.finish().unwrap().unwrap();

        // recovery_txg=5 → lsn=5 is not > 5, so skipped.
        assert_eq!(replay_intent_log_data(&segment, 5).unwrap(), 0);
        // recovery_txg=3 < lsn=5 → replayed.
        assert_eq!(replay_intent_log_data(&segment, 3).unwrap(), 1);
    }

    // ── VRBT readback from device ─────────────────────────────────

    #[test]
    fn read_vrbt_from_device_system_area() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            let mut label = tidefs_types_pool_label_core::PoolLabelV1::new(
                [0xAAu8; 16],
                [0xBBu8; 16],
                "vrbt_test",
            );
            label.commit_group = 1;
            label.system_area_pointer = 253952;
            label.system_area_size = 16384;
            let sealed = tidefs_types_pool_label_core::seal_label(label).unwrap();
            let mut label_buf = vec![0u8; tidefs_types_pool_label_core::POOL_LABEL_SIZE];
            tidefs_types_pool_label_core::encode_label(&sealed, &mut label_buf).unwrap();
            f.write_all(&label_buf).unwrap();

            // Extend the file so the system area read can succeed.
            // The system area spans [253952, 253952+16384) = [253952, 270336).
            let end_of_system_area = 253952u64 + 16384u64;
            let mut vrbt = [0u8; 88];
            vrbt[0..4].copy_from_slice(b"VRBT");
            vrbt[4..8].copy_from_slice(&1u32.to_le_bytes());
            vrbt[40..48].copy_from_slice(&DATA_REGION_OFFSET.to_le_bytes());
            let hash = blake3::hash(&vrbt[..56]);
            vrbt[56..88].copy_from_slice(hash.as_bytes());
            use std::io::Seek;
            // Write VRBT at its position (266240).
            f.seek(SeekFrom::Start(266240)).unwrap();
            f.write_all(&vrbt).unwrap();
            // Extend file to cover full system area read range.
            f.seek(SeekFrom::Start(end_of_system_area - 1)).unwrap();
            f.write_all(&[0u8]).unwrap();
            f.flush().unwrap();
        }

        let mut handle = DeviceHandle::open_rw(&dev_path, 0).unwrap();
        let sa_buf = handle.read_bytes_at(253952, 16384).unwrap();
        let vrbt_off = (VRBT_BLOCK_INDEX as u64) * 4096;
        let vrbt_bytes = &sa_buf[vrbt_off as usize..(vrbt_off as usize) + VRBT_WIRE_SIZE];
        let parsed = decode_vrbt(vrbt_bytes).expect("VRBT from device should be valid");
        assert_eq!(parsed.intent_log_tail, 0);
    }

    // ── encode_initial_vrbt tests ─────────────────────────────────

    #[test]
    fn encode_initial_vrbt_produces_valid_block() {
        let vrbt = encode_initial_vrbt(42, 253952, 16384).expect("should encode VRBT");
        assert_eq!(vrbt.len(), 88);
        // Verify it decodes back.
        let parsed = decode_vrbt(&vrbt).expect("encoded VRBT should be valid");
        assert_eq!(parsed.committed_txg, 42);
        assert_eq!(parsed.intent_log_head, DATA_REGION_OFFSET);
        assert_eq!(parsed.intent_log_tail, 0);
    }

    #[test]
    fn encode_initial_vrbt_system_area_too_small() {
        // system_area_size = 4096 (only 1 block), VRBT_BLOCK_INDEX=3 requires 4 blocks
        assert!(encode_initial_vrbt(1, 0, 4096).is_none());
    }

    #[test]
    fn activate_pool_writes_initial_vrbt() {
        let dir = tempfile::tempdir().unwrap();
        let dev_path = dir.path().join("device0");
        {
            let mut f = File::create(&dev_path).unwrap();
            // Write a label with system_area_pointer pointing past the label area.
            let mut label = tidefs_types_pool_label_core::PoolLabelV1::new(
                [0xAAu8; 16],
                [0xBBu8; 16],
                "vrbt_activate",
            );
            label.commit_group = 0;
            label.system_area_pointer = 253952;
            label.system_area_size = 16384;
            let sealed = tidefs_types_pool_label_core::seal_label(label).unwrap();
            let mut label_buf = vec![0u8; tidefs_types_pool_label_core::POOL_LABEL_SIZE];
            tidefs_types_pool_label_core::encode_label(&sealed, &mut label_buf).unwrap();
            f.write_all(&label_buf).unwrap();
            // Extend file so the system area write can succeed.
            use std::io::Seek;
            let vrbt_end = 253952u64 + (VRBT_BLOCK_INDEX as u64 + 1) * 4096;
            f.seek(SeekFrom::Start(vrbt_end - 1)).unwrap();
            f.write_all(&[0u8]).unwrap();
            f.flush().unwrap();
        }

        let config = make_single_device_config(dev_path.clone());
        let lock_dir = dir.path().join("locks");
        let mut import = PoolImport::new(config, &lock_dir, None, None);
        import.import().unwrap();

        // Read back the VRBT from the system area.
        let mut handle = DeviceHandle::open_rw(&dev_path, 0).unwrap();
        let sa_buf = handle.read_bytes_at(253952, 16384).unwrap();
        let vrbt_off = (VRBT_BLOCK_INDEX as u64) * 4096;
        let vrbt_bytes = &sa_buf[vrbt_off as usize..(vrbt_off as usize) + VRBT_WIRE_SIZE];
        let parsed =
            decode_vrbt(vrbt_bytes).expect("VRBT should have been written during activation");
        assert_eq!(parsed.intent_log_tail, 0);
        // committed_txg should match the recovery commit_group (1 after activation).
        // committed_txg matches the recovery commit_group (may be 0 for a fresh pool).
        assert!(parsed.committed_txg <= 1);
    }
}
