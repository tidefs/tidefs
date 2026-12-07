// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Foreground launcher for a fixed-roster voter and its authenticated holder service.

use rustix::fs::{open, Mode, OFlags};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
    RootCertStore,
};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    net::SocketAddr,
    num::NonZeroU64,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tidefs_delegation_rpc::{authority::EnrolledHolder, Access, Scope};
use tidefs_pool_log::{
    transport::{Peer, VoterNet},
    write_rpc::{Enrollment, Server},
    Domain, Voter,
};
use tokio::net::TcpListener;

#[path = "cluster_frame_source.rs"]
mod frame_source;

#[derive(clap::Args, Debug)]
pub struct Args {
    /// Pool ID (32 hexadecimal digits)
    #[arg(long, value_parser = identity)]
    pool_id: [u8; 16],
    /// Dataset ID (32 hexadecimal digits)
    #[arg(long, value_parser = identity)]
    dataset_id: [u8; 16],
    /// Provisioned canonical root digest (64 hexadecimal digits)
    #[arg(long)]
    root: blake3::Hash,
    /// Run control consensus without checking Pool data (no holder service)
    #[arg(long, required_unless_present = "volume", conflicts_with = "volume")]
    control_only: bool,
    /// Named Pool volume whose committed root and data must be present on this voter
    #[arg(long, requires = "devices")]
    volume: Option<String>,
    /// Existing local Pool members containing that volume (never formatted)
    #[arg(long, requires = "volume", num_args = 1..)]
    devices: Vec<PathBuf>,
    /// Local voter slot (1, 2 or 3)
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=3))]
    slot: u64,
    /// Absolute voter journal directory under a private operator-owned directory
    #[arg(long)]
    state_dir: PathBuf,
    /// Create a new journal; slot 1 performs genesis. By default, only reopen.
    #[arg(long)]
    create: bool,
    /// Root CA certificate (DER)
    #[arg(long)]
    ca: PathBuf,
    /// Local owner-only PKCS#8 private key (DER)
    #[arg(long)]
    private_key: PathBuf,
    /// One concrete TCP address per slot, in slot order
    #[arg(long, value_names = ["SLOT1", "SLOT2", "SLOT3"], num_args = 3, required = true)]
    peer_address: Vec<SocketAddr>,
    /// One certificate server name per slot, in slot order
    #[arg(long, value_names = ["SLOT1", "SLOT2", "SLOT3"], num_args = 3, required = true)]
    peer_name: Vec<String>,
    /// One nonzero incarnation per slot, in slot order
    #[arg(long, value_names = ["SLOT1", "SLOT2", "SLOT3"], num_args = 3, required = true)]
    peer_incarnation: Vec<NonZeroU64>,
    /// One pinned leaf certificate path (DER) per slot, in slot order
    #[arg(long, value_names = ["SLOT1", "SLOT2", "SLOT3"], num_args = 3, required = true)]
    peer_certificate: Vec<PathBuf>,
    /// Address for the authenticated holder service, distinct from the voter roster.
    #[arg(long, requires_all = ["volume", "holder_service_certificate", "holder_service_key", "holder_service_incarnation", "writer_id", "writer_certificate", "writer_incarnation"])]
    holder_service_address: Option<SocketAddr>,
    /// Dedicated holder service leaf (DER), not a consensus peer certificate.
    #[arg(long, requires = "holder_service_address")]
    holder_service_certificate: Option<PathBuf>,
    /// Dedicated holder service private key (owner-only PKCS#8 DER).
    #[arg(long, requires = "holder_service_address")]
    holder_service_key: Option<PathBuf>,
    /// Nonzero holder service incarnation; clients pin it along with the leaf.
    #[arg(long, requires = "holder_service_address")]
    holder_service_incarnation: Option<NonZeroU64>,
    /// Enrolled writer IDs, in the same order as certificates and incarnations.
    #[arg(long, num_args = 1..=128, value_parser = identity, requires = "holder_service_address")]
    writer_id: Vec<[u8; 16]>,
    /// Pinned writer leaves (DER), one per writer ID.
    #[arg(long, num_args = 1..=128, requires = "holder_service_address")]
    writer_certificate: Vec<PathBuf>,
    /// Pinned writer incarnations, one per writer ID.
    #[arg(long, num_args = 1..=128, requires = "holder_service_address")]
    writer_incarnation: Vec<NonZeroU64>,
    /// Enrolled read-only holder IDs, in leaf and incarnation list order.
    #[arg(long, num_args = 1..=128, value_parser = identity, requires_all = ["holder_service_address", "reader_certificate", "reader_incarnation"])]
    reader_id: Vec<[u8; 16]>,
    /// Pinned reader leaves (DER).
    #[arg(long, num_args = 1..=128, requires = "reader_id")]
    reader_certificate: Vec<PathBuf>,
    /// Nonzero reader incarnations.
    #[arg(long, num_args = 1..=128, requires = "reader_id")]
    reader_incarnation: Vec<NonZeroU64>,
    /// Private JSON for a colocated read-only RDMA frame-source holder.
    #[arg(long, requires_all = ["volume", "holder_service_address", "reader_id"])]
    frame_source_config: Option<PathBuf>,
}

