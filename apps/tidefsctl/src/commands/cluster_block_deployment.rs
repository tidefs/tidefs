// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Static inputs for the canonical block voter. The member, journal and
//! committed Raft prefix still decide what that voter may serve.
use super::{
    bad, check_directory, cluster_message, export, frame_source, identity, open_pool, read_der, serve_voter,
    IMPORT_DIR,
};
use crate::commands::{pool::canonical_hex, quorum_holder::check_address};
use rustix::fs::{open, Mode, OFlags};
use rustls::{
    client::{danger::ServerCertVerifier, WebPkiServerVerifier},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::{danger::ClientCertVerifier, WebPkiClientVerifier},
    CertificateError, RootCertStore,
};
use serde::Deserialize;

#[cfg(target_os = "linux")]
#[path = "cluster_volume_deployment_create.rs"]
pub(in crate::commands) mod create;
use std::{
    fs::File,
    io::{self, Read},
    net::{Ipv6Addr, SocketAddr},
    num::NonZeroU64,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tidefs_delegation_rpc::{
    Access, Scope, VOLUME_BLOCK_BYTES, authority::EnrolledHolder, matches_client_reissue,
};
use tidefs_pool_log::{
    BlockLearner, BlockMemberRebuild, BlockRoster, Domain, LearnerFrontier, Replacement, SavedBlockRoute, Voter,
    public_key_pin,
    transport::{Peer, VoterNet},
    write_rpc::{Client, Enrollment, Server},
};
use tokio::net::TcpListener;

#[derive(clap::Args, Debug)]
pub struct Args {
    /// Shared TOML deployment file, containing public identities only
    #[arg(long)]
    deployment: PathBuf,
    /// Local member slot (1, 2 or 3)
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=3))]
    slot: u64,
    /// Validate the deployment, local keys and optional source route without opening devices, journals or sockets
    #[arg(long, conflicts_with_all = ["create", "state_dir", "devices"])]
    check: bool,
    /// Create or finish pristine enrollment; only slot 1 performs genesis
    #[arg(long)]
    create: bool,
    /// Rebuild the stopped slot's member offline using its surviving journal and previously recorded ID
    #[arg(long, value_name = "JOURNAL_ID", conflicts_with_all = ["create", "check", "frame_source_config"])]
    rebuild_member: Option<blake3::Hash>,
    /// Absolute voter journal directory under a private operator-owned directory
    #[arg(long, required_unless_present = "check")]
    state_dir: Option<PathBuf>,
    /// Existing local Pool members containing the seed or the enrolled volume; never formatted
    #[arg(long, num_args = 1.., required_unless_present = "check")]
    devices: Vec<PathBuf>,
    /// Local voter PKCS#8 private key (DER, owner-only)
    #[arg(long)]
    private_key: PathBuf,
    /// Current client-and-server DER reissue for the original consensus name and key
    #[arg(long, conflicts_with_all = ["create", "rebuild_member"])]
    consensus_certificate: Option<PathBuf>,
    /// Original slot 4 consensus DER, to authenticate its same-key reissue after final replacement
    #[arg(long, conflicts_with_all = ["create", "rebuild_member", "check"])]
    promoted_consensus_original: Option<PathBuf>,
    /// Local holder service PKCS#8 private key (DER, owner-only)
    #[arg(long)]
    holder_service_key: PathBuf,
    /// Current server-only DER reissue for the original service name and key; never changes the roster
    #[arg(long, conflicts_with_all = ["create", "rebuild_member"])]
    holder_service_certificate: Option<PathBuf>,
    /// Owner-only JSON route for a colocated read-only RDMA frame source
    #[arg(long)]
    frame_source_config: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceRoute {
    source: String,
    private_key: PathBuf,
    state_dir: PathBuf,
    sink: String,
    local_gid: Ipv6Addr,
    sink_gid: Ipv6Addr,
    listen: SocketAddr,
}

#[cfg(feature = "block-volume")]
#[derive(clap::Args, Debug)]
pub struct HolderArgs {
    #[command(flatten)]
    owner: BlockOwnerArgs,
    /// Fresh local consumer socket under an owner-only directory
    #[arg(long)]
    socket: PathBuf,
}

#[cfg(feature = "block-volume")]
#[derive(clap::Args, Debug)]
pub struct BlockOwnerArgs {
    #[command(flatten)]
    identity: HolderIdentityArgs,
    /// Existing absolute owner-only holder state directory
    #[arg(long)]
    state_dir: PathBuf,
}

#[derive(clap::Args, Debug)]
struct HolderIdentityArgs {
    /// Shared public TOML deployment used by the voters
    #[arg(long)]
    deployment: PathBuf,
    /// Enrolled holder ID (32 hexadecimal digits)
    #[arg(long)]
    holder: String,
    /// Local holder PKCS#8 private key (DER, owner-only)
    #[arg(long)]
    private_key: PathBuf,
}

#[derive(clap::Args, Debug)]
pub struct MaintenanceArgs {
    /// Shared public TOML deployment used by the voters
    #[arg(long)]
    deployment: PathBuf,
    #[command(flatten)]
    identity: OperatorIdentityArgs,
    #[command(subcommand)]
    operation: MaintenanceCommand,
}

#[derive(clap::Args, Debug)]
struct OperatorIdentityArgs {
    /// Owner-only PKCS#8 key matching the enrolled operator public key
    #[arg(long)]
    private_key: PathBuf,
    /// Current DER reissue for the same operator key and CA; does not change the roster
    #[arg(long)]
    operator_certificate: Option<PathBuf>,
}

#[derive(clap::Subcommand, Debug)]
enum MaintenanceCommand {
    /// Inspect maintenance state through a fresh quorum
    Status,
    /// Close acquisition if this revision is current and there are no grants or tickets
    Enter {
        #[arg(long)]
        revision: u64,
    },
    /// Reopen acquisition only for this exact hold
    Resume {
        #[arg(long)]
        hold: NonZeroU64,
    },
}

#[derive(clap::Args, Debug)]
pub struct LearnerArgs {
    /// Original public deployment shared by all three voters
    #[arg(long)]
    deployment: PathBuf,
    #[command(subcommand)]
    operation: LearnerCommand,
}

#[derive(clap::Subcommand, Debug)]
enum LearnerCommand {
    /// Commit the one nonvoting slot's public consensus identity
    Admit {
        #[command(flatten)]
        candidate: CandidateArgs,
        #[command(flatten)]
        identity: OperatorIdentityArgs,
    },
    /// Serve the seeded candidate; the holder service stays disabled until promotion commits
    Serve {
        #[command(flatten)]
        candidate: CandidateArgs,
        /// Owner-only PKCS#8 key matching the learner certificate
        #[arg(long)]
        private_key: PathBuf,
        /// Current slot 4 consensus DER; keep --certificate pointing to the original leaf
        #[arg(long, conflicts_with_all = ["create", "rebuild_member"])]
        consensus_certificate_reissue: Option<PathBuf>,
        #[command(flatten)]
        service: LocalServiceArgs,
        /// Absolute journal directory under a private operator-owned directory
        #[arg(long)]
        state_dir: PathBuf,
        /// Existing local Pool members containing the seed or this learner's bound volume
        #[arg(long, num_args = 1.., required = true)]
        devices: Vec<PathBuf>,
        /// Create a new journal or finish its interrupted pristine enrollment
        #[arg(long)]
        create: bool,
        /// Rebuild the stopped slot's member offline using its surviving journal and recorded ID
        #[arg(long, value_name = "JOURNAL_ID", conflicts_with_all = ["create", "service_address", "service_name", "service_certificate", "service_private_key"])]
        rebuild_member: Option<blake3::Hash>,
    },
    /// Replace one original voter using the exact saved readiness receipt
    Replace {
        #[command(flatten)]
        candidate: CandidateArgs,
        #[command(flatten)]
        service: ServiceArgs,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=3))]
        retire_slot: u64,
        #[arg(long)]
        hold: NonZeroU64,
        #[arg(long)]
        admission: NonZeroU64,
        #[arg(long)]
        term: NonZeroU64,
        #[arg(long)]
        applied: NonZeroU64,
        #[arg(long)]
        root: blake3::Hash,
        #[command(flatten)]
        identity: OperatorIdentityArgs,
    },
    /// Save a published successor route beside this deployment (Linux)
    #[cfg(target_os = "linux")]
    SaveRoute {
        #[command(flatten)]
        identity: OperatorIdentityArgs,
    },
    /// Check that the learner has applied the quorum's exact held frontier
    Confirm {
        #[arg(long)]
        hold: NonZeroU64,
        #[command(flatten)]
        identity: OperatorIdentityArgs,
    },
}

