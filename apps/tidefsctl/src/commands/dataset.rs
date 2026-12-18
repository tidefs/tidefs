// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Filesystem and volume commands over the internal dataset catalog.
//!
//! Pool-name-only object commands must route through the runtime owner that
//! imported the pool. Explicit `--devices` are the offline/not-yet-imported
//! escape hatch; if a live owner has published an interface for those devices,
//! the command must use that owner instead of opening storage directly.

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process;

use clap::{Args, Subcommand};
use tidefs_dataset_lifecycle::{
    CatalogError, DatasetCatalog, DatasetFlags, DatasetId, DatasetType, SyncGuarantee,
};
use tidefs_dataset_properties::{self, PropertyKey, PropertySet, PropertyValue};
#[cfg(test)]
use tidefs_local_filesystem::FileSystemStatfs;
use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy};
#[cfg(test)]
use tidefs_local_object_store::PoolRedundancyPolicy;
use tidefs_local_object_store::StoreOptions;
use tidefs_pool_runtime::{PoolRuntime, VolumeDestroyResult, VolumeReclaimOutcome};
use tidefs_types_dataset_feature_flags_core::{get_feature_class, FeatureClass, FeatureName};
use tidefs_vfs_engine::{LivePoolAdminArg, LivePoolAdminArgs};

use crate::parser::{self, DatasetTarget, PropertyAssignment};

#[cfg(all(feature = "virtiofs", target_os = "linux", target_endian = "little"))]
#[path = "filesystem_guest.rs"]
mod guest;

fn feature_available_in_current_build(feature: &FeatureName) -> bool {
    let is_data_policy = matches!(
        feature.as_str(),
        "org.tidefs:compression_lz4" | "org.tidefs:compression_zstd" | "org.tidefs:dedup"
    );
    !is_data_policy || cfg!(feature = "data-policy")
}

/// Shared entrypoints for filesystem and volume datasets.
#[derive(Subcommand, Debug)]
pub enum DatasetCommand {
    /// Create a filesystem or volume
    #[command(subcommand, visible_alias = "mk")]
    Create(DatasetCreateCommand),
    /// List datasets across live pools, or in one specified pool
    #[command(visible_alias = "ls")]
    List(DatasetListArgs),
    /// Merge compatible extent-map entries in a mounted filesystem dataset
    Defrag {
        /// Filesystem name as shown by dataset list: <pool> or <pool>/<name>
        #[arg(value_name = "DATASET")]
        target: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum DatasetCreateCommand {
    /// Create a mountable filesystem
    #[command(visible_alias = "fs")]
    Filesystem(FilesystemCreateArgs),
    /// Create a block volume
    #[command(visible_alias = "vol")]
    Volume(VolumeCreateArgs),
}

/// Subcommands for the Product Contract filesystem object.
#[derive(Subcommand, Debug)]
pub enum FilesystemCommand {
    /// Serve one ordinary local filesystem to a preauthorized virtiofs peer.
    #[cfg(all(feature = "virtiofs", target_os = "linux", target_endian = "little"))]
    Guest(guest::Args),
    /// Probe one canonical member through FUSE (development only)
    ProbeCanonicalFuse(super::mount::CanonicalFuseArgs),
    #[command(hide = true)]
    ProbeSelectedRoot(super::mount::SelectedRootFixtureArgs),
    /// Mount a filesystem through the imported pool's owner
    Mount {
        #[arg(value_name = "DATASET")]
        target: String,
        /// Existing empty directory
        mountpoint: PathBuf,
        /// Select the explicitly imported kernel owner rather than userspace
        #[arg(long, value_enum, default_value_t = super::pool::ImportOwner::Userspace)]
        owner: super::pool::ImportOwner,
        #[arg(long)]
        read_only: bool,
        /// Use the native range-writes mode on a kernel-owned Pool.
        #[arg(long)]
        range_writes: bool,
        #[arg(long)]
        json: bool,
    },
    /// Unmount a filesystem without exporting the pool
    #[command(name = "umount", visible_alias = "unmount")]
    Unmount {
        #[arg(value_name = "DATASET")]
        target: String,
        #[arg(long)]
        json: bool,
    },
    /// Create a mountable filesystem in the pool-wide catalog
    #[command(visible_alias = "mk")]
    Create(FilesystemCreateArgs),
    /// List filesystems in the pool-wide catalog
    #[command(visible_alias = "ls")]
    List(DatasetListArgs),
    /// Destroy a filesystem, removing its catalog entry
    #[command(visible_alias = "rm")]
    Destroy(DatasetDestroyArgs),
    /// Rename a filesystem, preserving its stable internal identity
    Rename(DatasetRenameArgs),
    /// Enable, disable, or list filesystem feature flags through canonical authority
    SetStrategy(DatasetSetStrategyArgs),
    /// Seal a filesystem encryption key under a passphrase-derived wrapping key
    SealKey(DatasetSealKeyArgs),
    /// Enable all supported-but-not-yet-enabled filesystem features
    Upgrade(DatasetUpgradeArgs),
    /// Get a typed filesystem property value with source annotation
    Get(DatasetGetArgs),
    /// Set a typed filesystem property value with validation
    Set(DatasetSetArgs),
    /// List effective filesystem properties and read-only measurements
    ListProps(DatasetListPropsArgs),
}

/// Subcommands for the Product Contract volume object.
#[derive(Subcommand, Debug)]
pub enum VolumeCommand {
    /// Expose a volume through its live owner; stay in the foreground until detached
    #[cfg(feature = "block-volume")]
    Attach {
        /// Volume name in <pool>/<volume> form
        target: String,
        #[arg(long, default_value_t = 1)]
        nr_hw_queues: u16,
        #[arg(long, default_value_t = 64)]
        queue_depth: u16,
        #[arg(long, default_value_t = 30)]
        drain_deadline_secs: u64,
    },
    /// Drain and detach a named block volume without exporting the pool
    #[cfg(feature = "block-volume")]
    Detach { target: String },
    /// Verify the committed data of a named local volume without repairing it
    Scrub {
        /// Volume name in <pool>/<volume> form
        target: String,
        #[arg(long)]
        json: bool,
    },
    /// Create a block volume in the pool-wide catalog
    #[command(visible_alias = "mk")]
    Create(VolumeCreateArgs),
    /// List block volumes in the pool-wide catalog
    #[command(visible_alias = "ls")]
    List(DatasetListArgs),
    /// Resize one Pool-backed block volume
    Resize(DatasetResizeArgs),
    /// Destroy a volume, removing its catalog entry
    #[command(visible_alias = "rm")]
    Destroy(DatasetDestroyArgs),
    /// Rename a volume, preserving its stable internal identity
    Rename(DatasetRenameArgs),
    /// Seal a volume encryption key under a passphrase-derived wrapping key
    /// Stores the sealed DEK in the pool's keystore for later key rotation.
    SealKey(DatasetSealKeyArgs),
    /// Get a typed volume property value with source annotation
    Get(DatasetGetArgs),
    /// Set a typed volume property value with validation
    Set(DatasetSetArgs),
    /// List effective volume properties and read-only measurements
    ListProps(DatasetListPropsArgs),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DatasetTypeArg {
    Filesystem,
    Volume,
}

impl DatasetTypeArg {
    fn to_dataset_type(self) -> DatasetType {
        match self {
            Self::Filesystem => DatasetType::Filesystem,
            Self::Volume => DatasetType::Volume,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Filesystem => "filesystem",
            Self::Volume => "volume",
        }
    }

    fn command(self, operation: &str) -> &'static str {
        match (self, operation) {
            (Self::Filesystem, "list") => "filesystem list",
            (Self::Filesystem, "destroy") => "filesystem destroy",
            (Self::Filesystem, "rename") => "filesystem rename",
            (Self::Filesystem, "set-strategy") => "filesystem set-strategy",
            (Self::Filesystem, "seal-key") => "filesystem seal-key",
            (Self::Filesystem, "upgrade") => "filesystem upgrade",
            (Self::Filesystem, "get") => "filesystem get",
            (Self::Filesystem, "set") => "filesystem set",
            (Self::Filesystem, "list-props") => "filesystem list-props",
            (Self::Volume, "list") => "volume list",
            (Self::Volume, "resize") => "volume resize",
            (Self::Volume, "destroy") => "volume destroy",
            (Self::Volume, "rename") => "volume rename",
            (Self::Volume, "seal-key") => "volume seal-key",
            (Self::Volume, "get") => "volume get",
            (Self::Volume, "set") => "volume set",
            (Self::Volume, "list-props") => "volume list-props",
            _ => panic!("unsupported object command {} {operation}", self.label()),
        }
    }
}

impl std::fmt::Display for DatasetTypeArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DatasetListRow {
    pool: String,
    path: String,
    dataset_type: DatasetType,
    used_bytes: Option<u64>,
    available_bytes: Option<u64>,
    mountpoint: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct DatasetCapacityProjection {
    used_bytes: Option<u64>,
    available_bytes: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DestroyAdmission {
    child_count: usize,
    snapshot_count: usize,
    live_mount: bool,
}

impl DestroyAdmission {
    fn has_hazards(&self) -> bool {
        self.child_count > 0 || self.snapshot_count > 0 || self.live_mount
    }

    fn hazards(&self) -> Vec<String> {
        let mut hazards = Vec::new();
        if self.child_count > 0 {
            hazards.push(format!("{} child object(s)", self.child_count));
        }
        if self.snapshot_count > 0 {
            hazards.push(format!("{} snapshot(s)", self.snapshot_count));
        }
        if self.live_mount {
            hazards.push("a live mount".to_string());
        }
        hazards
    }
}

/// Arguments for `filesystem create`.
#[derive(Args, Debug)]
pub struct FilesystemCreateArgs {
    /// Filesystem target in <pool>/<name> form
    pub target: String,

    #[command(flatten)]
    canonical: CanonicalDatasetMember,

    /// Block devices for offline/not-yet-imported catalog access
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,

    /// Create the filesystem without mounting it in the live owner
    #[arg(long = "no-mount")]
    pub no_mount: bool,

    /// Initial filesystem property in key=value form
    #[arg(
        long = "property",
        value_name = "KEY=VALUE",
        conflicts_with = "canonical_member"
    )]
    pub properties: Vec<String>,

    /// Emit machine-parseable JSON
    #[arg(long = "json")]
    pub json: bool,

    /// Write-acknowledgment sync guarantee: local, remote-copy, or full-redundancy.
    /// Defaults to local (single-node safety).
    #[arg(long = "sync", default_value = "local")]
    pub sync: String,
}

/// Arguments for `volume create`.
#[derive(Args, Debug)]
pub struct VolumeCreateArgs {
    /// Explicit local pack directory for members with external pack slots; requires a pinned pool root.
    #[arg(long,requires_all=["canonical_member","expected_root_digest"])]
    authoritative_pack_dir: Option<PathBuf>,
    /// Volume target in <pool>/<name> form
    pub target: String,

    #[command(flatten)]
    canonical: CanonicalDatasetMember,

    /// Block devices for offline/not-yet-imported catalog access
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,

    /// Exact volume capacity in bytes
    #[arg(long = "size", value_name = "BYTES")]
    pub size: tidefs_vfs_engine::ByteSize,

    /// Initial volume property in key=value form
    #[arg(
        long = "property",
        value_name = "KEY=VALUE",
        conflicts_with = "canonical_member"
    )]
    pub properties: Vec<String>,

    /// Emit machine-parseable JSON
    #[arg(long = "json")]
    pub json: bool,

    /// Write-acknowledgment sync guarantee: local, remote-copy, or
    /// full-redundancy. Defaults to local (single-node safety).
    #[arg(long = "sync", default_value = "local")]
    pub sync: String,
}

#[derive(Debug)]
struct DatasetCreateArgs {
    authoritative_pack_dir: Option<PathBuf>,
    canonical: CanonicalDatasetMember,
    target: String,
    devices: Option<Vec<PathBuf>>,
    mount: bool,
    size: Option<u64>,
    properties: Vec<String>,
    json: bool,
    sync: String,
}

impl From<FilesystemCreateArgs> for DatasetCreateArgs {
    fn from(args: FilesystemCreateArgs) -> Self {
        Self {
            canonical: args.canonical,
            target: args.target,
            devices: args.devices,
            mount: !args.no_mount,
            size: None,
            authoritative_pack_dir: None,
            properties: args.properties,
            json: args.json,
            sync: args.sync,
        }
    }
}

impl From<VolumeCreateArgs> for DatasetCreateArgs {
    fn from(args: VolumeCreateArgs) -> Self {
        Self {
            canonical: args.canonical,
            target: args.target,
            devices: args.devices,
            mount: false,
            size: Some(volume_size_or_exit("volume create", args.size, args.json)),
            authoritative_pack_dir: args.authoritative_pack_dir,
            properties: args.properties,
            json: args.json,
            sync: args.sync,
        }
    }
}
/// Shared arguments for `filesystem list` and `volume list`.
#[derive(Args, Debug)]
pub struct DatasetListArgs {
    /// Pool name filter (imported-pool identity; routed through the live owner)
    #[arg(short = 'p', long = "pool", value_name = "POOL")]
    pub pool: Option<String>,

    /// Block devices for offline/not-yet-imported catalog access
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,

    /// Emit machine-parseable JSON
    #[arg(long = "json")]
    pub json: bool,
}
/// `volume resize <pool>/<volume> --size <bytes> [--devices <dev>...]`
#[derive(Args, Debug)]
pub struct DatasetResizeArgs {
    /// Volume target in <pool>/<name> form
    pub target: String,

    #[command(flatten)]
    canonical: CanonicalDatasetMember,

    /// New exact committed capacity in bytes
    #[arg(long = "size", value_name = "BYTES")]
    pub size: tidefs_vfs_engine::ByteSize,

    /// Block devices for offline/not-yet-imported volume access
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,

    /// Emit machine-parseable JSON
    #[arg(long = "json")]
    pub json: bool,
}
/// Shared arguments for filesystem and volume rename.
#[derive(Args, Debug)]
pub struct DatasetRenameArgs {
    /// Current dataset in <pool>/<name> form
    #[arg(value_name = "SOURCE")]
    pub source: String,

    /// New dataset name in <pool>/<name> form, in the same pool
    #[arg(value_name = "DESTINATION")]
    pub destination: String,

    /// Block devices for offline/not-yet-imported catalog access
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,
}
/// Shared arguments for filesystem and volume destroy.
#[derive(Args, Debug)]
pub struct DatasetDestroyArgs {
    /// Object target in <pool>/<name> form
    pub target: String,

    /// Block devices for offline/not-yet-imported catalog access
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,

    /// Request force where supported; does not bypass filesystem destroy prerequisites
    #[arg(long = "force")]
    pub force: bool,

    /// Emit machine-parseable JSON
    #[arg(long = "json")]
    pub json: bool,
}
/// `filesystem set-strategy <dataset> [--devices <dev>...]`.
#[derive(Args, Debug)]
pub struct DatasetSetStrategyArgs {
    /// Filesystem in <pool> or <pool>/<name> form
    #[arg(value_name = "DATASET")]
    pub target: String,

    /// Block devices for offline/not-yet-imported catalog access
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,

    /// Comma-separated features to enable (e.g. "org.tidefs:compression_zstd")
    #[arg(long = "enable", value_delimiter = ',')]
    pub enable: Vec<String>,

    /// Comma-separated features to disable (e.g. "org.tidefs:compression_lz4")
    #[arg(long = "disable", value_delimiter = ',')]
    pub disable: Vec<String>,

    /// List currently enabled feature flags
    #[arg(long = "list")]
    pub list: bool,

    /// Feature compatibility class (compat, ro_compat, incompat)
    #[arg(long = "class", default_value = "auto")]
    pub class: String,
}

/// Shared arguments for filesystem and volume key sealing.
#[derive(Args, Debug)]
pub struct DatasetSealKeyArgs {
    /// Dataset in <pool>/<name> form (or just <pool> for a root filesystem)
    #[arg(value_name = "DATASET")]
    pub target: String,

    /// Identify the live Pool owner from its member devices
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,

    /// Passphrase for deriving the pool wrapping key
    #[arg(long = "passphrase", short = 'P')]
    pub passphrase: String,
}
/// `pool rotate-key <pool> [--devices <dev>...]`.
#[derive(Args, Debug)]
pub struct PoolRotateKeyArgs {
    /// Pool name (imported-pool identity; routed through the live owner)
    pub pool: String,

    /// Identify the live Pool owner from its member devices
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,

    /// Current passphrase (must match existing sealed DEKs)
    #[arg(long = "old-passphrase", short = 'o')]
    pub old_passphrase: String,

    /// Salt used when the keys were originally sealed (hex-encoded, 32 chars)
    #[arg(long = "old-salt")]
    pub old_salt: String,

    /// New passphrase for the rotated wrapping key
    #[arg(long = "new-passphrase", short = 'n')]
    pub new_passphrase: String,
}

/// `filesystem upgrade <dataset> [--devices <dev>...]`
///
/// Enables all canonical V1 features that are not yet enabled on the filesystem.
/// Uses the upgrade table ([`tidefs_dataset_feature_flags::SupportedFeaturesV1`])
/// to determine which features the current software version supports, then
/// enables each supported-but-not-yet-enabled feature with prerequisite checking.
#[derive(Args, Debug)]
pub struct DatasetUpgradeArgs {
    /// Filesystem in <pool> or <pool>/<name> form
    #[arg(value_name = "DATASET")]
    pub target: String,

