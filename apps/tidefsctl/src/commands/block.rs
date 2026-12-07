// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! `tidefsctl block` subcommands: attach, detach, and list ublk block
//! devices backed by a TideFS pool.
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
#[path = "block_reclaim.rs"]
mod reclaim;
mod recovery;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use clap::Subcommand;
use tidefs_vfs_engine::LivePoolAdminArg;

#[cfg(feature = "cluster")]
use super::cluster_lease::{
    load_cluster_node_credential, load_cluster_public_identity, TransportPoolLeaseSession,
};
#[cfg(feature = "cluster")]
use tidefs_cluster::{ClusterLeaseGrant, ClusterLeaseSession};

#[cfg(feature = "cluster")]
#[derive(Debug)]
struct PendingClusterLease {
    grant: ClusterLeaseGrant,
    session: Box<dyn ClusterLeaseSession>,
}

#[cfg(feature = "cluster")]
impl PendingClusterLease {
    fn release(&mut self) -> Result<(), String> {
        self.session.release(&self.grant.token)
    }

    fn into_parts(self) -> (ClusterLeaseGrant, Box<dyn ClusterLeaseSession>) {
        (self.grant, self.session)
    }
}

/// Canonical attachment mode and recovered-root preconditions.
#[derive(clap::Args, Debug)]
#[cfg_attr(feature = "cluster", group(conflicts_with = "cluster"))]
pub struct CanonicalAttachOptions {
    /// Expose a read-only canonical device without repairing roots or taking writer ownership.
    #[arg(long, requires = "canonical_member")]
    read_only: bool,
    /// Serve reclaim controls at a fresh socket in an operator-owned private directory.
    #[cfg(target_os = "linux")]
    #[arg(long, requires = "canonical_member", conflicts_with = "read_only")]
    job_socket: Option<PathBuf>,
    /// Exclusive local pack directory for this pinned external-pack or pack-bank volume.
    #[arg(long,requires_all=["canonical_member","expected_root_digest"],conflicts_with_all=["read_only","pack_copy_dir"])]
    authoritative_pack_dir: Option<PathBuf>,
    /// Store auxiliary verified volume frames in this existing, privately owned local directory.
    #[arg(long, requires_all = ["canonical_member", "pack_bytes"], conflicts_with = "read_only")]
    pack_copy_dir: Option<PathBuf>,
    /// Maximum bytes per new pack including its 4 KiB header (8 KiB..16 MiB).
    #[arg(long, requires = "pack_copy_dir")]
    pack_bytes: Option<u64>,
    /// Refresh the copy after writes and retire superseded packs while this device is attached.
    #[arg(long, requires = "pack_copy_dir")]
    pack_follow: bool,
    /// Mirror sealed packs to a path-style S3 bucket/prefix without changing the commit path.
    #[arg(long, requires_all = ["pack_copy_dir", "s3_region", "s3_netrc"])]
    s3_mirror: Option<String>,
    /// Try a signed, verified S3 frame before local member fallback on a lost pack.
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

        /// Drain deadline in seconds for graceful shutdown
        #[arg(long, default_value_t = 30)]
        drain_deadline_secs: u64,

        /// Acquire a renewable Pool-owner lease; this does not request a reader delegation.
        #[cfg(feature = "cluster")]
        #[arg(long, requires = "devices", conflicts_with = "canonical_member")]
        cluster: bool,

        /// Transport address of the Pool lease authority.
        #[cfg(feature = "cluster")]
        #[arg(long, requires = "cluster", required_if_eq("cluster", "true"))]
        cluster_authority_addr: Option<String>,

        /// Host-local private credential for this block owner node.
        #[cfg(feature = "cluster")]
        #[arg(
            long,
            value_name = "PATH",
            requires = "cluster",
            required_if_eq("cluster", "true")
        )]
        cluster_node_credential: Option<PathBuf>,

        /// Exact public identity trusted as Pool lease authority.
        #[cfg(feature = "cluster")]
        #[arg(
            long,
            value_name = "PATH",
            requires = "cluster",
            required_if_eq("cluster", "true")
        )]
        cluster_trusted_authority_identity: Option<PathBuf>,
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
    /// Detach a ublk block device by its numeric device ID
    Detach {
        /// Numeric ublk device ID (e.g. 0 for /dev/ublkb0)
        device_id: u32,
    },

    /// Query or control reclaim on one attached canonical writer, without opening the member.
    #[cfg(target_os = "linux")]
    Reclaim(reclaim::Args),
    /// Capture the current volume through its serving writer; never reopen the member.
    #[cfg(target_os = "linux")]
    Snapshot(reclaim::capture::Args),
    /// Inspect or queue a verified replica move on a native pack-backed disk.
    #[cfg(target_os = "linux")]
    PackMove(pack_move::Args),
    /// List attached ublk block devices
    List,
}

