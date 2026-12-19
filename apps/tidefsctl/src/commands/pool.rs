// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Pool command: manage TideFS storage pools.
//
// This module implements the `tidefsctl pool` subcommand group, delegating
// to the respective production crates for each operation.  The verb surface
// mirrors the operator/UAPI lifecycle: create, owner-mediated import/export,
// destroy, mount, scan, status, integrity-check, scrub, and repair.
//
// # Pool create
//
// `tidefsctl pool create <pool-name> --devices <device>...` bootstraps a
// TideFS pool on block devices, or regular files in hidden development mode, by calling
// [`tidefs_pool_import::create::PoolCreator::create_pool`] with
// `RedundancyPolicy::replicated(1)` for the default initial command shape.  The
// create path writes dual-copy pool labels and an initial committed root
// (epoch 1), then imports and mounts its root filesystem unless --no-mount is set.
//
// Regular-file device creation is only available behind the `--file-devices`
// development flag.  Without this flag only real block devices are accepted
// (checked via `is_block_device` on the path).

use std::io::{self, Write};
use std::os::unix::fs::FileTypeExt;

use std::path::PathBuf;
use std::process;

use clap::Parser;
use tidefs_dataset_properties::{self, PropertySet};
use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy};
use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
use tidefs_vfs_engine::{LivePoolAdminArg, LivePoolAdminArgs};

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
pub enum ImportOwner {
    /// Start the local userspace owner (FUSE for filesystems)
    #[value(alias = "fuse")]
    Userspace,
    /// Hold a clean read-only ordinary singleton Pool in the native kernel
    #[value(alias = "native")]
    Kernel,
}

#[derive(Parser, Debug)]
pub enum PoolCommand {
    /// Initialize host RAM cache slots or change the count after reservations drain
    CacheRamSlots {
        /// Number of enabled 40 MiB slots (0 through 32)
        #[arg(value_parser = clap::value_parser!(u8).range(0..=32))]
        count: u8,
        /// Install the policy and all slot files before starting any carriers
        #[arg(long)]
        initialize: bool,
    },

    /// Create a local pool and mount its root filesystem
    #[command(visible_alias = "mk")]
    Create {
        /// Pool name (max 255 bytes UTF-8)
        #[arg(value_parser = parse_pool_name)]
        pool_name: String,

        /// One or more block devices
        #[arg(short = 'd', long = "devices", required = true, num_args = 1..)]
        devices: Vec<PathBuf>,

        /// Redundancy policy: single (default), replicated=N, or erasure=D+P
        #[arg(short = 'r', long = "redundancy", default_value = "single")]
        redundancy: String,

        /// Set to `encryption` with --no-mount to prepare an encrypted Pool
        #[arg(long = "feature-flags", default_value = "")]
        feature_flags: String,

        /// New path for the sealed Pool key envelope (84-byte VEKF file).
        /// Required with --feature-flags encryption. Encrypted filesystem mounts are unsupported.
        #[arg(long = "encryption-envelope", value_name = "PATH")]
        encryption_envelope: Option<PathBuf>,

        /// Output as JSON
        #[arg(long = "json")]
        json: bool,

        /// Create an exported pool without starting a FUSE owner
        #[arg(long, conflicts_with = "mountpoint")]
        no_mount: bool,

        /// Write zeroes over each fresh member before pool initialization.
        /// The canonical path requires a new append-only regular file.
        #[arg(long = "zero", conflicts_with_all = ["reclaimable", "replayable", "external_volume", "external_pack_slots"])]
        zero: bool,

        /// Mount the root filesystem at this new directory instead of the default runtime path
        #[arg(long, conflicts_with = "canonical_member")]
        mountpoint: Option<PathBuf>,

        /// Allow regular files as pool devices (development only)
        #[arg(long = "file-devices", hide = true)]
        file_devices: bool,

        /// Create a canonical pool on one new file. Pool and member IDs are 32 hex digits.
        /// Requires --file-devices and --member-bytes. Never formats an existing path.
        #[arg(long, requires_all = ["file_devices", "member_bytes"], conflicts_with_all = ["redundancy", "feature_flags", "encryption_envelope"])]
        canonical_member: Option<String>,

        /// Exact new member file size in bytes, including both label areas.
        #[arg(long, requires = "canonical_member")]
        member_bytes: Option<tidefs_vfs_engine::ByteSize>,
        /// Use a new reclaimable member permitting live slot reuse; never converts existing files.
        #[arg(long, requires = "canonical_member")]
        reclaimable: bool,
        /// Use the replayable local software root window on a new member only.
        #[arg(long, requires = "canonical_member", conflicts_with_all = ["reclaimable", "external_volume", "external_pack_slots"])]
        replayable: bool,
        /// New single-pack member for volumes with an authoritative local pack.
        #[arg(long, requires = "canonical_member", conflicts_with = "reclaimable")]
        external_volume: bool,
        /// New pack-bank volume member with 2..16 separately addressed local pack slots.
        #[arg(long,requires="canonical_member",conflicts_with_all=["reclaimable","external_volume"],value_parser=clap::value_parser!(u8).range(2..=16))]
        external_pack_slots: Option<u8>,
    },

    /// Scan devices for pool labels (discovery)
    Scan {
        /// Devices to scan for pool labels
        #[arg(short = 'd', long = "devices", required = true, num_args = 1..)]
        devices: Vec<PathBuf>,

        /// Read both canonical identity labels; does not verify roots or import a member.
        #[arg(long)]
        canonical: bool,

        /// Output as JSON
        #[arg(long = "json")]
        json: bool,
    },

    /// List pools with a reachable userspace owner
    #[command(visible_alias = "ls")]
    List {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Show status for one pool or all live userspace pools
    Status {
        /// Pool name; omit to query all live userspace pools
        pool_name: Option<String>,

        /// Devices for offline status when no local owner holds the Pool
        #[arg(short = 'd', long = "devices", num_args = 1.., requires = "pool_name")]
        devices: Option<Vec<PathBuf>>,

        /// Inspect an offline canonical member file; pool name must be its 32-hex ID.
        #[arg(long, requires = "devices")]
        canonical_member: Option<String>,
        /// Reject a selected root older than this independently known generation.
        #[arg(long, requires = "canonical_member")]
        minimum_generation: Option<u64>,
        /// Confirm that the selected canonical root matches this inspected digest.
        #[arg(long, requires = "canonical_member")]
        expected_root_digest: Option<blake3::Hash>,
        /// Scan the canonical free suffix for abandoned writes and calculate takeover space.
        #[arg(long, requires = "canonical_member")]
        check_append_space: bool,
        /// Sample mounted read-cache stats without querying full Pool status
        #[arg(long, requires_all = ["pool_name", "json"], conflicts_with = "devices")]
        cache_only: bool,
        /// Sample mounted payload and GETATTR counters without residency or charge lookups
        #[arg(long, requires_all = ["pool_name", "json"], conflicts_with_all = ["devices", "cache_only"])]
        cache_activity_only: bool,
        /// Repeat activity-only status in one process, one JSON object per line
        #[arg(long, requires = "cache_activity_only", value_parser = clap::value_parser!(u64).range(20..=60_000))]
        watch_ms: Option<u64>,
        /// Output as JSON
        #[arg(long = "json")]
        json: bool,
    },

    /// Destroy a pool through its live owner, or offline with explicit devices
    #[command(visible_alias = "rm")]
    Destroy {
        /// Pool name. Imported pools route to the live owner.
        pool_name: String,

        /// Devices that belong to an exported/offline pool
        #[arg(short = 'd', long = "devices", num_args = 1..)]
        devices: Option<Vec<PathBuf>>,

        /// Confirm the exact Pool UUID reported by pool scan or inspect
        #[arg(long, requires = "devices")]
        confirm_uuid: Option<String>,

        /// Request force; never bypasses UUID confirmation or ownership
        #[arg(long = "force")]
        force: bool,

        /// Zero the superblock region on each device
        #[arg(long = "zero-superblock")]
        zero_superblock: bool,

        /// Output as JSON
        #[arg(long = "json")]
        json: bool,
    },

    /// Start a userspace pool owner and mount the root filesystem by default
    Import {
        /// Name of the pool.
        #[arg(value_parser = parse_pool_name)]
        pool_name: String,

        /// Select the userspace or native kernel owner.
        #[arg(long, value_enum, default_value = "userspace")]
        owner: ImportOwner,

        /// Import an exported pool from these member devices
        #[arg(short = 'd', long = "devices", num_args = 1..)]
        devices: Option<Vec<PathBuf>>,

        /// Mount the root filesystem at this path (requires --devices)
        #[arg(long)]
        mountpoint: Option<PathBuf>,

        /// Keep the imported owner live without mounting filesystems
        #[arg(long)]
        no_mount: bool,

        /// Serve in this process instead of starting a background owner
        #[arg(long, requires = "devices", conflicts_with_all = ["lock_dir", "json"])]
        foreground: bool,

        // Validation mount helpers use umount(8) and wait for owner exit.
        #[arg(long, hide = true, requires_all = ["foreground", "mountpoint"], conflicts_with = "no_mount")]
        exit_on_unmount: bool,

        /// Import only one surviving mirror member with read-only FUSE and scoped rebuild authority
        #[arg(long, requires_all = ["foreground", "mountpoint", "read_only"], conflicts_with = "no_mount")]
        rebuild_only: bool,

        #[command(flatten)]
        fuse: super::mount::InitialFuseArgs,

        #[cfg(feature = "cluster")]
        #[command(flatten)]
        lease: super::mount::ClusterImportArgs,

        /// Import read-only; refuses if the pool already has a writable owner
        #[arg(long = "read-only")]
        read_only: bool,

        /// Allow bounded synchronous range writes in a kernel-owned filesystem.
        #[arg(long)]
        range_writes: bool,

        /// Import lock directory (only /run/tidefs/import is supported)
        #[arg(long = "lock-dir")]
        lock_dir: Option<PathBuf>,

        /// Sealed Pool key envelope (not supported for userspace filesystem import)
        #[arg(long = "encryption-envelope", value_name = "PATH")]
        encryption_envelope: Option<PathBuf>,

        /// Exact Pool selected by the background launcher.
        #[arg(long, hide = true, requires_all = ["foreground", "devices"], value_parser = parse_import_uuid)]
        expected_pool_uuid: Option<[u8; 16]>,

        /// Output as JSON
        #[arg(long = "json")]
        json: bool,
    },

    /// Export (deactivate) a pool
    Export {
        /// Pool name to export
        pool_name: String,

        /// Select the explicitly imported kernel owner rather than userspace
        #[arg(long, value_enum, default_value_t = ImportOwner::Userspace)]
        owner: ImportOwner,

        /// Devices for offline export; omit to export through the live pool owner
        #[arg(short = 'd', long = "devices", num_args = 1..)]
        devices: Option<Vec<PathBuf>>,

        /// Force export even if storage objects are mounted or exported
        #[arg(long = "force")]
        force: bool,

        /// Output the export result as JSON
        #[arg(long)]
        json: bool,
    },

    /// Check the mounted filesystem, or one filesystem on an exported Pool
    IntegrityCheck {
        /// Pool name. Without --dataset, imported Pools route to the live owner.
        #[arg(value_parser = parse_pool_name)]
        pool: String,

        /// Retired directory object-store scan mode.
        #[arg(
            short = 'b',
            long = "backing-dir",
            hide = true,
            value_parser = crate::commands::reject_directory_pool_media_value
        )]
        backing_dir: Option<PathBuf>,

        /// Output as JSON
        #[arg(long = "json")]
        json: bool,

        /// Unsupported for a filesystem integrity check; omit this option
        #[arg(long = "max-records")]
        max_records: Option<u64>,

        /// Unsupported for a filesystem integrity check; omit this option
        #[arg(long = "max-bytes")]
        max_bytes: Option<tidefs_vfs_engine::ByteSize>,

        /// Device paths for pool-label, committed-root, and intent-log checks
        #[arg(short = 'd', long = "devices", num_args = 1..)]
        devices: Option<Vec<PathBuf>>,

        /// Filesystem path within the exported Pool (default: root for offline checks).
        #[arg(
            long,
            requires = "devices",
            conflicts_with_all = ["backing_dir", "canonical_member"],
            value_parser = crate::parser::parse_dataset_path,
        )]
        dataset: Option<String>,

        /// Verify one offline canonical member file; pool must be its 32-hex ID.
        #[arg(long, requires = "devices", conflicts_with_all = ["backing_dir", "max_records", "max_bytes"])]
        canonical_member: Option<String>,
        /// Reject a selected canonical root older than this generation.
        #[arg(long, requires = "canonical_member")]
        minimum_generation: Option<u64>,
        /// Confirm the selected canonical root against an independently known digest.
        #[arg(long, requires = "canonical_member")]
        expected_root_digest: Option<blake3::Hash>,
    },

    /// Scrub current mounted filesystem content through the live Pool owner
    Scrub {
        /// Pool name. A reachable live owner is required.
        #[arg(value_parser = parse_pool_name)]
        pool: String,

        /// Output the completed scrub report as JSON
        #[arg(long = "json")]
        json: bool,
    },

    /// Repair a replica through its live owner, or root descriptor copies on an offline canonical member
    Repair {
        /// Pool name, or its 32-digit hexadecimal ID for canonical descriptor repair
        #[arg(value_parser = parse_pool_name)]
        pool: String,

        /// Repair root descriptors only, on one offline canonical member with this 32-hex ID.
        #[arg(long, requires_all = ["devices", "expected_root_digest"])]
        canonical_member: Option<String>,

        /// Path of the regular file holding that member.
        #[arg(short = 'd', long = "devices", requires = "canonical_member")]
        devices: Option<PathBuf>,

        /// Exact 64-hex digest of the root to preserve, as reported by pool status.
        #[arg(long, requires = "canonical_member")]
        expected_root_digest: Option<blake3::Hash>,

        /// Output the completed or refused repair report as JSON
        #[arg(long = "json")]
        json: bool,
    },

    /// Rotate the Pool wrapping key and re-wrap every sealed object key
    RotateKey(super::dataset::PoolRotateKeyArgs),

    /// Get a typed pool property value with source annotation
    Get {
        /// Pool name (imported-pool identity; routed through the live owner)
        pool: String,

        /// Property name or `all` (e.g. "space.used")
        property: String,

        /// Block devices for offline/not-yet-imported property access
        #[arg(short = 'd', long = "devices", num_args = 1..)]
        devices: Option<Vec<PathBuf>>,

        /// Emit machine-parseable JSON
        #[arg(long)]
        json: bool,
    },

    /// Set a typed pool property value with validation
    Set {
        /// Pool name (imported-pool identity; routed through the live owner)
        pool: String,

        /// Property assignment in key=value form (e.g. "space.quota=1073741824")
        assignment: String,

        /// Block devices for offline/not-yet-imported property access
        #[arg(short = 'd', long = "devices", num_args = 1..)]
        devices: Option<Vec<PathBuf>>,
    },

    /// List effective pool properties and read-only measurements
    ListProps {
        /// Pool name (imported-pool identity; routed through the live owner)
        pool: String,

        /// Block devices for offline/not-yet-imported property access
        #[arg(short = 'd', long = "devices", num_args = 1..)]
        devices: Option<Vec<PathBuf>>,

        /// Filter properties by family (e.g. "space", "integrity")
        #[arg(long = "family", short = 'f')]
        family: Option<String>,
    },
}

fn parse_pool_name(value: &str) -> Result<String, String> {
    if value.is_empty() {
        return Err("pool name must not be empty".to_string());
    }
    if value.contains('/') {
        return Err(
            "pool name must be a pool identity, not a device path; pass devices with --devices"
                .to_string(),
        );
    }
    Ok(value.to_string())
}

// ---------------------------------------------------------------------------
// Command handler
// ---------------------------------------------------------------------------