    /// Block devices for offline/not-yet-imported catalog access
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,
}

/// Shared arguments for filesystem and volume property reads.
#[derive(Args, Debug)]
pub struct DatasetGetArgs {
    /// Dataset in <pool>/<name> form (or just <pool> for a root filesystem)
    #[arg(value_name = "DATASET")]
    pub target: String,

    /// Property name or `all` (e.g. "access.readonly", "space.used")
    pub property: String,

    /// Block devices for offline/not-yet-imported property access
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,

    /// Emit machine-parseable JSON
    #[arg(long = "json")]
    pub json: bool,
}

/// Shared arguments for filesystem and volume property writes.
#[derive(Args, Debug)]
pub struct DatasetSetArgs {
    /// Dataset in <pool>/<name> form (or just <pool> for a root filesystem)
    #[arg(value_name = "DATASET")]
    pub target: String,

    /// Property assignment in key=value form (e.g. "access.readonly=on")
    pub assignment: String,

    /// Block devices for offline/not-yet-imported property access
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,

    /// Emit machine-parseable JSON
    #[arg(long = "json")]
    pub json: bool,
}
/// Shared arguments for filesystem and volume property listing.
#[derive(Args, Debug)]
pub struct DatasetListPropsArgs {
    /// Dataset in <pool>/<name> form (or just <pool> for a root filesystem)
    #[arg(value_name = "DATASET")]
    pub target: String,

    /// Block devices for offline/not-yet-imported property access
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,

    /// Filter properties by family (e.g. "access", "layout", "integrity")
    #[arg(long = "family", short = 'f')]
    pub family: Option<String>,
}

/// Dispatch a common dataset command.
pub fn handle_dataset(cmd: DatasetCommand) {
    match cmd {
        DatasetCommand::Create(DatasetCreateCommand::Filesystem(args)) => handle_create(
            args.into(),
            DatasetTypeArg::Filesystem,
            "dataset create filesystem",
        ),
        DatasetCommand::Create(DatasetCreateCommand::Volume(args)) => {
            handle_create(args.into(), DatasetTypeArg::Volume, "dataset create volume")
        }
        DatasetCommand::List(args) => handle_list(args, None),
        DatasetCommand::Defrag { target } => {
            let _guard = super::authz::require_local_only("dataset defrag");
            let target =
                parse_target_or_exit(&target, "dataset defrag", false, DatasetTypeArg::Filesystem);
            let args = super::live_owner::live_admin_args([(
                "name",
                LivePoolAdminArg::String(target.dataset),
            )]);
            super::live_owner::route_unique_reachable_owner_with_format_and_args(
                "dataset",
                "defrag",
                &target.pool,
                false,
                args,
            );
        }
    }
}

fn route_filesystem_mount(
    operation: &str,
    target: &str,
    json: bool,
    options: impl IntoIterator<Item = (&'static str, LivePoolAdminArg)>,
) -> ! {
    let _guard = super::authz::require_local_only(match operation {
        "mount" => "filesystem mount",
        "unmount" => "filesystem umount",
        _ => unreachable!("filesystem carrier operation"),
    });
    let target = parser::parse_filesystem_target(target).unwrap_or_else(|error| {
        exit_dataset_error(&format!("filesystem {operation}"), error, json);
    });
    let args = super::live_owner::live_admin_args(
        [("dataset", LivePoolAdminArg::String(target.dataset))]
            .into_iter()
            .chain(options),
    );
    super::live_owner::route_unique_reachable_owner_with_format_and_args(
        "filesystem", operation, &target.pool, json, args,
    )
}

/// Dispatch a Product Contract filesystem command.
pub fn handle_filesystem(cmd: FilesystemCommand) {
    match cmd {
        #[cfg(all(feature = "virtiofs", target_os = "linux", target_endian = "little"))]
        FilesystemCommand::Guest(args) => {
            let _guard = super::authz::require_local_only("filesystem guest");
            if let Err(error) = guest::run(args) {
                eprintln!("tidefsctl filesystem guest: {error}");
                process::exit(1);
            }
        }
        FilesystemCommand::ProbeCanonicalFuse(args) => super::mount::run_canonical_fuse_probe(args),
        FilesystemCommand::ProbeSelectedRoot(args) => super::mount::run_selected_root_fixture(args),
        FilesystemCommand::Mount { target, mountpoint, read_only, range_writes, json, owner } => {
            if matches!(owner, super::pool::ImportOwner::Kernel) {
                let _guard = super::authz::require_local_only("filesystem mount");
                let result = if read_only && range_writes {
                    Err(std::io::Error::other(super::kernel_pool::CONFLICTING_ACCESS_FLAGS))
                } else if read_only || range_writes {
                    super::kernel_pool::mount(&target, &mountpoint, range_writes)
                } else {
                    Err(std::io::Error::other("kernel filesystem mount requires --read-only or --range-writes"))
                };
                match result {
                    Ok(()) => {
                        if json {
                            println!("{}", serde_json::json!({"ok": true, "target": target, "owner": "kernel", "read_only": read_only}));
                        } else {
                            let mode = if read_only { "read-only" } else { "range-writes" };
                            println!("mounted {target} {mode} by kernel at {}", mountpoint.display());
                        }
                    }
                    Err(error) => {
                        if json {
                            let reason = error.to_string();
                            let report = serde_json::json!({
                                "ok": false, "target": target, "owner": "kernel", "error": reason,
                            });
                            write_dataset_stdout("filesystem mount", &report.to_string(), Some(&reason));
                        } else {
                            eprintln!("tidefsctl filesystem mount: {error}");
                        }
                        process::exit(1);
                    }
                }
                return;
            }

            if range_writes {
                exit_dataset_error(
                    "filesystem mount",
                    "--range-writes requires --owner kernel",
                    json,
                );
            }

            let path = std::path::absolute(&mountpoint).unwrap_or_else(|error| {
                exit_dataset_error(
                    "filesystem mount",
                    format!("resolve {}: {error}", mountpoint.display()),
                    json,
                );
            });
            let Some(path) = path.to_str() else {
                exit_dataset_error("filesystem mount", "mountpoint must be valid UTF-8", json);
            };
            route_filesystem_mount("mount", &target, json, [
                ("mountpoint", LivePoolAdminArg::String(path.into())),
                ("read_only", LivePoolAdminArg::Bool(read_only)),
            ]);
        }
        FilesystemCommand::Unmount { target, json } => {
            route_filesystem_mount("unmount", &target, json, []);
        }
        FilesystemCommand::Create(args) => {
            handle_create(args.into(), DatasetTypeArg::Filesystem, "filesystem create")
        }
        FilesystemCommand::List(args) => handle_list(args, Some(DatasetTypeArg::Filesystem)),
        FilesystemCommand::Destroy(args) => handle_destroy(args, DatasetTypeArg::Filesystem),
        FilesystemCommand::Rename(args) => handle_rename(args, DatasetTypeArg::Filesystem),
        FilesystemCommand::SetStrategy(args) => {
            handle_set_strategy(args, DatasetTypeArg::Filesystem)
        }
        FilesystemCommand::SealKey(args) => handle_seal_key(args, DatasetTypeArg::Filesystem),
        FilesystemCommand::Upgrade(args) => handle_upgrade(args, DatasetTypeArg::Filesystem),
        FilesystemCommand::Get(args) => handle_get(args, DatasetTypeArg::Filesystem),
        FilesystemCommand::Set(args) => handle_set(args, DatasetTypeArg::Filesystem),
        FilesystemCommand::ListProps(args) => handle_list_props(args, DatasetTypeArg::Filesystem),
    }
}

fn route_live_volume(
    raw_target: &str,
    operation: &str,
    json: bool,
    options: impl IntoIterator<Item = (&'static str, LivePoolAdminArg)>,
) -> ! {
    let target = parser::parse_dataset_target(raw_target).unwrap_or_else(|error| {
        eprintln!("tidefsctl volume {operation}: {error}");
        process::exit(1);
    });
    let args = super::live_owner::live_admin_args(
        [("volume", LivePoolAdminArg::String(target.dataset))]
            .into_iter()
            .chain(options),
    );
    super::live_owner::route_unique_reachable_owner_with_format_and_args(
        "volume", operation, &target.pool, json, args,
    )
}

/// Dispatch a Product Contract volume command.
pub fn handle_volume(cmd: VolumeCommand) {
    match cmd {
        #[cfg(feature = "block-volume")]
        VolumeCommand::Attach { target, nr_hw_queues, queue_depth, drain_deadline_secs } => {
            let _guard = super::authz::require_local_only("volume attach");
            route_live_volume(&target, "attach", false, [
                ("nr_hw_queues", LivePoolAdminArg::U64(nr_hw_queues.into())),
                ("queue_depth", LivePoolAdminArg::U64(queue_depth.into())),
                ("drain_deadline_secs", LivePoolAdminArg::U64(drain_deadline_secs)),
            ]);
        }
        #[cfg(feature = "block-volume")]
        VolumeCommand::Detach { target } => {
            let _guard = super::authz::require_local_only("volume detach");
            route_live_volume(&target, "detach", false, []);
        }
        VolumeCommand::Scrub { target, json } => route_live_volume(&target, "scrub", json, []),
        VolumeCommand::Create(args) => {
            handle_create(args.into(), DatasetTypeArg::Volume, "volume create")
        }
        VolumeCommand::List(args) => handle_list(args, Some(DatasetTypeArg::Volume)),
        VolumeCommand::Resize(args) => handle_resize(args),
        VolumeCommand::Destroy(args) => handle_destroy(args, DatasetTypeArg::Volume),
        VolumeCommand::Rename(args) => handle_rename(args, DatasetTypeArg::Volume),
        VolumeCommand::SealKey(args) => handle_seal_key(args, DatasetTypeArg::Volume),
        VolumeCommand::Get(args) => handle_get(args, DatasetTypeArg::Volume),
        VolumeCommand::Set(args) => handle_set(args, DatasetTypeArg::Volume),
        VolumeCommand::ListProps(args) => handle_list_props(args, DatasetTypeArg::Volume),
    }
}
fn route_dataset_devices<'a>(
    pool: &str,
    devices: Option<&'a [PathBuf]>,
    operation: &str,
    surface: &str,
    json: bool,
    live_args: LivePoolAdminArgs,
) -> (&'a [PathBuf], tidefs_pool_scan::PoolConfig, tidefs_pool_scan::SelectedLabels) {
    let Some(devs) = devices.filter(|devs| !devs.is_empty()) else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "dataset", operation, pool, json, live_args,
        );
    };
    let (config, selected) = scan_device_pool_config(pool, devs, surface, json);
    super::live_owner::route_or_refuse_active_for_uuid_with_lazy_args(
        "dataset",
        operation,
        pool,
        config.pool_uuid,
        config.state == tidefs_types_pool_label_core::PoolState::Active,
        json,
        || {
            // The live owner uses its own handles, not the supplied paths.
            require_reopened_dataset_members(&config, &selected, surface, json);
            live_args
        },
    );
    tidefs_pool_import::verify_live_member_geometry(&config.device_tree)
        .unwrap_or_else(|error| exit_dataset_error(surface, error.to_string(), json));
    (devs, config, selected)
}

fn require_reopened_dataset_members(
    config: &tidefs_pool_scan::PoolConfig,
    selected: &tidefs_pool_scan::SelectedLabels,
    surface: &str,
    json: bool,
) {
    tidefs_pool_import::verify_live_selected_members(config, selected)
        .unwrap_or_else(|error| exit_dataset_error(surface, error.to_string(), json));
}

fn read_dataset_properties(
    target: &DatasetTarget,
    devices: Option<&[PathBuf]>,
    operation: &str,
    object_type: DatasetTypeArg,
    selector: &str,
    json: bool,
    live_args: LivePoolAdminArgs,
) -> tidefs_local_filesystem::operator_properties::PropertyRows {
    use tidefs_pool_import::ImportError;

    let pool = &target.pool;
    let surface = object_type.command(operation);
    let (devs, config, selected) =
        route_dataset_devices(pool, devices, operation, surface, json, live_args.clone());
    let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)
        .unwrap_or_else(|error| exit_dataset_error(surface, error, json));
    let options = StoreOptions::default();
    let lock_dir = Path::new("/run/tidefs/import");
    let inspected = if object_type == DatasetTypeArg::Volume {
        tidefs_pool_import::try_with_exported_pool(
            devs,
            lock_dir,
            config.pool_uuid,
            &metadata_dir,
            &options,
            |read_only| {
                if &read_only.config().name != pool
                    || read_only.topology_status().missing_members != 0
                {
                    return Err(ImportError::Inspection {
                        msg: "offline volume properties require the complete requested Pool".into(),
                    });
                }
                let runtime = PoolRuntime::open(read_only)
                    .map_err(|error| ImportError::Inspection { msg: error.to_string() })?;
                tidefs_local_filesystem::operator_properties::volume_properties(
                    &runtime,
                    &target.dataset,
                    selector,
                    false,
                )
                .map_err(|msg| ImportError::Inspection { msg })
            },
        )
    } else {
        let root_auth_key = if json {
            super::required_root_authentication_key(surface)
                .unwrap_or_else(|error| exit_dataset_error(surface, error, true))
        } else {
            super::root_authentication_key_or_exit(surface)
        };
        tidefs_pool_import::try_with_exported_read_only_pool(
            devs,
            lock_dir,
            config.pool_uuid,
            &metadata_dir,
            &options,
            |read_only| {
                if &read_only.config().name != pool {
                    return Err(ImportError::Inspection {
                        msg: "opened member name no longer matches the requested Pool".into(),
                    });
                }
                let mut fs = LocalFileSystem::open_mounted_on_pool(
                    read_only,
                    &target.dataset,
                    options.clone(),
                    Default::default(),
                    root_auth_key,
                    RecoveryPolicy::ReadOnly,
                )
                .map_err(|error| ImportError::Inspection {
                    msg: format!(
                        "read-only filesystem '{}' open failed: {error}",
                        target.dataset
                    ),
                })?;
                fs.operator_dataset_properties(&target.dataset, selector, false)
                    .map_err(|msg| ImportError::Inspection { msg })
            },
        )
    };
    match inspected {
        Ok(rows) => rows,
        Err(ImportError::Inspection { msg }) => exit_dataset_error(surface, msg, json),
        Err(ImportError::AlreadyImported { pool_uuid }) => {
            require_reopened_dataset_members(&config, &selected, surface, json);
            super::live_owner::route_imported_with_format_and_args(
                "dataset", operation, pool, pool_uuid, json, live_args,
            )
        }
        Err(error) => exit_dataset_error(
            surface,
            format!("offline Pool inspection refused: {error}"),
            json,
        ),
    }
}

fn scan_device_pool_config(
    pool: &str,
    devices: &[PathBuf],
    surface: &str,
    json: bool,
) -> (tidefs_pool_scan::PoolConfig, tidefs_pool_scan::SelectedLabels) {
    let selected = tidefs_pool_scan::scan_labels_with_offsets(devices).unwrap_or_else(|err| {
        exit_dataset_error(surface, format!("pool label scan failed for '{pool}': {err}"), json)
    });
    let config = tidefs_pool_scan::PoolAssembler::assemble(&selected.entries, None).unwrap_or_else(|err| {
        exit_dataset_error(surface, format!("pool assembly failed for '{pool}': {err}"), json)
    });
    if config.pool_name != pool {
        exit_dataset_error(
            surface,
            format!("devices belong to pool '{}', not '{pool}'", config.pool_name),
            json,
        );
    }
    // Both direct routing and inventory fallback use the selected Pool UUID.
    // Neither live request carries the original device paths.
    if config.device_tree.leaf_count() != devices.len() {
        exit_dataset_error(surface, "every supplied device must be a selected Pool member", json);
    }
    tidefs_pool_import::verify_selected_label_features(&selected.features)
        .unwrap_or_else(|error| exit_dataset_error(surface, error.to_string(), json));
    if selected.features.incompat & tidefs_types_pool_label_core::features::ENCRYPTION_INCOMPAT != 0 {
        exit_dataset_error(surface, "ordinary dataset commands do not support device-level encryption", json);
    }
    tidefs_pool_import::verify_selected_device_layouts(&selected)
        .unwrap_or_else(|error| exit_dataset_error(surface, error.to_string(), json));
    tidefs_pool_import::verify_selected_commit_groups(&selected)
        .unwrap_or_else(|error| exit_dataset_error(surface, error.to_string(), json));
    tidefs_pool_import::verify_selected_label_feature_agreement(&selected)
        .unwrap_or_else(|error| exit_dataset_error(surface, error.to_string(), json));
    tidefs_pool_import::verify_selected_device_classes(&selected)
        .unwrap_or_else(|error| exit_dataset_error(surface, error.to_string(), json));
    tidefs_pool_import::verify_selected_pool_states(&selected)
        .unwrap_or_else(|error| exit_dataset_error(surface, error.to_string(), json));
    tidefs_pool_import::verify_selected_pool_lifecycle(&selected)
        .unwrap_or_else(|error| exit_dataset_error(surface, error.to_string(), json));
    (config, selected)
}

