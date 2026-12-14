// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Foreground launcher for a fixed-roster voter and its authenticated holder service.

use super::cluster_message;
use rustix::fs::{open, Mode, OFlags};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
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
#[path = "cluster_block_deployment.rs"]
pub(in crate::commands) mod block_deployment;
#[cfg(target_os = "linux")]
#[path = "cluster_volume_bundle.rs"]
mod volume_bundle;
#[cfg(target_os = "linux")]
#[path = "cluster_volume_credentials.rs"]
pub(super) mod volume_credentials;
#[cfg(target_os = "linux")]
#[path = "cluster_volume_seed.rs"]
pub(super) mod volume_seed;

const IMPORT_DIR: &str = "/run/tidefs/import";

#[derive(clap::Args, Debug)]
pub struct SeedArgs {
    /// Exported volume in POOL/NAME form
    #[arg(value_parser = crate::parser::parse_dataset_target)]
    target: crate::parser::DatasetTarget,
    /// The complete set of existing Pool members, opened read-only
    #[arg(long, required = true, num_args = 1..)]
    devices: Vec<PathBuf>,
}

pub(super) fn report_seed(args: SeedArgs) -> io::Result<()> {
    let owner = import(&args.devices, true)?;
    let inspected = inspect_seed(&args.target, &args.devices, &owner);
    let released = export(owner);
    let report = inspected?;
    released?;
    println!("{}", serde_json::to_string(&report).map_err(io::Error::other)?);
    Ok(())
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SeedReport {
    pool_id: String,
    dataset_id: String,
    root: String,
    volume_bytes: u64,
}

#[cfg(target_os = "linux")]
impl SeedReport {
    fn read(path: &Path) -> io::Result<Self> {
        const LIMIT: u64 = 4096;
        let file = File::from(open(
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )?);
        if !file.metadata()?.is_file() {
            return Err(bad("seed report must be a regular file"));
        }
        let mut bytes = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(bad("seed report is too large"));
        }
        serde_json::from_slice(&bytes).map_err(io::Error::other)
    }
}

fn inspect_seed(
    target: &crate::parser::DatasetTarget,
    devices: &[PathBuf],
    owner: &tidefs_pool_import::PoolImportOwner,
) -> io::Result<SeedReport> {
    use crate::commands::pool::canonical_hex;
    use tidefs_types_pool_label_core::PoolState;

    let config = &owner.imported().config;
    if config.pool_name != target.pool || config.state != PoolState::Exported {
        return Err(bad("seed requires the named exported Pool"));
    }
    let pool = open_pool(Path::new(IMPORT_DIR), devices, config.pool_uuid, owner, true)?;
    let (root, geometry) = pool.verified_cluster_seed(&target.dataset).map_err(io::Error::other)?;
    if root.digest == [0; 32] {
        return Err(bad("seed requires a provisioned root"));
    }
    Ok(SeedReport {
        pool_id: canonical_hex(config.pool_uuid),
        dataset_id: canonical_hex(*root.dataset_id.as_bytes()),
        root: blake3::Hash::from_bytes(root.digest).to_hex().to_string(),
        volume_bytes: geometry.capacity_bytes,
    })
}

#[derive(clap::Args, Debug)]
pub struct FilesystemSeedArgs {
    /// Existing filesystem in POOL_ID/FILESYSTEM_ID form
    #[arg(value_parser = crate::parser::parse_dataset_target)]
    target: crate::parser::DatasetTarget,
    /// The canonical member identity (32 hexadecimal digits)
    #[arg(long, value_parser = identity)]
    canonical_member: [u8; 16],
    /// Offline canonical member file or dedicated Linux block device
    #[arg(long, required = true)]
    devices: PathBuf,
}