/// Dispatch the parsed `PoolCommand` to the appropriate handler.
pub fn handle_pool(cmd: PoolCommand) {
    match cmd {
        PoolCommand::CacheRamSlots { count, initialize } => {
            let _local = super::authz::require_local_only("pool cache-ram-slots");
            #[cfg(target_os = "linux")]
            let change = if initialize {
                tidefs_cache_core::initialize_mounted_ram_slots(count).map(|()| None)
            } else {
                tidefs_cache_core::set_mounted_ram_slots(count).map(Some)
            };
            #[cfg(not(target_os = "linux"))]
            let change: std::io::Result<Option<u8>> = Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported, "host RAM cache policy requires Linux",
            ));
            let receipt = match change {
                Ok(Some(old)) => format!("Configured host RAM cache slots: {old} -> {count}"),
                Ok(None) => format!("Initialized host RAM cache slots: {count}"),
                Err(error) => {
                    eprintln!("pool cache-ram-slots: {error}");
                    process::exit(1);
                }
            };
            if let Err(error) = try_write_pool_stdout(|out| writeln!(out, "{receipt}")) {
                let mut stderr = io::stderr().lock();
                let _ = writeln!(stderr, "{receipt}");
                let _ = writeln!(stderr, "tidefsctl pool cache-ram-slots: failed to write stdout: {error}");
                process::exit(1);
            }
        }
        PoolCommand::Create {
            pool_name,
            devices,
            redundancy,
            feature_flags,
            encryption_envelope,
            json,
            file_devices,
            no_mount,
            zero,
            mountpoint,
            canonical_member,
            member_bytes,
            reclaimable,
            replayable,
            external_volume,
            external_pack_slots,
        } => {
            let _guard = super::authz::require_local_only("pool create");
            if let Some(member) = canonical_member {
                let bytes = member_bytes.expect("required by clap");
                let size = if json {
                    bytes.resolve(crate::output::units()).unwrap_or_else(|error| {
                        exit_canonical_create_error(
                            &format!("invalid --member-bytes: {error}"),
                            2,
                            true,
                        )
                    })
                } else {
                    crate::output::size_or_exit("--member-bytes", bytes)
                };
                if let Err(e) = create_canonical_member(
                    &pool_name,
                    &member,
                    &devices,
                    size,
                    reclaimable,
                    replayable,
                    external_volume,
                    external_pack_slots,
                    zero,
                    json,
                ) {
                    exit_canonical_create_error(&e, 1, json);
                }
            } else {
                handle_pool_create(
                    pool_name,
                    devices,
                    redundancy,
                    feature_flags,
                    encryption_envelope,
                    json,
                    file_devices,
                    zero,
                    (!no_mount).then_some(mountpoint.as_deref()),
                )
            }
        }

        PoolCommand::Import {
            pool_name,
            owner,
            devices,
            mountpoint,
            no_mount,
            foreground,
            exit_on_unmount,
            rebuild_only,
            fuse,
            #[cfg(feature = "cluster")]
            lease,
            read_only,
            range_writes,
            lock_dir,
            encryption_envelope,
            expected_pool_uuid,
            json,
        } => handle_pool_import(
            pool_name,
            owner,
            devices,
            mountpoint,
            no_mount,
            foreground,
            exit_on_unmount,
            rebuild_only,
            fuse,
            #[cfg(feature = "cluster")]
            lease,
            read_only,
            range_writes,
            lock_dir,
            encryption_envelope,
            expected_pool_uuid,
            json,
        ),
        PoolCommand::Status {
            pool_name,
            devices,
            canonical_member,
            minimum_generation,
            expected_root_digest,
            check_append_space,
            cache_only,
            cache_activity_only,
            watch_ms,
            json,
        } => {
            let Some(pool_name) = pool_name else {
                super::live_owner::report_inventory(
                    "pool",
                    "status",
                    json,
                    LivePoolAdminArgs::default(),
                );
                return;
            };
            if cache_only || cache_activity_only {
                let mut args = LivePoolAdminArgs([("cache_only".into(), LivePoolAdminArg::Bool(true))].into());
                if cache_activity_only {
                    args.0.insert("activity_only".into(), LivePoolAdminArg::Bool(true));
                }
                if let Some(interval) = watch_ms {
                    if let Err(message) = super::live_owner::watch_cache_activity(&pool_name, args, interval) {
                        eprintln!("tidefsctl pool status: {message}");
                        process::exit(1);
                    }
                    return;
                }
                super::live_owner::route_unique_reachable_owner_with_format_and_args(
                    "pool", "status", &pool_name, json, args,
                );
            }
            if let Some(member) = canonical_member {
                if let Err(e) = canonical_status(
                    &pool_name,
                    &member,
                    devices.as_deref().unwrap_or(&[]),
                    tidefs_local_member::RootExpectation {
                        minimum_generation: minimum_generation.unwrap_or(0),
                        expected_digest: expected_root_digest.map(|d| *d.as_bytes()),
                    },
                    check_append_space,
                    json,
                ) {
                    if json {
                        exit_offline_status_error(&pool_name, None, true, &e);
                    }
                    eprintln!("tidefsctl pool status: {e}");
                    process::exit(1);
                }
            } else {
                handle_pool_status(pool_name, devices, json)
            }
        }
        PoolCommand::Scan {
            devices,
            canonical,
            json,
        } => {
            if canonical {
                if let Err(e) = scan_canonical_labels(&devices, json) {
                    exit_pool_scan_error("tidefsctl pool scan", json, &e);
                }
            } else {
                handle_pool_scan(devices, json)
            }
        }
        PoolCommand::List { json } => {
            super::live_owner::report_inventory("pool", "list", json, LivePoolAdminArgs::default());
        }
        PoolCommand::Export {
            pool_name,
            devices,
            force,
            owner,
            json,
        } => handle_pool_export(pool_name, devices, force, owner, json),
        PoolCommand::Destroy {
            pool_name,
            devices,
            force,
            confirm_uuid,
            zero_superblock,
            json,
        } => handle_pool_destroy(pool_name, devices, confirm_uuid, force, zero_superblock, json),
        PoolCommand::IntegrityCheck {
            pool,
            backing_dir,
            json,
            max_records,
            max_bytes,
            devices,
            dataset,
            canonical_member,
            minimum_generation,
            expected_root_digest,
        } => {
            if let Some(member) = canonical_member {
                check_canonical_integrity(
                    &pool,
                    &member,
                    devices.as_deref().unwrap_or(&[]),
                    tidefs_local_member::RootExpectation {
                        minimum_generation: minimum_generation.unwrap_or(0),
                        expected_digest: expected_root_digest.map(|d| *d.as_bytes()),
                    },
                    json,
                );
            } else {
                handle_pool_integrity_check(
                    pool,
                    backing_dir,
                    json,
                    max_records.is_some(),
                    max_bytes.is_some(),
                    devices,
                    dataset,
                );
            }
        }
        PoolCommand::Scrub { pool, json } => handle_pool_scrub(pool, json),
        PoolCommand::Repair {
            pool,
            canonical_member,
            devices,
            expected_root_digest,
            json,
        } => {
            let _guard = super::authz::require_local_only("pool repair");
            let result = match (canonical_member, devices, expected_root_digest) {
                (Some(member), Some(path), Some(digest)) => {
                    repair_canonical_roots(&pool, &member, &path, digest, json)
                }
                (None, None, None) => {
                    super::live_owner::route_unique_reachable_owner_with_format_and_args(
                        "pool",
                        "repair",
                        &pool,
                        json,
                        LivePoolAdminArgs::default(),
                    )
                }
                _ => Err(
                    "canonical repair requires a member ID, file path and expected root digest"
                        .into(),
                ),
            };
            if let Err(e) = result {
                if json {
                    let report = serde_json::json!({"ok": false, "command": "pool repair", "error": e});
                    write_pool_stdout(
                        "repair",
                        Some(format_args!("tidefsctl pool repair: {e}")),
                        |out| writeln!(out, "{report}"),
                    );
                } else {
                    eprintln!("tidefsctl pool repair: {e}");
                }
                process::exit(1);
            }
        }
        PoolCommand::RotateKey(args) => super::dataset::handle_pool_rotate_key(args),
        PoolCommand::Get {
            property,
            pool,
            devices,
            json,
        } => handle_pool_get(&pool, devices.as_deref(), &property, json),
        PoolCommand::Set {
            assignment,
            pool,
            devices,
        } => handle_pool_set(&pool, devices.as_deref(), &assignment),
        PoolCommand::ListProps {
            pool,
            devices,
            family,
        } => handle_pool_list_props(&pool, devices.as_deref(), family.as_deref()),
    }
}

fn handle_pool_scrub(pool: String, json: bool) -> ! {
    super::live_owner::route_unique_reachable_owner_with_format_and_args(
        "pool", "scrub", &pool, json, LivePoolAdminArgs::default(),
    )
}

fn repair_canonical_roots(
    pool: &str,
    member: &str,
    path: &std::path::Path,
    digest: blake3::Hash,
    json: bool,
) -> Result<(), String> {
    use tidefs_local_member::{LocalPool, MemberIdentity};
    let id = MemberIdentity {
        pool: canonical_id(pool)?,
        member: canonical_id(member)?,
    };
    let (labeled, repaired) =
        LocalPool::repair_labeled(path, id, *digest.as_bytes()).map_err(|e| e.to_string())?;
    let stamp = labeled.stamp;
    let generation = stamp.generation;
    let outcome = format!("Repaired {repaired} root descriptor copies on member {member}; preserved generation {generation} ({digest})");
    write_pool_stdout("repair", Some(format_args!("{outcome}")), |out| {
        if json {
            let report = serde_json::json!({
                "format": labeled.format.name(),
                "pool_id": canonical_hex(id.pool),
                "member_id": canonical_hex(id.member),
                "generation": generation.get(),
                "root_digest": digest.to_hex().as_str(),
                "repaired_root_copies": repaired,
            });
            writeln!(out, "{report}")
        } else {
            writeln!(out, "{outcome}")
        }
    });
    Ok(())
}

// ---------------------------------------------------------------------------
// pool create
// ---------------------------------------------------------------------------

fn handle_pool_create(
    pool_name: String,
    devices: Vec<PathBuf>,
    redundancy: String,
    feature_flags: String,
    encryption_envelope: Option<PathBuf>,

    json: bool,
    file_devices: bool,
    zero: bool,
    automatic_mount: Option<Option<&std::path::Path>>,
) {
    let refuse = |prefix: Option<&str>, error: &str| -> ! {
        let output_error = if json {
            let report = serde_json::json!({"ok": false, "created": false, "pool_name": pool_name, "error": error});
            try_write_pool_stdout(|stdout| writeln!(stdout, "{report}")).err()
        } else {
            None
        };
        if !json || output_error.is_some() {
            let mut stderr = io::stderr().lock();
            if let Some(prefix) = prefix {
                let _ = writeln!(stderr, "{prefix}: {error}");
            } else {
                let _ = writeln!(stderr, "{error}");
            }
            if let Some(output_error) = output_error {
                let _ = writeln!(stderr, "tidefsctl pool create: failed to write JSON refusal to stdout: {output_error}");
            }
        }
        process::exit(1)
    };
    let encrypt_pool = match feature_flags.as_str() {
        "" => false,
        "encryption" => true,
        _ => refuse(
            Some("tidefsctl pool create"),
            &format!(
                "unsupported --feature-flags value {feature_flags:?}; \
                 use 'encryption' alone or omit the option.\n\
                 Set per-filesystem features with 'tidefsctl filesystem set-strategy' after creation."
            ),
        ),
    };
    use tidefs_pool_import::create::{CreateError, PoolCreateConfig, PoolCreator};

    PoolCreator::validate_name_length(&pool_name)
        .unwrap_or_else(|error| refuse(Some("tidefsctl pool create"), &error.to_string()));

    if !encrypt_pool && encryption_envelope.is_some() {
        refuse(
            Some("tidefsctl pool create"),
            "--encryption-envelope requires --feature-flags encryption",
        );
    }
    if encrypt_pool && automatic_mount.is_some() {
        refuse(
            Some("tidefsctl pool create"),
            &format!(
                "{}; use --no-mount to prepare an exported encrypted Pool",
                tidefs_pool_import::ImportError::EncryptedFilesystemMountUnsupported
            ),
        );
    }

    // --- validate redundancy policy ---
    let policy = parse_pool_redundancy_policy(&redundancy)
        .unwrap_or_else(|error| refuse(Some("tidefsctl"), &error));

    if automatic_mount.is_some() {
        if let Err(err) = PoolRedundancyPolicy::from_label_policy(policy).ensure_available() {
            refuse(
                Some("tidefsctl pool create"),
                &format!(
                    "cannot automatically mount this redundancy policy: {err}; \
                     use --no-mount to prepare exported members for another build"
                ),
            );
        }
    }

    if let Err(err) = validate_pool_create_device_paths(&devices, file_devices) {
        refuse(Some("tidefsctl"), &err);
    }

    if encrypt_pool && encryption_envelope.is_none() {
        refuse(
            Some("tidefsctl pool create"),
            "--feature-flags encryption requires --encryption-envelope <PATH>",
        );
    }
    let root_auth_key = (encrypt_pool || automatic_mount.is_some()).then(|| {
        super::required_root_authentication_key("pool create")
            .unwrap_or_else(|error| refuse(None, &error))
    });
    let mut automatic_mount = automatic_mount.map(|path| {
        super::auto_mount::AutoMount::prepare(path)
            .unwrap_or_else(|error| refuse(Some("tidefsctl pool create"), &error))
    });

    // --- create the pool ---
    // When encryption is requested, generate the pool encryption key
    // upfront and pass it to the config. The key is obtained via the
    // secret-handle/key-lease boundary: passphrase -> PoolWrappingKey ->
    // PoolEncryptionSecretHandle.issue_lease() -> lease.into_key().
    let encryption_key: Option<tidefs_encryption::StoreKey> = if encrypt_pool {
        Some(tidefs_encryption::StoreKey::generate())
    } else {
        None
    };

    let config = PoolCreateConfig {
        clustered: false,
        pool_name: pool_name.clone(),
        pool_guid: automatic_mount.as_ref().map(|mount| mount.uuid),
        redundancy: policy,
        encryption_key,
    };

    let wrapping_key = encrypt_pool.then(|| {
        root_auth_key.expect("checked encryption key before create").as_bytes32()
    });
    let envelope = encryption_envelope.as_deref().zip(wrapping_key.as_ref());
    let result = PoolCreator::create_pool_with_media_policy(&devices, &config, file_devices, zero, envelope);
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(err) => {
            drop(automatic_mount);
            // Match exhaustively so any new error must select a report.
            match &err {
                CreateError::EnvelopePublication { path, created_by_attempt, .. } => {
                    let recovery = "a new envelope file was created but publication could not be confirmed; inspect it before retrying";
                    let output_error = if json {
                        let mut report = serde_json::json!({
                            "ok": false,
                            "created": false,
                            "pool_name": pool_name,
                            "kind": if *created_by_attempt { "envelope_publication_unconfirmed" } else { "envelope_publication_refused" },
                            "envelope_created_by_attempt": created_by_attempt,
                            "error": err.to_string(),
                        });
                        if let Some(path) = path.to_str() {
                            report["envelope_path"] = serde_json::json!(path);
                        }
                        if *created_by_attempt {
                            report["recovery"] = serde_json::json!(recovery);
                        }
                        try_write_pool_stdout(|stdout| writeln!(stdout, "{report}")).err()
                    } else {
                        None
                    };
                    if !json || output_error.is_some() {
                        let mut stderr = io::stderr().lock();
                        let _ = writeln!(stderr, "tidefsctl: pool create failed: {err}");
                        if *created_by_attempt {
                            let _ = writeln!(stderr, "Pool member initialization did not start; {recovery}");
                        } else if output_error.is_some() {
                            let _ = writeln!(stderr, "Envelope publication was refused; Pool member initialization did not start");
                        }
                        if let Some(error) = output_error {
                            let _ = writeln!(stderr, "tidefsctl pool create: failed to write JSON report to stdout: {error}");
                        }
                    }
                    process::exit(1);
                }
                CreateError::MemberInitializationUnconfirmed { pool_guid, source } => {
                    let pool_guid = hex_guid(pool_guid);
                    let recovery = if encrypt_pool {
                        "inspect the supplied members before retrying; retain the encryption envelope"
                    } else {
                        "inspect the supplied members before retrying"
                    };
                    let output_error = if json {
                        let report = serde_json::json!({
                            "ok": false,
                            "kind": "member_initialization_unconfirmed",
                            "pool_name": pool_name,
                            "attempted_pool_guid": pool_guid,
                            "members_may_have_changed": true,
                            "error": source.to_string(),
                            "recovery": recovery,
                        });
                        let mut stdout = io::stdout().lock();
                        writeln!(stdout, "{report}").and_then(|()| stdout.flush()).err()
                    } else {
                        None
                    };
                    if !json || output_error.is_some() {
                        let mut stderr = io::stderr().lock();
                        let _ = writeln!(stderr, "tidefsctl: pool create failed: {source}");
                        let _ = writeln!(
                            stderr,
                            "Pool '{pool_name}' ({pool_guid}) creation is unconfirmed; members may have changed; {recovery}"
                        );
                        if let Some(error) = output_error {
                            let _ = writeln!(stderr, "tidefsctl pool create: failed to write JSON report to stdout: {error}");
                        }
                    }
                    process::exit(1);
                }
                CreateError::DeviceOpen { .. }
                | CreateError::DeviceLockBusy { .. }
                | CreateError::DeviceLockFailed { .. }
                | CreateError::DeviceTooSmall { .. }
                | CreateError::DeviceAlreadyLabeled { .. }
                | CreateError::Io { .. }
                | CreateError::Label(_)
                | CreateError::NameTooLong { .. }
                | CreateError::AmbiguousMedia { .. }
                | CreateError::ReplayKeyConflict { .. }
                | CreateError::Store(_)
                | CreateError::NoDevices
                | CreateError::InvalidRedundancyPolicy { .. }
                | CreateError::NotLocal { .. } => {
                    refuse(Some("tidefsctl: pool create failed"), &err.to_string());
                }
            }
        }
    };

    let owner = match automatic_mount.as_mut() {
        None => None,
        Some(mount) => {
            match mount.start(&outcome.pool_name, &devices, false) {
                Ok(owner) => Some((owner.pid, mount.mountpoint.clone().expect("create requested a mount"))),
                Err(err) => {
                    drop(automatic_mount);
                    if json {
                        let pool_guid = hex_guid(&outcome.pool_guid);
                        let report = serde_json::json!({
                            "ok": false,
                            "created": true,
                            "pool_name": outcome.pool_name,
                            "pool_guid": pool_guid,
                            "error": err,
                        });
                        if let Err(error) = try_write_pool_stdout(|stdout| writeln!(stdout, "{report}")) {
                            let mut stderr = io::stderr().lock();
                            let _ = writeln!(stderr,
                                "tidefsctl pool create: Pool '{}' ({pool_guid}) was created, but did not mount: {err}",
                                outcome.pool_name.escape_debug(),
                            );
                            let _ = writeln!(stderr,
                                "tidefsctl pool create: failed to write JSON report to stdout: {error}",
                            );
                        }
                    } else {
                        eprintln!("tidefsctl pool create: pool '{}' was created, but did not mount: {err}", outcome.pool_name);
                    }
                    process::exit(1);
                }
            }
        }
    };
    let state = if owner.is_some() {
        "ACTIVE".to_owned()
    } else {
        outcome.state.to_string()
    };

    // --- report ---
    let pool_guid = hex_guid(&outcome.pool_guid);
    let text_encryption = (encrypt_pool && !json).then(|| (
        encryption_envelope.as_deref().expect("checked envelope path"),
        outcome.encryption_key_fingerprint.as_deref().unwrap_or("none"),
    ));
    let delivered = if json {
        let json_out = serde_json::json!({
            "pool_name": outcome.pool_name,
            "pool_guid": pool_guid,
            "device_count": outcome.device_count,
            "redundancy_policy": outcome.redundancy.to_string(),
            "state": state,
            "mountpoint": owner.as_ref().map(|(_, path)| path),
            "owner_pid": owner.as_ref().map(|(pid, _)| pid),
            "committed_root_epoch": outcome.committed_root.epoch_number,
            "commit_group_id": outcome.committed_root.root.commit_group_id.0,
        });
        try_write_pool_stdout(|stdout| {
            serde_json::to_writer_pretty(&mut *stdout, &json_out)?;
            writeln!(stdout)
        })
    } else {
        try_write_pool_stdout(|stdout| {
            if let Some((path, fingerprint)) = text_encryption {
                writeln!(stdout, "  encryption envelope: {}", path.display())?;
                writeln!(stdout, "  encryption key fingerprint: {fingerprint}")?;
            }
            writeln!(stdout, "pool created: {}", outcome.pool_name)?;
            writeln!(stdout, "  pool GUID:       {pool_guid}")?;
            writeln!(stdout, "  device count:    {}", outcome.device_count)?;
            writeln!(stdout, "  redundancy:      {}", outcome.redundancy)?;
            writeln!(stdout, "  state:           {state}")?;
            if let Some((pid, path)) = &owner {
                writeln!(stdout, "  mountpoint:      {}", path.display())?;
                writeln!(stdout, "  owner PID:       {pid}")?;
            }
            writeln!(stdout, "  epoch:           {}", outcome.committed_root.epoch_number)?;
            writeln!(stdout, "  commit group:    {}", outcome.committed_root.root.commit_group_id.0)
        })
    };
    if let Err(error) = delivered {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(
            stderr,
            "tidefsctl pool create: Pool '{}' ({pool_guid}) was created; state: {state}",
            outcome.pool_name.escape_debug(),
        );
        if let Some((pid, path)) = &owner {
            let _ = writeln!(stderr, "  mountpoint: {path:?}; owner PID: {pid}");
        }
        if let Some((path, fingerprint)) = text_encryption {
            let _ = writeln!(stderr, "  encryption envelope: {path:?}");
            let _ = writeln!(stderr, "  encryption key fingerprint: {fingerprint}");
        }
        let format = if json { "JSON" } else { "text" };
        let _ = writeln!(stderr, "tidefsctl pool create: failed to write {format} receipt to stdout: {error}");
        process::exit(1);
    }
}