#[derive(clap::Args, Debug)]
struct ServiceArgs {
    #[arg(long)]
    service_address: SocketAddr,
    #[arg(long)]
    service_name: String,
    #[arg(long)]
    service_certificate: PathBuf,
}

#[derive(clap::Args, Debug)]
struct LocalServiceArgs {
    #[arg(long, requires_all = ["service_name", "service_certificate", "service_private_key"])]
    service_address: Option<SocketAddr>,
    #[arg(long, requires = "service_address")]
    service_name: Option<String>,
    #[arg(long, requires = "service_address")]
    service_certificate: Option<PathBuf>,
    /// Current server-only DER reissue for the final promoted service
    #[arg(long, requires = "service_address", conflicts_with_all = ["create", "rebuild_member"])]
    service_certificate_reissue: Option<PathBuf>,
    #[arg(long, requires = "service_address")]
    service_private_key: Option<PathBuf>,
}

#[derive(clap::Args, Debug)]
struct CandidateArgs {
    /// Learner's own consensus address (also the local bind address)
    #[arg(long)]
    address: SocketAddr,
    /// Learner certificate SAN for this endpoint
    #[arg(long)]
    name: String,
    /// Public DER certificate issued with the consensus role, not a holder or operator certificate
    #[arg(long)]
    certificate: PathBuf,
}

#[derive(clap::Args, Debug)]
pub struct StatusArgs {
    /// Shared public TOML deployment used by the voters
    #[arg(long)]
    deployment: PathBuf,
    /// Enrolled writer holder ID (32 hexadecimal digits)
    #[arg(long, required_unless_present = "operator", conflicts_with = "operator")]
    holder: Option<String>,
    /// Use the enrolled operator credential instead of a writer
    #[arg(long)]
    operator: bool,
    /// Current DER reissue for the same operator key and CA
    #[arg(long, requires = "operator")]
    operator_certificate: Option<PathBuf>,
    /// Current DER reissue for the same enrolled writer key and CA
    #[arg(long, requires = "holder", conflicts_with = "operator")]
    holder_certificate: Option<PathBuf>,
    /// Owner-only PKCS#8 private key (DER) for the selected credential
    #[arg(long)]
    private_key: PathBuf,
    /// Output as JSON, including when quorum confirmation fails
    #[arg(long)]
    json: bool,
}

#[cfg(feature = "block-volume")]
#[derive(clap::Args, Debug)]
pub struct RecallArgs {
    #[command(flatten)]
    identity: HolderIdentityArgs,
    /// Exact live grant serial belonging to this credential
    #[arg(long)]
    grant: std::num::NonZeroU64,
}

#[cfg(feature = "block-volume")]
#[derive(clap::Args, Debug)]
pub struct CancelWriterTicketArgs {
    #[command(flatten)]
    identity: HolderIdentityArgs,
    /// Current DER reissue for the same enrolled writer key and CA
    #[arg(long)]
    holder_certificate: Option<PathBuf>,
    /// Exact pending ticket or a retained cancellation receipt; never a grant serial
    #[arg(long)]
    ticket: NonZeroU64,
}

#[cfg(feature = "block-volume")]
#[derive(clap::Args, Debug)]
pub struct RetireHolderArgs {
    #[command(flatten)]
    identity: HolderIdentityArgs,
}

#[cfg(feature = "block-volume")]
#[derive(clap::Args, Debug)]
pub struct RecoverReturnArgs {
    #[command(flatten)]
    identity: HolderIdentityArgs,
    /// Current DER reissue for the same holder key and CA; only for a saved drain
    #[arg(long)]
    holder_certificate: Option<PathBuf>,
    /// Original absolute owner-only holder state directory
    #[arg(long)]
    state_dir: PathBuf,
    /// Recover a managed Linux ublk grant that could not have admitted a device
    #[cfg(target_os = "linux")]
    #[arg(long, conflicts_with = "holder_certificate")]
    unused_ublk: bool,
    /// Recover a managed Linux ublk writer after rebooting its original holder node
    #[cfg(target_os = "linux")]
    #[arg(long, conflicts_with_all = ["unused_ublk", "holder_certificate"])]
    rebooted_ublk: bool,
    /// Exact grant serial to replay; never inferred from a missing row
    #[arg(long)]
    grant: NonZeroU64,
}

#[cfg_attr(target_os = "linux", derive(serde::Serialize))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Deployment {
    seed: Seed,
    ca: PathBuf,
    voters: [VoterConfig; 3],
    holders: Vec<HolderConfig>,
    #[cfg_attr(target_os = "linux", serde(skip_serializing_if = "Option::is_none"))]
    operator: Option<PathBuf>,
}

#[cfg_attr(target_os = "linux", derive(serde::Serialize))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Seed {
    volume: String,
    pool_id: String,
    dataset_id: String,
    root: String,
    volume_bytes: u64,
}

#[cfg_attr(target_os = "linux", derive(serde::Serialize))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VoterConfig {
    slot: u64,
    consensus: Endpoint,
    service: Endpoint,
}

#[cfg_attr(target_os = "linux", derive(serde::Serialize))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    address: SocketAddr,
    name: String,
    incarnation: NonZeroU64,
    certificate: PathBuf,
}

#[cfg_attr(target_os = "linux", derive(serde::Serialize))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HolderConfig {
    id: String,
    incarnation: NonZeroU64,
    certificate: PathBuf,
    role: Role,
}

#[cfg_attr(target_os = "linux", derive(serde::Serialize))]
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    Reader,
    Writer,
}

fn configuration_error(what: &str, e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("{what}: {e}"))
}

fn load(path: &Path) -> io::Result<Deployment> {
    const LIMIT: u64 = 128 * 1024;
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let f = File::from(fd);
    let md = f.metadata()?;
    if !md.is_file() || md.uid() != rustix::process::geteuid().as_raw() || md.mode() & 0o022 != 0 {
        return Err(bad(
            "deployment must be a regular operator-owned file not writable by group or others",
        ));
    }
    let mut bytes = Vec::new();
    f.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(bad("deployment must be at most 128 KiB"));
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| bad("deployment must be UTF-8 TOML"))?;
    toml::from_str(text).map_err(|e: toml::de::Error| {
        let at = e.span().map_or_else(String::new, |s| format!(" at byte {}", s.start));
        io::Error::new(io::ErrorKind::InvalidInput, format!("invalid deployment schema{at}; check required fields, types and unknown or duplicate keys"))
    })
}

fn leaf(path: &Path) -> io::Result<CertificateDer<'static>> {
    read_der(path, false)
        .map(Into::into)
        .map_err(|e| configuration_error(&format!("certificate {}", path.display()), e))
}

fn key(path: &Path) -> io::Result<PrivateKeyDer<'static>> {
    Ok(PrivatePkcs8KeyDer::from(read_der(path, true)?).into())
}

impl Endpoint {
    fn open(self, base: &Path) -> io::Result<Peer> {
        check_address(self.address)?;
        Ok(Peer {
            addr: self.address,
            name: ServerName::try_from(self.name).map_err(io::Error::other)?,
            incarnation: self.incarnation,
            leaf: leaf(&base.join(self.certificate))?,
        })
    }
}

struct Prepared {
    domain: Domain,
    volume: String,
    net: VoterNet,
    server: Server,
    peer_addr: SocketAddr,
    service_addr: SocketAddr,
    source: Option<frame_source::Binding>,
}

struct Validated {
    domain: Domain,
    volume: String,
    ca: CertificateDer<'static>,
    roots: RootCertStore,
    peers: [Peer; 3],
    services: [Peer; 3],
    holders: Vec<Enrollment>,
    operator: Option<CertificateDer<'static>>,
    servers: Arc<dyn ServerCertVerifier>,
    clients: Arc<dyn ClientCertVerifier>,
    saved_route: Option<SavedBlockRoute>,
}

#[derive(Clone, Copy)]
enum Validation {
    NewDeployment,
    ExistingDeployment,
}

fn validate_roster_certificate<T>(
    now: UnixTime,
    validation: Validation,
    verify: impl Fn(UnixTime) -> Result<T, rustls::Error>,
) -> Result<(), rustls::Error> {
    match verify(now) {
        Ok(_) => Ok(()),
        Err(rustls::Error::InvalidCertificate(CertificateError::ExpiredContext { not_after, .. }))
            if matches!(validation, Validation::ExistingDeployment) =>
        {
            // Retain the exact roster row, not a credential for a live session.
            // An expiry error alone does not establish its chain or purpose.
            verify(not_after).map(|_| ())
        }
        Err(error) => Err(error),
    }
}