fn resize_exported_volume(
    target: &DatasetTarget,
    devices: &[PathBuf],
    size: u64,
    json: bool,
    live_args: LivePoolAdminArgs,
) -> Result<tidefs_pool_runtime::VolumeResizeResult, String> {
    use tidefs_local_object_store::pool::AdmittedPoolOpen;
    use tidefs_types_pool_label_core::PoolState;

    let pool = &target.pool;
    let (devices, config, selected) = route_dataset_devices(
        pool, Some(devices), "resize", "volume resize", json, live_args.clone(),
    );
    let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)?;
    let mut owner = match tidefs_pool_import::pool_import_owned_for_fixed_roster(
        devices, Path::new("/run/tidefs/import"), config.pool_uuid,
    ) {
        Ok(owner) => owner,
        Err(tidefs_pool_import::ImportError::AlreadyImported { pool_uuid }) => {
            require_reopened_dataset_members(&config, &selected, "volume resize", json);
            super::live_owner::route_imported_with_format_and_args(
                "dataset", "resize", pool, pool_uuid, json, live_args,
            )
        }
        Err(error) => return Err(format!("offline Pool import refused: {error}")),
    };
    let options = StoreOptions::default();
    let preflight = (|| {
        let admitted = &owner.imported().config;
        if &admitted.pool_name != pool || admitted.state != PoolState::Exported || !admitted.missing_indices.is_empty() {
            return Err("offline volume resize requires the complete requested exported Pool".into());
        }
        let probe = owner.open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::OfflineInspection)
            .map_err(|error| format!("read-only Pool preflight failed: {error}"))?;
        let runtime = PoolRuntime::open(probe).map_err(|error| error.to_string())?;
        let source_id = require_catalog_object_type(runtime.dataset_catalog(), &target.dataset, DatasetTypeArg::Volume)?;
        runtime.check_volume_resize(&target.dataset, size).map_err(|error| error.to_string())?;
        Ok::<_, String>(source_id)
    })();
    let source_id = match preflight {
        Ok(source_id) => source_id,
        Err(error) => return match owner.export() {
            Ok(()) => Err(error),
            Err(release) => Err(format!("{error}; release refused import claim: {release}")),
        },
    };

    let mut needs_reopen = true;
    let resized = (|| {
        let writable = owner.open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::Writable)
            .map_err(|error| format!("writable Pool open failed: {error}"))?;
        let mut runtime = PoolRuntime::open(writable).map_err(|error| error.to_string())?;
        if require_catalog_object_type(runtime.dataset_catalog(), &target.dataset, DatasetTypeArg::Volume)?
            != source_id
        {
            return Err("volume identity changed during writable recovery".into());
        }
        // Writable recovery can change the selected volume root. Refuse an
        // invalid request before the authenticated maintenance turn, then let
        // resize validate again after retirement.
        runtime
            .check_volume_resize(&target.dataset, size)
            .map_err(|error| error.to_string())?;
        owner
            .activate_admitted_labels()
            .map_err(|error| format!("activate Pool labels: {error}"))?;
        runtime
            .checkpoint_exported_named_history()
            .map_err(|error| error.to_string())?;
        let resized = runtime.resize_volume(&target.dataset, size).map_err(|error| error.to_string());
        needs_reopen = runtime.publication_requires_reopen();
        resized
    })();
    if needs_reopen {
        let error = resized.err().unwrap_or_else(|| "resize outcome is uncertain".into());
        return Err(match owner.release_for_recovery() {
            Ok(()) => format!("{error}; Pool not cleanly exported; reopen to establish the outcome"),
            Err(release) => format!("{error}; Pool not cleanly exported; claim release also failed: {release}"),
        });
    }
    finish_offline_dataset_edit(
        |result| format!(
            "volume '{}/{}' ({source_id}): size_bytes={} block_size_bytes={} generation={} resize_generation={}; resize committed",
            target.pool,
            target.dataset,
            result.geometry.capacity_bytes,
            result.geometry.block_size_bytes,
            result.generation,
            result.resize_generation,
        ),
        resized,
        owner.export_offline(),
    )
}

#[cfg(test)]
fn open_offline_pool_runtime(
    metadata_dir: &std::path::Path,
    devices: &[PathBuf],
    pool: &str,
    redundancy: PoolRedundancyPolicy,
) -> Result<PoolRuntime, String> {
    PoolRuntime::open_block_devices(
        metadata_dir,
        devices,
        pool,
        redundancy,
        &StoreOptions::default(),
    )
    .map_err(|err| format!("failed to open canonical Pool runtime: {err}"))
}

fn inspect_offline_catalog(
    pool: &str,
    devices: &[PathBuf],
    surface: &str,
    json: bool,
    live_args: LivePoolAdminArgs,
) -> DatasetCatalog {
    use tidefs_pool_import::ImportError;

    let (config, selected) = scan_device_pool_config(pool, devices, surface, json);
    let lock_dir = std::path::Path::new("/run/tidefs/import");
    let options = StoreOptions::default();
    let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)
        .unwrap_or_else(|error| exit_dataset_error(surface, error, json));
    let result = tidefs_pool_import::try_with_exported_pool(
        devices, lock_dir, config.pool_uuid, &metadata_dir, &options,
        |admitted| {
            if admitted.config().name != pool {
                return Err(ImportError::Inspection {
                    msg: "opened member name no longer matches the requested Pool".into(),
                });
            }
            PoolRuntime::open(admitted)
                .map(|runtime| runtime.dataset_catalog().clone())
                .map_err(|err| ImportError::Inspection {
                    msg: format!("read-only Pool open failed: {err}"),
                })
        },
    );
    match result {
        Ok(catalog) => catalog,
        Err(ImportError::Inspection { msg }) => exit_dataset_error(surface, msg, json),
        Err(ImportError::AlreadyImported { pool_uuid }) => {
            // The live claim prevents offline admission from opening the roster.
            require_reopened_dataset_members(&config, &selected, surface, json);
            super::live_owner::route_imported_with_format_and_args(
                "dataset", "list", pool, pool_uuid, json, live_args,
            )
        }
        Err(error) => exit_dataset_error(
            surface,
            format!("offline Pool inspection refused: {error}"),
            json,
        ),
    }
}

/// Deterministic identity for isolated catalog test fixtures.
#[cfg(test)]
fn fixture_dataset_id(name: &str) -> DatasetId {
    if name == "root" {
        return tidefs_pool_runtime::ROOT_DATASET_ID;
    }
    let mut id_bytes = [0u8; 16];
    let hash = blake3::hash(name.as_bytes());
    id_bytes.copy_from_slice(&hash.as_bytes()[..16]);
    DatasetId::from_bytes(id_bytes)
}

fn exit_dataset_error(surface: &str, message: impl Into<String>, json: bool) -> ! {
    let message = message.into();
    let operation = surface
        .rsplit_once(' ')
        .map_or(surface, |(_, operation)| operation);
    if json {
        let out = serde_json::json!({
            "ok": false,
            "command": surface,
            "operation": operation,
            "error": message,
        });
        write_dataset_stdout(surface, &encode_json_or_exit(&out), Some(&message));
    } else {
        eprintln!("tidefsctl {surface}: {message}");
    }
    process::exit(1);
}

fn encode_json_or_exit(value: &serde_json::Value) -> String {
    match serde_json::to_string_pretty(value) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("tidefsctl: failed to encode JSON output: {err}");
            process::exit(1);
        }
    }
}

fn parse_target_or_exit(
    raw: &str,
    operation: &str,
    json: bool,
    kind: DatasetTypeArg,
) -> DatasetTarget {
    let target = match kind {
        DatasetTypeArg::Filesystem => parser::parse_filesystem_target(raw),
        DatasetTypeArg::Volume => parser::parse_dataset_target(raw),
    };
    target.unwrap_or_else(|err| exit_dataset_error(operation, err, json))
}

fn parse_pool_or_exit(raw: &str, operation: &str, json: bool) -> String {
    parser::parse_pool_name(raw).unwrap_or_else(|err| exit_dataset_error(operation, err, json))
}

fn parse_property_assignment_or_exit(raw: &str, operation: &str, json: bool) -> PropertyAssignment {
    parser::parse_property_assignment(raw)
        .unwrap_or_else(|err| exit_dataset_error(operation, err, json))
}

fn parse_property_assignments_or_exit(
    raw_values: &[String],
    operation: &str,
    json: bool,
) -> Vec<PropertyAssignment> {
    let mut assignments = Vec::with_capacity(raw_values.len());
    let mut seen = std::collections::BTreeSet::new();
    for raw in raw_values {
        let assignment = parse_property_assignment_or_exit(raw, operation, json);
        if !seen.insert(assignment.key.clone()) {
            exit_dataset_error(
                operation,
                format!("duplicate object property key: {}", assignment.key),
                json,
            );
        }
        assignments.push(assignment);
    }
    assignments
}

fn parse_sync_or_exit(raw: &str, operation: &str, json: bool) -> SyncGuarantee {
    match raw {
        "local" => SyncGuarantee::Local,
        "remote-copy" => SyncGuarantee::RemoteCopy,
        "full-redundancy" => SyncGuarantee::FullRedundancy,
        other => exit_dataset_error(
            operation,
            format!(
                "invalid --sync value {other}; expected local, remote-copy, or full-redundancy"
            ),
            json,
        ),
    }
}

fn create_parent_and_leaf(path: &str) -> (String, &str) {
    let (parent, leaf) = parser::dataset_parent_and_leaf(path);
    (parent.unwrap_or("root").to_string(), leaf)
}

fn property_set_from_assignments(assignments: &[PropertyAssignment]) -> PropertySet {
    let mut properties = PropertySet::new();
    for assignment in assignments {
        if assignment.clear {
            continue;
        }
        properties.set_local(PropertyKey::new(&assignment.key), assignment.value.clone());
    }
    properties
}

fn property_assignments_json(assignments: &[PropertyAssignment]) -> Vec<serde_json::Value> {
    assignments
        .iter()
        .map(|assignment| {
            serde_json::json!({
                "key": assignment.key.as_str(),
                "value": property_value_json(&assignment.value),
                "display_value": assignment.value.to_string(),
                "raw_value": assignment.raw_value.as_str(),
                "clear": assignment.clear,
            })
        })
        .collect()
}

fn property_assignments_live_admin_args(
    assignments: &[PropertyAssignment],
) -> Vec<LivePoolAdminArg> {
    assignments
        .iter()
        .map(property_assignment_live_admin_arg)
        .collect()
}

fn property_assignment_live_admin_arg(assignment: &PropertyAssignment) -> LivePoolAdminArg {
    LivePoolAdminArg::Object(
        [
            (
                "key".to_string(),
                LivePoolAdminArg::String(assignment.key.clone()),
            ),
            (
                "value".to_string(),
                property_value_live_admin_arg(&assignment.value),
            ),
            (
                "display_value".to_string(),
                LivePoolAdminArg::String(assignment.value.to_string()),
            ),
            (
                "raw_value".to_string(),
                LivePoolAdminArg::String(assignment.raw_value.clone()),
            ),
            (
                "clear".to_string(),
                LivePoolAdminArg::Bool(assignment.clear),
            ),
        ]
        .into_iter()
        .collect(),
    )
}

fn property_value_json(value: &PropertyValue) -> serde_json::Value {
    match value {
        PropertyValue::None => serde_json::Value::Null,
        PropertyValue::U64(value) => serde_json::json!(value),
        PropertyValue::I64(value) => serde_json::json!(value),
        PropertyValue::String(value) => serde_json::json!(value),
        PropertyValue::Bool(value) => serde_json::json!(value),
        PropertyValue::EnumVariant(value) => serde_json::json!(value),
        PropertyValue::Bytes(value) => serde_json::json!(value),
        PropertyValue::Size(value) => serde_json::json!(value),
    }
}

fn property_value_live_admin_arg(value: &PropertyValue) -> LivePoolAdminArg {
    match value {
        PropertyValue::None => LivePoolAdminArg::Null,
        PropertyValue::U64(value) => LivePoolAdminArg::U64(*value),
        PropertyValue::I64(value) => LivePoolAdminArg::I64(*value),
        PropertyValue::String(value) => LivePoolAdminArg::String(value.clone()),
        PropertyValue::Bool(value) => LivePoolAdminArg::Bool(*value),
        PropertyValue::EnumVariant(value) => LivePoolAdminArg::U64(u64::from(*value)),
        PropertyValue::Bytes(value) => LivePoolAdminArg::Array(
            value
                .iter()
                .copied()
                .map(u64::from)
                .map(LivePoolAdminArg::U64)
                .collect(),
        ),
        PropertyValue::Size(value) => LivePoolAdminArg::U64(*value),
    }
}

fn normalized_assignment(assignment: &PropertyAssignment) -> String {
    if assignment.clear {
        format!("{}=-", assignment.key)
    } else {
        format!("{}={}", assignment.key, assignment.value)
    }
}

fn dataset_type_matches(dataset_type: DatasetType, filter: Option<DatasetTypeArg>) -> bool {
    filter
        .map(|filter| dataset_type == filter.to_dataset_type())
        .unwrap_or(true)
}

fn require_catalog_object_type(
    catalog: &DatasetCatalog,
    name: &str,
    expected: DatasetTypeArg,
) -> Result<DatasetId, String> {
    let dataset_id = catalog
        .lookup(name)
        .map_err(|_| format!("{} '{name}' does not exist", expected.label()))?;
    let actual = catalog
        .dataset_type(name)
        .map_err(|_| format!("{} '{name}' lost its catalog identity", expected.label()))?;
    if actual != expected.to_dataset_type() {
        return Err(format!(
            "'{name}' is a {actual}, not a {}",
            expected.label()
        ));
    }
    Ok(dataset_id)
}

fn dataset_rows_from_catalog(
    pool: &str,
    catalog: &DatasetCatalog,
    filter: Option<DatasetTypeArg>,
    capacity: DatasetCapacityProjection,
) -> Vec<DatasetListRow> {
    catalog
        .list_all()
        .into_iter()
        .filter(|(_, _, dataset_type, _, _, _)| dataset_type_matches(*dataset_type, filter))
        .map(|(path, _, dataset_type, _, _, _)| DatasetListRow {
            pool: pool.to_string(),
            path,
            dataset_type,
            used_bytes: capacity.used_bytes,
            available_bytes: capacity.available_bytes,
            mountpoint: None,
        })
        .collect()
}

fn print_dataset_rows(surface: &str, pool: &str, rows: &[DatasetListRow], json: bool) {
    if json {
        let report = serde_json::json!({
            "ok": true,
            "pool": pool,
            "items": dataset_rows_json(rows),
        });
        write_dataset_stdout(surface, &encode_json_or_exit(&report), None);
        return;
    }

    let table = tidefs_vfs_engine::dataset_inventory_table(rows.iter().map(|row| {
        tidefs_vfs_engine::DatasetInventoryRow {
            name: tidefs_dataset_lifecycle::qualified_dataset_name(&row.pool, &row.path),
            kind: row.dataset_type.to_string(),
            used: row.used_bytes,
            available: row.available_bytes,
            mountpoint: row.mountpoint.as_deref(),
        }
    }), crate::output::units());
    write_dataset_stdout(surface, &table, None);
}

fn write_dataset_stdout(surface: &str, report: &str, outcome: Option<&str>) {
    use std::io::{self, Write};

    let result = {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{report}").and_then(|()| stdout.flush())
    };
    if let Err(error) = result {
        let mut stderr = io::stderr().lock();
        if let Some(outcome) = outcome {
            let _ = writeln!(stderr, "tidefsctl {surface}: {outcome}");
        }
        let _ = writeln!(stderr, "tidefsctl {surface}: failed to write stdout: {error}");
        process::exit(1);
    }
}

fn dataset_rows_json(rows: &[DatasetListRow]) -> Vec<serde_json::Value> {
    rows.iter()
        .map(|row| {
            serde_json::json!({
                "pool": row.pool.as_str(),
                "name": tidefs_dataset_lifecycle::qualified_dataset_name(&row.pool, &row.path),
                "path": tidefs_dataset_lifecycle::operator_dataset_path(&row.path),
                "type": row.dataset_type.to_string(),
                "used": row.used_bytes,
                "available": row.available_bytes,
                "mountpoint": row.mountpoint.as_deref(),
            })
        })
        .collect()
}

#[cfg(test)]
fn bytes_from_blocks(blocks: u64, block_size: u32) -> u64 {
    blocks.saturating_mul(u64::from(block_size))
}

#[cfg(test)]
fn dataset_capacity_projection_from_statfs(stats: FileSystemStatfs) -> DatasetCapacityProjection {
    let used_blocks = stats.blocks.saturating_sub(stats.bfree);
    DatasetCapacityProjection {
        used_bytes: Some(bytes_from_blocks(used_blocks, stats.bsize)),
        available_bytes: Some(bytes_from_blocks(stats.bavail, stats.bsize)),
    }
}

fn list_pool_from_args(args: &DatasetListArgs, surface: &str) -> Option<String> {
    if let Some(pool) = args.pool.as_deref() {
        return Some(parse_pool_or_exit(pool, surface, args.json));
    }
    let devices = args
        .devices
        .as_deref()
        .filter(|devices| !devices.is_empty())?;
    let entries = match tidefs_pool_scan::scan_labels(devices) {
        Ok(entries) => entries,
        Err(err) => {
            exit_dataset_error(surface, format!("pool label scan failed: {err}"), args.json)
        }
    };
    let config = match tidefs_pool_scan::PoolAssembler::assemble(&entries, None) {
        Ok(config) => config,
        Err(err) => exit_dataset_error(surface, format!("pool assembly failed: {err}"), args.json),
    };
    Some(config.pool_name)
}