impl FilesystemSeedArgs {
    fn identity(&self) -> io::Result<(tidefs_local_member::MemberIdentity, tidefs_local_member::DatasetId)> {
        use crate::commands::pool::canonical_id;
        use tidefs_local_member::{DatasetId, MemberIdentity};

        let invalid = |e| io::Error::new(io::ErrorKind::InvalidInput, e);
        let pool = canonical_id(&self.target.pool).map_err(invalid)?;
        let dataset = canonical_id(&self.target.dataset).map_err(invalid)?;
        Ok((MemberIdentity { pool, member: self.canonical_member }, DatasetId(dataset)))
    }
}

pub(super) fn report_filesystem_seed(args: FilesystemSeedArgs) -> io::Result<()> {
    use crate::commands::pool::canonical_hex;
    use tidefs_local_member::MemberReader;

    let (member, dataset) = args.identity()?;
    let reader = MemberReader::open_filesystem_member(&args.devices, member).map_err(io::Error::other)?;
    let view = reader.recover_pool(0).map_err(io::Error::other)?;
    let root = view.verified_filesystem_seed(dataset).map_err(io::Error::other)?;
    println!("{}", serde_json::json!({
        "pool_id": canonical_hex(member.pool),
        "dataset_id": canonical_hex(dataset.0),
        "root": blake3::Hash::from_bytes(root).to_hex().as_str(),
    }));
    Ok(())
}

fn write_filesystem_provision_report(
    report: serde_json::Value,
    on_error: impl FnOnce(io::Error) -> String,
) -> io::Result<()> {
    use std::io::Write;
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{report}")
        .and_then(|()| stdout.flush())
        .map_err(|error| io::Error::other(on_error(error)))
}

#[cfg(target_os = "linux")]
#[derive(clap::Args, Debug)]
pub struct FilesystemInstallSeedArgs {
    #[command(flatten)]
    seed: FilesystemSeedArgs,
    /// Exact logical root from filesystem-seed for the source regular file
    #[arg(long)]
    root: blake3::Hash,
    /// Blank dedicated block device of exactly the source image's capacity
    #[arg(long)]
    target_device: PathBuf,
}

#[cfg(target_os = "linux")]
pub(super) fn install_filesystem_seed(args: FilesystemInstallSeedArgs) -> io::Result<()> {
    let (member, dataset) = args.seed.identity()?;
    tidefs_local_member::MemberReader::install_filesystem_seed(
        &args.seed.devices, &args.target_device, member, dataset, *args.root.as_bytes(),
    ).map_err(io::Error::other)?;
    write_filesystem_provision_report(serde_json::json!({"root": args.root.to_hex().as_str()}), |error| {
        format!(
            "filesystem seed installed on {} with root {}; could not deliver the install receipt to stdout: {error}; verify the installed member with cluster filesystem-seed instead of reinstalling",
            args.target_device.display(), args.root,
        )
    })
}

#[derive(clap::Args, Debug)]
pub struct FilesystemEnrollmentArgs {
    #[command(flatten)]
    seed: FilesystemSeedArgs,
    /// Exact logical root reported by filesystem-seed
    #[arg(long)]
    root: blake3::Hash,
    /// Voter slot, in the fixed roster of three
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=3))]
    slot: u64,
    /// Private voter journal directory; no existing journal is replaced
    #[arg(long)]
    state_dir: PathBuf,
    /// Create and bind a new journal. By default verify an existing pair only.
    #[arg(long)]
    create: bool,
}