impl Deployment {
    fn validate(self, base: &Path, validation: Validation) -> io::Result<Validated> {
        let domain = Domain {
            pool: identity(&self.seed.pool_id).map_err(bad)?,
            dataset: identity(&self.seed.dataset_id).map_err(bad)?,
            root: *self
                .seed
                .root
                .parse::<blake3::Hash>()
                .map_err(io::Error::other)?
                .as_bytes(),
            filesystem: false,
            volume_bytes: self.seed.volume_bytes,
        };
        let volume =
            crate::parser::parse_dataset_path(&self.seed.volume).map_err(io::Error::other)?;
        if domain.root == [0; 32]
            || domain.volume_bytes == 0
            || !domain
                .volume_bytes
                .is_multiple_of(VOLUME_BLOCK_BYTES as u64)
        {
            return Err(bad(
                "seed requires a nonzero root and nonzero 4 KiB aligned volume_bytes",
            ));
        }
        if self.holders.len() > 128 || !self.holders.iter().any(|h| matches!(h.role, Role::Writer))
        {
            return Err(bad(
                "deployment requires 1–128 holders including at least one writer",
            ));
        }
        let ca = leaf(&base.join(self.ca))?;
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(ca.as_ref())).map_err(io::Error::other)?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let servers =
            WebPkiServerVerifier::builder_with_provider(Arc::new(roots.clone()), provider.clone())
                .build()
                .map_err(io::Error::other)?;
        let clients =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots.clone()), provider)
                .build()
                .map_err(io::Error::other)?;
        let now = UnixTime::now();
        let mut peers = Vec::with_capacity(3);
        let mut services = Vec::with_capacity(3);
        let mut addresses = std::collections::BTreeSet::new();
        let mut pins = std::collections::BTreeSet::new();
        for (i, row) in self.voters.into_iter().enumerate() {
            if row.slot != i as u64 + 1 {
                return Err(bad("deployment must list voter slots 1, 2 and 3 in order"));
            }
            for (endpoint, role, peers, client_auth) in [
                (row.consensus, "consensus", &mut peers, true),
                (row.service, "holder service", &mut services, false),
            ] {
                let peer = endpoint.open(base)?;
                if !addresses.insert(peer.addr) || !pins.insert(public_key_pin(&peer.leaf)?) {
                    return Err(bad(
                        "deployment endpoints and all TLS public keys must be distinct",
                    ));
                }
                let check = || format!("slot {} {role} certificate", row.slot);
                validate_roster_certificate(now, validation, |time| {
                    servers.verify_server_cert(&peer.leaf, &[], &peer.name, &[], time)
                })
                .map_err(|e| configuration_error(&check(), e))?;
                if client_auth {
                    validate_roster_certificate(now, validation, |time| {
                        clients.verify_client_cert(&peer.leaf, &[], time)
                    })
                    .map_err(|e| configuration_error(&check(), e))?;
                }
                peers.push(peer);
            }
        }
        let mut entries = Vec::with_capacity(self.holders.len());
        let mut ids = std::collections::BTreeSet::new();
        for row in self.holders {
            let id = identity(&row.id).map_err(bad)?;
            let leaf = leaf(&base.join(row.certificate))?;
            if !ids.insert(id) || !pins.insert(public_key_pin(&leaf)?) {
                return Err(bad(
                    "deployment holder IDs and all TLS public keys must be distinct",
                ));
            }
            validate_roster_certificate(now, validation, |time| {
                clients.verify_client_cert(&leaf, &[], time)
            })
            .map_err(|e| configuration_error(&format!("holder {} certificate", canonical_hex(id)), e))?;
            entries.push(Enrollment {
                holder: EnrolledHolder {
                    scope: Scope {
                        pool: domain.pool,
                        dataset: domain.dataset,
                        holder: id,
                        incarnation: row.incarnation,
                    },
                    leaf,
                },
                maximum: match row.role {
                    Role::Writer => Access::Write,
                    Role::Reader => Access::Read,
                },
            });
        }
        let operator = self.operator.map(|cert| -> io::Result<_> {
            let leaf = leaf(&base.join(cert))?;
            if !pins.insert(public_key_pin(&leaf)?) {
                return Err(bad("operator TLS public key must be distinct from all other identities"));
            }
            validate_roster_certificate(now, validation, |time| {
                clients.verify_client_cert(&leaf, &[], time)
            })
            .map_err(|e| configuration_error("operator certificate", e))?;
            Ok(leaf)
        }).transpose()?;
        Ok(Validated {
            domain,
            volume,
            ca,
            roots,
            peers: peers.try_into().map_err(|_| bad("expected three voters"))?,
            services: services
                .try_into()
                .map_err(|_| bad("expected three services"))?,
            holders: entries,
            operator,
            servers,
            clients,
            saved_route: None,
        })
    }
}

fn validate(path: &Path) -> io::Result<Validated> {
    let mut deployment = validate_for(path, Validation::ExistingDeployment)?;
    if let Some((_, bytes)) = read_saved_route(&successor_path(path))? {
        let roster = deployment.block_roster()?;
        let route = SavedBlockRoute::from_bytes(&bytes, roster.seal())
            .and_then(|route| { route.validate(&roster)?; Ok(route) })
            .map_err(|e| configuration_error("saved successor route does not match the deployment", e))?;
        deployment.saved_route = Some(route);
    }
    Ok(deployment)
}

fn successor_path(deployment: &Path) -> PathBuf {
    let mut name = deployment.as_os_str().to_os_string();
    name.push(".successor");
    PathBuf::from(name)
}

fn read_saved_route(path: &Path) -> io::Result<Option<(File, Vec<u8>)>> {
    let file = match open(path, OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let md = file.metadata()?;
    if !md.is_file() || md.uid() != rustix::process::geteuid().as_raw() || md.mode() & 0o022 != 0 {
        return Err(bad("successor route must be an operator-owned regular file not writable by group or others"));
    }
    let mut bytes = Vec::new();
    (&file).take(SavedBlockRoute::MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > SavedBlockRoute::MAX_BYTES {
        return Err(bad("saved successor route is too large"));
    }
    Ok(Some((file, bytes)))
}

#[cfg(target_os = "linux")]
fn save_route(path: &Path, route: &SavedBlockRoute) -> io::Result<()> {
    use super::volume_bundle::{pinned_path, private_dir};
    use std::io::Write;
    let (parent, name) = path.parent().zip(path.file_name()).filter(|_| path.is_absolute())
        .ok_or_else(|| bad("saving a successor route requires an absolute deployment path"))?;
    let parent = private_dir(parent)?;
    let dir = pinned_path(&parent);
    let path = dir.join(name);
    let expected = route.to_bytes();
    // A lost receipt or failed parent sync may leave the exact name in
    // place. Confirm it from the pinned directory, without rewriting it.
    let confirm_existing = || -> io::Result<bool> {
        let Some((file, bytes)) = read_saved_route(&path)? else {
            return Ok(false);
        };
        if bytes != expected {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "saved successor route differs from the published route",
            ));
        }
        file.sync_all()?;
        Ok(true)
    };
    if !confirm_existing()? {
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.write_all(&expected)?;
        file.as_file().sync_all()?;
        if let Err(e) = file.persist_noclobber(&path) {
            if e.error.kind() != io::ErrorKind::AlreadyExists || !confirm_existing()? {
                return Err(e.error);
            }
        }
    }
    parent.sync_all().map_err(|e| configuration_error(
        "successor route was named but parent sync failed; inspect it before retrying", e))
}

fn validate_for(path: &Path, validation: Validation) -> io::Result<Validated> {
    let base = path
        .parent()
        .ok_or_else(|| bad("missing deployment directory"))?;
    load(path)?.validate(base, validation)
}

struct LocalReissues {
    consensus: Option<CertificateDer<'static>>,
    service: Option<CertificateDer<'static>>,
}

