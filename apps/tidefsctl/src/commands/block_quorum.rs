// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! The holder never imports Pool media. Its sole consumer endpoint owns a
//! verified direct ublk descriptor, and a clean device close alone is not a return.
use super::super::quorum_holder::{
    acquire, acquire_managed_reader, paired_gids, return_grant, routing_error, wait_for_handoff,
};
use crate::commands::cluster::quorum::{block_deployment::HolderArgs, read_der};
use serde::Deserialize;
use std::{
    io,
    path::PathBuf,
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    time::Duration,
};
use tidefs_block_volume_adapter_daemon::{
    delegated_device::{ManagedEndpoint, ManagedStop},
    signal_shutdown::install_signal_shutdown_thread,
};
use tidefs_delegation_rpc::{Access, GrantOffer, Holder};
use tidefs_pool_log::write_rpc::Client;

fn attachment_acquisition_error(error: io::Error) -> io::Error {
    // The existing route pass exhausted transport routes, but an earlier
    // request might have committed. Report no local attachment, not no grant.
    if routing_error(&error) {
        return io::Error::new(
            error.kind(),
            "grant unconfirmed; no device attached; check voter reachability and majority health",
        );
    }
    error
}

pub(super) fn attach(writer: HolderArgs, handoff: Option<u64>) -> Result<(), String> {
    launch_writer(
        writer,
        handoff,
        "cluster block attach",
        |socket| {
            // A known host refusal must not activate a holder, order a grant,
            // or queue a recall. The serving loop still checks its own fd.
            tidefs_block_volume_adapter_daemon::ublk_control_open::check_attached_export_host()
                .map_err(io::Error::other)?;
            ManagedEndpoint::bind(socket)
        },
        |endpoint, client, holder, offer, id, shutdown| {
            endpoint.run_writer(client, holder, offer, id, shutdown)
        },
    )
}

#[cfg(target_endian = "little")]
pub(super) fn attach_guest(writer: HolderArgs) -> Result<(), String> {
    launch_writer(
        writer,
        None,
        "cluster guest block",
        |socket| tidefs_guest_block::ReservedBlockSocket::bind(&socket),
        |endpoint, client, holder, offer, id, shutdown| {
            super::clustered_guest::run(endpoint, client, holder, offer, id, shutdown)
                .map_err(ManagedStop::Unconfirmed)
        },
    )
}

fn launch_writer<S>(
    writer: HolderArgs,
    handoff: Option<u64>,
    log_prefix: &'static str,
    prepare: impl FnOnce(PathBuf) -> io::Result<S>,
    serve: impl FnOnce(S, &Client, &Holder, GrantOffer, u64, Arc<AtomicBool>) -> Result<(), ManagedStop>,
) -> Result<(), String> {
    let result = (|| {
        let (owner, socket) = writer.prepare_writer()?;
        let endpoint = prepare(socket)?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let signal = install_signal_shutdown_thread(log_prefix, shutdown.clone())
            .map_err(io::Error::other)?;
        let result = (|| {
            rt.block_on(owner.discover());
            let (client, holder) = owner.start()?;
            let (id, offer) = match handoff {
                None => rt
                    .block_on(acquire(&client, &holder, Access::Write, 1))
                    .map_err(attachment_acquisition_error)?,
                Some(seconds) => rt.block_on(wait_for_handoff(
                    &client,
                    &holder,
                    &shutdown,
                    Duration::from_secs(seconds),
                    log_prefix,
                    "no device attached",
                ))?,
            };
            let admission = match serve(endpoint, &client, &holder, offer, id, shutdown) {
                Ok(()) => Ok(()),
                Err(ManagedStop::Unused(error)) => {
                    eprintln!("{log_prefix}: refused before ublk allocation: {error}");
                    Err(error)
                }
                Err(ManagedStop::Unconfirmed(error)) => return Err(error),
            };
            let committed = rt.block_on(return_grant(&client, &holder, offer, id))?;
            eprintln!("{log_prefix}: writer grant returned at committed index {committed}");
            admission
        })();
        signal.finish();
        result
    })();
    result.map_err(|e: io::Error| e.to_string())
}