fn require_create_admission(
    catalog: &DatasetCatalog,
    path: &str,
    parent: &str,
) -> Result<Option<DatasetId>, String> {
    let parent_id = catalog.check_creation_parent(path).map_err(|error| match error {
        CatalogError::ParentNotFilesystem => {
            format!("parent object '{parent}' is not a filesystem in the catalog")
        }
        CatalogError::ParentNotFound => {
            format!("parent object '{parent}' does not exist in the catalog")
        }
        _ => format!("cannot inspect parent object '{parent}': {error}"),
    })?;
    if catalog.contains(path) {
        return Err(format!("object '{path}' already exists in the catalog"));
    }
    Ok(parent_id)
}

fn recheck_create_admission(
    catalog: &DatasetCatalog,
    path: &str,
    parent: &str,
    admitted_parent: Option<DatasetId>,
) -> Result<(), String> {
    if require_create_admission(catalog, path, parent)? != admitted_parent {
        return Err("create parent identity changed during writable recovery".into());
    }
    Ok(())
}

fn validate_create_capacity(
    dataset_type: DatasetTypeArg,
    size: Option<u64>,
) -> Result<Option<u64>, String> {
    match (dataset_type, size) {
        (DatasetTypeArg::Volume, Some(0)) => Err("volume --size must be nonzero".to_string()),
        (DatasetTypeArg::Volume, Some(size)) if size % 4096 != 0 => {
            Err("volume --size must be aligned to 4096 bytes".to_string())
        }
        (DatasetTypeArg::Volume, Some(size)) => Ok(Some(size)),
        (DatasetTypeArg::Volume, None) => {
            Err("--size <bytes> is required for volume creation".to_string())
        }
        (_, Some(_)) => Err("--size is valid only for volume creation".to_string()),
        (_, None) => Ok(None),
    }
}

fn destroy_admission_from_catalog(
    catalog: &DatasetCatalog,
    path: &str,
    mounted_dataset_id: Option<DatasetId>,
) -> Result<DestroyAdmission, String> {
    let target_id = catalog
        .lookup(path)
        .map_err(|err| format!("catalog error resolving '{path}': {err}"))?;
    let children = catalog
        .list_children(path)
        .map_err(|err| format!("catalog error listing children of '{path}': {err}"))?;
    let mut snapshot_count = 0;
    for (snapshot_path, _, dataset_type, _, _, _) in catalog.list_all() {
        if dataset_type != DatasetType::Snapshot {
            continue;
        }
        if catalog.lineage_parent(&snapshot_path).map_err(|err| {
            format!("catalog error resolving lineage for '{snapshot_path}': {err}")
        })? == Some(target_id)
        {
            snapshot_count += 1;
        }
    }
    let live_mount = mounted_dataset_id == Some(target_id);
    Ok(DestroyAdmission {
        child_count: children.len(),
        snapshot_count,
        live_mount,
    })
}

fn require_destroy_admission(
    path: &str,
    admission: &DestroyAdmission,
) -> Result<(), String> {
    if !admission.has_hazards() {
        return Ok(());
    }
    Err(format!(
        "filesystem '{path}' has {}; remove its snapshots and child datasets and unmount it before destroying it",
        admission.hazards().join(", ")
    ))
}

#[derive(Args, Debug)]
struct CanonicalDatasetMember {
    /// Use one offline canonical member file. Target is POOL_ID/DATASET_ID (32 hex each).
    #[arg(long, requires = "devices")]
    canonical_member: Option<String>,
    /// Reject older recovered roots before taking ownership.
    #[arg(long, requires = "canonical_member")]
    minimum_generation: Option<u64>,
    /// Require the root_digest from pool status to still match before taking ownership.
    #[arg(long, requires = "canonical_member")]
    expected_root_digest: Option<blake3::Hash>,
}

fn canonical_dataset<'a>(
    devices: Option<&'a [PathBuf]>,
    target: &DatasetTarget,
    member: &str,
) -> Result<
    (
        &'a std::path::Path,
        tidefs_local_member::MemberIdentity,
        tidefs_local_member::DatasetId,
    ),
    String,
> {
    use super::pool::canonical_id;
    let Some([path]) = devices else {
        return Err("canonical dataset operation requires exactly one member path".into());
    };
    Ok((
        path,
        tidefs_local_member::MemberIdentity {
            pool: canonical_id(&target.pool)?,
            member: canonical_id(member)?,
        },
        tidefs_local_member::DatasetId(canonical_id(&target.dataset)?),
    ))
}
impl CanonicalDatasetMember {
    fn expectation(&self) -> tidefs_local_member::RootExpectation {
        tidefs_local_member::RootExpectation {
            minimum_generation: self.minimum_generation.unwrap_or(0),
            expected_digest: self.expected_root_digest.map(|d| *d.as_bytes()),
        }
    }
}
fn create_canonical_dataset(
    args: &DatasetCreateArgs,
    object_type: DatasetTypeArg,
    command: &str,
    target: &DatasetTarget,
    member: &str,
) -> Result<(), String> {
    use tidefs_local_member::{DatasetSpec, LocalPool};
    let (path, identity, dataset) = canonical_dataset(args.devices.as_deref(), target, member)?;
    // The command parser requires --size for volumes and does not define it for filesystems.
    let new = match args.size {
        None => DatasetSpec::Filesystem,
        Some(capacity) => DatasetSpec::Volume { capacity },
    };
    let labeled = LocalPool::create_dataset_with_pack(
        path,
        identity,
        args.canonical.expectation(),
        dataset,
        new,
        args.authoritative_pack_dir.as_deref(),
    )
    .map_err(|e| e.to_string())?;
    let stamp = labeled.stamp;
    let digest = blake3::Hash::from_bytes(stamp.digest).to_hex();
    let receipt = format!(
        "Created canonical {object_type} {} on member {member}, generation {}",
        args.target, stamp.generation,
    );
    let mut outcome = format!("{receipt}, root digest {digest}");
    if let Some(capacity) = args.size {
        use std::fmt::Write;
        let _ = write!(outcome, ", capacity={capacity} bytes");
    }
    let report = if args.json {
        encode_json_or_exit(&serde_json::json!({
            "ok": true, "operation": "create", "format": labeled.format.name(),
            "pool_id": target.pool.to_ascii_lowercase(), "member_id": member.to_ascii_lowercase(),
            "dataset_id": target.dataset.to_ascii_lowercase(), "type": object_type.label(),
            "volume_capacity_bytes": args.size, "generation": stamp.generation.get(),
            "root_digest": digest.as_str()
        }))
    } else {
        receipt
    };
    write_dataset_stdout(command, &report, Some(&outcome));
    Ok(())
}

fn handle_create(args: DatasetCreateArgs, object_type: DatasetTypeArg, command: &'static str) {
    let _guard = super::authz::require_local_only(command);

    let target = parse_target_or_exit(&args.target, command, args.json, object_type);
    let devices_ref = args.devices.as_deref();
    let full_path = target.dataset.clone();
    let (parent, leaf) = create_parent_and_leaf(&full_path);
    let sync_guarantee = parse_sync_or_exit(&args.sync, command, args.json);
    let properties = parse_property_assignments_or_exit(&args.properties, command, args.json);
    let dataset_type = object_type.to_dataset_type();
    let capacity = validate_create_capacity(object_type, args.size)
        .unwrap_or_else(|err| exit_dataset_error(command, err, args.json));

    if full_path == "root" && object_type == DatasetTypeArg::Volume {
        exit_dataset_error(
            command,
            "'root' is reserved for the canonical filesystem",
            args.json,
        );
    }

    match object_type {
        DatasetTypeArg::Filesystem => {
            if sync_guarantee != SyncGuarantee::Local {
                exit_dataset_error(
                    command,
                    "local filesystem creation supports only --sync local; clustered guarantees require committed cluster ownership",
                    args.json,
                );
            }
        }
        DatasetTypeArg::Volume => {
            if sync_guarantee != SyncGuarantee::Local {
                exit_dataset_error(
                    command,
                    "local volume creation supports only --sync local; clustered guarantees require committed cluster ownership",
                    args.json,
                );
            }
        }
    }

    if let Some(member) = &args.canonical.canonical_member {
        create_canonical_dataset(&args, object_type, command, &target, member)
            .unwrap_or_else(|err| exit_dataset_error(command, err, args.json));
        return;
    }
    let live_args = super::live_owner::live_admin_args([
        ("mount", LivePoolAdminArg::Bool(args.mount)),
        ("target", LivePoolAdminArg::String(args.target.clone())),
        ("name", LivePoolAdminArg::String(leaf.to_string())),
        ("parent", LivePoolAdminArg::String(parent.clone())),
        (
            "type",
            LivePoolAdminArg::String(object_type.label().to_string()),
        ),
        (
            "properties",
            LivePoolAdminArg::Array(property_assignments_live_admin_args(&properties)),
        ),
        ("size", super::live_owner::live_admin_optional_u64(capacity)),
        ("sync", LivePoolAdminArg::String(args.sync.clone())),
    ]);
    let property_set = property_set_from_assignments(&properties);
    let (devs, config, selected) = route_dataset_devices(
        &target.pool, devices_ref, "create", command, args.json, live_args.clone(),
    );
    let canonical_root = full_path == "root";
    let (dataset_id, geometry) = (|| {
        use tidefs_local_object_store::pool::AdmittedPoolOpen;

        let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)?;
        let mut owner = match tidefs_pool_import::pool_import_owned_for_fixed_roster(
            devs, Path::new("/run/tidefs/import"), config.pool_uuid,
        ) {
            Ok(owner) => owner,
            Err(tidefs_pool_import::ImportError::AlreadyImported { pool_uuid }) => {
                require_reopened_dataset_members(&config, &selected, command, args.json);
                super::live_owner::route_imported_with_format_and_args(
                    "dataset", "create", &target.pool, pool_uuid, args.json, live_args,
                )
            }
            Err(error) => return Err(format!("pool import failed: {error}")),
        };
        let options = StoreOptions::default();
        let preflight = (|| {
            let admitted = &owner.imported().config;
            if admitted.pool_name != target.pool || admitted.state != tidefs_types_pool_label_core::PoolState::Exported {
                return Err("opened member name or export state no longer matches the requested Pool".into());
            }
            let read_only = owner
                .open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::OfflineInspection)
                .map_err(|error| format!("read-only Pool preflight failed: {error}"))?;
            let runtime = PoolRuntime::open(read_only)
                .map_err(|error| format!("read-only catalog open failed: {error}"))?;
            let parent_id = require_create_admission(runtime.dataset_catalog(), &full_path, &parent)?;
            let key = match object_type {
                DatasetTypeArg::Filesystem => {
                    let key = super::required_root_authentication_key(command)?;
                    if canonical_root {
                        tidefs_local_filesystem::check_canonical_root_bootstrap(&runtime, key)
                    } else {
                        tidefs_local_filesystem::check_named_filesystem_create_key(&runtime, parent_id, key)
                    }.map_err(|error| error.to_string())?;
                    Some(key)
                }
                DatasetTypeArg::Volume => None,
            };
            Ok((parent_id, key))
        })();
        let (admitted_parent, key) = match preflight {
            Ok(admitted) => admitted,
            Err(error) => return match owner.export() {
                Ok(()) => Err(error),
                Err(release) => Err(format!("{error}; release refused import claim: {release}")),
            },
        };
        let recover = |owner: tidefs_pool_import::PoolImportOwner, error| {
            let error = format!("{error}; Pool not cleanly exported; reopen to establish the durable outcome");
            match owner.release_for_recovery() {
                Ok(()) => error,
                Err(release) => format!("{error}; release import claim for recovery: {release}"),
            }
        };
        let writable = match owner.open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::Writable) {
            Ok(writable) => writable,
            Err(error) => return Err(recover(owner, format!("writable Pool open failed: {error}"))),
        };
        if let Err(error) = owner.activate_admitted_labels() {
            drop(writable);
            return Err(recover(owner, format!("activate Pool labels: {error}")));
        }
        let mut runtime = match PoolRuntime::open(writable) {
            Ok(runtime) => runtime,
            Err(error) => return Err(recover(owner, format!("writable catalog open failed: {error}"))),
        };
        let created = (|| match object_type {
            DatasetTypeArg::Filesystem => {
                let key = key.expect("filesystem key was validated");
                let properties = property_set.to_key_value_blob();
                let flags = DatasetFlags::default_create();
                if canonical_root {
                    recheck_create_admission(runtime.dataset_catalog(), &full_path, &parent, admitted_parent)?;
                    let id = tidefs_pool_runtime::ROOT_DATASET_ID;
                    tidefs_local_filesystem::create_filesystem_dataset_in_pool_runtime(
                        &mut runtime, &full_path, id, properties, flags, sync_guarantee, key,
                    ).map(|_| id)
                } else {
                    tidefs_local_filesystem::create_admitted_named_filesystem(
                        &mut runtime, &full_path, admitted_parent, properties, flags, sync_guarantee, key,
                    )
                }
                .map(|id| (id, None))
                .map_err(|error| format!("failed to create canonical Pool filesystem: {error}"))
            }
            DatasetTypeArg::Volume => runtime.create_admitted_volume(
                &full_path, admitted_parent, capacity.expect("volume capacity was validated"),
                property_set.to_key_value_blob(), DatasetFlags::default_create(), sync_guarantee,
            )
            .map(|(id, geometry)| (id, Some(geometry)))
            .map_err(|error| format!("failed to create canonical Pool volume: {error}")),
        })();
        let needs_reopen = runtime.publication_requires_reopen();
        drop(runtime);
        if needs_reopen {
            return Err(recover(owner, created.err().unwrap_or_else(|| "create requires reopen".into())));
        }
        finish_offline_dataset_edit(
            |(id, geometry)| {
                let mut receipt = format!("{} '{}/{full_path}' ({id})", object_type.label(), target.pool);
                if let Some(geometry) = geometry {
                    use std::fmt::Write;
                    let _ = write!(receipt, ": size_bytes={} block_size_bytes={}",
                        geometry.capacity_bytes, geometry.block_size_bytes);
                }
                format!("{receipt}; dataset creation committed")
            },
            created,
            owner.export_offline(),
        )
    })().unwrap_or_else(|error| exit_dataset_error(command, error, args.json));

    let created = format!("{} '{full_path}' created in pool '{}'", object_type.label(), target.pool);
    let detail = match &geometry {
        Some(geometry) => format!(
            "size={}  block_size={}",
            crate::output::bytes(geometry.capacity_bytes),
            crate::output::bytes(u64::from(geometry.block_size_bytes)),
        ),
        None => "filesystem_root=published".to_string(),
    };
    let outcome = format!("{created}; Pool exported\n  id={dataset_id}  parent='{parent}'  {detail}");
    let report = if args.json {
        encode_json_or_exit(&serde_json::json!({
            "ok": true,
            "operation": "create",
            "pool": target.pool,
            "name": full_path,
            "id": dataset_id.to_string(),
            "type": dataset_type.to_string(),
            "size": geometry.as_ref().map(|geometry| geometry.capacity_bytes),
            "block_size": geometry.as_ref().map(|geometry| geometry.block_size_bytes),
            "parent": parent,
            "properties": property_assignments_json(&properties),
        }))
    } else {
        format!("{created}\n  id={}  parent='{parent}'  {detail}", format_dataset_id(&dataset_id))
    };
    write_dataset_stdout(command, &report, Some(&outcome));
}
fn handle_list(args: DatasetListArgs, object_type: Option<DatasetTypeArg>) {
    let command = object_type.map_or("dataset list", |kind| kind.command("list"));
    let pool = list_pool_from_args(&args, command);
    let live_args = super::live_owner::live_admin_args(
        object_type.map(|kind| ("type", LivePoolAdminArg::String(kind.label().to_string()))),
    );
    let Some(pool) = pool else {
        super::live_owner::report_inventory("dataset", "list", args.json, live_args);
        return;
    };
    let catalog = if let Some(devices) = args
        .devices
        .as_deref()
        .filter(|devices| !devices.is_empty())
    {
        inspect_offline_catalog(&pool, devices, command, args.json, live_args)
    } else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "dataset", "list", &pool, args.json, live_args,
        )
    };
    let rows = dataset_rows_from_catalog(
        &pool,
        &catalog,
        object_type,
        DatasetCapacityProjection::default(),
    );
    print_dataset_rows(command, &pool, &rows, args.json);
}

fn volume_size_or_exit(command: &str, size: tidefs_vfs_engine::ByteSize, json: bool) -> u64 {
    if json {
        size.resolve(crate::output::units()).unwrap_or_else(|error| {
            exit_dataset_error(command, format!("invalid --size: {error}"), true)
        })
    } else {
        crate::output::size_or_exit("--size", size)
    }
}