impl Validated {
    fn credential_dates(&self, now: time::OffsetDateTime, slot: u64, local: &LocalReissues) -> io::Result<String> {
        use std::fmt::Write as _;
        use time::format_description::well_known::Rfc3339;
        use x509_parser::prelude::{FromDer, X509Certificate};

        let mut dates = String::new();
        let mut date = |label: &str, leaf: &CertificateDer<'_>| -> io::Result<()> {
            let (remaining, cert) = X509Certificate::from_der(leaf.as_ref())
                .map_err(|e| configuration_error(label, e))?;
            if !remaining.is_empty() {
                return Err(configuration_error(label, "trailing certificate data"));
            }
            let expiry = cert.validity().not_after.to_datetime();
            let expired = if now.unix_timestamp() > expiry.unix_timestamp() {
                " (expired)"
            } else {
                ""
            };
            let expiry = expiry.format(&Rfc3339).map_err(|e| configuration_error(label, e))?;
            writeln!(dates, "  {label}: expires {expiry}{expired}").expect("writing to String");
            Ok(())
        };
        date("CA", &self.ca)?;
        for (i, (peer, service)) in self.peers.iter().zip(&self.services).enumerate() {
            date(&format!("slot {} consensus", i + 1), &peer.leaf)?;
            date(&format!("slot {} holder service", i + 1), &service.leaf)?;
        }
        if let Some(leaf) = &local.consensus {
            date(&format!("slot {slot} local consensus reissue"), leaf)?;
        }
        if let Some(leaf) = &local.service {
            date(&format!("slot {slot} local holder service reissue"), leaf)?;
        }
        for row in &self.holders {
            date(&format!("holder {}", canonical_hex(row.holder.scope.holder)), &row.holder.leaf)?;
        }
        if let Some(operator) = &self.operator {
            date("operator", operator)?;
        }
        Ok(dates)
    }

    fn block_roster(&self) -> io::Result<tidefs_pool_log::BlockRoster> {
        tidefs_pool_log::BlockRoster::new(
            self.domain.clone(), self.peers.clone(), self.services.clone(), self.holders.clone(),
            self.operator.clone(),
        )
    }

    fn prepare(self, args: &Args, reissues: LocalReissues) -> io::Result<Prepared> {
        let local = (args.slot - 1) as usize;
        let now = UnixTime::now();
        let peer = &self.peers[local];
        if reissues.consensus.as_ref().is_none_or(|leaf| leaf == &peer.leaf) {
            self.servers.verify_server_cert(&peer.leaf, &[], &peer.name, &[], now)
                .map_err(|e| configuration_error("local consensus certificate", e))?;
            self.clients.verify_client_cert(&peer.leaf, &[], now)
                .map_err(|e| configuration_error("local consensus certificate", e))?;
        }
        let service = &self.services[local];
        if reissues.service.as_ref().is_none_or(|leaf| leaf == &service.leaf) {
            self.servers.verify_server_cert(&service.leaf, &[], &service.name, &[], now)
                .map_err(|e| configuration_error("local holder service certificate", e))?;
        }
        let roster = self.block_roster()?;
        let source = match args.frame_source_config.as_deref() {
            Some(path) => self.frame_source(path, now, args)?,
            None => None,
        };
        let Self {
            domain,
            volume,
            roots,
            peers,
            services,
            ..
        } = self;
        let peer_addr = peers[local].addr;
        let peer_leaf = reissues.consensus.unwrap_or_else(|| peers[local].leaf.clone());
        let service = &services[local];
        let net = VoterNet::for_block(
            &roster,
            args.slot,
            roots.clone(),
            vec![peer_leaf],
            key(&args.private_key)?,
            args.promoted_consensus_original.as_deref().map(leaf).transpose()?,
        )
        .map_err(|e| configuration_error("local consensus identity", e))?;
        let server = Server::for_block(
            roster,
            net.clone(),
            args.slot,
            roots,
            vec![reissues.service.unwrap_or_else(|| service.leaf.clone())],
            key(&args.holder_service_key)?,
        )
        .map_err(|e| configuration_error("local holder service identity", e))?;
        Ok(Prepared {
            domain,
            volume,
            net,
            server,
            peer_addr,
            service_addr: service.addr,
            source,
        })
    }

    fn frame_source(
        &self,
        path: &Path,
        now: UnixTime,
        args: &Args,
    ) -> io::Result<Option<frame_source::Binding>> {
        use x509_parser::prelude::{FromDer, X509Certificate};

        let route: SourceRoute = serde_json::from_slice(&read_der(path, true)?)?;
        let (source, sink) = self.reader_rows(&route.source, &route.sink)?;
        // The source is also a TLS server. Its peer checks the name during
        // the handshake; this route does not supply that peer's name pin.
        let Ok(([], leaf)) = X509Certificate::from_der(source.holder.leaf.as_ref()) else {
            return Err(bad("invalid frame source certificate"));
        };
        if !leaf.extended_key_usage().is_ok_and(|usage| usage.is_some_and(|ext| ext.value.server_auth)) {
            return Err(bad("frame source certificate must allow TLS server authentication"));
        }
        let mut expired = None;
        for (role, enrolled) in [("source", source), ("sink", sink)] {
            let verify = |time| self.clients.verify_client_cert(&enrolled.holder.leaf, &[], time);
            let label = format!("frame {role} certificate");
            if let Err(error) = verify(now) {
                // An expiry error is not proof of chain or purpose. Recheck
                // the sealed leaf at its last valid second before disabling
                // the optional route. Strict commands report the actual error.
                match error {
                    rustls::Error::InvalidCertificate(CertificateError::ExpiredContext { not_after, .. })
                        if !args.check && !args.create => {
                            verify(not_after).map_err(|error| configuration_error(&label, error))?;
                            expired = Some(label);
                        }
                    error => return Err(configuration_error(&label, error)),
                }
            }
        }
        let id = self.holder_key(source, &route.private_key)?;
        let owner = self.holder_owner(id, route.state_dir)?;
        let state = owner.check_state_dir();
        let binding = frame_source::Binding::new(
            owner,
            sink.holder.scope,
            sink.holder.leaf.clone(),
            route.listen,
            route.local_gid,
            route.sink_gid,
        )?;
        // Validate the route even if its local state cannot be opened. Skip
        // only an absent directory on reopen, not invalid path or permissions.
        if let Err(e) = state {
            if e.kind() != io::ErrorKind::NotFound || args.check || args.create {
                return Err(configuration_error("local holder identity or state", e));
            }
            cluster_message(format_args!(
                "cluster voter {}: optional frame source disabled: missing holder state directory; no grant returned",
                args.slot
            ));
            return Ok(None);
        }
        if let Some(label) = expired {
            cluster_message(format_args!(
                "cluster voter {}: optional frame source disabled: {label} expired; no grant returned",
                args.slot
            ));
            return Ok(None);
        }
        Ok(Some(binding))
    }
}

struct HolderIdentity {
    scope: Scope,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

impl Validated {
    fn enrollment(&self, id: &str, role: Access) -> io::Result<&Enrollment> {
        let enrollment = self.enrolled(id)?;
        if enrollment.maximum != role {
            return Err(bad(match role {
                Access::Read => "the selected holder is not enrolled as a reader",
                Access::Write => "the selected holder is not enrolled as a writer",
            }));
        }
        Ok(enrollment)
    }

    fn enrolled(&self, id: &str) -> io::Result<&Enrollment> {
        let id = identity(id).map_err(bad)?;
        self.holders
            .iter()
            .find(|row| row.holder.scope.holder == id)
            .ok_or_else(|| bad("holder ID is absent from the deployment"))
    }

    #[cfg(feature = "block-volume")]
    fn holder(&self, id: &str, private_key: &Path, role: Access) -> io::Result<HolderIdentity> {
        let enrollment = self.enrollment(id, role)?;
        self.holder_identity(enrollment, private_key)
    }

    fn check_live_holder(&self, enrollment: &Enrollment) -> io::Result<()> {
        self.clients
            .verify_client_cert(&enrollment.holder.leaf, &[], UnixTime::now())
            .map(|_| ())
            .map_err(|e| configuration_error("selected holder certificate", e))
    }

    fn check_live_frame_source(&self, enrollment: &Enrollment, name: &str) -> io::Result<()> {
        let server_name = ServerName::try_from(name).map_err(io::Error::other)?;
        self.servers
            .verify_server_cert(&enrollment.holder.leaf, &[], &server_name, &[], UnixTime::now())
            .map(|_| ())
            .map_err(|e| configuration_error(&format!("frame source certificate for {name}"), e))
    }

    fn holder_identity(&self, enrollment: &Enrollment, private_key: &Path) -> io::Result<HolderIdentity> {
        self.check_live_holder(enrollment)?;
        self.holder_key(enrollment, private_key)
    }

    fn holder_key(&self, enrollment: &Enrollment, private_key: &Path) -> io::Result<HolderIdentity> {
        self.holder_key_for_leaf(enrollment, enrollment.holder.leaf.clone(), private_key)
    }

    fn recovery_holder_identity(
        &self,
        enrollment: &Enrollment,
        private_key: &Path,
        reissued: Option<&Path>,
    ) -> io::Result<HolderIdentity> {
        let Some(path) = reissued else { return self.holder_identity(enrollment, private_key) };
        let selected = leaf(path)?;
        self.clients.verify_client_cert(&selected, &[], UnixTime::now())
            .map_err(|e| configuration_error("selected holder certificate", e))?;
        if !matches_client_reissue(&enrollment.holder.leaf, &selected) {
            return Err(bad("selected holder certificate does not match the enrolled holder identity"));
        }
        self.holder_key_for_leaf(enrollment, selected, private_key)
    }