pub(in crate::commands) fn identity(s: &str) -> Result<[u8; 16], &'static str> {
    let mut id = [0; 16];
    if s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("expected a nonzero 128-bit hexadecimal ID");
    }
    for (out, n) in id.iter_mut().zip((0..32).step_by(2)) {
        *out = u8::from_str_radix(&s[n..n + 2], 16).map_err(|_| "invalid hexadecimal ID")?;
    }
    if id == [0; 16] {
        return Err("expected a nonzero 128-bit hexadecimal ID");
    }
    Ok(id)
}

fn bad(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn private(md: &Metadata) -> bool {
    md.uid() == rustix::process::geteuid().as_raw() && md.mode() & 0o077 == 0
}

// Read from the same descriptor whose mode and type were checked. O_NONBLOCK
// avoids waiting on a misconfigured FIFO before the regular-file check.
pub(in crate::commands) fn read_der(path: &Path, secret: bool) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 64 * 1024;
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let f = File::from(fd);
    let md = f.metadata()?;
    if !md.is_file() || (secret && !private(&md)) {
        return Err(bad("expected a regular DER file (key must be owner-only)"));
    }
    let mut bytes = Vec::new();
    f.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > LIMIT {
        return Err(bad("DER input must be between 1 and 65536 bytes"));
    }
    Ok(bytes)
}

fn check_directory(path: &Path, create: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| bad("missing voter state parent"))?;
    let parent_md = fs::symlink_metadata(parent)?;
    if !path.is_absolute() || !parent_md.is_dir() || !private(&parent_md) {
        return Err(bad(
            "voter state parent must be an absolute owner-only directory",
        ));
    }
    if !create && !fs::symlink_metadata(path)?.is_dir() {
        return Err(bad("voter state must be a directory, not a symlink"));
    }
    Ok(())
}

pub(super) fn run(args: Args) -> io::Result<()> {
    if [
        args.peer_address.len(),
        args.peer_name.len(),
        args.peer_incarnation.len(),
        args.peer_certificate.len(),
    ] != [3; 4]
    {
        return Err(bad("each roster option must specify exactly three voters"));
    }
    check_directory(&args.state_dir, args.create)?;
    let mut domain = Domain {
        pool: args.pool_id,
        dataset: args.dataset_id,
        root: *args.root.as_bytes(),
        volume_bytes: 0,
    };
    if domain.root == [0; 32]
        || domain.root == Domain::empty_volume(domain.pool, domain.dataset).root
    {
        return Err(bad(
            "voter requires a provisioned root, not an inline fixture",
        ));
    }
    let mut roots = RootCertStore::empty();
    roots
        .add(read_der(&args.ca, false)?.into())
        .map_err(io::Error::other)?;
    let mut peers = Vec::with_capacity(3);
    for i in 0..3 {
        let addr = args.peer_address[i];
        if addr.ip().is_unspecified() || addr.ip().is_multicast() || addr.port() == 0 {
            return Err(bad("peer address must identify a concrete endpoint"));
        }
        peers.push(Peer {
            addr,
            name: ServerName::try_from(args.peer_name[i].clone()).map_err(io::Error::other)?,
            incarnation: args.peer_incarnation[i],
            leaf: CertificateDer::from(read_der(&args.peer_certificate[i], false)?),
        });
    }
    let leaf = peers[args.slot as usize - 1].leaf.clone();
    let addr = peers[args.slot as usize - 1].addr;
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(read_der(&args.private_key, true)?));
    if let Some(volume) = args.volume.as_deref() {
        let owner = import(&args, true)?;
        let verified = (|| {
            let pool = open_pool(&args, &domain, &owner, true)?;
            if args.create {
                pool.verify_volume_commit(volume, domain.dataset, domain.root)
                    .map_err(io::Error::other)?;
            } else {
                pool.verify_replicated_volume(volume, domain.dataset, domain.root)
                    .map_err(io::Error::other)?;
            }
            Ok::<_, io::Error>(
                pool.open_volume(volume)
                    .map_err(io::Error::other)?
                    .geometry()
                    .capacity_bytes,
            )
        })();
        let exported = export(owner);
        domain.volume_bytes = verified?;
        exported?;
    }
    let holders = holder_server(&args, &domain, &roots, &peers)?;
    let net = VoterNet::new(
        domain.clone(),
        args.slot,
        peers.try_into().map_err(|_| bad("expected three voters"))?,
        roots,
        vec![leaf],
        key,
    )?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        // Catch a conflicting listener before touching the durable journal.
        let listener = TcpListener::bind(addr).await?;
        let holders = match holders {
            Some((addr, server)) => Some((TcpListener::bind(addr).await?, server)),
            None => None,
        };
        if let Some(volume) = args.volume.as_deref() {
            let owner = import(&args, false)?;
            let result = async {
                let pool = open_pool(&args, &domain, &owner, false)?;
                eprintln!(
                    "cluster voter {}: verified canonical volume {volume}",
                    args.slot
                );
                serve(
                    &args,
                    domain,
                    net,
                    listener,
                    holders,
                    Some((pool, volume.to_owned())),
                )
                .await
            }
            .await;
            return result.and(export(owner));
        }
        serve(&args, domain, net, listener, holders, None).await
    })
}