fn parse_pool_redundancy_policy(
    raw: &str,
) -> Result<tidefs_pool_import::create::RedundancyPolicy, String> {
    use tidefs_pool_import::create::RedundancyPolicy;

    let value = raw.trim().to_ascii_lowercase();
    match value.as_str() {
        "single" => return Ok(RedundancyPolicy::replicated(1)),
        "none" => return Err(retired_pool_redundancy_alias_error(raw, "single")),
        "mirror" => return Err(retired_pool_redundancy_alias_error(raw, "replicated=N")),
        _ => {}
    }

    if value.starts_with("mirror=") {
        return Err(retired_pool_redundancy_alias_error(raw, "replicated=N"));
    }

    if let Some(rest) = value.strip_prefix("replicated=") {
        let copies = parse_nonzero_u8(rest, raw, "replicated copies", "replicated=N")?;
        return Ok(RedundancyPolicy::replicated(copies));
    }

    if let Some(rest) = value.strip_prefix("erasure=") {
        let (data, parity) = parse_erasure_shards(rest, raw)?;
        return Ok(RedundancyPolicy::erasure(data, parity));
    }

    Err(format!(
        "unknown redundancy policy \"{raw}\"; expected single, replicated=N, or erasure=D+P"
    ))
}

fn retired_pool_redundancy_alias_error(raw: &str, replacement: &str) -> String {
    format!(
        "retired redundancy alias \"{raw}\" is not accepted; use {replacement} (expected single, replicated=N, or erasure=D+P)"
    )
}

fn parse_nonzero_u8(value: &str, raw: &str, field: &str, expected: &str) -> Result<u8, String> {
    let parsed = value
        .parse::<u8>()
        .map_err(|_| format!("invalid {field} in \"{raw}\": expected {expected}"))?;
    if parsed == 0 {
        return Err(format!("{field} must be at least 1 in \"{raw}\""));
    }
    Ok(parsed)
}

fn parse_erasure_shards(raw_spec: &str, raw: &str) -> Result<(u8, u8), String> {
    let (data, parity) = raw_spec
        .split_once('+')
        .ok_or_else(|| format!("invalid erasure policy \"{raw}\": expected erasure=D+P"))?;
    let data = parse_nonzero_u8(data, raw, "erasure data shards", "erasure=D+P")?;
    let parity = parse_nonzero_u8(parity, raw, "erasure parity shards", "erasure=D+P")?;
    Ok((data, parity))
}

fn validate_pool_create_device_paths(
    devices: &[PathBuf],
    file_devices: bool,
) -> Result<(), String> {
    for dev in devices {
        let meta = dev
            .metadata()
            .map_err(|e| format!("cannot access {}: {e}", dev.display()))?;
        let file_type = meta.file_type();
        if meta.is_dir() {
            return Err(format!(
                "{} is a directory; pool devices must be block devices or regular files with --file-devices (development only)",
                dev.display()
            ));
        }
        if file_type.is_block_device() {
            continue;
        }
        if meta.is_file() {
            if file_devices {
                continue;
            }
            return Err(format!(
                "{} is a regular file; use --file-devices to allow regular files (development only)",
                dev.display()
            ));
        }
        return Err(format!(
            "{} is not a block device or regular file",
            dev.display()
        ));
    }
    Ok(())
}

/// Format a 16-byte GUID as a hex-encoded string with hyphens (UUID v4 style).
pub(super) fn hex_guid(bytes: &[u8; 16]) -> String {
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],  bytes[1],  bytes[2],  bytes[3],
        bytes[4],  bytes[5],
        bytes[6],  bytes[7],
        bytes[8],  bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    )
}

// ---------------------------------------------------------------------------
// pool import
// ---------------------------------------------------------------------------

fn parse_import_uuid(value: &str) -> Result<[u8; 16], &'static str> {
    super::live_owner::parse_hex_uuid(value).ok_or("expected 32 hexadecimal digits for the Pool UUID")
}

fn handle_pool_import(
    pool_name: String,
    owner: ImportOwner,
    devices: Option<Vec<PathBuf>>,
    mountpoint: Option<PathBuf>,
    no_mount: bool,
    foreground: bool,
    exit_on_unmount: bool,
    rebuild_only: bool,
    fuse: super::mount::InitialFuseArgs,
    #[cfg(feature = "cluster")]
    lease: super::mount::ClusterImportArgs,
    read_only: bool,
    range_writes: bool,
    lock_dir: Option<PathBuf>,
    encryption_envelope: Option<PathBuf>,
    expected_pool_uuid: Option<[u8; 16]>,
    json: bool,
) {
    let _guard = super::authz::require_local_only("pool import");
    let mount_options_error = if no_mount && mountpoint.is_some() {
        Some("--no-mount and --mountpoint cannot be used together")
    } else if mountpoint.is_some() && devices.as_ref().is_none_or(Vec::is_empty) {
        Some("--mountpoint requires --devices")
    } else {
        None
    };

    if matches!(owner, ImportOwner::Kernel) {
        let result = if let Some(error) = mount_options_error {
            Err(std::io::Error::other(error))
        } else if read_only && range_writes {
            Err(std::io::Error::other(super::kernel_pool::CONFLICTING_ACCESS_FLAGS))
        } else if no_mount && (read_only || range_writes) && !foreground && !exit_on_unmount && !rebuild_only
            && mountpoint.is_none() && lock_dir.is_none() && encryption_envelope.is_none() {
            match devices.as_deref() {
                Some([member]) => super::kernel_pool::import(&pool_name, member, range_writes),
                _ => Err(std::io::Error::other("kernel Pool import requires exactly one block device")),
            }
        } else {
            Err(std::io::Error::other("kernel Pool import requires --no-mount and either --read-only or --range-writes, without userspace options"))
        };
        match result {
            Ok(()) => {
                let mode = if read_only { "read-only" } else { "range-writes" };
                write_kernel_pool_outcome(
                    "import",
                    format_args!("pool imported {mode} by kernel: {pool_name}"),
                    json.then(|| serde_json::json!({
                        "ok": true, "pool_name": pool_name, "owner": "kernel", "read_only": read_only,
                    })),
                );
                return;
            }
            Err(error) => {
                if json {
                    let report = serde_json::json!({"ok": false, "pool_name": pool_name, "owner": "kernel", "error": error.to_string()});
                    if let Err(output_error) = try_write_pool_stdout(|stdout| writeln!(stdout, "{report}")) {
                        let mut stderr = io::stderr().lock();
                        let _ = writeln!(stderr, "tidefsctl pool import: {error}");
                        let _ = writeln!(stderr, "tidefsctl pool import: failed to write JSON kernel import refusal to stdout: {output_error}");
                    }
                } else {
                    eprintln!("tidefsctl pool import: {error}");
                }
                process::exit(1);
            }
        }
    }

    let refuse = |error: &str| -> ! { exit_pool_import_error(&pool_name, json, None, error) };

    if let Some(error) = mount_options_error {
        refuse(error);
    }
    if range_writes {
        refuse("--range-writes requires --owner kernel");
    }

    if lock_dir.as_deref().is_some_and(|path| path != std::path::Path::new("/run/tidefs/import")) {
        refuse("userspace import requires the standard /run/tidefs/import lock directory");
    }
    if encryption_envelope.is_some() {
        refuse(
            &tidefs_pool_import::ImportError::EncryptedFilesystemMountUnsupported.to_string(),
        );
    }

    let mut live_args = super::live_owner::live_admin_args([
        ("read_only", LivePoolAdminArg::Bool(read_only)),
    ]);
    if no_mount {
        live_args.0.insert("no_mount".into(), LivePoolAdminArg::Bool(true));
    }
    let Some(devices) = devices.filter(|devices| !devices.is_empty()) else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "pool", "import", &pool_name, json, live_args,
        );
    };

    if let Some(path) = mountpoint.as_ref().filter(|path| path.to_str().is_none()) {
        refuse(&format!("mountpoint {path:?} is not valid UTF-8"));
    }
    if foreground {
        if !no_mount && mountpoint.is_none() {
            eprintln!("tidefsctl pool import: --foreground requires --mountpoint or --no-mount");
            process::exit(1);
        }
        super::mount::serve_imported(
            pool_name, devices, mountpoint, read_only, encryption_envelope,
            fuse.into(), exit_on_unmount, rebuild_only, expected_pool_uuid,
            #[cfg(feature = "cluster")]
            lease,
        );
        return;
    }

    let selected = tidefs_pool_scan::scan_labels_with_offsets(&devices).unwrap_or_else(|error| {
        refuse(&format!("label scan failed: {error}"))
    });
    // Assembly ignores unlabeled inputs. Report the scan result for each
    // unused path before routing to an owner or preparing a new mount.
    if selected.offsets.len() != devices.len() {
        let unused = selected.entries.iter()
            .filter(|entry| !selected.offsets.contains_key(&entry.device_path))
            .map(|entry| format!("{:?}: {}", entry.device_path, entry.label_status.escape_debug()))
            .collect::<Vec<_>>().join("; ");
        refuse(&format!(
            "pool import requires every supplied device to be a selected Pool member: {unused}",
        ));
    }
    let config = tidefs_pool_scan::PoolAssembler::assemble(&selected.entries, None)
        .unwrap_or_else(|error| refuse(&format!("pool assembly failed: {error}")));
    check_device_pool_name(&pool_name, &config)
        .unwrap_or_else(|error| refuse(&error));
    // Reusing an owner bypasses the importer's per-device admission.
    if config.device_tree.leaf_count() != devices.len() {
        refuse(
            "pool import requires every supplied device to be a selected Pool member",
        );
    }
    // Refusals from here identify the selected Pool, not a launched owner.
    let pool_uuid = json.then(|| config.pool_uuid.iter().map(|b| format!("{b:02x}")).collect::<String>());
    let refuse = |error: &str| -> ! {
        exit_pool_import_error(&pool_name, json, pool_uuid.as_deref(), error)
    };
    // Both startup and reuse require usable filesystem labels. A new
    // owner still validates the labels on the devices it opens.
    tidefs_pool_import::verify_selected_filesystem_label_features(&selected.features)
        .unwrap_or_else(|error| refuse(&error.to_string()));
    tidefs_pool_import::verify_selected_commit_groups(&selected).unwrap_or_else(|error| {
        refuse(&format!("committed transaction group: {error}"))
    });
    tidefs_pool_import::verify_selected_device_layouts(&selected)
        .unwrap_or_else(|error| refuse(&error.to_string()));
    tidefs_pool_import::verify_selected_device_classes(&selected)
        .unwrap_or_else(|error| refuse(&error.to_string()));
    // Per-member fallback need not agree on the Pool state.
    tidefs_pool_import::verify_selected_pool_states(&selected)
        .unwrap_or_else(|error| refuse(&error.to_string()));
    tidefs_pool_import::verify_selected_label_feature_agreement(&selected)
        .unwrap_or_else(|error| refuse(&error.to_string()));
    tidefs_pool_import::verify_selected_pool_lifecycle(&selected)
        .unwrap_or_else(|error| refuse(&error.to_string()));
    if super::live_owner::owner_reachable_or_exit("pool", "import", &pool_name, config.pool_uuid, json) {
        // The live owner does not open the requester's paths. Check the
        // reopened roster before returning a receipt.
        tidefs_pool_import::verify_live_filesystem_members(&config, &selected)
            .unwrap_or_else(|error| refuse(&error.to_string()));
        let mut owner_args = live_args;
        if let Some(path) = &mountpoint {
            // The owner resolves the mountpoint, but its working directory
            // is not the importing client's working directory.
            let absolute = std::path::absolute(path).unwrap_or_else(|error| {
                refuse(&format!("resolve mountpoint {path:?}: {error}"));
            });
            let exact = absolute.to_str().unwrap_or_else(|| {
                refuse(&format!("mountpoint {absolute:?} is not valid UTF-8"));
            });
            owner_args.0.insert("mountpoint".into(), LivePoolAdminArg::String(exact.to_owned()));
        }
        super::live_owner::route_imported_with_format_and_args(
            "pool", "import", &pool_name, config.pool_uuid, json, owner_args,
        );
    }

    check_selected_import_capacities(&selected).unwrap_or_else(|error| refuse(&error));

    #[cfg(target_os = "linux")]
    tidefs_pool_import::verify_import_member_ranges(&config.device_tree)
        .unwrap_or_else(|error| refuse(&error.to_string()));

    // Check the selected replay IDs without taking write custody. The child
    // still checks its retained roster before activation.
    if !read_only {
        // A decoded durable roster has exactly the declared member count.
        // Do not infer this requirement from the count on legacy labels alone.
        if selected.features.compat & tidefs_types_pool_label_core::features::TOPOLOGY_ROSTER_V1 != 0
            && !config.is_complete()
        {
            let error = tidefs_pool_import::ImportError::UnavailableDevices {
                missing: config.missing_indices.clone(),
            };
            refuse(&error.to_string());
        }
        let members = config.device_tree.collect_leaves();
        tidefs_local_object_store::pool::validate_placement_replay_roster(
            members.iter().map(|member| member.device_guid),
        ).unwrap_or_else(|error| refuse(&error.to_string()));
    }

    // A new owner needs a key to authenticate its on-disk root. Check the
    // environment before preparing a mountpoint; the child authenticates the root.
    if let Err(error) = tidefs_local_filesystem::RootAuthenticationKey::from_environment() {
        refuse(&format!(
            "{error} (set {})", tidefs_local_filesystem::ROOT_AUTHENTICATION_ENV_VAR,
        ));
    }

    let launch = || -> Result<_, String> {
        let mut mount = super::auto_mount::AutoMount::prepare_import(mountpoint.as_deref(), config.pool_uuid, !no_mount)?;
        let owner = mount.start(&pool_name, &devices, read_only)?;
        Ok((owner, mount.mountpoint.clone()))
    };
    match launch() {
        Ok((owner, path)) => {
            let mode = if owner.read_only { "read-only" } else { "read-write" };
            let delivered = if json {
                let report = serde_json::json!({
                    "pool_name": pool_name,
                    "pool_uuid": pool_uuid,
                    "state": "Active",
                    "owner_kind": "fuse",
                    "mountpoint": path,
                    "operation": "import",
                    "pid": owner.pid,
                    "already_owned": false,
                    "read_only": owner.read_only,
                });
                try_write_pool_stdout(|stdout| writeln!(stdout, "{report}"))
            } else {
                try_write_pool_stdout(|stdout| writeln!(
                    stdout,
                    "pool imported: {pool_name}\n  owner:      fuse (pid {})\n  mountpoint: {}\n  import mode: {mode}",
                    owner.pid,
                    path.as_deref().map_or_else(|| "not mounted".into(), |path| path.display().to_string()),
                ))
            };
            if let Err(error) = delivered {
                let uuid = pool_uuid.unwrap_or_else(|| config.pool_uuid.iter().map(|b| format!("{b:02x}")).collect());
                let mut stderr = io::stderr().lock();
                let _ = writeln!(stderr, "tidefsctl pool import: Pool '{}' ({uuid}) was imported; owner PID: {}; import mode: {mode}", pool_name.escape_debug(), owner.pid);
                if let Some(path) = path {
                    let _ = writeln!(stderr, "  mountpoint: {path:?}");
                } else {
                    let _ = writeln!(stderr, "  not mounted");
                }
                let format = if json { "JSON" } else { "text" };
                let _ = writeln!(stderr, "tidefsctl pool import: failed to write {format} receipt to stdout: {error}");
                process::exit(1);
            }
        }
        Err(error) => refuse(&error),
    }
}

/// Compare measured capacity with the label selected on the same scan handle.
/// Startup still checks the capacity of the handles it reopens.
pub(super) fn check_selected_import_capacities(
    selected: &tidefs_pool_scan::SelectedLabels,
) -> Result<(), String> {
    for member in &selected.entries {
        if !selected.offsets.contains_key(&member.device_path) {
            continue;
        }
        if let Some(declared) = member.device_capacity_bytes.filter(|&bytes| bytes > member.size_bytes) {
            return Err(format!(
                "{}: member has {} bytes, label declares {declared}",
                member.device_path.display(), member.size_bytes,
            ));
        }
    }
    Ok(())
}

fn exit_pool_import_error(pool: &str, json: bool, pool_uuid: Option<&str>, error: &str) -> ! {
    if json {
        let mut report = serde_json::json!({"ok": false, "command": "pool import", "pool_name": pool, "error": error});
        if let Some(uuid) = pool_uuid {
            report["pool_uuid"] = uuid.into();
        }
        let output = {
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{report}").and_then(|()| stdout.flush())
        };
        if let Err(output_error) = output {
            let mut stderr = io::stderr().lock();
            let pool = pool.escape_debug();
            if let Some(uuid) = pool_uuid {
                let _ = writeln!(stderr, "tidefsctl pool import: Pool '{pool}' ({uuid}) import refused: {error}");
            } else {
                let _ = writeln!(stderr, "tidefsctl pool import: Pool '{pool}' import refused: {error}");
            }
            let _ = writeln!(stderr, "tidefsctl pool import: failed to write JSON refusal to stdout: {output_error}");
        }
    } else {
        eprintln!("tidefsctl pool import: {error}");
    }
    process::exit(1);
}