    fn holder_key_for_leaf(
        &self,
        enrollment: &Enrollment,
        selected: CertificateDer<'static>,
        private_key: &Path,
    ) -> io::Result<HolderIdentity> {
        let private_key = key(private_key)?;
        let chain = vec![selected];
        let provider = rustls::crypto::ring::default_provider();
        rustls::sign::CertifiedKey::from_der(chain.clone(), private_key.clone_key(), &provider)
            .and_then(|cert| cert.keys_match())
            .map_err(|e| configuration_error(
                "local holder private key does not match the enrolled certificate", e,
            ))?;
        Ok(HolderIdentity {
            scope: enrollment.holder.scope,
            chain,
            key: private_key,
        })
    }

    #[cfg(feature = "block-volume")]
    fn reader_pair(
        &self,
        local: &str,
        private_key: &Path,
        remote: &str,
        remote_name: &str,
    ) -> io::Result<(HolderIdentity, Scope)> {
        let (local, remote) = self.reader_rows(local, remote)?;
        let local = self.holder_identity(local, private_key)?;
        self.check_live_holder(remote)?;
        self.check_live_frame_source(remote, remote_name)?;
        Ok((local, remote.holder.scope))
    }

    fn reader_rows(&self, local: &str, remote: &str) -> io::Result<(&Enrollment, &Enrollment)> {
        let local = self.enrollment(local, Access::Read)?;
        let remote = self.enrollment(remote, Access::Read)?;
        if local.holder.scope == remote.holder.scope {
            return Err(bad("expected distinct reader and source holders"));
        }
        Ok((local, remote))
    }

    fn client(&self, chain: Vec<CertificateDer<'static>>, key: PrivateKeyDer<'static>) -> io::Result<Client> {
        Client::new(self.domain.clone(), self.services.clone(), self.roots.clone(), chain, key)
            .map(|client| client.with_saved_block_route(self.saved_route.clone()))
    }

    fn owner(
        &self,
        id: HolderIdentity,
        state_dir: PathBuf,
    ) -> io::Result<crate::commands::quorum_holder::Owner> {
        let owner = self.holder_owner(id, state_dir)?;
        owner.check_state_dir().map_err(|e| configuration_error("local holder identity or state", e))?;
        Ok(owner)
    }

    fn holder_owner(
        &self,
        id: HolderIdentity,
        state_dir: PathBuf,
    ) -> io::Result<crate::commands::quorum_holder::Owner> {
        Ok(crate::commands::quorum_holder::Owner::new(
            self.block_roster()?.seal(),
            id.scope,
            self.client(id.chain.clone(), id.key.clone_key())?,
            self.roots.clone(),
            id.chain,
            id.key,
            state_dir,
        ))
    }
}

#[cfg(feature = "block-volume")]
impl HolderArgs {
    pub(in crate::commands) fn prepare_writer(
        self,
    ) -> io::Result<(crate::commands::quorum_holder::Owner, PathBuf)> {
        Ok((self.owner.prepare_writer()?, self.socket))
    }

    pub(in crate::commands) fn prepare_reader(
        self,
        source: &str,
        source_name: &str,
    ) -> io::Result<(crate::commands::quorum_holder::Owner, PathBuf, Scope)> {
        let deployment = validate(&self.owner.identity.deployment)?;
        let (id, source) = deployment.reader_pair(
            &self.owner.identity.holder,
            &self.owner.identity.private_key,
            source,
            source_name,
        )?;
        Ok((deployment.owner(id, self.owner.state_dir)?, self.socket, source))
    }
}

#[cfg(feature = "block-volume")]
impl BlockOwnerArgs {
    pub(in crate::commands) fn prepare_writer(self) -> io::Result<crate::commands::quorum_holder::Owner> {
        let deployment = validate(&self.identity.deployment)?;
        let id = deployment.holder(&self.identity.holder, &self.identity.private_key, Access::Write)?;
        deployment.owner(id, self.state_dir)
    }
}

fn write_volume_status(
    context: &str,
    write: impl FnOnce(&mut io::StdoutLock<'_>) -> io::Result<()>,
) -> io::Result<()> {
    use std::io::Write;

    let mut out = io::stdout().lock();
    write(&mut out)
        .and_then(|()| out.flush())
        .map_err(|error| io::Error::other(format!("{context}: {error}")))
}

pub(in crate::commands::cluster) fn status(args: StatusArgs) -> io::Result<bool> {
    use std::io::Write;

    let deploy = validate(&args.deployment)?;
    let pool = canonical_hex(deploy.domain.pool);
    let dataset = canonical_hex(deploy.domain.dataset);
    let roster = deploy.block_roster()?.seal();
    let (client, writer) = if args.operator {
        (deploy.operator_client(&args.private_key, args.operator_certificate.as_deref())?, None)
    } else {
        let holder = args.holder.as_deref()
            .ok_or_else(|| bad("select an enrolled writer or --operator"))?;
        let enrollment = deploy.enrollment(holder, Access::Write)?;
        let HolderIdentity { scope, chain, key } = deploy.recovery_holder_identity(
            enrollment, &args.private_key, args.holder_certificate.as_deref(),
        )?;
        (
            deploy.client(chain, key)?,
            Some(scope),
        )
    };
    let client = Arc::new(client);
    let observed = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            // Probe independently so an unreachable route does not delay a healthy
            // response. Never treat a negative transport result as an empty grant set.
            if let Some(scope) = writer {
                client.discover_block_service(scope, roster).await;
            } else {
                client.discover_block_operator(roster).await;
            }
            let mut probes = tokio::task::JoinSet::new();
            for slot in client.route_slots(1).expect("valid first slot") {
                let client = Arc::clone(&client);
                probes.spawn(async move {
                    match writer {
                        Some(scope) => client.volume_reservations(slot, scope, roster).await,
                        None => client.operator_volume_reservations(slot, roster).await,
                    }
                    .map(|view| (slot, view))
                });
            }
            while let Some(result) = probes.join_next().await {
                if let Ok(Ok(view)) = result {
                    return Some(view);
                }
            }
            None
        });
    let Some((slot, view)) = observed else {
        if args.json {
            write_volume_status(
                "no quorum-confirmed reservation view; could not deliver unknown status to stdout",
                |out| writeln!(out, "{}", serde_json::json!({"pool_id": pool, "dataset_id": dataset,
                    "status": "unknown", "reason": "no quorum-confirmed reservation view"})),
            )?;
        } else {
            cluster_message(format_args!("Volume {pool}/{dataset}: unknown; no quorum-confirmed reservation view. Check voter reachability, deployment identities and majority health."));
        }
        return Ok(false);
    };
    let ticket = view.own_pending_writer_ticket;
    let view = view.grants;
    let mode = |value| {
        if value == Access::Write {
            "write"
        } else {
            "read"
        }
    };
    write_volume_status("could not deliver quorum-confirmed reservation view to stdout", |out| {
        if args.json {
            let grants: Vec<_> = view.blockers.iter().map(|g| serde_json::json!({
                "holder": canonical_hex(g.holder), "incarnation": g.incarnation, "serial": g.serial,
                "mode": mode(g.mode), "recall_requested": g.recall_requested,
            })).collect();
            let mut report = serde_json::json!({"pool_id": pool, "dataset_id": dataset,
                "status": "confirmed", "source": "quorum", "voter_slot": slot,
                "roster_seal": blake3::Hash::from_bytes(roster).to_hex().to_string(),
                "applied_index": view.applied_index, "grants": grants});
            if writer.is_some() {
                report["own_pending_writer_ticket"] = serde_json::json!(ticket);
            }
            writeln!(out, "{report}")
        } else {
            writeln!(out,
                "Volume {pool}/{dataset}: quorum confirmed by voter {slot} at applied index {}",
                view.applied_index
            )?;
            if view.blockers.is_empty() {
                writeln!(out, "No committed grants.")?;
            }
            for g in view.blockers {
                writeln!(out,
                    "{} grant {}: holder {} incarnation {}, recall {}",
                    mode(g.mode),
                    g.serial,
                    canonical_hex(g.holder),
                    g.incarnation,
                    if g.recall_requested {
                        "requested"
                    } else {
                        "not requested"
                    }
                )?;
            }
            if let Some(ticket) = ticket {
                writeln!(out, "Your pending writer ticket: {ticket}")?;
            }
            writeln!(out, "Reservation status only; not device liveness or fencing evidence.")
        }
    })?;
    Ok(true)
}