fn holder_server(
    args: &Args,
    domain: &Domain,
    roots: &RootCertStore,
    peers: &[Peer],
) -> io::Result<Option<(SocketAddr, Server)>> {
    let Some(address) = args.holder_service_address else {
        return Ok(None);
    };
    if address.ip().is_unspecified()
        || address.ip().is_multicast()
        || address.port() == 0
        || peers.iter().any(|p| p.addr == address)
    {
        return Err(bad(
            "holder service needs a concrete address distinct from voter addresses",
        ));
    }
    let leaf = CertificateDer::from(read_der(
        args.holder_service_certificate.as_ref().unwrap(),
        false,
    )?);
    if peers.iter().any(|p| p.leaf == leaf) {
        return Err(bad("holder service must have its own certificate"));
    }
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(read_der(
        args.holder_service_key.as_ref().unwrap(),
        true,
    )?));
    let mut enrolled = Vec::new();
    for (ids, certificates, incarnations, maximum) in [
        (
            &args.writer_id,
            &args.writer_certificate,
            &args.writer_incarnation,
            Access::Write,
        ),
        (
            &args.reader_id,
            &args.reader_certificate,
            &args.reader_incarnation,
            Access::Read,
        ),
    ] {
        if certificates.len() != ids.len()
            || incarnations.len() != ids.len()
            || (maximum == Access::Write && ids.is_empty())
            || enrolled.len() + ids.len() > 128
        {
            return Err(bad(
                "holder roster requires matching lists and 1–128 distinct entries",
            ));
        }
        for ((holder, certificate), incarnation) in ids.iter().zip(certificates).zip(incarnations) {
            let leaf = CertificateDer::from(read_der(certificate, false)?);
            if peers.iter().any(|p| p.leaf == leaf) {
                return Err(bad("holder leaf cannot be a voter credential"));
            }
            enrolled.push(Enrollment {
                holder: EnrolledHolder {
                    scope: Scope {
                        pool: domain.pool,
                        dataset: domain.dataset,
                        holder: *holder,
                        incarnation: *incarnation,
                    },
                    leaf,
                },
                maximum,
            });
        }
    }
    let server = Server::new(
        domain.clone(),
        args.slot,
        args.holder_service_incarnation.unwrap(),
        roots.clone(),
        vec![leaf],
        key,
    )?
    .with_enrollment(enrolled)?;
    Ok(Some((address, server)))
}

fn import(args: &Args, read_only: bool) -> io::Result<tidefs_pool_import::PoolImportOwner> {
    tidefs_pool_import::pool_import_owned(
        &args.devices,
        Path::new("/run/tidefs/import"),
        read_only,
        None,
    )
    .map_err(|e| io::Error::other(format!("import voter Pool: {e}")))
}
fn export(owner: tidefs_pool_import::PoolImportOwner) -> io::Result<()> {
    owner
        .export()
        .map_err(|e| io::Error::other(format!("export voter Pool: {e}")))
}