pub(super) fn filesystem_enrollment(args: FilesystemEnrollmentArgs) -> io::Result<()> {
    use crate::commands::pool::canonical_hex;
    use tidefs_pool_log::FilesystemEnrollment;

    let (member, dataset) = args.seed.identity()?;
    check_directory(&args.state_dir, args.create)?;
    let inspect = if args.create { FilesystemEnrollment::create } else { FilesystemEnrollment::verify };
    let selected = inspect(
        &args.seed.devices, member, &args.state_dir, dataset, *args.root.as_bytes(), args.slot,
    )?;
    let report = serde_json::json!({
        "pool_id": canonical_hex(member.pool), "dataset_id": canonical_hex(dataset.0), "slot": args.slot,
        "generation": selected.generation.get(), "member_root": blake3::Hash::from_bytes(selected.digest).to_hex().as_str(),
    });
    write_filesystem_provision_report(report, |error| {
        let outcome = if args.create { "created" } else { "verified" };
        format!(
            "filesystem enrollment {outcome} for slot {} at {}; could not deliver the enrollment receipt to stdout: {error}; verify with the same operands without --create",
            args.slot, args.state_dir.display(),
        )
    })
}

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
    #[arg(long, required_unless_present = "filesystem_member", conflicts_with = "filesystem_member")]
    control_only: bool,
    /// Open an enrolled canonical filesystem member.
    #[arg(long, requires = "filesystem_member_id", conflicts_with = "create")]
    filesystem_member: Option<PathBuf>,
    /// Member ID of the enrolled filesystem member (32 hexadecimal digits).
    #[arg(long, value_parser = identity, requires = "filesystem_member")]
    filesystem_member_id: Option<[u8; 16]>,
    /// Initialize pristine slot 1 after starting both other enrolled voters.
    /// Never recreate a journal to bootstrap again.
    #[arg(long, requires = "filesystem_member")]
    bootstrap_filesystem: bool,
    /// Local voter slot (1, 2 or 3)
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=3))]
    slot: u64,
    /// Absolute voter journal directory under a private operator-owned directory
    #[arg(long)]
    state_dir: PathBuf,
    /// Create a control-only voter; slot 1 performs genesis. By default, only reopen.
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
    #[arg(long, conflicts_with = "control_only", requires_all = ["holder_service_certificate", "holder_service_key", "holder_service_incarnation", "writer_id", "writer_certificate", "writer_incarnation"])]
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
    let domain = Domain {
        pool: args.pool_id,
        dataset: args.dataset_id,
        root: *args.root.as_bytes(),
        filesystem: args.filesystem_member.is_some(),
        volume_bytes: 0,
    };
    check_genesis(&domain)?;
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
        if domain.filesystem {
            // Enrolled journals already exist. Do not bind a filesystem
            // peer or holder socket before exact-pair recovery succeeds.
            let v = Voter::open_filesystem(
                &args.state_dir,
                domain,
                args.slot,
                net.clone(),
                args.filesystem_member.as_ref().unwrap(),
                args.filesystem_member_id.unwrap(),
                args.bootstrap_filesystem,
            )
            .await?;
            let listener = TcpListener::bind(addr).await?;
            let holders = bind_holders(holders).await?;
            if args.bootstrap_filesystem {
                v.bootstrap().await?;
            }
            return serve_voter(args.slot, net, listener, holders, v, None).await;
        }
        // Catch a conflicting listener before touching the durable journal.
        let listener = TcpListener::bind(addr).await?;
        let holders = bind_holders(holders).await?;
        let v = if args.create {
            Voter::create(&args.state_dir, domain, args.slot, net.clone()).await?
        } else {
            Voter::reopen(&args.state_dir, domain, args.slot, net.clone()).await?
        };
        if args.create && args.slot == 1 {
            v.bootstrap().await?;
        }
        serve_voter(args.slot, net, listener, holders, v, None).await
    })
}