#[cfg(feature = "block-volume")]
pub(in crate::commands::cluster) fn recall(args: RecallArgs) -> io::Result<bool> {
    use crate::commands::quorum_holder::route;
    use std::io::Write;

    let _local = crate::commands::authz::require_local_only("cluster volume-recall");
    let deploy = validate(&args.identity.deployment)?;
    let enrollment = deploy.enrolled(&args.identity.holder)?;
    let HolderIdentity { scope, chain, key } = deploy.holder_identity(enrollment, &args.identity.private_key)?;
    let roster = deploy.block_roster()?.seal();
    let client = deploy.client(chain, key)?;
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            client.discover_block_service(scope, roster).await;
            route(&client, 1, async |slot| client.request_block_recall(slot, scope, args.grant).await).await
        });
    let holder = canonical_hex(scope.holder);
    let inc = scope.incarnation;
    let grant = args.grant;
    match result {
        Ok((slot, index)) => {
            let receipt = format!("recall confirmed: holder {holder} incarnation {inc} grant {grant} marked at index {index} (voter {slot}); return and fencing not confirmed");
            let mut out = io::stdout().lock();
            writeln!(out, "{receipt}")
                .and_then(|()| out.flush())
                .map_err(|error| io::Error::other(format!(
                    "{receipt}; could not deliver recall receipt to stdout: {error}; verify status and holder drain before handoff"
                )))?;
            Ok(true)
        }
        Err(e) => {
            eprintln!("recall unconfirmed: holder {holder} incarnation {inc} grant {grant}: {e}; verify status and holder drain before handoff");
            Ok(false)
        }
    }
}

#[cfg(feature = "block-volume")]
pub(in crate::commands::cluster) fn cancel_writer_ticket(args: CancelWriterTicketArgs) -> io::Result<i32> {
    use crate::commands::quorum_holder::route;
    use std::io::Write;

    let _local = crate::commands::authz::require_local_only("cluster volume-cancel-writer-ticket");
    let deploy = validate(&args.identity.deployment)?;
    let enrollment = deploy.enrollment(&args.identity.holder, Access::Write)?;
    let HolderIdentity { scope, chain, key } = deploy.recovery_holder_identity(
        enrollment, &args.identity.private_key, args.holder_certificate.as_deref(),
    )?;
    let roster = deploy.block_roster()?.seal();
    let client = deploy.client(chain, key)?;
    let ticket = args.ticket;
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            client.discover_block_service(scope, roster).await;
            route(&client, 1, async |slot| {
                client.cancel_block_writer_ticket(slot, scope, roster, ticket).await
            }).await
        });
    let holder = canonical_hex(scope.holder);
    let inc = scope.incarnation;
    Ok(match result {
        Ok((slot, true)) => {
            let receipt = format!("writer ticket {ticket} cancellation confirmed: holder {holder} incarnation {inc} (voter {slot}); no grant returned");
            let mut out = io::stdout().lock();
            writeln!(out, "{receipt}")
                .and_then(|()| out.flush())
                .map_err(|error| io::Error::other(format!(
                    "{receipt}; could not deliver cancellation receipt to stdout: {error}; retry with the same ticket and enrolled identity"
                )))?;
            0
        }
        Ok((_, false)) => {
            eprintln!("writer ticket {ticket} cancellation refused: no matching pending ticket or cancellation receipt for holder {holder} incarnation {inc}; no grant returned");
            3
        }
        Err(e) => {
            eprintln!("writer ticket {ticket} cancellation unconfirmed: holder {holder} incarnation {inc}: {e}; retry the same ticket after restoring a quorum");
            2
        }
    })
}

#[cfg(feature = "block-volume")]
pub(in crate::commands::cluster) fn retire_holder(args: RetireHolderArgs) -> io::Result<i32> {
    use crate::commands::quorum_holder::route;
    use std::io::Write;
    use tidefs_pool_log::write_rpc::Retirement;

    let _local = crate::commands::authz::require_local_only("cluster volume-retire-holder");
    let deploy = validate(&args.identity.deployment)?;
    let enrollment = deploy.enrolled(&args.identity.holder)?;
    let HolderIdentity { scope, chain, key } = deploy.holder_identity(enrollment, &args.identity.private_key)?;
    let roster = deploy.block_roster()?.seal();
    let client = deploy.client(chain, key)?;
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            client.discover_block_service(scope, roster).await;
            route(&client, 1, async |slot| client.retire_block_holder(slot, scope, roster).await).await
        });
    let holder = canonical_hex(scope.holder);
    let inc = scope.incarnation;
    Ok(match result {
        Ok((slot, Retirement::Retired(index))) => {
            let receipt = format!("retirement confirmed: holder {holder} incarnation {inc} retired at index {index} (voter {slot})");
            let mut out = io::stdout().lock();
            writeln!(out, "{receipt}")
                .and_then(|()| out.flush())
                .map_err(|error| io::Error::other(format!(
                    "{receipt}; could not deliver retirement receipt to stdout: {error}; retry with the same enrolled identity"
                )))?;
            0
        }
        Ok((_, Retirement::Busy)) => {
            eprintln!("retirement refused: holder {holder} incarnation {inc} still has a grant or queued writer; drain and return the grant or cancel the exact pending writer ticket first");
            3
        }
        Err(e) => {
            eprintln!("retirement unconfirmed: holder {holder} incarnation {inc}: {e}; retry the same identity after restoring a quorum");
            2
        }
    })
}

#[cfg(feature = "block-volume")]
pub(in crate::commands::cluster) fn recover_return(args: RecoverReturnArgs) -> io::Result<bool> {
    use crate::commands::quorum_holder::{replay_return, report_return};

    let _local = crate::commands::authz::require_local_only("cluster volume-recover-return");
    let deploy = validate(&args.identity.deployment)?;
    let enrollment = deploy.enrolled(&args.identity.holder)?;
    let id = deploy.recovery_holder_identity(
        enrollment, &args.identity.private_key, args.holder_certificate.as_deref(),
    )?;
    let roster = deploy.block_roster()?.seal();
    let scope = id.scope;
    let owner = deploy.owner(id, args.state_dir)?;
    #[cfg(target_os = "linux")]
    if args.unused_ublk || args.rebooted_ublk {
        use tidefs_delegation_rpc::UblkRecovery;
        let boot = args.rebooted_ublk.then(crate::commands::quorum_holder::ublk_boot_id).transpose()?;
        let mode = boot.as_ref().map_or(UblkRecovery::Unused, UblkRecovery::Rebooted);
        let (client, stopped) = owner.recover_stopped_ublk(args.grant, mode)?;
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        rt.block_on(client.discover_block_service(scope, roster));
        let permit = if let Some(permit) = stopped.saved_return()? {
            permit
        } else {
            let result = rt.block_on(crate::commands::quorum_holder::route(&client, 1, async |slot| {
                client.recall_stopped_ublk(slot, &stopped).await
            }));
            let (_, recall) = match result {
                Ok(recall) => recall,
                Err(error) => {
                    cluster_message(format_args!("grant {}: recall unconfirmed: {error}; keep the original writer state", args.grant));
                    return Ok(false);
                }
            };
            stopped.checkpoint_recall(recall)?
        };
        return report_return(scope, args.grant, rt.block_on(replay_return(&client, permit)));
    }
    let (client, permit) = owner.recover_return(args.grant, enrollment.holder.leaf.clone())?;
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            client.discover_block_service(scope, roster).await;
            replay_return(&client, permit).await
        });
    report_return(scope, args.grant, result)
}

impl Validated {
    fn learner(&self, args: &CandidateArgs, roster: &BlockRoster) -> io::Result<(BlockLearner, CertificateDer<'static>)> {
        check_address(args.address)?;
        let cert = leaf(&args.certificate)?;
        let candidate = BlockLearner::verified(args.address, args.name.clone(), &cert, roster, Arc::new(self.roots.clone()))
            .map_err(|e| configuration_error("learner consensus identity", e))?;
        Ok((candidate, cert))
    }

    fn operator_client(&self, private_key: &Path, reissued: Option<&Path>) -> io::Result<Client> {
        let enrolled = self.operator.as_ref().ok_or_else(|| bad("no operator enrolled in this deployment"))?;
        let selected = match reissued {
            Some(path) => leaf(path)?,
            None => enrolled.clone(),
        };
        self.clients.verify_client_cert(&selected, &[], UnixTime::now())
            .map_err(|e| configuration_error("selected operator certificate", e))?;
        if !matches_client_reissue(enrolled, &selected) {
            return Err(bad("selected operator certificate does not match the enrolled operator identity"));
        }
        self.client(vec![selected], key(private_key)?)
            .map_err(|e| configuration_error("invalid local operator certificate or private key does not match", e))
    }
}