// ---------------------------------------------------------------------------
// pool scan
// ---------------------------------------------------------------------------

fn pool_scan_entry_json(e: &tidefs_pool_scan::DeviceScanEntry) -> Result<serde_json::Value, String> {
    let path = e.device_path.to_str().ok_or_else(|| {
        format!("{:?}: cannot represent a non-UTF-8 path in JSON", e.device_path)
    })?;
    Ok(serde_json::json!({
        "device_path": path,
        "size_bytes": e.size_bytes,
        "device_backing": e.device_backing.map(|b| b.as_str()),
        "discard_capability": e.discard_capability.as_str(),
        "has_tidefs_label": e.has_tidefs_label,
        "pool_guid": e.pool_guid.map(|g| hex_guid(&g)),
        "pool_name": e.pool_name,
        "pool_state": e.pool_state.map(|s| s.to_string()),
        "device_guid": e.device_guid.map(|g| hex_guid(&g)),
        "device_index": e.device_index,
        "device_count": e.device_count,
        "redundancy_policy": e.redundancy_policy.map(|policy| policy.to_string()),
        "label_valid": e.label_valid,
        "label_status": e.label_status,
        "topology_generation": e.topology_generation,
        "device_class": e.device_class.map(|c| format!("{:?}", c)),
        "device_capacity_bytes": e.device_capacity_bytes,
        "device_health": e.device_health.map(|h| h.to_string()),
    }))
}

fn pool_scan_capability_lines(entry: &tidefs_pool_scan::DeviceScanEntry) -> [String; 2] {
    [
        format!(
            "device_backing={}",
            entry.device_backing.map_or("-", |b| b.as_str())
        ),
        format!("discard_capability={}", entry.discard_capability.as_str()),
    ]
}

