// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! `tidefsctl block` subcommands: serve TideFS volumes and manage or list
//! Linux ublk block devices.
//!
//! # Entrypoint Authority
//!
//! `tidefsctl block attach <pool>/<volume>` is the operator entrypoint for
//! ublk block-device lifecycle. Imported pools route to the live owner;
//! explicit devices are imported through the same canonical Pool runtime.
//!
//! The block-volume-adapter-daemon binary `ublk-serve` subcommand is a
//! development/harness tool and must not be used as a production device
//! lifecycle path.

#[cfg(target_os = "linux")]
#[path = "block_pack_move.rs"]
mod pack_move;
#[cfg(target_os = "linux")]
#[path = "block_local_packs.rs"]
mod local_packs;
#[cfg(target_os = "linux")]
#[path = "block_reclaim.rs"]
mod reclaim;
mod recovery;
#[cfg(all(target_os = "linux", target_endian = "little"))]
#[path = "block_guest.rs"]
mod guest;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use clap::Subcommand;
use tidefs_block_volume_adapter_ublk_control_runtime::{enumerate_device_capacities, ublk_block_device_path};
use tidefs_vfs_engine::LivePoolAdminArg;

#[cfg(all(feature = "cluster", target_os = "linux", target_endian = "little"))]
#[path = "clustered_guest_block.rs"]
mod clustered_guest;
#[cfg(all(feature = "cluster", feature = "block-volume", target_os = "linux", target_endian = "little", target_pointer_width = "64"))]
#[path = "clustered_native_block.rs"]
mod clustered_native;
#[cfg(feature = "cluster")]
#[path = "block_quorum.rs"]
mod quorum;

/// Canonical attachment mode and recovered-root preconditions.
#[derive(clap::Args, Debug)]
pub struct CanonicalAttachOptions {
    /// Expose a read-only canonical device without repairing roots or taking writer ownership.
    #[arg(long, requires = "canonical_member")]
    read_only: bool,
    /// Serve reclaim controls in an operator-owned private directory.
    /// TideFS keeps a hidden per-name directory beside the socket to recover
    /// the same path after owner loss. Keep that directory across restarts.
    #[cfg(target_os = "linux")]
    #[arg(long, requires = "canonical_member", conflicts_with = "read_only")]
    job_socket: Option<PathBuf>,
    /// Local authoritative pack directory for this pinned external-pack or pack-bank volume.
    #[arg(long,requires_all=["canonical_member","expected_root_digest"],conflicts_with="pack_copy_dir")]
    authoritative_pack_dir: Option<PathBuf>,
    /// Store auxiliary verified volume frames in this existing, privately owned local directory.
    #[arg(long, requires_all = ["canonical_member", "pack_bytes"], conflicts_with = "read_only")]
    pack_copy_dir: Option<PathBuf>,
    /// Require these inherited Linux quota IDs on auxiliary pack storage (PROJECT:GROUP).
    #[cfg(target_os = "linux")]
    #[arg(long, requires = "pack_copy_dir", value_name = "PROJECT:GROUP", value_parser = pack_quota_identity)]
    pack_quota_identity: Option<tidefs_local_member::PackQuotaIdentity>,
    /// Check active hard block limits at attach, before staging, and before linking (KiB).
    #[cfg(target_os = "linux")]
    #[arg(long, requires = "pack_quota_identity", value_name = "PROJECT_KIB:GROUP_KIB", value_parser = pack_quota_max_kib)]
    pack_quota_max_kib: Option<tidefs_local_member::PackQuotaCeilings>,
    /// Also check active hard inode limits at attach, before staging, and before linking.
    #[cfg(target_os = "linux")]
    #[arg(long, requires = "pack_quota_max_kib", value_name = "PROJECT_INODES:GROUP_INODES", value_parser = pack_quota_max_inodes)]
    pack_quota_max_inodes: Option<tidefs_local_member::PackQuotaCeilings>,
    /// Require the pack directory to be marked for this Pool, volume and quota identity.
    #[cfg(target_os = "linux")]
    #[arg(long, requires = "pack_quota_identity")]
    require_pack_quota_owner: bool,
    /// Maximum bytes per new pack including its 4 KiB header (8 KiB..16 MiB).
    #[arg(long, requires = "pack_copy_dir")]
    pack_bytes: Option<tidefs_vfs_engine::ByteSize>,
    /// Refresh the copy after writes and retire superseded packs.
    /// A busy directory disables optional copying only without S3, hard ceiling checks, or a required owner marker.
    #[arg(long, requires = "pack_copy_dir")]
    pack_follow: bool,
    /// Mirror sealed packs to a path-style S3 bucket/prefix without changing the commit path.
    #[arg(long, requires_all = ["pack_copy_dir", "s3_region", "s3_netrc"])]
    s3_mirror: Option<String>,
    /// Try a signed, verified S3 frame when neither the local pack nor member can supply it.
    #[arg(long, requires = "s3_mirror")]
    s3_read_fallback: bool,
    /// SigV4 region of the mirror endpoint.
    #[arg(long, requires = "s3_mirror")]
    s3_region: Option<String>,
    /// Absolute path of the private, operator-owned curl netrc.
    #[arg(long, requires = "s3_mirror")]
    s3_netrc: Option<PathBuf>,
    /// Reject a recovered root older than this generation.
    #[arg(long, requires = "canonical_member")]
    minimum_generation: Option<u64>,
    /// Require the committed pool root digest (64 hex digits) reported by pool status.
    #[arg(long, requires = "canonical_member", value_name = "HEX")]
    expected_root_digest: Option<blake3::Hash>,
}

#[cfg(target_os = "linux")]
fn pack_quota_identity(value: &str) -> Result<tidefs_local_member::PackQuotaIdentity, &'static str> {
    let error = "expected nonzero decimal project and group IDs as PROJECT:GROUP";
    let (project, group) = value.split_once(':').ok_or(error)?;
    Ok(tidefs_local_member::PackQuotaIdentity {
        project: project.parse().map_err(|_| error)?,
        group: group.parse().map_err(|_| error)?,
    })
}

#[cfg(target_os = "linux")]
fn pack_quota_max_kib(value: &str) -> Result<tidefs_local_member::PackQuotaCeilings, &'static str> {
    pack_quota_ceiling_pair(value, "expected nonzero decimal limits in KiB as PROJECT_KIB:GROUP_KIB")
}

#[cfg(target_os = "linux")]
fn pack_quota_max_inodes(value: &str) -> Result<tidefs_local_member::PackQuotaCeilings, &'static str> {
    pack_quota_ceiling_pair(value, "expected nonzero decimal inode limits as PROJECT_INODES:GROUP_INODES")
}