async fn bind_holders(
    holders: Option<(SocketAddr, Server)>,
) -> io::Result<Option<(TcpListener, Server)>> {
    match holders {
        Some((addr, server)) => Ok(Some((TcpListener::bind(addr).await?, server))),
        None => Ok(None),
    }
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

fn check_genesis(domain: &Domain) -> io::Result<()> {
    if domain.root == [0; 32] {
        return Err(bad("voter requires a provisioned root"));
    }
    Ok(())
}

fn import(devices: &[PathBuf], read_only: bool) -> io::Result<tidefs_pool_import::PoolImportOwner> {
    tidefs_pool_import::pool_import_owned(devices, Path::new(IMPORT_DIR), read_only, None)
        .map_err(|e| io::Error::other(format!("import voter Pool: {e}")))
}
fn export(owner: tidefs_pool_import::PoolImportOwner) -> io::Result<()> {
    owner
        .export()
        .map_err(|e| io::Error::other(format!("export voter Pool: {e}")))
}

fn open_pool(
    metadata_dir: &Path,
    devices: &[PathBuf],
    pool_id: [u8; 16],
    owner: &tidefs_pool_import::PoolImportOwner,
    read_only: bool,
) -> io::Result<tidefs_pool_runtime::PoolRuntime> {
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;
    let config = &owner.imported().config;
    if config.pool_uuid != pool_id || !config.is_complete() {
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
        metadata_dir,
        devices,
        &config.pool_name,
        PoolRedundancyPolicy::from_label_policy(config.redundancy_policy),
        &StoreOptions::default(),
    )
    .map_err(io::Error::other)?;
    if pool.pool().pool_guid() != pool_id {
        return Err(bad("recovered seed Pool identity differs from admission"));
    }
    Ok(pool)
}

async fn serve_voter(
    slot: u64,
    net: VoterNet,
    listener: TcpListener,
    holders: Option<(TcpListener, Server)>,
    v: Voter,
    source: Option<frame_source::Prepared>,
) -> io::Result<()> {
    let addr = listener.local_addr()?;
    let service_not_after = match &holders {
        Some((_, server)) => server.block_service_not_after()?,
        None => None,
    };
    let signals = if source.is_some() {
        use tokio::signal::unix::{signal, SignalKind};
        Some((
            signal(SignalKind::interrupt())?,
            signal(SignalKind::terminate())?,
        ))
    } else {
        None
    };
    cluster_message(format_args!("cluster voter {slot}: listening on {addr}"));
    let source = source.map(|prepared| prepared.spawn(v.clone()));
    let services = async {
        tokio::select! {
            result = net.serve(listener, v.clone()) => result,
            result = monitor(&v, slot) => result,
            result = watch_block_service(service_not_after) => result,
            result = async {
                if let Some((listener, server)) = holders {
                    let addr = listener.local_addr()?;
                    cluster_message(format_args!("cluster voter {slot}: holder service on {addr}"));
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
            result = &mut services => {
                // A failed service must not retain leadership while the
                // source drains or tries to return through the surviving quorum.
                let (stopped, drained) = tokio::join!(v.stop(), source.stop());
                return result.and(stopped).and(drained);
            }
            _ = stop => {
                // Keep Raft and holder RPCs live until the source has drained
                // and committed its own return, even if this voter is leader.
                let draining = source.stop();
                tokio::pin!(draining);
                tokio::select! {
                    result = &mut draining => result,
                    result = &mut services => {
                        let (stopped, drained) = tokio::join!(v.stop(), draining);
                        return result.and(stopped).and(drained);
                    }
                }
            }
        }
    } else {
        services.await
    };
    result.and(v.stop().await)
}

async fn watch_block_service(not_after: Option<u64>) -> io::Result<()> {
    let Some(not_after) = not_after else { return std::future::pending().await };
    // Sample wall time, not an Instant projected at startup: the host can
    // adjust its clock while both listeners and their sessions are live.
    while UnixTime::now().as_secs() <= not_after {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Err(io::Error::new(io::ErrorKind::PermissionDenied, "local holder-service certificate expired; stopping voter"))
}

// A readiness report is one observation, not a read lease. Remain coupled to
// the core after reporting, so a failed voter cannot keep a listening service.
async fn monitor(v: &Voter, slot: u64) -> io::Result<()> {
    let mut reported = false;
    loop {
        v.enable_replacement_election()?;
        let state = v.metrics();
        state.running_state.map_err(io::Error::other)?;
        if !reported
            && state.current_leader == Some(slot)
            && state
                .last_applied
                .is_some_and(|id| id.leader_id.term == state.current_term)
            && v.barrier().await.is_ok()
        {
            cluster_message(format_args!("cluster voter {slot}: confirmed a fresh majority"));
            reported = true;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}