/// Route a [`BlockCommand`] to the appropriate handler.
pub fn handle_block(cmd: BlockCommand) {
    match cmd {
        BlockCommand::Attach {
            target,
            canonical_member,
            canonical,
            devices,
            nr_hw_queues,
            queue_depth,
            drain_deadline_secs,
            #[cfg(feature = "cluster")]
            cluster,
            #[cfg(feature = "cluster")]
            cluster_authority_addr,
            #[cfg(feature = "cluster")]
            cluster_node_credential,
            #[cfg(feature = "cluster")]
            cluster_trusted_authority_identity,
        } => {
            if let Some(member) = canonical_member {
                let result = (|| -> Result<(), String> {
                    let _guard = super::authz::require_local_only("block attach");
                    #[cfg(feature = "cluster")]
                    if cluster
                        || cluster_authority_addr.is_some()
                        || cluster_node_credential.is_some()
                        || cluster_trusted_authority_identity.is_some()
                    {
                        return Err("canonical block attach refuses cluster options".into());
                    }
                    attach_canonical(
                        &target,
                        &member,
                        &devices,
                        nr_hw_queues,
                        queue_depth,
                        drain_deadline_secs,
                        canonical,
                    )
                })();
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
                #[cfg(feature = "cluster")]
                cluster,
                #[cfg(feature = "cluster")]
                cluster_authority_addr.as_deref(),
                #[cfg(feature = "cluster")]
                cluster_node_credential.as_deref(),
                #[cfg(feature = "cluster")]
                cluster_trusted_authority_identity.as_deref(),
            ) {
                eprintln!("tidefsctl block attach: {err}");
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
        BlockCommand::PackMove(args) => {
            let _guard = super::authz::require_local_only("block pack-move");
            if let Err(e) = args.run() {
                eprintln!("tidefsctl block pack-move: {e}");
                process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        BlockCommand::Reclaim(args) => {
            let _guard = super::authz::require_local_only("block reclaim");
            if let Err(e) = reclaim::client(args) {
                eprintln!("tidefsctl block reclaim: {e}");
                process::exit(1)
            }
        }
        #[cfg(target_os = "linux")]
        BlockCommand::Snapshot(args) => {
            let _guard = super::authz::require_local_only("block snapshot");
            if let Err(e) = reclaim::capture::client(args) {
                eprintln!("tidefsctl block snapshot: {e}");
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
            handle_list();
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
    if nr_hw_queues != 1
        || !(1..=64).contains(&queue_depth)
        || !(1..=300).contains(&drain_deadline_secs)
    {
        return Err(
            "canonical attach requires one queue, depth 1..64, and a drain deadline of 1..300 seconds"
                .into(),
        );
    }
    let (p, v) = target.split_once('/').ok_or("expected POOL_ID/VOLUME_ID")?;
    use super::pool::canonical_id as id;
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
        .zip(canonical.pack_bytes)
        .map(|(path, n)| {
            let target = tidefs_local_member::PackTarget::from_bytes(n)?;
            Ok::<_, tidefs_local_member::Error>((
                Arc::new(tidefs_local_member::PackDirectory::open(path)?),
                target,
            ))
        })
        .transpose()
        .map_err(|e| e.to_string())?;
    let open = |path: &std::path::Path, pool, member, volume, root| {
        if canonical.read_only {
            CanonicalVolumeBackend::open_read_only(path, pool, member, volume, root)
        } else {
            CanonicalVolumeBackend::open_with_pack(
                path,
                pool,
                member,
                volume,
                root,
                canonical.authoritative_pack_dir.as_deref(),
            )
        }
    };
    let (pool_id, member_id, volume_id) = (id(p)?, id(member)?, id(v)?);
    daemon::ublk_control_open::check_fixed_export_host().map_err(|e| e.to_string())?;
    // Reserve the pressure worker under admission; it and any later pack worker
    // must inherit the sigwait mask so process-wide TERM drains the device.
    let shutdown = Arc::new(AtomicBool::new(false));
    let signals = daemon::signal_shutdown::install_signal_shutdown_thread(
        "canonical block attach",
        Arc::clone(&shutdown),
    )?;
    #[cfg(target_os = "linux")]
    let mut jobs = match canonical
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
    if let Some(j) = jobs.as_mut() {
        if let Err(e) = backend
            .job_control()
            .map_err(|e| e.to_string())
            .and_then(|c| j.activate(c).map_err(|e| e.to_string()))
        {
            signals.finish();
            return Err(e);
        }
    }
    let worker = match pack
        .map(|(dir, target)| backend.start_pack_service(dir, target, canonical.pack_follow, mirror))
        .transpose()
    {
        Ok(worker) => worker,
        Err(e) => {
            signals.finish();
            return Err(e.to_string());
        }
    };
    let res = daemon::ublk_control_open::run_ublk_live_device(
        None,
        &mut backend,
        shutdown,
        false,
        1,
        queue_depth,
        drain_deadline_secs,
    );
    #[cfg(target_os = "linux")]
    drop(jobs);
    signals.finish();
    if let Some(worker) = worker {
        let stats = worker.finish().map_err(|e| e.to_string()).and_then(|report| {
            let (s3_hits,s3_fallbacks)=backend.remote_read_counts().map_err(|e|e.to_string())?;
            backend.pack_read_counts().map(|(reads, fallbacks)| {
                eprintln!("auxiliary pack reads={reads} fallbacks={fallbacks} retired={} s3_frame_reads={s3_hits} s3_read_fallbacks={s3_fallbacks} remote_verified_bytes={} remote_failures={} remote_retries={} remote_last_error={:?} error={:?}", report.retired_packs, report.remote_verified_bytes, report.remote_failures, report.remote_retries, report.remote_last_error, report.error);
            }).map_err(|e|e.to_string())
        });
        if let Err(e) = stats {
            eprintln!("auxiliary pack statistics unavailable: {e}");
        }
    }
    res.map(|_| ()).map_err(|e| e.to_string())
}

fn handle_attach(
    raw_target: &str,
    devices: &[PathBuf],
    nr_hw_queues: u16,
    queue_depth: u16,
    drain_deadline_secs: u64,
    #[cfg(feature = "cluster")] cluster: bool,
    #[cfg(feature = "cluster")] cluster_authority_addr: Option<&str>,
    #[cfg(feature = "cluster")] cluster_node_credential: Option<&Path>,
    #[cfg(feature = "cluster")] cluster_trusted_authority_identity: Option<&Path>,
) -> Result<(), String> {
    let _guard = super::authz::require_local_only("block attach");
    let target = crate::parser::parse_dataset_target(raw_target)?;

    #[cfg(feature = "cluster")]
    {
        if cluster && devices.is_empty() {
            return Err("--cluster requires explicit --devices Pool media".to_string());
        }
        if cluster && cluster_authority_addr.is_none() {
            return Err("--cluster requires --cluster-authority-addr".to_string());
        }
        if cluster && cluster_node_credential.is_none() {
            return Err("--cluster requires --cluster-node-credential".to_string());
        }
        if cluster && cluster_trusted_authority_identity.is_none() {
            return Err("--cluster requires --cluster-trusted-authority-identity".to_string());
        }
        if !cluster
            && (cluster_authority_addr.is_some()
                || cluster_node_credential.is_some()
                || cluster_trusted_authority_identity.is_some())
        {
            return Err("cluster trust inputs require --cluster".to_string());
        }
    }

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
        super::live_owner::route_with_args("block", "attach", &target.pool, live_args);
    }

    let entries = tidefs_pool_scan::scan_labels(devices)
        .map_err(|err| format!("scan Pool devices: {err}"))?;
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None)
        .map_err(|err| format!("assemble Pool devices: {err}"))?;
    if config.pool_name != target.pool {
        return Err(format!(
            "devices belong to pool '{}', not requested pool '{}'",
            config.pool_name, target.pool
        ));
    }
    #[cfg(feature = "cluster")]
    let standalone_attach = !cluster;
    #[cfg(not(feature = "cluster"))]
    let standalone_attach = true;
    let lock_dir = PathBuf::from("/run/tidefs/import");
    let runtime_dir = PathBuf::from("/run/tidefs/pools").join(hex_uuid(&config.pool_uuid));
    let standalone_owner = standalone_attach
        .then(|| {
            recovery::StandaloneBlockOwner::acquire(&runtime_dir, config.pool_uuid, &target.dataset)
        })
        .transpose()
        .map_err(|error| {
            format!(
                "reserve standalone block owner for {}/{}: {error}",
                target.pool, target.dataset
            )
        })?;
    let recovery_disk = if let Some(owner) = &standalone_owner {
        // Refresh label state after acquiring the standalone attach exclusion.
        let entries = tidefs_pool_scan::scan_labels(devices)
            .map_err(|error| format!("rescan Pool devices: {error}"))?;
        let current = tidefs_pool_scan::PoolAssembler::assemble(&entries, None)
            .map_err(|error| format!("assemble current Pool devices: {error}"))?;
        if current.pool_uuid != config.pool_uuid || current.pool_name != config.pool_name {
            return Err("Pool identity changed during block attach".to_string());
        }
        let active_label = current.state == tidefs_types_pool_label_core::PoolState::Active;
        let stale = active_label
            && tidefs_pool_import::stale_import_lock_pid(&lock_dir, &config.pool_uuid)
                .map_err(|error| format!("inspect Pool import lock for ublk recovery: {error}"))?
                .is_some();
        if stale {
            Some(owner.read().map_err(|error| {
                format!(
                    "refuse ublk recovery for {}/{}: recorded disk incarnation: {error}",
                    target.pool, target.dataset
                )
            })?)
        } else {
            super::live_owner::route_or_refuse_active_for_uuid_with_args(
                "block",
                "attach",
                &target.pool,
                config.pool_uuid,
                active_label,
                live_args,
            );
            owner
                .clear()
                .map_err(|error| format!("clear retired ublk disk record: {error}"))?;
            None
        }
    } else {
        None
    };

    use tidefs_block_volume_adapter_daemon::storage_backend::{
        PoolVolumeBackend, SharedPoolRuntime,
    };
    use tidefs_block_volume_adapter_daemon::ublk_control_open::{
        run_pool_ublk_live_device, run_ublk_live_device, PoolUblkDisk, PublishUblkDisk,
    };
    use tidefs_pool_runtime::PoolRuntime;
    use tidefs_posix_filesystem_adapter_daemon::live_owner::{start_block_owner, LiveOwnerConfig};

    #[cfg(feature = "cluster")]
    let mut pending_cluster_lease = if cluster {
        Some(acquire_clustered_block_lease(
            devices,
            config.pool_uuid,
            cluster_authority_addr
                .ok_or_else(|| "--cluster requires --cluster-authority-addr".to_string())?,
            cluster_node_credential
                .ok_or_else(|| "--cluster requires --cluster-node-credential".to_string())?,
            cluster_trusted_authority_identity.ok_or_else(|| {
                "--cluster requires --cluster-trusted-authority-identity".to_string()
            })?,
        )?)
    } else {
        None
    };

    let recovery_requested = recovery_disk.is_some();
    let import_owner = match tidefs_pool_import::pool_import_owned(devices, &lock_dir, false, None)
    {
        Ok(owner) => owner,
        Err(error) => {
            let error = format!("import Pool: {error}");
            #[cfg(feature = "cluster")]
            let error = match pending_cluster_lease.as_mut() {
                Some(lease) => append_lease_release_error(error, lease.release()),
                None => error,
            };
            return Err(error);
        }
    };
    let metadata_dir = super::offline_pool::metadata_dir("block", "attach", &config.pool_uuid);
    let runtime = match PoolRuntime::open_block_devices(
        &metadata_dir,
        devices,
        &target.pool,
        tidefs_local_object_store::PoolRedundancyPolicy::from_label_policy(
            config.redundancy_policy,
        ),
        &tidefs_local_object_store::StoreOptions::default(),
    ) {
        Ok(runtime) => runtime,
        Err(error) => {
            let error = format!("open canonical Pool runtime: {error}");
            #[cfg(feature = "cluster")]
            let error = match pending_cluster_lease.as_mut() {
                Some(lease) => append_lease_release_error(error, lease.release()),
                None => error,
            };
            return Err(finish_import_setup_error(
                error,
                import_owner,
                recovery_requested,
            ));
        }
    };
    let runtime = SharedPoolRuntime::new(std::sync::Mutex::new(runtime));
    #[cfg(feature = "cluster")]
    let backend_result = match pending_cluster_lease.take() {
        Some(lease) => {
            let (grant, session) = lease.into_parts();
            PoolVolumeBackend::open_renewable_clustered_shared(
                Arc::clone(&runtime),
                &target.dataset,
                false,
                grant,
                session,
            )
        }
        None => PoolVolumeBackend::open_shared(Arc::clone(&runtime), &target.dataset, false),
    };
    #[cfg(not(feature = "cluster"))]
    let backend_result =
        PoolVolumeBackend::open_shared(Arc::clone(&runtime), &target.dataset, false);
    let mut backend = match backend_result {
        Ok(backend) => backend,
        Err(error) => {
            drop(runtime);
            return Err(finish_import_setup_error(
                format!("open Pool volume '{}': {error}", target.dataset),
                import_owner,
                recovery_requested,
            ));
        }
    };

    if let Some(disk) = &recovery_disk {
        eprintln!(
            "tidefsctl block attach: recovering exact ublk device {}",
            disk.dev_id
        );
    } else {
        eprintln!("tidefsctl block attach: launching ublk live device (queues={nr_hw_queues} depth={queue_depth})");
    }

    let shutdown = Arc::new(AtomicBool::new(false));
    let signal_thread =
        match tidefs_block_volume_adapter_daemon::signal_shutdown::install_signal_shutdown_thread(
            "tidefsctl block attach",
            Arc::clone(&shutdown),
        ) {
            Ok(signal_thread) => signal_thread,
            Err(error) => {
                #[cfg(feature = "cluster")]
                let lease_release = if cluster {
                    backend
                        .release_clustered_authority()
                        .map_err(|error| error.to_string())
                } else {
                    Ok(())
                };
                #[cfg(not(feature = "cluster"))]
                let lease_release: Result<(), String> = Ok(());
                drop(backend);
                drop(runtime);
                return Err(finish_import_setup_error(
                    append_lease_release_error(error, lease_release),
                    import_owner,
                    recovery_requested,
                ));
            }
        };
    let owner_config = LiveOwnerConfig {
        pool_name: target.pool.clone(),
        pool_uuid: config.pool_uuid,
        backing_dir: metadata_dir,
        mountpoint: PathBuf::from(format!("ublk:{}", target.dataset)),
        runtime_dir,
        read_only: false,
        rebuild_only: false,
    };
    let live_owner = match start_block_owner(
        owner_config,
        Arc::clone(&runtime),
        target.dataset.clone(),
        Arc::clone(&shutdown),
    ) {
        Ok(owner) => owner,
        Err(error) => {
            signal_thread.finish();
            #[cfg(feature = "cluster")]
            let lease_release = if cluster {
                backend
                    .release_clustered_authority()
                    .map_err(|error| error.to_string())
            } else {
                Ok(())
            };
            #[cfg(not(feature = "cluster"))]
            let lease_release: Result<(), String> = Ok(());
            drop(backend);
            drop(runtime);
            return Err(finish_import_setup_error(
                append_lease_release_error(
                    format!("start ublk live owner: {error}"),
                    lease_release,
                ),
                import_owner,
                recovery_requested,
            ));
        }
    };
    let mut unpublished_removed = false;
    let carrier_result = match &standalone_owner {
        Some(owner) => {
            let mut publish = |disk| owner.publish(disk);
            let disk = match &recovery_disk {
                Some(disk) => PoolUblkDisk::Recover(disk),
                None => PoolUblkDisk::Publish(PublishUblkDisk {
                    publish: &mut publish,
                    unpublished_removed: &mut unpublished_removed,
                }),
            };
            run_pool_ublk_live_device(
                Some(disk),
                &mut backend,
                Arc::clone(&shutdown),
                false,
                nr_hw_queues,
                queue_depth,
                drain_deadline_secs,
            )
        }
        None => run_ublk_live_device(
            None,
            &mut backend,
            Arc::clone(&shutdown),
            false,
            nr_hw_queues,
            queue_depth,
            drain_deadline_secs,
        ),
    };
    signal_thread.finish();
    let carrier_result =
        carrier_result.map_err(|error| format!("ublk live device failed: {error}"));
    live_owner.standalone_block_carrier_stopped(
        carrier_result
            .as_ref()
            .map(|_| ())
            .map_err(|error| error.clone()),
    );
    #[cfg(feature = "cluster")]
    let lease_release_result = if cluster {
        backend
            .release_clustered_authority()
            .map_err(|error| error.to_string())
    } else {
        Ok(())
    };
    #[cfg(not(feature = "cluster"))]
    let lease_release_result: Result<(), String> = Ok(());
    drop(backend);
    drop(runtime);
    let export_result = if carrier_result.is_ok() || unpublished_removed {
        import_owner
            .export()
            .map_err(|error| format!("export Pool after block attach: {error}"))
    } else {
        Err("Pool label export withheld because the ublk block-volume carrier did not close cleanly".to_string())
    };
    let export_result = export_result.and_then(|()| {
        if let Some(owner) = &standalone_owner {
            owner
                .clear()
                .map_err(|error| format!("remove released ublk disk record: {error}"))?;
        }
        Ok(())
    });
    let mut completion_errors = Vec::new();
    if let Err(error) = &carrier_result {
        completion_errors.push(error.clone());
    }
    if let Err(error) = &lease_release_result {
        completion_errors.push(error.clone());
    }
    if let Err(error) = &export_result {
        completion_errors.push(error.clone());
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

#[cfg(feature = "cluster")]
fn acquire_clustered_block_lease(
    devices: &[PathBuf],
    pool_guid: [u8; 16],
    authority_addr: &str,
    node_credential: &Path,
    trusted_authority_identity: &Path,
) -> Result<PendingClusterLease, String> {
    let local_credential = load_cluster_node_credential(node_credential)?;
    let trusted_authority_identity = load_cluster_public_identity(trusted_authority_identity)?;
    let authority_addr = authority_addr
        .parse()
        .map_err(|error| format!("invalid --cluster-authority-addr: {error}"))?;
    let mut session = TransportPoolLeaseSession::connect(
        authority_addr,
        pool_guid,
        &local_credential,
        &trusted_authority_identity,
    )?;
    let grant = session
        .acquire()
        .map_err(|error| format!("Pool lease acquire failed: {error}"))?;
    if grant.token.node_id != local_credential.node_id() || grant.token.pool_guid != pool_guid {
        let release_error = ClusterLeaseSession::release(&mut session, &grant.token).err();
        return Err(format!(
            "authority returned a Pool lease for the wrong owner or Pool{}",
            release_error
                .map(|error| format!("; release also failed: {error}"))
                .unwrap_or_default()
        ));
    }
    if let Err(error) =
        tidefs_local_object_store::pool_importer::PoolImporter::import_pool_clustered(
            devices,
            Some(pool_guid),
            Some(grant.token.clone()),
            Some(grant.valid_until),
        )
    {
        let release_error = ClusterLeaseSession::release(&mut session, &grant.token).err();
        return Err(format!(
            "clustered Pool import validation failed: {error}{}",
            release_error
                .map(|error| format!("; release also failed: {error}"))
                .unwrap_or_default()
        ));
    }
    Ok(PendingClusterLease {
        grant,
        session: Box::new(session),
    })
}

fn append_lease_release_error(error: String, release: Result<(), String>) -> String {
    match release {
        Ok(()) => error,
        Err(release_error) => {
            format!("{error}; additionally failed to release clustered Pool lease: {release_error}")
        }
    }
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

fn finish_import_setup_error(
    error: String,
    import_owner: tidefs_pool_import::PoolImportOwner,
    recovery_requested: bool,
) -> String {
    if recovery_requested {
        drop(import_owner);
        format!("{error}; Pool label export withheld because ublk recovery setup did not complete")
    } else {
        combine_export_error(error, import_owner.export())
    }
}

// ── Detach ────────────────────────────────────────────────────────────

fn handle_detach(device_id: u32) -> Result<(), String> {
    let _guard = super::authz::require_local_only("block detach");
    detach_at_control(device_id, Path::new("/dev/ublk-control"))
}

fn detach_at_control(device_id: u32, control_path: &Path) -> Result<(), String> {
    use std::fs::OpenOptions;
    use std::os::fd::AsFd;
    use std::os::unix::fs::FileTypeExt;

    let meta = std::fs::metadata(control_path)
        .map_err(|e| format!("cannot access {}: {e}", control_path.display()))?;
    if !meta.file_type().is_char_device() {
        return Err(format!(
            "{} is not a character device",
            control_path.display()
        ));
    }

    let control_fd = OpenOptions::new()
        .read(true)
        .write(true)
        .open(control_path)
        .map_err(|e| format!("cannot open {}: {e}", control_path.display()))?;

    use tidefs_block_volume_adapter_ublk_control_runtime::{issue_del_dev, UblkControlDelDevInput};

    let input = UblkControlDelDevInput { dev_id: device_id };
    let fd = control_fd.as_fd();

    let outcome =
        issue_del_dev(fd, input).map_err(|e| format!("UBLK_CMD_DEL_DEV failed: {e:?}"))?;

    eprintln!(
        "tidefsctl block detach: device {} removed (dev_id={})",
        device_id, outcome.dev_id
    );

    Ok(())
}

// ── List ──────────────────────────────────────────────────────────────

fn handle_list() {
    let mut found = false;

    if let Ok(entries) = std::fs::read_dir("/dev") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with("ublkb") {
                let path = entry.path();
                let size_info = read_block_device_size(&path)
                    .map(|s| format!("  size={s}"))
                    .unwrap_or_default();
                println!("{}{}", path.display(), size_info);
                found = true;
            }
        }
    }

    if !found {
        println!("No TideFS ublk block devices found.");
    }
}

/// Read the size of a block device via its sysfs `size` attribute.
fn read_block_device_size(dev_path: &Path) -> Result<u64, ()> {
    let dev_name = dev_path.file_name().ok_or(())?.to_string_lossy();
    let size_path = std::path::PathBuf::from("/sys/class/block")
        .join(dev_name.as_ref())
        .join("size");
    let content = std::fs::read_to_string(&size_path).map_err(|_| ())?;
    let sectors: u64 = content.trim().parse().map_err(|_| ())?;
    Ok(sectors * 512)
}

#[cfg(test)]
mod block_path_tests {
    use super::*;

    #[test]
    fn block_attach_requires_named_volume_target() {
        let result = handle_attach(
            "mypool",
            &[],
            4,
            64,
            30,
            #[cfg(feature = "cluster")]
            false,
            #[cfg(feature = "cluster")]
            None,
            #[cfg(feature = "cluster")]
            None,
            #[cfg(feature = "cluster")]
            None,
        );
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("<pool>/<name>"));
    }

    #[cfg(feature = "cluster")]
    #[test]
    fn cluster_block_attach_refuses_trust_inputs_without_cluster_mode() {
        let result = handle_attach(
            "mypool/vol",
            &[],
            1,
            64,
            30,
            false,
            Some("127.0.0.1:7411"),
            Some(Path::new("/unused/owner.credential")),
            Some(Path::new("/unused/authority.identity")),
        );
        assert!(result.unwrap_err().contains("require --cluster"));
    }

    #[cfg(feature = "cluster")]
    #[test]
    fn cluster_block_attach_refuses_missing_trust_before_pool_work() {
        let result = handle_attach(
            "mypool/vol",
            &[PathBuf::from("/unused/pool-device")],
            1,
            64,
            30,
            true,
            None,
            None,
            None,
        );
        assert!(result.unwrap_err().contains("--cluster-authority-addr"));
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

    #[test]
    fn block_list_does_not_panic() {
        handle_list();
    }

    #[test]
    fn read_block_device_size_nonexistent() {
        let result = read_block_device_size(Path::new("/dev/nonexistent-ublkb99999"));
        assert!(result.is_err());
    }
}
