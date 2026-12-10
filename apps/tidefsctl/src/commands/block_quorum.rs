// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! The holder never imports Pool media. Its sole consumer endpoint owns a
//! verified direct ublk descriptor, and a clean device close alone is not a return.
use super::super::quorum_holder::{
    Credential, PeerConfig, Quorum, acquire, return_grant, wait_for_handoff,
};
use crate::commands::cluster::quorum::read_der;
use serde::Deserialize;
use std::{
    io,
    num::NonZeroU64 as Nz,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};
use tidefs_block_volume_adapter_daemon::{
    delegated_device::ManagedEndpoint, signal_shutdown::install_signal_shutdown_thread,
};
use tidefs_delegation_rpc::{Access, GrantOffer, Holder};
use tidefs_pool_log::write_rpc::Client;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriterConfig {
    genesis: String,
    volume_bytes: u64,
    ca: PathBuf,
    peers: [PeerConfig; 3],
    writer_id: String,
    writer_incarnation: Nz,
    writer_certificate: PathBuf,
    writer_key: PathBuf,
    state_dir: PathBuf,
    socket: PathBuf,
}

pub(super) fn attach(target: &str, path: &Path, handoff: Option<u64>) -> Result<(), String> {
    launch_writer(
        target,
        path,
        handoff,
        "cluster block attach",
        ManagedEndpoint::bind,
        |endpoint, client, holder, offer, id, shutdown| {
            endpoint.run_writer(client, holder, offer, id, shutdown)
        },
    )
}

#[cfg(target_endian = "little")]
pub(super) fn attach_guest(target: &str, path: &Path) -> Result<(), String> {
    launch_writer(
        target,
        path,
        None,
        "cluster guest block",
        tidefs_guest_block::check_writer_socket,
        super::clustered_guest::run,
    )
}

fn launch_writer<S>(
    target: &str,
    path: &Path,
    handoff: Option<u64>,
    log_prefix: &'static str,
    prepare: impl FnOnce(PathBuf) -> io::Result<S>,
    serve: impl FnOnce(S, &Client, &Holder, GrantOffer, u64, Arc<AtomicBool>) -> io::Result<()>,
) -> Result<(), String> {
    let result = (|| {
        let config: WriterConfig = serde_json::from_slice(&read_der(path, true)?)?;
        let quorum = Quorum {
            genesis: config.genesis,
            volume_bytes: config.volume_bytes,
            ca: config.ca,
            peers: config.peers,
        };
        let owner = quorum.open(
            target,
            Credential {
                id: config.writer_id,
                incarnation: config.writer_incarnation,
                certificate: config.writer_certificate,
                key: config.writer_key,
                state_dir: config.state_dir,
            },
        )?;
        let endpoint = prepare(config.socket)?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let signal = install_signal_shutdown_thread(log_prefix, shutdown.clone())
            .map_err(io::Error::other)?;
        let result = (|| {
            let (client, holder) = owner.start()?;
            let (id, offer) = match handoff {
                None => rt.block_on(acquire(&client, &holder, Access::Write, 1))?,
                Some(seconds) => rt.block_on(wait_for_handoff(
                    &client,
                    &holder,
                    &shutdown,
                    Duration::from_secs(seconds),
                    log_prefix,
                    "no device attached",
                ))?,
            };
            serve(endpoint, &client, &holder, offer, id, shutdown)?;
            let committed = rt.block_on(return_grant(&client, &holder, offer, id))?;
            eprintln!("{log_prefix}: writer grant returned at committed index {committed}");
            Ok(())
        })();
        signal.finish();
        result
    })();
    result.map_err(|e: io::Error| e.to_string())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg(target_os = "linux")]
struct ReaderConfig {
    quorum: Quorum,
    reader: Credential,
    source: super::super::quorum_holder::RoutePeer,
    source_address: std::net::SocketAddr,
    source_name: String,
    local_gid: std::net::Ipv6Addr,
    socket: PathBuf,
    cache_frames: Option<usize>,
}

#[cfg(target_os = "linux")]
pub(super) fn attach_reader(target: &str, path: &Path) -> io::Result<()> {
    use super::super::quorum_holder::check_address;
    use tidefs_block_volume_adapter_daemon::delegated_device::{PeerSource, ReaderDevice};
    use tidefs_cache_core::PeerReadReservation;
    use tidefs_delegation_rpc::VolumeCache;
    let config: ReaderConfig = serde_json::from_slice(&read_der(path, true)?)?;
    let cache = VolumeCache::default();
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
    let owner = config.quorum.open(target, config.reader)?;
    let (source, gids) = owner.peer(&config.source, config.local_gid)?;
    let identity = owner.rdma_identity()?;
    const {
        assert!(VolumeCache::MAX_RETAINED_PAYLOAD_BYTES <= PeerReadReservation::PAYLOAD_BYTES);
    }
    let reservation = (config.cache_frames != Some(0))
        .then(|| PeerReadReservation::on_host(owner.scope.pool, owner.scope.dataset));
    if let Some(admission) = &reservation {
        if !admission.permits_retention() {
            cache
                .set_frame_limit(0)
                .map_err(|error| io::Error::other(format!("cache admission: {error:?}")))?;
        }
        eprintln!(
            "cluster block attach-reader: cache host admission {}",
            admission.status()
        );
    }
    // Tuple fields drop in order even when attachment or drain fails.
    let cache_residency = (cache, reservation);
    let endpoint = ManagedEndpoint::bind(config.socket)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let stop = Arc::new(AtomicBool::new(false));
    let signal = install_signal_shutdown_thread("cluster block attach-reader", stop.clone())
        .map_err(io::Error::other)?;
    let result = (|| {
        let (client, holder) = owner.start()?;
        let (first, offer) = rt.block_on(acquire(&client, &holder, Access::Read, 1))?;
        // The device pin can retire after kernel and provider drain, but a
        // return must not let another holder spend this cache allowance yet.
        let (residency, _) = holder
            .begin_read_view(offer.serial)
            .map_err(|error| io::Error::other(format!("reader cache pin: {error:?}")))?;
        let mut sink = client.canonical_frame_sink(
            first,
            &holder,
            offer,
            &cache_residency.0,
            PeerSource {
                scope: source,
                addr: config.source_address,
                name: &config.source_name,
                gids,
                local_identity: &identity,
            },
        )?;
        let source_ready = rt.block_on(sink.check_source()).map(|_| ());
        if source_ready.is_ok() {
            endpoint.run_peer_reader(
                ReaderDevice {
                    client: &client,
                    holder: &holder,
                    offer,
                    first,
                },
                sink,
                stop,
            )?;
        } else {
            // No device or receive has been admitted. An unavailable source
            // does not prevent returning the otherwise idle grant.
            drop(sink);
        }
        drop(cache_residency);
        eprintln!("cluster block attach-reader: cache drained before grant return");
        residency
            .complete()
            .map_err(|error| io::Error::other(format!("reader cache drain: {error:?}")))?;
        let committed = rt.block_on(return_grant(&client, &holder, offer, first))?;
        eprintln!(
            "cluster block attach-reader: reader grant returned at committed index {committed}"
        );
        source_ready
    })();
    signal.finish();
    result
}
