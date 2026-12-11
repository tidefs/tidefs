// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! The holder never imports Pool media. Its sole consumer endpoint owns a
//! verified direct ublk descriptor, and a clean device close alone is not a return.
use super::super::quorum_holder::{
    acquire, acquire_managed_reader, paired_gids, return_grant, routing_error, wait_for_handoff,
};
use crate::commands::cluster::{
    cluster_message,
    quorum::{block_deployment::HolderArgs, read_der},
};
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
                    cluster_message(format_args!("{log_prefix}: refused before ublk allocation: {error}"));
                    Err(error)
                }
                Err(ManagedStop::Unconfirmed(error)) => return Err(error),
            };
            let committed = rt.block_on(return_grant(&client, &holder, offer, id))?;
            cluster_message(format_args!("{log_prefix}: writer grant returned at committed index {committed}"));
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
}

pub(super) fn attach_reader(args: ReaderArgs) -> io::Result<()> {
    use super::super::quorum_holder::check_address;
    use tidefs_block_volume_adapter_daemon::delegated_device::{PeerSource, ReaderDevice};
    use tidefs_cache_core::PeerReadReservation;
    use tidefs_delegation_rpc::VolumeCache;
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
    let (owner, socket, source) = args.holder.prepare_reader(&config.source, &config.source_name)?;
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
        let (client, holder) = owner.start()?;
        let budget = client.peer_cache_slots();
        let mut reservation = if budget.is_some_and(|n| n != 0) && config.cache_frames != Some(0) {
            let (scope, _) = holder.principal();
            let local = PeerReadReservation::on_host(scope.pool, scope.dataset);
            cluster_message(format_args!("cluster block attach-reader: cache host preflight {}", local.status()));
            local.is_reserved().then_some(local)
        } else {
            None
        };
        let (first, offer, charged) = rt.block_on(acquire_managed_reader(
            &client, &holder, &stop, reservation.is_some(),
        ))?;
        if budget.is_some() {
            cluster_message(format_args!("cluster block attach-reader: cache cluster admission {}",
                if charged { "allowed" } else { "bypassed" }));
            if !charged {
                // No payload can have been retained before acquisition.
                reservation = None;
            }
        }
        // Local cache drain and committed return are separate. A failed
        // return leaves the cluster credit charged to this exact grant.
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
                cache.set_frame_limit(0).map_err(|error| {
                    io::Error::other(format!("cache admission: {error:?}"))
                })?;
            }
            if let Some(admission) = &reservation {
                cluster_message(format_args!(
                    "cluster block attach-reader: cache host admission {}",
                    admission.status()
                ));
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
                    cluster_message(format_args!("cluster block attach-reader: refused before ublk allocation"));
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
        cluster_message(format_args!("cluster block attach-reader: cache drained before grant return"));
        residency
            .complete()
            .map_err(|error| io::Error::other(format!("reader cache drain: {error:?}")))?;
        let committed = rt.block_on(return_grant(&client, &holder, offer, first))?;
        cluster_message(format_args!(
            "cluster block attach-reader: reader grant returned at committed index {committed}"
        ));
        admission
    })();
    signal.finish();
    result
}