#[cfg(target_os = "linux")]
fn pack_quota_ceiling_pair(value: &str, error: &'static str)
    -> Result<tidefs_local_member::PackQuotaCeilings, &'static str>
{
    let (project, group) = value.split_once(':').ok_or(error)?;
    Ok(tidefs_local_member::PackQuotaCeilings {
        project: project.parse().map_err(|_| error)?,
        group: group.parse().map_err(|_| error)?,
    })
}

/// Subcommands for the `tidefsctl block` group.
#[derive(Subcommand, Debug)]
pub enum BlockCommand {
    /// Attach a pool as a ublk block device and serve I/O
    Attach {
        /// Named volume target in <pool>/<volume> form.
        target: String,
        /// Use the canonical file-member format. Target is POOL_ID/VOLUME_ID (32 hex each).
        #[arg(long, requires = "devices")]
        canonical_member: Option<String>,
        #[command(flatten)]
        canonical: CanonicalAttachOptions,

        /// Offline pool member devices. Omit only for a reachable live owner.
        #[arg(long, value_name = "DEVICE", num_args = 1..)]
        devices: Vec<PathBuf>,

        /// Number of hardware queues (1..UBLK_MAX_NR_QUEUES)
        #[arg(long, default_value_t = 1)]
        nr_hw_queues: u16,

        /// I/O queue depth
        #[arg(long, default_value_t = 64)]
        queue_depth: u16,

        /// Drain deadline in seconds for graceful shutdown (1..=300)
        #[arg(long, default_value_t = 30)]
        drain_deadline_secs: u64,
    },

    /// Attach a fresh managed ublk writer to the fixed voter quorum; never import local media.
    #[cfg(all(feature = "cluster", target_os = "linux"))]
    AttachWriter {
        #[command(flatten)]
        writer: super::cluster::quorum::block_deployment::HolderArgs,
        /// Request recall and wait up to this many seconds for all grants to return.
        #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..=600))]
        handoff_timeout: Option<u64>,
    },

    /// Attach a fresh managed read-only clustered volume; cold blocks require native RDMA.
    #[cfg(all(target_os = "linux", feature = "cluster"))]
    AttachReader(quorum::ReaderArgs),

    /// Serve a quorum-owned writer to one local vhost-user-blk VMM.
    #[cfg(all(feature = "cluster", target_os = "linux", target_endian = "little"))]
    ClusterGuest {
        #[command(flatten)]
        writer: super::cluster::quorum::block_deployment::HolderArgs,
    },

    /// Private trial: serve one native block disk from an authenticated writer.
    #[cfg(all(feature = "cluster", feature = "block-volume", target_os = "linux", target_endian = "little", target_pointer_width = "64"))]
    #[command(hide = true)]
    ClusterNative {
        #[command(flatten)]
        writer: super::cluster::quorum::block_deployment::BlockOwnerArgs,
    },

    /// Serve an ordinary local Pool volume to one vhost-user-blk peer.
    #[cfg(all(target_os = "linux", target_endian = "little"))]
    Guest {
        /// Named volume in POOL/VOLUME form.
        target: String,
        /// Full roster of member devices of a Pool with no live owner.
        #[arg(long, required = true, value_name = "DEVICE", num_args = 1..)]
        devices: Vec<PathBuf>,
        /// Fresh absolute socket path in a private directory.
        #[arg(long)]
        socket: PathBuf,
    },
    /// Serve one read-only canonical volume to one local vhost-user-blk VMM.
    #[cfg(all(target_os = "linux", target_endian = "little"))]
    GuestReadOnly {
        /// Exact POOL_ID/VOLUME_ID (32 hex digits each).
        target: String,
        #[arg(long)]
        canonical_member: String,
        #[arg(long)]
        device: PathBuf,
        /// Locked directory containing the fs-verity packs for a external-pack or pack-bank member.
        #[arg(long)]
        authoritative_pack_dir: Option<PathBuf>,
        /// Fresh socket name in an operator-owned private directory.
        #[arg(long)]
        socket: PathBuf,
        #[arg(long, default_value_t = 0)]
        minimum_generation: u64,
        /// Require the recovered pool root digest (64 hex digits) before publishing the socket.
        #[arg(long, value_name = "HEX")]
        expected_root_digest: Option<blake3::Hash>,
    },
    /// Exclusively serve a fixed canonical volume with stable-on-write guest I/O.
    #[cfg(all(target_os = "linux", target_endian = "little"))]
    GuestWritable {
        /// POOL_ID/VOLUME_ID; a snapshot is never a writable target.
        target: String,
        #[arg(long)]
        canonical_member: String,
        #[arg(long)]
        device: PathBuf,
        /// Hold the directory and its sealed volume packs under exclusive custody.
        #[arg(long)]
        authoritative_pack_dir: Option<PathBuf>,
        /// Fresh socket name in an operator-owned private directory.
        #[arg(long)]
        socket: PathBuf,
        #[arg(long, default_value_t = 0)]
        minimum_generation: u64,
        /// Expected committed pool root before exclusive takeover.
        #[arg(long)]
        expected_root_digest: blake3::Hash,
    },
    /// Remove a dead, unowned ublk slot by its numeric ID
    Detach {
        /// Numeric ublk device ID (e.g. 0 for /dev/ublkb0)
        device_id: u32,
    },

    /// Checkpoint a quiesced native volume before unloading its driver.
    #[cfg(target_os = "linux")]
    CheckpointNative,

    /// Prepare an exported ordinary singleton for a native read-only attach.
    #[cfg(target_os = "linux")]
    PrepareNativeReadonly {
        /// Named volume in <pool>/<volume> form.
        target: String,
        /// The sole block member of the exported local Pool.
        #[arg(long, value_name = "DEVICE")]
        devices: PathBuf,
    },

    /// Query or control reclaim on one attached canonical writer, without opening the member.
    #[cfg(target_os = "linux")]
    Reclaim(reclaim::Args),
    /// Capture the current volume through its serving writer; never reopen the member.
    #[cfg(target_os = "linux")]
    Snapshot(reclaim::capture::Args),
    /// Check a snapshot on the same live canonical attachment without capturing again.
    #[cfg(target_os = "linux")]
    SnapshotStatus(reclaim::capture::StatusArgs),
    /// Inspect or queue a verified replica move on a native pack-backed disk.
    #[cfg(target_os = "linux")]
    PackMove(pack_move::Args),
    /// Configure and move named local packs on a serving standalone Pool volume.
    #[cfg(target_os = "linux")]
    LocalPacks(local_packs::Args),
    /// List attached whole ublk disks, regardless of provider
    #[command(visible_alias = "ls")]
    List,
}

#[cfg(target_os = "linux")]
fn checkpoint_native() -> std::io::Result<()> {
    use rustix::fs::{major, minor, open, Mode, OFlags};
    use rustix::io::Errno;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let writable =
        std::fs::read_to_string("/sys/module/tidefs_block_kmod/parameters/canonical_writable")?;
    if writable.trim() != "Y"
        && std::fs::read_to_string("/sys/module/tidefs_block_kmod/parameters/ordinary_write")?
            .trim() != "Y"
    {
        return Err(Errno::OPNOTSUPP.into());
    }
    let dev = std::fs::read_to_string("/sys/block/tidefs/dev")?;
    let file = std::fs::File::from(open(
        "/dev/tidefs",
        OFlags::RDWR | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let meta = file.metadata()?;
    let (major, minor) = (major(meta.rdev()), minor(meta.rdev()));
    if !meta.file_type().is_block_device() || dev.trim() != format!("{major}:{minor}") {
        return Err(Errno::NODEV.into());
    }
    tidefs_linux_fsverity::native_checkpoint(&file)
}

#[cfg(target_os = "linux")]
fn prepare_native_readonly(raw_target: &str, member: PathBuf) -> Result<u64, String> {
    use std::os::unix::fs::FileTypeExt;
    use tidefs_local_object_store::{pool::AdmittedPoolOpen, StoreOptions};
    use tidefs_types_pool_label_core::PoolState;

    let target = crate::parser::parse_dataset_target(raw_target)?;
    if !member.metadata().map_err(|error| error.to_string())?.file_type().is_block_device() {
        return Err("native handoff requires a block member".into());
    }
    let devices = [member];
    let selected = tidefs_pool_scan::scan_labels_with_offsets(&devices)
        .map_err(|error| format!("scan member: {error}"))?;
    let config = tidefs_pool_scan::PoolAssembler::assemble(&selected.entries, None)
        .map_err(|error| format!("assemble Pool: {error}"))?;
    if config.pool_name != target.pool || config.device_tree.leaf_count() != 1 {
        return Err("native handoff requires the named singleton Pool".into());
    }
    let metadata = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)?;
    let mut owner = tidefs_pool_import::pool_import_owned_for_named_fixed_roster(
        &devices, Path::new("/run/tidefs/import"), config.pool_uuid, &target.pool,
    ).map_err(|error| format!("claim exported Pool: {error}"))?;
    let options = StoreOptions::default();
    let preflight = (|| {
        if owner.imported().config.state != PoolState::Exported {
            return Err("Pool must be cleanly exported; recover and detach the ublk owner first".into());
        }
        let probe = open_fixed_roster_pool(&mut owner, &metadata, &options, AdmittedPoolOpen::OfflineInspection)?;
        probe.open_volume(&target.dataset).map(|volume| volume.dataset_id())
            .map_err(|error| error.to_string())
    })();
    let id = match preflight {
        Ok(id) => id,
        Err(error) => return match owner.export() {
            Ok(()) => Err(error),
            Err(cleanup) => Err(format!("{error}; release refused claim: {cleanup}")),
        },
    };
    let mut uncertain = true;
    let checkpoint = (|| {
        let pool = owner.open_fixed_roster_pool(&metadata, &options, AdmittedPoolOpen::Writable)
            .map_err(|error| format!("open writable Pool: {error}"))?;
        owner.activate_admitted_labels().map_err(|error| format!("activate Pool labels: {error}"))?;
        let mut runtime = tidefs_pool_runtime::PoolRuntime::open(pool)
            .map_err(|error| format!("open writable volume catalog: {error}"))?;
        let open = runtime.open_volume(&target.dataset).map_err(|error| error.to_string())?;
        if open.dataset_id() != id {
            return Err("volume identity changed during writable recovery".into());
        }
        drop(open);
        let checkpoint = runtime.checkpoint_volume_for_readonly_handoff(&target.dataset)
            .map_err(|error| error.to_string());
        uncertain = runtime.publication_requires_reopen();
        checkpoint
    })();
    if uncertain {
        let error = checkpoint.err().unwrap_or_else(|| "checkpoint outcome is uncertain".into());
        return Err(match owner.release_for_recovery() {
            Ok(()) => format!("{error}; Pool not cleanly exported; reopen to establish the outcome"),
            Err(cleanup) => format!("{error}; Pool not cleanly exported; release for recovery: {cleanup}"),
        });
    }
    match (checkpoint, owner.export_offline()) {
        (Ok(bytes), Ok(())) => Ok(bytes),
        (Ok(bytes), Err(error)) => Err(format!("inventory selected ({bytes} bytes), but export did not complete: {error}")),
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(cleanup)) => Err(format!("{error}; additionally failed to export: {cleanup}")),
    }
}

/// Route a [`BlockCommand`] to the appropriate handler.
pub fn handle_block(cmd: BlockCommand) {
    match cmd {
        #[cfg(target_os = "linux")]
        BlockCommand::PrepareNativeReadonly { target, devices } => {
            let _guard = super::authz::require_local_only("block prepare-native-readonly");
            match prepare_native_readonly(&target, devices) {
                Ok(bytes) => tidefs_diagnostic_output::message(format_args!(
                    "tidefsctl block prepare-native-readonly: inventory selected and Pool exported ({bytes} bytes)"
                )),
                Err(error) => {
                    eprintln!("tidefsctl block prepare-native-readonly: {error}");
                    process::exit(1);
                }
            }
        }
        #[cfg(target_os = "linux")]
        BlockCommand::CheckpointNative => {
            let _guard = super::authz::require_local_only("block checkpoint-native");
            if let Err(e) = checkpoint_native() {
                eprintln!("tidefsctl block checkpoint-native: {e}");
                process::exit(1);
            }
        }
        #[cfg(all(feature = "cluster", target_os = "linux", target_endian = "little"))]
        BlockCommand::ClusterGuest { writer } => {
            let _guard = super::authz::require_local_only("block cluster-guest");
            if let Err(e) = quorum::attach_guest(writer) {
                super::cluster::cluster_message(format_args!("tidefsctl block cluster-guest: {e}"));
                process::exit(1);
            }
        }
        #[cfg(all(feature = "cluster", feature = "block-volume", target_os = "linux", target_endian = "little", target_pointer_width = "64"))]
        BlockCommand::ClusterNative { writer } => {
            let _guard = super::authz::require_local_only("block cluster-native");
            if let Err(e) = clustered_native::run(writer) {
                super::cluster::cluster_message(format_args!("tidefsctl block cluster-native: {e}"));
                process::exit(1);
            }
        }
        #[cfg(all(feature = "cluster", target_os = "linux"))]
        BlockCommand::AttachWriter {
            writer,
            handoff_timeout,
        } => {
            let _guard = super::authz::require_local_only("block attach-writer");
            if let Err(e) = quorum::attach(writer, handoff_timeout) {
                super::cluster::cluster_message(format_args!("tidefsctl block attach-writer: {e}"));
                process::exit(1);
            }
        }
        #[cfg(all(target_os = "linux", feature = "cluster"))]
        BlockCommand::AttachReader(reader) => {
            let _guard = super::authz::require_local_only("block attach-reader");
            if let Err(e) = quorum::attach_reader(reader) {
                super::cluster::cluster_message(format_args!("tidefsctl block attach-reader: {e}"));
                process::exit(1);
            }
        }
        BlockCommand::Attach {
            target,
            canonical_member,
            canonical,
            devices,
            nr_hw_queues,
            queue_depth,
            drain_deadline_secs,
        } => {
            if let Some(member) = canonical_member {
                let result = {
                    let _guard = super::authz::require_local_only("block attach");
                    attach_canonical(
                        &target,
                        &member,
                        &devices,
                        nr_hw_queues,
                        queue_depth,
                        drain_deadline_secs,
                        canonical,
                    )
                };
                if let Err(e) = result {
                    eprintln!("tidefsctl block attach: {e}");
                    process::exit(1);
                }
                return;
            }
            if let Err(err) = handle_attach(
                &target,
                &devices,
                nr_hw_queues,
                queue_depth,
                drain_deadline_secs,
            ) {
                tidefs_diagnostic_output::message(format_args!("tidefsctl block attach: {err}"));
                process::exit(1);
            }
        }
        #[cfg(all(target_os = "linux", target_endian = "little"))]
        BlockCommand::Guest {
            target,
            devices,
            socket,
        } => {
            let _guard = super::authz::require_local_only("block guest");
            if let Err(e) = guest::run(&target, &devices, socket) {
                eprintln!("tidefsctl block guest: {e}");
                process::exit(1);
            }
        }
        #[cfg(all(target_os = "linux", target_endian = "little"))]
        BlockCommand::GuestReadOnly {
            target,
            canonical_member,
            device,
            authoritative_pack_dir,
            socket,
            minimum_generation,
            expected_root_digest,
        } => {
            let _guard = super::authz::require_local_only("block guest-read-only");
            let serve = || -> Result<(), String> {
                use super::pool::canonical_id as id;
                let (p, v) = target.split_once('/').ok_or("expected POOL_ID/VOLUME_ID")?;
                tidefs_guest_block::serve_readonly_with_pack(
                    &socket,
                    &device,
                    tidefs_local_member::MemberIdentity {
                        pool: id(p)?,
                        member: id(&canonical_member)?,
                    },
                    tidefs_local_member::DatasetId(id(v)?),
                    tidefs_local_member::RootExpectation {
                        minimum_generation,
                        expected_digest: expected_root_digest.map(|d| *d.as_bytes()),
                    },
                    authoritative_pack_dir.as_deref(),
                )
                .map_err(|e| e.to_string())
            };
            if let Err(e) = serve() {
                eprintln!("tidefsctl block guest-read-only: {e}");
                process::exit(1);
            }
        }
        #[cfg(all(target_os = "linux", target_endian = "little"))]
        BlockCommand::GuestWritable {
            target,
            canonical_member,
            device,
            authoritative_pack_dir,
            socket,
            minimum_generation,
            expected_root_digest,
        } => {
            let _guard = super::authz::require_local_only("block guest-writable");
            let serve = || -> Result<(), String> {
                use super::pool::canonical_id as id;
                let (p, v) = target.split_once('/').ok_or("expected POOL_ID/VOLUME_ID")?;
                if v.contains('@') {
                    return Err("cannot export a snapshot for writing".into());
                }
                tidefs_guest_block::serve_writable_with_pack(
                    &socket,
                    &device,
                    tidefs_local_member::MemberIdentity {
                        pool: id(p)?,
                        member: id(&canonical_member)?,
                    },
                    tidefs_local_member::DatasetId(id(v)?),
                    minimum_generation,
                    *expected_root_digest.as_bytes(),
                    authoritative_pack_dir.as_deref(),
                )
                .map_err(|e| e.to_string())
            };
            if let Err(e) = serve() {
                eprintln!("tidefsctl block guest-writable: {e}");
                process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        BlockCommand::LocalPacks(args) => args.run(),
        #[cfg(target_os = "linux")]
        BlockCommand::PackMove(args) => {
            let _guard = super::authz::require_local_only("block pack-move");
            if let Err(e) = args.run() {
                eprintln!("tidefsctl block pack-move: {e}");
                process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        BlockCommand::Reclaim(args) => {
            use std::io::{self, Write};

            let _guard = super::authz::require_local_only("block reclaim");
            if let Err(e) = reclaim::client(args) {
                let _ = writeln!(io::stderr().lock(), "tidefsctl block reclaim: {e}");
                process::exit(1)
            }
        }
        #[cfg(target_os = "linux")]
        BlockCommand::Snapshot(args) => {
            use std::io::{self, Write};

            let _guard = super::authz::require_local_only("block snapshot");
            if let Err(e) = reclaim::capture::client(args) {
                let _ = writeln!(io::stderr().lock(), "tidefsctl block snapshot: {e}");
                process::exit(1)
            }
        }
        #[cfg(target_os = "linux")]
        BlockCommand::SnapshotStatus(args) => {
            use std::io::{self, Write};

            let _guard = super::authz::require_local_only("block snapshot-status");
            if let Err(e) = reclaim::capture::status_client(args) {
                let _ = writeln!(io::stderr().lock(), "tidefsctl block snapshot-status: {e}");
                process::exit(1)
            }
        }
        BlockCommand::Detach { device_id } => {
            if let Err(err) = handle_detach(device_id) {
                eprintln!("tidefsctl block detach: {err}");
                process::exit(1);
            }
        }
        BlockCommand::List => {
            if let Err(err) = handle_list() {
                eprintln!("tidefsctl block list: {err}");
                process::exit(1);
            }
        }
    }
}

// ── Attach ────────────────────────────────────────────────────────────

fn attach_canonical(
    target: &str,
    member: &str,
    devices: &[PathBuf],
    nr_hw_queues: u16,
    queue_depth: u16,
    drain_deadline_secs: u64,
    canonical: CanonicalAttachOptions,
) -> Result<(), String> {
    let [path] = devices else {
        return Err("canonical attach requires exactly one --devices path".into());
    };
    if nr_hw_queues != 1 || !(1..=64).contains(&queue_depth) {
        return Err("canonical attach requires one queue and depth 1..64".into());
    }
    daemon::ublk_control_open::validate_ublk_drain_deadline(drain_deadline_secs)
        .map_err(|error| error.to_string())?;
    let (p, v) = target.split_once('/').ok_or("expected POOL_ID/VOLUME_ID")?;
    use super::pool::canonical_id as id;
    let (pool_id, member_id, volume_id) = (id(p)?, id(member)?, id(v)?);
    #[cfg(target_os = "linux")]
    // Inode ceilings already require block ceilings at argument parsing.
    let strict_pack_directory = canonical.require_pack_quota_owner || canonical.pack_quota_max_kib.is_some();
    #[cfg(not(target_os = "linux"))]
    let strict_pack_directory = false;
    use daemon::storage_backend::CanonicalVolumeBackend;
    use tidefs_block_volume_adapter_daemon as daemon;
    // Refuse an invalid destination or target before taking over the member.
    let mirror = canonical
        .s3_mirror
        .as_deref()
        .zip(canonical.s3_region.as_deref())
        .zip(canonical.s3_netrc.as_deref())
        .map(|((base, region), cred)| {
            tidefs_local_member::S3Mirror::new(base, region, cred).map(|m| {
                Arc::new(if canonical.s3_read_fallback {
                    m.with_read_fallback()
                } else {
                    m
                })
            })
        })
        .transpose()
        .map_err(|e| e.to_string())?;
    let pack = canonical
        .pack_copy_dir
        .as_ref()
        .zip(
            canonical
                .pack_bytes
                .map(|size| crate::output::size_or_exit("--pack-bytes", size)),
        )
        .map(|(path, n)| {
            let target = tidefs_local_member::PackTarget::from_bytes(n)?;
            #[cfg(target_os = "linux")]
            let directory = tidefs_local_member::PackDirectory::open_for_volume(
                path, pool_id, volume_id, canonical.pack_quota_identity,
                canonical.pack_quota_max_kib, canonical.pack_quota_max_inodes, canonical.require_pack_quota_owner,
            );
            #[cfg(not(target_os = "linux"))]
            let directory = tidefs_local_member::PackDirectory::open(path);
            match directory {
                Ok(dir) => Ok(Some((Arc::new(dir), target))),
                Err(tidefs_local_member::Error::MemberBusy)
                    if canonical.pack_follow && mirror.is_none() && !strict_pack_directory =>
                {
                    eprintln!("auxiliary pack directory busy: {}; pack copying disabled for this attachment", path.display());
                    Ok(None)
                }
                Err(error) => Err(error),
            }
        })
        .transpose()
        .map_err(|e| e.to_string())?
        .flatten();
    let authority = canonical.authoritative_pack_dir.as_deref();
    let open = |path: &std::path::Path, pool, member, volume, root| {
        if canonical.read_only {
            CanonicalVolumeBackend::open_read_only(path, pool, member, volume, root, authority)
        } else {
            CanonicalVolumeBackend::open_with_pack(path, pool, member, volume, root, authority)
        }
    };
    daemon::ublk_control_open::check_fixed_export_host().map_err(|e| e.to_string())?;
    // Reserve the pressure worker under admission; it and any later pack worker
    // must inherit the sigwait mask so process-wide TERM drains the device.
    let shutdown = Arc::new(AtomicBool::new(false));
    let signals = daemon::signal_shutdown::install_signal_shutdown_thread(
        "canonical block attach",
        Arc::clone(&shutdown),
    )?;
    #[cfg(target_os = "linux")]
    let jobs = match canonical
        .job_socket
        .as_ref()
        .map(|p| reclaim::Endpoint::bind(p)?.reserve([pool_id, member_id, volume_id]))
        .transpose()
    {
        Ok(j) => j,
        Err(e) => {
            signals.finish();
            return Err(e.to_string());
        }
    };
    let mut backend = match open(
        path,
        pool_id,
        member_id,
        volume_id,
        tidefs_local_member::RootExpectation {
            minimum_generation: canonical.minimum_generation.unwrap_or(0),
            expected_digest: canonical.expected_root_digest.map(|d| *d.as_bytes()),
        },
    ) {
        Ok(b) => b,
        Err(e) => {
            signals.finish();
            return Err(e.to_string());
        }
    };
    #[cfg(target_os = "linux")]
    let mut control = match jobs.as_ref().map(|_| backend.job_control()).transpose() {
        Ok(control) => control,
        Err(e) => {
            signals.finish();
            return Err(e.to_string());
        }
    };
    let worker = match pack
        .map(|(dir, target)| backend.prepare_pack_service(dir, target, canonical.pack_follow, mirror))
        .transpose()
    {
        Ok(worker) => worker,
        Err(e) => {
            signals.finish();
            return Err(e.to_string());
        }
    };
    let mut serving = |_| {
        #[cfg(target_os = "linux")]
        if let Some((server, control)) = jobs.as_ref().zip(control.take()) {
            server.activate(control);
        }
        if let Some(worker) = &worker {
            worker.activate();
        }
    };
    let res = daemon::ublk_control_open::run_canonical_ublk_device(
        &mut backend,
        shutdown,
        queue_depth,
        drain_deadline_secs,
        Some(&mut serving),
    );
    #[cfg(target_os = "linux")]
    drop(jobs);
    signals.finish();
    if let Some(worker) = worker {
        let report = if res.is_ok() {
            worker.finish_detached()
        } else {
            worker.finish()
        };
        let stats = report.map_err(|e| e.to_string()).and_then(|report| {
            if let Some(error) = &report.detach_retirement_error {
                eprintln!("auxiliary pack detach retirement stopped: {error}");
            }
            if let Some(error) = &report.retirement_sync_last_error {
                eprintln!("auxiliary pack retirement sync failures={}: {error}", report.retirement_sync_failures);
            }
            if report.retirement_header_failures != 0 {
                eprintln!("auxiliary pack retirement header read failures: {}", report.retirement_header_failures);
            }
            if report.readonly_unlink_refusals != 0 {
                eprintln!("auxiliary pack read-only unlink refusals: {}", report.readonly_unlink_refusals);
            }
            if report.refused_retirements != 0 {
                eprintln!("auxiliary pack retirements refused: {}", report.refused_retirements);
            }
            if report.link_sync_failures != 0 {
                eprintln!("auxiliary pack link sync failures: {}", report.link_sync_failures);
            }
            if report.link_readback_failures != 0 {
                eprintln!("auxiliary pack link readback failures: {}", report.link_readback_failures);
            }
            if report.anonymous_io_failures != 0 {
                eprintln!("auxiliary pack unnamed write or sync failures: {}", report.anonymous_io_failures);
            }
            if report.readonly_bypasses != 0 {
                eprintln!("auxiliary pack read-only create refusals: {}", report.readonly_bypasses);
            }
            let (s3_hits,s3_fallbacks)=backend.remote_read_counts().map_err(|e|e.to_string())?;
            backend.pack_read_counts().map(|(reads, fallbacks)| {
                eprintln!("auxiliary pack reads={reads} fallbacks={fallbacks} retired={} s3_frame_reads={s3_hits} s3_read_fallbacks={s3_fallbacks} remote_verified_bytes={} remote_failures={} remote_retries={} remote_retry_pending={} remote_last_error={:?} space_bypasses={} quota_bypasses={} error={:?}", report.retired_packs, crate::output::bytes(report.remote_verified_bytes), report.remote_failures, report.remote_retries, report.remote_retry_pending, report.remote_last_error, report.space_bypasses, report.quota_bypasses, report.error);
            }).map_err(|e|e.to_string())
        });
        if let Err(e) = stats {
            eprintln!("auxiliary pack statistics unavailable: {e}");
        }
    }
    res.map(|_| ()).map_err(|e| e.to_string())
}

fn open_fixed_roster_pool(
    owner: &mut tidefs_pool_import::PoolImportOwner,
    metadata_dir: &Path,
    options: &tidefs_local_object_store::StoreOptions,
    view: impl Into<tidefs_pool_import::ServingView>,
) -> Result<tidefs_pool_runtime::PoolRuntime, String> {
    let pool = owner.open_fixed_roster_pool(metadata_dir, options, view)
        .map_err(|error| error.to_string())?;
    tidefs_pool_runtime::PoolRuntime::open(pool).map_err(|error| error.to_string())
}

fn handle_attach(
    raw_target: &str,
    devices: &[PathBuf],
    nr_hw_queues: u16,
    queue_depth: u16,
    drain_deadline_secs: u64,
) -> Result<(), String> {
    let _guard = super::authz::require_local_only("block attach");
    let target = crate::parser::parse_dataset_target(raw_target)?;
    tidefs_block_volume_adapter_daemon::ublk_control_open::validate_named_export_queues(
        nr_hw_queues, queue_depth,
    )
    .map_err(|error| error.to_string())?;

    tidefs_block_volume_adapter_daemon::ublk_control_open::validate_ublk_drain_deadline(drain_deadline_secs)
        .map_err(|error| error.to_string())?;

    let live_args = super::live_owner::live_admin_args([
        ("volume", LivePoolAdminArg::String(target.dataset.clone())),
        ("nr_hw_queues", LivePoolAdminArg::U64(nr_hw_queues.into())),
        ("queue_depth", LivePoolAdminArg::U64(queue_depth.into())),
        (
            "drain_deadline_secs",
            LivePoolAdminArg::U64(drain_deadline_secs),
        ),
    ]);

    if devices.is_empty() {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "block", "attach", &target.pool, false, live_args,
        );
    }

    let selected = tidefs_pool_scan::scan_labels_with_offsets(devices)
        .map_err(|err| format!("scan Pool devices: {err}"))?;
    let config = tidefs_pool_scan::PoolAssembler::assemble(&selected.entries, None)
        .map_err(|err| format!("assemble Pool devices: {err}"))?;
    if config.pool_name != target.pool {
        return Err(format!(
            "devices belong to pool '{}', not requested pool '{}'",
            config.pool_name, target.pool
        ));
    }
    let admit_explicit_paths = |config: &tidefs_pool_scan::PoolConfig, selected: &tidefs_pool_scan::SelectedLabels| {
        if config.device_tree.leaf_count() != devices.len() {
            return Err("every supplied device must be a selected Pool member".to_owned());
        }
        // A live owner receives the Pool UUID, not the supplied labels.
        tidefs_pool_import::verify_selected_label_features(&selected.features)
            .map_err(|error| error.to_string())?;
        if selected.features.incompat & tidefs_types_pool_label_core::features::ENCRYPTION_INCOMPAT != 0 {
            return Err("ordinary block attach does not support device-level encryption".into());
        }
        tidefs_pool_import::verify_selected_device_layouts(selected)
            .and_then(|()| tidefs_pool_import::verify_selected_commit_groups(selected))
            .and_then(|()| tidefs_pool_import::verify_selected_label_feature_agreement(selected))
            .and_then(|()| tidefs_pool_import::verify_selected_device_classes(selected))
            .and_then(|()| tidefs_pool_import::verify_selected_pool_states(selected))
            .and_then(|()| tidefs_pool_import::verify_selected_pool_lifecycle(selected))
            .map_err(|error| error.to_string())?;
        // The live owner uses its own handles. Reopen the requester's paths
        // and bind their labels to the selected roster before routing or
        // starting standalone recovery.
        tidefs_pool_import::verify_live_selected_members(config, selected)
            .map_err(|error| error.to_string())?;
        Ok(())
    };
    admit_explicit_paths(&config, &selected)?;
    super::live_owner::route_reachable_owner_for_uuid_with_format_and_args(
        "block", "attach", &target.pool, config.pool_uuid, false, live_args.clone(),
    );
    // Reject unsupported hosts before changing any startup record or running
    // writable recovery. Forwarded requests use the live owner's carrier.
    tidefs_block_volume_adapter_daemon::ublk_control_open::check_standalone_export_host()
        .map_err(|error| error.to_string())?;
    // A setup refusal must not change a startup record, a slot, or a Pool claim.
    let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)?;
    let lock_dir = PathBuf::from("/run/tidefs/import");
    let runtime_dir = PathBuf::from("/run/tidefs/pools").join(hex_uuid(&config.pool_uuid));
    let standalone_owner =
        recovery::StandaloneBlockOwner::acquire(&runtime_dir, config.pool_uuid, &target.dataset)
            .map_err(|error| {
                format!(
                    "reserve standalone block owner for {}/{}: {error}",
                    target.pool, target.dataset
                )
            })?;
    let (predecessor, recovery_disk) = {
        // Refresh label state after acquiring the standalone attach exclusion.
        let selected = tidefs_pool_scan::scan_labels_with_offsets(devices)
            .map_err(|error| format!("rescan Pool devices: {error}"))?;
        let current = tidefs_pool_scan::PoolAssembler::assemble(&selected.entries, None)
            .map_err(|error| format!("assemble current Pool devices: {error}"))?;
        if current.pool_uuid != config.pool_uuid || current.pool_name != config.pool_name {
            return Err("Pool identity changed during block attach".to_string());
        }
        admit_explicit_paths(&current, &selected)?;
        let active_label = current.state == tidefs_types_pool_label_core::PoolState::Active;
        // A crash can land after the label write but before lock release.
        let predecessor = tidefs_pool_import::stale_carrier_owner(&lock_dir, &config.pool_uuid)
            .map_err(|error| format!("inspect Pool import lock for ublk recovery: {error}"))?;
        if let Some(predecessor) = predecessor {
            let record = standalone_owner.read().map_err(|error| {
                format!(
                    "refuse ublk recovery for {}/{}: recorded disk incarnation: {error}",
                    target.pool, target.dataset
                )
            })?;
            let disk = match record {
                recovery::DiskRecord::Pending(slot) => {
                    slot.retire().map_err(|error| format!("recover pending ublk startup: {error}"))?;
                    None
                }
                recovery::DiskRecord::Published(disk) => {
                    let retired = disk.slot_retired().map_err(|error| {
                        format!("inspect recorded ublk slot {} before recovery: {error}", disk.dev_id)
                    })?;
                    if retired {
                        tidefs_diagnostic_output::message(format_args!("tidefsctl block attach: recorded ublk slot {} retired; allocating a fresh disk", disk.dev_id));
                    }
                    (!retired).then_some(disk)
                }
            };
            // Keep the stale Pool claim until it is atomically replaced.
            (Some(predecessor), disk)
        } else {
            // The owner could have become reachable since the first scan.
            // Its cached endpoint cannot arbitrate a new import; the Pool
            // claim below excludes a live owner or a retained I/O provider.
            super::live_owner::route_reachable_owner_for_uuid_with_format_and_args(
                "block", "attach", &target.pool, config.pool_uuid, false, live_args,
            );
            if active_label {
                standalone_owner
                    .require_replaceable_startup_record()
                    .map_err(|error| {
                        format!(
                            "refuse fresh ublk attach for {}/{}: {error}",
                            target.pool, target.dataset
                        )
                    })?;
            }
            (None, None)
        }
    };

    use tidefs_block_volume_adapter_daemon::signal_shutdown::install_signal_shutdown_thread;
    use tidefs_block_volume_adapter_daemon::storage_backend::{
        BlockVolumeStorageBackend, PoolVolumeBackend, StandalonePoolRuntime,
    };
    use tidefs_block_volume_adapter_daemon::ublk_control_open::{
        run_standalone_ublk_device, NamedUblkError, PoolUblkDisk, PublishUblkDisk, QueueWaker,
    };
    use tidefs_posix_filesystem_adapter_daemon::live_owner::{start_block_owner, LiveOwnerConfig};

    // Recovery can start checksum workers while opening the Pool. They must
    // inherit the stop mask so process-wide TERM reaches the drain waiter.
    let shutdown = Arc::new(AtomicBool::new(false));
    // A signal requests a stop; the live owner must keep accepting requests
    // until the serving queue confirms shutdown can begin.
    let signal_requested = Arc::new(AtomicBool::new(false));
    let _signal_thread =
        install_signal_shutdown_thread("tidefsctl block attach", Arc::clone(&signal_requested))?;

    // Make the startup record visible before acquiring a new Pool claim.
    // During takeover the predecessor's claim is still protecting the Pool.
    let pending = if recovery_disk.is_none() {
        Some(standalone_owner.arm_allocation().map_err(|error| {
            format!("record pending ublk startup for {}/{}: {error}", target.pool, target.dataset)
        })?)
    } else {
        None
    };
    let recovery_requested = predecessor.is_some();
    let mut import_owner = tidefs_pool_import::pool_import_owned_for_carrier(
        devices,
        &lock_dir,
        config.pool_uuid,
        &target.pool,
        predecessor,
    )
    .map_err(|error| format!("import Pool: {error}"))?;
    let finish_setup_error = |error: String, owner: tidefs_pool_import::PoolImportOwner| {
        // No kernel slot has been allocated by this attempt. A failed
        // takeover must still leave the record paired with the Pool claim.
        if recovery_requested {
            drop(owner);
            return format!("{error}; Pool label export withheld because ublk recovery setup did not complete");
        }
        if let Err(export_error) = owner.export() {
            return format!("{error}; additionally failed to export Pool: {export_error}");
        }
        match standalone_owner.clear() {
            Ok(()) => error,
            Err(cleanup) => format!("{error}; additionally failed to remove released ublk disk record: {cleanup}"),
        }
    };
    let store_options = tidefs_local_object_store::StoreOptions::default();
    #[cfg(target_os = "linux")]
    let store_options = tidefs_local_object_store::StoreOptions {
        worker_budget: tidefs_local_object_store::worker_budget::WorkerBudget::for_mounted(None),
        ..store_options
    };
    use tidefs_local_object_store::pool::AdmittedPoolOpen;
    // Resolve access under the import claim without another member path
    // lookup. An inadmissible target must not cause recovery or reclamation.
    let admission = open_fixed_roster_pool(
        &mut import_owner, &metadata_dir, &store_options, AdmittedPoolOpen::VolumeProbe,
    )
    .and_then(|probe| {
        probe.open_volume_export(&target.dataset)
            .map(|volume| (*volume.dataset_id().as_bytes(), volume.export_read_only()))
            .map_err(|error| error.to_string())
    });
    let (dataset_id, read_only) = match admission {
        Ok(target) => target,
        Err(error) => {
            return Err(finish_setup_error(
                format!("inspect Pool volume '{}': {error}", target.dataset),
                import_owner,
            ));
        }
    };

    #[cfg(target_os = "linux")]
    let view = tidefs_pool_import::ServingView::Hosted(if read_only {
        tidefs_pool_import::HostedAccess::ReadOnly
    } else {
        tidefs_pool_import::HostedAccess::Writable
    });
    #[cfg(not(target_os = "linux"))]
    let view = if read_only { AdmittedPoolOpen::ReadOnly } else { AdmittedPoolOpen::Writable };
    let open = open_fixed_roster_pool(&mut import_owner, &metadata_dir, &store_options, view);
    let runtime = match open {
        Ok(runtime) => runtime,
        Err(error) => {
            return Err(finish_setup_error(
                format!("open canonical Pool runtime: {error}"),
                import_owner,
            ));
        }
    };
    let runtime = Arc::new(StandalonePoolRuntime::new(runtime));
    let backend_result =
        PoolVolumeBackend::open_shared(Arc::clone(&runtime), &target.dataset, false);
    let mut backend = match backend_result {
        Ok(backend) => backend,
        Err(error) => {
            drop(runtime);
            return Err(finish_setup_error(
                format!("open Pool volume '{}': {error}", target.dataset),
                import_owner,
            ));
        }
    };

    if backend.dataset_id() != dataset_id || backend.is_read_only() != read_only {
        drop(backend);
        drop(runtime);
        return Err(finish_setup_error(
            "Pool volume identity or access changed during open".into(),
            import_owner,
        ));
    }
    if !read_only {
        if let Err(error) = import_owner.activate_admitted_labels() {
            drop(backend);
            drop(runtime);
            return Err(format!("activate standalone Pool labels: {error}; export withheld, recover this carrier claim"));
        }
    }

    // Both new and recovered disks get an import-local registration. The
    // provider reexec is the existing tidefs-io entry point, not the carrier.
    #[cfg(target_os = "linux")]
    let host = match runtime.join_host_io(!read_only)
    {
        Ok(host) => host,
        Err(error) => {
            drop(backend);
            if let Err(failure) = runtime.retire_host_io() {
                return Err(format!("register standalone Pool host I/O: {error}; Pool export withheld: {failure}"));
            }
            drop(runtime);
            return Err(finish_setup_error(format!("register standalone Pool host I/O: {error}"), import_owner));
        }
    };

    if let Some(disk) = &recovery_disk {
        tidefs_diagnostic_output::message(format_args!(
            "tidefsctl block attach: recovering exact ublk device {}",
            disk.dev_id
        ));
    } else {
        tidefs_diagnostic_output::message(format_args!("tidefsctl block attach: launching ublk live device (queues={nr_hw_queues} depth={queue_depth})"));
    }

    let owner_config = LiveOwnerConfig {
        pool_name: target.pool.clone(),
        pool_uuid: config.pool_uuid,
        backing_dir: metadata_dir,
        mountpoint: PathBuf::from(format!("ublk:{}", target.dataset)),
        runtime_dir,
        read_only,
        rebuild_only: false,
    };
    let (request_stop, export_requests) = std::sync::mpsc::channel();
    let close_waker = QueueWaker::new().ok();
    #[cfg(target_os = "linux")]
    let named_packs = backend.enable_named_pack_control().unwrap_or_else(|error| {
        tidefs_diagnostic_output::message(format_args!("tidefsctl block attach: named-pack control unavailable: {error}"));
        None
    });
    let mut live_owner = match start_block_owner(
        owner_config,
        Arc::clone(&runtime),
        target.dataset.clone(),
        Arc::clone(&shutdown),
        request_stop,
        close_waker.clone(),
        #[cfg(target_os = "linux")]
        named_packs,
    ) {
        Ok(owner) => owner,
        Err(error) => {
            drop(backend);
            #[cfg(target_os = "linux")]
            if let Err(failure) = runtime.retire_host_io() {
                return Err(format!("start ublk live owner: {error}; Pool export withheld: {failure}"));
            }
            drop(runtime);
            return Err(finish_setup_error(
                format!("start ublk live owner: {error}"),
                import_owner,
            ));
        }
    };
    let mut unpublished_removed = false;
    let mut publish = |disk| standalone_owner.publish(disk);
    let carrier_result = std::thread::scope(|scope| {
        use std::sync::mpsc::{channel, RecvTimeoutError};
        use std::time::Duration;

        let (serving, retire) = channel();
        let runtime = &runtime;
        #[cfg(target_os = "linux")]
        let host = host.as_ref();
        let (shutdown_for_host, host_waker) = (&shutdown, close_waker.as_ref());
        let worker = scope.spawn(move || {
            const RETIREMENT_RETRIES: u8 = 3;
            #[cfg(target_os = "linux")]
            let monitor_host = host.is_some();
            #[cfg(not(target_os = "linux"))]
            let monitor_host = false;
            if (read_only && !monitor_host) || retire.recv().is_err() {
                return;
            }
            let mut retirement_retries = 0;
            let mut retirement_enabled = !read_only;
            while let Err(RecvTimeoutError::Timeout) =
                retire.recv_timeout(Duration::from_millis(50))
            {
                #[cfg(target_os = "linux")]
                if host.is_some_and(standalone_host_disconnected) {
                    // Share the installer/reader's loss fence with the
                    // control endpoint. Do not consume a provider reply.
                    shutdown_for_host.store(true, std::sync::atomic::Ordering::Release);
                    if let Some(waker) = host_waker.as_ref() { waker.notify(); }
                    // A queued request may be waiting for this shutdown.
                    // The next owner guard will mirror sticky provider loss.
                    drop(runtime.try_lock());
                    break;
                }
                if !retirement_enabled { continue; }
                if let Some(turn) = runtime.try_service_idle() {
                    match turn {
                        Ok(()) => retirement_retries = 0,
                        Err((error, true)) if retirement_retries < RETIREMENT_RETRIES => {
                            retirement_retries += 1;
                            tidefs_diagnostic_output::message(format_args!(
                                "standalone Pool retirement transfer failed; retry {retirement_retries}/{RETIREMENT_RETRIES}: {error}"
                            ));
                        }
                        Err((error, _)) => {
                            tidefs_diagnostic_output::message(format_args!("standalone Pool retirement stopped: {error}"));
                            if matches!(error,
                                tidefs_pool_runtime::PoolRuntimeError::PublicationRequiresReopen
                                | tidefs_pool_runtime::PoolRuntimeError::PublicationOutcomeUncertain(_))
                            {
                                shutdown_for_host.store(true, std::sync::atomic::Ordering::Release);
                                if let Some(waker) = host_waker.as_ref() { waker.notify(); }
                                break;
                            }
                            if !monitor_host { break; }
                            retirement_enabled = false;
                        }
                    }
                }
            }
        });
        let disk = match &recovery_disk {
            Some(disk) => PoolUblkDisk::Recover(disk),
            None => PoolUblkDisk::Publish(PublishUblkDisk {
                slot: pending.expect("fresh allocation has a recorded token"),
                publish: &mut publish,
                unpublished_removed: &mut unpublished_removed,
            }),
        };
        let result = run_standalone_ublk_device(
            disk,
            &mut backend,
            Arc::clone(&shutdown),
            export_requests,
            signal_requested,
            close_waker.as_ref(),
            nr_hw_queues,
            queue_depth,
            drain_deadline_secs,
            &mut |device| {
                live_owner.standalone_disk_serving(device);
                let _ = serving.send(());
            },
        );
        drop(serving);
        // No retirement I/O can outlive the Pool's carrier custody.
        worker.join().expect("standalone raw retirement worker");
        result
    });
    let (carrier_result, removed_fresh_refusal) = match carrier_result {
        Ok(report) => (Ok(report), false),
        // Allocating a fresh slot while taking over a stale Pool claim is
        // still recovery. Do not release that claim on a refused attach.
        Err(NamedUblkError::StartupRefused(error)) => (
            Err(format!("ublk attach refused: {error}")),
            !recovery_requested,
        ),
        Err(NamedUblkError::Carrier(error)) => (
            Err(format!("ublk live device failed: {error}")),
            false,
        ),
    };
    drop(backend);
    let siblings_result = live_owner.drain_standalone();
    let endpoint_result = live_owner.retire_endpoint();
    let carrier_released = carrier_result.is_ok() || unpublished_removed || removed_fresh_refusal;
    let export_result = if carrier_released && siblings_result.is_ok() && endpoint_result.is_ok() {
        #[cfg(target_os = "linux")]
        let retired = runtime.retire_host_io()
            .map_err(|error| format!("Pool label export withheld: retire standalone host I/O: {error}"));
        #[cfg(not(target_os = "linux"))]
        let retired = Ok(());
        retired.and_then(|()| import_owner
            .export()
            .map_err(|error| format!("export Pool after block attach: {error}")))
    } else {
        Err("Pool label export withheld because carrier or endpoint retirement did not complete".to_string())
    };
    drop(runtime);
    let export_result = export_result.and_then(|()| {
        standalone_owner
            .clear()
            .map_err(|error| format!("remove released ublk disk record: {error}"))
    });
    let mut completion_errors = Vec::new();
    if let Err(error) = &carrier_result {
        completion_errors.push(error.clone());
    }
    if let Err(error) = siblings_result {
        completion_errors.push(error);
    }
    if let Err(error) = &export_result {
        completion_errors.push(error.clone());
    }
    if let Err(error) = endpoint_result {
        completion_errors.push(error);
    }
    let completion = if completion_errors.is_empty() {
        Ok(())
    } else {
        Err(completion_errors.join("; additionally "))
    };
    live_owner.complete_export(completion);
    live_owner.stop();
    if completion_errors.is_empty() {
        carrier_result
            .expect("successful completion retained ublk report")
            .print();
        Ok(())
    } else {
        Err(completion_errors.join("; additionally "))
    }
}

// Poll only disconnect events. The port's original offer owns its
// terminal packet and remains its only collector.
#[cfg(target_os = "linux")]
fn standalone_host_disconnected(host: &tidefs_local_object_store::host_io::HostIo) -> bool {
    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    let Some(fd) = host.liveness() else { return true; };
    let mut watch = [PollFd::new(&fd, PollFlags::empty())];
    let now = Timespec { tv_sec: 0, tv_nsec: 0 };
    if poll(&mut watch, Some(&now)).is_ok()
        && watch[0].revents().intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL)
    {
        host.disconnect();
    }
    host.lost()
}

fn hex_uuid(uuid: &[u8; 16]) -> String {
    uuid.iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join("")
}

fn combine_export_error(
    error: String,
    export: Result<(), tidefs_pool_import::ImportError>,
) -> String {
    match export {
        Ok(()) => error,
        Err(export_error) => format!("{error}; additionally failed to export Pool: {export_error}"),
    }
}

// ── Detach ────────────────────────────────────────────────────────────

fn handle_detach(device_id: u32) -> Result<(), String> {
    let _guard = super::authz::require_local_only("block detach");
    detach_at_control(device_id, Path::new("/dev/ublk-control"))
}

fn detach_at_control(device_id: u32, control_path: &Path) -> Result<(), String> {
    use tidefs_block_volume_adapter_ublk_control_runtime::control_slot_guard::remove_unowned;

    let control = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(control_path)
        .map_err(|e| format!("cannot access {}: {e}", control_path.display()))?;
    remove_unowned(control, device_id).map_err(|e| e.to_string())?;
    eprintln!("tidefsctl block detach: device {device_id} removed (dev_id={device_id})");

    Ok(())
}

// ── List ──────────────────────────────────────────────────────────────

fn handle_list() -> Result<(), String> {
    use std::io::{self, Write};

    let capacities = enumerate_device_capacities()
        .map_err(|error| format!("enumerate ublk devices: {error}"))?;
    let delivery = (|| {
        let mut stdout = io::stdout().lock();
        if capacities.is_empty() {
            writeln!(stdout, "No ublk block devices found.")?;
        }
        for capacity in capacities {
            let path = ublk_block_device_path(capacity.dev_id);
            let bytes = capacity.total_bytes();
            if let Ok(bytes) = u64::try_from(bytes) {
                writeln!(stdout, "{}  size={}", path.display(), crate::output::bytes(bytes))?;
            } else if crate::output::units() == tidefs_vfs_engine::ByteUnits::Raw {
                writeln!(stdout, "{}  size={bytes}", path.display())?;
            } else {
                // The common formatter takes u64. Retain the exact size rather than truncating it.
                writeln!(stdout, "{}  size={bytes} B", path.display())?;
            }
        }
        stdout.flush()
    })();
    delivery.map_err(|error| format!("write ublk inventory to stdout: {error}"))
}

#[cfg(test)]
mod block_path_tests {
    use super::*;

    #[test]
    fn block_attach_requires_named_volume_target() {
        let result = handle_attach("mypool", &[], 4, 64, 30);
        assert!(result.unwrap_err().contains("<pool>/<name>"));
    }

    #[test]
    fn block_detach_rejects_missing_control_device() {
        // A host can have a real device 0. Never submit DEL_DEV to test a missing node.
        let dir = tempfile::tempdir().unwrap();
        let absent = dir.path().join("ublk-control");
        let err = detach_at_control(0, &absent).unwrap_err();
        assert!(
            err.starts_with(&format!("cannot access {}:", absent.display())),
            "{err}"
        );
    }
}