fn handle_resize(args: DatasetResizeArgs) {
    let command = "volume resize";
    let size = volume_size_or_exit(command, args.size, args.json);
    let _guard = super::authz::require_local_only("volume resize");
    let target = parse_target_or_exit(&args.target, command, args.json, DatasetTypeArg::Volume);
    if target.dataset == "root" {
        exit_dataset_error(command, "'root' filesystem is not a volume", args.json);
    }
    if size == 0 || size % 4096 != 0 {
        exit_dataset_error(
            command,
            "--size must be nonzero and aligned to 4096 bytes",
            args.json,
        );
    }

    if let Some(member) = &args.canonical.canonical_member {
        let (path, identity, dataset) = canonical_dataset(args.devices.as_deref(), &target, member)
            .unwrap_or_else(|e| exit_dataset_error(command, e, args.json));
        let labeled = tidefs_local_member::LocalPool::resize_volume_labeled(
            path,
            identity,
            args.canonical.expectation(),
            dataset,
            size,
        )
        .unwrap_or_else(|e| exit_dataset_error(command, e.to_string(), args.json));
        let stamp = labeled.stamp;
        let digest = blake3::Hash::from_bytes(stamp.digest).to_hex();
        let receipt = format!(
            "Canonical volume {}: {}, generation {}",
            args.target, crate::output::bytes(size), stamp.generation
        );
        let outcome = format!("{receipt}; verified member {member}, root digest {digest}");
        let report = if args.json {
            encode_json_or_exit(&serde_json::json!({
                "ok": true,
                "operation": "resize",
                "format": labeled.format.name(),
                "pool_id": target.pool.to_ascii_lowercase(),
                "member_id": member.to_ascii_lowercase(),
                "dataset_id": target.dataset.to_ascii_lowercase(),
                "volume_capacity_bytes": size,
                "generation": stamp.generation.get(),
                "root_digest": digest.as_str(),
            }))
        } else {
            receipt
        };
        write_dataset_stdout(command, &report, Some(&outcome));
        return;
    }
    let live_args = super::live_owner::live_admin_args([
        ("name", LivePoolAdminArg::String(target.dataset.clone())),
        ("type", LivePoolAdminArg::String("volume".to_string())),
        ("size", LivePoolAdminArg::U64(size)),
    ]);
    let result = if let Some(devices) = args
        .devices
        .as_deref()
        .filter(|devices| !devices.is_empty())
    {
        resize_exported_volume(&target, devices, size, args.json, live_args)
            .unwrap_or_else(|error| exit_dataset_error(command, error, args.json))
    } else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "dataset",
            "resize",
            &target.pool,
            args.json,
            live_args,
        )
    };
    let receipt = format!(
        "volume '{}' resized in pool '{}'\n  size={}  block_size={}  generation={}  resize_generation={}",
        target.dataset,
        target.pool,
        crate::output::bytes(result.geometry.capacity_bytes),
        crate::output::bytes(u64::from(result.geometry.block_size_bytes)),
        result.generation,
        result.resize_generation,
    );
    if args.json {
        let report = serde_json::json!({
            "ok": true,
            "operation": "resize",
            "pool": target.pool,
            "volume": target.dataset,
            "size": result.geometry.capacity_bytes,
            "block_size": result.geometry.block_size_bytes,
            "generation": result.generation,
            "resize_generation": result.resize_generation,
        });
        write_dataset_stdout(command, &encode_json_or_exit(&report), Some(&receipt));
    } else {
        write_dataset_stdout(command, &receipt, Some(&receipt));
    }
}

fn edit_offline_dataset<A, T>(
    source: &DatasetTarget,
    object_type: DatasetTypeArg,
    operation: &str,
    devices: &[PathBuf],
    json: bool,
    live_args: LivePoolAdminArgs,
    validate: impl FnOnce(&PoolRuntime) -> Result<A, String>,
    edit: impl FnOnce(&mut PoolRuntime, A) -> Result<T, String>,
    completed: impl FnOnce(&T) -> String,
) -> Result<T, String> {
    use tidefs_local_object_store::pool::AdmittedPoolOpen;

    let pool = &source.pool;
    let (devices, config, selected) = route_dataset_devices(
        pool, Some(devices), operation, object_type.command(operation), json, live_args.clone(),
    );
    let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)?;
    let options = StoreOptions::default();
    let mut owner = match tidefs_pool_import::pool_import_owned_for_fixed_roster(
        devices, Path::new("/run/tidefs/import"), config.pool_uuid,
    ) {
        Ok(owner) => owner,
        Err(tidefs_pool_import::ImportError::AlreadyImported { pool_uuid }) => {
            require_reopened_dataset_members(&config, &selected, object_type.command(operation), json);
            super::live_owner::route_imported_with_format_and_args(
                "dataset", operation, pool, pool_uuid, json, live_args,
            )
        }
        Err(error) => return Err(format!("offline Pool import refused: {error}")),
    };
    let preflight = (|| {
        let admitted = &owner.imported().config;
        if admitted.pool_name != *pool || admitted.state != tidefs_types_pool_label_core::PoolState::Exported {
            return Err("opened member name or export state no longer matches the requested Pool".into());
        }
        let read_only = owner
            .open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::OfflineInspection)
            .map_err(|error| format!("read-only Pool preflight failed: {error}"))?;
        let runtime = PoolRuntime::open(read_only)
            .map_err(|error| format!("read-only catalog open failed: {error}"))?;
        let catalog = runtime.dataset_catalog();
        let source_id = require_catalog_object_type(catalog, &source.dataset, object_type)?;
        Ok((source_id, validate(&runtime)?))
    })();
    let (source_id, admission) = match preflight {
        Ok(admitted) => admitted,
        Err(error) => {
            return match owner.export() {
                Ok(()) => Err(error),
                Err(release) => Err(format!("{error}; release refused import claim: {release}")),
            };
        }
    };

    let recover = |owner: tidefs_pool_import::PoolImportOwner, error| {
        let error = format!("{error}; Pool not cleanly exported; reopen to establish the durable outcome");
        match owner.release_for_recovery() {
            Ok(()) => error,
            Err(release) => format!("{error}; release import claim for recovery: {release}"),
        }
    };
    let writable = match owner.open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::Writable) {
        Ok(writable) => writable,
        Err(error) => return Err(recover(owner, format!("writable Pool open failed: {error}"))),
    };
    if let Err(error) = owner.activate_admitted_labels() {
        drop(writable);
        return Err(recover(owner, format!("activate Pool labels: {error}")));
    }
    let mut runtime = match PoolRuntime::open(writable) {
        Ok(runtime) => runtime,
        Err(error) => return Err(recover(owner, format!("writable catalog open failed: {error}"))),
    };
    let edited = (|| {
        if require_catalog_object_type(runtime.dataset_catalog(), &source.dataset, object_type)? != source_id {
            return Err("dataset identity changed during writable recovery".into());
        }
        edit(&mut runtime, admission)
    })();
    let needs_reopen = runtime.publication_requires_reopen();
    drop(runtime);
    if needs_reopen {
        return Err(recover(owner, edited.err().unwrap_or_else(|| format!("{operation} requires reopen"))));
    }
    finish_offline_dataset_edit(completed, edited, owner.export_offline())
}

fn finish_offline_dataset_edit<T>(
    completed: impl FnOnce(&T) -> String,
    edited: Result<T, String>,
    exported: Result<(), tidefs_pool_import::ImportError>,
) -> Result<T, String> {
    match (edited, exported) {
        (result, Ok(())) => result,
        (result, Err(error @ tidefs_pool_import::ImportError::ExportedLabelsClaimRelease { .. })) => {
            let edit = match result {
                Ok(value) => completed(&value),
                Err(error) => error,
            };
            Err(format!("{edit}; {error}; inspect the local import claim before re-importing the Pool"))
        }
        (Ok(value), Err(error)) => Err(format!("{} but Pool export failed: {error}", completed(&value))),
        (Err(error), Err(export)) => Err(format!("{error}; Pool export also failed: {export}")),
    }
}

fn rename_destination_parent_id(
    catalog: &DatasetCatalog,
    destination: &str,
) -> Result<Option<DatasetId>, CatalogError> {
    destination.rsplit_once('/').map(|(parent, _)| catalog.lookup(parent)).transpose()
}

fn inspect_offline_rename(
    runtime: &PoolRuntime,
    source: &str,
    destination: &str,
) -> Result<Option<DatasetId>, String> {
    let catalog = runtime.dataset_catalog();
    catalog.validate_rename(source, destination).map_err(|error| error.to_string())?;
    rename_destination_parent_id(catalog, destination).map_err(|error| error.to_string())
}

fn rename_admitted_dataset(
    runtime: &mut PoolRuntime,
    source: &str,
    destination: &str,
    parent: Option<DatasetId>,
) -> Result<DatasetId, String> {
    if rename_destination_parent_id(runtime.dataset_catalog(), destination) != Ok(parent) {
        return Err("rename destination parent identity changed during writable recovery".into());
    }
    runtime.rename_dataset(source, destination).map_err(|error| error.to_string())
}

fn rename_offline_dataset(
    source: &DatasetTarget,
    destination: &str,
    object_type: DatasetTypeArg,
    devices: &[PathBuf],
    live_args: LivePoolAdminArgs,
) -> Result<DatasetId, String> {
    edit_offline_dataset(
        source, object_type, "rename", devices, false, live_args,
        |runtime| inspect_offline_rename(runtime, &source.dataset, destination),
        |runtime, parent| rename_admitted_dataset(runtime, &source.dataset, destination, parent),
        |id| format!(
            "{} '{}/{}' ({id}) to '{}/{}': rename committed",
            object_type.label(), source.pool, source.dataset, source.pool, destination,
        ),
    )
}

fn handle_rename(args: DatasetRenameArgs, object_type: DatasetTypeArg) {
    let command = object_type.command("rename");
    let _guard = super::authz::require_local_only(command);

    let source = parse_target_or_exit(&args.source, command, false, object_type);
    let destination = parse_target_or_exit(&args.destination, command, false, object_type);
    if source.pool != destination.pool {
        exit_dataset_error(
            command,
            "source and destination must be in the same pool",
            false,
        );
    }
    let old_name = &source.dataset;
    let new_name = &destination.dataset;

    if old_name == "root" {
        eprintln!("tidefsctl {command}: 'root' filesystem cannot be renamed");
        process::exit(1);
    }
    if new_name == "root" {
        eprintln!("tidefsctl {command}: cannot rename to 'root'");
        process::exit(1);
    }

    let live_args = super::live_owner::live_admin_args([
        ("name", LivePoolAdminArg::String(old_name.clone())),
        (
            "type",
            LivePoolAdminArg::String(object_type.label().to_string()),
        ),
        ("old_name", LivePoolAdminArg::String(old_name.clone())),
        ("new_name", LivePoolAdminArg::String(new_name.clone())),
    ]);
    if let Some(devices) = args
        .devices
        .as_deref()
        .filter(|devices| !devices.is_empty())
    {
        rename_offline_dataset(&source, new_name, object_type, devices, live_args)
            .unwrap_or_else(|error| exit_dataset_error(command, error, false));
    } else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "dataset", "rename", &source.pool, false, live_args,
        );
    }

    let receipt = format!(
        "{} '{old_name}' renamed to '{new_name}' in pool '{}'",
        object_type.label(),
        source.pool
    );
    write_dataset_stdout(command, &receipt, Some(&receipt));
}
fn inspect_exported_feature_filesystem<T>(
    target: &DatasetTarget,
    devices: Option<&[PathBuf]>,
    command: &str,
    live_args: LivePoolAdminArgs,
    inspect: impl FnOnce(&LocalFileSystem) -> Result<T, String>,
) -> T {
    use tidefs_pool_import::ImportError;

    let pool = &target.pool;
    let (devices, config, selected) = route_dataset_devices(
        pool,
        devices,
        "set-strategy",
        command,
        false,
        live_args.clone(),
    );
    let metadata_dir =
        super::offline_pool::metadata_dir("dataset", "set-strategy", &config.pool_uuid);
    let key = super::root_authentication_key_or_exit(command);
    let options = StoreOptions::default();
    let result = tidefs_pool_import::try_with_exported_pool(
        devices,
        Path::new("/run/tidefs/import"),
        config.pool_uuid,
        &metadata_dir,
        &options,
        |read_only| {
            if &read_only.config().name != pool {
                return Err(ImportError::Inspection {
                    msg: "opened member name no longer matches the requested Pool".into(),
                });
            }
            let fs = LocalFileSystem::open_mounted_on_pool(
                read_only,
                &target.dataset,
                options.clone(),
                Default::default(),
                key,
                RecoveryPolicy::ReadOnly,
            )
            .map_err(|error| ImportError::Inspection {
                msg: format!("read-only filesystem open failed: {error}"),
            })?;
            inspect(&fs).map_err(|msg| ImportError::Inspection { msg })
        },
    );
    match result {
        Ok(report) => report,
        Err(ImportError::Inspection { msg }) => exit_dataset_error(command, msg, false),
        Err(ImportError::AlreadyImported { pool_uuid }) => {
            require_reopened_dataset_members(&config, &selected, command, false);
            super::live_owner::route_imported_with_format_and_args(
                "dataset",
                "set-strategy",
                pool,
                pool_uuid,
                false,
                live_args,
            )
        }
        Err(error) => exit_dataset_error(
            command,
            format!("offline Pool inspection refused: {error}"),
            false,
        ),
    }
}

fn handle_set_strategy(args: DatasetSetStrategyArgs, object_type: DatasetTypeArg) {
    let mutates = !args.enable.is_empty() || !args.disable.is_empty();
    let command = object_type.command("set-strategy");
    let target = parse_target_or_exit(&args.target, command, false, object_type);
    let _guard = super::authz::require_local_only_when_mutating(command, mutates);

    let live_args = super::live_owner::live_admin_args([
        ("name", LivePoolAdminArg::String(target.dataset.clone())),
        (
            "type",
            LivePoolAdminArg::String(object_type.label().to_string()),
        ),
        (
            "enable",
            LivePoolAdminArg::Array(
                args.enable
                    .iter()
                    .cloned()
                    .map(LivePoolAdminArg::String)
                    .collect(),
            ),
        ),
        (
            "disable",
            LivePoolAdminArg::Array(
                args.disable
                    .iter()
                    .cloned()
                    .map(LivePoolAdminArg::String)
                    .collect(),
            ),
        ),
        ("list", LivePoolAdminArg::Bool(args.list)),
        (
            "class",
            super::live_owner::live_admin_optional_string(Some(args.class.clone())),
        ),
    ]);
    let has_edits = args.enable.iter().chain(&args.disable).any(|name| !name.trim().is_empty());
    if args.list || !has_edits {
        let report = inspect_exported_feature_filesystem(
            &target, args.devices.as_deref(), command, live_args,
            |fs| {
                if args.list {
                    Ok(Some(feature_flags_report(fs, &target.dataset)))
                } else {
                    strategy_feature_class(&args)?;
                    Ok(None)
                }
            },
        );
        if let Some(report) = report {
            write_dataset_stdout(command, &report, None);
        }
        return;
    }
    let require_target = |fs: &LocalFileSystem| -> Result<DatasetId, String> {
        let id = require_catalog_object_type(fs.dataset_catalog(), &target.dataset, object_type)?;
        if *id.as_bytes() != fs.mounted_dataset_id() {
            return Err("opened filesystem does not match the strategy target identity".into());
        }
        Ok(id)
    };
    let output = with_offline_filesystem_mutation(
        (&target.pool, &target.dataset),
        args.devices.as_deref(),
        ("set-strategy", |_| "filesystem set-strategy committed".into()),
        false,
        live_args,
        |fs| {
            let id = require_target(fs)?;
            let (flags, output) = plan_filesystem_strategy(fs, &args)?;
            if flags.all_features() == fs.feature_flags().all_features() {
                return Ok(ControlFlow::Break(output));
            }
            Ok(ControlFlow::Continue(id))
        },
        |fs, id| {
            if require_target(fs)? != id {
                return Err("filesystem identity changed during writable recovery".into());
            }
            let (flags, output) = plan_filesystem_strategy(fs, &args)?;
            let changed = flags.all_features() != fs.feature_flags().all_features();
            if changed {
                *fs.feature_flags_mut().map_err(|error| error.to_string())? = flags;
                fs.persist_feature_flags()
                    .map_err(|error| format!("failed to persist feature flags: {error}"))?;
                #[cfg(feature = "data-policy")]
                fs.refresh_policies_from_features()
                    .map_err(|error| format!("failed to refresh mounted policies: {error}"))?;
            }
            Ok((output, changed))
        },
    ).unwrap_or_else(|error| exit_dataset_error(command, error, false));
    if !output.is_empty() {
        let report = output.join("\n");
        let dataset = tidefs_dataset_lifecycle::qualified_dataset_name(&target.pool, &target.dataset);
        let outcome = format!("strategy request completed for '{dataset}':\n{report}");
        write_dataset_stdout(command, &report, Some(&outcome));
    }
}

fn feature_flags_report(fs: &LocalFileSystem, dataset: &str) -> String {
    let flags = fs.feature_flags();
    if flags.is_empty() {
        return format!("filesystem '{dataset}' has no feature flags enabled");
    }
    let mut rows = vec![format!("filesystem '{dataset}' feature flags:")];
    rows.extend(flags.all_features().into_iter().map(|(class, name, value)| {
        format!("  {class}  {name}  ({})", value.to_u8())
    }));
    rows.join("\n")
}