fn open_pool(
    args: &Args,
    domain: &Domain,
    owner: &tidefs_pool_import::PoolImportOwner,
    read_only: bool,
) -> io::Result<tidefs_pool_runtime::PoolRuntime> {
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;
    let config = &owner.imported().config;
    if config.pool_uuid != domain.pool || !config.is_complete() {
        return Err(bad(
            "voter seed requires the exact complete Pool member roster",
        ));
    }
    let open = if read_only {
        PoolRuntime::open_block_devices_read_only
    } else {
        PoolRuntime::open_block_devices
    };
    let pool = open(
        args.state_dir
            .parent()
            .ok_or_else(|| bad("missing voter state parent"))?,
        &args.devices,
        &config.pool_name,
        PoolRedundancyPolicy::from_label_policy(config.redundancy_policy),
        &StoreOptions::default(),
    )
    .map_err(io::Error::other)?;
    if pool.pool().pool_guid() != domain.pool {
        return Err(bad("recovered seed Pool identity differs from admission"));
    }
    Ok(pool)
}

async fn serve(
    args: &Args,
    domain: Domain,
    net: VoterNet,
    listener: TcpListener,
    holders: Option<(TcpListener, Server)>,
    volume: Option<(tidefs_pool_runtime::PoolRuntime, String)>,
) -> io::Result<()> {
    let addr = listener.local_addr()?;
    let source = args
        .frame_source_config
        .as_deref()
        .map(|p| frame_source::Prepared::bind(p, &domain))
        .transpose()?;
    let signals = if source.is_some() {
        use tokio::signal::unix::{signal, SignalKind};
        Some((
            signal(SignalKind::interrupt())?,
            signal(SignalKind::terminate())?,
        ))
    } else {
        None
    };
    let v = if let Some((pool, path)) = volume {
        Voter::open_canonical(
            &args.state_dir,
            domain,
            args.slot,
            net.clone(),
            pool,
            path,
            args.create,
        )
        .await?
    } else if args.create {
        Voter::create(&args.state_dir, domain, args.slot, net.clone()).await?
    } else {
        Voter::reopen(&args.state_dir, domain, args.slot, net.clone()).await?
    };
    if args.create && args.slot == 1 {
        v.bootstrap().await?;
    }
    eprintln!("cluster voter {}: listening on {addr}", args.slot);
    let source = source.map(|prepared| prepared.spawn(v.clone()));
    let services = async {
        tokio::select! {
            result = net.serve(listener, v.clone()) => result,
            result = monitor(&v, args.slot) => result,
            result = async {
                if let Some((listener, server)) = holders {
                    eprintln!("cluster voter {}: holder service on {}", args.slot, listener.local_addr()?);
                    server.serve(listener, v.clone()).await
                } else {
                    std::future::pending().await
                }
            } => result,
        }
    };
    tokio::pin!(services);
    let result = if let (Some(source), Some((mut interrupt, mut terminate))) = (source, signals) {
        let stop = async {
            tokio::select! {
                _ = interrupt.recv() => (),
                _ = terminate.recv() => (),
            }
        };
        tokio::select! {
            result = &mut services => result.and(source.stop().await),
            _ = stop => {
                // Keep Raft and holder RPCs live until the source has drained
                // and committed its own return, even if this voter is leader.
                let draining = source.stop();
                tokio::pin!(draining);
                tokio::select! {
                    result = &mut draining => result,
                    result = &mut services => result.and(draining.await),
                }
            }
        }
    } else {
        services.await
    };
    result.and(v.stop().await)
}

// A readiness report is one observation, not a read lease. Remain coupled to
// the core after reporting, so a failed voter cannot keep a listening service.
async fn monitor(v: &Voter, slot: u64) -> io::Result<()> {
    let mut reported = false;
    loop {
        let state = v.metrics();
        state.running_state.map_err(io::Error::other)?;
        if !reported
            && state.current_leader == Some(slot)
            && state
                .last_applied
                .is_some_and(|id| id.leader_id.term == state.current_term)
            && v.barrier().await.is_ok()
        {
            eprintln!("cluster voter {slot}: confirmed a fresh majority");
            reported = true;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}