fn scan_canonical_labels(devices: &[PathBuf], json: bool) -> Result<(), String> {
    use tidefs_local_member::MemberReader;
    // Do not emit a partial inventory if a later path cannot be identified.
    let rows = devices
        .iter()
        .map(|path| {
            let (id, format) =
                MemberReader::scan_labels(path).map_err(|e| format!("{path:?}: {e}"))?;
            Ok::<_, String>((
                path,
                canonical_hex(id.pool),
                canonical_hex(id.member),
                format,
            ))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if json {
        let common = rows
            .first()
            .map(|r| r.3)
            .filter(|f| rows.iter().all(|r| r.3 == *f));
        let devices = rows
            .into_iter()
            .map(|(path, pool, member, format)| {
                let path = path.to_str().ok_or_else(|| {
                    format!("{path:?}: cannot represent a non-UTF-8 path in JSON")
                })?;
                let mut row = serde_json::json!({"path":path,"pool_id":pool,"member_id":member});
                // Preserve the established append-only output byte shape. A
                // mixed report needs a verified format on every row.
                if common != Some(tidefs_local_member::MemberFormat::AppendOnly) {
                    row["format"] = format.name().into();
                }
                Ok::<_, String>(row)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let report = serde_json::json!({"format":common.map(|f|f.name()),"verification":"identity-labels-only","devices":devices});
        write_pool_stdout("scan", None, |out| writeln!(out, "{report}"));
    } else {
        write_pool_stdout("scan", None, |out| {
            writeln!(out, "Canonical identity labels (roots not checked):")?;
            for (path, pool, member, format) in rows {
                if format.supports_reuse() {
                    writeln!(
                        out,
                        "  {path:?}: pool {pool}, member {member} ({})",
                        format.name()
                    )?;
                } else {
                    writeln!(out, "  {path:?}: pool {pool}, member {member}")?;
                }
            }
            Ok(())
        });
    }
    Ok(())
}

fn handle_pool_scan(devices: Vec<PathBuf>, json: bool) {
    use tidefs_pool_scan::scan_text_field;

    let entries = tidefs_pool_scan::scan_inventory_labels(&devices).unwrap_or_else(|err| {
        exit_pool_scan_error("tidefsctl: label scan failed", json, &err.to_string())
    });

    if json {
        let json_entries = entries
            .iter()
            .map(pool_scan_entry_json)
            .collect::<Result<Vec<_>, _>>()
            .unwrap_or_else(|err| exit_pool_scan_error("tidefsctl: label scan failed", json, &err));
        let report = serde_json::json!({ "devices": json_entries });
        write_pool_stdout("scan", None, |out| {
            serde_json::to_writer_pretty(&mut *out, &report)?;
            writeln!(out)
        });
    } else {
        write_pool_stdout("scan", None, |out| {
            for entry in &entries {
                writeln!(
                    out,
                    "device: {}",
                    scan_text_field(entry.device_path.as_os_str())
                )?;
                for line in pool_scan_capability_lines(entry) {
                    writeln!(out, "  {line}")?;
                }
                if entry.has_tidefs_label {
                    writeln!(
                        out,
                        "  pool_guid={}",
                        entry.pool_guid.map_or_else(|| "-".into(), |g| hex_guid(&g))
                    )?;
                    let name = std::ffi::OsStr::new(entry.pool_name.as_deref().unwrap_or("-"));
                    writeln!(out, "  pool_name={}", scan_text_field(name))?;
                    writeln!(
                        out,
                        "  pool_state={}",
                        entry
                            .pool_state
                            .map_or_else(|| "-".into(), |s| s.to_string())
                    )?;
                    writeln!(
                        out,
                        "  device_guid={}",
                        entry
                            .device_guid
                            .map_or_else(|| "-".into(), |g| hex_guid(&g))
                    )?;
                    writeln!(
                        out,
                        "  device_index={}",
                        entry
                            .device_index
                            .map_or_else(|| "-".into(), |i| i.to_string())
                    )?;
                    writeln!(
                        out,
                        "  device_count={}",
                        entry
                            .device_count
                            .map_or_else(|| "-".into(), |c| c.to_string())
                    )?;
                    writeln!(
                        out,
                        "  redundancy_policy={}",
                        entry
                            .redundancy_policy
                            .map_or_else(|| "-".into(), |policy| policy.to_string())
                    )?;
                    writeln!(out, "  label_valid={}", entry.label_valid)?;
                } else {
                    writeln!(out, "  label: {}", entry.label_status)?;
                }
                writeln!(out)?;
            }
            writeln!(
                out,
                "{} device(s) scanned, {} labeled",
                entries.len(),
                entries.iter().filter(|e| e.has_tidefs_label).count()
            )?;
            Ok(())
        });
    }
}

fn exit_pool_scan_error(text_prefix: &str, json: bool, error: &str) -> ! {
    if json {
        let report = serde_json::json!({"ok": false, "command": "pool", "operation": "scan", "error": error});
        write_pool_stdout("scan", Some(format_args!("{text_prefix}: {error}")), |out| writeln!(out, "{report}"));
    } else {
        eprintln!("{text_prefix}: {error}");
    }
    process::exit(1);
}

fn write_pool_stdout(
    operation: &str,
    outcome: Option<std::fmt::Arguments<'_>>,
    write: impl FnOnce(&mut io::StdoutLock<'_>) -> io::Result<()>,
) {
    if let Err(error) = try_write_pool_stdout(write) {
        if let Some(outcome) = outcome {
            eprintln!("{outcome}");
        }
        eprintln!("tidefsctl pool {operation}: failed to write stdout: {error}");
        process::exit(1);
    }
}

fn try_write_pool_stdout(
    write: impl FnOnce(&mut io::StdoutLock<'_>) -> io::Result<()>,
) -> io::Result<()> {
    let mut out = io::stdout().lock();
    write(&mut out)?;
    out.flush()
}

fn write_kernel_pool_outcome(
    operation: &str,
    outcome: std::fmt::Arguments<'_>,
    report: Option<serde_json::Value>,
) {
    write_pool_stdout(operation, Some(outcome), |stdout| match report {
        Some(report) => writeln!(stdout, "{report}"),
        None => writeln!(stdout, "{outcome}"),
    });
}

// ---------------------------------------------------------------------------
// pool status
// ---------------------------------------------------------------------------

fn handle_pool_status(pool_name: String, devices: Option<Vec<PathBuf>>, json: bool) {
    let device_paths = match devices {
        Some(d) if !d.is_empty() => d,
        _ => {
            super::live_owner::route_unique_reachable_owner_with_format_and_args(
                "pool", "status", &pool_name, json, LivePoolAdminArgs::default(),
            );
        }
    };

    let (config, selected) = named_device_pool_config(&device_paths, &pool_name)
        .unwrap_or_else(|error| exit_offline_status_error(&pool_name, None, json, &error));
    // A live reply skips the exported inspection's retained-roster check.
    if config.device_tree.leaf_count() != device_paths.len() {
        exit_offline_status_error(
            &pool_name,
            Some(config.pool_uuid),
            json,
            "pool status requires every supplied device to be a selected Pool member",
        );
    }
    super::live_owner::route_or_refuse_active_for_uuid_with_lazy_args(
        "pool",
        "status",
        &pool_name,
        config.pool_uuid,
        config.state == tidefs_types_pool_label_core::PoolState::Active,
        json,
        || {
            verify_live_pool_member_inputs(&config, &selected).unwrap_or_else(|error| {
                exit_offline_status_error(&pool_name, Some(config.pool_uuid), json, &error.to_string())
            });
            LivePoolAdminArgs::default()
        },
    );

    // A read-only owner leaves EXPORTED labels behind while holding its import
    // claim. Report only labels and ranges selected under local import exclusion.
    use tidefs_pool_import::ImportError;
    let config = tidefs_pool_import::try_with_exported_pool_inspection(
        &device_paths,
        std::path::Path::new("/run/tidefs/import"),
        config.pool_uuid,
        |admitted| {
            check_device_pool_name(&pool_name, admitted)
                .map_err(|msg| ImportError::Inspection { msg })?;
            Ok(admitted.clone())
        },
    )
    .unwrap_or_else(|error| match error {
        ImportError::Inspection { msg } => exit_offline_status_error(&pool_name, None, json, &msg),
        error => exit_offline_status_error(&pool_name, Some(config.pool_uuid), json, &error.to_string()),
    });
    let source = super::classification::StatusSource::OfflineMemberLabels.label();
    if json {
        let json_out = serde_json::json!({
            "pool_name": config.pool_name,
            "pool_uuid": hex_guid(&config.pool_uuid),
            "scope": "local-pool",
            "source_classification": source,
            "source:status": source,
            "store_integrity_checked": false,
            "state": config.state.to_string(),
            "device_count": config.device_count,
            "redundancy_policy": config.redundancy_policy.to_string(),
            "health": config.health.to_string(),
        });
        write_pool_stdout("status", None, |out| {
            serde_json::to_writer_pretty(&mut *out, &json_out)?;
            writeln!(out)
        });
    } else {
        write_pool_stdout("status", None, |out| {
            writeln!(out, "pool: {}", tidefs_pool_scan::scan_text_field(config.pool_name.as_ref()))?;
            writeln!(out, "  source_classification: {source}")?;
            writeln!(out, "  Store integrity was not checked.")?;
            writeln!(out, "  pool uuid:   {}", hex_guid(&config.pool_uuid))?;
            writeln!(out, "  state:       {}", config.state)?;
            writeln!(out, "  devices:     {}", config.device_count)?;
            writeln!(out, "  redundancy:  {}", config.redundancy_policy)?;
            writeln!(out, "  health:      {}", config.health)
        });
    }
}

fn exit_offline_status_error(
    pool: &str,
    uuid: Option<[u8; 16]>,
    json: bool,
    error: &str,
) -> ! {
    if json {
        let out = serde_json::json!({
            "ok": false,
            "command": "pool",
            "operation": "status",
            "pool_name": pool,
            "pool_uuid": uuid.map(|id| hex_guid(&id)),
            "source:status": super::classification::StatusSource::UnsupportedOrOffline.label(),
            "error": format!("offline Pool status refused: {error}"),
        });
        write_pool_stdout(
            "status",
            Some(format_args!("tidefsctl pool status: offline Pool status refused: {error}")),
            |stdout| {
                serde_json::to_writer_pretty(&mut *stdout, &out)?;
                writeln!(stdout)
            },
        );
    } else {
        eprintln!("tidefsctl pool status: offline status for '{pool}' refused: {error}");
    }
    process::exit(1);
}

fn discover_device_pool_config(
    device_paths: &[PathBuf],
) -> Result<(tidefs_pool_scan::PoolConfig, tidefs_pool_scan::SelectedLabels), String> {
    let selected = tidefs_pool_scan::scan_labels_with_offsets(device_paths)
        .map_err(|error| format!("label scan failed: {error}"))?;
    let config = tidefs_pool_scan::PoolAssembler::assemble(&selected.entries, None)
        .map_err(|error| format!("pool assembly failed: {error}"))?;
    Ok((config, selected))
}

fn named_device_pool_config(
    device_paths: &[PathBuf],
    pool_name: &str,
) -> Result<(tidefs_pool_scan::PoolConfig, tidefs_pool_scan::SelectedLabels), String> {
    let (config, selected) = discover_device_pool_config(device_paths)?;
    check_device_pool_name(pool_name, &config)?;
    Ok((config, selected))
}

fn check_device_pool_name(pool: &str, config: &tidefs_pool_scan::PoolConfig) -> Result<(), String> {
    if config.pool_name != pool {
        return Err(format!("devices belong to pool '{}', not '{pool}'", config.pool_name));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// pool integrity-check
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct OfflinePoolIntegrityReport {
    pool_name: String,
    pool_uuid: [u8; 16],
    dataset_path: String,
    verifier: tidefs_local_filesystem::OnlineVerifierReport,
    statfs: Result<tidefs_local_filesystem::FileSystemStatfs, String>,
    filesystem: tidefs_local_filesystem::FileSystemStats,
    suspect_log: tidefs_local_object_store::SuspectLogStats,
    intent_log_pending: usize,
}

impl OfflinePoolIntegrityReport {
    fn collect(filesystem: &mut LocalFileSystem) -> Result<Self, String> {
        let verifier = filesystem
            .canonical_dataset_online_verifier_report()
            .map_err(|error| format!("authenticated filesystem verifier failed: {error}"))?;
        let statfs = filesystem.statfs().map_err(|error| error.to_string());
        let pool = filesystem.pool_runtime().pool();
        Ok(Self {
            pool_name: pool.config().name.clone(),
            pool_uuid: pool.pool_guid(),
            dataset_path: filesystem.mounted_dataset_path().to_owned(),
            verifier,
            statfs,
            filesystem: filesystem.stats(),
            suspect_log: filesystem.suspect_log_stats(),
            intent_log_pending: filesystem.intent_log_pending(),
        })
    }

    fn passed(&self) -> bool {
        self.verifier.passed()
            && !self.verifier.production_fsck_required
            && self.verifier.selected_root.is_some()
            && !self.verifier.verified_committed_roots.is_empty()
            && self.verifier.checked_transaction_manifests > 0
            && self.suspect_log.unresolved == 0
            && self.statfs.is_ok()
    }
}

fn handle_pool_integrity_check(
    pool: String,
    backing_dir: Option<PathBuf>,
    json: bool,
    has_record_limit: bool,
    has_byte_limit: bool,
    devices: Option<Vec<PathBuf>>,
    dataset: Option<String>,
) {
    if let Some(error) =
        tidefs_vfs_engine::integrity_check_limit_error(has_record_limit, has_byte_limit)
    {
        if json {
            let report = serde_json::json!({"pool": pool, "pass": false, "error": error});
            if let Err(output_error) = try_write_pool_stdout(|stdout| writeln!(stdout, "{report}")) {
                let mut stderr = io::stderr().lock();
                let _ = writeln!(stderr, "tidefsctl: {error}");
                let _ = writeln!(stderr, "tidefsctl pool integrity-check: failed to write JSON limit refusal to stdout: {output_error}");
            }
        } else {
            eprintln!("tidefsctl: {error}");
        }
        process::exit(2);
    }
    let device_paths = devices.filter(|devices| !devices.is_empty());
    let live_args = super::live_owner::live_admin_args([
        (
            "backing_dir",
            super::live_owner::live_admin_optional_string(
                backing_dir.as_ref().map(|path| path.display().to_string()),
            ),
        ),
        (
            "devices",
            match device_paths.as_ref() {
                Some(paths) => LivePoolAdminArg::Array(
                    paths
                        .iter()
                        .map(|path| LivePoolAdminArg::String(path.display().to_string()))
                        .collect(),
                ),
                None => LivePoolAdminArg::Null,
            },
        ),
    ]);

    if backing_dir.is_none() && device_paths.is_none() {
        super::live_owner::route_if_owner_exists_with_format_and_args(
            "pool",
            "integrity-check",
            &pool,
            json,
            live_args,
        );
        if json {
            let reason = "no reachable live owner and no offline storage arguments were provided";
            let recovery = "start or repair the kernel UAPI or userspace daemon owner, or provide --devices for exported/offline byte-addressable storage";
            let out = serde_json::json!({
                "ok": false,
                "command": "pool integrity-check",
                "pool_name": &pool,
                "owner_required": true,
                "offline_inputs_required": true,
                "error": reason,
                "recovery": recovery,
            });
            if let Err(error) = try_write_pool_stdout(|stdout| {
                serde_json::to_writer_pretty(&mut *stdout, &out)?;
                writeln!(stdout)
            }) {
                let mut stderr = io::stderr().lock();
                let _ = writeln!(stderr, "tidefsctl pool integrity-check: Pool '{}': {reason}", pool.escape_debug());
                let _ = writeln!(stderr, "tidefsctl pool integrity-check: {recovery}");
                let _ = writeln!(stderr, "tidefsctl pool integrity-check: failed to write JSON refusal to stdout: {error}");
            }
        } else {
            eprintln!("tidefsctl pool integrity-check: pool '{pool}' has no reachable live owner");
            eprintln!(
                "tidefsctl pool integrity-check: use --devices for exported/offline or not-yet-imported byte-addressable storage"
            );
        }
        process::exit(1);
    }

    if let Some(ref path) = backing_dir {
        super::live_owner::route_if_owner_exists_for_pool_backing_dir_with_args(
            "pool",
            "integrity-check",
            &pool,
            path,
            live_args.clone(),
        );
        super::offline_pool::refuse_runtime_pool_path("pool", "integrity-check", path);
    }

    let device_paths = device_paths.expect("offline integrity inputs were checked above");
    let (config, selected) = named_device_pool_config(&device_paths, &pool).unwrap_or_else(|error| {
        exit_offline_integrity_error(&pool, device_paths.len(), json, &error)
    });
    // A live verifier checks the owner's members, not unused input paths.
    if config.device_tree.leaf_count() != device_paths.len() {
        exit_offline_integrity_error(
            &pool,
            device_paths.len(),
            json,
            "pool integrity-check requires every supplied device to be a selected Pool member",
        );
    }
    // A live owner verifies its mounted filesystem, not the explicit selector.
    if dataset.is_none() {
        super::live_owner::route_or_refuse_active_for_uuid_with_lazy_args(
            "pool",
            "integrity-check",
            &pool,
            config.pool_uuid,
            config.state == tidefs_types_pool_label_core::PoolState::Active,
            json,
            || {
                verify_live_pool_member_inputs(&config, &selected).unwrap_or_else(|error| {
                    exit_offline_integrity_error(&pool, device_paths.len(), json, &error.to_string())
                });
                live_args
            },
        );
    }

    let root_authentication_key =
        match super::required_root_authentication_key("pool integrity-check") {
            Ok(key) => key,
            Err(error) => exit_offline_integrity_error(&pool, device_paths.len(), json, &error),
        };
    let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)
        .unwrap_or_else(|error| exit_offline_integrity_error(&pool, device_paths.len(), json, &error));
    let lock_dir = std::path::Path::new("/run/tidefs/import");
    let options = StoreOptions::default();
    use tidefs_pool_import::ImportError;
    let completed = tidefs_pool_import::inspect_exported_pool_with_release(
        &device_paths, lock_dir, config.pool_uuid, &metadata_dir, &options,
        |admitted| {
            let admitted_name = &admitted.config().name;
            if admitted_name != &pool {
                return Err(ImportError::Inspection {
                    msg: format!("opened members belong to Pool '{admitted_name}', not '{pool}'"),
                });
            }
            let mut filesystem = LocalFileSystem::open_mounted_on_pool(
                admitted,
                dataset.as_deref().unwrap_or("root"),
                options.clone(),
                Default::default(),
                root_authentication_key,
                RecoveryPolicy::ReadOnly,
            ).map_err(|error| ImportError::Inspection {
                msg: format!("read-only Pool open failed: {error}"),
            })?;
            OfflinePoolIntegrityReport::collect(&mut filesystem).map_err(|msg| ImportError::Inspection { msg })
        },
    );
    let completed = match completed {
        Ok(completed) => completed,
        Err(ImportError::Inspection { msg }) => {
            exit_offline_integrity_error(&pool, device_paths.len(), json, &msg)
        }
        Err(error) => exit_offline_integrity_error(
            &pool,
            device_paths.len(),
            json,
            &format!("offline Pool inspection refused: {error}"),
        ),
    };
    let report = completed.value;
    let claim_release_error = completed.claim_release.as_ref().err();
    let passed = report.passed() && claim_release_error.is_none();
    let device_count = device_paths.len();
    if let Err(error) = try_write_pool_stdout(|out| {
        if json {
            let report = offline_integrity_json(device_count, &report, claim_release_error);
            serde_json::to_writer_pretty(&mut *out, &report)?;
            writeln!(out)
        } else {
            write_offline_integrity_text(out, device_count, &report, claim_release_error.is_some())
        }
    }) {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(
            stderr,
            "tidefsctl pool integrity-check: failed to write stdout: {error}"
        );
        let _ = write_offline_integrity_text(
            &mut stderr,
            device_count,
            &report,
            claim_release_error.is_some(),
        );
        let _ = write_offline_integrity_notes(&mut stderr, &report, claim_release_error);
        process::exit(1);
    }
    if !json {
        let _ =
            write_offline_integrity_notes(&mut io::stderr().lock(), &report, claim_release_error);
    }
    if !passed {
        process::exit(1);
    }
}

fn exit_offline_integrity_error(pool: &str, device_count: usize, json: bool, error: &str) -> ! {
    if json {
        let out = serde_json::json!({
            "pool": pool,
            "pass": false,
            "state_source": "offline-explicit-devices",
            "inspection_state": "read-only",
            "device_count": device_count,
            "error": error,
        });
        write_pool_stdout(
            "integrity-check",
            Some(format_args!("tidefsctl pool integrity-check: {error}")),
            |stdout| {
                serde_json::to_writer_pretty(&mut *stdout, &out)?;
                writeln!(stdout)
            },
        );
    } else {
        eprintln!("tidefsctl pool integrity-check: {error}");
    }
    process::exit(1)
}

fn write_offline_integrity_text(
    out: &mut impl io::Write,
    device_count: usize,
    report: &OfflinePoolIntegrityReport,
    release_failed: bool,
) -> io::Result<()> {
    let verifier = &report.verifier;
    writeln!(out, "pool integrity-check: {}", report.pool_name)?;
    writeln!(out, "  pool uuid:     {}", hex_guid(&report.pool_uuid))?;
    writeln!(
        out,
        "  source:        offline explicit devices (read-only Pool authority)"
    )?;
    writeln!(
        out,
        "  scope:         filesystem dataset '{}' (not the whole Pool)",
        report.dataset_path,
    )?;
    writeln!(
        out,
        "  pass:          {}",
        if report.passed() && !release_failed {
            "yes"
        } else {
            "no"
        }
    )?;
    if release_failed {
        writeln!(
            out,
            "  integrity:     {} (completed)",
            if report.passed() { "pass" } else { "fail" }
        )?;
    }
    writeln!(out, "  devices:       {device_count}")?;
    writeln!(out, "  verifier:      {}", verifier.outcome.human_name())?;
    writeln!(
        out,
        "  roots:         verified={} candidates={} invalid={}",
        verifier.verified_committed_roots.len(),
        verifier.root_candidates_seen,
        verifier.invalid_root_candidates,
    )?;
    writeln!(
        out,
        "  objects:       checked={} chunks={}",
        verifier.checked_content_objects, verifier.checked_content_chunks,
    )?;
    writeln!(
        out,
        "  suspect-log:   unresolved={} total={}",
        report.suspect_log.unresolved, report.suspect_log.total_entries,
    )?;
    writeln!(
        out,
        "  intent-log:    pending={}",
        report.intent_log_pending
    )?;
    match &report.statfs {
        Ok(statfs) => writeln!(
            out,
            "  statfs:        blocks={} free={} avail={}",
            statfs.blocks, statfs.bfree, statfs.bavail,
        ),
        Err(error) => writeln!(out, "  statfs:        unavailable ({error})"),
    }?;
    writeln!(
        out,
        "  inodes:        count={} next={}",
        report.filesystem.inode_count, report.filesystem.next_inode_id,
    )?;
    writeln!(
        out,
        "  object-store:  live_objects={} live_bytes={} segments={}",
        report.filesystem.object_store.live_objects,
        crate::output::bytes(report.filesystem.object_store.live_bytes),
        report.filesystem.object_store.segment_count,
    )?;
    for issue in &verifier.issues {
        writeln!(
            out,
            "    - severity={} slot={:?} tx={:?} {}",
            issue.severity.human_name(),
            issue.slot,
            issue.transaction_id,
            issue.reason,
        )?;
    }
    Ok(())
}

fn write_offline_integrity_notes(
    out: &mut impl io::Write,
    report: &OfflinePoolIntegrityReport,
    claim_release_error: Option<&tidefs_pool_import::ImportError>,
) -> io::Result<()> {
    if let Some(error) = claim_release_error {
        writeln!(out, "tidefsctl pool integrity-check: {error}")?;
    }
    if !report.passed() {
        writeln!(out, "tidefsctl: pool integrity-check FAILED")?;
        if report.verifier.production_fsck_required {
            writeln!(out, "  - production fsck/operator repair is required")?;
        }
        if report.suspect_log.unresolved > 0 {
            writeln!(
                out,
                "  - {} unresolved suspect-log entry or entries",
                report.suspect_log.unresolved,
            )?;
        }
        if let Err(error) = &report.statfs {
            writeln!(out, "  - filesystem accounting is unavailable: {error}")?;
        }
    }
    Ok(())
}

fn offline_integrity_json(
    device_count: usize,
    report: &OfflinePoolIntegrityReport,
    claim_release_error: Option<&tidefs_pool_import::ImportError>,
) -> serde_json::Value {
    let verifier = &report.verifier;
    let selected_root = verifier.selected_root.as_ref().map(|root| {
        serde_json::json!({
            "slot": root.slot,
            "transaction_id": root.transaction_id,
            "generation": root.generation,
            "next_inode_id": root.next_inode_id,
            "inode_count": root.inode_count,
            "has_transaction_manifest": root.has_transaction_manifest,
            "manifest_entry_count": root.manifest_entry_count,
            "has_root_authentication": root.has_root_authentication,
        })
    });
    let issues: Vec<_> = verifier
        .issues
        .iter()
        .map(|issue| {
            serde_json::json!({
                "severity": issue.severity.human_name(),
                "kind": issue.kind.human_name(),
                "slot": issue.slot,
                "transaction_id": issue.transaction_id,
                "generation": issue.generation,
                "reason": &issue.reason,
            })
        })
        .collect();
    let statfs = match &report.statfs {
        Ok(statfs) => serde_json::json!({
            "available": true,
            "blocks": statfs.blocks,
            "bfree": statfs.bfree,
            "bavail": statfs.bavail,
            "files": statfs.files,
            "ffree": statfs.ffree,
            "bsize": statfs.bsize,
            "frsize": statfs.frsize,
            "namelen": statfs.namelen,
            "fsid_hi": statfs.fsid_hi,
            "fsid_lo": statfs.fsid_lo,
        }),
        Err(error) => serde_json::json!({
            "available": false,
            "error": error,
        }),
    };
    let mut out = serde_json::json!({
        "pool": report.pool_name,
        "pool_name": report.pool_name,
        "pool_uuid": hex_guid(&report.pool_uuid),
        "pass": report.passed() && claim_release_error.is_none(),
        "state_source": "offline-explicit-devices",
        "scope": "filesystem-dataset",
        "dataset_path": report.dataset_path,
        "inspection_state": "read-only",
        "device_count": device_count,
        "requested_limits": {
            "max_records": null,
            "max_bytes": null,
            "applied": false,
            "reason": "the verifier checks the selected filesystem without record or byte limits",
        },
        "verifier": {
            "outcome": verifier.outcome.human_name(),
            "root_slot_count": verifier.root_slot_count,
            "root_slots_seen": verifier.root_slots_seen,
            "root_slot_records_seen": verifier.root_slot_records_seen,
            "root_candidates_seen": verifier.root_candidates_seen,
            "verified_committed_roots": verifier.verified_committed_roots.len(),
            "invalid_root_candidates": verifier.invalid_root_candidates,
            "checked_transaction_manifests": verifier.checked_transaction_manifests,
            "checked_content_objects": verifier.checked_content_objects,
            "checked_content_chunks": verifier.checked_content_chunks,
            "verified_snapshot_roots": verifier.verified_snapshot_roots,
            "production_fsck_required": verifier.production_fsck_required,
            "mutating_repair_attempted": verifier.mutating_repair_attempted,
            "selected_root": selected_root,
            "issues": issues,
        },
        "statfs": statfs,
        "filesystem": {
            "inode_count": report.filesystem.inode_count,
            "directory_count": report.filesystem.directory_count,
            "file_count": report.filesystem.file_count,
            "symlink_count": report.filesystem.symlink_count,
            "snapshot_count": report.filesystem.snapshot_count,
            "next_inode_id": report.filesystem.next_inode_id,
            "generation": report.filesystem.filesystem_generation,
            "intent_log_pending": report.intent_log_pending,
        },
        "object_store": {
            "live_objects": report.filesystem.object_store.live_objects,
            "live_bytes": report.filesystem.object_store.live_bytes,
            "segment_count": report.filesystem.object_store.segment_count,
            "free_segments": report.filesystem.object_store.free_segments,
            "free_bytes": report.filesystem.object_store.free_bytes,
            "next_sequence": report.filesystem.object_store.next_sequence,
            "tombstone_count": report.filesystem.object_store.tombstone_count,
            "mirror_degraded": report.filesystem.object_store.mirror_degraded,
            "mirror_live_objects": report.filesystem.object_store.mirror_live_objects,
            "mirror_live_bytes": report.filesystem.object_store.mirror_live_bytes,
            "replica_healthy": report.filesystem.object_store.replica_healthy,
            "replica_live_objects": report.filesystem.object_store.replica_live_objects,
            "last_scrub_secs": report.filesystem.object_store.last_scrub_secs,
            "committed_root_txg": report.filesystem.object_store.committed_root_txg,
            "committed_root_generation": report.filesystem.object_store.committed_root_generation,
        },
        "suspect_log": {
            "total_entries": report.suspect_log.total_entries,
            "unresolved": report.suspect_log.unresolved,
            "resolved": report.suspect_log.resolved,
            "oldest_unresolved_age": report.suspect_log.oldest_unresolved_age,
        },
    });
    if let Some(error) = claim_release_error {
        out["integrity_pass"] = report.passed().into();
        out["claim_release_error"] = error.to_string().into();
    }
    out
}

// ---------------------------------------------------------------------------
// pool export
// ---------------------------------------------------------------------------

fn handle_pool_export(
    pool_name: String,
    devices: Option<Vec<PathBuf>>,
    force: bool,
    owner: ImportOwner,
    json: bool,
) {
    let _guard = super::authz::require_local_only("pool export");

    if matches!(owner, ImportOwner::Kernel) {
        let result = if devices.is_some() || force {
            Err(std::io::Error::other("kernel Pool export does not accept --devices or --force"))
        } else {
            super::kernel_pool::export(&pool_name)
        };
        if let Err(error) = result {
            exit_pool_export_error(&pool_name, json, None, error);
        }
        write_kernel_pool_outcome(
            "export",
            format_args!("pool exported by kernel: {pool_name}"),
            json.then(|| {
                serde_json::json!({
                    "pool_name": pool_name,
                    "operation": "export",
                    "state": "Exported",
                    "owner_kind": "kernel",
                })
            }),
        );
        return;
    }

    let device_paths = match devices {
        Some(d) if !d.is_empty() => d,
        _ => {
            super::live_owner::route_unique_reachable_owner_with_format_and_args(
                "pool",
                "export",
                &pool_name,
                json,
                pool_export_live_args(force),
            );
        }
    };

    let (config, selected) = named_device_pool_config(&device_paths, &pool_name)
        .unwrap_or_else(|error| exit_pool_export_error(&pool_name, json, None, error));
    // The live owner receives only the export options, not the supplied paths.
    if config.device_tree.leaf_count() != device_paths.len() {
        exit_pool_export_error(&pool_name, json, None, "every supplied device must be a selected Pool member");
    }
    super::live_owner::route_or_refuse_active_for_uuid_with_lazy_args(
        "pool",
        "export",
        &pool_name,
        config.pool_uuid,
        config.state == tidefs_types_pool_label_core::PoolState::Active,
        json,
        || {
            verify_live_pool_member_inputs(&config, &selected)
                .unwrap_or_else(|error| exit_pool_export_error(&pool_name, json, None, error));
            pool_export_live_args(force)
        },
    );

    let lock_dir = PathBuf::from("/run/tidefs/import");
    match tidefs_pool_import::pool_export(&device_paths, &lock_dir, config.pool_uuid, &pool_name, force) {
        Ok(()) if json => {
            let pool_uuid = hex_guid(&config.pool_uuid).replace('-', "");
            write_pool_export_json(&serde_json::json!({
                "pool_name": pool_name,
                "pool_uuid": pool_uuid,
                "operation": "export",
                "state": "Exported",
                "state_source": "offline-explicit-devices",
                "force_requested": force,
            }), format_args!("Pool '{pool_name}' ({pool_uuid}) labels verified as Exported; import claim released"));
        }
        Ok(()) => {
            let delivered = try_write_pool_stdout(|stdout| {
                writeln!(stdout, "pool exported: {pool_name}")?;
                if force {
                    writeln!(stdout, "  (forced)")?;
                }
                Ok(())
            });
            if let Err(error) = delivered {
                let pool_uuid = hex_guid(&config.pool_uuid).replace('-', "");
                let mut stderr = io::stderr().lock();
                let _ = writeln!(stderr,
                    "Pool '{}' ({pool_uuid}) labels verified as Exported; import claim released",
                    pool_name.escape_debug(),
                );
                let _ = writeln!(stderr,
                    "tidefsctl pool export: failed to write text receipt to stdout: {error}",
                );
                process::exit(1);
            }
        }
        Err(tidefs_pool_import::ImportError::ExportedLabelsClaimRelease { release }) => {
            let pool_uuid = hex_guid(&config.pool_uuid).replace('-', "");
            let recovery = "inspect the local import claim before moving or re-importing the Pool";
            let outcome = format!("Pool '{pool_name}' ({pool_uuid}) labels verified as Exported, but the import claim was not released: {release}; {recovery}");
            if json {
                write_pool_export_json(&serde_json::json!({
                    "ok": false,
                    "command": "pool",
                    "operation": "export",
                    "pool_name": pool_name,
                    "pool_uuid": pool_uuid,
                    "kind": "exported_labels_claim_release_failed",
                    "label_state": "Exported",
                    "claim_released": false,
                    "force_requested": force,
                    "error": release.to_string(),
                    "recovery": recovery,
                }), format_args!("{outcome}"));
            } else {
                eprintln!("{outcome}");
            }
            process::exit(1);
        }
        Err(err) if json => {
            use tidefs_pool_import::ImportError;

            let (export, release) = match &err {
                ImportError::ExportClaimRelease { export, release } => (export.as_ref(), Some(release)),
                error => (error, None),
            };
            let mut report = match export {
                ImportError::ExportLabelRollback { export, rollback } => {
                    let mut report = pool_export_error_report(&pool_name, Some(config.pool_uuid), export);
                    report["kind"] = "export_label_rollback_unconfirmed".into();
                    report["members_may_have_changed"] = true.into();
                    report["rollback_errors"] = rollback.iter().map(ToString::to_string).collect::<Vec<_>>().into();
                    report
                }
                error => pool_export_error_report(&pool_name, Some(config.pool_uuid), error),
            };
            if let Some(release) = release {
                report["claim_release_error"] = release.to_string().into();
            }
            let pool_uuid = hex_guid(&config.pool_uuid).replace('-', "");
            write_pool_export_json(&report, format_args!("Pool '{pool_name}' ({pool_uuid}) export failed: {err}"));
            process::exit(1);
        }
        Err(err) => {
            eprintln!("tidefsctl: pool export failed: {err}");
            process::exit(1);
        }
    }
}

fn exit_pool_export_error(
    pool: &str, json: bool, attempted_pool: Option<[u8; 16]>, error: impl std::fmt::Display,
) -> ! {
    if json {
        let report = pool_export_error_report(pool, attempted_pool, &error);
        write_pool_export_json(&report, format_args!("Pool '{pool}' export refused: {error}"));
    } else {
        eprintln!("tidefsctl pool export: {error}");
    }
    process::exit(1);
}

fn write_pool_export_json(report: &serde_json::Value, outcome: std::fmt::Arguments<'_>) {
    write_pool_stdout("export", Some(format_args!("tidefsctl pool export: {outcome}")), |stdout| {
        writeln!(stdout, "{report}")
    });
}

fn pool_export_error_report(
    pool: &str, attempted_pool: Option<[u8; 16]>, error: impl std::fmt::Display,
) -> serde_json::Value {
    let mut report = serde_json::json!({
        "ok": false, "command": "pool", "operation": "export", "pool_name": pool, "error": error.to_string(),
    });
    if let Some(uuid) = attempted_pool {
        report["attempted_pool_uuid"] = hex_guid(&uuid).replace('-', "").into();
    }
    report
}

// ---------------------------------------------------------------------------
// pool destroy
// ---------------------------------------------------------------------------

fn handle_pool_destroy(
    pool_name: String,
    devices: Option<Vec<PathBuf>>,
    confirm_uuid: Option<String>,
    force: bool,
    zero_superblock: bool,
    json: bool,
) {
    let _guard = super::authz::require_local_only("pool destroy");

    let live_args = pool_destroy_live_args(force, zero_superblock);
    let Some(devices) = devices.filter(|devices| !devices.is_empty()) else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "pool", "destroy", &pool_name, json, live_args,
        );
    };

    let supplied = confirm_uuid.as_deref().and_then(|input| {
        if input.len() == 32 {
            super::live_owner::parse_hex_uuid(input)
        } else {
            let compact = input.replace('-', "");
            let uuid = super::live_owner::parse_hex_uuid(&compact)?;
            input.eq_ignore_ascii_case(&hex_guid(&uuid)).then_some(uuid)
        }
    });
    let result = (|| {
        let confirmation_error = || tidefs_pool_import::ImportError::Assembly {
            msg: "destroy requires --confirm-uuid matching the exact Pool UUID from pool scan".into(),
        };
        let uuid = supplied.ok_or_else(confirmation_error)?;
        let entries = tidefs_pool_scan::scan_labels(&devices)
            .map_err(|err| tidefs_pool_import::ImportError::Assembly { msg: err.to_string() })?;
        let config = tidefs_pool_scan::PoolAssembler::assemble_for_destroy(&entries);
        let active = match config {
            Ok(config) => {
                check_device_pool_name(&pool_name, &config)
                    .map_err(|msg| tidefs_pool_import::ImportError::Assembly { msg })?;
                if config.pool_uuid != uuid {
                    return Err(confirmation_error());
                }
                config.state == tidefs_types_pool_label_core::PoolState::Active
            }
            Err(_) if zero_superblock => false,
            Err(err) => return Err(tidefs_pool_import::ImportError::Assembly { msg: err.to_string() }),
        };
        super::live_owner::route_or_refuse_active_for_uuid_with_format_and_args(
            "pool", "destroy", &pool_name, uuid, active, json, live_args,
        );
        let lock_dir = PathBuf::from("/run/tidefs/import");
        tidefs_pool_import::pool_destroy(&devices, &lock_dir, uuid, &pool_name, zero_superblock)?;
        Ok(uuid)
    })();
    match result {
        Ok(pool_uuid) => {
            let pool_uuid = hex_guid(&pool_uuid);
            let label_state = if zero_superblock { "Zeroed" } else { "Destroyed" };
            let limits = "media privacy, secure erase, sanitization, and decommissioning: not claimed";
            write_pool_stdout(
                "destroy",
                Some(format_args!("Pool '{pool_name}' ({pool_uuid}): destroy completed; labels verified as {label_state}; import claim released; {limits}")),
                |stdout| {
                    if json {
                        let report = serde_json::json!({
                            "ok": true,
                            "operation": "destroy",
                            "pool_name": pool_name,
                            "pool_uuid": pool_uuid,
                            "device_count": devices.len(),
                            "zero_superblock": zero_superblock,
                            "redundant_label_areas_zeroed": zero_superblock,
                            "media_privacy_claimed": false,
                            "secure_erase_claimed": false,
                            "sanitization_claimed": false,
                            "decommissioning_claimed": false,
                        });
                        serde_json::to_writer_pretty(&mut *stdout, &report)?;
                        return writeln!(stdout);
                    }
                    writeln!(stdout, "pool destroyed: {pool_name}")?;
                    if zero_superblock {
                        writeln!(stdout, "  redundant label areas zeroed and verified: yes")?;
                    }
                    writeln!(stdout, "  {limits}")
                },
            );
        }
        Err(tidefs_pool_import::ImportError::DestroyedLabelsClaimRelease {
            pool_uuid,
            zeroed,
            release,
        }) => {
            let pool_uuid = hex_guid(&pool_uuid);
            let label_state = if zeroed { "Zeroed" } else { "Destroyed" };
            let recovery = "inspect the local import claim before treating the destroy as complete";
            let reason = format!("Pool '{pool_name}' ({pool_uuid}) labels verified as {label_state}, but the import claim was not released: {release}; {recovery}");
            if json {
                let report = serde_json::json!({
                    "ok": false,
                    "operation": "destroy",
                    "pool_name": pool_name,
                    "pool_uuid": pool_uuid,
                    "kind": "destroyed_labels_claim_release_failed",
                    "label_state": label_state,
                    "claim_released": false,
                    "zero_superblock": zero_superblock,
                    "redundant_label_areas_zeroed": zeroed,
                    "error": release.to_string(),
                    "recovery": recovery,
                });
                write_pool_stdout("destroy", Some(format_args!("{reason}")), |stdout| {
                    writeln!(stdout, "{report}")
                });
            } else {
                eprintln!("{reason}");
            }
            process::exit(1);
        }
        Err(err) => {
            use std::fmt::Write as _;
            use tidefs_pool_import::ImportError;

            let (destroy, release) = match &err {
                ImportError::DestroyClaimRelease { destroy, release } => (destroy.as_ref(), Some(release)),
                error => (error, None),
            };
            let (error, unconfirmed) = match destroy {
                ImportError::DestroyLabelPublicationUnconfirmed { pool_uuid, source } => {
                    (source.as_ref(), Some(hex_guid(pool_uuid)))
                }
                error => (error, None),
            };
            let recovery = match (unconfirmed.is_some(), release.is_some()) {
                (true, true) => Some("inspect the local import claim and supplied members before retrying with the same Pool UUID, complete roster, and zeroing option"),
                (true, false) => Some("inspect the supplied members before retrying with the same Pool UUID, complete roster, and zeroing option"),
                (false, true) => Some("inspect the local import claim before retrying"),
                (false, false) => None,
            };
            let mut reason = format!("tidefsctl: pool destroy failed: {error}");
            if let Some(release) = release {
                write!(reason, "\nrelease import claim for recovery: {release}").unwrap();
            }
            if let Some((uuid, advice)) = unconfirmed.as_ref().zip(recovery) {
                write!(reason, "\nPool '{pool_name}' ({uuid}) destroy label publication is unconfirmed; members may have changed; {advice}").unwrap();
            } else if let Some(advice) = recovery {
                write!(reason, "\n{advice}").unwrap();
            }
            if json {
                let mut out = serde_json::json!({
                    "ok": false,
                    "operation": "destroy",
                    "pool_name": pool_name,
                    "zero_superblock": zero_superblock,
                    "error": error.to_string(),
                });
                if let Some(uuid) = unconfirmed {
                    out["kind"] = "destroy_label_publication_unconfirmed".into();
                    out["attempted_pool_uuid"] = uuid.into();
                    out["members_may_have_changed"] = true.into();
                }
                if let Some(release) = release {
                    out["claim_release_error"] = release.to_string().into();
                }
                if let Some(advice) = recovery {
                    out["recovery"] = advice.into();
                }
                write_pool_stdout("destroy", Some(format_args!("{reason}")), |stdout| {
                    serde_json::to_writer_pretty(&mut *stdout, &out)?;
                    writeln!(stdout)
                });
            } else {
                eprintln!("{reason}");
            }
            process::exit(1);
        }
    }
}

fn pool_destroy_live_args(force: bool, zero_superblock: bool) -> LivePoolAdminArgs {
    super::live_owner::live_admin_args([
        ("force", LivePoolAdminArg::Bool(force)),
        ("zero_superblock", LivePoolAdminArg::Bool(zero_superblock)),
    ])
}

fn pool_export_live_args(force: bool) -> LivePoolAdminArgs {
    super::live_owner::live_admin_args([("force", LivePoolAdminArg::Bool(force))])
}

// ---------------------------------------------------------------------------
// Pool property handlers
// ---------------------------------------------------------------------------

fn exit_pool_property_error(operation: &str, json: bool, error: &str) -> ! {
    if json {
        crate::output::write_property_json_refusal(operation, error);
    } else {
        eprintln!("tidefsctl pool {operation}: {error}");
    }
    process::exit(1);
}

// These requests supply member paths that the live owner does not inspect.
// Validate the exact discovery selection before using its owner for the request.
fn verify_live_pool_member_inputs(
    config: &tidefs_pool_scan::PoolConfig,
    selected: &tidefs_pool_scan::SelectedLabels,
) -> Result<(), tidefs_pool_import::ImportError> {
    tidefs_pool_import::verify_selected_label_features(&selected.features)?;
    tidefs_pool_import::verify_selected_label_feature_agreement(selected)?;
    tidefs_pool_import::verify_selected_device_layouts(selected)?;
    tidefs_pool_import::verify_selected_commit_groups(selected)?;
    tidefs_pool_import::verify_selected_device_classes(selected)?;
    tidefs_pool_import::verify_selected_pool_states(selected)?;
    tidefs_pool_import::verify_selected_pool_lifecycle(selected)?;
    tidefs_pool_import::verify_live_selected_members(config, selected)
}

fn route_pool_property_devices<'a>(
    pool: &str,
    devices: Option<&'a [PathBuf]>,
    operation: &str,
    json: bool,
    live_args: &LivePoolAdminArgs,
) -> (
    &'a [PathBuf],
    tidefs_pool_scan::PoolConfig,
    tidefs_pool_scan::SelectedLabels,
) {
    let Some(devs) = devices.filter(|devs| !devs.is_empty()) else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "pool", operation, pool, json, live_args.clone(),
        );
    };

    let (config, selected) = named_device_pool_config(devs, pool)
        .unwrap_or_else(|error| exit_pool_property_error(operation, json, &error));
    // The owner handles the property request, not the supplied device list.
    if config.device_tree.leaf_count() != devs.len() {
        exit_pool_property_error(operation, json, "every supplied device must be a selected Pool member");
    }
    super::live_owner::route_or_refuse_active_for_uuid_with_lazy_args(
        "pool",
        operation,
        pool,
        config.pool_uuid,
        config.state == tidefs_types_pool_label_core::PoolState::Active,
        json,
        || {
            verify_live_pool_member_inputs(&config, &selected)
                .unwrap_or_else(|error| exit_pool_property_error(operation, json, &error.to_string()));
            live_args.clone()
        },
    );

    (devs, config, selected)
}

fn update_offline_pool_properties(
    pool: &str,
    devices: Option<&[PathBuf]>,
    live_args: LivePoolAdminArgs,
    plan: impl Fn(&PropertySet) -> Result<Option<PropertySet>, String>,
) -> Result<(), String> {
    use tidefs_local_object_store::pool::AdmittedPoolOpen;

    #[derive(Debug)]
    enum Update {
        Unchanged,
        Committed,
    }

    let (devs, config, selected) = route_pool_property_devices(pool, devices, "set", false, &live_args);
    let metadata_dir = super::offline_pool::metadata_dir("pool", "set", &config.pool_uuid);
    let key = super::required_root_authentication_key("pool set")?;
    let options = StoreOptions::default();
    let mut owner = match tidefs_pool_import::pool_import_owned_for_fixed_roster(
        devs, std::path::Path::new("/run/tidefs/import"), config.pool_uuid,
    ) {
        Ok(owner) => owner,
        Err(tidefs_pool_import::ImportError::AlreadyImported { pool_uuid }) => {
            verify_live_pool_member_inputs(&config, &selected)
                .unwrap_or_else(|error| exit_pool_property_error("set", false, &error.to_string()));
            super::live_owner::route_imported_with_format_and_args(
                "pool", "set", pool, pool_uuid, false, live_args,
            )
        }
        Err(error) => return Err(format!("offline Pool import refused: {error}")),
    };
    let mut needs_reopen = false;
    let result = (|| -> Result<Update, String> {
        let admitted = &owner.imported().config;
        if admitted.pool_name != pool || admitted.state != tidefs_types_pool_label_core::PoolState::Exported {
            return Err("opened member name or export state no longer matches the requested Pool".into());
        }
        if !admitted.missing_indices.is_empty() {
            return Err("offline Pool updates require the complete requested Pool".into());
        }
        // Check existing filesystem roots before activating the claim. An
        // unpublished root may bootstrap only when there are no filesystems.
        let probe = owner.open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::OfflineInspection)
            .map_err(|error| format!("read-only Pool probe failed: {error}"))?;
        let mut runtime = tidefs_pool_runtime::PoolRuntime::open(probe)
            .map_err(|error| format!("read-only Pool probe failed: {error}"))?;
        let named = tidefs_local_filesystem::operator_properties::authenticate_named_only_filesystems(
            &mut runtime, key,
        )?;
        let filesystem_path = if runtime.dataset_catalog().contains("root") {
            let fs = LocalFileSystem::inspect_read_only_pool(runtime.into_pool(), options.clone(), key)
                .map_err(|error| format!("read-only filesystem probe failed: {error}"))?;
            if plan(fs.pool_properties())?.is_none() {
                return Ok(Update::Unchanged);
            }
            "root".into()
        } else {
            if plan(runtime.pool_properties())?.is_none() {
                if named.is_some() {
                    return Ok(Update::Unchanged);
                }
                let mut has_volume = false;
                runtime.dataset_catalog().for_each_identity(|_, kind| {
                    has_volume |= kind == tidefs_dataset_lifecycle::DatasetType::Volume;
                });
                if has_volume {
                    // Raw filesystem slots can rule out a volume-only view;
                    // they cannot supply a root. Keep the existing key check.
                    tidefs_local_filesystem::check_canonical_root_bootstrap(&runtime, key)
                        .map_err(|error| error.to_string())?;
                    return Ok(Update::Unchanged);
                }
            }
            drop(runtime);
            named.unwrap_or_else(|| "root".into())
        };

        needs_reopen = true;
        let writable = owner.open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::Writable)
            .map_err(|error| format!("writable Pool open failed: {error}"))?;
        owner.activate_admitted_labels()
            .map_err(|error| format!("activate Pool labels: {error}"))?;
        let mut fs = LocalFileSystem::open_mounted_on_pool(
            writable, &filesystem_path, options, Default::default(), key, RecoveryPolicy::default(),
        ).map_err(|error| format!("writable filesystem open failed: {error}"))?;
        let changed = plan(fs.pool_properties()).and_then(|props| {
            let Some(props) = props else { return Ok(Update::Unchanged) };
            fs.replace_pool_properties(props).map_err(|error| error.to_string())?;
            Ok(Update::Committed)
        });
        if fs.mutation_requires_reopen() {
            return Err(changed.err().unwrap_or_else(|| "filesystem requires reopen".into()));
        }
        let closed = fs.close_mounted();
        needs_reopen = closed.is_err();
        match (changed, closed) {
            (result, Ok(())) => result,
            (Ok(Update::Committed), Err(error)) => Err(format!("property committed but Pool close failed: {error}")),
            (Ok(Update::Unchanged), Err(error)) => Err(format!("property unchanged; Pool close failed: {error}")),
            (Err(update), Err(error)) => Err(format!("{update}; Pool close also failed: {error}")),
        }
    })();
    if needs_reopen {
        let release = owner.release_for_recovery();
        let error = result.expect_err("uncertain Pool close cannot report success");
        return Err(match release {
            Ok(()) => format!("{error}; Pool not cleanly exported; reopen to establish the outcome"),
            Err(release) => format!("{error}; Pool not cleanly exported; claim release also failed: {release}"),
        });
    }
    match (result, owner.export_offline()) {
        (result, Ok(())) => result.map(|_| ()),
        (result, Err(tidefs_pool_import::ImportError::ExportedLabelsClaimRelease { release })) => {
            let update = match result {
                Ok(Update::Committed) => "property committed".into(),
                Ok(Update::Unchanged) => "property unchanged".into(),
                Err(error) => error,
            };
            Err(format!("{update}; Pool labels verified as Exported, but the import claim was not released: {release}"))
        }
        (Ok(Update::Committed), Err(error)) => Err(format!("property committed but Pool export failed: {error}")),
        (Ok(Update::Unchanged), Err(error)) => Err(format!("property unchanged; could not finish offline Pool access: {error}")),
        (Err(update), Err(error)) => Err(format!("{update}; Pool export also failed: {error}")),
    }
}