fn strategy_feature_class(args: &DatasetSetStrategyArgs) -> Result<FeatureClass, String> {
    match args.class.as_str() {
        "compat" => Ok(FeatureClass::Compat),
        "ro_compat" | "ro-compat" => Ok(FeatureClass::RoCompat),
        "incompat" => Ok(FeatureClass::Incompat),
        "auto" if args.enable.is_empty() => Ok(FeatureClass::Compat),
        "auto" => {
            // As before, auto chooses the class from the first enable entry.
            let first = args.enable[0].trim();
            let name = FeatureName::from_str(first)
                .ok_or_else(|| format!("invalid feature name '{first}'"))?;
            get_feature_class(&name).ok_or_else(|| format!(
                "cannot auto-resolve class for '{first}' (unknown feature); specify --class explicitly"
            ))
        }
        other => Err(format!(
            "unknown feature class '{other}'; expected auto, compat, ro_compat, or incompat"
        )),
    }
}

fn plan_filesystem_strategy(
    fs: &LocalFileSystem,
    args: &DatasetSetStrategyArgs,
) -> Result<(tidefs_dataset_feature_flags::FeatureFlags, Vec<String>), String> {
    let feature_class = strategy_feature_class(args)?;
    let mut flags = fs.feature_flags().clone();
    let mut output = Vec::new();
    let feature_name = |text| FeatureName::from_str(text).ok_or_else(|| {
        format!("invalid feature name '{text}'; expected format org.tidefs:<name>")
    });
    for feature in args.enable.iter().map(|name| name.trim()).filter(|name| !name.is_empty()) {
        let name = feature_name(feature)?;
        if !feature_available_in_current_build(&name) {
            return Err(format!("feature '{feature}' requires a data-policy build"));
        }
        flags.enable_feature_with_prereqs(name, feature_class)
            .map_err(|error| format!("failed to enable '{feature}': {error}"))?;
        output.push(format!("enabled feature '{feature}' (class: {feature_class})"));
    }
    for feature in args.disable.iter().map(|name| name.trim()).filter(|name| !name.is_empty()) {
        let name = feature_name(feature)?;
        flags.disable_feature(&name)
            .map_err(|error| format!("failed to disable '{feature}': {error}"))?;
        output.push(format!("disabled feature '{feature}'"));
    }
    flags.validate_prerequisites().map_err(|error| error.to_string())?;
    Ok((flags, output))
}

/// Enable all supported features that are not yet enabled on the filesystem.
///
/// Uses [`tidefs_dataset_feature_flags::FeatureFlags::supported_features`]
/// (the upgrade table) to enumerate every feature the current software version
/// understands, then enables each one that is not already active.  Features
/// are enabled with prerequisite checking (transitive dependencies are
/// automatically satisfied in dependency order).
fn handle_upgrade(args: DatasetUpgradeArgs, object_type: DatasetTypeArg) {
    let command = object_type.command("upgrade");
    let target = parse_target_or_exit(&args.target, command, false, object_type);
    let _guard = super::authz::require_local_only(command);

    let live_args = super::live_owner::live_admin_args([
        ("name", LivePoolAdminArg::String(target.dataset.clone())),
        ("type", LivePoolAdminArg::String(object_type.label().to_string())),
    ]);
    let require_target = |fs: &LocalFileSystem| -> Result<DatasetId, String> {
        let id = require_catalog_object_type(fs.dataset_catalog(), &target.dataset, object_type)?;
        if *id.as_bytes() != fs.mounted_dataset_id() {
            return Err("opened filesystem does not match the upgrade target identity".into());
        }
        Ok(id)
    };
    let report = with_offline_filesystem_mutation(
        (&target.pool, &target.dataset),
        args.devices.as_deref(),
        ("upgrade", |_| "filesystem upgrade committed".into()),
        false,
        live_args,
        |fs| {
            let id = require_target(fs)?;
            let (available, pending) = filesystem_upgrade_work(fs);
            if pending.is_empty() {
                Ok(ControlFlow::Break(FilesystemUpgradeReport::already_enabled(
                    &target.dataset,
                    available,
                )))
            } else {
                Ok(ControlFlow::Continue(id))
            }
        },
        |fs, id| {
            if require_target(fs)? != id {
                return Err("filesystem identity changed during writable recovery".into());
            }
            upgrade_filesystem_features(fs, &target.dataset)
        },
    ).unwrap_or_else(|error| exit_dataset_error(command, error, false));
    let status = write_offline_filesystem_upgrade_report(
        &args.target, &report, &mut std::io::stdout().lock(), &mut std::io::stderr().lock(),
    );
    if status != 0 {
        process::exit(status);
    }
}

fn write_offline_filesystem_upgrade_report(
    target: &str,
    report: &FilesystemUpgradeReport,
    stdout: &mut impl std::io::Write,
    stderr: &mut impl std::io::Write,
) -> i32 {
    let delivery = report.output.iter().try_for_each(|line| writeln!(stdout, "{line}"))
        .and_then(|()| stdout.flush());
    if let Err(error) = &delivery {
        let _ = writeln!(stderr, "tidefsctl filesystem upgrade: '{target}': failed to write upgrade report to stdout: {error}");
        for line in &report.output {
            let _ = writeln!(stderr, "{line}");
        }
    }
    if !report.failed.is_empty() {
        let _ = writeln!(stderr, "Some features could not be enabled:");
        for (name, reason) in &report.failed {
            let _ = writeln!(stderr, "  {name}: {reason}");
        }
    }
    i32::from(delivery.is_err() || !report.failed.is_empty())
}

struct FilesystemUpgradeReport {
    output: Vec<String>,
    failed: Vec<(String, String)>,
}

impl FilesystemUpgradeReport {
    fn already_enabled(dataset: &str, available: usize) -> Self {
        Self {
            output: vec![format!(
                "filesystem '{dataset}': all {available} supported features are already enabled",
            )],
            failed: Vec::new(),
        }
    }
}

fn filesystem_upgrade_work(fs: &LocalFileSystem) -> (usize, Vec<FeatureName>) {
    let supported = tidefs_dataset_feature_flags::SupportedFeaturesV1::current();
    let mut available = 0;
    let mut pending = Vec::new();
    for name in supported.as_slice().iter().filter(|name| feature_available_in_current_build(name)) {
        available += 1;
        if !fs.feature_flags().is_enabled(name) {
            pending.push(name.clone());
        }
    }
    (available, pending)
}

fn upgrade_filesystem_features(
    fs: &mut LocalFileSystem,
    dataset: &str,
) -> Result<(FilesystemUpgradeReport, bool), String> {
    use tidefs_types_dataset_feature_flags_core::get_feature_class;

    let (available, mut pending) = filesystem_upgrade_work(fs);
    if pending.is_empty() {
        return Ok((FilesystemUpgradeReport::already_enabled(dataset, available), false));
    }
    let mut enabled_count = 0u32;
    let mut skipped_count = 0u32;
    let mut failed = Vec::new();
    let mut output = vec![format!(
        "filesystem '{dataset}': upgrading from {} enabled to {available} supported features...",
        fs.feature_flags().len(),
    )];

    while !pending.is_empty() {
        let mut deferred = Vec::new();
        let mut made_progress = false;

        for name in pending {
            if fs.feature_flags().is_enabled(&name) {
                continue;
            }
            let class = match get_feature_class(&name) {
                Some(c) => c,
                None => {
                    // Unknown features are part of the supported set by definition;
                    // skip with a note (shouldn't happen for canonical features).
                    skipped_count += 1;
                    continue;
                }
            };

            let enable_result = fs.feature_flags_mut()
                    .map_err(|error| format!("filesystem mutation requires reopen: {error}"))?
                    .enable_feature_with_prereqs(name.clone(), class);
            match enable_result {
                Ok(()) => {
                    output.push(format!("  enabled {name} ({class})"));
                    enabled_count += 1;
                    made_progress = true;
                }
                Err(tidefs_dataset_feature_flags::FeatureFlagsError::MissingPrerequisite {
                    ..
                }) => deferred.push(name),
                Err(e) => {
                    let msg = format!("{e}");
                    eprintln!("  FAILED {name} ({class}) : {msg}");
                    failed.push((name.to_string(), msg));
                }
            }
        }

        if deferred.is_empty() {
            break;
        }
        if !made_progress {
            for name in deferred {
                let Some(class) = get_feature_class(&name) else {
                    skipped_count += 1;
                    continue;
                };
                let enable_result = fs.feature_flags_mut()
                    .map_err(|error| format!("filesystem mutation requires reopen: {error}"))?
                    .enable_feature_with_prereqs(name.clone(), class);
                if let Err(e) = enable_result {
                    let msg = format!("{e}");
                    eprintln!("  FAILED {name} ({class}) : {msg}");
                    failed.push((name.to_string(), msg));
                }
            }
            break;
        }
        pending = deferred;
    }

    if enabled_count > 0 {
        fs.persist_feature_flags()
            .map_err(|error| format!("failed to persist feature flags: {error}"))?;
        #[cfg(feature = "data-policy")]
        fs.refresh_policies_from_features()
            .map_err(|error| format!("failed to refresh mounted policies: {error}"))?;
    }

    output.push(format!(
        "filesystem '{dataset}' upgrade complete: {} enabled, {} skipped, {} failed",
        enabled_count, skipped_count, failed.len(),
    ));
    Ok((FilesystemUpgradeReport { output, failed }, enabled_count > 0))
}

fn handle_get(args: DatasetGetArgs, object_type: DatasetTypeArg) {
    let command = object_type.command("get");
    let (raw_target, property) = crate::output::property_operands(&args.target, &args.property, tidefs_local_filesystem::operator_properties::known_dataset_property);
    let target = parse_target_or_exit(raw_target, command, args.json, object_type);
    let rows = read_dataset_properties(
        &target,
        args.devices.as_deref(),
        "get",
        object_type,
        property,
        args.json,
        super::live_owner::live_admin_args([
            ("target", LivePoolAdminArg::String(raw_target.to_string())),
            ("name", LivePoolAdminArg::String(target.dataset.clone())),
            (
                "type",
                LivePoolAdminArg::String(object_type.label().to_string()),
            ),
            ("property", LivePoolAdminArg::String(property.to_string())),
        ]),
    );
    crate::output::print_property_report(rows.render(
        &target.pool, &target.dataset, object_type.label(), property, args.json, crate::output::units(),
    ), args.json);
}

fn handle_set(args: DatasetSetArgs, object_type: DatasetTypeArg) {
    let command = object_type.command("set");
    let _guard = super::authz::require_local_only(command);

    let target = parse_target_or_exit(&args.target, command, args.json, object_type);
    let assignment = parse_property_assignment_or_exit(&args.assignment, command, args.json);
    let live_assignment = normalized_assignment(&assignment);
    let live_args = super::live_owner::live_admin_args([
        ("target", LivePoolAdminArg::String(args.target.clone())),
        ("name", LivePoolAdminArg::String(target.dataset.clone())),
        (
            "type",
            LivePoolAdminArg::String(object_type.label().to_string()),
        ),
        (
            "property",
            LivePoolAdminArg::String(assignment.key.to_string()),
        ),
        ("assignment", LivePoolAdminArg::String(live_assignment.clone())),
        ("value", property_value_live_admin_arg(&assignment.value)),
        (
            "display_value",
            LivePoolAdminArg::String(assignment.value.to_string()),
        ),
        ("clear", LivePoolAdminArg::Bool(assignment.clear)),
    ]);
    let registry = tidefs_dataset_properties::build_registry();
    let key = PropertyKey::new(&assignment.key);
    let prepare = |runtime: &PoolRuntime| {
        let id = require_catalog_object_type(runtime.dataset_catalog(), &target.dataset, object_type)?;
        let def = tidefs_dataset_properties::lookup_property(&registry, &key)
            .ok_or_else(|| format!("unsupported object property key: {key}"))?;
        let props = runtime
            .prepare_dataset_property_edit(&target.dataset, def, &assignment.value)
            .map_err(|error| error.to_string())?;
        Ok::<_, String>((id, props))
    };
    let apply = |fs: &mut LocalFileSystem, expected: DatasetId| {
        let (id, props) = prepare(fs.pool_runtime())?;
        if id != expected {
            return Err("filesystem identity changed during writable recovery".into());
        }
        let Some(props) = props else { return Ok(((), false)) };
        fs.replace_dataset_properties(&target.dataset, &props)
            .map_err(|error| format!("publish filesystem properties: {error}"))?;
        Ok(((), true))
    };
    let describe_edit = |id, completed| format!(
        "{} '{}/{}' ({id}): {live_assignment}; {completed}",
        object_type.label(), target.pool, target.dataset,
    );
    let result = if object_type == DatasetTypeArg::Filesystem {
        with_offline_filesystem_mutation(
            (&target.pool, &target.dataset),
            args.devices.as_deref(),
            ("set", |id| describe_edit(id, "filesystem set committed")),
            args.json,
            live_args,
            |fs| {
                let (id, props) = prepare(fs.pool_runtime())?;
                Ok(if props.is_some() { ControlFlow::Continue(id) } else { ControlFlow::Break(()) })
            },
            apply,
        )
    } else {
        update_offline_volume_properties(
            &target,
            args.devices.as_deref(),
            args.json,
            live_args,
            prepare,
            |id| describe_edit(id, "property committed"),
        )
    };
    result.unwrap_or_else(|error| exit_dataset_error(command, error, args.json));
    let confirmation = if assignment.clear {
        format!("cleared '{key}' (now using default/inherited value)")
    } else {
        format!("{key} = {}", crate::output::property(&assignment.value))
    };
    let qualified = tidefs_dataset_lifecycle::qualified_dataset_name(&target.pool, &target.dataset);
    let outcome = format!("property request completed for '{qualified}': {confirmation}");
    if args.json {
        let report = encode_json_or_exit(&serde_json::json!({
            "ok": true,
            "operation": "set",
            "pool": target.pool,
            "name": target.dataset,
            "type": object_type.label(),
            "property": assignment.key,
            "value": property_value_json(&assignment.value),
            "display_value": assignment.value.to_string(),
            "clear": assignment.clear,
        }));
        write_dataset_stdout(command, &report, Some(&outcome));
    } else {
        write_dataset_stdout(command, &confirmation, Some(&outcome));
    }
}

fn update_offline_volume_properties(
    target: &DatasetTarget,
    devices: Option<&[PathBuf]>,
    json: bool,
    live_args: LivePoolAdminArgs,
    prepare: impl Fn(&PoolRuntime) -> Result<(DatasetId, Option<PropertySet>), String>,
    describe_commit: impl FnOnce(DatasetId) -> String,
) -> Result<(), String> {
    use tidefs_local_object_store::pool::AdmittedPoolOpen;

    let pool = &target.pool;
    let (devs, config, selected) =
        route_dataset_devices(pool, devices, "set", "volume set", json, live_args.clone());
    let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)?;
    let options = StoreOptions::default();
    let mut owner = match tidefs_pool_import::pool_import_owned_for_fixed_roster(
        devs,
        Path::new("/run/tidefs/import"),
        config.pool_uuid,
    ) {
        Ok(owner) => owner,
        Err(tidefs_pool_import::ImportError::AlreadyImported { pool_uuid }) => {
            require_reopened_dataset_members(&config, &selected, "volume set", json);
            super::live_owner::route_imported_with_format_and_args(
                "dataset", "set", pool, pool_uuid, json, live_args,
            )
        }
        Err(error) => return Err(format!("offline Pool import refused: {error}")),
    };
    let inspected = (|| {
        let admitted = &owner.imported().config;
        if admitted.pool_name != *pool
            || admitted.state != tidefs_types_pool_label_core::PoolState::Exported
        {
            return Err(
                "opened member name or export state no longer matches the requested Pool".into(),
            );
        }
        let read_only = owner
            .open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::OfflineInspection)
            .map_err(|error| format!("read-only Pool preflight failed: {error}"))?;
        if read_only.topology_status().missing_members != 0 {
            return Err("offline volume updates require the complete requested Pool".into());
        }
        let runtime = PoolRuntime::open(read_only)
            .map_err(|error| format!("read-only catalog open failed: {error}"))?;
        prepare(&runtime).map(|(id, props)| (id, props.is_some()))
    })();
    let id = match inspected {
        Ok((id, true)) => id,
        Ok((_, false)) => {
            return owner.export().map_err(|error| format!("property unchanged; release read-only import claim: {error}"));
        }
        Err(error) => {
            return match owner.export() {
                Ok(()) => Err(error),
                Err(release) => Err(format!("{error}; release refused import claim: {release}")),
            }
        }
    };

    let mut needs_reopen = true;
    let result = (|| {
        let writable = owner
            .open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::Writable)
            .map_err(|error| format!("writable Pool open failed: {error}"))?;
        owner
            .activate_admitted_labels()
            .map_err(|error| format!("activate Pool labels: {error}"))?;
        let mut runtime = PoolRuntime::open(writable)
            .map_err(|error| format!("writable catalog open failed: {error}"))?;
        let updated = (|| {
            let (selected, props) = prepare(&runtime)?;
            if selected != id {
                return Err("volume identity changed during writable recovery".into());
            }
            let Some(props) = props else { return Ok(false) };
            runtime
                .replace_dataset_properties(&target.dataset, &props)
                .map_err(|error| format!("publish volume properties: {error}"))?;
            Ok(true)
        })();
        needs_reopen = runtime.publication_requires_reopen();
        updated
    })();
    if needs_reopen {
        let error = result.expect_err("uncertain Pool publication cannot report success");
        return Err(match owner.release_for_recovery() {
            Ok(()) => {
                format!("{error}; Pool not cleanly exported; reopen to establish the outcome")
            }
            Err(release) => {
                format!("{error}; Pool not cleanly exported; claim release also failed: {release}")
            }
        });
    }
    finish_offline_dataset_edit(
        |changed| if *changed { describe_commit(id) } else { "property unchanged after recovery".into() },
        result,
        owner.export_offline(),
    ).map(|_| ())
}