fn write_learner_response(response: std::fmt::Arguments<'_>, what: &str, recovery: &str) -> io::Result<()> {
    use std::io::Write;
    let mut out = io::stdout().lock();
    writeln!(out, "{response}").and_then(|()| out.flush()).map_err(|error| io::Error::other(format!(
        "{response}; could not deliver {what} to stdout: {error}; {recovery}"
    )))
}

pub(in crate::commands::cluster) fn learner(args: LearnerArgs) -> io::Result<i32> {
    use crate::commands::{authz::require_local_only, quorum_holder::route};
    use tidefs_pool_log::write_rpc::LearnerAdmission;

    let _local = require_local_only("cluster volume-learner");
    let deploy = validate_for(&args.deployment, Validation::ExistingDeployment)?;
    let roster = deploy.block_roster()?;
    let seal = roster.seal();
    match args.operation {
        #[cfg(target_os = "linux")]
        LearnerCommand::SaveRoute { identity } => {
            let client = deploy.operator_client(&identity.private_key, identity.operator_certificate.as_deref())?;
            let route = tokio::runtime::Builder::new_current_thread().enable_all().build()?
                .block_on(client.export_block_route(seal))?;
            route.validate(&roster)?;
            let path = successor_path(&args.deployment);
            save_route(&path, &route)?;
            write_learner_response(
                format_args!("saved successor route {}; live quorum still required", path.display()),
                "saved route receipt",
                "keep the file; restore stdout and rerun save-route to verify the exact route",
            )?;
            Ok(0)
        }
        LearnerCommand::Admit { candidate, identity } => {
            let (candidate, cert) = deploy.learner(&candidate, &roster)?;
            let client = deploy.operator_client(&identity.private_key, identity.operator_certificate.as_deref())?;
            let result = tokio::runtime::Builder::new_current_thread().enable_all().build()?
                .block_on(route(&client, 1, async |slot| client.admit_block_learner(slot, seal, &candidate, &cert).await));
            Ok(match result {
                Ok((slot, LearnerAdmission::Admitted(index))) => {
                    write_learner_response(
                        format_args!("learner admitted: slot=4 admission={index} voter={slot}; not a vote or readiness confirmation"),
                        "learner admission",
                        "restore stdout and retry the exact candidate",
                    )?;
                    0
                }
                Ok((_, LearnerAdmission::Occupied)) => {
                    eprintln!("learner refused: slot 4 already has a different identity or route");
                    3
                }
                Err(e) => {
                    eprintln!("learner admission unconfirmed: {e}; restore the original quorum and retry the exact candidate");
                    2
                }
            })
        }
        LearnerCommand::Confirm { hold, identity } => {
            let client = deploy.operator_client(&identity.private_key, identity.operator_certificate.as_deref())?;
            let result = tokio::runtime::Builder::new_current_thread().enable_all().build()?
                .block_on(route(&client, 1, async |slot| client.confirm_block_learner(slot, seal, hold).await));
            Ok(match result {
                Ok((slot, Some(view))) => {
                    write_learner_response(
                        format_args!("learner ready: slot=4 hold={} admission={} term={} applied={} root={} voter={slot}; observation only",
                            view.hold, view.admission, view.term, view.index, blake3::Hash::from_bytes(view.root)),
                        "learner readiness",
                        "restore stdout and confirm the exact hold again before preparing replacement",
                    )?;
                    0
                }
                Ok((_, None)) => {
                    eprintln!("learner readiness unconfirmed: no matching held frontier; check maintenance hold and learner catch-up");
                    2
                }
                Err(e) => {
                    eprintln!("learner readiness unconfirmed: {e}; check original quorum, learner and exact hold");
                    2
                }
            })
        }
        LearnerCommand::Replace { candidate, service, retire_slot, hold, admission, term, applied, root, identity } => {
            check_address(candidate.address)?;
            let cert = leaf(&candidate.certificate)?;
            let candidate = BlockLearner::new(candidate.address, candidate.name, *blake3::hash(cert.as_ref()).as_bytes())?;
            let ready = LearnerFrontier { admission, hold, term, index: applied, root: *root.as_bytes() };
            let plan = Replacement::request(retire_slot, ready, service.service_address, service.service_name,
                leaf(&service.service_certificate)?, candidate)?;
            let client = deploy.operator_client(&identity.private_key, identity.operator_certificate.as_deref())?;
            let result = tokio::runtime::Builder::new_current_thread().enable_all().build()?
                .block_on(route(&client, 1, async |slot| client.replace_block_voter(slot, seal, &plan).await));
            Ok(match result {
                Ok((slot, Some(index))) => {
                    use std::io::Write;
                    let receipt = format!("voter replacement committed: retired={retire_slot} incoming=4 intent={index} reported_by={slot}; receipt only, check live maintenance status before resuming hold={hold}");
                    let mut out = io::stdout().lock();
                    writeln!(out, "{receipt}")
                        .and_then(|()| out.flush())
                        .map_err(|error| io::Error::other(format!(
                            "{receipt}; could not deliver voter replacement receipt to stdout: {error}"
                        )))?;
                    0
                }
                Ok((_, None)) => {
                    eprintln!("voter replacement refused: conflicting intent or expired readiness receipt; check the exact hold and saved operands");
                    3
                }
                Err(e) => {
                    eprintln!("voter replacement unconfirmed: {e}; restore the missing quorum and retry the exact saved operands without resuming");
                    2
                }
            })
        }
        LearnerCommand::Serve { candidate, private_key, consensus_certificate_reissue, service, state_dir, devices, create, rebuild_member } => {
            check_address(candidate.address)?;
            let original = leaf(&candidate.certificate)?;
            check_directory(&state_dir, create)?;
            if devices.iter().any(|p| !p.is_absolute()) {
                return Err(bad("learner devices must be absolute local paths"));
            }
            if let Some(expected) = rebuild_member {
                let binding = BlockMemberRebuild::learner(
                    &roster, candidate.address, candidate.name, &original, key(&private_key)?, deploy.roots,
                ).map_err(|e| configuration_error("original learner rebuild identity", e))?;
                rebuild_member_offline(&state_dir, &devices, deploy.volume, binding, expected)?;
                return Ok(0);
            }
            let consensus_key_pin = public_key_pin(&original)?;
            let net = VoterNet::for_block_learner(&roster, candidate.address, candidate.name, deploy.roots.clone(), original,
                consensus_certificate_reissue.as_deref().map(leaf).transpose()?, key(&private_key)?)
                .map_err(|e| configuration_error("local learner identity", e))?;
            let holders = if let Some(addr) = service.service_address {
                let svc = leaf(&service.service_certificate.expect("checked certificate argument"))?;
                if addr == candidate.address || public_key_pin(&svc)? == consensus_key_pin {
                    return Err(bad("replacement service needs a separate route and key"));
                }
                let server = Server::for_replacement(roster, net.clone(), addr,
                    service.service_name.expect("checked service name"), deploy.roots,
                    svc, service.service_certificate_reissue.as_deref().map(leaf).transpose()?,
                    key(&service.service_private_key.expect("checked service key"))?)
                    .map_err(|e| configuration_error("local replacement holder-service identity", e))?;
                Some((addr, server))
            } else { None };
            let metadata_dir = state_dir.parent().expect("checked state parent");
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?
                .block_on(async {
                    let listener = TcpListener::bind(candidate.address).await?;
                    let holders = if let Some((addr, server)) = holders {
                        Some((TcpListener::bind(addr).await?, server))
                    } else { None };
                    let pool_id = deploy.domain.pool;
                    let mut owner = tidefs_pool_import::pool_import_owned_for_fixed_roster(&devices, Path::new(IMPORT_DIR), pool_id)
                        .map_err(|e| configuration_error("claim learner Pool", e))?;
                    let result = async {
                        let v = Voter::open_canonical(&state_dir, deploy.domain, 4, net.clone(), |read_only| {
                            if !read_only {
                                owner.activate_admitted_labels().map_err(|e| io::Error::other(format!("activate learner Pool labels: {e}")))?;
                            }
                            open_pool(metadata_dir, &devices, pool_id, &owner, read_only)
                        }, deploy.volume, create, holders.as_ref().map(|(_, server)| server)).await?;
                        let journal = v.volume_journal_id().ok_or_else(|| bad("missing learner journal ID"))?;
                        eprintln!("cluster learner 4: journal ID {}", blake3::Hash::from_bytes(journal));
                        serve_voter(4, net, listener, holders, v, None).await
                    }.await;
                    let released = export(owner);
                    result.and(released)
                })?;
            Ok(0)
        }
    }
}