fn read_offline_pool_properties(
    pool: &str,
    devices: Option<&[PathBuf]>,
    operation: &str,
    selector: &str,
    json: bool,
    live_args: LivePoolAdminArgs,
) -> (tidefs_local_filesystem::operator_properties::PropertyRows, [u8; 16]) {
    use tidefs_pool_import::ImportError;

    let (devs, config, selected) = route_pool_property_devices(pool, devices, operation, json, &live_args);
    let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)
        .unwrap_or_else(|error| exit_pool_property_error(operation, json, &error));
    let options = StoreOptions::default();
    let report = tidefs_pool_import::try_with_exported_read_only_pool(
        devs,
        std::path::Path::new("/run/tidefs/import"),
        config.pool_uuid,
        &metadata_dir,
        &options,
        |read_only| {
            if read_only.config().name != pool {
                return Err(ImportError::Inspection {
                    msg: "opened member name no longer matches the requested Pool".into(),
                });
            }
            let pool_uuid = read_only.pool_guid();
            tidefs_local_filesystem::operator_properties::inspect_offline_pool_properties(
                read_only, options.clone(), selector,
                || super::required_root_authentication_key(&format!("pool {operation}")),
            ).map(|rows| (rows, pool_uuid)).map_err(|msg| ImportError::Inspection { msg })
        },
    );
    let error = match report {
        Ok(rows) => return rows,
        Err(ImportError::Inspection { msg }) => msg,
        Err(ImportError::AlreadyImported { pool_uuid }) => {
            verify_live_pool_member_inputs(&config, &selected)
                .unwrap_or_else(|error| exit_pool_property_error(operation, json, &error.to_string()));
            super::live_owner::route_imported_with_format_and_args(
                "pool", operation, pool, pool_uuid, json, live_args,
            )
        }
        Err(error) => format!("offline Pool inspection refused: {error}"),
    };
    exit_pool_property_error(operation, json, &error);
}