fn with_offline_filesystem_mutation<T>(
    (pool, filesystem_path): (&str, &str),
    devices: Option<&[PathBuf]>,
    (operation, describe_commit): (&str, impl Fn(DatasetId) -> String),
    json: bool,
    live_args: LivePoolAdminArgs,
    preflight: impl FnOnce(&LocalFileSystem) -> Result<ControlFlow<T, DatasetId>, String>,
    change: impl FnOnce(&mut LocalFileSystem, DatasetId) -> Result<(T, bool), String>,
) -> Result<T, String> {
    use tidefs_local_object_store::pool::AdmittedPoolOpen;

    let surface = format!("filesystem {operation}");
    let (devs, config, selected) = route_dataset_devices(
        pool,
        devices,
        operation,
        &surface,
        json,
        live_args.clone(),
    );
    let key = super::required_root_authentication_key(&surface)?;
    let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)?;
    let options = StoreOptions::default();
    let mut owner = match tidefs_pool_import::pool_import_owned_for_fixed_roster(
        devs,
        Path::new("/run/tidefs/import"),
        config.pool_uuid,
    ) {
        Ok(owner) => owner,
        Err(tidefs_pool_import::ImportError::AlreadyImported { pool_uuid }) => {
            require_reopened_dataset_members(&config, &selected, &surface, json);
            super::live_owner::route_imported_with_format_and_args(
                "dataset", operation, pool, pool_uuid, json, live_args,
            )
        }
        Err(error) => return Err(format!("offline Pool import refused: {error}")),
    };

    let inspected = (|| {
        let admitted = &owner.imported().config;
        if admitted.pool_name != pool
            || admitted.state != tidefs_types_pool_label_core::PoolState::Exported
        {
            return Err(
                "opened member name or export state no longer matches the requested Pool".into(),
            );
        }
        let read_only = owner
            .open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::OfflineInspection)
            .map_err(|error| format!("read-only Pool preflight failed: {error}"))?;
        let fs = LocalFileSystem::open_mounted_on_pool(
            read_only,
            filesystem_path,
            options.clone(),
            Default::default(),
            key,
            RecoveryPolicy::ReadOnly,
        )
        .map_err(|error| format!("read-only filesystem preflight failed: {error}"))?;
        preflight(&fs)
    })();
    let id = match inspected {
        Ok(ControlFlow::Continue(id)) => id,
        Ok(ControlFlow::Break(report)) => {
            owner.export().map_err(|error| format!("no filesystem change needed; release read-only import claim: {error}"))?;
            return Ok(report);
        }
        Err(error) => {
            return match owner.export() {
                Ok(()) => Err(error),
                Err(release) => Err(format!("{error}; release refused import claim: {release}")),
            }
        }
    };

    let mut needs_reopen = true;
    let result = (|| {
        let writable = owner
            .open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::Writable)
            .map_err(|error| format!("writable Pool open failed: {error}"))?;
        owner
            .activate_admitted_labels()
            .map_err(|error| format!("activate Pool labels: {error}"))?;
        let mut fs = LocalFileSystem::open_mounted_on_pool(
            writable,
            filesystem_path,
            options,
            Default::default(),
            key,
            RecoveryPolicy::RepairWriteback,
        )
        .map_err(|error| format!("writable filesystem open failed: {error}"))?;
        let changed = change(&mut fs, id);
        if fs.mutation_requires_reopen() {
            return Err(changed
                .err()
                .unwrap_or_else(|| "filesystem requires reopen".into()));
        }
        let closed = fs.close_mounted();
        needs_reopen = closed.is_err();
        match (changed, closed) {
            (result, Ok(())) => result,
            (Ok((_, true)), Err(error)) => Err(format!("{} but Pool close failed: {error}", describe_commit(id))),
            (Ok((_, false)), Err(error)) => Err(format!("no filesystem change needed after recovery; Pool close failed: {error}")),
            (Err(update), Err(error)) => Err(format!("{update}; Pool close also failed: {error}")),
        }
    })();
    if needs_reopen {
        let Err(error) = result else { unreachable!("uncertain Pool close cannot report success") };
        return Err(match owner.release_for_recovery() {
            Ok(()) => {
                format!("{error}; Pool not cleanly exported; reopen to establish the outcome")
            }
            Err(release) => {
                format!("{error}; Pool not cleanly exported; claim release also failed: {release}")
            }
        });
    }
    finish_offline_dataset_edit(
        |(_, changed)| if *changed { describe_commit(id) } else { format!("filesystem {operation} unchanged after recovery") },
        result,
        owner.export_offline(),
    ).map(|(report, _)| report)
}

fn handle_list_props(args: DatasetListPropsArgs, object_type: DatasetTypeArg) {
    let command = object_type.command("list-props");
    let target = parse_target_or_exit(&args.target, command, false, object_type);
    let rows = read_dataset_properties(
        &target,
        args.devices.as_deref(),
        "list-props",
        object_type,
        "all",
        false,
        super::live_owner::live_admin_args([
            ("name", LivePoolAdminArg::String(target.dataset.clone())),
            (
                "type",
                LivePoolAdminArg::String(object_type.label().to_string()),
            ),
            (
                "family",
                super::live_owner::live_admin_optional_string(args.family.clone()),
            ),
        ]),
    );
    crate::output::print_property_report(rows.list(command, args.family.as_deref(), crate::output::units()), false);
}
fn handle_destroy(args: DatasetDestroyArgs, object_type: DatasetTypeArg) {
    let command = object_type.command("destroy");
    let _guard = super::authz::require_local_only(command);

    let target = parse_target_or_exit(&args.target, command, args.json, object_type);
    let name = target.dataset.clone();

    if name == "root" {
        exit_dataset_error(command, "'root' filesystem cannot be destroyed", args.json);
    }

    let live_args = super::live_owner::live_admin_args([
        ("target", LivePoolAdminArg::String(args.target.clone())),
        ("name", LivePoolAdminArg::String(name.clone())),
        (
            "type",
            LivePoolAdminArg::String(object_type.label().to_string()),
        ),
        ("force", LivePoolAdminArg::Bool(args.force)),
    ]);

    if object_type == DatasetTypeArg::Volume {
        let Some(devices) = args.devices.as_deref().filter(|devices| !devices.is_empty()) else {
            super::live_owner::route_unique_reachable_owner_with_format_and_args(
                "dataset", "destroy", &target.pool, args.json, live_args,
            );
        };
        let describe_destroy = |result: &VolumeDestroyResult| {
            let id = result.dataset_id;
            let reclaim = volume_reclaim_line(&result.reclaim);
            format!("volume '{}/{name}' ({id}) logically destroyed; {reclaim}", target.pool)
        };
        let result = edit_offline_dataset(
            &target,
            object_type,
            "destroy",
            devices,
            args.json,
            live_args,
            |runtime| runtime.check_volume_destroy(&name).map_err(|error| error.to_string()),
            |runtime, ()| runtime.destroy_volume(&name).map_err(|error| error.to_string()),
            describe_destroy,
        ).unwrap_or_else(|error| exit_dataset_error(command, error, args.json));
        let reclaim = volume_reclaim_line(&result.reclaim);
        let id = result.dataset_id.to_string();
        let outcome = describe_destroy(&result);
        let report = if args.json {
            encode_json_or_exit(&serde_json::json!({
                "ok": true,
                "operation": "destroy",
                "pool": target.pool,
                "name": name,
                "type": object_type.label(),
                "id": id,
                "force": args.force,
                "destroyed_entries": 1,
                "reclaim": volume_reclaim_json(&result.reclaim),
                "admission": {
                    "children": 0,
                    "snapshots": 0,
                    "live_mount": false,
                },
            }))
        } else {
            format!("volume '{name}' logically destroyed; {reclaim}")
        };
        write_dataset_stdout(command, &report, Some(&outcome));
        return;
    }

    let Some(devices) = args.devices.as_deref().filter(|devices| !devices.is_empty()) else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "dataset", "destroy", &target.pool, args.json, live_args,
        );
    };
    let authenticate_leaf = |runtime: &PoolRuntime| {
        let catalog = runtime.dataset_catalog();
        let id = require_catalog_object_type(catalog, &name, object_type)?;
        let admission = destroy_admission_from_catalog(catalog, &name, None)?;
        require_destroy_admission(&name, &admission)?;
        let key = super::required_root_authentication_key(command)?;
        tidefs_local_filesystem::check_detached_filesystem_destroy(runtime, id, key)
            .map_err(|error| error.to_string())?;
        Ok::<_, String>(admission)
    };
    let (admission, deleted) = edit_offline_dataset(
        &target, object_type, "destroy", devices, args.json, live_args,
        |runtime| authenticate_leaf(runtime).map(|_| ()),
        |runtime, ()| {
            let admission = authenticate_leaf(runtime)?;
            let deleted = runtime.destroy_filesystem(&name).map_err(|error| error.to_string())?;
            Ok((admission, deleted))
        },
        |(_, deleted)| format!("filesystem '{}/{name}' ({deleted}) logically destroyed", target.pool),
    )
    .unwrap_or_else(|error| exit_dataset_error(command, error, args.json));

    let outcome = format!("filesystem '{}/{name}' ({deleted}) logically destroyed; Pool exported", target.pool);
    let report = if args.json {
        encode_json_or_exit(&serde_json::json!({
            "ok": true,
            "operation": "destroy",
            "pool": target.pool,
            "name": name,
            "type": object_type.label(),
            "id": deleted.to_string(),
            "force": args.force,
            "destroyed_entries": 1,
            "admission": {
                "children": admission.child_count,
                "snapshots": admission.snapshot_count,
                "live_mount": admission.live_mount,
            },
        }))
    } else {
        format!("filesystem '{name}' destroyed")
    };
    write_dataset_stdout(command, &report, Some(&outcome));
}

pub(super) fn volume_reclaim_json(outcome: &VolumeReclaimOutcome) -> serde_json::Value {
    serde_json::json!({
        "authority": "pool-delete",
        "candidate_objects": outcome.candidate_objects,
        "handed_off_objects": outcome.handed_off_objects,
        "pending_objects": outcome.pending_objects,
        "pending_plans": outcome.pending_plans,
        "handoff_error": outcome.handoff_error,
        "secure_erasure": false,
    })
}

pub(super) fn volume_reclaim_line(outcome: &VolumeReclaimOutcome) -> String {
    let mut line = format!(
        "reclaim authority=pool-delete candidates={} handed_off={} pending_objects={} pending_plans={} secure_erasure=false",
        outcome.candidate_objects,
        outcome.handed_off_objects,
        outcome.pending_objects,
        outcome.pending_plans,
    );
    if let Some(error) = &outcome.handoff_error {
        line.push_str(&format!(" handoff_error={error}"));
    }
    line
}

/// Format a DatasetId for compact CLI display (first 8 hex chars of UUID).
fn format_dataset_id(id: &DatasetId) -> String {
    id.to_string().chars().take(8).collect()
}

// ── seal-key handler ─────────────────────────────────────────────────

fn handle_seal_key(args: DatasetSealKeyArgs, object_type: DatasetTypeArg) {
    let command = object_type.command("seal-key");
    let target = parse_target_or_exit(&args.target, command, false, object_type);
    let _guard = super::authz::require_local_only(command);

    let live_args = super::live_owner::live_admin_args([
        (
            "name",
            tidefs_vfs_engine::LivePoolAdminArg::String(target.dataset),
        ),
        (
            "type",
            tidefs_vfs_engine::LivePoolAdminArg::String(object_type.label().to_string()),
        ),
        (
            "passphrase",
            tidefs_vfs_engine::LivePoolAdminArg::String(args.passphrase),
        ),
    ]);
    // Explicit members may identify a live owner. If unavailable, there is
    // no admitted offline Pool keystore to publish to.
    route_dataset_devices(
        &target.pool,
        args.devices.as_deref(),
        "seal-key",
        command,
        false,
        live_args,
    );
    exit_dataset_error(
        command,
        "offline key sealing is unavailable; use an imported Pool owner that supports key sealing",
        false,
    );
}

// ── rotate-key handler ───────────────────────────────────────────────

pub fn handle_pool_rotate_key(args: PoolRotateKeyArgs) {
    let _guard = super::authz::require_local_only("pool rotate-key");

    let live_args = super::live_owner::live_admin_args([
        (
            "old_passphrase",
            tidefs_vfs_engine::LivePoolAdminArg::String(args.old_passphrase),
        ),
        (
            "old_salt",
            tidefs_vfs_engine::LivePoolAdminArg::String(args.old_salt),
        ),
        (
            "new_passphrase",
            tidefs_vfs_engine::LivePoolAdminArg::String(args.new_passphrase),
        ),
    ]);
    route_dataset_devices(
        &args.pool,
        args.devices.as_deref(),
        "rotate-key",
        "pool rotate-key",
        false,
        live_args,
    );
    exit_dataset_error(
        "pool rotate-key",
        "offline key rotation is unavailable; use an imported Pool owner that supports key rotation",
        false,
    );
}

#[cfg(test)]
mod dataset_lifecycle_command_tests {
    use super::*;
    use std::fs::OpenOptions;
    use tempfile::TempDir;

    #[test]
    fn offline_upgrade_report_preserves_partial_outcome_when_flush_fails() {
        struct FlushFailure(Vec<u8>);

        impl std::io::Write for FlushFailure {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
        }

        let report = FilesystemUpgradeReport {
            output: vec!["filesystem 'home' upgrade complete: 1 enabled, 0 skipped, 1 failed".into()],
            failed: vec![("org.tidefs:example".into(), "missing prerequisite".into())],
        };
        let summary = b"filesystem 'home' upgrade complete: 1 enabled, 0 skipped, 1 failed\n";
        let failures = b"Some features could not be enabled:\n  org.tidefs:example: missing prerequisite\n";
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(write_offline_filesystem_upgrade_report("tank/home", &report, &mut stdout, &mut stderr), 1);
        assert_eq!(stdout, summary);
        assert_eq!(stderr, failures);

        let mut stdout = FlushFailure(Vec::new());
        stderr.clear();
        assert_eq!(write_offline_filesystem_upgrade_report("tank/home", &report, &mut stdout, &mut stderr), 1);
        assert_eq!(stdout.0, summary);
        assert!(stderr.starts_with(b"tidefsctl filesystem upgrade: 'tank/home': failed to write upgrade report to stdout:"));
        assert!(stderr.ends_with(&[summary.as_slice(), failures.as_slice()].concat()));
    }

    fn create_entry(catalog: &mut DatasetCatalog, path: &str, dataset_type: DatasetType) {
        catalog
            .create(
                path,
                fixture_dataset_id(path),
                dataset_type,
                1,
                PropertySet::new().to_key_value_blob(),
                DatasetFlags::default_create(),
                SyncGuarantee::Local,
            )
            .unwrap();
    }

    fn catalog_with(paths: &[(&str, DatasetType)]) -> DatasetCatalog {
        let mut catalog = DatasetCatalog::new();
        create_entry(&mut catalog, "root", DatasetType::Filesystem);
        for (path, dataset_type) in paths {
            create_entry(&mut catalog, path, *dataset_type);
        }
        catalog
    }

    #[test]
    fn offline_rename_refuses_a_replaced_destination_parent() {
        let work = TempDir::new().unwrap();
        let member = work.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let open = || open_offline_pool_runtime(
            &work.path().join("metadata"), std::slice::from_ref(&member), "tank",
            PoolRedundancyPolicy::default(),
        ).unwrap();
        let original_parent = fixture_dataset_id("original-parent");
        let replacement_parent = fixture_dataset_id("replacement-parent");
        let source_id = fixture_dataset_id("data");
        let create_parent = |runtime: &mut PoolRuntime, id| {
            tidefs_local_filesystem::create_filesystem_dataset_in_pool_runtime(
                runtime, "parent", id, Vec::new(), DatasetFlags::default_create(),
                SyncGuarantee::Local,
                tidefs_local_filesystem::RootAuthenticationKey::from_bytes32([0x42; 32]),
            ).unwrap();
        };
        let mut runtime = open();
        create_parent(&mut runtime, original_parent);
        runtime.create_volume("data", source_id, 1 << 20, Vec::new(),
            DatasetFlags::default_create(), SyncGuarantee::Local).unwrap();
        let destination = "parent/moved";
        let admitted = inspect_offline_rename(&runtime, "data", destination).unwrap();
        assert_eq!(admitted, Some(original_parent));

        // Present the writer callback with a newer durable catalog while
        // keeping the source identity and requested destination unchanged.
        runtime.rename_dataset("parent", "previous").unwrap();
        create_parent(&mut runtime, replacement_parent);
        drop(runtime);
        let mut runtime = open();
        let generation = runtime.generation();
        assert_eq!(inspect_offline_rename(&runtime, "data", destination).unwrap(), Some(replacement_parent));
        assert_eq!(rename_admitted_dataset(&mut runtime, "data", destination, admitted).unwrap_err(),
            "rename destination parent identity changed during writable recovery");
        drop(runtime);
        let mut runtime = open();
        assert_eq!(runtime.generation(), generation);
        assert_eq!(runtime.dataset_catalog().lookup("data"), Ok(source_id));
        assert!(!runtime.dataset_catalog().contains(destination));
        let admitted = inspect_offline_rename(&runtime, "data", destination).unwrap();
        rename_admitted_dataset(&mut runtime, "data", destination, admitted).unwrap();
        drop(runtime);
        assert_eq!(open().dataset_catalog().lookup(destination), Ok(source_id));
    }

