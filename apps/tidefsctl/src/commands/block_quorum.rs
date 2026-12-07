// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! The holder never imports Pool media. Its sole consumer endpoint owns a
//! verified direct ublk descriptor, and a clean device close alone is not a return.
use crate::commands::cluster::quorum::{identity, read_der};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
    RootCertStore,
};
use serde::Deserialize;
use std::{
    fs, io,
    net::SocketAddr,
    num::NonZeroU64 as Nz,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
};
use tidefs_block_volume_adapter_daemon::{
    delegated_device::ManagedEndpoint, signal_shutdown::install_signal_shutdown_thread,
};
use tidefs_delegation_rpc::{Access, Holder, Scope};
use tidefs_pool_log::{
    transport::Peer,
    write_rpc::{Client, TryGrant},
    Domain,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PeerConfig {
    address: SocketAddr,
    name: String,
    incarnation: Nz,
    certificate: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriterConfig {
    genesis: String,
    volume_bytes: u64,
    ca: PathBuf,
    /// Fixed voter slots 1, 2, 3 in that order. Pin holder-service leaves, not voter transport.
    peers: [PeerConfig; 3],
    writer_id: String,
    writer_incarnation: Nz,
    writer_certificate: PathBuf,
    writer_key: PathBuf,
    state_dir: PathBuf,
    socket: PathBuf,
}

fn bad(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

pub(super) fn attach(target: &str, path: &Path) -> Result<(), String> {
    let result = (|| {
        let (pool, dataset) = target
            .split_once('/')
            .ok_or_else(|| bad("cluster target requires POOL_ID/VOLUME_ID"))?;
        let (pool, dataset) = (
            identity(pool).map_err(bad)?,
            identity(dataset).map_err(bad)?,
        );
        let config: WriterConfig = serde_json::from_slice(&read_der(path, true)?)?;
        let root = *config
            .genesis
            .parse::<blake3::Hash>()
            .map_err(io::Error::other)?
            .as_bytes();
        if config.volume_bytes == 0
            || !config.volume_bytes.is_multiple_of(4096)
            || root == [0; 32]
            || root == Domain::empty_volume(pool, dataset).root
        {
            return Err(bad(
                "expected a non-fixture volume genesis and nonzero 4 KiB aligned capacity",
            ));
        }
        let domain = Domain {
            pool,
            dataset,
            root,
            volume_bytes: config.volume_bytes,
        };
        let scope = Scope {
            pool,
            dataset,
            holder: identity(&config.writer_id).map_err(bad)?,
            incarnation: config.writer_incarnation,
        };
        let md = fs::symlink_metadata(&config.state_dir)?;
        if !config.state_dir.is_absolute()
            || !md.is_dir()
            || md.mode() & 0o077 != 0
            || md.uid() != rustix::process::geteuid().as_raw()
        {
            return Err(bad(
                "writer state_dir must be an absolute owner-only directory",
            ));
        }
        let mut roots = RootCertStore::empty();
        roots
            .add(read_der(&config.ca, false)?.into())
            .map_err(io::Error::other)?;
        let chain = vec![CertificateDer::from(read_der(
            &config.writer_certificate,
            false,
        )?)];
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(read_der(
            &config.writer_key,
            true,
        )?));
        let mut peers = Vec::with_capacity(3);
        for p in config.peers {
            if p.address.ip().is_unspecified()
                || p.address.ip().is_multicast()
                || p.address.port() == 0
            {
                return Err(bad(
                    "peer address must identify a concrete holder-service endpoint",
                ));
            }
            peers.push(Peer {
                addr: p.address,
                name: ServerName::try_from(p.name).map_err(io::Error::other)?,
                incarnation: p.incarnation,
                leaf: read_der(&p.certificate, false)?.into(),
            });
        }
        let client = Client::new(
            domain,
            peers.try_into().map_err(|_| bad("expected three voters"))?,
            roots.clone(),
            chain.clone(),
            key.clone_key(),
        )?;
        let endpoint = ManagedEndpoint::bind(config.socket)?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let signal = install_signal_shutdown_thread("cluster block attach", shutdown.clone())
            .map_err(io::Error::other)?;
        let result = (|| {
            let holder = Holder::start(&config.state_dir, scope, roots, chain, key)?;
            let (id, result) = rt.block_on(route(1, async |id| {
                client
                    .try_acquire(id, &holder, Access::Write, Nz::MIN)
                    .await
            }))?;
            let offer = match result {
                TryGrant::Granted(offer) => offer,
                TryGrant::Busy => {
                    return Err(io::Error::other("writer grant busy; no device attached"))
                }
                TryGrant::Stale => {
                    return Err(io::Error::other(
                        "writer activation is stale; no device attached",
                    ))
                }
            };
            endpoint.run_writer(&client, &holder, offer, id, shutdown)?;
            // No call to prepare/return on a carrier failure or unknown write.
            rt.block_on(async {
                let (id, permit) = route(id, async |id| {
                    client.prepare_return(id, &holder, offer.serial).await
                })
                .await?;
                let permit = permit.ok_or_else(|| {
                    io::Error::other("writer has not drained; grant not returned")
                })?;
                let (_, committed) =
                    route(id, async |id| client.finish_return(id, &permit).await).await?;
                eprintln!(
                    "cluster block attach: writer grant returned at committed index {committed}"
                );
                Ok(())
            })
        })();
        signal.finish();
        result
    })();
    result.map_err(|e: io::Error| e.to_string())
}

// A follower or an interrupted connection may not supply a decision. A
// new route repeats the exact attempt/return; it never creates another grant
// attempt or infers success from losing the connection.
async fn route<T>(first: u64, call: impl AsyncFn(u64) -> io::Result<T>) -> io::Result<(u64, T)> {
    use io::ErrorKind::*;
    let mut last = io::Error::from(NotConnected);
    for n in 0..3 {
        let id = (first - 1 + n) % 3 + 1;
        match call(id).await {
            Ok(value) => return Ok((id, value)),
            Err(e)
                if matches!(
                    e.kind(),
                    ConnectionRefused
                        | ConnectionAborted
                        | ConnectionReset
                        | NotConnected
                        | UnexpectedEof
                        | TimedOut
                        | BrokenPipe
                        | HostUnreachable
                        | NetworkUnreachable
                ) =>
            {
                last = e
            }
            Err(e) => return Err(e),
        }
    }
    Err(last)
}