pub(in crate::commands::cluster) fn maintenance(args: MaintenanceArgs) -> io::Result<i32> {
    use crate::commands::{authz::require_local_only, quorum_holder::route};
    use std::io::Write;
    use tidefs_pool_log::write_rpc::{MaintenanceOp, MaintenanceReply, ReplacementStatus};

    let _local = require_local_only("cluster volume-maintenance");
    let deploy = validate(&args.deployment)?;
    let seal = deploy.block_roster()?.seal();
    let client = deploy.operator_client(&args.identity.private_key, args.identity.operator_certificate.as_deref())?;
    let op = match args.operation {
        MaintenanceCommand::Status => MaintenanceOp::Status,
        MaintenanceCommand::Enter { revision } => MaintenanceOp::Enter(revision),
        MaintenanceCommand::Resume { hold } => MaintenanceOp::Resume(hold),
    };
    let result = tokio::runtime::Builder::new_current_thread().enable_all().build()?
        .block_on(async {
            client.discover_block_operator(seal).await;
            route(&client, 1, async |slot| client.volume_maintenance(slot, seal, op).await).await
        });
    let response = match result {
        Ok((slot, MaintenanceReply::Status(index, state, replacement))) => {
            let hold = state.hold.map_or_else(|| "none".into(), |h| h.to_string());
            let replacement = match replacement {
                ReplacementStatus::Original => "replacement=none".into(),
                ReplacementStatus::Prepared { intent, retired } => format!("replacement=prepared intent={intent} retire_slot={retired} incoming=4"),
                ReplacementStatus::Joint { intent, retired } => format!("replacement=joint intent={intent} retire_slot={retired} incoming=4"),
                ReplacementStatus::Committed { intent, retired } => format!("replacement=committed intent={intent} retired={retired} incoming=4"),
            };
            format!("maintenance confirmed: revision={} hold={hold} applied={index} voter={slot} {replacement}", state.revision)
        }
        Ok((slot, MaintenanceReply::Held(hold))) => format!("maintenance held: hold={hold} voter={slot}"),
        Ok((slot, MaintenanceReply::Resumed(revision))) => format!("maintenance resumed: revision={revision} voter={slot}"),
        Ok((_, MaintenanceReply::Busy)) => {
            match op {
                MaintenanceOp::Resume(_) => eprintln!("maintenance refused: a committed voter replacement still owns the hold; retry the exact replacement"),
                _ => eprintln!("maintenance refused: active grant or queued writer; drain and return the grant or cancel the exact pending writer ticket before entering"),
            }
            return Ok(3);
        }
        Ok((_, MaintenanceReply::Stale)) => {
            eprintln!("maintenance refused: stale revision or hold; check quorum status before making a new request");
            return Ok(3);
        }
        Err(e) => {
            eprintln!("maintenance unconfirmed: {e}; restore quorum and retry the exact request or check status");
            return Ok(2);
        }
    };
    let mut out = io::stdout().lock();
    writeln!(out, "{response}")
        .and_then(|()| out.flush())
        .map_err(|error| io::Error::other(format!(
            "{response}; could not deliver maintenance response to stdout: {error}; check live maintenance status before proceeding"
        )))?;
    Ok(0)
}

fn rebuild_member_offline(
    state_dir: &Path,
    devices: &[PathBuf],
    volume: String,
    binding: BlockMemberRebuild,
    expected: blake3::Hash,
) -> io::Result<()> {
    let metadata_dir = state_dir.parent().expect("checked state parent");
    let pool_id = binding.pool();
    let slot = binding.slot();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let mut owner = tidefs_pool_import::pool_import_owned_for_fixed_roster(devices, Path::new(IMPORT_DIR), pool_id)
        .map_err(|e| configuration_error("claim voter Pool", e))?;
    let result = runtime.block_on(Voter::rebuild_canonical_member(
        state_dir, binding, |read_only| {
            if !read_only {
                owner.activate_admitted_labels()
                    .map_err(|e| io::Error::other(format!("activate voter Pool labels: {e}")))?;
            }
            open_pool(metadata_dir, devices, pool_id, &owner, read_only)
        }, volume, *expected.as_bytes(),
    ));
    let released = export(owner);
    let index = result?;
    released?;
    use std::io::Write;
    let receipt = format!("Rebuilt slot {slot} through local committed index {index}; no voter started and no quorum checked.");
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{receipt}")
        .and_then(|()| stdout.flush())
        .map_err(|error| io::Error::other(format!(
            "{receipt} Could not deliver the rebuild receipt to stdout: {error}; to confirm, repeat the same offline rebuild with the same journal ID and devices",
        )))
}

pub(in crate::commands::cluster) fn run(args: Args) -> io::Result<()> {
    let validation = if args.create {
        Validation::NewDeployment
    } else {
        Validation::ExistingDeployment
    };
    let deployment = validate_for(&args.deployment, validation)?;
    let state_dir = if args.check {
        None
    } else {
        let state_dir = args.state_dir.as_deref().ok_or_else(|| bad("missing voter state directory"))?;
        check_directory(state_dir, args.create)?;
        if args.devices.iter().any(|p| !p.is_absolute()) {
            return Err(bad("voter devices must be absolute local paths"));
        }
        if let Some(expected) = args.rebuild_member {
            let binding = BlockMemberRebuild::original(
                &deployment.block_roster()?, args.slot, key(&args.private_key)?, key(&args.holder_service_key)?,
            ).map_err(|e| configuration_error("original voter rebuild keys", e))?;
            return rebuild_member_offline(state_dir, &args.devices, deployment.volume, binding, expected);
        }
        Some(state_dir)
    };
    let reissues = LocalReissues {
        consensus: args.consensus_certificate.as_deref().map(leaf).transpose()?,
        service: args.holder_service_certificate.as_deref().map(leaf).transpose()?,
    };
    let dates = args.check.then(|| deployment.credential_dates(
        time::OffsetDateTime::now_utc(), args.slot, &reissues,
    )).transpose()?;
    let Prepared {
        domain,
        volume,
        net,
        server,
        peer_addr,
        service_addr,
        source,
    } = deployment.prepare(&args, reissues)?;
    if let Some(dates) = dates {
        println!("Deployment valid for slot {}: {} / {} ({volume}, {} bytes)\nSource: static configuration and local credentials; no device, journal or quorum checked.",
            args.slot, canonical_hex(domain.pool), canonical_hex(domain.dataset), domain.volume_bytes);
        print!("Certificate expiry dates (local clock; not a live health check):\n{dates}");
        return Ok(());
    }
    let state_dir = state_dir.expect("non-check mode selected a journal directory");
    let metadata_dir = state_dir.parent().expect("checked state parent");
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(async {
            let listener = TcpListener::bind(peer_addr).await?;
            let service = TcpListener::bind(service_addr).await?;
            let source = match source.map(frame_source::Binding::bind).transpose() {
                Err(e) if !args.create && e.kind() == io::ErrorKind::AddrInUse => {
                    cluster_message(format_args!(
                        "cluster voter {}: optional frame source disabled: bind: {e}; no grant returned",
                        args.slot
                    ));
                    None
                }
                bound => bound?,
            };
            let pool_id = domain.pool;
            let mut owner = tidefs_pool_import::pool_import_owned_for_fixed_roster(
                &args.devices, Path::new(IMPORT_DIR), pool_id,
            )
            .map_err(|e| configuration_error("claim voter Pool", e))?;
            let result = async {
                let open_member = |read_only: bool| {
                    if !read_only {
                        owner.activate_admitted_labels()
                            .map_err(|e| io::Error::other(format!("activate voter Pool labels: {e}")))?;
                    }
                    open_pool(metadata_dir, &args.devices, pool_id, &owner, read_only)
                };
                let volume_name = volume.clone();
                let v = Voter::open_canonical(
                    state_dir, domain, args.slot, net.clone(), open_member, volume, args.create, None,
                ).await?;
                cluster_message(format_args!(
                    "cluster voter {}: verified canonical volume {}",
                    args.slot, volume_name
                ));
                let journal_id = v.volume_journal_id().ok_or_else(|| bad("missing block journal ID"))?;
                cluster_message(format_args!(
                    "cluster voter {}: journal ID {}", args.slot, blake3::Hash::from_bytes(journal_id)
                ));
                if args.create && args.slot == 1 {
                    v.bootstrap().await?;
                }
                serve_voter(args.slot, net, listener, Some((service, server)), v, source).await
            }
            .await;
            let released = export(owner);
            result.and(released)
        })
}