    #[test]
    fn physical_reclaim_output_reports_exact_handoff_debt() {
        let outcome = VolumeReclaimOutcome {
            candidate_objects: 17,
            handed_off_objects: 11,
            pending_objects: 6,
            pending_plans: 1,
            handoff_error: Some("injected handoff failure".to_string()),
        };
        assert_eq!(
            volume_reclaim_line(&outcome),
            "reclaim authority=pool-delete candidates=17 handed_off=11 pending_objects=6 pending_plans=1 secure_erasure=false handoff_error=injected handoff failure",
        );
        let json = volume_reclaim_json(&outcome);
        assert_eq!(json["authority"], "pool-delete");
        assert_eq!(json["candidate_objects"], 17);
        assert_eq!(json["handed_off_objects"], 11);
        assert_eq!(json["pending_objects"], 6);
        assert_eq!(json["pending_plans"], 1);
        assert_eq!(json["handoff_error"], "injected handoff failure");
        assert_eq!(json["secure_erasure"], false);
    }

    #[test]
    fn volume_lifecycle_offline_pool_runtime_needs_no_filesystem_root() {
        let dir = TempDir::new().unwrap();
        let device = dir.path().join("device.img");
        let metadata_dir = dir.path().join("metadata");
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&device)
            .unwrap()
            .set_len(64 * 1024 * 1024)
            .unwrap();

        let mut runtime = open_offline_pool_runtime(
            &metadata_dir,
            std::slice::from_ref(&device),
            "tank",
            PoolRedundancyPolicy::default(),
        )
        .unwrap();
        runtime
            .create_volume(
                "vol",
                fixture_dataset_id("vol"),
                8 * 1024 * 1024,
                PropertySet::new().to_key_value_blob(),
                DatasetFlags::default_create(),
                SyncGuarantee::Local,
            )
            .unwrap();
        assert_eq!(runtime.dataset_catalog().len(), 1);
        assert!(!runtime.dataset_catalog().contains("root"));
        assert_eq!(
            dataset_rows_from_catalog(
                "tank",
                runtime.dataset_catalog(),
                None,
                DatasetCapacityProjection::default(),
            ),
            vec![DatasetListRow {
                pool: "tank".to_string(),
                path: "vol".to_string(),
                dataset_type: DatasetType::Volume,
                used_bytes: None,
                available_bytes: None,
                mountpoint: None,
            }]
        );
        drop(runtime);

        let mut runtime = open_offline_pool_runtime(
            &metadata_dir,
            std::slice::from_ref(&device),
            "tank",
            PoolRedundancyPolicy::default(),
        )
        .unwrap();
        let resized = runtime.resize_volume("vol", 4 * 1024 * 1024).unwrap();
        assert_eq!(resized.geometry.capacity_bytes, 4 * 1024 * 1024);
        drop(runtime);

        let mut runtime = open_offline_pool_runtime(
            &metadata_dir,
            std::slice::from_ref(&device),
            "tank",
            PoolRedundancyPolicy::default(),
        )
        .unwrap();
        assert_eq!(
            runtime
                .open_volume("vol")
                .unwrap()
                .geometry()
                .capacity_bytes,
            4 * 1024 * 1024
        );
        runtime.destroy_volume("vol").unwrap();
        drop(runtime);

        let runtime = open_offline_pool_runtime(
            &metadata_dir,
            &[device],
            "tank",
            PoolRedundancyPolicy::default(),
        )
        .unwrap();
        assert!(!runtime.dataset_catalog().contains("vol"));
    }

    #[test]
    fn create_admission_accepts_new_dataset_and_rejects_duplicate() {
        let catalog = catalog_with(&[("data", DatasetType::Filesystem)]);

        assert!(require_create_admission(&catalog, "logs", "root").is_ok());
        let duplicate = require_create_admission(&catalog, "data", "root").unwrap_err();
        assert!(duplicate.contains("already exists"));
    }

    #[test]
    fn create_admission_rejects_a_same_name_replacement_parent() {
        let mut catalog = catalog_with(&[("parent", DatasetType::Filesystem)]);
        let child = "parent/child";
        let admitted = require_create_admission(&catalog, child, "parent").unwrap();
        assert_eq!(admitted, Some(fixture_dataset_id("parent")));
        recheck_create_admission(&catalog, child, "parent", admitted).unwrap();

        create_entry(&mut catalog, "replacement", DatasetType::Filesystem);
        catalog.rename("parent", "previous").unwrap();
        catalog.rename("replacement", "parent").unwrap();
        assert_eq!(
            recheck_create_admission(&catalog, child, "parent", admitted).unwrap_err(),
            "create parent identity changed during writable recovery",
        );
        let fresh = require_create_admission(&catalog, child, "parent").unwrap();
        assert_eq!(fresh, Some(fixture_dataset_id("replacement")));
        recheck_create_admission(&catalog, child, "parent", fresh).unwrap();
    }

    #[test]
    fn create_admission_rejects_missing_parent() {
        let catalog = catalog_with(&[]);

        let err = require_create_admission(&catalog, "missing/child", "missing").unwrap_err();
        assert!(err.contains("parent object 'missing'"));
    }

    #[test]
    fn volume_capacity_is_required_exact_and_aligned() {
        assert_eq!(
            validate_create_capacity(DatasetTypeArg::Volume, Some(8192)).unwrap(),
            Some(8192)
        );
        assert!(validate_create_capacity(DatasetTypeArg::Volume, None).is_err());
        assert!(validate_create_capacity(DatasetTypeArg::Volume, Some(0)).is_err());
        assert!(validate_create_capacity(DatasetTypeArg::Volume, Some(4097)).is_err());
        assert!(validate_create_capacity(DatasetTypeArg::Filesystem, Some(4096)).is_err());
    }

    #[test]
    fn list_rows_filter_by_type_and_keep_json_columns() {
        let catalog = catalog_with(&[
            ("data", DatasetType::Filesystem),
            ("vol", DatasetType::Volume),
        ]);

        let rows = dataset_rows_from_catalog(
            "tank",
            &catalog,
            Some(DatasetTypeArg::Volume),
            DatasetCapacityProjection {
                used_bytes: Some(8192),
                available_bytes: Some(4096),
            },
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, "vol");

        let json = dataset_rows_json(&rows);
        assert_eq!(json[0]["pool"], "tank");
        assert_eq!(json[0]["name"], "tank/vol");
        assert_eq!(json[0]["type"], "volume");
        assert_eq!(json[0]["used"], serde_json::json!(8192));
        assert_eq!(json[0]["available"], serde_json::json!(4096));
        assert_eq!(json[0]["mountpoint"], serde_json::Value::Null);
    }

    #[test]
    fn capacity_projection_reports_used_and_available_from_statfs() {
        let stats = FileSystemStatfs {
            blocks: 10,
            bfree: 6,
            bavail: 5,
            files: 0,
            ffree: 0,
            bsize: 4096,
            namelen: 0,
            frsize: 4096,
            fsid_hi: 0,
            fsid_lo: 0,
        };

        let capacity = dataset_capacity_projection_from_statfs(stats);
        assert_eq!(capacity.used_bytes, Some(16_384));
        assert_eq!(capacity.available_bytes, Some(20_480));
    }

    #[test]
    fn destroy_admission_reports_children_snapshots_and_live_mount() {
        let mut catalog = catalog_with(&[
            ("data", DatasetType::Filesystem),
            ("data/child", DatasetType::Filesystem),
        ]);
        let mounted_dataset_id = *fixture_dataset_id("data").as_bytes();
        create_entry(&mut catalog, "data@snap", DatasetType::Snapshot);
        catalog
            .set_lineage_parent("data@snap", DatasetId::from_bytes(mounted_dataset_id))
            .unwrap();

        let admission =
            destroy_admission_from_catalog(&catalog, "data", Some(DatasetId::from_bytes(mounted_dataset_id))).unwrap();
        assert_eq!(admission.snapshot_count, 1);
        assert!(admission.has_hazards());
        let err = require_destroy_admission("data", &admission).unwrap_err();
        for blocker in ["1 child object(s)", "1 snapshot(s)", "a live mount"] {
            assert!(err.contains(blocker), "{err}");
        }
        assert!(!err.contains("--force"), "{err}");
    }

    #[test]
    fn property_assignment_parser_covers_set_get_admission() {
        let assignment = parse_property_assignment_or_exit("layout.recordsize=128K", "set", true);
        assert_eq!(assignment.key, "layout.recordsize");
        assert_eq!(assignment.value, PropertyValue::Size(131_072));

        assert!(parser::parse_property_key("access.readonly").is_ok());
        assert!(parser::parse_property_key("unknown.property").is_err());
    }
}

#[cfg(test)]
mod key_rotation_tests {
    use tempfile::TempDir;
    use tidefs_encryption::key_hierarchy::{DatasetDEK, PoolWrappingKey};
    use tidefs_encryption::key_manager::{KeyManager, KeyRotation, KeyStore};
    use tidefs_local_object_store::StoreOptions;

    /// Full product-path integration test: seal DEK, rotate wrapping key,
    /// verify the DEK is recoverable after rotation.
    #[test]
    fn seal_then_rotate_then_verify_dek_recoverable() {
        let dir = TempDir::new().unwrap();
        let pool_path = dir.path();

        // Phase 1: Create keystore and seal a DEK.
        let salt = PoolWrappingKey::generate_salt();
        let wk_old = PoolWrappingKey::derive("initial passphrase", &salt).unwrap();
        let dek = DatasetDEK::generate();

        let sealed = KeyManager::seal_dek(&dek, &wk_old, "mydataset", 1).unwrap();

        {
            let store_opts = StoreOptions::test_fast();
            let mut ks = KeyStore::open_with_options(pool_path, store_opts, salt).unwrap();
            ks.store_sealed_dek(&sealed).unwrap();
        }

        // Phase 2: Rotate the wrapping key.
        let new_salt = PoolWrappingKey::generate_salt();
        {
            let store_opts = StoreOptions::test_fast();
            let mut ks = KeyStore::open_with_options(pool_path, store_opts, salt).unwrap();

            let datasets = ks.list_datasets().unwrap();
            assert_eq!(datasets.len(), 1);
            assert_eq!(datasets[0], "mydataset");

            let stats = KeyRotation::rekey_wrapping_key(
                "initial passphrase",
                "rotated passphrase",
                &new_salt,
                &mut ks,
            )
            .unwrap();
            assert_eq!(stats.keys_rotated, 1);
        }

        // Phase 3: Verify the DEK is recoverable with the new wrapping key.
        {
            let store_opts = StoreOptions::test_fast();
            let ks = KeyStore::open_with_options(pool_path, store_opts, new_salt).unwrap();

            let loaded = ks.load_sealed_dek("mydataset").unwrap().unwrap();
            assert_eq!(loaded.kek_generation, 2); // was 1, incremented by rotation

            let wk_new = PoolWrappingKey::derive("rotated passphrase", &new_salt).unwrap();
            let unsealed = KeyManager::unseal_dek(&loaded, &wk_new).unwrap();
            assert_eq!(dek.as_bytes(), unsealed.as_bytes());

            // Old wrapping key should no longer work.
            let wk_old2 = PoolWrappingKey::derive("initial passphrase", &salt).unwrap();
            assert!(KeyManager::unseal_dek(&loaded, &wk_old2).is_err());
        }
    }

    /// Verify that rotation fails with wrong old passphrase.
    #[test]
    fn rotate_with_wrong_old_passphrase_fails() {
        let dir = TempDir::new().unwrap();
        let pool_path = dir.path();

        let salt = PoolWrappingKey::generate_salt();
        let wk = PoolWrappingKey::derive("correct", &salt).unwrap();
        let dek = DatasetDEK::generate();
        let sealed = KeyManager::seal_dek(&dek, &wk, "ds", 1).unwrap();

        {
            let store_opts = StoreOptions::test_fast();
            let mut ks = KeyStore::open_with_options(pool_path, store_opts, salt).unwrap();
            ks.store_sealed_dek(&sealed).unwrap();
        }

        let new_salt = PoolWrappingKey::generate_salt();
        {
            let store_opts = StoreOptions::test_fast();
            let mut ks = KeyStore::open_with_options(pool_path, store_opts, salt).unwrap();

            let result = KeyRotation::rekey_wrapping_key(
                "wrong passphrase",
                "new passphrase",
                &new_salt,
                &mut ks,
            );
            assert!(result.is_err());
        }

        // DEK still recoverable with old key.
        {
            let store_opts = StoreOptions::test_fast();
            let ks = KeyStore::open_with_options(pool_path, store_opts, salt).unwrap();
            let loaded = ks.load_sealed_dek("ds").unwrap().unwrap();
            assert_eq!(loaded.kek_generation, 1); // unchanged
            let unsealed = KeyManager::unseal_dek(&loaded, &wk).unwrap();
            assert_eq!(dek.as_bytes(), unsealed.as_bytes());
        }
    }

    /// Rotation is idempotent: running it twice with the same credentials
    /// succeeds both times.
    #[test]
    fn rotate_twice_succeeds() {
        let dir = TempDir::new().unwrap();
        let pool_path = dir.path();

        let salt = PoolWrappingKey::generate_salt();
        let wk1 = PoolWrappingKey::derive("p1", &salt).unwrap();
        let dek = DatasetDEK::generate();
        let sealed = KeyManager::seal_dek(&dek, &wk1, "ds", 1).unwrap();

        {
            let store_opts = StoreOptions::test_fast();
            let mut ks = KeyStore::open_with_options(pool_path, store_opts, salt).unwrap();
            ks.store_sealed_dek(&sealed).unwrap();
        }

        let salt2 = PoolWrappingKey::generate_salt();
        {
            let store_opts = StoreOptions::test_fast();
            let mut ks = KeyStore::open_with_options(pool_path, store_opts, salt).unwrap();
            KeyRotation::rekey_wrapping_key("p1", "p2", &salt2, &mut ks).unwrap();
        }

        let salt3 = PoolWrappingKey::generate_salt();
        {
            let store_opts = StoreOptions::test_fast();
            let mut ks = KeyStore::open_with_options(pool_path, store_opts, salt2).unwrap();
            let stats = KeyRotation::rekey_wrapping_key("p2", "p3", &salt3, &mut ks).unwrap();
            assert_eq!(stats.keys_rotated, 1);
        }

        // Recoverable with p3/salt3
        {
            let store_opts = StoreOptions::test_fast();
            let ks = KeyStore::open_with_options(pool_path, store_opts, salt3).unwrap();
            let loaded = ks.load_sealed_dek("ds").unwrap().unwrap();
            assert_eq!(loaded.kek_generation, 3);
            let wk3 = PoolWrappingKey::derive("p3", &salt3).unwrap();
            let unsealed = KeyManager::unseal_dek(&loaded, &wk3).unwrap();
            assert_eq!(dek.as_bytes(), unsealed.as_bytes());
        }
    }

    /// Multiple datasets all get rotated together.
    #[test]
    fn rotate_multiple_datasets() {
        let dir = TempDir::new().unwrap();
        let pool_path = dir.path();

        let salt = PoolWrappingKey::generate_salt();
        let wk_old = PoolWrappingKey::derive("start", &salt).unwrap();
        let dek = DatasetDEK::generate();

        {
            let store_opts = StoreOptions::test_fast();
            let mut ks = KeyStore::open_with_options(pool_path, store_opts, salt).unwrap();
            for i in 0..5 {
                let sealed = KeyManager::seal_dek(&dek, &wk_old, &format!("ds-{i}"), 1).unwrap();
                ks.store_sealed_dek(&sealed).unwrap();
            }
        }

        let new_salt = PoolWrappingKey::generate_salt();
        {
            let store_opts = StoreOptions::test_fast();
            let mut ks = KeyStore::open_with_options(pool_path, store_opts, salt).unwrap();
            let stats =
                KeyRotation::rekey_wrapping_key("start", "finish", &new_salt, &mut ks).unwrap();
            assert_eq!(stats.keys_rotated, 5);
        }

        {
            let store_opts = StoreOptions::test_fast();
            let ks = KeyStore::open_with_options(pool_path, store_opts, new_salt).unwrap();
            let wk_new = PoolWrappingKey::derive("finish", &new_salt).unwrap();
            let mut ds = ks.list_datasets().unwrap();
            ds.sort();
            assert_eq!(ds.len(), 5);

            for i in 0..5 {
                let loaded = ks.load_sealed_dek(&format!("ds-{i}")).unwrap().unwrap();
                assert_eq!(loaded.kek_generation, 2);
                let unsealed = KeyManager::unseal_dek(&loaded, &wk_new).unwrap();
                assert_eq!(dek.as_bytes(), unsealed.as_bytes());
            }
        }
    }

}