fn handle_pool_get(pool: &str, devices: Option<&[PathBuf]>, property: &str, json: bool) {
    let (pool, property) = crate::output::property_operands(pool, property, tidefs_local_filesystem::operator_properties::known_pool_property);
    let (rows, pool_uuid) = read_offline_pool_properties(
        pool, devices, "get", property, json,
        super::live_owner::live_admin_args([("property", LivePoolAdminArg::String(property.into()))]),
    );
    crate::output::print_property_report(rows.render_pool(
        pool, pool_uuid, property, json, crate::output::units(),
    ), json);
}

fn handle_pool_set(pool: &str, devices: Option<&[PathBuf]>, assignment: &str) {
    let _guard = super::authz::require_local_only("pool set");

    let (prop_name, prop_val_str) = match assignment.split_once('=') {
        Some((k, v)) => (k.trim(), v.trim()),
        None => {
            eprintln!(
                "tidefsctl pool set: invalid assignment '{}' (expected key=value)",
                assignment
            );
            process::exit(1);
        }
    };

    if prop_name.is_empty() {
        eprintln!("tidefsctl pool set: property name must not be empty");
        process::exit(1);
    }

    let registry = tidefs_dataset_properties::build_pool_registry();
    let key = tidefs_dataset_properties::PropertyKey::new(prop_name);

    let def = match tidefs_dataset_properties::lookup_property(&registry, &key) {
        Some(def) => def,
        None => {
            eprintln!("tidefsctl pool set: unknown property '{}'", prop_name);
            process::exit(1);
        }
    };

    let is_clear = prop_val_str.is_empty() || prop_val_str == "-";
    let value = if is_clear {
        tidefs_dataset_properties::PropertyValue::None
    } else {
        tidefs_dataset_properties::PropertySet::parse_value_from_str(prop_val_str)
    };

    // Writable offline open can recover metadata or create the root
    // filesystem. Reject assignments independent of Pool state first.
    if let Err(verr) = tidefs_dataset_properties::validate_set_value(&key, &value, def) {
        eprintln!("tidefsctl pool set: validation failed: {verr}");
        process::exit(1);
    }

    let result = update_offline_pool_properties(
        pool,
        devices,
        super::live_owner::live_admin_args([(
            "assignment",
            LivePoolAdminArg::String(assignment.to_string()),
        )]),
        |existing| {
            tidefs_dataset_properties::validate_set(&key, &value, def, existing)
                .map_err(|error| format!("validation failed: {error}"))?;
            // Equal to a default value is not equal to a stored local entry.
            let unchanged = if is_clear {
                !existing.has_local_override(&key)
            } else {
                existing.get(&key)
                    == Some(&tidefs_dataset_properties::PropertyEntryV1::local(value.clone()))
            };
            if unchanged {
                return Ok(None);
            }
            let mut props = existing.clone();
            if is_clear {
                props.remove_local_override(&key);
            } else {
                props.set_local(key.clone(), value.clone());
            }
            Ok(Some(props))
        },
    );
    if let Err(error) = result {
        eprintln!("tidefsctl pool set: {error}");
        process::exit(1);
    }

    let confirmation = if is_clear {
        format!("cleared '{prop_name}' (now using default/inherited value)")
    } else {
        format!("{prop_name} = {}", crate::output::property(&value))
    };
    write_pool_stdout(
        "set",
        Some(format_args!("tidefsctl pool set: Pool '{}' confirmed: {confirmation}", pool.escape_debug())),
        |out| writeln!(out, "{confirmation}"),
    );
}

fn handle_pool_list_props(pool: &str, devices: Option<&[PathBuf]>, family: Option<&str>) {
    let (rows, _) = read_offline_pool_properties(
        pool,
        devices,
        "list-props",
        "all",
        false,
        super::live_owner::live_admin_args([(
            "family",
            super::live_owner::live_admin_optional_string(family.map(str::to_string)),
        )]),
    );

    crate::output::print_property_report(rows.list(
        "pool list-props", family, crate::output::units(),
    ), false);
}
#[cfg(test)]
mod tests {
    use super::*;

    // -- CreateError classification tests --

    #[test]
    fn create_error_no_devices_message_contains_devices() {
        let msg = "no devices specified for pool creation";
        assert!(msg.contains("devices"));
    }

    #[test]
    fn create_error_device_open_message_contains_path() {
        let err = tidefs_pool_import::create::CreateError::DeviceOpen {
            device_path: PathBuf::from("/dev/sdb"),
            msg: "permission denied".into(),
        };
        let s = err.to_string();
        assert!(s.contains("/dev/sdb"));
        assert!(s.contains("permission denied"));
    }

    #[test]
    fn create_error_device_too_small_message_contains_capacity() {
        let err = tidefs_pool_import::create::CreateError::DeviceTooSmall {
            device_path: PathBuf::from("/dev/sdc"),
            capacity_bytes: 1000,
            required_bytes: 500_000,
        };
        let s = err.to_string();
        assert!(s.contains("/dev/sdc"));
        assert!(s.contains("1000"));
        assert!(s.contains("500000"));
    }

    #[test]
    fn create_error_already_labeled_message_contains_path() {
        let err = tidefs_pool_import::create::CreateError::DeviceAlreadyLabeled {
            device_path: PathBuf::from("/dev/nvme0n1"),
            existing_pool_guid: [0xAB; 16],
        };
        let s = err.to_string();
        assert!(s.contains("/dev/nvme0n1"));
        assert!(s.contains("already labeled"));
    }

    #[test]
    fn hex_guid_format() {
        let bytes: [u8; 16] = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD,
            0xEE, 0xFF,
        ];
        let hex = hex_guid(&bytes);
        assert_eq!(hex, "00112233-4455-6677-8899-aabbccddeeff");
    }

    #[test]
    fn hex_guid_zero() {
        let bytes = [0u8; 16];
        let hex = hex_guid(&bytes);
        assert_eq!(hex, "00000000-0000-0000-0000-000000000000");
    }

    fn scan_entry(
        device_backing: Option<tidefs_pool_scan::PoolDeviceBacking>,
        discard_capability: tidefs_pool_scan::DiscardCapability,
    ) -> tidefs_pool_scan::DeviceScanEntry {
        tidefs_pool_scan::DeviceScanEntry {
            device_path: PathBuf::from("/dev/test0"),
            size_bytes: 4096,
            kind: tidefs_pool_scan::DeviceKind::Unknown,
            device_backing,
            discard_capability,
            model: None,
            serial: None,
            has_tidefs_label: false,
            pool_guid: None,
            pool_name: None,
            pool_state: None,
            device_guid: None,
            label_valid: false,
            label_status: "no TideFS label".to_string(),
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
            completed_evacuations: Vec::new(),
        }
    }

    #[test]
    fn pool_scan_json_reports_backing_and_supported_discard() {
        let entry = scan_entry(
            Some(tidefs_pool_scan::PoolDeviceBacking::BlockDevice),
            tidefs_pool_scan::DiscardCapability::Supported,
        );

        let json = pool_scan_entry_json(&entry).unwrap();

        assert_eq!(json["device_backing"], "block-device");
        assert_eq!(json["discard_capability"], "supported");
    }

    #[test]
    fn pool_scan_human_lines_report_regular_file_unverified_discard() {
        let entry = scan_entry(
            Some(tidefs_pool_scan::PoolDeviceBacking::RegularFileDev),
            tidefs_pool_scan::DiscardCapability::Unverified,
        );

        let lines = pool_scan_capability_lines(&entry);

        assert_eq!(lines[0], "device_backing=regular-file-dev");
        assert_eq!(lines[1], "discard_capability=unverified");
    }

    #[test]
    fn pool_scan_output_reports_unknown_backing_and_discard() {
        let entry = scan_entry(None, tidefs_pool_scan::DiscardCapability::Unknown);

        let json = pool_scan_entry_json(&entry).unwrap();
        let lines = pool_scan_capability_lines(&entry);

        assert!(json["device_backing"].is_null());
        assert_eq!(json["discard_capability"], "unknown");
        assert_eq!(lines[0], "device_backing=-");
        assert_eq!(lines[1], "discard_capability=unknown");
    }

    #[test]
    fn pool_scan_output_reports_fail_closed_discard_states() {
        for (capability, expected) in [
            (
                tidefs_pool_scan::DiscardCapability::Unsupported,
                "unsupported",
            ),
            (tidefs_pool_scan::DiscardCapability::Refused, "refused"),
            (tidefs_pool_scan::DiscardCapability::Ignored, "ignored"),
            (
                tidefs_pool_scan::DiscardCapability::Unverified,
                "unverified",
            ),
            (tidefs_pool_scan::DiscardCapability::Unknown, "unknown"),
        ] {
            let entry = scan_entry(
                Some(tidefs_pool_scan::PoolDeviceBacking::BlockDevice),
                capability,
            );

            let json = pool_scan_entry_json(&entry).unwrap();
            let lines = pool_scan_capability_lines(&entry);

            assert_eq!(json["discard_capability"], expected);
            assert_eq!(lines[1], format!("discard_capability={expected}"));
        }
    }

    // -- redundancy policy parsing tests (not requiring live devices) --

    #[test]
    fn redundancy_single_is_valid() {
        let policy = parse_pool_redundancy_policy("single").unwrap();
        assert_eq!(
            policy,
            tidefs_pool_import::create::RedundancyPolicy::replicated(1)
        );
    }

    #[test]
    fn redundancy_replicated_is_valid() {
        let policy = parse_pool_redundancy_policy("replicated=3").unwrap();
        assert_eq!(
            policy,
            tidefs_pool_import::create::RedundancyPolicy::replicated(3)
        );
    }

    #[test]
    fn redundancy_erasure_is_valid() {
        let policy = parse_pool_redundancy_policy("erasure=4+2").unwrap();
        assert_eq!(
            policy,
            tidefs_pool_import::create::RedundancyPolicy::erasure(4, 2)
        );
    }

    #[test]
    fn redundancy_retired_aliases_are_rejected() {
        let none = parse_pool_redundancy_policy("none").unwrap_err();
        assert!(none.contains("retired redundancy alias"));
        assert!(none.contains("single"));

        let mirror = parse_pool_redundancy_policy("mirror").unwrap_err();
        assert!(mirror.contains("retired redundancy alias"));
        assert!(mirror.contains("replicated=N"));

        let mirror_eq = parse_pool_redundancy_policy("mirror=2").unwrap_err();
        assert!(mirror_eq.contains("retired redundancy alias"));
        assert!(mirror_eq.contains("replicated=N"));
    }

    #[test]
    fn redundancy_unknown_rejected() {
        let err = parse_pool_redundancy_policy("raidz").unwrap_err();
        assert!(err.contains("single, replicated=N, or erasure=D+P"));
    }

    #[test]
    fn redundancy_rejects_zero_width() {
        assert!(parse_pool_redundancy_policy("replicated=0").is_err());
        assert!(parse_pool_redundancy_policy("erasure=2+0").is_err());
    }

    #[test]
    fn redundancy_rejects_bad_erasure_shape() {
        let err = parse_pool_redundancy_policy("erasure=2").unwrap_err();
        assert!(err.contains("erasure=D+P"));
    }

    #[test]
    fn import_fuse_settings_require_supervised_root() {
        let flags: &[&[&str]] = &[
            &["--fs-name", "test-fuse"],
            &["--options", "relatime"],
            &["--writeback-cache"],
            &["--writeback-cache-timeout", "30"],
            &["--coherency", "writeback"],
            &["--content-capacity-bytes", "8MiB"],
            &["--active-worker-limit", "0"],
            &["--node-write-workers", "4"],
            &["--node-parity-workers", "2"],
            &["--compress-algo", "lz4"],
            &["--enable-dedup"],
        ];
        for flag in flags {
            let parse = |mode: &[&str]| PoolCommand::try_parse_from(
                ["pool", "import", "tank", "--devices", "member"]
                    .into_iter().chain(mode.iter().copied()).chain(flag.iter().copied()),
            );
            assert!(parse(&["--foreground", "--mountpoint", "/point"]).is_ok(), "{flag:?}");
            assert!(parse(&["--mountpoint", "/point"]).is_err(), "{flag:?}");
            assert!(parse(&["--foreground", "--no-mount"]).is_err(), "{flag:?}");
        }
    }

    #[test]
    fn native_mount_is_not_a_pool_command() {
        let error = PoolCommand::try_parse_from(["pool", "mount-native"])
            .unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
    }

    #[test]
    fn pool_create_validation_accepts_regular_file_only_with_flag() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dev = dir.path().join("pool.img");
        std::fs::File::create(&dev).expect("create temp file");

        assert!(validate_pool_create_device_paths(std::slice::from_ref(&dev), false).is_err());
        assert!(validate_pool_create_device_paths(&[dev], true).is_ok());
    }

    #[test]
    fn pool_create_validation_rejects_directory_even_with_file_devices() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = validate_pool_create_device_paths(&[dir.path().to_path_buf()], true).unwrap_err();

        assert!(err.contains("directory"));
    }

    #[test]
    fn pool_destroy_live_args_preserve_force_and_zero_superblock() {
        let args = pool_destroy_live_args(true, true);

        assert_eq!(args.0.get("force"), Some(&LivePoolAdminArg::Bool(true)));
        assert_eq!(
            args.0.get("zero_superblock"),
            Some(&LivePoolAdminArg::Bool(true))
        );
    }

    // -- integrity-check --devices parser tests --

    #[test]
    fn integrity_check_device_flag_parsed_single() {
        use clap::Parser;
        let args = vec!["pool", "integrity-check", "tank", "--devices", "/dev/sdb"];
        let cmd = PoolCommand::try_parse_from(args).expect("parse");
        match cmd {
            PoolCommand::IntegrityCheck { pool, devices, .. } => {
                assert_eq!(pool, "tank");
                assert_eq!(devices, Some(vec![PathBuf::from("/dev/sdb")]));
            }
            _ => panic!("wrong command variant"),
        }
    }

    #[test]
    fn integrity_check_device_flag_parsed_multiple() {
        use clap::Parser;
        let args = vec![
            "pool",
            "integrity-check",
            "tank",
            "--devices",
            "/dev/sdb",
            "/dev/sdc",
            "/dev/sdd",
        ];
        let cmd = PoolCommand::try_parse_from(args).expect("parse");
        match cmd {
            PoolCommand::IntegrityCheck { devices, .. } => {
                assert_eq!(
                    devices,
                    Some(vec![
                        PathBuf::from("/dev/sdb"),
                        PathBuf::from("/dev/sdc"),
                        PathBuf::from("/dev/sdd"),
                    ])
                );
            }
            _ => panic!("wrong command variant"),
        }
    }

    #[test]
    fn integrity_check_without_devices_flag() {
        use clap::Parser;
        let args = vec!["pool", "integrity-check", "tank"];
        let cmd = PoolCommand::try_parse_from(args).expect("parse");
        match cmd {
            PoolCommand::IntegrityCheck {
                pool,
                backing_dir,
                devices,
                ..
            } => {
                assert_eq!(pool, "tank");
                assert_eq!(backing_dir, None);
                assert_eq!(devices, None);
            }
            _ => panic!("wrong command variant"),
        }
    }

    #[test]
    fn integrity_check_rejects_backing_dir() {
        use clap::Parser;
        let args = vec![
            "pool",
            "integrity-check",
            "tank",
            "--backing-dir",
            "/data/pool",
        ];
        assert!(
            PoolCommand::try_parse_from(args).is_err(),
            "pool integrity-check backing-dir must be retired"
        );
    }

    #[test]
    fn offline_singleton_integrity_authenticates_the_retained_member_after_path_replacement() {
        use tidefs_local_filesystem::RootAuthenticationKey;
        use tidefs_pool_import::create::{PoolCreateConfig, PoolCreator, RedundancyPolicy};

        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        let held = dir.path().join("held.img");
        let devices = std::slice::from_ref(&member);
        let metadata = dir.path().join("metadata");
        let locks = dir.path().join("locks");
        let options = StoreOptions::default();
        let guid = [0x71; 16];
        let key = RootAuthenticationKey::from_bytes32([0x73; 32]);
        let bytes = b"authenticated bytes on the retained member";
        std::fs::create_dir(&metadata).unwrap();
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        PoolCreator::create_pool(devices, &PoolCreateConfig {
            pool_name: "held-integrity".into(),
            pool_guid: Some(guid),
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        }).unwrap();
        {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                &metadata, devices, "held-integrity", PoolRedundancyPolicy::replicated(1),
                options.clone(), key, RecoveryPolicy::default(),
            ).unwrap();
            fs.create_file("/checked.bin", 0o600).unwrap();
            fs.write_file("/checked.bin", 0, bytes).unwrap();
            fs.sync_all().unwrap();
        }
        tidefs_pool_import::pool_export(devices, &locks, guid, "held-integrity", false).unwrap();
        let digest = blake3::hash(&std::fs::read(&member).unwrap());
        let claim = locks.join("71".repeat(16));
        let sentinel = b"not the admitted member";
        let inspect = |pool| {
            assert!(claim.exists());
            assert!(matches!(
                tidefs_pool_import::with_exported_singleton_pool(
                    &member, &locks, guid, &metadata, &options, |_| unreachable!(),
                ),
                Err(tidefs_pool_import::ImportError::AlreadyImported { pool_uuid }) if pool_uuid == guid
            ));
            std::fs::rename(&member, &held).unwrap();
            std::fs::write(&member, sentinel).unwrap();
            let mut fs = LocalFileSystem::inspect_read_only_pool(pool, options.clone(), key).unwrap();
            assert_eq!(fs.read_file("/checked.bin").unwrap(), bytes);
            OfflinePoolIntegrityReport::collect(&mut fs).unwrap()
        };
        let report = tidefs_pool_import::with_exported_singleton_pool(
            &member, &locks, guid, &metadata, &options, inspect,
        ).unwrap();
        assert!(report.passed(), "{report:?}");
        assert!(report.verifier.checked_content_objects > 0);
        assert!(!claim.exists());
        let refused = tidefs_pool_import::with_exported_singleton_pool(
            &held, &locks, guid, &metadata, &options, |pool| {
                LocalFileSystem::inspect_read_only_pool(
                    pool, options.clone(), RootAuthenticationKey::from_bytes32([0x74; 32]),
                )
            },
        ).unwrap();
        assert!(refused.is_err(), "wrong root key must refuse");
        assert!(!claim.exists());
        assert_eq!(blake3::hash(&std::fs::read(&held).unwrap()), digest);
        assert_eq!(std::fs::read(&member).unwrap(), sentinel);
    }

    #[test]
    fn offline_explicit_device_integrity_uses_authenticated_pool_state() {
        use tidefs_local_filesystem::RootAuthenticationKey;
        use tidefs_pool_import::create::{PoolCreateConfig, PoolCreator, RedundancyPolicy};

        let dir = tempfile::tempdir().expect("offline integrity fixture");
        let devices = [
            dir.path().join("member0.img"),
            dir.path().join("member1.img"),
        ];
        for path in &devices {
            std::fs::File::create(path)
                .expect("create Pool member")
                .set_len(32 * 1024 * 1024)
                .expect("size Pool member");
        }
        let created = PoolCreator::create_pool(
            &devices,
            &PoolCreateConfig {
                pool_name: "offline-integrity".to_string(),
                pool_guid: None,
                redundancy: RedundancyPolicy::replicated(2),
                encryption_key: None,
                clustered: false,
            },
        )
        .expect("create exported Pool");

        let metadata = dir.path().join("metadata");
        std::fs::create_dir_all(&metadata).expect("create Pool metadata directory");
        let root_key = RootAuthenticationKey::from_bytes32([0x73; 32]);
        {
            let mut filesystem = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                &metadata,
                &devices,
                "offline-integrity",
                PoolRedundancyPolicy::replicated(2),
                StoreOptions::default(),
                root_key,
                RecoveryPolicy::default(),
            )
            .expect("open writable Pool carrier");
            filesystem
                .create_file("/checked.bin", 0o600)
                .expect("create checked file");
            filesystem
                .write_file("/checked.bin", 0, b"authenticated offline integrity")
                .expect("write checked file");
            filesystem.sync_all().expect("commit checked file");
        }

        let lock_dir = dir.path().join("locks");
        tidefs_pool_import::pool_export(&devices, &lock_dir, created.pool_guid, "offline-integrity", false)
            .expect("export fixture Pool");
        let mut read_only = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &metadata,
            &devices,
            "offline-integrity",
            PoolRedundancyPolicy::replicated(2),
            StoreOptions::default(),
            root_key,
            RecoveryPolicy::ReadOnly,
        )
        .expect("open explicit devices read-only");
        let report = OfflinePoolIntegrityReport::collect(&mut read_only)
            .expect("collect authenticated offline integrity");

        assert!(report.passed(), "report: {report:?}");
        assert!(report.verifier.selected_root.is_some());
        assert!(report.verifier.checked_content_objects > 0);
        assert!(report.verifier.checked_content_chunks > 0);
        assert_eq!(report.filesystem.file_count, 1);
        drop(read_only);

        let (labels, _) = discover_device_pool_config(&devices).expect("scan fixture labels");
        assert_eq!(
            labels.state,
            tidefs_types_pool_label_core::PoolState::Exported,
            "read-only integrity must not activate or rewrite Pool labels",
        );
        assert!(
            LocalFileSystem::open_with_block_devices_and_recovery_policy(
                &metadata,
                &devices,
                "offline-integrity",
                PoolRedundancyPolicy::replicated(2),
                StoreOptions::default(),
                RootAuthenticationKey::from_bytes32([0x74; 32]),
                RecoveryPolicy::ReadOnly,
            )
            .is_err(),
            "a wrong root-authentication key must not yield a passing report",
        );
    }

    #[test]
    fn scrub_parses_live_owner_pool_and_json_output() {
        use clap::Parser;
        let command = PoolCommand::try_parse_from(["pool", "scrub", "tank", "--json"])
            .expect("parse pool scrub");
        assert!(matches!(
            command,
            PoolCommand::Scrub { pool, json: true } if pool == "tank"
        ));
    }

    #[test]
    fn pool_repair_parses_live_owner_pool_and_json_output() {
        use clap::Parser;
        let command = PoolCommand::try_parse_from(["pool", "repair", "tank", "--json"])
            .expect("parse pool repair");
        assert!(matches!(
            command,
            PoolCommand::Repair { pool, json: true, canonical_member: None, .. } if pool == "tank"
        ));
    }
}

