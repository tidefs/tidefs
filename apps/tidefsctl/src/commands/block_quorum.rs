// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! The holder never imports Pool media. Its sole consumer endpoint owns a
//! verified direct ublk descriptor, and a clean device close alone is not a return.
use super::super::quorum_holder::{acquire, return_grant, Credential, PeerConfig, Quorum};
use crate::commands::cluster::quorum::read_der;
use serde::Deserialize;
use std::{
    io,
    num::NonZeroU64 as Nz,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
};
use tidefs_block_volume_adapter_daemon::{
    delegated_device::ManagedEndpoint, signal_shutdown::install_signal_shutdown_thread,
};
use tidefs_delegation_rpc::Access;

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

pub(super) fn attach(target: &str, path: &Path) -> Result<(), String> {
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
        let endpoint = ManagedEndpoint::bind(config.socket)?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let signal = install_signal_shutdown_thread("cluster block attach", shutdown.clone())
            .map_err(io::Error::other)?;
        let result = (|| {
            let (client, holder) = owner.start()?;
            let (id, offer) = rt.block_on(acquire(&client, &holder, Access::Write, 1))?;
            endpoint.run_writer(&client, &holder, offer, id, shutdown)?;
            let committed = rt.block_on(return_grant(&client, &holder, offer, id))?;
            eprintln!("cluster block attach: writer grant returned at committed index {committed}");
            Ok(())
        })();
        signal.finish();
        result
    })();
    result.map_err(|e: io::Error| e.to_string())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReaderConfig {
    quorum: Quorum,
    reader: Credential,
    source: super::super::quorum_holder::RoutePeer,
    source_address: std::net::SocketAddr,
    source_name: String,
    local_gid: std::net::Ipv6Addr,
    socket: PathBuf,
}

pub(super) fn attach_reader(target: &str, path: &Path) -> io::Result<()> {
    use super::super::quorum_holder::check_address;
    use tidefs_block_volume_adapter_daemon::delegated_device::{PeerSource, ReaderDevice};
    use tidefs_delegation_rpc::VolumeCache;
    let config: ReaderConfig = serde_json::from_slice(&read_der(path, true)?)?;
    check_address(config.source_address)?;
    rustls::pki_types::ServerName::try_from(config.source_name.as_str())
        .map_err(io::Error::other)?;
    let owner = config.quorum.open(target, config.reader)?;
    let (source, gids) = owner.peer(&config.source, config.local_gid)?;
    let identity = owner.rdma_identity()?;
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
        let cache = VolumeCache::default();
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
        if let Err(refusal) = rt.block_on(sink.check_source()) {
            // No device, consumer or provider endpoint has been admitted.
            // A missing source must not strand an otherwise idle grant.
            rt.block_on(return_grant(&client, &holder, offer, first))?;
            return Err(refusal);
        }
        endpoint.run_peer_reader(
            ReaderDevice {
                client: &client,
                holder: &holder,
                offer,
                cache: &cache,
                first,
            },
            sink,
            stop,
        )?;
        let committed = rt.block_on(return_grant(&client, &holder, offer, first))?;
        eprintln!(
            "cluster block attach-reader: reader grant returned at committed index {committed}"
        );
        Ok(())
    })();
    signal.finish();
    result
}