#[derive(clap::Args, Debug)]
pub struct ReaderArgs {
    #[command(flatten)]
    holder: HolderArgs,
    /// Private RDMA endpoint and GIDs for an enrolled frame source
    #[arg(long)]
    rdma_route: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReaderRoute {
    source: String,
    source_address: std::net::SocketAddr,
    source_name: String,
    source_gid: std::net::Ipv6Addr,
    local_gid: std::net::Ipv6Addr,
    cache_frames: Option<usize>,
    #[cfg(target_os = "linux")]
    experimental_frame_disk: Option<ReaderDiskQuota>,
}

#[cfg(target_os = "linux")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReaderDiskQuota {
    directory: PathBuf,
    project: std::num::NonZeroU32,
    group: std::num::NonZeroU32,
    project_max_kib: std::num::NonZeroU64,
    group_max_kib: std::num::NonZeroU64,
}

pub(super) fn attach_reader(args: ReaderArgs) -> io::Result<()> {
    use super::super::quorum_holder::check_address;
    use tidefs_block_volume_adapter_daemon::delegated_device::{PeerSource, ReaderDevice};
    use tidefs_cache_core::PeerReadReservation;
    use tidefs_delegation_rpc::{VolumeCache, authority::CacheTiers};
    let config: ReaderRoute = serde_json::from_slice(&read_der(&args.rdma_route, true)?)?;
    let cache = VolumeCache::with_resident_limit(PeerReadReservation::RESIDENT_BYTES);
    if let Some(limit) = config.cache_frames {
        cache.set_frame_limit(limit).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("cache_frames: {error:?}"),
            )
        })?;
    }
    check_address(config.source_address)?;
    rustls::pki_types::ServerName::try_from(config.source_name.as_str())
        .map_err(io::Error::other)?;
    let (owner, socket, source) = args.holder.prepare_reader(&config.source)?;
    let gids = paired_gids(config.local_gid, config.source_gid)?;
    let identity = owner.rdma_identity()?;
    // Reject a known-incompatible host before binding a socket or ordering a
    // reader grant. The serving loop still checks its actual control fd.
    tidefs_block_volume_adapter_daemon::ublk_control_open::check_attached_export_host()
        .map_err(io::Error::other)?;
    let endpoint = ManagedEndpoint::bind(socket)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let stop = Arc::new(AtomicBool::new(false));
    let signal = install_signal_shutdown_thread("cluster block attach-reader", stop.clone())
        .map_err(io::Error::other)?;
    let result = (|| {
        rt.block_on(owner.discover());
        let scope = owner.scope;
        let (client, holder) = owner.start()?;
        let budget = client.peer_cache_slots();
        let mut reservation = if budget.is_some_and(|n| n != 0) && config.cache_frames != Some(0) {
            let local = PeerReadReservation::on_host(scope.pool, scope.dataset);
            eprintln!("cluster block attach-reader: cache host preflight {}", local.status());
            local.is_reserved().then_some(local)
        } else { None };
        #[cfg(target_os = "linux")]
        let disk = config.experimental_frame_disk.as_ref()
            .filter(|_| client.peer_disk_slots().is_some_and(|n| n != 0))
            .and_then(|disk| {
                use tidefs_local_member::{PackQuotaCeilings, PackQuotaIdentity};
                use tidefs_pool_log::write_rpc::FrameDiskReservation;
                let ids = PackQuotaIdentity { project: disk.project, group: disk.group };
                let max = PackQuotaCeilings { project: disk.project_max_kib, group: disk.group_max_kib };
                match FrameDiskReservation::reserve(&disk.directory, scope, ids, max) {
                    Ok(reserved) => Some(reserved),
                    Err(e) => {
                        eprintln!("cluster frame disk: bypassed: {e}");
                        None
                    }
                }
            });
        #[cfg(target_os = "linux")]
        let wants_disk = disk.is_some();
        #[cfg(not(target_os = "linux"))]
        let wants_disk = false;
        let requested = CacheTiers::new(reservation.is_some(), wants_disk);
        let (first, offer, charged) = rt.block_on(acquire_managed_reader(&client, &holder, &stop, requested))?;
        if budget.is_some() {
            eprintln!("cluster block attach-reader: cache cluster admission {}", if charged.ram() { "allowed" } else { "bypassed" });
        }
        if !charged.ram() { reservation = None; }
        #[cfg(target_os = "linux")]
        let disk = if charged.disk() { disk } else {
            if config.experimental_frame_disk.is_some() && (wants_disk || client.peer_disk_slots() == Some(0)) {
                eprintln!("cluster frame disk: cluster admission bypassed");
            }
            drop(disk);
            None
        };
        // Keep a separate pin until the reader has dropped its cache and
        // reservation. Releasing local RAM on recall cannot return the grant.
        let (residency, _) = holder
            .begin_read_view(offer.serial)
            .map_err(|error| io::Error::other(format!("reader cache pin: {error:?}")))?;
        // Declare the reservation before the cache in this scope so implicit
        // drop on an error also discards resident frames before unlocking.
        let cache = cache;
        let mut sink = client.canonical_frame_sink(
            first,
            &holder,
            offer,
            &cache,
            PeerSource {
                scope: source,
                addr: config.source_address,
                name: &config.source_name,
                gids,
                local_identity: &identity,
            },
        )?;
        let mut admission = rt.block_on(sink.check_source()).and_then(|_| {
            #[cfg(target_os = "linux")]
            if let Some(reserved) = disk {
                sink.enable_frame_disk(reserved)?;
                eprintln!("cluster frame disk: admitted");
            }
            if stop.load(Ordering::Acquire) {
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "reader stopped before device admission",
                ))
            } else {
                Ok(())
            }
        });
        if admission.is_ok() {
            if budget.is_none() && config.cache_frames != Some(0) {
                reservation = Some(PeerReadReservation::on_host(offer.scope.pool, offer.scope.dataset));
            }
            if !reservation.as_ref().is_some_and(PeerReadReservation::permits_retention) {
                cache.set_frame_limit(0).map_err(|error| io::Error::other(format!("cache admission: {error:?}")))?;
            }
            if let Some(admission) = &reservation {
                eprintln!("cluster block attach-reader: cache host admission {}", admission.status());
            }
            match endpoint.run_peer_reader(
                ReaderDevice {
                    client: &client,
                    holder: &holder,
                    offer,
                    first,
                },
                sink,
                stop,
                || {
                    // The retired grant cannot publish even a prepared read.
                    // Discard retained bytes before releasing their cell. The
                    // queue, receive and residency pins still must drain.
                    if reservation.is_some() && cache.set_frame_limit(0).is_ok() {
                        drop(reservation.take());
                    }
                },
            ) {
                Ok(()) => (),
                Err(ManagedStop::Unused(error)) => {
                    eprintln!("cluster block attach-reader: refused before ublk allocation");
                    admission = Err(error);
                }
                Err(ManagedStop::Unconfirmed(error)) => return Err(error),
            }
        } else {
            // No device or receive has been admitted. Return the idle
            // grant even if the source is unavailable or shutdown was requested.
            drop(sink);
        }
        drop(cache);
        drop(reservation);
        eprintln!("cluster block attach-reader: cache drained before grant return");
        residency
            .complete()
            .map_err(|error| io::Error::other(format!("reader cache drain: {error:?}")))?;
        let committed = rt.block_on(return_grant(&client, &holder, offer, first))?;
        eprintln!(
            "cluster block attach-reader: reader grant returned at committed index {committed}"
        );
        admission
    })();
    signal.finish();
    result
}