fn exit_canonical_create_error(error: &str, status: i32, json: bool) -> ! {
    if json {
        let report = serde_json::json!({"ok": false, "command": "pool create", "error": error});
        if let Err(output_error) = try_write_pool_stdout(|stdout| writeln!(stdout, "{report}")) {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr, "tidefsctl pool create: {error}");
            let _ = writeln!(stderr, "tidefsctl pool create: failed to write JSON create report to stdout: {output_error}");
        }
    } else {
        eprintln!("tidefsctl pool create: {error}");
    }
    process::exit(status)
}

fn create_canonical_member(
    pool: &str,
    member: &str,
    devices: &[PathBuf],
    size: u64,
    reclaimable: bool,
    replayable: bool,
    external_volume: bool,
    external_pack_slots: Option<u8>,
    zero: bool,
    json: bool,
) -> Result<(), String> {
    use tidefs_local_member::{LocalPool, MemberIdentity};
    let [path] = devices else {
        return Err("canonical create requires exactly one new member path".into());
    };
    let id = MemberIdentity {
        pool: canonical_id(pool)?,
        member: canonical_id(member)?,
    };
    let create = if external_volume {
        LocalPool::create_external_volume_member
    } else if replayable {
        LocalPool::create_replayable
    } else if reclaimable {
        LocalPool::create_reclaimable
    } else if zero {
        LocalPool::create_new_zeroed
    } else {
        LocalPool::create_new
    };
    let owner = match external_pack_slots {
        Some(n) => LocalPool::create_pack_bank(path, id, size, n),
        None => create(path, id, size),
    }
    .map_err(|e| e.to_string())?;
    let stamp = owner.genesis_stamp().map_err(|e| e.to_string())?;
    let generation = stamp.generation.get();
    let write = try_write_pool_stdout(|stdout| {
        if json {
            let digest = blake3::Hash::from_bytes(stamp.digest).to_hex();
            let receipt = serde_json::json!({
                "format": owner.format().name(), "pool_id": canonical_hex(id.pool),
                "member_id": canonical_hex(id.member), "member_bytes": size,
                "generation": generation, "root_digest": digest.as_str(),
            });
            writeln!(stdout, "{receipt}")
        } else {
            writeln!(stdout,
                "Created canonical pool {pool} on member {member} ({}), generation {generation}",
                crate::output::bytes(size),
            )
        }
    });
    if let Err(error) = write {
        drop(owner);
        let pool_id = canonical_hex(id.pool);
        let member_id = canonical_hex(id.member);
        let digest = blake3::Hash::from_bytes(stamp.digest).to_hex();
        let format = if json { "JSON" } else { "text" };
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "Created canonical Pool {pool_id} on member {member_id} (generation {generation}, root digest {digest})");
        let _ = writeln!(stderr, "tidefsctl pool create: failed to write {format} create report to stdout: {error}");
        process::exit(1);
    }
    Ok(())
}

pub(super) fn canonical_inventory_reader(
    pool: &str,
    member: &str,
    devices: &[PathBuf],
) -> Result<tidefs_local_member::MemberReader, String> {
    use tidefs_local_member::{MemberIdentity, MemberReader};
    let [path] = devices else {
        return Err("canonical inventory requires exactly one member path".into());
    };
    let id = MemberIdentity {
        pool: canonical_id(pool)?,
        member: canonical_id(member)?,
    };
    MemberReader::open(path, id).map_err(|e| e.to_string())
}

fn check_canonical_integrity(
    pool: &str,
    member: &str,
    devices: &[PathBuf],
    expectation: tidefs_local_member::RootExpectation,
    json: bool,
) {
    // This is the same locked, retirement-aware graph check used by status,
    // without scanning the uncommitted append suffix or changing custody.
    let inspected = canonical_inventory_reader(pool, member, devices).and_then(|reader| {
        reader
            .inspect_inventory(expectation, false)
            .map_err(|e| e.to_string())
    });
    let view = match inspected {
        Ok(view) => view,
        Err(error) => exit_offline_integrity_error(pool, devices.len(), json, &error),
    };
    let pass = view.missing_root_copies == Some(0);
    let digest = blake3::Hash::from_bytes(view.stamp.digest).to_hex();
    let generation = view.stamp.generation.get();
    if json {
        let pool = pool.to_ascii_lowercase();
        let member = member.to_ascii_lowercase();
        let report = serde_json::json!({
            "pool": pool,
            "member_id": member,
            "pass": pass,
            "state_source": "offline-explicit-devices",
            "inspection_state": "read-only",
            "device_count": 1,
            "generation": generation,
            "root_digest": digest.as_str(),
            "root_copies_match": pass,
            "missing_root_copies": view.missing_root_copies,
        });
        let copies = match view.missing_root_copies {
            Some(0) => "root descriptor copies agree".to_owned(),
            Some(n) => format!("root descriptor copies missing: {n}"),
            None => "root descriptor rotation incomplete".to_owned(),
        };
        write_pool_stdout(
            "integrity-check",
            Some(format_args!("Canonical Pool {pool} member {member} verified at generation {generation} ({digest}); {copies}")),
            |stdout| writeln!(stdout, "{report}"),
        );
    } else {
        let verified = format!("Verified retained data at generation {generation} ({digest}) on member {member}");
        let copies = match view.missing_root_copies {
            Some(0) => "Root descriptor copies agree".to_owned(),
            Some(n) => format!("Root descriptor copies missing: {n}"),
            None => "Root descriptor rotation incomplete".to_owned(),
        };
        write_pool_stdout(
            "integrity-check",
            Some(format_args!("{verified}\n{copies}")),
            |stdout| writeln!(stdout, "{verified}\n{copies}"),
        );
    }
    if !pass {
        process::exit(1);
    }
}

fn canonical_status(
    pool: &str,
    member: &str,
    devices: &[PathBuf],
    expectation: tidefs_local_member::RootExpectation,
    check_append_space: bool,
    json: bool,
) -> Result<(), String> {
    use tidefs_local_member::{DatasetInventory, RootCopy};
    let reader = canonical_inventory_reader(pool, member, devices)?;
    let view = reader
        .inspect_inventory(expectation, check_append_space)
        .map_err(|e| e.to_string())?;
    let recovery = view.recovery;
    fn slot(copy: RootCopy) -> serde_json::Value {
        match copy {
            RootCopy::Blank => serde_json::json!({"state":"blank"}),
            RootCopy::Damaged => serde_json::json!({"state":"damaged"}),
            RootCopy::Valid(g) => serde_json::json!({"state":"valid","generation":g.get()}),
        }
    }
    let stamp = view.stamp;
    let digest = blake3::Hash::from_bytes(stamp.digest).to_hex();
    let pairs = view.pairs;
    let missing = view.missing_root_copies;
    let datasets = view
        .datasets
        .iter()
        .map(|(id, spec)| (canonical_hex(id.0), spec));
    if json {
        let rows: Vec<_> = datasets.map(|(id, spec)| match spec {
            DatasetInventory::Filesystem { names, files, logical_bytes } => serde_json::json!({
                "dataset_id":id,"type":"filesystem","filesystem_names":names,
                "filesystem_files":files,"filesystem_logical_bytes":logical_bytes
            }),
            DatasetInventory::Volume { capacity, mapped_bytes, hole_bytes } => serde_json::json!({"dataset_id":id,"type":"volume","volume_capacity_bytes":capacity,"volume_mapped_bytes":mapped_bytes,"volume_hole_bytes":hole_bytes}),
        }).collect();
        let retired:Vec<_>=view.retired.iter().map(|(id,r)|serde_json::json!({"dataset_id":canonical_hex(id.0),"type":r.kind.name(),"generation":r.generation.get(),"transition_observed":r.transition_observed})).collect();
        let slots: Vec<_> = pairs.into_iter().enumerate().map(|(parity,p)| {
            serde_json::json!({"parity":parity, "primary":slot(p.primary), "backup":slot(p.backup)})
        }).collect();
        let repair = match missing {
            Some(0) => serde_json::json!({"state":"not-needed","copies":0}),
            Some(n) => serde_json::json!({"state":"copies-missing","copies":n}),
            None => serde_json::json!({"state":"rotation-in-progress"}),
        };
        let mut report = serde_json::json!({
            "format":reader.format().name(),
            "pool_id":pool.to_ascii_lowercase(), "member_id":member.to_ascii_lowercase(),
            "generation":stamp.generation.get(), "root_digest":digest.as_str(),
            "root_copies_match":missing == Some(0), "root_slots":slots, "root_copy_repair":repair,
            "member_bytes":view.member_bytes, "committed_append_bytes":view.remaining_append_bytes, "datasets":rows,"retired_datasets":retired
        });
        super::snapshot::add_canonical_snapshot_rows(&mut report, &view);
        if let Some(space) = recovery {
            report["append_recovery"] = serde_json::json!({
                "abandoned_prefix_bytes":space.abandoned_prefix_bytes,
                "post_takeover_append_bytes":space.post_takeover_append_bytes,
            });
        }
        write_pool_stdout("status", None, |out| writeln!(out, "{report}"));
    } else {
        write_pool_stdout("status", None, |out| {
            writeln!(
                out,
                "Canonical member {member} of pool {pool} (offline, read-only)\nVerified generation: {}\nRoot digest: {digest}",
                stamp.generation
            )?;
            writeln!(
                out,
                "Member size: {}\nCommitted append space: {} (before writable recovery)",
                crate::output::bytes(view.member_bytes),
                crate::output::bytes(view.remaining_append_bytes)
            )?;
            if let Some(space) = recovery {
                writeln!(
                    out,
                    "Abandoned prefix: {}",
                    crate::output::bytes(space.abandoned_prefix_bytes)
                )?;
                match space.post_takeover_append_bytes {
                    Some(n) => writeln!(
                        out,
                        "Append space after takeover: {} (space check only)",
                        crate::output::bytes(n)
                    ),
                    None => writeln!(out, "No room for the takeover allocator"),
                }?;
            }
            writeln!(out, "Datasets: {}", datasets.len())?;
            for (id, spec) in datasets {
                match spec {
                    DatasetInventory::Filesystem {
                        names,
                        files,
                        logical_bytes,
                    } => writeln!(
                        out,
                        "  filesystem {id}: names: {names}, regular files: {files}, logical size: {}",
                        crate::output::bytes(*logical_bytes)
                    ),
                    DatasetInventory::Volume {
                        capacity,
                        mapped_bytes,
                        hole_bytes,
                    } => writeln!(
                        out,
                        "  volume {id}: {} logical ({} mapped, {} holes)",
                        crate::output::bytes(*capacity),
                        crate::output::bytes(*mapped_bytes),
                        crate::output::bytes(*hole_bytes)
                    ),
                }?;
            }
            super::snapshot::write_canonical_snapshot_rows(out, &view)?;
            for (id, r) in &view.retired {
                writeln!(
                    out,
                    "  retired {} {} at generation {} ({})",
                    r.kind.name(),
                    canonical_hex(id.0),
                    r.generation,
                    if r.transition_observed {
                        "transition observed"
                    } else {
                        "already present in oldest retained root"
                    }
                )?;
            }
            if !view.retired.is_empty() {
                writeln!(
                    out,
                    "Live filesystems and volumes can be attached read-only. Writable import refuses this catalog."
                )?;
            }
            match missing {
                Some(0) => writeln!(out, "Root descriptor repair: not needed"),
                Some(n) => writeln!(
                    out,
                    "Root descriptor repair: {n} missing {}",
                    if n == 1 { "copy" } else { "copies" }
                ),
                None => writeln!(out, "Root descriptor repair: blocked by an interrupted rotation"),
            }?;
            for (i, p) in pairs.iter().enumerate() {
                writeln!(out, "Parity {i}: primary {}, backup {}", p.primary, p.backup)?;
            }
            Ok(())
        });
    }
    Ok(())
}
pub(super) fn canonical_hex(id: [u8; 16]) -> String {
    format!("{:032x}", u128::from_be_bytes(id))
}

/// A canonical ID is not a pool name or a comma-separated device list.
pub(super) fn canonical_id(s: &str) -> Result<[u8; 16], String> {
    if s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("expected a 32-hex ID".into());
    }
    let mut b = [0; 16];
    for (i, out) in b.iter_mut().enumerate() {
        *out = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|e| e.to_string())?;
    }
    Ok(b)
}
