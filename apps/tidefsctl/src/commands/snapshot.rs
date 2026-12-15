// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Snapshot subcommands.
//!
//! Wires CLI arguments to `tidefs_local_filesystem::LocalFileSystem` to
//! create, list, and destroy point-in-time snapshot state. The explicit
//! `replication-io` feature also exposes stream send and an explicit refusal
//! for unavailable stream receive.

#[cfg(feature = "remote-snapshot")]
use std::net::SocketAddr;
use std::ops::ControlFlow;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;

use clap::{Args, Subcommand};
use tidefs_local_filesystem::{
    BookmarkEntryIdentity, BookmarkSummary, HoldInfo, LocalFileSystem, LocalFileSystemOpenConfig,
    LocalStorageAllocatorPolicy,
    RecoveryPolicy, RootAuthenticationKey, SnapshotDescriptor, SnapshotHoldChange, SnapshotKind,
    SnapshotRetentionPolicy, SnapshotSummary,
};
use tidefs_local_object_store::{pool::AdmittedPoolOpen, Pool, PoolRedundancyPolicy, StoreOptions};
use tidefs_pool_import::CompletedInspection;
use tidefs_pool_runtime::{
    DatasetRootRef, PoolRuntime, VolumeCloneChange, VolumeCloneSummary,
    VolumeScrubReport, VolumeSnapshotSummary,
};
#[cfg(feature = "remote-snapshot")]
use tidefs_transport::{NodeInfo, SessionCloseReason, Transport};
use tidefs_vfs_engine::{LivePoolAdminArg, LivePoolAdminArgs, LivePoolAdminResponseBody};

// ---------------------------------------------------------------------------
// Snapshot push requests and replies over VSNP
// ---------------------------------------------------------------------------

#[cfg(feature = "remote-snapshot")]
const SNAP_NET_MAGIC: &[u8; 4] = b"VSNP";
#[cfg(feature = "remote-snapshot")]
const SNAP_KIND_ERROR: u8 = 0;
#[cfg(feature = "remote-snapshot")]
const SNAP_KIND_PUSH: u8 = 1;
#[cfg(feature = "remote-snapshot")]
const SNAP_KIND_ACK: u8 = 4;

#[cfg(feature = "remote-snapshot")]
fn build_push_message(export: &[u8]) -> Result<Vec<u8>, String> {
    let len = u32::try_from(export.len()).map_err(|_| "snapshot stream exceeds the wire size limit")?;
    let mut msg = Vec::with_capacity(9 + export.len());
    msg.extend_from_slice(SNAP_NET_MAGIC);
    msg.push(SNAP_KIND_PUSH);
    msg.extend_from_slice(&len.to_le_bytes());
    msg.extend_from_slice(export);
    Ok(msg)
}

#[cfg(feature = "remote-snapshot")]
enum SnapshotPushReply {
    Ack(String),
    Error(String),
}

#[cfg(feature = "remote-snapshot")]
fn parse_snapshot_push_reply(data: &[u8]) -> Option<SnapshotPushReply> {
    // Preserve the minimum reply size accepted by the CLI.
    if data.len() < 13 || &data[..4] != SNAP_NET_MAGIC {
        return None;
    }
    let reply = match data[4] {
        SNAP_KIND_ACK => SnapshotPushReply::Ack,
        SNAP_KIND_ERROR => SnapshotPushReply::Error,
        _ => return None,
    };
    let msg_len = u32::from_le_bytes(data[5..9].try_into().ok()?) as usize;
    let message = data[9..].get(..msg_len)?;
    Some(reply(String::from_utf8_lossy(message).into_owned()))
}

#[cfg(feature = "remote-snapshot")]
fn transport_request(
    args: &SnapshotSendArgs,
    remote_addr: SocketAddr,
    export: &[u8],
) -> Result<Vec<u8>, String> {
    use super::node_credential::{load_node_credential, load_public_identity};

    let local_node_id = args.node_id.ok_or("missing --node-id")?;
    let remote_node_id = args.server_node_id.ok_or("missing --server-node-id")?;
    let local = load_node_credential(args.transport_node_credential.as_deref()
        .ok_or("missing --transport-node-credential")?)?;
    let remote = load_public_identity(args.transport_trusted_peer_identity.as_deref()
        .ok_or("missing --transport-trusted-peer-identity")?)?;
    if remote.node_id() != remote_node_id {
        return Err("trusted peer identity does not match --server-node-id".into());
    }
    let mut transport = Transport::new(local_node_id).with_exact_peer(&local, remote)?;
    transport.add_node(NodeInfo::new(
        remote_node_id,
        vec![tidefs_transport::TransportAddr::Tcp(remote_addr)],
        0,
    ));

    let session_id = transport
        .connect(remote_node_id)
        .map_err(|e| format!("connect to {remote_addr}: {e:?}"))?;

    let result = (|| {
        transport.perform_handshake(session_id).map_err(|e| format!("handshake: {e:?}"))?;
        if transport.confidential_peer_node(session_id) != Some(remote_node_id) {
            return Err("remote snapshot send requires the configured peer on a confidential session".into());
        }
        transport.send_message(session_id, &build_push_message(export)?)
            .map_err(|e| format!("send: {e:?}"))?;
        transport.recv_message(session_id).map_err(|e| format!("recv: {e:?}"))
    })();
    let _ = transport.close_session(session_id, SessionCloseReason::LocalShutdown);
    result
}

/// Sub-subcommands for `tidefsctl snapshot`.
#[derive(Subcommand, Debug)]
pub enum SnapshotCommand {
    /// Create a named snapshot of a filesystem or volume
    #[command(visible_alias = "mk")]
    Create(SnapshotCreateArgs),
    /// List snapshots through a live owner or on explicit local devices
    #[command(visible_alias = "ls")]
    List(SnapshotListArgs),
    /// Read properties of one committed filesystem or volume snapshot
    Get(SnapshotGetArgs),
    /// Manage writable local volume clones from canonical snapshots
    Clone(SnapshotCloneArgs),
    /// Manage lightweight local snapshot bookmarks
    Bookmark(SnapshotBookmarkArgs),
    /// Place a deletion-prevention hold on a snapshot or clone
    Hold(SnapshotHoldArgs),
    /// Release a deletion-prevention hold from a snapshot or clone
    Release(SnapshotReleaseArgs),
    /// Inspect snapshot and clone holds
    Holds(SnapshotHoldsArgs),
    /// Prune regular local snapshots by retention policy
    Prune(SnapshotPruneArgs),
    /// Request scheduled snapshot prune status or control from a live owner
    #[command(name = "prune-scheduled")]
    PruneScheduled(SnapshotPruneScheduledArgs),
    /// Destroy a named snapshot, unpinning its object graph from GC
    #[command(visible_alias = "rm")]
    Destroy(SnapshotDestroyArgs),
    /// Export a changed-record snapshot stream from the current filesystem root
    #[cfg(feature = "replication-io")]
    Send(SnapshotSendArgs),
    /// Report that snapshot stream receive is unavailable
    #[cfg(feature = "replication-io")]
    Receive(SnapshotReceiveArgs),
    /// Rollback the dataset to a named snapshot state
    Rollback(SnapshotRollbackArgs),
    /// Register the runtime-pending read-only snapshot export mount surface
    Export(SnapshotExportArgs),
    /// Extract one file from a snapshot through the live owner
    Extract(SnapshotExtractArgs),
    /// Verify a retained local filesystem or volume snapshot without repairing it
    Scrub(SnapshotScrubArgs),
}

#[derive(Args, Debug, Default)]
struct CanonicalSnapshotMember {
    /// Use one offline canonical member file; pool, dataset and snapshot IDs are 32 hex digits.
    #[arg(long, requires = "devices")]
    canonical_member: Option<String>,
    /// Refuse a recovered root below this independently known generation.
    #[arg(long, requires = "canonical_member")]
    minimum_generation: Option<u64>,
    /// Require the recovered pool root to match this digest.
    #[arg(long, requires = "canonical_member")]
    expected_root_digest: Option<blake3::Hash>,
}

impl CanonicalSnapshotMember {
    fn expectation(&self) -> tidefs_local_member::RootExpectation {
        tidefs_local_member::RootExpectation {
            minimum_generation: self.minimum_generation.unwrap_or(0),
            expected_digest: self.expected_root_digest.map(|d| *d.as_bytes()),
        }
    }
}

/// `snapshot create <dataset>@<snapshot> [--devices <dev>...]`
#[derive(Args, Debug)]
pub struct SnapshotCreateArgs {
    /// Snapshot of the root (<pool>@<snapshot>) or a named dataset (<pool>/<name>@<snapshot>)
    #[arg(value_name = "DATASET@SNAPSHOT")]
    target: NamedSnapshotTarget,

    /// Block devices for offline/not-yet-imported snapshot access
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,
    #[command(flatten)]
    canonical: CanonicalSnapshotMember,
}

/// `snapshot list <pool> [--devices <dev>...]`
#[derive(Args, Debug)]
pub struct SnapshotListArgs {
    /// Retired directory object-store backing mode.
    #[arg(
        long = "backing-dir",
        short = 'b',
        hide = true,
        value_parser = crate::commands::reject_directory_pool_media_value,
        conflicts_with = "pool",
        required_unless_present = "pool"
    )]
    pub backing_dir: Option<PathBuf>,

    /// Pool name, or the 32-hex pool ID for an explicit canonical member
    #[arg(
        value_name = "POOL",
        conflicts_with = "backing_dir",
        required_unless_present = "backing_dir"
    )]
    pub pool: Option<String>,

    /// Block devices for offline/not-yet-imported snapshot access
    #[arg(
        short = 'd',
        long = "devices",
        num_args = 1..,
        conflicts_with = "backing_dir",
        requires = "pool"
    )]
    pub devices: Option<Vec<PathBuf>>,
    #[command(flatten)]
    canonical: CanonicalSnapshotMember,
    /// Print the snapshot inventory as JSON.
    #[arg(long)]
    json: bool,
}

/// `snapshot clone <create|delete|promote> ...`
#[derive(Args, Debug)]
pub struct SnapshotCloneArgs {
    #[command(subcommand)]
    pub cmd: SnapshotCloneCommand,
}

/// Subcommands for `snapshot clone`.
#[derive(Subcommand, Debug)]
pub enum SnapshotCloneCommand {
    /// Create a writable volume clone from a canonical volume snapshot
    #[command(visible_alias = "mk")]
    Create(SnapshotCloneCreateArgs),
    /// Delete an unpromoted writable volume clone
    #[command(visible_alias = "rm")]
    Delete(SnapshotCloneDeleteArgs),
    /// Promote a writable volume clone to an independent volume
    Promote(SnapshotClonePromoteArgs),
}

/// `snapshot clone create <pool>/<clone> <pool>/<volume>@<snapshot> [--devices <dev>...]`
#[derive(Args, Debug)]
pub struct SnapshotCloneCreateArgs {
    /// Writable volume clone in <pool>/<name> form
    #[arg(value_name = "CLONE")]
    pub clone: String,

    /// Source snapshot in <pool>/<volume>@<snapshot> form
    #[arg(value_name = "DATASET@SNAPSHOT")]
    pub source: String,

    /// Retired directory object-store backing mode.
    #[arg(
        id = "backing_dir",
        long = "backing-dir",
        short = 'b',
        hide = true,
        value_parser = crate::commands::reject_directory_pool_media_value
    )]
    _backing_dir: Option<PathBuf>,

    /// Block devices for offline/not-yet-imported volume-clone access
    #[arg(
        short = 'd',
        long = "devices",
        num_args = 1..,
        conflicts_with = "backing_dir"
    )]
    pub devices: Option<Vec<PathBuf>>,
}

/// `snapshot clone delete <pool>/<clone> [--devices <dev>...]`
#[derive(Args, Debug)]
pub struct SnapshotCloneDeleteArgs {
    /// Writable volume clone in <pool>/<name> form
    #[arg(value_name = "CLONE")]
    pub clone: String,

    /// Retired directory object-store backing mode.
    #[arg(
        id = "backing_dir",
        long = "backing-dir",
        short = 'b',
        hide = true,
        value_parser = crate::commands::reject_directory_pool_media_value
    )]
    _backing_dir: Option<PathBuf>,

    /// Block devices for offline/not-yet-imported volume-clone access
    #[arg(
        short = 'd',
        long = "devices",
        num_args = 1..,
        conflicts_with = "backing_dir"
    )]
    pub devices: Option<Vec<PathBuf>>,
}

/// `snapshot clone promote <pool>/<clone> [--devices <dev>...]`
#[derive(Args, Debug)]
pub struct SnapshotClonePromoteArgs {
    /// Writable volume clone in <pool>/<name> form
    #[arg(value_name = "CLONE")]
    pub clone: String,

    /// Retired directory object-store backing mode.
    #[arg(
        id = "backing_dir",
        long = "backing-dir",
        short = 'b',
        hide = true,
        value_parser = crate::commands::reject_directory_pool_media_value
    )]
    _backing_dir: Option<PathBuf>,

    /// Block devices for offline/not-yet-imported volume-clone access
    #[arg(
        short = 'd',
        long = "devices",
        num_args = 1..,
        conflicts_with = "backing_dir"
    )]
    pub devices: Option<Vec<PathBuf>>,
}

/// `snapshot bookmark <create|delete> ...`
#[derive(Args, Debug)]
pub struct SnapshotBookmarkArgs {
    #[command(subcommand)]
    pub cmd: SnapshotBookmarkCommand,
}

/// Subcommands for `snapshot bookmark`.
#[derive(Subcommand, Debug)]
pub enum SnapshotBookmarkCommand {
    /// Create a lightweight bookmark from a source snapshot or clone
    #[command(visible_alias = "mk")]
    Create(SnapshotBookmarkCreateArgs),
    /// Delete a bookmark through bookmark lifecycle authority
    #[command(visible_alias = "rm")]
    Delete(SnapshotBookmarkDeleteArgs),
}

/// `snapshot bookmark create <pool> <bookmark> <source> [--devices <dev>...]`
#[derive(Args, Debug)]
pub struct SnapshotBookmarkCreateArgs {
    /// POOL BOOKMARK SOURCE, or POOL/FILESYSTEM@BOOKMARK SOURCE
    #[arg(
        value_name = "POOL_BOOKMARK_SOURCE",
        num_args = 2..=3,
        required = true
    )]
    pub operands: Vec<String>,

    /// Retired directory object-store backing mode.
    #[arg(
        long = "backing-dir",
        short = 'b',
        hide = true,
        value_parser = crate::commands::reject_directory_pool_media_value
    )]
    pub backing_dir: Option<PathBuf>,

    /// Block devices for offline/not-yet-imported bookmark access
    #[arg(
        short = 'd',
        long = "devices",
        num_args = 1..,
        conflicts_with = "backing_dir"
    )]
    pub devices: Option<Vec<PathBuf>>,
}

/// `snapshot bookmark delete <pool> <bookmark> [--devices <dev>...]`
#[derive(Args, Debug)]
pub struct SnapshotBookmarkDeleteArgs {
    /// POOL BOOKMARK, or POOL/FILESYSTEM@BOOKMARK
    #[arg(value_name = "POOL_AND_BOOKMARK", num_args = 1..=2, required = true)]
    pub operands: Vec<String>,

    /// Retired directory object-store backing mode.
    #[arg(
        long = "backing-dir",
        short = 'b',
        hide = true,
        value_parser = crate::commands::reject_directory_pool_media_value
    )]
    pub backing_dir: Option<PathBuf>,

    /// Block devices for offline/not-yet-imported bookmark access
    #[arg(
        short = 'd',
        long = "devices",
        num_args = 1..,
        conflicts_with = "backing_dir"
    )]
    pub devices: Option<Vec<PathBuf>>,
}

/// `snapshot hold <pool> <name> [--devices <dev>...]`
#[derive(Args, Debug)]
pub struct SnapshotHoldArgs {
    /// POOL NAME or POOL/FILESYSTEM@SNAPSHOT
    #[arg(value_name = "POOL_AND_ENTRY", num_args = 1..=2, required = true)]
    pub operands: Vec<String>,

    /// Retired directory object-store backing mode.
    #[arg(
        long = "backing-dir",
        short = 'b',
        hide = true,
        value_parser = crate::commands::reject_directory_pool_media_value
    )]
    pub backing_dir: Option<PathBuf>,

    /// Block devices for offline/not-yet-imported hold access
    #[arg(
        short = 'd',
        long = "devices",
        num_args = 1..,
        conflicts_with = "backing_dir"
    )]
    pub devices: Option<Vec<PathBuf>>,
}

/// `snapshot release <pool> <name> [--devices <dev>...]`
#[derive(Args, Debug)]
pub struct SnapshotReleaseArgs {
    /// POOL NAME or POOL/FILESYSTEM@SNAPSHOT
    #[arg(value_name = "POOL_AND_ENTRY", num_args = 1..=2, required = true)]
    pub operands: Vec<String>,

    /// Retired directory object-store backing mode.
    #[arg(
        long = "backing-dir",
        short = 'b',
        hide = true,
        value_parser = crate::commands::reject_directory_pool_media_value
    )]
    pub backing_dir: Option<PathBuf>,

    /// Block devices for offline/not-yet-imported hold access
    #[arg(
        short = 'd',
        long = "devices",
        num_args = 1..,
        conflicts_with = "backing_dir"
    )]
    pub devices: Option<Vec<PathBuf>>,
}

/// `snapshot holds <pool> [name] [--devices <dev>...]`
#[derive(Args, Debug)]
pub struct SnapshotHoldsArgs {
    /// POOL [NAME] or POOL/FILESYSTEM@SNAPSHOT
    #[arg(value_name = "POOL_AND_ENTRY", num_args = 1..=2, required = true)]
    pub operands: Vec<String>,

    /// Retired directory object-store backing mode.
    #[arg(
        long = "backing-dir",
        short = 'b',
        hide = true,
        value_parser = crate::commands::reject_directory_pool_media_value
    )]
    pub backing_dir: Option<PathBuf>,

    /// Block devices for offline/not-yet-imported hold inspection
    #[arg(
        short = 'd',
        long = "devices",
        num_args = 1..,
        conflicts_with = "backing_dir"
    )]
    pub devices: Option<Vec<PathBuf>>,
}

/// `snapshot prune <pool> [--keep-latest <n>] [--max-age-generations <n>]`
#[derive(Args, Debug)]
pub struct SnapshotPruneArgs {
    /// Retired directory object-store backing mode.
    #[arg(
        long = "backing-dir",
        short = 'b',
        hide = true,
        value_parser = crate::commands::reject_directory_pool_media_value,
        conflicts_with = "pool",
        required_unless_present = "pool"
    )]
    pub backing_dir: Option<PathBuf>,

    /// Pool name for imported-pool pruning routed through the live owner
    #[arg(
        value_name = "POOL",
        conflicts_with = "backing_dir",
        required_unless_present = "backing_dir"
    )]
    pub pool: Option<String>,

    /// Block devices for offline/not-yet-imported prune access
    #[arg(
        short = 'd',
        long = "devices",
        num_args = 1..,
        conflicts_with = "backing_dir",
        requires = "pool"
    )]
    pub devices: Option<Vec<PathBuf>>,

    /// Keep at most this many newest regular snapshots
    #[arg(long = "keep-latest", value_name = "COUNT")]
    pub keep_latest: Option<usize>,

    /// Delete regular snapshots older than this many filesystem generations
    #[arg(long = "max-age-generations", value_name = "GENERATIONS")]
    pub max_age_generations: Option<u64>,
}

/// `snapshot prune-scheduled <policy|plan|enable|disable|status|refusals|results> <pool>`
#[derive(Args, Debug)]
pub struct SnapshotPruneScheduledArgs {
    #[command(subcommand)]
    pub cmd: SnapshotPruneScheduledCommand,
}

/// Subcommands for `snapshot prune-scheduled`.
#[derive(Subcommand, Debug)]
pub enum SnapshotPruneScheduledCommand {
    /// Show the scheduled prune policy admission state
    Policy(SnapshotPruneScheduledPoolArgs),
    /// Show the current scheduled prune dry-run plan
    Plan(SnapshotPruneScheduledPoolArgs),
    /// Admit destructive scheduled prune execution
    Enable(SnapshotPruneScheduledPoolArgs),
    /// Disable destructive scheduled prune execution
    Disable(SnapshotPruneScheduledPoolArgs),
    /// Show scheduled prune job status
    Status(SnapshotPruneScheduledPoolArgs),
    /// Show current scheduled prune refusal reasons
    Refusals(SnapshotPruneScheduledPoolArgs),
    /// Show recent scheduled prune result summaries
    Results(SnapshotPruneScheduledPoolArgs),
}

/// Pool selector for scheduled prune operator commands.
#[derive(Args, Debug)]
pub struct SnapshotPruneScheduledPoolArgs {
    /// Pool name for live scheduled prune visibility and controls
    pub pool: String,
}

/// `snapshot destroy <dataset>@<snapshot> [--devices <dev>...]`
#[derive(Args, Debug)]
pub struct SnapshotDestroyArgs {
    /// Snapshot of the root (<pool>@<snapshot>) or a named dataset (<pool>/<name>@<snapshot>)
    #[arg(value_name = "DATASET@SNAPSHOT")]
    target: NamedSnapshotTarget,

    /// Block devices for offline/not-yet-imported snapshot access
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,
}

#[cfg(feature = "replication-io")]
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum SnapshotSendFormat {
    #[value(name = "vfssend1")]
    Vfssend1,
    #[value(name = "vfssend2")]
    Vfssend2,
}

#[cfg(feature = "replication-io")]
impl SnapshotSendFormat {
    const fn label(self) -> &'static str {
        match self {
            Self::Vfssend1 => "vfssend1",
            Self::Vfssend2 => "vfssend2",
        }
    }
}

/// `snapshot send <pool> [--devices <dev>...] --output <path>`
#[cfg(feature = "replication-io")]
#[derive(Args, Debug)]
pub struct SnapshotSendArgs {
    /// Retired directory object-store backing mode.
    #[arg(
        long = "backing-dir",
        short = 'b',
        hide = true,
        value_parser = crate::commands::reject_directory_pool_media_value,
        conflicts_with = "pool",
        required_unless_present = "pool"
    )]
    pub backing_dir: Option<PathBuf>,

    /// Pool name for imported-pool snapshots routed through the live owner
    #[arg(
        value_name = "POOL",
        conflicts_with = "backing_dir",
        required_unless_present = "backing_dir"
    )]
    pub pool: Option<String>,

    /// Block devices for offline/not-yet-imported snapshot stream export
    #[arg(
        short = 'd',
        long = "devices",
        num_args = 1..,
        conflicts_with = "backing_dir",
        requires = "pool"
    )]
    pub devices: Option<Vec<PathBuf>>,

    /// Output path for the encoded changed-record stream
    /// The path must not already exist.
    #[arg(long = "output", short = 'o')]
    pub output: Option<PathBuf>,

    #[cfg(feature = "remote-snapshot")]
    /// Push a VFSSEND2 stream to a trusted storage node.
    #[arg(
        long = "target-addr",
        requires = "node_id",
        requires = "server_node_id",
        requires = "transport_node_credential",
        requires = "transport_trusted_peer_identity"
    )]
    pub target_addr: Option<SocketAddr>,

    #[cfg(feature = "remote-snapshot")]
    #[arg(long = "node-id", requires = "target_addr")]
    pub node_id: Option<u64>,

    #[cfg(feature = "remote-snapshot")]
    #[arg(long = "server-node-id", requires = "target_addr")]
    pub server_node_id: Option<u64>,

    #[cfg(feature = "remote-snapshot")]
    /// Owner-only local transport node credential.
    #[arg(long, requires = "target_addr", value_name = "PATH")]
    pub transport_node_credential: Option<PathBuf>,

    #[cfg(feature = "remote-snapshot")]
    /// Exact public identity of the receiver.
    #[arg(long, requires = "target_addr", value_name = "PATH")]
    pub transport_trusted_peer_identity: Option<PathBuf>,

    /// Stream format: vfssend1 (default) or vfssend2.
    #[arg(long = "format", value_enum, default_value = "vfssend1")]
    format: SnapshotSendFormat,

    /// Send an incremental delta from the specified base root.
    /// The hex key encodes (tid: u64, gen: u64, csum: u64) = 48 hex chars = 24 bytes.
    #[arg(long = "incremental")]
    pub incremental: bool,

    /// Hex-encoded base root key for incremental send (48 hex chars = 24 bytes).
    #[arg(long = "from-root", requires = "incremental")]
    pub from_root: Option<String>,

    /// Pool id for VFSSEND2 stream header (32 hex chars = 16 bytes).
    #[arg(long = "pool-id")]
    pub pool_id: Option<String>,

    /// Dataset id for VFSSEND2 stream header (32 hex chars = 16 bytes).
    #[arg(long = "dataset-id")]
    pub dataset_id: Option<String>,
}

/// `snapshot receive <pool> --input <path>`
#[cfg(feature = "replication-io")]
#[derive(Args, Debug)]
pub struct SnapshotReceiveArgs {
    /// Requested target Pool
    pub pool: String,

    /// Retired directory object-store backing mode.
    #[arg(
        long = "backing-dir",
        short = 'b',
        hide = true,
        value_parser = crate::commands::reject_directory_pool_media_value
    )]
    pub backing_dir: Option<PathBuf>,

    /// Input path containing a changed-record stream from `snapshot send`
    #[arg(long = "input", short = 'i')]
    pub input: Option<PathBuf>,

    #[cfg(feature = "remote-snapshot")]
    /// Requested source storage-node address.
    #[arg(
        long = "source-addr",
        requires = "node_id",
        requires = "server_node_id"
    )]
    pub source_addr: Option<SocketAddr>,

    #[cfg(feature = "remote-snapshot")]
    #[arg(long = "node-id", requires = "source_addr")]
    pub node_id: Option<u64>,

    #[cfg(feature = "remote-snapshot")]
    #[arg(long = "server-node-id", requires = "source_addr")]
    pub server_node_id: Option<u64>,

    /// Requested merge policy; no policy runs while receive is unavailable.
    #[arg(long = "merge-policy", value_parser = ["keep-local", "keep-remote", "merge-latest", "manual"])]
    pub merge_policy: Option<String>,
}

/// `snapshot rollback <dataset>@<snapshot> [--devices <dev>...]`
#[derive(Args, Debug)]
pub struct SnapshotRollbackArgs {
    /// Snapshot of the root (<pool>@<snapshot>) or a named dataset (<pool>/<name>@<snapshot>)
    #[arg(value_name = "DATASET@SNAPSHOT")]
    target: NamedSnapshotTarget,

    /// Pool members for rollback after clean export
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,
    #[command(flatten)]
    canonical: CanonicalSnapshotMember,
}

/// Mount a retained filesystem snapshot from an exported Pool.
/// Open a read-only FUSE session backed by a named snapshot.
/// Snapshot names follow the `@` prefix convention, e.g. `mypool@mysnap`.
#[derive(Args, Debug)]
pub struct SnapshotExportArgs {
    /// Root (POOL@SNAPSHOT) or named filesystem (POOL/FILESYSTEM@SNAPSHOT)
    #[arg(
        value_name = "SNAPSHOT_NAME",
        help = "Root (POOL@SNAPSHOT) or named filesystem (POOL/FILESYSTEM@SNAPSHOT)"
    )]
    pub snapshot_name: String,

    /// Mount path for the read-only FUSE export session
    #[arg(
        value_name = "EXPORT_PATH",
        help = "Filesystem path where the snapshot is mounted read-only"
    )]
    pub export_path: PathBuf,

    /// Complete exported Pool member roster
    #[arg(short = 'd', long = "devices", num_args = 1.., conflicts_with = "store_path")]
    pub devices: Option<Vec<PathBuf>>,

    /// Legacy development store directory for the root of an exported single-member Pool
    #[arg(
        long = "store",
        value_name = "STORE_PATH",
        help = "Legacy development store directory for the root of an exported single-member Pool"
    )]
    pub store_path: Option<PathBuf>,
}

/// `snapshot extract <snapshot-name> <file-path>`
/// Extract a regular file from a named snapshot.
/// Snapshot names follow the `@` prefix convention, e.g. `mypool@mysnap`.
#[derive(Args, Debug)]
pub struct SnapshotExtractArgs {
    /// POOL@SNAPSHOT or POOL/FILESYSTEM@SNAPSHOT
    #[arg(value_name = "SNAPSHOT_NAME")]
    pub snapshot_name: String,

    /// File path within the snapshot to extract
    #[arg(
        value_name = "FILE_PATH",
        help = "Path of the file within the snapshot to extract"
    )]
    pub file_path: String,

    /// New output file path; writes to stdout when omitted
    #[arg(
        long = "output",
        short = 'o',
        help = "Write extracted content to a new file instead of stdout"
    )]
    pub output: Option<PathBuf>,

    /// Read from the complete exported Pool roster instead of the live owner
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    pub devices: Option<Vec<PathBuf>>,
}

#[derive(Args, Debug)]
pub struct SnapshotScrubArgs {
    /// <pool>@<snapshot> or <pool>/<dataset>@<snapshot>
    target: NamedSnapshotTarget,

    /// Verify a retained snapshot on an exported Pool without mounting it.
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    devices: Option<Vec<PathBuf>>,

    /// Output the verification result as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub struct SnapshotGetArgs {
    /// <pool>@<snapshot> or <pool>/<dataset>@<snapshot>
    target: NamedSnapshotTarget,
    /// Property name or `all`
    property: String,
    /// Inspect these members of an exported Pool without activating it.
    #[arg(short = 'd', long = "devices", num_args = 1..)]
    devices: Option<Vec<PathBuf>>,
    /// Emit exact machine-readable values
    #[arg(long)]
    json: bool,
}

/// Dispatch the snapshot subcommand.
pub fn handle_snapshot(cmd: SnapshotCommand) {
    match cmd {
        SnapshotCommand::Create(args) => handle_create(args),
        SnapshotCommand::List(args) => handle_list(args),
        SnapshotCommand::Clone(args) => handle_clone(args.cmd),
        SnapshotCommand::Bookmark(args) => handle_bookmark(args.cmd),
        SnapshotCommand::Hold(args) => handle_hold(args),
        SnapshotCommand::Release(args) => handle_release(args),
        SnapshotCommand::Holds(args) => handle_holds(args),
        SnapshotCommand::Prune(args) => handle_prune(args),
        SnapshotCommand::PruneScheduled(args) => handle_prune_scheduled(args.cmd),
        SnapshotCommand::Destroy(args) => handle_destroy(args),
        #[cfg(feature = "replication-io")]
        SnapshotCommand::Send(args) => handle_send(args),
        #[cfg(feature = "replication-io")]
        SnapshotCommand::Receive(args) => handle_receive(args),
        SnapshotCommand::Rollback(args) => handle_rollback(args),
        SnapshotCommand::Export(args) => handle_export(args),
        SnapshotCommand::Extract(args) => handle_extract(args),
        SnapshotCommand::Get(args) => handle_get(args),
        SnapshotCommand::Scrub(args) => handle_scrub(args),
    }
}

fn open_filesystem(
    backing_dir: Option<&PathBuf>,
    pool: Option<&str>,
    devices: Option<&[PathBuf]>,
    operation: &str,
    recovery_policy: RecoveryPolicy,
) -> LocalFileSystem {
    open_filesystem_with_live_args(
        backing_dir,
        pool,
        devices,
        operation,
        recovery_policy,
        LivePoolAdminArgs::default(),
    )
}

fn open_filesystem_with_live_args(
    backing_dir: Option<&PathBuf>,
    pool: Option<&str>,
    devices: Option<&[PathBuf]>,
    operation: &str,
    recovery_policy: RecoveryPolicy,
    live_args: LivePoolAdminArgs,
) -> LocalFileSystem {
    if let Some(devs) = devices.filter(|devs| !devs.is_empty()) {
        let pool_name = pool.unwrap_or("<unnamed>");
        let (metadata_dir, device_pool_name, pool_redundancy_policy) =
            import_devices_metadata_dir(devs, pool_name, operation, live_args);

        let root_auth_key =
            super::root_authentication_key_or_exit(&format!("snapshot {operation}"));
        return match LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &metadata_dir,
            devs,
            &device_pool_name,
            pool_redundancy_policy,
            StoreOptions::default(),
            root_auth_key,
            recovery_policy,
        ) {
            Ok(fs) => fs,
            Err(err) => {
                eprintln!(
                    "tidefsctl snapshot {operation}: failed to open block-device-backed pool '{device_pool_name}' at {}: {err}",
                    metadata_dir.display()
                );
                process::exit(1);
            }
        };
    }

    let path = match (backing_dir, pool) {
        (Some(path), _) => {
            super::live_owner::route_if_owner_exists_for_backing_dir_with_args(
                "snapshot", operation, path, live_args,
            );
            super::offline_pool::refuse_runtime_pool_path("snapshot", operation, path);
            path.clone()
        }
        (None, Some(pool_name)) => {
            super::live_owner::route_with_args("snapshot", operation, pool_name, live_args)
        }
        (None, None) => {
            eprintln!("tidefsctl snapshot {operation}: POOL is required");
            process::exit(1);
        }
    };

    match LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
        &path,
        LocalFileSystemOpenConfig {
            options: StoreOptions::default(),
            allocator_policy: LocalStorageAllocatorPolicy::default(),
            root_authentication_key: super::root_authentication_key_or_exit(&format!(
                "snapshot {operation}"
            )),
            encryption: None,
            compression: None,
            log_device_device_path: None,
            recovery_policy,
            block_devices: None,
        },
    ) {
        Ok(fs) => fs,
        Err(err) => {
            eprintln!(
                "tidefsctl snapshot {operation}: failed to open filesystem at {}: {err}",
                path.display()
            );
            process::exit(1);
        }
    }
}

fn import_devices_metadata_dir(
    devices: &[PathBuf],
    pool_name: &str,
    operation: &str,
    live_args: LivePoolAdminArgs,
) -> (PathBuf, String, PoolRedundancyPolicy) {
    let config = scan_device_pool_config(pool_name, devices, operation);
    super::live_owner::route_or_refuse_active_for_uuid_with_args(
        "snapshot",
        operation,
        pool_name,
        config.pool_uuid,
        config.state == tidefs_types_pool_label_core::PoolState::Active,
        live_args,
    );

    let metadata_dir = super::offline_pool::metadata_dir("snapshot", operation, &config.pool_uuid);
    let redundancy_policy = PoolRedundancyPolicy::from_label_policy(config.redundancy_policy);
    (metadata_dir, config.pool_name, redundancy_policy)
}

fn scan_device_pool_config(
    pool_name: &str,
    devices: &[PathBuf],
    operation: &str,
) -> tidefs_pool_scan::PoolConfig {
    read_snapshot_pool_config(pool_name, devices)
        .unwrap_or_else(|error| volume_snapshot_exit(operation, error, false))
}

fn read_snapshot_pool_config(
    pool_name: &str,
    devices: &[PathBuf],
) -> Result<tidefs_pool_scan::PoolConfig, String> {
    let selected = tidefs_pool_scan::scan_labels_with_offsets(devices)
        .map_err(|error| format!("pool label scan failed for '{pool_name}': {error}"))?;
    let config = tidefs_pool_scan::PoolAssembler::assemble(&selected.entries, None)
        .map_err(|error| format!("pool assembly failed for '{pool_name}': {error}"))?;
    if pool_name != "<unnamed>" && config.pool_name != pool_name {
        return Err(format!("devices belong to pool '{}', not '{pool_name}'", config.pool_name));
    }
    // The live owner receives the operation, not the supplied member paths.
    if config.device_tree.leaf_count() != devices.len() {
        return Err("every supplied device must be a selected Pool member".into());
    }
    tidefs_pool_import::verify_selected_filesystem_label_features(&selected.features)
        .map_err(|error| error.to_string())?;
    tidefs_pool_import::verify_selected_device_layouts(&selected)
        .map_err(|error| error.to_string())?;
    tidefs_pool_import::verify_selected_commit_groups(&selected)
        .map_err(|error| format!("committed transaction group: {error}"))?;
    tidefs_pool_import::verify_selected_label_feature_agreement(&selected)
        .map_err(|error| error.to_string())?;
    tidefs_pool_import::verify_selected_device_classes(&selected)
        .map_err(|error| error.to_string())?;
    tidefs_pool_import::verify_selected_pool_states(&selected)
        .map_err(|error| error.to_string())?;
    tidefs_pool_import::verify_selected_pool_lifecycle(&selected)
        .map_err(|error| error.to_string())?;
    // The owner answers from its own handles. Check that the labels on the
    // handles measured here still match the selected members.
    tidefs_pool_import::verify_live_filesystem_members(&config, &selected)
        .map_err(|error| error.to_string())?;
    Ok(config)
}

fn parse_canonical_snapshot_target(raw: &str) -> Result<(String, String, String), String> {
    let (source, snapshot) = raw
        .rsplit_once('@')
        .ok_or_else(|| "expected <pool>@<snapshot> or <pool>/<name>@<snapshot>".to_string())?;
    if source.contains('@') || snapshot.contains('/') {
        return Err("snapshot target must name one source and one snapshot".to_string());
    }
    let source = crate::parser::parse_filesystem_target(source)?;
    let snapshot = crate::parser::parse_dataset_path(snapshot)?;
    Ok((
        source.pool,
        format!("{}@{snapshot}", source.dataset),
        source.dataset,
    ))
}

fn parse_volume_clone_create_operands(
    clone: &str,
    source: &str,
) -> Result<(String, String, String), String> {
    let clone = crate::parser::parse_dataset_target(clone)?;
    let (source_pool, source, source_name) = parse_canonical_snapshot_target(source)?;
    if source_name == "root" {
        return Err(
            "writable volume clones require a volume snapshot, not a root filesystem snapshot"
                .to_string(),
        );
    }
    if source_pool != clone.pool {
        return Err("source and clone must be in the same pool".to_string());
    }
    Ok((clone.pool, clone.dataset, source))
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct NamedSnapshotTarget {
    pool: String,
    target: String,
    source: String,
}

impl std::str::FromStr for NamedSnapshotTarget {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        parse_named_snapshot_target(raw)
    }
}

fn parse_named_snapshot_target(raw: &str) -> Result<NamedSnapshotTarget, String> {
    let (pool, target, source) = parse_canonical_snapshot_target(raw)?;
    Ok(NamedSnapshotTarget {
        pool,
        target,
        source,
    })
}

enum OfflineSnapshotError {
    Refused(String),
    NeedsReopen(String),
}

impl From<String> for OfflineSnapshotError {
    fn from(error: String) -> Self {
        Self::Refused(error)
    }
}

fn volume_snapshot_exit(operation: &str, error: String, json: bool) -> ! {
    if json {
        println!(
            "{}",
            serde_json::json!({
                "ok": false,
                "operation": operation,
                "error": error,
            })
        );
    } else {
        eprintln!("tidefsctl snapshot {operation}: {error}");
    }
    process::exit(1)
}

fn parse_named_snapshot_operands(
    operation: &str,
    backing_dir: Option<&PathBuf>,
    operands: &[String],
) -> (Option<String>, String) {
    match (backing_dir.is_some(), operands) {
        (true, [name]) => (None, name.clone()),
        (true, []) => {
            eprintln!("tidefsctl snapshot {operation}: snapshot name is required");
            process::exit(1);
        }
        (true, _) => {
            eprintln!(
                "tidefsctl snapshot {operation}: directory-backed object-store mode is retired"
            );
            process::exit(1);
        }
        (false, [pool, name]) => (Some(pool.clone()), name.clone()),
        (false, [single]) => {
            eprintln!(
                "tidefsctl snapshot {operation}: '{single}' is ambiguous; use '<pool> <snapshot>'"
            );
            process::exit(1);
        }
        (false, []) => {
            eprintln!("tidefsctl snapshot {operation}: pool and snapshot name are required");
            process::exit(1);
        }
        (false, _) => {
            eprintln!(
                "tidefsctl snapshot {operation}: expected '<pool> <snapshot>' for live pool mode"
            );
            process::exit(1);
        }
    }
}

fn parse_pair_snapshot_operands(
    operation: &str,
    backing_dir: Option<&PathBuf>,
    operands: &[String],
) -> (Option<String>, String, String) {
    match (backing_dir.is_some(), operands) {
        (true, [name, source]) => (None, name.clone(), source.clone()),
        (true, []) | (true, [_]) => {
            eprintln!("tidefsctl snapshot {operation}: entry name and source name are required");
            process::exit(1);
        }
        (true, _) => {
            eprintln!(
                "tidefsctl snapshot {operation}: directory-backed object-store mode is retired"
            );
            process::exit(1);
        }
        (false, [pool, name, source]) => (Some(pool.clone()), name.clone(), source.clone()),
        (false, []) | (false, [_]) | (false, [_, _]) => {
            eprintln!(
                "tidefsctl snapshot {operation}: expected '<pool> <entry> <source>' for live pool mode"
            );
            process::exit(1);
        }
        (false, _) => {
            eprintln!(
                "tidefsctl snapshot {operation}: expected '<pool> <entry> <source>' for live pool mode"
            );
            process::exit(1);
        }
    }
}

fn parse_optional_snapshot_operand(
    operation: &str,
    backing_dir: Option<&PathBuf>,
    operands: &[String],
) -> (Option<String>, Option<String>) {
    match (backing_dir.is_some(), operands) {
        (true, []) => (None, None),
        (true, [name]) => (None, Some(name.clone())),
        (true, _) => {
            eprintln!(
                "tidefsctl snapshot {operation}: directory-backed object-store mode is retired"
            );
            process::exit(1);
        }
        (false, [pool]) => (Some(pool.clone()), None),
        (false, [pool, name]) => (Some(pool.clone()), Some(name.clone())),
        (false, []) => {
            eprintln!("tidefsctl snapshot {operation}: pool name is required");
            process::exit(1);
        }
        (false, _) => {
            eprintln!(
                "tidefsctl snapshot {operation}: expected '<pool> [snapshot-or-clone]' for live pool mode"
            );
            process::exit(1);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SnapshotCapacityClassification {
    capacity_class: &'static str,
    lifecycle_state: &'static str,
    retained_root: &'static str,
    retained_byte_consumer: &'static str,
    pinned_snapshot_bytes: &'static str,
    deadlist_bytes: &'static str,
    reclaimable_bytes: &'static str,
}

fn snapshot_capacity_classification(kind: SnapshotKind) -> SnapshotCapacityClassification {
    match kind {
        SnapshotKind::Snapshot | SnapshotKind::Clone => SnapshotCapacityClassification {
            capacity_class: "retained-root",
            lifecycle_state: "unavailable",
            retained_root: "yes",
            retained_byte_consumer: "yes",
            pinned_snapshot_bytes: "unavailable",
            deadlist_bytes: "unavailable",
            reclaimable_bytes: "unavailable",
        },
        SnapshotKind::Bookmark => SnapshotCapacityClassification {
            capacity_class: "metadata-anchor",
            lifecycle_state: "not-applicable",
            retained_root: "no",
            retained_byte_consumer: "no",
            pinned_snapshot_bytes: "not-applicable",
            deadlist_bytes: "not-applicable",
            reclaimable_bytes: "not-applicable",
        },
    }
}

fn snapshot_descriptor_line(descriptor: &SnapshotDescriptor) -> String {
    let kind = descriptor.kind.label();
    let capacity = snapshot_capacity_classification(descriptor.kind);
    let origin = descriptor
        .origin
        .as_ref()
        .map(|origin| format!("'{origin}'"))
        .unwrap_or_else(|| "-".to_string());
    format!(
        "snapshot entry '{}' kind={} origin={} holds={} capacity_class={} lifecycle_state={} retained_root={} retained_byte_consumer={} pinned_snapshot_bytes={} deadlist_bytes={} reclaimable_bytes={} source tx={} source gen={} created gen={}",
        descriptor.name,
        kind,
        origin,
        descriptor.hold_count,
        capacity.capacity_class,
        capacity.lifecycle_state,
        capacity.retained_root,
        capacity.retained_byte_consumer,
        capacity.pinned_snapshot_bytes,
        capacity.deadlist_bytes,
        capacity.reclaimable_bytes,
        descriptor.source_transaction_id,
        descriptor.source_generation,
        descriptor.created_at_generation
    )
}

fn retention_policy_from_args(args: &SnapshotPruneArgs) -> Result<SnapshotRetentionPolicy, String> {
    if args.keep_latest.is_none() && args.max_age_generations.is_none() {
        return Err(
            "no effective retention policy; pass --keep-latest or --max-age-generations".into(),
        );
    }
    Ok(SnapshotRetentionPolicy {
        max_count: args.keep_latest,
        max_age_generations: args.max_age_generations,
    })
}

#[cfg(feature = "replication-io")]
fn decode_send_hex<const N: usize>(hex_str: &str) -> Result<[u8; N], String> {
    let hex = hex_str.strip_prefix("0x").unwrap_or(hex_str);
    if hex.len() != N * 2 {
        return Err(format!(
            "expected {} hex chars ({N} bytes), got {} hex chars",
            N * 2,
            hex.len()
        ));
    }
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("expected only hexadecimal digits".into());
    }
    let mut decoded = [0; N];
    for (i, byte) in decoded.iter_mut().enumerate() {
        // After the ASCII check each pair is a complete UTF-8 slice.
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16)
            .map_err(|error| error.to_string())?;
    }
    Ok(decoded)
}

#[cfg(feature = "replication-io")]
struct SnapshotSendHeaderIds {
    pool: [u8; 16],
    dataset: [u8; 16],
}

#[cfg(feature = "replication-io")]
impl SnapshotSendHeaderIds {
    fn parse(args: &SnapshotSendArgs) -> Result<Self, String> {
        let parse = |arg: Option<&str>, flag: &str| {
            if arg.is_some() && matches!(args.format, SnapshotSendFormat::Vfssend1) {
                return Err(format!("{flag} requires --format vfssend2"));
            }
            arg.map(decode_send_hex::<16>)
                .transpose()
                .map(Option::unwrap_or_default)
                .map_err(|error| format!("invalid {flag}: {error}"))
        };
        Ok(Self {
            pool: parse(args.pool_id.as_deref(), "--pool-id")?,
            dataset: parse(args.dataset_id.as_deref(), "--dataset-id")?,
        })
    }
}

#[cfg(feature = "replication-io")]
fn resolve_incremental_from_root(
    key_bytes: [u8; 24],
    fs: &mut LocalFileSystem,
) -> Result<tidefs_local_filesystem::CommittedRootSummary, String> {
    let tid = u64::from_le_bytes(key_bytes[0..8].try_into().unwrap());
    let gen = u64::from_le_bytes(key_bytes[8..16].try_into().unwrap());
    let csum = u64::from_le_bytes(key_bytes[16..24].try_into().unwrap());

    fs.resolve_incremental_send_base(tid, gen, tidefs_local_object_store::IntegrityDigest64(csum))
        .map_err(|err| format!("resolve --from-root: {err}"))
}

enum CanonicalSnapshotOp {
    Create,
    Rollback,
}
fn publish_canonical_snapshot(
    op: CanonicalSnapshotOp,
    target: &NamedSnapshotTarget,
    devices: Option<&[PathBuf]>,
    member: &str,
    options: &CanonicalSnapshotMember,
) -> Result<tidefs_local_member::RootStamp, String> {
    use super::pool::canonical_id;
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity};
    let Some([path]) = devices else {
        return Err("canonical snapshot requires exactly one member path".into());
    };
    let (src, snap) = target
        .target
        .split_once('@')
        .ok_or("expected DATASET_ID@SNAPSHOT_ID")?;
    let id = MemberIdentity {
        pool: canonical_id(&target.pool)?,
        member: canonical_id(member)?,
    };
    let run = match op {
        CanonicalSnapshotOp::Create => LocalPool::snapshot_dataset_offline,
        CanonicalSnapshotOp::Rollback => LocalPool::rollback_volume_offline,
    };
    run(
        path,
        id,
        options.expectation(),
        DatasetId(canonical_id(src)?),
        canonical_id(snap)?,
    )
    .map_err(|e| match e {
        tidefs_local_member::Error::NoSpace => format!(
            "{e}: offline snapshot creation and rollback need two append frames after takeover. \
             Check the member with: tidefsctl pool status {} --canonical-member {member} \
             --check-append-space --devices <path>",
            target.pool
        ),
        other => other.to_string(),
    })
}

fn handle_canonical_snapshot(
    op: CanonicalSnapshotOp,
    target: &NamedSnapshotTarget,
    devices: Option<&[PathBuf]>,
    member: &str,
    options: &CanonicalSnapshotMember,
) {
    let (operation, confirmation) = match op {
        CanonicalSnapshotOp::Create => ("create", "Snapshot created at verified generation"),
        CanonicalSnapshotOp::Rollback => ("rollback", "Volume snapshot rollback: verified generation"),
    };
    let stamp = publish_canonical_snapshot(op, target, devices, member, options)
        .unwrap_or_else(|error| volume_snapshot_exit(operation, error, false));
    let generation = stamp.generation;
    let delivery = {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{confirmation} {generation}").and_then(|()| stdout.flush())
    };
    if let Err(error) = delivery {
        let digest = blake3::Hash::from_bytes(stamp.digest).to_hex();
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr,
            "tidefsctl snapshot {operation}: {confirmation} {generation} for '{}/{}' on member {member}, root digest {digest}; failed to write stdout: {error}",
            target.pool, target.target,
        );
        process::exit(1);
    }
}

fn handle_create(args: SnapshotCreateArgs) {
    let _guard = super::authz::require_local_only("snapshot create");
    if let Some(member) = &args.canonical.canonical_member {
        handle_canonical_snapshot(
            CanonicalSnapshotOp::Create,
            &args.target,
            args.devices.as_deref(),
            member,
            &args.canonical,
        );
        return;
    }
    handle_snapshot_create(args.target, args.devices.as_deref());
}

fn handle_get(args: SnapshotGetArgs) {
    use tidefs_dataset_lifecycle::DatasetType;
    use tidefs_local_filesystem::operator_properties::snapshot_properties;

    let SnapshotGetArgs { target, property, devices, json } = args;
    let live_args = super::live_owner::live_admin_args([
        ("target", LivePoolAdminArg::String(target.target.clone())),
        ("property", LivePoolAdminArg::String(property.clone())),
    ]);
    let Some(devices) = devices.as_deref() else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot", "get", &target.pool, json, live_args,
        );
    };
    let report = |runtime: &PoolRuntime| {
        let response = snapshot_properties(
            runtime, &target.target, &property, json, crate::output::units(),
        );
        match response.body {
            LivePoolAdminResponseBody::Error { message, .. } => Err(message),
            _ => Ok(response),
        }
    };
    let result = inspect_exported_snapshot(
        &target, devices, "get", json, live_args,
        |runtime, options| match snapshot_source_type(&runtime, &target.source)? {
            DatasetType::Volume => report(&runtime),
            DatasetType::Filesystem => {
                let fs = open_exported_snapshot_filesystem(runtime, options, &target, "snapshot get")?;
                fs.verify_retained_snapshot(snapshot_name_in_target(&target)).map_err(|error| error.to_string())?;
                report(fs.pool_runtime())
            }
            DatasetType::Snapshot => Err(format!("snapshot source '{}' is itself a snapshot", target.source)),
        },
    );
    match result.and_then(CompletedInspection::require_release) {
        Ok(response) => crate::output::print_property_report(response, json),
        Err(error) => {
            let reason = exported_snapshot_inspection_error(error);
            if json {
                crate::output::write_property_json_refusal("get", &reason);
                process::exit(1);
            }
            volume_snapshot_exit("get", reason, false)
        }
    }
}

enum OfflineSnapshotScrub {
    Filesystem(SnapshotSummary),
    Volume(VolumeScrubReport),
}

fn scrub_exported_volume_snapshot(runtime: &PoolRuntime, target: &str) -> Result<OfflineSnapshotScrub, String> {
    let mut scrub = runtime.begin_volume_snapshot_scrub(target)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("snapshot '{target}' no longer selects a volume"))?;
    loop {
        if let Some(report) = scrub.step(runtime).map_err(|error| error.to_string())? {
            return Ok(OfflineSnapshotScrub::Volume(report));
        }
    }
}

fn handle_scrub(args: SnapshotScrubArgs) {
    use tidefs_dataset_lifecycle::DatasetType;

    let SnapshotScrubArgs { target, devices, json } = args;
    let live_args = super::live_owner::live_admin_args([(
        "target", LivePoolAdminArg::String(target.target.clone()),
    )]);
    let Some(devices) = devices.as_deref() else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot", "scrub", &target.pool, json, live_args,
        );
    };
    let mut identity = None;
    let result = inspect_exported_snapshot(
        &target, devices, "scrub", json, live_args,
        |runtime, options| {
            let pool_uuid = runtime.pool().pool_guid();
            let (scope, result) = match snapshot_source_type(&runtime, &target.source)? {
                DatasetType::Volume => ("retained-volume-snapshot",
                    scrub_exported_volume_snapshot(&runtime, &target.target)),
                DatasetType::Filesystem => ("retained-filesystem-snapshot",
                    open_exported_snapshot_filesystem(runtime, options, &target, "snapshot scrub")
                        .and_then(|fs| fs.scrub_retained_snapshot(snapshot_name_in_target(&target))
                            .map(OfflineSnapshotScrub::Filesystem)
                            .map_err(|error| error.to_string())),
                ),
                DatasetType::Snapshot => return Err(format!("snapshot source '{}' is itself a snapshot", target.source)),
            };
            identity = Some((pool_uuid, scope));
            result
        },
    );
    // Keep scope for a completed scan, or for a scan failure with clean release.
    if !matches!(&result, Ok(_) | Err(tidefs_pool_import::ImportError::Inspection { .. })) {
        identity = None;
    }
    let (result, claim_release_error) = match result {
        Ok(completed) => (Ok(completed.value), completed.claim_release.err()),
        Err(error) => (Err(exported_snapshot_inspection_error(error)), None),
    };
    let passed = result.is_ok() && claim_release_error.is_none();
    let selector = if let Some(name) = target.target.strip_prefix("root@") {
        format!("{}@{name}", target.pool)
    } else {
        format!("{}/{}", target.pool, target.target)
    };
    if json {
        let mut report = serde_json::json!({
            "pool": target.pool,
            "snapshot": selector,
            "pass": passed,
            "state_source": "offline-explicit-devices",
            "repair_attempted": false,
        });
        if let Some(error) = &claim_release_error {
            report["scan_pass"] = serde_json::json!(true);
            report["claim_release_error"] = serde_json::json!(error.to_string());
        }
        if let Some((pool_uuid, scope)) = identity {
            report["pool_uuid"] = serde_json::json!(super::pool::hex_guid(&pool_uuid));
            report["scope"] = serde_json::json!(scope);
        }
        match &result {
            Ok(OfflineSnapshotScrub::Filesystem(summary)) => {
                report["source_transaction_id"] = serde_json::json!(summary.source_transaction_id);
                report["source_generation"] = serde_json::json!(summary.source_generation);
            }
            Ok(OfflineSnapshotScrub::Volume(summary)) => {
                report["snapshot_generation"] = serde_json::json!(summary.snapshot_generation);
                report["volume_generation"] = serde_json::json!(summary.volume_generation);
                report["map_nodes"] = serde_json::json!(summary.map_nodes);
                report["span_leaves"] = serde_json::json!(summary.span_leaves);
                report["payloads"] = serde_json::json!(summary.payloads);
            }
            Err(error) => report["scan_error"] = serde_json::json!(error),
        }
        let output = {
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{report}").and_then(|()| stdout.flush())
        };
        if let Err(error) = output {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr, "snapshot scrub: {selector}: failed to write JSON report to stdout: {error}");
            let _ = writeln!(stderr, "{report}");
            process::exit(1);
        }
    } else {
        if let Some(error) = claim_release_error {
            let _ = writeln!(io::stderr().lock(), "snapshot scrub: {selector}: failed to release import claim: {error}");
        }
        match &result {
            Ok(OfflineSnapshotScrub::Filesystem(summary)) => write_snapshot_scrub_text(&selector, format_args!(
                "snapshot scrub: {selector} verified on exported Pool (transaction {}, generation {}); no repair attempted",
                summary.source_transaction_id, summary.source_generation,
            )),
            Ok(OfflineSnapshotScrub::Volume(summary)) => write_snapshot_scrub_text(&selector, format_args!(
                "snapshot scrub: {selector} verified on exported Pool (retained volume generation {}; {} map nodes, {} span leaves, {} payload references); no repair attempted",
                summary.volume_generation, summary.map_nodes, summary.span_leaves, summary.payloads,
            )),
            Err(error) => eprintln!("snapshot scrub: {selector} failed: {error}"),
        }
    }
    if !passed {
        process::exit(1);
    }
}

fn write_snapshot_scrub_text(selector: &str, report: std::fmt::Arguments<'_>) {
    let delivery = {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{report}").and_then(|()| stdout.flush())
    };
    if let Err(error) = delivery {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "snapshot scrub: {selector}: failed to write text report to stdout: {error}");
        let _ = writeln!(stderr, "{report}");
        process::exit(1);
    }
}

fn snapshot_name_in_target(target: &NamedSnapshotTarget) -> &str {
    target.target.rsplit_once('@').expect("parsed snapshot target").1
}

fn open_exported_snapshot_filesystem(
    runtime: PoolRuntime,
    options: &StoreOptions,
    target: &NamedSnapshotTarget,
    surface: &str,
) -> Result<LocalFileSystem, String> {
    let key = super::required_root_authentication_key(surface)?;
    LocalFileSystem::open_mounted_on_pool(
        runtime.into_pool(), &target.source, options.clone(),
        LocalStorageAllocatorPolicy::default(), key, RecoveryPolicy::ReadOnly,
    ).map_err(|error| format!("read-only filesystem open failed: {error}"))
}

fn inspect_exported_snapshot<T>(
    selector: &NamedSnapshotTarget,
    devices: &[PathBuf],
    operation: &str,
    json: bool,
    live_args: LivePoolAdminArgs,
    inspect: impl FnOnce(PoolRuntime, &StoreOptions) -> Result<T, String>,
) -> Result<CompletedInspection<T>, tidefs_pool_import::ImportError> {
    let NamedSnapshotTarget { pool, target, .. } = selector;
    with_exported_snapshot_pool(pool, devices, operation, json, live_args, |opened, options| {
        let runtime = PoolRuntime::open(opened).map_err(|error| error.to_string())?;
        runtime.dataset_catalog().snapshot_lookup(target)
            .map_err(|error| format!("snapshot '{target}' not found in the selected Pool catalog: {error}"))?;
        inspect(runtime, options)
    })
}

fn with_exported_snapshot_pool<T>(
    pool: &str,
    devices: &[PathBuf],
    operation: &str,
    json: bool,
    live_args: LivePoolAdminArgs,
    inspect: impl FnOnce(Pool, &StoreOptions) -> Result<T, String>,
) -> Result<CompletedInspection<T>, tidefs_pool_import::ImportError> {
    use tidefs_pool_import::ImportError;

    let config = read_snapshot_pool_config(pool, devices)
        .map_err(|msg| ImportError::Inspection { msg })?;
    super::live_owner::route_or_refuse_active_for_uuid_with_format_and_args(
        "snapshot", operation, pool, config.pool_uuid,
        config.state == tidefs_types_pool_label_core::PoolState::Active, json, live_args.clone(),
    );
    let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)
        .map_err(|msg| ImportError::Inspection { msg })?;
    let options = StoreOptions::default();
    match tidefs_pool_import::inspect_exported_pool_with_release(
        devices, std::path::Path::new("/run/tidefs/import"), config.pool_uuid, &metadata_dir, &options,
        |opened| {
            if opened.config().name != pool {
                return Err(ImportError::Inspection {
                    msg: "opened member name no longer matches the requested Pool".into(),
                });
            }
            inspect(opened, &options).map_err(|msg| ImportError::Inspection { msg })
        },
    ) {
        Err(ImportError::AlreadyImported { pool_uuid }) => {
            super::live_owner::route_imported_with_format_and_args(
                "snapshot", operation, pool, pool_uuid, json, live_args,
            )
        }
        result => result,
    }
}

fn exported_snapshot_inspection_error(error: tidefs_pool_import::ImportError) -> String {
    match error {
        tidefs_pool_import::ImportError::Inspection { msg } => msg,
        error => format!("offline Pool inspection refused: {error}"),
    }
}

fn handle_snapshot_create(target: NamedSnapshotTarget, devices: Option<&[PathBuf]>) {
    let NamedSnapshotTarget {
        pool,
        target,
        source,
    } = target;
    let live_args =
        super::live_owner::live_admin_args([("target", LivePoolAdminArg::String(target.clone()))]);
    let Some(devices) = devices.filter(|devices| !devices.is_empty()) else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot", "create", &pool, false, live_args,
        );
    };
    let (_, name) = target.rsplit_once('@').expect("parsed snapshot target");
    let response = |created: CreatedSnapshot| match created {
        CreatedSnapshot::Volume(summary) => format!("{} created", volume_snapshot_line(&summary)),
        CreatedSnapshot::Filesystem(summary) => format!(
            "snapshot '{}' (source tx={}, source gen={}, created gen={}) created",
            if source == "root" { &summary.name } else { &target },
            summary.source_transaction_id, summary.source_generation, summary.created_at_generation,
        ),
    };
    let created = with_admitted_snapshot_mutation(
        &pool, devices, "create", live_args,
        |read_only, options| inspect_offline_snapshot_create(read_only, options, &source, &target, name),
        |writable, options, admitted| match admitted {
            OfflineSnapshotCreate::Volume(id) => mutate_volume_snapshot(writable, |runtime| {
                runtime.create_admitted_volume_snapshot(&target, id).map(CreatedSnapshot::Volume)
            }),
            OfflineSnapshotCreate::Filesystem { key, dataset } => mutate_admitted_filesystem_snapshot(
                writable, &source, options, key, dataset, |fs| {
                    fs.check_offline_snapshot_create(name).map_err(|error| error.to_string())?;
                    fs.create_snapshot(name).map_err(|error| error.to_string()).map(CreatedSnapshot::Filesystem)
                },
            ),
        },
        |created| Some(response(created)),
    ).unwrap_or_else(|error| volume_snapshot_exit("create", error, false));
    print_exported_snapshot_confirmation("create", "creation", &pool, &target, &response(created));
}

enum OfflineSnapshotCreate {
    Volume(tidefs_dataset_lifecycle::DatasetId),
    Filesystem { key: RootAuthenticationKey, dataset: [u8; 16] },
}

enum CreatedSnapshot {
    Volume(VolumeSnapshotSummary),
    Filesystem(SnapshotSummary),
}

fn inspect_offline_snapshot_create(
    pool: Pool, options: &StoreOptions, source: &str, target: &str, name: &str,
) -> Result<OfflineSnapshotCreate, String> {
    use tidefs_dataset_lifecycle::DatasetType;

    let runtime = PoolRuntime::open(pool)
        .map_err(|error| format!("failed to inspect canonical Pool catalog: {error}"))?;
    match snapshot_source_type(&runtime, source)? {
        DatasetType::Volume => runtime.check_volume_snapshot_create(target)
            .map(OfflineSnapshotCreate::Volume).map_err(|error| error.to_string()),
        DatasetType::Filesystem => {
            let key = super::required_root_authentication_key("snapshot create")?;
            let fs = LocalFileSystem::open_mounted_on_pool(
                runtime.into_pool(), source, options.clone(), LocalStorageAllocatorPolicy::default(),
                key, RecoveryPolicy::ReadOnly,
            ).map_err(|error| format!("read-only filesystem preflight failed: {error}"))?;
            require_writable_snapshot_root(&fs)?;
            fs.check_offline_snapshot_create(name).map_err(|error| error.to_string())?;
            Ok(OfflineSnapshotCreate::Filesystem { key, dataset: fs.mounted_dataset_id() })
        }
        DatasetType::Snapshot => Err(format!(
            "snapshot source '{source}' is itself a snapshot, not a filesystem or volume"
        )),
    }
}

fn handle_snapshot_restore(target: NamedSnapshotTarget, devices: Option<&[PathBuf]>) {
    let NamedSnapshotTarget {
        pool,
        target,
        source,
    } = target;
    let live_args =
        super::live_owner::live_admin_args([("target", LivePoolAdminArg::String(target.clone()))]);
    let Some(devices) = devices.filter(|devices| !devices.is_empty()) else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot", "rollback", &pool, false, live_args,
        );
    };
    let response = rollback_exported_snapshot(&pool, devices, &source, &target, live_args)
        .unwrap_or_else(|error| volume_snapshot_exit("rollback", error, false));
    print_exported_snapshot_confirmation("rollback", "rollback", &pool, &target, &response);
}

fn print_exported_snapshot_confirmation(
    operation: &str,
    action: &str,
    pool: &str,
    target: &str,
    response: &str,
) {
    let delivery = {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{response}").and_then(|()| stdout.flush())
    };
    if let Err(error) = delivery {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "tidefsctl snapshot {operation}: failed to write {action} confirmation to stdout: {error}");
        let _ = writeln!(stderr, "tidefsctl snapshot {operation}: Pool '{pool}' exported after {action} of '{pool}/{target}': {response}");
        process::exit(1);
    }
}

enum OfflineRollbackTarget {
    Volume(DatasetRootRef),
    Filesystem {
        key: RootAuthenticationKey,
        snapshot: DatasetRootRef,
    },
}

fn retained_snapshot_reference(runtime: &PoolRuntime, target: &str) -> Result<DatasetRootRef, String> {
    let id = runtime
        .dataset_catalog()
        .snapshot_lookup(target)
        .map_err(|error| error.to_string())?;
    runtime
        .dataset_root(id)
        .copied()
        .ok_or_else(|| format!("snapshot '{target}' has no retained root"))
}

fn require_admitted_snapshot_reference(
    runtime: &PoolRuntime,
    target: &str,
    admitted: DatasetRootRef,
) -> Result<(), String> {
    match retained_snapshot_reference(runtime, target) {
        Ok(recovered) if recovered == admitted => Ok(()),
        Ok(_) => Err(format!("snapshot '{target}' changed identity during writable recovery")),
        Err(error) => Err(format!("snapshot '{target}' could not be revalidated after writable recovery: {error}")),
    }
}

fn restore_admitted_volume_snapshot(
    writable: Pool,
    target: &str,
    admitted: DatasetRootRef,
) -> Result<tidefs_pool_runtime::VolumeSnapshotRestoreResult, OfflineSnapshotError> {
    mutate_volume_snapshot(writable, |runtime| {
        require_admitted_snapshot_reference(runtime, target, admitted)?;
        runtime.restore_offline_volume_snapshot(target).map_err(|error| error.to_string())
    })
}

fn inspect_offline_rollback(
    pool: Pool,
    options: &StoreOptions,
    source: &str,
    target: &str,
) -> Result<OfflineRollbackTarget, String> {
    use tidefs_dataset_lifecycle::DatasetType;

    let runtime = PoolRuntime::open(pool)
        .map_err(|error| format!("failed to inspect canonical Pool catalog: {error}"))?;
    match snapshot_source_type(&runtime, source)? {
        DatasetType::Volume => {
            runtime.check_volume_snapshot_rollback(target).map_err(|error| error.to_string())?;
            retained_snapshot_reference(&runtime, target).map(OfflineRollbackTarget::Volume)
        }
        DatasetType::Filesystem => {
            let reference = retained_snapshot_reference(&runtime, target).map_err(|error| {
                format!("no filesystem snapshot '{target}' in the canonical Pool catalog: {error}")
            })?;
            let key = super::required_root_authentication_key("snapshot rollback")?;
            let fs = LocalFileSystem::open_mounted_on_pool(
                runtime.into_pool(), source, options.clone(),
                LocalStorageAllocatorPolicy::default(), key, RecoveryPolicy::ReadOnly,
            ).map_err(|error| format!("read-only filesystem preflight failed: {error}"))?;
            if fs.mounted_access_readonly().map_err(|error| error.to_string())? {
                return Err(format!("filesystem '{source}' is read-only"));
            }
            let snapshot = target.rsplit_once('@').expect("parsed snapshot target").1;
            fs.check_snapshot_rollback(snapshot).map_err(|error| error.to_string())?;
            Ok(OfflineRollbackTarget::Filesystem { key, snapshot: reference })
        }
        DatasetType::Snapshot => Err(format!(
            "snapshot source '{source}' is itself a snapshot, not a filesystem or volume"
        )),
    }
}

fn snapshot_source_type(
    runtime: &PoolRuntime,
    source: &str,
) -> Result<tidefs_dataset_lifecycle::DatasetType, String> {
    let catalog = runtime.dataset_catalog();
    let dataset_id = catalog.lookup(source).map_err(|_| {
        format!("snapshot source '{source}' does not exist in the canonical Pool catalog")
    })?;
    let (_, _, source_type, _, _, _) = catalog.get_by_id(&dataset_id)
        .ok_or_else(|| format!("snapshot source '{source}' lost its catalog identity"))?;
    Ok(source_type)
}

fn mutate_volume_snapshot<T, E: std::fmt::Display>(
    writable: Pool,
    apply: impl FnOnce(&mut PoolRuntime) -> Result<T, E>,
) -> Result<T, OfflineSnapshotError> {
    let mut runtime = PoolRuntime::open(writable).map_err(|error| {
        OfflineSnapshotError::NeedsReopen(format!("failed to open canonical Pool runtime: {error}"))
    })?;
    let result = apply(&mut runtime);
    // Destruction may select the requested root before reclaim handoff
    // fails. A successful destroy report still cannot authorize export.
    if runtime.publication_requires_reopen() {
        return Err(OfflineSnapshotError::NeedsReopen(match result {
            Ok(_) => "snapshot change published, but reclaim requires reopen".into(),
            Err(error) => error.to_string(),
        }));
    }
    result.map_err(|error| OfflineSnapshotError::Refused(error.to_string()))
}

fn rollback_exported_snapshot(
    pool: &str,
    devices: &[PathBuf],
    source: &str,
    target: &str,
    live_args: LivePoolAdminArgs,
) -> Result<String, String> {
    with_admitted_snapshot_mutation(
        pool, devices, "rollback", live_args,
        |pool, options| inspect_offline_rollback(pool, options, source, target),
        |pool, options, admitted| match admitted {
            OfflineRollbackTarget::Filesystem { key, snapshot } => {
                rollback_offline_filesystem(pool, source, target, options, key, snapshot)
            }
            OfflineRollbackTarget::Volume(snapshot) => {
                let result = restore_admitted_volume_snapshot(pool, target, snapshot)?;
                Ok(format!(
                    "volume snapshot '{}' restored to '{}' (size={} generation={} resize_generation={} snapshot_generation={})",
                    result.snapshot.path, result.snapshot.source_path,
                    crate::output::bytes(result.geometry.capacity_bytes), result.generation,
                    result.resize_generation, result.snapshot_generation,
                ))
            }
        },
        Some,
    )
}

fn offline_snapshot_reopen(error: String) -> String {
    format!("{error}; Pool not cleanly exported; reopen to establish the durable outcome")
}

fn release_snapshot_claim_for_recovery(
    owner: tidefs_pool_import::PoolImportOwner,
    error: String,
) -> String {
    let error = offline_snapshot_reopen(error);
    match owner.release_for_recovery() {
        Ok(()) => error,
        Err(release) => format!("{error}; release import claim for recovery: {release}"),
    }
}

fn finish_offline_snapshot_mutation<T>(
    result: Result<T, String>,
    exported: Result<(), tidefs_pool_import::ImportError>,
    confirmed_receipt: impl FnOnce(T) -> Option<String>,
) -> Result<T, String> {
    match (result, exported) {
        (result, Ok(())) => result,
        (result, Err(error @ tidefs_pool_import::ImportError::ExportedLabelsClaimRelease { .. })) => {
            let mutation = match result {
                Ok(value) => match confirmed_receipt(value) {
                    Some(receipt) => format!("snapshot change committed: {receipt}"),
                    None => "snapshot change committed".into(),
                },
                Err(refusal) => refusal,
            };
            Err(format!("{mutation}; {error}; inspect the local import claim before re-importing the Pool"))
        }
        (Ok(_), Err(error)) => Err(offline_snapshot_reopen(format!("export Pool: {error}"))),
        (Err(error), Err(export)) => Err(offline_snapshot_reopen(format!("{error}; additionally export Pool: {export}"))),
    }
}

fn with_admitted_snapshot_mutation<S, T>(
    pool: &str,
    devices: &[PathBuf],
    operation: &str,
    live_args: LivePoolAdminArgs,
    check: impl FnOnce(Pool, &StoreOptions) -> Result<S, String>,
    apply: impl FnOnce(Pool, StoreOptions, S) -> Result<T, OfflineSnapshotError>,
    confirmed_receipt: impl FnOnce(T) -> Option<String>,
) -> Result<T, String> {
    let config = scan_device_pool_config(pool, devices, operation);
    super::live_owner::route_or_refuse_active_for_uuid_with_args(
        "snapshot", operation, pool, config.pool_uuid,
        config.state == tidefs_types_pool_label_core::PoolState::Active, live_args.clone(),
    );
    let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)?;
    let mut owner = match tidefs_pool_import::pool_import_owned_for_fixed_roster(
        devices, std::path::Path::new("/run/tidefs/import"), config.pool_uuid,
    ) {
        Ok(owner) => owner,
        Err(tidefs_pool_import::ImportError::AlreadyImported { pool_uuid }) => {
            super::live_owner::route_imported_with_format_and_args(
                "snapshot", operation, pool, pool_uuid, false, live_args,
            )
        }
        Err(error) => return Err(format!("pool import failed: {error}")),
    };
    let options = StoreOptions::default();
    let preflight = (|| {
        let admitted = &owner.imported().config;
        if admitted.pool_name != pool || admitted.state != tidefs_types_pool_label_core::PoolState::Exported {
            return Err("opened member name or export state no longer matches the requested Pool".into());
        }
        let read_only = owner
            .open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::OfflineInspection)
            .map_err(|error| format!("read-only Pool preflight failed: {error}"))?;
        if read_only.config().name != pool {
            return Err("opened member name no longer matches the requested Pool".into());
        }
        check(read_only, &options)
    })();
    let admitted = match preflight {
        Ok(admitted) => admitted,
        Err(error) => return match owner.export() {
            Ok(()) => Err(error),
            Err(release) => Err(format!("{error}; release refused import claim: {release}")),
        },
    };

    let writable = match owner.open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::Writable) {
        Ok(writable) => writable,
        Err(error) => return Err(release_snapshot_claim_for_recovery(owner, format!("writable Pool open failed: {error}"))),
    };
    if let Err(error) = owner.activate_admitted_labels() {
        drop(writable);
        return Err(release_snapshot_claim_for_recovery(owner, format!("activate Pool labels: {error}")));
    }
    let result = apply(writable, options, admitted);
    let result = match result {
        // The operation has dropped its runtime. Keep labels unchanged and
        // let the next ordinary importer run recovery under its own claim.
        Err(OfflineSnapshotError::NeedsReopen(error)) => return Err(release_snapshot_claim_for_recovery(owner, error)),
        Err(OfflineSnapshotError::Refused(error)) => Err(error),
        Ok(value) => Ok(value),
    };
    finish_offline_snapshot_mutation(result, owner.export_offline(), confirmed_receipt)
}

fn rollback_offline_filesystem(
    writable: Pool,
    source: &str,
    target: &str,
    options: StoreOptions,
    key: RootAuthenticationKey,
    admitted: DatasetRootRef,
) -> Result<String, OfflineSnapshotError> {
    let snapshot = target.rsplit_once('@').expect("parsed snapshot target").1;
    let mut fs = LocalFileSystem::open_mounted_on_pool(
        writable, source, options, LocalStorageAllocatorPolicy::default(), key,
        RecoveryPolicy::default(),
    ).map_err(|error| OfflineSnapshotError::NeedsReopen(
        format!("failed to reopen filesystem '{source}': {error}"),
    ))?;
    let result = require_admitted_snapshot_reference(fs.pool_runtime(), target, admitted)
        .and_then(|()| fs.rollback_to_snapshot(snapshot).map_err(|error| error.to_string()));
    if let Err(error) = fs.ensure_mutation_allowed("close after snapshot rollback") {
        let detail = result.err().unwrap_or_else(|| error.to_string());
        return Err(OfflineSnapshotError::NeedsReopen(detail));
    }
    let closed = fs.close_mounted();
    match (result, closed) {
        (Ok(report), Ok(())) => Ok(format!(
            "rolled back to snapshot '{}' (generation {} -> {}, restored source gen {}, {} snapshot entries)",
            report.snapshot.name, report.generation_before, report.published_generation,
            report.restored_source_generation, report.snapshot_catalog_entries,
        )),
        (Err(error), Ok(())) => Err(error.into()),
        (result, Err(error)) => {
            let detail = match result {
                Ok(_) => format!("rollback published, but filesystem close failed: {error}"),
                Err(rollback) => format!("rollback failed: {rollback}; filesystem close also failed: {error}"),
            };
            Err(OfflineSnapshotError::NeedsReopen(detail))
        }
    }
}

enum OfflineDestroyTarget {
    Volume(DatasetRootRef),
    Filesystem {
        key: RootAuthenticationKey,
        dataset: [u8; 16],
        snapshot: DatasetRootRef,
    },
}

fn inspect_offline_snapshot_destroy(
    pool: Pool,
    options: &StoreOptions,
    target: &NamedSnapshotTarget,
) -> Result<OfflineDestroyTarget, String> {
    use tidefs_dataset_lifecycle::DatasetType;

    let runtime = PoolRuntime::open(pool)
        .map_err(|error| format!("failed to inspect canonical Pool catalog: {error}"))?;
    match snapshot_source_type(&runtime, &target.source)? {
        DatasetType::Volume => runtime.check_volume_snapshot_destroy(&target.target)
            .map(OfflineDestroyTarget::Volume).map_err(|error| error.to_string()),
        DatasetType::Filesystem => {
            let key = super::required_root_authentication_key("snapshot destroy")?;
            let fs = LocalFileSystem::open_mounted_on_pool(
                runtime.into_pool(), &target.source, options.clone(),
                LocalStorageAllocatorPolicy::default(), key, RecoveryPolicy::ReadOnly,
            ).map_err(|error| format!("read-only filesystem preflight failed: {error}"))?;
            require_writable_snapshot_root(&fs)?;
            fs.check_snapshot_delete(snapshot_name_in_target(target)).map_err(|error| error.to_string())?;
            let snapshot = retained_snapshot_reference(fs.pool_runtime(), &target.target)?;
            Ok(OfflineDestroyTarget::Filesystem { key, dataset: fs.mounted_dataset_id(), snapshot })
        }
        DatasetType::Snapshot => Err(format!(
            "snapshot source '{}' is itself a snapshot, not a filesystem or volume", target.source,
        )),
    }
}

fn destroy_offline_filesystem_snapshot(
    pool: Pool,
    options: StoreOptions,
    target: &NamedSnapshotTarget,
    key: RootAuthenticationKey,
    dataset: [u8; 16],
    snapshot: DatasetRootRef,
) -> Result<String, OfflineSnapshotError> {
    let mut fs = LocalFileSystem::open_mounted_on_pool(
        pool, &target.source, options, LocalStorageAllocatorPolicy::default(), key,
        RecoveryPolicy::default(),
    ).map_err(|error| OfflineSnapshotError::NeedsReopen(
        format!("failed to reopen filesystem '{}': {error}", target.source),
    ))?;
    let result = require_admitted_snapshot_filesystem(&fs, dataset)
        .and_then(|()| require_writable_snapshot_root(&fs))
        .and_then(|()| require_admitted_snapshot_reference(fs.pool_runtime(), &target.target, snapshot))
        .and_then(|()| fs.delete_snapshot(snapshot_name_in_target(target))
            .map_err(|error| error.to_string()));
    if fs.mutation_requires_reopen() {
        return Err(OfflineSnapshotError::NeedsReopen(
            result.err().unwrap_or_else(|| "snapshot deletion requires reopen".into()),
        ));
    }
    if let Err(close) = fs.close_mounted() {
        return Err(OfflineSnapshotError::NeedsReopen(match result {
            Ok(_) => format!("snapshot deletion published, but filesystem close failed: {close}"),
            Err(error) => format!("{error}; filesystem close also failed: {close}"),
        }));
    }
    result.map(|_| format!("filesystem snapshot '{}' destroyed", target.target)).map_err(Into::into)
}

fn handle_snapshot_destroy(target: NamedSnapshotTarget, devices: Option<&[PathBuf]>) {
    let live_args =
        super::live_owner::live_admin_args([("target", LivePoolAdminArg::String(target.target.clone()))]);
    let Some(devices) = devices.filter(|devices| !devices.is_empty()) else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot", "destroy", &target.pool, false, live_args,
        );
    };
    let response = with_admitted_snapshot_mutation(
        &target.pool, devices, "destroy", live_args,
        |pool, options| inspect_offline_snapshot_destroy(pool, options, &target),
        |pool, options, admitted| match admitted {
            OfflineDestroyTarget::Filesystem { key, dataset, snapshot } => {
                destroy_offline_filesystem_snapshot(pool, options, &target, key, dataset, snapshot)
            }
            OfflineDestroyTarget::Volume(admitted) => {
                let result = mutate_volume_snapshot(pool, |runtime| {
                    runtime.destroy_admitted_volume_snapshot(&target.target, admitted)
                })?;
                Ok(format!("{} logically destroyed\n{}", volume_snapshot_line(&result.snapshot),
                    super::dataset::volume_reclaim_line(&result.reclaim)))
            }
        },
        Some,
    ).unwrap_or_else(|error| volume_snapshot_exit("destroy", error, false));
    print_exported_snapshot_confirmation("destroy", "deletion", &target.pool, &target.target, &response);
}

fn volume_snapshot_line(summary: &VolumeSnapshotSummary) -> String {
    format!(
        "volume snapshot '{}' source='{}' kind=volume source_generation={} snapshot_generation={} size={} block_size={}",
        summary.path,
        summary.source_path,
        summary.source_generation,
        summary.snapshot_generation,
        crate::output::bytes(summary.geometry.capacity_bytes),
        crate::output::bytes(u64::from(summary.geometry.block_size_bytes)),
    )
}

fn volume_clone_line(summary: &VolumeCloneSummary) -> String {
    format!(
        "volume clone '{}' source_snapshot='{}' source_volume='{}' kind=volume promoted={} generation={} size={} block_size={}",
        summary.path,
        summary.source_snapshot_path,
        summary.source_volume_path,
        summary.promoted,
        summary.generation,
        crate::output::bytes(summary.geometry.capacity_bytes),
        crate::output::bytes(u64::from(summary.geometry.block_size_bytes)),
    )
}

pub(super) fn add_canonical_snapshot_rows(
    report: &mut serde_json::Value,
    view: &tidefs_local_member::PoolInventory,
) {
    use super::pool::canonical_hex;
    report["filesystem_snapshots"] = view.filesystem_snapshots.iter().map(|(src, snap, g)| serde_json::json!({
        "source_filesystem_id":canonical_hex(src.0), "snapshot_id":canonical_hex(*snap), "captured_generation":g.get()
    })).collect();
    report["volume_snapshots"] = view.volume_snapshots.iter().map(|(src, snap, g, size)| serde_json::json!({
        "source_volume_id":canonical_hex(src.0), "snapshot_id":canonical_hex(*snap), "captured_generation":g.get(), "volume_capacity_bytes":size
    })).collect();
}

pub(super) fn write_canonical_snapshot_rows(
    out: &mut impl io::Write,
    view: &tidefs_local_member::PoolInventory,
) -> io::Result<()> {
    use super::pool::canonical_hex;
    for (src, snap, g) in &view.filesystem_snapshots {
        writeln!(
            out,
            "  filesystem snapshot {}@{}: generation {g}",
            canonical_hex(src.0),
            canonical_hex(*snap)
        )?;
    }
    for (src, snap, g, size) in &view.volume_snapshots {
        writeln!(
            out,
            "  volume snapshot {}@{}: generation {g}, {size} logical bytes",
            canonical_hex(src.0),
            canonical_hex(*snap)
        )?;
    }
    Ok(())
}

fn list_canonical_snapshots(
    pool: &str,
    member: &str,
    devices: &[PathBuf],
    options: &CanonicalSnapshotMember,
    json: bool,
) -> Result<(), String> {
    let reader = super::pool::canonical_inventory_reader(pool, member, devices)?;
    let view = reader
        .inspect_inventory(options.expectation(), false)
        .map_err(|e| e.to_string())?;
    let stamp = view.stamp;
    let digest = blake3::Hash::from_bytes(stamp.digest).to_hex();
    if json {
        let mut report = serde_json::json!({"pool_id":pool.to_ascii_lowercase(), "member_id":member.to_ascii_lowercase(), "generation":stamp.generation.get(), "root_digest":digest.as_str()});
        add_canonical_snapshot_rows(&mut report, &view);
        write_offline_snapshot_list_stdout(None, |out| writeln!(out, "{report}"));
    } else {
        write_offline_snapshot_list_stdout(None, |out| {
            writeln!(
                out,
                "Snapshots of canonical pool {pool} at generation {}: {} filesystem, {} volume",
                stamp.generation,
                view.filesystem_snapshots.len(),
                view.volume_snapshots.len()
            )?;
            write_canonical_snapshot_rows(out, &view)
        });
    }
    Ok(())
}

fn handle_list(args: SnapshotListArgs) {
    if let Some(member) = &args.canonical.canonical_member {
        let result = list_canonical_snapshots(
            args.pool
                .as_deref()
                .expect("canonical member requires pool"),
            member,
            args.devices.as_deref().unwrap_or_default(),
            &args.canonical,
            args.json,
        );
        if let Err(e) = result {
            exit_offline_snapshot_list_error(e, args.json);
        }
        return;
    }
    if args.backing_dir.is_none() && args.devices.as_deref().is_none_or(<[_]>::is_empty) {
        let pool = args
            .pool
            .as_deref()
            .unwrap_or_else(|| volume_snapshot_exit("list", "pool is required".into(), args.json));
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot", "list", pool, args.json, LivePoolAdminArgs::default(),
        );
    }

    let mut inventory =
        if let (Some(pool), Some(devices)) = (args.pool.as_deref(), args.devices.as_deref()) {
            list_exported_pool_snapshots(pool, devices, args.json)
        } else {
            let fs = open_filesystem(
                args.backing_dir.as_ref(),
                args.pool.as_deref(),
                None,
                "list",
                RecoveryPolicy::ReadOnly,
            );
            list_filesystem_pool_snapshots(&fs)
                .unwrap_or_else(|error| exit_offline_snapshot_list_error(error, args.json))
        };
    inventory.filesystems.sort_by(|a, b| {
        a.created_at_generation
            .cmp(&b.created_at_generation)
            .then_with(|| a.name.cmp(&b.name))
    });
    if args.json {
        let report = tidefs_local_filesystem::snapshot_inventory_json(
            &inventory.pool_name, inventory.pool_uuid, &inventory.filesystems, &inventory.volumes,
        );
        write_offline_snapshot_list_stdout(None, |out| writeln!(out, "{report}"));
    } else {
        write_offline_snapshot_list_stdout(None, |out| {
            write_snapshot_list(out, &inventory.filesystems, &inventory.volumes)
        });
    }
}

struct SnapshotInventory {
    pool_name: String,
    pool_uuid: [u8; 16],
    filesystems: Vec<SnapshotDescriptor>,
    volumes: Vec<VolumeSnapshotSummary>,
}

impl SnapshotInventory {
    fn new(pool: &Pool) -> Self {
        Self {
            pool_name: pool.config().name.clone(),
            pool_uuid: pool.pool_guid(),
            filesystems: Vec::new(),
            volumes: Vec::new(),
        }
    }
}

fn list_exported_pool_snapshots(
    pool: &str,
    devices: &[PathBuf],
    json: bool,
) -> SnapshotInventory {
    use tidefs_pool_import::ImportError;

    let config = read_snapshot_pool_config(pool, devices)
        .unwrap_or_else(|error| exit_offline_snapshot_list_error(error, json));
    super::live_owner::route_or_refuse_active_for_uuid_with_format_and_args(
        "snapshot",
        "list",
        pool,
        config.pool_uuid,
        config.state == tidefs_types_pool_label_core::PoolState::Active,
        json,
        LivePoolAdminArgs::default(),
    );
    let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)
        .unwrap_or_else(|error| exit_offline_snapshot_list_error(error, json));
    let options = StoreOptions::default();
    let inspect = |read_only: Pool| -> Result<SnapshotInventory, String> {
        if read_only.config().name != pool {
            return Err("opened member name no longer matches the requested Pool".into());
        }
        let mut inventory = SnapshotInventory::new(&read_only);
        let mut runtime = PoolRuntime::open(read_only)
            .map_err(|error| format!("read-only Pool open failed: {error}"))?;
        let has_root = runtime
            .dataset_root(tidefs_pool_runtime::ROOT_DATASET_ID)
            .is_some_and(|root| root.kind == tidefs_pool_runtime::DatasetRootKind::Filesystem);
        let named: Vec<_> = runtime
            .dataset_catalog()
            .list_all()
            .into_iter()
            .filter(|(path, _, kind, _, _, _)| {
                path != "root" && *kind == tidefs_dataset_lifecycle::DatasetType::Filesystem
            })
            .map(|(path, ..)| path)
            .collect();
        inventory.volumes = runtime
            .list_volume_snapshots()
            .map_err(|error| format!("failed to list volume snapshots: {error}"))?;
        if !has_root && named.is_empty() {
            return Ok(inventory);
        }
        let key = super::required_root_authentication_key("snapshot list")?;
        for path in named {
            inventory.filesystems.extend(
                LocalFileSystem::inspect_named_filesystem_snapshots(&mut runtime, &path, key)
                    .map_err(|error| {
                    format!("failed to inspect filesystem '{path}' snapshots: {error}")
                })?,
            );
        }
        if has_root {
            let fs = LocalFileSystem::inspect_read_only_pool(
                runtime.into_pool(),
                options.clone(),
                key,
            )
            .map_err(|error| format!("read-only filesystem open failed: {error}"))?;
            inventory.filesystems
                .extend(fs.list_snapshots_extended_checked().map_err(|error| {
                    format!("failed to list filesystem snapshots: {error}")
                })?);
        }
        Ok(inventory)
    };
    let inspected = tidefs_pool_import::try_with_exported_read_only_pool(
        devices,
        std::path::Path::new("/run/tidefs/import"),
        config.pool_uuid,
        &metadata_dir,
        &options,
        |read_only| inspect(read_only).map_err(|msg| ImportError::Inspection { msg }),
    );
    match inspected {
        Ok(snapshots) => snapshots,
        Err(ImportError::Inspection { msg }) => exit_offline_snapshot_list_error(msg, json),
        Err(ImportError::AlreadyImported { pool_uuid }) => {
            super::live_owner::route_imported_with_format_and_args(
                "snapshot",
                "list",
                pool,
                pool_uuid,
                json,
                LivePoolAdminArgs::default(),
            )
        }
        Err(error) => exit_offline_snapshot_list_error(
            format!("offline Pool inspection refused: {error}"),
            json,
        ),
    }
}

fn list_filesystem_pool_snapshots(
    fs: &LocalFileSystem,
) -> Result<SnapshotInventory, String> {
    let mut inventory = SnapshotInventory::new(fs.pool_runtime().pool());
    inventory.filesystems = fs.list_snapshots_extended_checked()
        .map_err(|error| format!("failed to list filesystem snapshots: {error}"))?;
    inventory.volumes = fs.list_volume_snapshot_datasets()
        .map_err(|error| format!("failed to list volume snapshots: {error}"))?;
    Ok(inventory)
}

fn write_snapshot_list(
    out: &mut impl Write,
    filesystem_snapshots: &[SnapshotDescriptor],
    volume_snapshots: &[VolumeSnapshotSummary],
) -> io::Result<()> {
    if filesystem_snapshots.is_empty() && volume_snapshots.is_empty() {
        return writeln!(out, "no snapshots");
    }
    for descriptor in filesystem_snapshots {
        writeln!(out, "{}", snapshot_descriptor_line(descriptor))?;
    }
    for summary in volume_snapshots {
        writeln!(out, "{}", volume_snapshot_line(summary))?;
    }
    Ok(())
}

fn exit_offline_snapshot_list_error(reason: String, json: bool) -> ! {
    if !json {
        volume_snapshot_exit("list", reason, false);
    }
    let report = serde_json::json!({"ok": false, "operation": "list", "error": reason});
    write_offline_snapshot_list_stdout(Some(&reason), |out| writeln!(out, "{report}"));
    process::exit(1);
}

fn write_offline_snapshot_list_stdout(
    refusal: Option<&str>,
    write: impl FnOnce(&mut io::StdoutLock<'_>) -> io::Result<()>,
) {
    let output = {
        let mut stdout = io::stdout().lock();
        write(&mut stdout).and_then(|()| stdout.flush())
    };
    if let Err(error) = output {
        let mut stderr = io::stderr().lock();
        if let Some(reason) = refusal {
            let _ = writeln!(stderr, "tidefsctl snapshot list: {reason}");
        }
        let _ = writeln!(stderr, "tidefsctl snapshot list: failed to write stdout: {error}");
        process::exit(1);
    }
}

fn handle_clone(cmd: SnapshotCloneCommand) {
    match cmd {
        SnapshotCloneCommand::Create(args) => handle_clone_create(args),
        SnapshotCloneCommand::Delete(args) => handle_clone_delete(args),
        SnapshotCloneCommand::Promote(args) => handle_clone_promote(args),
    }
}

fn change_exported_volume_clone<A>(
    pool: &str,
    devices: &[PathBuf],
    operation: &str,
    live_args: LivePoolAdminArgs,
    inspect: impl FnOnce(&PoolRuntime) -> Result<A, String>,
    apply: impl FnOnce(&mut PoolRuntime, A) -> Result<String, String>,
) -> Result<String, String> {
    with_admitted_snapshot_mutation(
        pool, devices, operation, live_args,
        |pool, _| {
            let runtime = PoolRuntime::open(pool)
                .map_err(|error| format!("read-only catalog open failed: {error}"))?;
            inspect(&runtime)
        },
        |pool, _, admitted| mutate_volume_snapshot(pool, |runtime| apply(runtime, admitted)),
        Some,
    )
}

fn change_offline_volume_clone(
    pool: &str,
    devices: &[PathBuf],
    clone_name: &str,
    action: VolumeCloneChange,
    live_args: LivePoolAdminArgs,
    apply: impl FnOnce(&mut PoolRuntime, &str) -> tidefs_pool_runtime::Result<String>,
) -> String {
    let operation = match action {
        VolumeCloneChange::Promote => "clone-promote",
        VolumeCloneChange::Delete => "clone-delete",
    };
    let inspect = |runtime: &PoolRuntime| {
        runtime.admit_offline_volume_clone_change(clone_name, action)
            .map(|summary| (summary.clone_id, summary.source_snapshot_id))
            .map_err(|error| error.to_string())
    };
    change_exported_volume_clone(pool, devices, operation, live_args, inspect, |runtime, admitted| {
        let recovered = runtime.check_volume_clone_change(clone_name, action)
            .map_err(|error| error.to_string())?;
        if (recovered.clone_id, recovered.source_snapshot_id) != admitted {
            return Err("clone identity or lineage changed during writable recovery".into());
        }
        apply(runtime, clone_name).map_err(|error| error.to_string())
    })
    .unwrap_or_else(|error| volume_snapshot_exit(operation, error, false))
}

fn handle_clone_create(args: SnapshotCloneCreateArgs) {
    let _guard = super::authz::require_local_only("snapshot clone create");

    let (pool, clone_name, source_name) =
        parse_volume_clone_create_operands(&args.clone, &args.source)
            .unwrap_or_else(|error| volume_snapshot_exit("clone create", error, false));
    let devices = args.devices;
    let live_args = super::live_owner::live_admin_args([
        ("clone", LivePoolAdminArg::String(clone_name.clone())),
        ("source", LivePoolAdminArg::String(source_name.clone())),
    ]);
    let response = if let Some(devices) = devices.as_deref().filter(|devices| !devices.is_empty()) {
        change_exported_volume_clone(
            &pool, devices, "clone-create", live_args,
            |runtime| runtime.check_volume_clone_creation(&clone_name, &source_name)
                .map_err(|error| error.to_string()),
            |runtime, admitted| runtime.create_admitted_volume_clone(&clone_name, &source_name, admitted)
                .map(|summary| format!("{} created", volume_clone_line(&summary)))
                .map_err(|error| error.to_string()),
        )
        .unwrap_or_else(|error| volume_snapshot_exit("clone-create", error, false))
    } else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot",
            "clone-create",
            &pool,
            false,
            live_args,
        )
    };
    print_exported_snapshot_confirmation("clone create", "creation", &pool, &clone_name, &response);
}

fn handle_clone_delete(args: SnapshotCloneDeleteArgs) {
    let _guard = super::authz::require_local_only("snapshot clone delete");

    let crate::parser::DatasetTarget {
        pool,
        dataset: clone_name,
    } = crate::parser::parse_dataset_target(&args.clone)
        .unwrap_or_else(|error| volume_snapshot_exit("clone delete", error, false));
    let devices = args.devices;
    let live_args = super::live_owner::live_admin_args([(
        "clone",
        LivePoolAdminArg::String(clone_name.clone()),
    )]);
    let response = if let Some(devices) = devices.as_deref().filter(|devices| !devices.is_empty()) {
        change_offline_volume_clone(
            &pool, devices, &clone_name, VolumeCloneChange::Delete, live_args,
            |runtime, path| runtime.destroy_volume_clone(path).map(|result| format!(
                "{} logically destroyed\n{}", volume_clone_line(&result.clone),
                super::dataset::volume_reclaim_line(&result.reclaim),
            )),
        )
    } else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot",
            "clone-delete",
            &pool,
            false,
            live_args,
        )
    };
    print_exported_snapshot_confirmation("clone delete", "deletion", &pool, &clone_name, &response);
}

fn handle_clone_promote(args: SnapshotClonePromoteArgs) {
    let _guard = super::authz::require_local_only("snapshot clone promote");

    let crate::parser::DatasetTarget {
        pool,
        dataset: clone_name,
    } = crate::parser::parse_dataset_target(&args.clone)
        .unwrap_or_else(|error| volume_snapshot_exit("clone promote", error, false));
    let devices = args.devices;
    let live_args = super::live_owner::live_admin_args([(
        "clone",
        LivePoolAdminArg::String(clone_name.clone()),
    )]);
    let response = if let Some(devices) = devices.as_deref().filter(|devices| !devices.is_empty()) {
        change_offline_volume_clone(
            &pool, devices, &clone_name, VolumeCloneChange::Promote, live_args,
            |runtime, path| runtime.promote_volume_clone(path)
                .map(|summary| format!("{} promoted", volume_clone_line(&summary))),
        )
    } else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot",
            "clone-promote",
            &pool,
            false,
            live_args,
        )
    };
    print_exported_snapshot_confirmation("clone promote", "promotion", &pool, &clone_name, &response);
}

fn handle_bookmark(cmd: SnapshotBookmarkCommand) {
    match cmd {
        SnapshotBookmarkCommand::Create(args) => handle_bookmark_create(args),
        SnapshotBookmarkCommand::Delete(args) => handle_bookmark_delete(args),
    }
}

fn create_admitted_bookmark(
    fs: &mut LocalFileSystem,
    bookmark: &str,
    source: &str,
    admitted: BookmarkEntryIdentity,
) -> Result<BookmarkSummary, String> {
    let recovered = fs.check_bookmark_create(bookmark, source).map_err(|error| error.to_string())?;
    if recovered != admitted {
        return Err("bookmark source identity changed during writable recovery".into());
    }
    fs.create_bookmark(bookmark, source).map_err(|error| error.to_string())
}

fn delete_admitted_bookmark(
    fs: &mut LocalFileSystem,
    bookmark: &str,
    admitted: BookmarkEntryIdentity,
) -> Result<SnapshotSummary, String> {
    let recovered = fs.check_bookmark_delete(bookmark).map_err(|error| error.to_string())?;
    if recovered != admitted {
        return Err("bookmark identity changed during writable recovery".into());
    }
    fs.delete_bookmark(bookmark).map_err(|error| error.to_string())
}

fn handle_qualified_bookmark(raw: &str, source: Option<&str>, devices: Option<&[PathBuf]>) {
    let operation = if source.is_some() { "bookmark create" } else { "bookmark delete" };
    let target = parse_named_snapshot_target(raw)
        .and_then(|target| {
            if target.source == "root" {
                return Err("expected POOL/FILESYSTEM@BOOKMARK; use the separate POOL and BOOKMARK operands for the root".into());
            }
            Ok(target)
        })
        .unwrap_or_else(|error| volume_snapshot_exit(operation, error, false));
    let (_, bookmark) = target.target.rsplit_once('@').expect("parsed bookmark target");
    // Omit the legacy `bookmark` argument. An old owner must reject the
    // request, not treat the child bookmark as an edit to the Pool root.
    let mut args = super::live_owner::live_admin_args([("target", LivePoolAdminArg::String(target.target.clone()))]);
    if let Some(source) = source {
        args.0.insert("source".into(), LivePoolAdminArg::String(source.to_owned()));
    }
    let Some(devices) = devices else {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot", operation, &target.pool, false, args,
        );
    };
    if let Some(source) = source {
        let summary = change_exported_filesystem_snapshot(
            &target.pool, &target.source, devices, operation, args,
            |fs| fs.check_bookmark_create(bookmark, source).map(ControlFlow::Continue).map_err(|error| error.to_string()),
            |fs, admitted| create_admitted_bookmark(fs, bookmark, source, admitted),
            |summary| Some(bookmark_created_receipt(&target.target, &summary)),
        ).unwrap_or_else(|error| volume_snapshot_exit(operation, error, false));
        write_bookmark_receipt("create", Some(&target.pool), &bookmark_created_receipt(&target.target, &summary));
    } else {
        let summary = change_exported_filesystem_snapshot(
            &target.pool, &target.source, devices, operation, args,
            |fs| fs.check_bookmark_delete(bookmark).map(ControlFlow::Continue).map_err(|error| error.to_string()),
            |fs, admitted| delete_admitted_bookmark(fs, bookmark, admitted),
            |summary| Some(bookmark_deleted_receipt(&target.target, &summary)),
        ).unwrap_or_else(|error| volume_snapshot_exit(operation, error, false));
        write_bookmark_receipt("delete", Some(&target.pool), &bookmark_deleted_receipt(&target.target, &summary));
    }
}

fn handle_bookmark_create(args: SnapshotBookmarkCreateArgs) {
    let _guard = super::authz::require_local_only("snapshot bookmark create");

    if args.backing_dir.is_none() {
        if let [target, source] = args.operands.as_slice() {
            if target.contains('@') {
                return handle_qualified_bookmark(target, Some(source), args.devices.as_deref());
            }
        }
    }
    let (pool, bookmark_name, source_name) =
        parse_pair_snapshot_operands("bookmark create", args.backing_dir.as_ref(), &args.operands);
    let live_args = super::live_owner::live_admin_args([
        ("bookmark", LivePoolAdminArg::String(bookmark_name.clone())),
        ("source", LivePoolAdminArg::String(source_name.clone())),
    ]);
    let describe_error = |error| {
        format!("failed to create bookmark '{bookmark_name}' from '{source_name}': {error}")
    };
    let create = |fs: &mut LocalFileSystem| {
        fs.create_bookmark(&bookmark_name, &source_name)
            .map_err(|error| describe_error(error.to_string()))
    };
    let result = if let Some(devices) = args
        .devices
        .as_deref()
        .filter(|devices| !devices.is_empty())
    {
        let pool = pool
            .as_deref()
            .expect("explicit devices require a Pool name");
        change_exported_filesystem_snapshot(
            pool,
            "root",
            devices,
            "bookmark create",
            live_args,
            |fs| {
                fs.check_bookmark_create(&bookmark_name, &source_name)
                    .map(ControlFlow::Continue)
                    .map_err(|error| describe_error(error.to_string()))
            },
            |fs, admitted| create_admitted_bookmark(fs, &bookmark_name, &source_name, admitted)
                .map_err(describe_error),
            |summary| Some(bookmark_created_receipt(&summary.name, &summary)),
        )
    } else if let Some(pool) = pool.as_deref() {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot", "bookmark create", pool, false, live_args,
        );
    } else {
        let mut fs = open_filesystem_with_live_args(
            args.backing_dir.as_ref(),
            None,
            None,
            "bookmark create",
            RecoveryPolicy::default(),
            live_args,
        );
        create(&mut fs)
    };
    let summary =
        result.unwrap_or_else(|error| volume_snapshot_exit("bookmark create", error, false));
    write_bookmark_receipt("create", pool.as_deref(), &bookmark_created_receipt(&summary.name, &summary));
}

fn bookmark_created_receipt(name: &str, summary: &BookmarkSummary) -> String {
    format!(
        "bookmark '{}' created from '{}' (source tx={}, source gen={}, created gen={})",
        name,
        summary.source_snapshot,
        summary.source_transaction_id,
        summary.source_generation,
        summary.created_at_generation
    )
}

fn handle_bookmark_delete(args: SnapshotBookmarkDeleteArgs) {
    let _guard = super::authz::require_local_only("snapshot bookmark delete");

    if args.backing_dir.is_none() {
        if let [target] = args.operands.as_slice() {
            if target.contains('@') {
                return handle_qualified_bookmark(target, None, args.devices.as_deref());
            }
        }
    }
    let (pool, bookmark_name) =
        parse_named_snapshot_operands("bookmark delete", args.backing_dir.as_ref(), &args.operands);
    let live_args = super::live_owner::live_admin_args([(
        "bookmark",
        LivePoolAdminArg::String(bookmark_name.clone()),
    )]);
    let describe_error = |error| format!("failed to delete bookmark '{bookmark_name}': {error}");
    let delete = |fs: &mut LocalFileSystem| fs.delete_bookmark(&bookmark_name)
        .map_err(|error| describe_error(error.to_string()));
    let result = if let Some(devices) = args
        .devices
        .as_deref()
        .filter(|devices| !devices.is_empty())
    {
        let pool = pool
            .as_deref()
            .expect("explicit devices require a Pool name");
        change_exported_filesystem_snapshot(
            pool,
            "root",
            devices,
            "bookmark delete",
            live_args,
            |fs| {
                fs.check_bookmark_delete(&bookmark_name)
                    .map(ControlFlow::Continue)
                    .map_err(|error| describe_error(error.to_string()))
            },
            |fs, admitted| delete_admitted_bookmark(fs, &bookmark_name, admitted).map_err(describe_error),
            |summary| Some(bookmark_deleted_receipt(&summary.name, &summary)),
        )
    } else if let Some(pool) = pool.as_deref() {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot", "bookmark delete", pool, false, live_args,
        );
    } else {
        let mut fs = open_filesystem_with_live_args(
            args.backing_dir.as_ref(),
            None,
            None,
            "bookmark delete",
            RecoveryPolicy::default(),
            live_args,
        );
        delete(&mut fs)
    };
    let summary =
        result.unwrap_or_else(|error| volume_snapshot_exit("bookmark delete", error, false));
    write_bookmark_receipt("delete", pool.as_deref(), &bookmark_deleted_receipt(&summary.name, &summary));
}

fn bookmark_deleted_receipt(name: &str, summary: &SnapshotSummary) -> String {
    format!(
        "bookmark '{}' deleted (source tx={}, source gen={}, created gen={})",
        name,
        summary.source_transaction_id,
        summary.source_generation,
        summary.created_at_generation
    )
}

fn write_bookmark_receipt(operation: &str, pool: Option<&str>, receipt: &str) {
    let delivery = {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{receipt}").and_then(|()| stdout.flush())
    };
    if let Err(error) = delivery {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "tidefsctl snapshot bookmark {operation}: failed to write receipt to stdout: {error}");
        if let Some(pool) = pool {
            let _ = writeln!(stderr, "Pool '{pool}': {receipt}");
        } else {
            let _ = writeln!(stderr, "{receipt}");
        }
        process::exit(1);
    }
}

fn handle_hold(args: SnapshotHoldArgs) {
    let _guard = super::authz::require_local_only("snapshot hold");
    change_snapshot_hold(
        SnapshotHoldChange::Hold,
        args.backing_dir.as_ref(),
        args.devices.as_deref(),
        &args.operands,
    );
}

fn handle_release(args: SnapshotReleaseArgs) {
    let _guard = super::authz::require_local_only("snapshot release");
    change_snapshot_hold(
        SnapshotHoldChange::Release,
        args.backing_dir.as_ref(),
        args.devices.as_deref(),
        &args.operands,
    );
}

fn qualified_snapshot_hold_target(
    operation: &str,
    backing_dir: Option<&PathBuf>,
    operands: &[String],
) -> Option<(NamedSnapshotTarget, LivePoolAdminArgs)> {
    let [operand] = operands else { return None };
    if backing_dir.is_some() || !operand.split_once('@').is_some_and(|(source, _)| source.contains('/')) {
        return None;
    }
    let target = parse_named_snapshot_target(operand)
        .unwrap_or_else(|error| volume_snapshot_exit(operation, error, false));
    let args = super::live_owner::live_admin_args([
        ("target", LivePoolAdminArg::String(target.target.clone())),
        // Older owners would list all holds if name were absent. This
        // qualified name contains a slash and cannot match a bare name.
        ("name", LivePoolAdminArg::String(operand.clone())),
    ]);
    Some((target, args))
}

fn change_snapshot_hold(
    adjustment: SnapshotHoldChange,
    backing_dir: Option<&PathBuf>,
    devices: Option<&[PathBuf]>,
    operands: &[String],
) {
    let (operation, reply) = match adjustment {
        SnapshotHoldChange::Hold => ("hold", "held"),
        SnapshotHoldChange::Release => ("release", "released"),
    };
    let explicit = devices.filter(|devices| !devices.is_empty());
    let (pool, filesystem, name, live_args, qualified) =
        if let Some((target, live_args)) = qualified_snapshot_hold_target(operation, backing_dir, operands) {
            let name = snapshot_name_in_target(&target).to_owned();
            (Some(target.pool), target.source, name, live_args, Some(target.target))
        } else {
            let (pool, name) = parse_named_snapshot_operands(operation, backing_dir, operands);
            let live_args = super::live_owner::live_admin_args([("name", LivePoolAdminArg::String(name.clone()))]);
            (pool, "root".to_owned(), name, live_args, None)
        };
    let display = qualified.as_deref().unwrap_or(&name);
    let describe_error = |error| format!("failed to {operation} '{display}': {error}");
    let mutate = |fs: &mut LocalFileSystem, admitted| {
        apply_snapshot_hold_change(fs, &name, adjustment, admitted).map_err(describe_error)
    };
    let result = if let Some(devices) = explicit {
        let pool = pool.as_deref().expect("explicit devices require a Pool name");
        change_exported_filesystem_snapshot(
            pool,
            &filesystem, devices, operation, live_args,
            |fs| inspect_snapshot_hold_change(fs, &name, adjustment)
                .map(ControlFlow::Continue)
                .map_err(describe_error),
            |fs, admitted| mutate(fs, Some(admitted)),
            |info| Some(format!("'{pool}/{filesystem}@{name}' {reply} (holds={})", info.hold_count)),
        )
    } else if let Some(pool) = pool.as_deref() {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot", operation, pool, false, live_args,
        );
    } else {
        let mut fs = open_filesystem_with_live_args(
            backing_dir,
            None,
            None,
            operation,
            RecoveryPolicy::default(),
            live_args,
        );
        mutate(&mut fs, None)
    };
    let mut info = result.unwrap_or_else(|error| volume_snapshot_exit(operation, error, false));
    if let Some(target) = qualified {
        info.snapshot_name = target;
    }
    let delivery = {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{info} {reply}").and_then(|()| stdout.flush())
    };
    if let Err(error) = delivery {
        let target = match pool.as_deref() {
            Some(pool) => format!("{pool}/{filesystem}@{name}"),
            None => name,
        };
        let count = info.hold_count;
        let _ = writeln!(
            io::stderr().lock(),
            "tidefsctl snapshot {operation}: hold count committed for '{target}' (holds={count}); failed to write receipt to stdout: {error}"
        );
        process::exit(1);
    }
}

fn inspect_snapshot_hold_change(
    fs: &LocalFileSystem,
    name: &str,
    adjustment: SnapshotHoldChange,
) -> Result<DatasetRootRef, String> {
    fs.check_snapshot_hold_change(name, adjustment).map_err(|error| error.to_string())?;
    retained_snapshot_reference(fs.pool_runtime(), &format!("{}@{name}", fs.mounted_dataset_path()))
}

fn apply_snapshot_hold_change(
    fs: &mut LocalFileSystem,
    name: &str,
    adjustment: SnapshotHoldChange,
    admitted: Option<DatasetRootRef>,
) -> Result<HoldInfo, String> {
    if let Some(admitted) = admitted {
        require_admitted_snapshot_reference(
            fs.pool_runtime(), &format!("{}@{name}", fs.mounted_dataset_path()), admitted,
        )?;
    }
    match adjustment {
        SnapshotHoldChange::Hold => fs.hold_snapshot(name),
        SnapshotHoldChange::Release => fs.release_snapshot(name),
    }.map_err(|error| error.to_string())
}

fn require_writable_snapshot_root(fs: &LocalFileSystem) -> Result<(), String> {
    if fs.mounted_access_readonly().map_err(|error| error.to_string())? {
        return Err(format!("filesystem '{}' is read-only", fs.mounted_dataset_path()));
    }
    Ok(())
}

fn require_admitted_snapshot_filesystem(fs: &LocalFileSystem, dataset: [u8; 16]) -> Result<(), String> {
    if fs.mounted_dataset_id() != dataset {
        return Err(format!("filesystem '{}' changed identity during writable recovery", fs.mounted_dataset_path()));
    }
    Ok(())
}

fn change_exported_filesystem_snapshot<A, T>(
    pool: &str,
    filesystem: &str,
    devices: &[PathBuf],
    operation: &str,
    live_args: LivePoolAdminArgs,
    // A read-only result also carries the finding to report if release fails.
    inspect: impl FnOnce(&LocalFileSystem) -> Result<ControlFlow<(T, String), A>, String>,
    change: impl FnOnce(&mut LocalFileSystem, A) -> Result<T, String>,
    confirmed_receipt: impl FnOnce(T) -> Option<String>,
) -> Result<T, String> {
    let config = scan_device_pool_config(pool, devices, operation);
    super::live_owner::route_or_refuse_active_for_uuid_with_args(
        "snapshot",
        operation,
        pool,
        config.pool_uuid,
        config.state == tidefs_types_pool_label_core::PoolState::Active,
        live_args.clone(),
    );
    let metadata_dir = super::offline_pool::prepare_metadata_dir(&config.pool_uuid)?;
    let mut owner = match tidefs_pool_import::pool_import_owned_for_fixed_roster(
        devices,
        std::path::Path::new("/run/tidefs/import"),
        config.pool_uuid,
    ) {
        Ok(owner) => owner,
        Err(tidefs_pool_import::ImportError::AlreadyImported { pool_uuid }) => {
            super::live_owner::route_imported_with_format_and_args(
                "snapshot", operation, pool, pool_uuid, false, live_args,
            )
        }
        Err(error) => return Err(format!("pool import failed: {error}")),
    };
    let options = StoreOptions::default();
    let preflight = (|| {
        let read_only = owner
            .open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::OfflineInspection)
            .map_err(|error| format!("read-only Pool preflight failed: {error}"))?;
        if read_only.config().name != pool {
            return Err("opened member name no longer matches the requested Pool".into());
        }
        let key = super::required_root_authentication_key(&format!("snapshot {operation}"))?;
        let fs = LocalFileSystem::open_mounted_on_pool(
            read_only, filesystem, options.clone(), LocalStorageAllocatorPolicy::default(), key,
            RecoveryPolicy::ReadOnly,
        ).map_err(|error| format!("read-only filesystem preflight failed: {error}"))?;
        let plan = inspect(&fs)?;
        if matches!(plan, ControlFlow::Continue(_)) {
            require_writable_snapshot_root(&fs)?;
        }
        Ok((key, fs.mounted_dataset_id(), plan))
    })();
    let (key, dataset, admitted) = match preflight {
        Ok((_, _, ControlFlow::Break((report, finding)))) => {
            owner.export().map_err(|error| format!("release read-only import claim: {error}; {finding}"))?;
            return Ok(report);
        }
        Ok((key, dataset, ControlFlow::Continue(admitted))) => (key, dataset, admitted),
        Err(error) => {
            return match owner.export() {
                Ok(()) => Err(error),
                Err(release) => Err(format!("{error}; release refused import claim: {release}")),
            }
        }
    };

    let writable = match owner.open_fixed_roster_pool(&metadata_dir, &options, AdmittedPoolOpen::Writable) {
        Ok(writable) => writable,
        Err(error) => return Err(release_snapshot_claim_for_recovery(owner, format!("writable Pool open failed: {error}"))),
    };
    if let Err(error) = owner.activate_admitted_labels() {
        drop(writable);
        return Err(release_snapshot_claim_for_recovery(owner, format!("activate Pool labels: {error}")));
    }
    let result = match mutate_admitted_filesystem_snapshot(
        writable, filesystem, options, key, dataset, |fs| change(fs, admitted),
    ) {
        Ok(report) => Ok(report),
        Err(OfflineSnapshotError::Refused(error)) => Err(error),
        Err(OfflineSnapshotError::NeedsReopen(error)) => return Err(release_snapshot_claim_for_recovery(owner, error)),
    };
    finish_offline_snapshot_mutation(result, owner.export_offline(), confirmed_receipt)
}

fn mutate_admitted_filesystem_snapshot<T>(
    writable: Pool,
    filesystem: &str,
    options: StoreOptions,
    key: RootAuthenticationKey,
    dataset: [u8; 16],
    change: impl FnOnce(&mut LocalFileSystem) -> Result<T, String>,
) -> Result<T, OfflineSnapshotError> {
    let mut fs = LocalFileSystem::recover_admitted_filesystem_on_pool(writable, filesystem, dataset, options, key)
        .map_err(|error| OfflineSnapshotError::NeedsReopen(format!("writable filesystem open failed: {error}")))?;
    let result = require_writable_snapshot_root(&fs).and_then(|()| change(&mut fs));
    if fs.mutation_requires_reopen() {
        let error = result.err().unwrap_or_else(|| "filesystem requires reopen".into());
        return Err(OfflineSnapshotError::NeedsReopen(error));
    }
    let closed = fs
        .close_mounted()
        .map_err(|error| format!("close filesystem: {error}"));
    if let Err(close) = closed {
        let error = match result {
            Ok(_) => close,
            Err(error) => format!("{error}; additionally {close}"),
        };
        return Err(OfflineSnapshotError::NeedsReopen(error));
    }
    result.map_err(OfflineSnapshotError::Refused)
}

fn handle_holds(args: SnapshotHoldsArgs) {
    if let Some((target, live_args)) = qualified_snapshot_hold_target("holds", args.backing_dir.as_ref(), &args.operands) {
        let Some(devices) = args.devices.as_deref() else {
            super::live_owner::route_unique_reachable_owner_with_format_and_args(
                "snapshot", "holds", &target.pool, false, live_args,
            );
        };
        let info = with_exported_snapshot_pool(&target.pool, devices, "holds", false, live_args, |opened, _| {
            let mut runtime = PoolRuntime::open(opened)
                .map_err(|error| format!("read-only Pool open failed: {error}"))?;
            let key = super::required_root_authentication_key("snapshot holds")?;
            LocalFileSystem::inspect_named_filesystem_hold(&mut runtime, &target.source, snapshot_name_in_target(&target), key)
                .map_err(|error| format!("failed to inspect '{}': {error}", target.target))
        }).and_then(CompletedInspection::require_release)
            .unwrap_or_else(|error| volume_snapshot_exit("holds", exported_snapshot_inspection_error(error), false));
        print_snapshot_holds(std::slice::from_ref(&info));
        return;
    }
    let (pool, name) =
        parse_optional_snapshot_operand("holds", args.backing_dir.as_ref(), &args.operands);
    let live_args = super::live_owner::live_admin_args([(
        "name",
        super::live_owner::live_admin_optional_string(name.clone()),
    )]);
    let holds = if let Some(devices) = args
        .devices
        .as_deref()
        .filter(|devices| !devices.is_empty())
    {
        // Explicit members and the retired backing-dir argument are mutually exclusive.
        let pool = pool
            .as_deref()
            .expect("explicit devices require a Pool name");
        inspect_exported_snapshot_holds(pool, devices, name.as_deref(), live_args)
    } else if let Some(pool) = pool.as_deref() {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot", "holds", pool, false, live_args,
        );
    } else {
        let fs = open_filesystem_with_live_args(
            args.backing_dir.as_ref(),
            None,
            None,
            "holds",
            RecoveryPolicy::ReadOnly,
            live_args,
        );
        read_snapshot_holds(&fs, name.as_deref())
    }
    .unwrap_or_else(|error| volume_snapshot_exit("holds", error, false));
    print_snapshot_holds(&holds);
}

fn print_snapshot_holds(holds: &[HoldInfo]) {
    use std::io::{self, Write};

    let write = || -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        if holds.is_empty() {
            writeln!(stdout, "no snapshot holds")?;
        }
        for info in holds {
            writeln!(stdout, "{info}")?;
        }
        stdout.flush()
    };
    if let Err(error) = write() {
        volume_snapshot_exit("holds", format!("failed to write hold report to stdout: {error}"), false);
    }
}

fn inspect_exported_snapshot_holds(
    pool: &str,
    devices: &[PathBuf],
    name: Option<&str>,
    live_args: LivePoolAdminArgs,
) -> Result<Vec<HoldInfo>, String> {
    with_exported_snapshot_pool(pool, devices, "holds", false, live_args, |opened, options| {
        if name.is_none() {
            return list_exported_filesystem_holds(opened, options);
        }
        let key = super::required_root_authentication_key("snapshot holds")?;
        let fs = LocalFileSystem::inspect_read_only_pool(opened, options.clone(), key)
            .map_err(|error| format!("read-only filesystem open failed: {error}"))?;
        read_snapshot_holds(&fs, name)
    }).and_then(CompletedInspection::require_release).map_err(exported_snapshot_inspection_error)
}

fn list_exported_filesystem_holds(
    read_only: tidefs_local_object_store::pool::Pool,
    options: &StoreOptions,
) -> Result<Vec<HoldInfo>, String> {
    let mut runtime = PoolRuntime::open(read_only)
        .map_err(|error| format!("read-only Pool open failed: {error}"))?;
    let has_root = runtime.dataset_root(tidefs_pool_runtime::ROOT_DATASET_ID)
        .is_some_and(|root| root.kind == tidefs_pool_runtime::DatasetRootKind::Filesystem);
    let named: Vec<_> = runtime.dataset_catalog().list_all().into_iter()
        .filter(|(path, _, kind, ..)| path != "root" && *kind == tidefs_dataset_lifecycle::DatasetType::Filesystem)
        .map(|(path, ..)| path)
        .collect();
    let mut holds = Vec::new();
    if !has_root && named.is_empty() {
        return Ok(holds);
    }
    let key = super::required_root_authentication_key("snapshot holds")?;
    for path in named {
        holds.extend(LocalFileSystem::inspect_named_filesystem_holds(&mut runtime, &path, key)
            .map_err(|error| format!("failed to inspect filesystem '{path}' holds: {error}"))?);
    }
    if has_root {
        let fs = LocalFileSystem::inspect_read_only_pool(runtime.into_pool(), options.clone(), key)
            .map_err(|error| format!("read-only filesystem open failed: {error}"))?;
        holds.extend(fs.list_holds());
    }
    holds.sort_by(|a, b| a.snapshot_name.cmp(&b.snapshot_name));
    Ok(holds)
}

fn read_snapshot_holds(fs: &LocalFileSystem, name: Option<&str>) -> Result<Vec<HoldInfo>, String> {
    if let Some(name) = name {
        return fs
            .hold_info(name)
            .map(|info| vec![info])
            .map_err(|error| format!("failed to inspect '{name}': {error}"));
    }
    let mut holds = fs.list_holds();
    holds.sort_by(|a, b| a.snapshot_name.cmp(&b.snapshot_name));
    Ok(holds)
}

fn handle_prune(args: SnapshotPruneArgs) {
    use std::io::{self, Write};

    let _guard = super::authz::require_local_only("snapshot prune");

    let policy = match retention_policy_from_args(&args) {
        Ok(policy) => policy,
        Err(err) => {
            eprintln!("tidefsctl snapshot prune: {err}");
            process::exit(1);
        }
    };
    let live_args = super::live_owner::live_admin_args([
        (
            "keep_latest",
            super::live_owner::live_admin_optional_u64(args.keep_latest.map(|value| value as u64)),
        ),
        (
            "max_age_generations",
            super::live_owner::live_admin_optional_u64(args.max_age_generations),
        ),
    ]);
    let prune = |fs: &mut LocalFileSystem| {
        fs.prune_snapshots(policy.clone())
            .map_err(|error| format!("failed to prune snapshots: {error}"))
    };
    let report = if let Some(devices) = args.devices.as_deref().filter(|devices| !devices.is_empty()) {
        let pool = args.pool.as_deref().expect("explicit devices require a Pool name");
        change_exported_filesystem_snapshot(
            pool,
            "root",
            devices,
            "prune",
            live_args,
            |fs| fs.inspect_offline_snapshot_prune(policy.clone())
                .map(|inspection| inspection.map_break(|report| {
                    let finding = format!("no snapshots pruned:\n{report}");
                    (report, finding)
                }))
                .map_err(|error| error.to_string()),
            |fs, admission| fs.prune_admitted_snapshots(admission)
                .map_err(|error| format!("failed to prune snapshots: {error}")),
            |report| Some(report.to_string()),
        )
    } else if let Some(pool) = args.pool.as_deref() {
        super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "snapshot", "prune", pool, false, live_args,
        );
    } else {
        let mut fs = open_filesystem_with_live_args(
            args.backing_dir.as_ref(),
            None,
            None,
            "prune",
            RecoveryPolicy::default(),
            live_args,
        );
        prune(&mut fs)
    };

    let report = report.unwrap_or_else(|err| {
        eprintln!("tidefsctl snapshot prune: {err}");
        process::exit(1);
    });
    let delivery = {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{report}").and_then(|()| stdout.flush())
    };
    if let Err(error) = delivery {
        let mut stderr = io::stderr().lock();
        let count = report.pruned_snapshots.len();
        if count == 0 {
            let _ = writeln!(stderr, "tidefsctl snapshot prune: no snapshots pruned; failed to write report to stdout: {error}");
        } else {
            let _ = writeln!(stderr, "tidefsctl snapshot prune: deletions committed (count={count}, generation={}); failed to write report to stdout: {error}", report.published_generation);
        }
        let _ = writeln!(stderr, "{report}");
        process::exit(1);
    }
}

fn handle_prune_scheduled(cmd: SnapshotPruneScheduledCommand) {
    let (action, args) = match cmd {
        SnapshotPruneScheduledCommand::Policy(args) => ("policy", args),
        SnapshotPruneScheduledCommand::Plan(args) => ("plan", args),
        SnapshotPruneScheduledCommand::Enable(args) => ("enable", args),
        SnapshotPruneScheduledCommand::Disable(args) => ("disable", args),
        SnapshotPruneScheduledCommand::Status(args) => ("status", args),
        SnapshotPruneScheduledCommand::Refusals(args) => ("refusals", args),
        SnapshotPruneScheduledCommand::Results(args) => ("results", args),
    };
    let _guard = match action {
        "enable" => Some(super::authz::require_local_only("snapshot prune-scheduled enable")),
        "disable" => Some(super::authz::require_local_only("snapshot prune-scheduled disable")),
        _ => None,
    };
    super::live_owner::route_unique_reachable_owner_with_format_and_args(
        "snapshot", "prune-scheduled", &args.pool, false,
        super::live_owner::live_admin_args([("action", LivePoolAdminArg::String(action.into()))]),
    );
}

fn handle_destroy(args: SnapshotDestroyArgs) {
    let _guard = super::authz::require_local_only("snapshot destroy");
    handle_snapshot_destroy(args.target, args.devices.as_deref());
}

fn handle_rollback(args: SnapshotRollbackArgs) {
    let _guard = super::authz::require_local_only("snapshot rollback");
    if let Some(member) = &args.canonical.canonical_member {
        handle_canonical_snapshot(
            CanonicalSnapshotOp::Rollback,
            &args.target,
            args.devices.as_deref(),
            member,
            &args.canonical,
        );
        return;
    }
    handle_snapshot_restore(args.target, args.devices.as_deref());
}

fn handle_export(args: SnapshotExportArgs) {
    use tidefs_pool_import::ImportError;

    let _guard = super::authz::require_local_only("snapshot export");

    let NamedSnapshotTarget { pool: pool_name, target, source } =
        parse_named_snapshot_target(&args.snapshot_name)
            .unwrap_or_else(|error| volume_snapshot_exit("export", error, false));
    let (_, snapshot_name) = target.split_once('@').expect("canonical snapshot target");

    // Both selectors require an exported Pool. The legacy store directory
    // only locates a development member; it does not select a live owner.
    let members = if let Some(members) = args.devices {
        members
    } else if let Some(ref store_path) = args.store_path {
        if source != "root" {
            volume_snapshot_exit("export", "named filesystem snapshot exports require --devices".into(), false);
        }
        if super::offline_pool::is_runtime_pool_path(store_path) {
            volume_snapshot_exit(
                "export",
                "--store cannot name imported-Pool runtime state; use exported Pool members".into(),
                false,
            );
        }
        vec![LocalFileSystem::default_development_device_path(store_path)]
    } else {
        volume_snapshot_exit("export", "provide --devices MEMBER... or a legacy --store DIRECTORY".into(), false);
    };

    let selected = scan_device_pool_config(&pool_name, &members, "export");
    if !selected.missing_indices.is_empty() {
        volume_snapshot_exit("export", "snapshot export requires the complete exported Pool roster".into(), false);
    }
    let metadata_dir = super::offline_pool::metadata_dir("snapshot", "export", &selected.pool_uuid);
    let config = tidefs_posix_filesystem_adapter_daemon::MountConfig {
        encryption: None,
        backing_dir: args.store_path.unwrap_or_else(|| metadata_dir.clone()),
        mountpoint: args.export_path.clone(),
        pool_name: Some(pool_name.clone()),
        pool_redundancy_policy: tidefs_local_object_store::PoolRedundancyPolicy::default(),
        pool_uuid: None,
        foreground: true,
        debug: false,
        read_only: false,
        rebuild_only: false,
        writeback_cache: false,
        coherency_profile:
            tidefs_posix_filesystem_adapter_daemon::coherency_profile::CoherencyProfile::Writeback,
        block_devices: None,
        import_owner: None,
        dataset_path: Some(source),
        snapshot_name: Some(snapshot_name.to_owned()),
        mount_authority: tidefs_posix_filesystem_adapter_daemon::MountAuthority::standalone(),
        runtime: tidefs_posix_filesystem_adapter_daemon::MountRuntimeOptions::default(),
    };

    let exported = tidefs_pool_import::try_with_exported_pool(
        &members, std::path::Path::new("/run/tidefs/import"), selected.pool_uuid, &metadata_dir, &StoreOptions::default(),
        |pool| {
            if pool.config().name != pool_name {
                return Err(ImportError::Inspection {
                    msg: "opened member name no longer matches the requested Pool".into(),
                });
            }
            if pool.topology_status().missing_members != 0 {
                return Err(ImportError::Inspection {
                    msg: "snapshot export requires the complete exported Pool roster".into(),
                });
            }
            tidefs_posix_filesystem_adapter_daemon::run_claimed_snapshot_export(config, pool)
                .map_err(|msg| ImportError::Inspection { msg })
        },
    );
    if let Err(error) = exported {
        match error {
            ImportError::Inspection { msg } => eprintln!("tidefsctl snapshot export: {msg}"),
            error => eprintln!("tidefsctl snapshot export: offline Pool inspection refused: {error}"),
        }
        process::exit(1);
    }
}

fn live_snapshot_output_arg(output: Option<&Path>) -> Result<LivePoolAdminArg, String> {
    let Some(output) = output else {
        return Ok(LivePoolAdminArg::Null);
    };
    // The local owner need not share the caller's working directory. Do not
    // canonicalize: the output may not exist, and symlinks keep their meaning.
    let path = std::path::absolute(output)
        .map_err(|error| format!("resolve output {}: {error}", output.display()))?;
    let path = path.to_str().ok_or("live snapshot output path must be valid UTF-8")?;
    Ok(LivePoolAdminArg::String(path.to_owned()))
}

fn handle_extract(args: SnapshotExtractArgs) {
    let _guard = super::authz::require_local_only("snapshot extract");
    if let Some(devices) = args.devices.as_deref() {
        extract_exported_snapshot_file(&args, devices)
            .unwrap_or_else(|error| volume_snapshot_exit("extract", error, false));
        return;
    }
    let (pool_name, snapshot_arg) = match args.snapshot_name.split_once('@') {
        Some((source, _)) if source.contains('/') => {
            let named = parse_named_snapshot_target(&args.snapshot_name)
                .unwrap_or_else(|error| volume_snapshot_exit("extract", error, false));
            // An older owner requires snapshot_name and cannot mistake a named
            // request for a request to read its primary filesystem.
            (named.pool, ("target", LivePoolAdminArg::String(named.target)))
        }
        Some((pool, snap)) if !pool.is_empty() && !snap.is_empty() => {
            (pool.to_string(), ("snapshot_name", LivePoolAdminArg::String(snap.to_string())))
        }
        _ => {
            eprintln!(
                "tidefsctl snapshot extract: invalid snapshot name '{}'; expected POOL@SNAPSHOT or POOL/FILESYSTEM@SNAPSHOT",
                args.snapshot_name
            );
            process::exit(1);
        }
    };
    let file_path = match LocalFileSystem::normalize_snapshot_extract_path(&args.file_path) {
        Ok(path) => path,
        Err(err) => {
            eprintln!(
                "tidefsctl snapshot extract: invalid file path '{}': {err}",
                args.file_path
            );
            process::exit(1);
        }
    };

    #[cfg(target_os = "linux")]
    if args.output.is_none() {
        extract_live_snapshot_stdout(&pool_name, snapshot_arg, file_path)
            .unwrap_or_else(|error| volume_snapshot_exit("extract", error, false));
        return;
    }

    let output = live_snapshot_output_arg(args.output.as_deref())
        .unwrap_or_else(|error| volume_snapshot_exit("extract", error, false));
    if let Some(path) = args.output.as_deref() {
        tidefs_local_filesystem::check_new_snapshot_output(path).unwrap_or_else(|error| {
            volume_snapshot_exit("extract", format!("failed to write output {}: {error}", path.display()), false)
        });
    }
    super::live_owner::route_unique_reachable_owner_with_format_and_args(
        "snapshot",
        "extract",
        &pool_name,
        false,
        super::live_owner::live_admin_args([
            snapshot_arg,
            ("file_path", LivePoolAdminArg::String(file_path)),
            ("output", output),
        ]),
    );
}

#[cfg(target_os = "linux")]
fn extract_live_snapshot_stdout(
    pool: &str, snapshot: (&'static str, LivePoolAdminArg), file_path: String,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    let parent = std::env::temp_dir();
    let temp_error = |error| format!("prepare stdout spool in {}: {error}", parent.display());
    let dir = std::fs::File::open(&parent).map_err(temp_error)?;
    if rustix::fs::fstatfs(&dir).map_err(io::Error::from).map_err(temp_error)?.f_type as u32 == 0x6573_5546 {
        return Err("live snapshot spool requires a non-FUSE temporary directory; set TMPDIR to a host directory".into());
    }
    let spool = tempfile::Builder::new()
        .prefix(".tidefs-extract-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(&parent).map_err(temp_error)?;
    let path = spool.path().join("file");
    let args = super::live_owner::live_admin_args([
        snapshot,
        ("file_path", LivePoolAdminArg::String(file_path)),
        ("output", live_snapshot_output_arg(Some(&path))?),
    ]);
    super::live_owner::request_live_snapshot_spool(pool, args)?;
    let mut file = std::fs::File::open(&path).map_err(|error| format!("open completed stdout spool: {error}"))?;
    let mut stdout = io::stdout().lock();
    io::copy(&mut file, &mut stdout).and_then(|_| stdout.flush())
        .map_err(|error| format!("write stdout: {error}"))
}

fn extract_exported_snapshot_file(args: &SnapshotExtractArgs, members: &[PathBuf]) -> Result<(), String> {
    use tidefs_local_filesystem::StagedSnapshotOutput;

    let NamedSnapshotTarget { pool, target, source } = parse_named_snapshot_target(&args.snapshot_name)?;
    let (_, snapshot) = target.split_once('@').expect("canonical snapshot target");
    let path = LocalFileSystem::normalize_snapshot_extract_path(&args.file_path)
        .map_err(|error| format!("invalid file path '{}': {error}", args.file_path))?;
    let output_error = |path: &Path, error: std::io::Error| {
        format!("failed to write output {}: {error}", path.display())
    };
    if let Some(output) = args.output.as_deref() {
        tidefs_local_filesystem::check_new_snapshot_output(output)
            .map_err(|error| output_error(output, error))?;
    }

    let selected = read_snapshot_pool_config(&pool, members)?;
    if !selected.missing_indices.is_empty() {
        return Err("snapshot extract requires the complete exported Pool roster".into());
    }
    let key = RootAuthenticationKey::from_environment().map_err(|error| error.to_string())?;
    let metadata_dir = super::offline_pool::metadata_dir("snapshot", "extract", &selected.pool_uuid);
    let options = StoreOptions::default();
    use tidefs_pool_import::ImportError;
    let stage = |opened: tidefs_local_object_store::pool::Pool| -> Result<StagedSnapshotOutput, String> {
        if opened.config().name != pool {
            return Err("opened member name no longer matches the requested Pool".into());
        }
        if opened.topology_status().missing_members != 0 {
            return Err("snapshot extract requires the complete exported Pool roster".into());
        }
        let filesystem = LocalFileSystem::open_mounted_on_pool(
            opened, &source, options.clone(), LocalStorageAllocatorPolicy::default(), key,
            RecoveryPolicy::ReadOnly,
        ).map_err(|error| format!("open snapshot filesystem '{source}': {error}"))?;
        filesystem.stage_snapshot_file(snapshot, &path, args.output.as_deref())
            .map_err(|error| error.to_string())
    };
    let extracted = tidefs_pool_import::try_with_exported_pool(
        members, Path::new("/run/tidefs/import"), selected.pool_uuid, &metadata_dir, &options,
        |opened| stage(opened).map_err(|msg| ImportError::Inspection { msg }),
    ).map_err(|error| match error {
        ImportError::Inspection { msg } => msg,
        error => format!("offline Pool inspection refused: {error}"),
    })?;

    // Expose no final file or stdout before releasing the Pool claim.
    match args.output.as_deref() {
        Some(path) => extracted.finish(std::io::sink()).map_err(|error| output_error(path, error)),
        None => extracted.finish(std::io::stdout().lock()).map_err(|error| format!("write stdout: {error}")),
    }
}

#[cfg(feature = "replication-io")]
fn snapshot_send_live_args(args: &SnapshotSendArgs) -> Result<LivePoolAdminArgs, String> {
    Ok(super::live_owner::live_admin_args([
        ("output", live_snapshot_output_arg(args.output.as_deref())?),
        #[cfg(feature = "remote-snapshot")]
        (
            "target_addr",
            super::live_owner::live_admin_optional_string(
                args.target_addr.map(|addr| addr.to_string()),
            ),
        ),
        #[cfg(feature = "remote-snapshot")]
        (
            "node_id",
            super::live_owner::live_admin_optional_u64(args.node_id),
        ),
        #[cfg(feature = "remote-snapshot")]
        (
            "server_node_id",
            super::live_owner::live_admin_optional_u64(args.server_node_id),
        ),
        ("format", LivePoolAdminArg::String(args.format.label().into())),
        ("incremental", LivePoolAdminArg::Bool(args.incremental)),
        (
            "from_root",
            super::live_owner::live_admin_optional_string(args.from_root.clone()),
        ),
        (
            "pool_id",
            super::live_owner::live_admin_optional_string(args.pool_id.clone()),
        ),
        (
            "dataset_id",
            super::live_owner::live_admin_optional_string(args.dataset_id.clone()),
        ),
    ]))
}

#[cfg(feature = "replication-io")]
enum SnapshotSendDestination<'a> {
    File(&'a Path),
    #[cfg(feature = "remote-snapshot")]
    Remote {
        address: SocketAddr,
        output: Option<&'a Path>,
    },
}

#[cfg(feature = "replication-io")]
impl<'a> SnapshotSendDestination<'a> {
    fn from_args(args: &'a SnapshotSendArgs) -> Result<Self, &'static str> {
        let output = args.output.as_deref();
        #[cfg(feature = "remote-snapshot")]
        if let Some(address) = args.target_addr {
            return Ok(Self::Remote { address, output });
        }

        output.map(Self::File).ok_or(if cfg!(feature = "remote-snapshot") {
            "--output or --target-addr required"
        } else {
            "--output required"
        })
    }
}

#[cfg(feature = "replication-io")]
fn handle_send(args: SnapshotSendArgs) {
    let _guard = super::authz::require_local_only("snapshot send");
    let destination = SnapshotSendDestination::from_args(&args)
        .unwrap_or_else(|error| volume_snapshot_exit("send", error.into(), false));
    let header_ids = SnapshotSendHeaderIds::parse(&args)
        .unwrap_or_else(|error| volume_snapshot_exit("send", error, false));
    let base_key = if args.incremental {
        let value = args.from_root.as_deref().unwrap_or_else(|| {
            volume_snapshot_exit("send", "--from-root required for incremental send".into(), false)
        });
        Some(decode_send_hex::<24>(value).unwrap_or_else(|error| {
            volume_snapshot_exit("send", format!("invalid --from-root: {error}"), false)
        }))
    } else {
        None
    };

    match &destination {
        SnapshotSendDestination::File(path) => {
            tidefs_local_filesystem::check_new_snapshot_output(path).unwrap_or_else(|error| {
                volume_snapshot_exit("send", format!("output {}: {error}", path.display()), false)
            });
        }
        #[cfg(feature = "remote-snapshot")]
        SnapshotSendDestination::Remote { .. } => {
            if !matches!(args.format, SnapshotSendFormat::Vfssend2) {
                volume_snapshot_exit("send", "remote snapshot send requires --format vfssend2".into(), false);
            }
        }
    }

    let encoded = if let (Some(pool), Some(devices)) = (args.pool.as_deref(), args.devices.as_deref()) {
        #[cfg(target_os = "linux")]
        if let (SnapshotSendFormat::Vfssend1, SnapshotSendDestination::File(path)) = (args.format, &destination) {
            let result = with_exported_send_source(&args, pool, devices, |fs| {
                let base = base_key.map(|key| resolve_incremental_from_root(key, fs)).transpose()?;
                fs.stage_inspected_vfssend1(path, base.as_ref())
                    .map_err(|error| format!("stage stream for {}: {error}", path.display()))
            }).and_then(|(stage, bytes)| {
                // This runs only after the inspection surrendered the Pool claim.
                stage.finish(std::io::sink())
                    .map_err(|error| format!("failed to write stream to {}: {error}", path.display()))?;
                Ok(bytes)
            });
            let bytes = result.unwrap_or_else(|error| volume_snapshot_exit("send", error, false));
            report_snapshot_send_file(path, bytes, args.format);
            return;
        }
        if let (SnapshotSendFormat::Vfssend2, SnapshotSendDestination::File(path)) = (args.format, &destination) {
            let result = with_exported_send_source(&args, pool, devices, |fs| {
                let base = base_key.map(|key| resolve_incremental_from_root(key, fs)).transpose()?;
                fs.export_inspected_changed_records(base.as_ref())
                    .map_err(|error| format!("changed-record export failed: {error}"))
            }).and_then(|export| {
                // The exported capture owns its bytes and the Pool claim is gone.
                tidefs_local_filesystem::vfssend2_bridge::write_vfssend2_file(
                    export, header_ids.pool, header_ids.dataset, path,
                ).map_err(|error| format!("VFSSEND2 file export to {} failed: {error}", path.display()))
            });
            let bytes = result.unwrap_or_else(|error| volume_snapshot_exit("send", error, false));
            report_snapshot_send_file(path, bytes, args.format);
            return;
        }
        with_exported_send_source(&args, pool, devices, |fs| {
            encode_snapshot_send(args.format, &header_ids, base_key, fs, true)
        })
    } else {
        let live_args = snapshot_send_live_args(&args)
            .unwrap_or_else(|error| volume_snapshot_exit("send", error, false));
        if let Some(pool) = args.pool.as_deref() {
            super::live_owner::route_unique_reachable_owner_with_format_and_args(
                "snapshot", "send", pool, false, live_args,
            );
        }
        let mut fs = open_filesystem_with_live_args(
            args.backing_dir.as_ref(),
            args.pool.as_deref(),
            None,
            "send",
            RecoveryPolicy::default(),
            live_args,
        );
        encode_snapshot_send(args.format, &header_ids, base_key, &mut fs, false)
    }.unwrap_or_else(|error| volume_snapshot_exit("send", error, false));

    let output = match destination {
        SnapshotSendDestination::File(path) => path,
        #[cfg(feature = "remote-snapshot")]
        SnapshotSendDestination::Remote { address, output } => {
            push_snapshot_send(&args, address, output, &encoded);
            return;
        }
    };

    if let Err(err) = tidefs_local_filesystem::write_new_snapshot_output(output, &encoded) {
        eprintln!(
            "tidefsctl snapshot send: failed to write stream to {}: {err}",
            output.display()
        );
        process::exit(1);
    }

    report_snapshot_send_file(output, encoded.len() as u64, args.format);
}

#[cfg(feature = "replication-io")]
fn report_snapshot_send_file(output: &Path, bytes: u64, format: SnapshotSendFormat) {
    let size = crate::output::bytes(bytes);
    let format = format.label();
    let delivered = {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "wrote stream to {} ({size}, format={format})", output.display())
            .and_then(|()| stdout.flush())
    };
    if let Err(error) = delivered {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "tidefsctl snapshot send: wrote stream to {output:?} ({size}, format={format})");
        let _ = writeln!(stderr, "tidefsctl snapshot send: failed to write receipt to stdout: {error}");
        process::exit(1);
    }
}

#[cfg(feature = "remote-snapshot")]
fn push_snapshot_send(
    args: &SnapshotSendArgs,
    addr: SocketAddr,
    output: Option<&Path>,
    encoded: &[u8],
) {
    let response = match transport_request(args, addr, encoded) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("tidefsctl snapshot send: transport to {addr}: {e}");
            process::exit(1);
        }
    };

    let message = match parse_snapshot_push_reply(&response) {
        Some(SnapshotPushReply::Ack(message)) => message,
        Some(SnapshotPushReply::Error(message)) => {
            eprintln!("tidefsctl snapshot send: remote error: {message}");
            process::exit(1);
        }
        None => {
            eprintln!("tidefsctl snapshot send: bad response from {addr}");
            process::exit(1);
        }
    };

    // Receipt delivery must not interrupt the requested local copy.
    let copy_error = output.and_then(|path| {
        tidefs_local_filesystem::write_new_snapshot_output(path, encoded)
            .err().map(|error| (path, error))
    });
    let size = crate::output::bytes(encoded.len() as u64);
    let format = args.format.label();
    let receipt = format!("pushed stream to {addr}: {message} ({size}, format={format})");
    let delivery = {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{receipt}").and_then(|()| stdout.flush())
    };
    if let Some((path, error)) = copy_error {
        let _ = writeln!(io::stderr().lock(),
            "tidefsctl snapshot send: could not also write stream to {}: {error}", path.display());
    }
    if let Err(error) = delivery {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "tidefsctl snapshot send: failed to write remote receipt to stdout: {error}");
        let _ = writeln!(stderr, "{receipt}");
        process::exit(1);
    }
}

#[cfg(feature = "replication-io")]
fn with_exported_send_source<T>(
    args: &SnapshotSendArgs,
    pool: &str,
    devices: &[PathBuf],
    send: impl FnOnce(&mut LocalFileSystem) -> Result<T, String>,
) -> Result<T, String> {
    use tidefs_pool_import::ImportError;

    let config = scan_device_pool_config(pool, devices, "send");
    super::live_owner::route_or_refuse_active_for_uuid_with_lazy_args(
        "snapshot",
        "send",
        pool,
        config.pool_uuid,
        config.state == tidefs_types_pool_label_core::PoolState::Active,
        false,
        || snapshot_send_live_args(args)
            .unwrap_or_else(|error| volume_snapshot_exit("send", error, false)),
    );
    let metadata_dir = super::offline_pool::metadata_dir("snapshot", "send", &config.pool_uuid);
    let options = StoreOptions::default();
    let key = super::required_root_authentication_key("snapshot send")?;
    let inspected = tidefs_pool_import::try_with_exported_read_only_pool(
        devices,
        std::path::Path::new("/run/tidefs/import"),
        config.pool_uuid,
        &metadata_dir,
        &options,
        |read_only| {
            if read_only.config().name != pool {
                return Err(ImportError::Inspection {
                    msg: "opened member name no longer matches the requested Pool".into(),
                });
            }
            let mut fs = LocalFileSystem::inspect_read_only_pool(read_only, options.clone(), key)
                .map_err(|error| ImportError::Inspection {
                    msg: format!("read-only filesystem open failed: {error}"),
                })?;
            send(&mut fs).map_err(|msg| ImportError::Inspection { msg })
        },
    );
    match inspected {
        Ok(result) => Ok(result),
        Err(ImportError::AlreadyImported { pool_uuid }) => {
            super::live_owner::route_imported_with_format_and_args(
                "snapshot", "send", pool, pool_uuid, false, snapshot_send_live_args(args)?,
            )
        }
        Err(ImportError::Inspection { msg }) => Err(msg),
        Err(error) => Err(format!("offline Pool inspection refused: {error}")),
    }
}

#[cfg(feature = "replication-io")]
fn encode_snapshot_send(
    format: SnapshotSendFormat,
    header_ids: &SnapshotSendHeaderIds,
    base_key: Option<[u8; 24]>,
    fs: &mut LocalFileSystem,
    inspected: bool,
) -> Result<Vec<u8>, String> {
    let from_root = base_key.map(|key| resolve_incremental_from_root(key, fs)).transpose()?;
    let export = if inspected {
        fs.export_inspected_changed_records(from_root.as_ref())
    } else if let Some(from_root) = &from_root {
        fs.export_incremental_changed_records(from_root)
    } else {
        fs.export_changed_records()
    }.map_err(|error| format!("changed-record export failed: {error}"))?;
    use tidefs_local_filesystem::vfssend2_bridge::{
        export_incremental_vfssend2_from_changed_records, export_vfssend2_from_changed_records,
    };
    match format {
        SnapshotSendFormat::Vfssend1 => Ok(export.encode()),
        SnapshotSendFormat::Vfssend2 if from_root.is_some() => {
            export_incremental_vfssend2_from_changed_records(&export, header_ids.pool, header_ids.dataset)
                .map_err(|error| format!("VFSSEND2 export failed: {error}"))
        }
        SnapshotSendFormat::Vfssend2 => {
            export_vfssend2_from_changed_records(&export, header_ids.pool, header_ids.dataset)
                .map_err(|error| format!("VFSSEND2 export failed: {error}"))
        }
    }
}

#[cfg(feature = "replication-io")]
fn handle_receive(args: SnapshotReceiveArgs) {
    if let Some(path) = args.backing_dir.as_ref() {
        eprintln!(
            "tidefsctl snapshot receive: {}",
            crate::commands::retired_directory_pool_media_message(&path.display().to_string())
        );
        process::exit(1);
    }

    eprintln!(
        "tidefsctl snapshot receive: stream receive is unavailable for Pool '{}'; no changes made",
        args.pool
    );
    process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_prune_refuses_a_replacement_before_deleting_any_snapshot() {
        use tidefs_pool_import::create::{PoolCreateConfig, PoolCreator, RedundancyPolicy};

        let work = tempfile::tempdir().unwrap();
        let members = [work.path().join("member.img")];
        std::fs::File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
        let name = "prune-recreated-target";
        PoolCreator::create_pool(&members, &PoolCreateConfig {
            pool_name: name.into(), pool_guid: None, redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None, clustered: false,
        }).unwrap();
        let open = |policy| LocalFileSystem::open_with_block_devices_and_recovery_policy(
            work.path(), &members, name, PoolRedundancyPolicy::replicated(1),
            StoreOptions::default(), RootAuthenticationKey::from_bytes32([0x42; 32]), policy,
        ).unwrap();
        let admit = |fs: &LocalFileSystem| match fs
            .inspect_offline_snapshot_prune(SnapshotRetentionPolicy::retain_latest(1)).unwrap() {
                ControlFlow::Continue(admission) => admission,
                ControlFlow::Break(_) => panic!("expected a nonempty prune selection"),
            };
        let mut fs = open(RecoveryPolicy::default());
        for target in ["first", "replace", "latest"] {
            fs.create_snapshot(target).unwrap();
        }
        fs.close_mounted().unwrap();
        drop(fs);
        let fs = open(RecoveryPolicy::ReadOnly);
        let admitted = admit(&fs);
        let old = retained_snapshot_reference(fs.pool_runtime(), "root@replace").unwrap();
        drop(fs);

        // Keep the ordered deletion names but change the second exact target.
        let mut fs = open(RecoveryPolicy::default());
        fs.delete_snapshot("replace").unwrap();
        fs.delete_snapshot("latest").unwrap();
        fs.create_snapshot("replace").unwrap();
        fs.create_snapshot("latest").unwrap();
        assert_ne!(retained_snapshot_reference(fs.pool_runtime(), "root@replace").unwrap(), old);
        let generation = fs.pool_runtime().generation();
        let rows = fs.list_snapshots_checked().unwrap();
        let error = fs.prune_admitted_snapshots(admitted).unwrap_err();
        assert!(error.to_string().contains("deletion set changed during writable recovery"), "{error}");
        fs.close_mounted().unwrap();
        drop(fs);

        let fs = open(RecoveryPolicy::ReadOnly);
        assert_eq!(fs.pool_runtime().generation(), generation);
        assert_eq!(fs.list_snapshots_checked().unwrap(), rows);
        let admitted = admit(&fs);
        drop(fs);
        let mut fs = open(RecoveryPolicy::default());
        let report = fs.prune_admitted_snapshots(admitted).unwrap();
        assert_eq!(report.pruned_snapshots.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(), ["first", "replace"]);
        fs.close_mounted().unwrap();
        drop(fs);
        let fs = open(RecoveryPolicy::ReadOnly);
        assert_eq!(fs.list_snapshots_checked().unwrap(), report.retained_snapshots);
        assert_eq!(report.retained_snapshots[0].name, "latest");
    }

    #[test]
    fn offline_hold_changes_refuse_a_recreated_snapshot_at_the_admitted_name() {
        use SnapshotHoldChange::{Hold, Release};
        use tidefs_pool_import::create::{PoolCreateConfig, PoolCreator, RedundancyPolicy};

        let work = tempfile::tempdir().unwrap();
        let members = [work.path().join("member.img")];
        std::fs::File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
        let name = "hold-recreated-name";
        PoolCreator::create_pool(&members, &PoolCreateConfig {
            pool_name: name.into(), pool_guid: None, redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None, clustered: false,
        }).unwrap();
        let open = |policy| LocalFileSystem::open_with_block_devices_and_recovery_policy(
            work.path(), &members, name, PoolRedundancyPolicy::replicated(1),
            StoreOptions::default(), RootAuthenticationKey::from_bytes32([0x42; 32]), policy,
        ).unwrap();
        let target = "saved";
        let mut fs = open(RecoveryPolicy::default());
        fs.create_file("/payload", 0o600).unwrap();
        fs.create_snapshot(target).unwrap();
        fs.hold_snapshot(target).unwrap();
        fs.close_mounted().unwrap();
        drop(fs);

        let opened = open(RecoveryPolicy::ReadOnly);
        let admitted = inspect_snapshot_hold_change(&opened, target, Release).unwrap();
        assert_eq!(inspect_snapshot_hold_change(&opened, target, Hold).unwrap(), admitted);
        drop(opened);

        let mut fs = open(RecoveryPolicy::default());
        fs.hold_snapshot(target).unwrap();
        let released = apply_snapshot_hold_change(&mut fs, target, Release, Some(admitted)).unwrap();
        assert_eq!(released.hold_count, 1, "release must use the recovered count");
        fs.release_snapshot(target).unwrap();
        fs.delete_snapshot(target).unwrap();
        fs.replace_file("/payload", b"new file bytes").unwrap();
        fs.create_snapshot(target).unwrap();
        fs.hold_snapshot(target).unwrap();
        let replacement = inspect_snapshot_hold_change(&fs, target, Release).unwrap();
        assert_ne!(replacement, admitted);
        let generation = fs.pool_runtime().generation();

        for adjustment in [Hold, Release] {
            let error = apply_snapshot_hold_change(&mut fs, target, adjustment, Some(admitted)).unwrap_err();
            assert!(error.contains("changed identity"), "{error}");
        }
        fs.close_mounted().unwrap();
        drop(fs);
        let reopened = open(RecoveryPolicy::ReadOnly);
        assert_eq!(reopened.pool_runtime().generation(), generation);
        assert_eq!(reopened.hold_info(target).unwrap().hold_count, 1);
        assert_eq!(inspect_snapshot_hold_change(&reopened, target, Release).unwrap(), replacement);
        drop(reopened);
        let mut fs = open(RecoveryPolicy::default());
        assert_eq!(apply_snapshot_hold_change(&mut fs, target, Release, Some(replacement)).unwrap().hold_count, 0);
        fs.close_mounted().unwrap();
        drop(fs);
        assert_eq!(open(RecoveryPolicy::ReadOnly).hold_info(target).unwrap().hold_count, 0);
    }

    #[test]
    fn offline_bookmark_edits_refuse_same_name_replacements() {
        let work = tempfile::tempdir().unwrap();
        let open = || LocalFileSystem::open_with_root_authentication_key(
            work.path(), StoreOptions::default(), RootAuthenticationKey::from_bytes32([0x42; 32]),
        ).unwrap();
        let mut fs = open();
        fs.create_snapshot("source").unwrap();
        fs.create_bookmark("anchor", "source").unwrap();
        fs.close_mounted().unwrap();
        drop(fs);

        let mut fs = open();
        let source = fs.check_bookmark_create("new", "source").unwrap();
        let anchor = fs.check_bookmark_delete("anchor").unwrap();
        // A hold changes mutable metadata, not the admitted source identity.
        fs.hold_snapshot("source").unwrap();
        assert_eq!(fs.check_bookmark_create("new", "source").unwrap(), source);
        fs.release_snapshot("source").unwrap();
        fs.delete_bookmark("anchor").unwrap();
        fs.delete_snapshot("source").unwrap();
        fs.create_file("/later", 0o600).unwrap();
        fs.create_snapshot("source").unwrap();
        fs.create_bookmark("anchor", "source").unwrap();
        fs.close_mounted().unwrap();
        drop(fs);

        // Present the newer durable state to the same writer callbacks the CLI uses.
        let mut fs = open();
        let replacement_source = fs.check_bookmark_create("new", "source").unwrap();
        let replacement_anchor = fs.check_bookmark_delete("anchor").unwrap();
        assert_ne!(replacement_source, source);
        assert_ne!(replacement_anchor, anchor);
        assert_eq!(
            create_admitted_bookmark(&mut fs, "new", "source", source).unwrap_err(),
            "bookmark source identity changed during writable recovery",
        );
        assert_eq!(
            delete_admitted_bookmark(&mut fs, "anchor", anchor).unwrap_err(),
            "bookmark identity changed during writable recovery",
        );
        fs.close_mounted().unwrap();
        drop(fs);

        let mut fs = open();
        assert_eq!(fs.check_bookmark_delete("anchor").unwrap(), replacement_anchor);
        assert!(fs.snapshot_summary("new").is_err());
        create_admitted_bookmark(&mut fs, "new", "source", replacement_source).unwrap();
        delete_admitted_bookmark(&mut fs, "anchor", replacement_anchor).unwrap();
        fs.close_mounted().unwrap();
        drop(fs);

        let mut fs = open();
        assert_eq!(fs.list_bookmarks().iter().map(|row| row.name.as_str()).collect::<Vec<_>>(), ["new"]);
        fs.close_mounted().unwrap();
    }

    #[test]
    fn offline_snapshot_mutations_refuse_a_recreated_snapshot_at_the_admitted_name() {
        use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
        use tidefs_pool_import::create::{PoolCreateConfig, PoolCreator, RedundancyPolicy};

        let work = tempfile::tempdir().unwrap();
        let members = [work.path().join("member.img")];
        std::fs::File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
        let name = "rollback-recreated-name";
        PoolCreator::create_pool(&members, &PoolCreateConfig {
            pool_name: name.into(), pool_guid: None, redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None, clustered: false,
        }).unwrap();
        let options = StoreOptions::default();
        let policy = PoolRedundancyPolicy::replicated(1);
        let metadata = work.path().join("metadata");
        std::fs::create_dir(&metadata).unwrap();
        let open = || PoolRuntime::open_block_devices(&metadata, &members, name, policy, &options).unwrap();
        let inspect = || PoolRuntime::open_block_devices_read_only(&metadata, &members, name, policy, &options).unwrap();
        let mut runtime = open();
        runtime.create_volume("data", DatasetId::from_bytes([13; 16]), 4 << 20,
            Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let write = |runtime: &mut PoolRuntime, byte| {
            let mut volume = runtime.open_volume("data").unwrap();
            volume.write_blocks(runtime, 0, &[byte; 4096]).unwrap();
            volume.flush(runtime).unwrap();
        };
        let target = "data@saved";
        write(&mut runtime, 0x11);
        runtime.create_volume_snapshot(target).unwrap();
        write(&mut runtime, 0x22);
        drop(runtime);
        let admitted_destroy = inspect().check_volume_snapshot_destroy(target).unwrap();
        let admitted = match inspect_offline_rollback(inspect().into_pool(), &options, "data", target).unwrap() {
            OfflineRollbackTarget::Volume(reference) => reference,
            OfflineRollbackTarget::Filesystem { .. } => panic!("expected a volume snapshot"),
        };
        assert_eq!(admitted_destroy, admitted);

        // Publish a second selected state on the same roster, as a recovery
        // could present to the writer. It preserves the name, not the root.
        let mut runtime = open();
        runtime.destroy_volume_snapshot(target).unwrap();
        runtime.create_volume_snapshot(target).unwrap();
        write(&mut runtime, 0x33);
        let generation = runtime.generation();
        let replacement = retained_snapshot_reference(&runtime, target).unwrap();
        assert_ne!(replacement, admitted);
        assert!(matches!(
            runtime.destroy_admitted_volume_snapshot(target, admitted_destroy),
            Err(tidefs_pool_runtime::PoolRuntimeError::InvalidSnapshot(
                "destroy target changed identity during writable recovery"
            ))
        ), "destroy deleted a different snapshot");
        match restore_admitted_volume_snapshot(runtime.into_pool(), target, admitted) {
            Err(OfflineSnapshotError::Refused(error)) => assert!(error.contains("changed identity"), "{error}"),
            _ => panic!("rollback used a different snapshot"),
        }
        let reopened = inspect();
        assert_eq!(reopened.generation(), generation);
        assert_eq!(reopened.check_volume_snapshot_destroy(target).unwrap(), replacement);
        assert_eq!(reopened.open_volume("data").unwrap().read_blocks(&reopened, 0, 1).unwrap(), [0x33; 4096]);
        drop(reopened);

        assert!(restore_admitted_volume_snapshot(open().into_pool(), target, replacement).is_ok());
        let reopened = inspect();
        assert_eq!(reopened.open_volume("data").unwrap().read_blocks(&reopened, 0, 1).unwrap(), [0x22; 4096]);
        drop(reopened);

        let destroyed = open().destroy_admitted_volume_snapshot(target, replacement).unwrap();
        assert_eq!(destroyed.snapshot.snapshot_id, replacement.dataset_id);
        assert!(inspect().list_volume_snapshots().unwrap().is_empty());
    }

    #[cfg(feature = "remote-snapshot")]
    #[test]
    fn snapshot_push_accepts_ack_and_error_replies() {
        assert!(matches!(
            parse_snapshot_push_reply(b"VSNP\x04\x04\0\0\0done"),
            Some(SnapshotPushReply::Ack(message)) if message == "done"
        ));
        assert!(matches!(
            parse_snapshot_push_reply(b"VSNP\0\x04\0\0\0fail"),
            Some(SnapshotPushReply::Error(message)) if message == "fail"
        ));
    }

    #[cfg(feature = "remote-snapshot")]
    #[test]
    fn snapshot_push_rejects_non_reply_and_truncated_messages() {
        let push = build_push_message(b"data").unwrap();
        assert_eq!(push, b"VSNP\x01\x04\0\0\0data");
        assert!(parse_snapshot_push_reply(&push).is_none());
        assert!(parse_snapshot_push_reply(b"VSNP\x04\x04\0\0\0ok").is_none());
        assert!(parse_snapshot_push_reply(b"VSNP\x04\x05\0\0\0done").is_none());
    }

    fn test_snapshot_summary(name: &str) -> SnapshotSummary {
        SnapshotSummary {
            name: name.into(),
            source_transaction_id: 1,
            source_generation: 2,
            created_at_generation: 3,
            source_root: tidefs_local_filesystem::CommittedRootSummary {
                slot: 0,
                transaction_id: 1,
                generation: 2,
                next_inode_id: 3,
                inode_count: 4,
                superblock_checksum: tidefs_local_object_store::IntegrityDigest64(0),
                has_transaction_manifest: false,
                manifest_checksum: tidefs_local_object_store::IntegrityDigest64(0),
                manifest_entry_count: 0,
                has_root_authentication: false,
                root_authentication_policy_epoch: None,
                root_authentication_algorithm_suite_id: None,
                superblock_digest: None,
                manifest_digest: None,
                intent_coverage: None,
                root_authentication_code: None,
            },
        }
    }

    #[test]
    fn snapshot_create_args_bindings() {
        let args = SnapshotCreateArgs {
            canonical: Default::default(),
            target: "tank/root@before-upgrade".parse().unwrap(),
            devices: None,
        };
        assert_eq!(args.target.pool, "tank");
        assert_eq!(args.target.target, "root@before-upgrade");
        assert_eq!(args.target.source, "root");
    }

    #[test]
    fn snapshot_list_args_bindings() {
        let args = SnapshotListArgs {
            canonical: Default::default(),
            json: false,
            backing_dir: Some(PathBuf::from("/tmp/pool")),
            pool: None,
            devices: None,
        };
        assert_eq!(args.backing_dir, Some(PathBuf::from("/tmp/pool")));
    }

    #[test]
    fn snapshot_destroy_args_bindings() {
        let args = SnapshotDestroyArgs {
            target: "tank/root@mysnap".parse().unwrap(),
            devices: None,
        };
        assert_eq!(args.target.target, "root@mysnap");
    }

    #[test]
    fn snapshot_create_pool_args_bindings() {
        let args = SnapshotCreateArgs {
            canonical: Default::default(),
            target: "mypool/root@before-upgrade".parse().unwrap(),
            devices: Some(vec![PathBuf::from("/dev/sdb"), PathBuf::from("/dev/sdc")]),
        };
        assert_eq!(args.target.pool, "mypool");
        assert_eq!(args.target.target, "root@before-upgrade");
        assert_eq!(
            args.devices,
            Some(vec![PathBuf::from("/dev/sdb"), PathBuf::from("/dev/sdc")])
        );
    }

    #[test]
    fn volume_snapshot_target_uses_canonical_shared_command_shape() {
        let target = parse_canonical_snapshot_target("tank/vol@before").unwrap();
        assert_eq!(target, ("tank".into(), "vol@before".into(), "vol".into()));

        let target = parse_named_snapshot_target("tank@before").unwrap();
        assert_eq!(target.pool, "tank");
        assert_eq!(target.target, "root@before");
        assert_eq!(target.source, "root");
    }

    #[test]
    fn volume_snapshot_target_refuses_ambiguous_or_nested_snapshot_names() {
        assert!(parse_canonical_snapshot_target("tank/vol").is_err());
        assert!(parse_canonical_snapshot_target("tank/vol@snap/nested").is_err());
        assert!(parse_canonical_snapshot_target("tank/vol@snap@nested").is_err());
    }

    #[test]
    fn volume_clone_operands_require_a_volume_snapshot_in_the_destination_pool() {
        assert_eq!(
            parse_volume_clone_create_operands("tank/group/clone", "tank/group/vol@before")
                .unwrap(),
            (
                "tank".into(),
                "group/clone".into(),
                "group/vol@before".into()
            ),
        );
        assert!(
            parse_volume_clone_create_operands("tank/clone", "elsewhere/vol@before")
                .unwrap_err()
                .contains("same pool")
        );
        assert!(
            parse_volume_clone_create_operands("tank/clone", "tank@before")
                .unwrap_err()
                .contains("root filesystem snapshot")
        );
    }

    #[test]
    fn snapshot_destroy_default_args() {
        let cmd = SnapshotCommand::Destroy(SnapshotDestroyArgs {
            target: "tank/root@test".parse().unwrap(),
            devices: None,
        });
        match cmd {
            SnapshotCommand::Destroy(args) => {
                assert_eq!(args.target.target, "root@test");
            }
            SnapshotCommand::Create(_)
            | SnapshotCommand::List(_)
            | SnapshotCommand::Clone(_)
            | SnapshotCommand::Bookmark(_)
            | SnapshotCommand::Hold(_)
            | SnapshotCommand::Release(_)
            | SnapshotCommand::Holds(_)
            | SnapshotCommand::Prune(_)
            | SnapshotCommand::PruneScheduled(_)
            | SnapshotCommand::Rollback(_)
            | SnapshotCommand::Export(_)
            | SnapshotCommand::Extract(_)
            | SnapshotCommand::Scrub(_)
            | SnapshotCommand::Get(_) => {
                panic!("expected destroy command")
            }
            #[cfg(feature = "replication-io")]
            SnapshotCommand::Send(_) | SnapshotCommand::Receive(_) => {
                panic!("expected destroy command")
            }
        }
    }

    #[test]
    #[cfg(feature = "replication-io")]
    fn snapshot_send_args_bindings() {
        let args = SnapshotSendArgs {
            backing_dir: Some(PathBuf::from("/tmp/pool")),
            pool: None,
            devices: None,
            output: Some(PathBuf::from("/tmp/stream.vfssend1")),
            #[cfg(feature = "remote-snapshot")]
            target_addr: None,
            #[cfg(feature = "remote-snapshot")]
            node_id: None,
            #[cfg(feature = "remote-snapshot")]
            server_node_id: None,
            #[cfg(feature = "remote-snapshot")]
            transport_node_credential: None,
            #[cfg(feature = "remote-snapshot")]
            transport_trusted_peer_identity: None,
            format: SnapshotSendFormat::Vfssend1,
            incremental: false,
            from_root: None,
            pool_id: None,
            dataset_id: None,
        };
        assert_eq!(args.backing_dir, Some(PathBuf::from("/tmp/pool")));
        assert_eq!(args.output, Some(PathBuf::from("/tmp/stream.vfssend1")));
        #[cfg(feature = "remote-snapshot")]
        assert!(args.target_addr.is_none());
    }

    #[test]
    #[cfg(feature = "replication-io")]
    fn snapshot_receive_args_bindings() {
        let args = SnapshotReceiveArgs {
            pool: "mypool".into(),
            backing_dir: None,
            input: Some(PathBuf::from("/tmp/stream.vfssend1")),
            #[cfg(feature = "remote-snapshot")]
            source_addr: None,
            #[cfg(feature = "remote-snapshot")]
            node_id: None,
            #[cfg(feature = "remote-snapshot")]
            server_node_id: None,
            merge_policy: None,
        };
        assert_eq!(args.pool, "mypool");
        assert_eq!(args.backing_dir, None);
        assert_eq!(args.input, Some(PathBuf::from("/tmp/stream.vfssend1")));
        #[cfg(feature = "remote-snapshot")]
        assert!(args.source_addr.is_none());
    }

    #[test]
    fn snapshot_extended_line_reports_lifecycle_metadata() {
        let line = snapshot_descriptor_line(&SnapshotDescriptor {
            name: "clone-a".into(),
            kind: SnapshotKind::Clone,
            origin: Some("snap-a".into()),
            hold_count: 2,
            source_transaction_id: 7,
            source_generation: 9,
            created_at_generation: 11,
        });

        assert!(line.contains("kind=clone"));
        assert!(line.contains("origin='snap-a'"));
        assert!(line.contains("holds=2"));
        assert!(line.contains("source tx=7"));
        assert!(line.contains("source gen=9"));
        assert!(line.contains("created gen=11"));
    }

    #[test]
    fn snapshot_extended_line_reports_snapshot_retained_root_capacity() {
        let line = snapshot_descriptor_line(&SnapshotDescriptor {
            name: "snap-a".into(),
            kind: SnapshotKind::Snapshot,
            origin: None,
            hold_count: 0,
            source_transaction_id: 7,
            source_generation: 9,
            created_at_generation: 11,
        });

        assert!(line.contains("kind=snapshot"));
        assert!(line.contains("capacity_class=retained-root"));
        assert!(line.contains("lifecycle_state=unavailable"));
        assert!(line.contains("retained_root=yes"));
        assert!(line.contains("retained_byte_consumer=yes"));
        assert!(line.contains("pinned_snapshot_bytes=unavailable"));
        assert!(line.contains("deadlist_bytes=unavailable"));
        assert!(line.contains("reclaimable_bytes=unavailable"));
    }

    #[test]
    fn snapshot_extended_line_reports_clone_retained_root_capacity() {
        let line = snapshot_descriptor_line(&SnapshotDescriptor {
            name: "clone-a".into(),
            kind: SnapshotKind::Clone,
            origin: Some("snap-a".into()),
            hold_count: 2,
            source_transaction_id: 7,
            source_generation: 9,
            created_at_generation: 11,
        });

        assert!(line.contains("kind=clone"));
        assert!(line.contains("origin='snap-a'"));
        assert!(line.contains("capacity_class=retained-root"));
        assert!(line.contains("lifecycle_state=unavailable"));
        assert!(line.contains("retained_root=yes"));
        assert!(line.contains("retained_byte_consumer=yes"));
        assert!(line.contains("pinned_snapshot_bytes=unavailable"));
        assert!(line.contains("deadlist_bytes=unavailable"));
        assert!(line.contains("reclaimable_bytes=unavailable"));
    }

    #[test]
    fn snapshot_extended_line_reports_bookmark_as_non_retaining_anchor() {
        let line = snapshot_descriptor_line(&SnapshotDescriptor {
            name: "bookmark-a".into(),
            kind: SnapshotKind::Bookmark,
            origin: None,
            hold_count: 0,
            source_transaction_id: 7,
            source_generation: 9,
            created_at_generation: 11,
        });

        assert!(line.contains("kind=bookmark"));
        assert!(line.contains("capacity_class=metadata-anchor"));
        assert!(line.contains("lifecycle_state=not-applicable"));
        assert!(line.contains("retained_root=no"));
        assert!(line.contains("retained_byte_consumer=no"));
        assert!(line.contains("pinned_snapshot_bytes=not-applicable"));
        assert!(line.contains("deadlist_bytes=not-applicable"));
        assert!(line.contains("reclaimable_bytes=not-applicable"));
    }

    #[test]
    fn snapshot_prune_rejects_empty_retention_policy() {
        let args = SnapshotPruneArgs {
            backing_dir: None,
            pool: Some("mypool".into()),
            devices: None,
            keep_latest: None,
            max_age_generations: None,
        };

        let err = retention_policy_from_args(&args).expect_err("empty policy rejected");
        assert!(err.contains("no effective retention policy"));
    }

    #[test]
    fn snapshot_prune_accepts_combined_retention_policy() {
        let args = SnapshotPruneArgs {
            backing_dir: None,
            pool: Some("mypool".into()),
            devices: Some(vec![PathBuf::from("/dev/sdb")]),
            keep_latest: Some(3),
            max_age_generations: Some(42),
        };

        let policy = retention_policy_from_args(&args).expect("retention policy");
        assert_eq!(policy.max_count, Some(3));
        assert_eq!(policy.max_age_generations, Some(42));
    }

    #[test]
    fn snapshot_prune_report_lines_include_policy_counts_and_names() {
        let report = tidefs_local_filesystem::SnapshotRetentionReport {
            policy: SnapshotRetentionPolicy {
                max_count: Some(1),
                max_age_generations: Some(10),
            },
            evaluated_at_generation: 100,
            published_generation: 101,
            pruned_snapshots: vec![test_snapshot_summary("old")],
            retained_snapshots: vec![test_snapshot_summary("new")],
            skipped_held_snapshots: vec![test_snapshot_summary("held")],
            excluded_catalog_entries: 2,
        };

        let text = report.to_string();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(
            lines[0],
            "snapshot retention prune evaluated gen 100 -> published gen 101 (keep_latest=1, max_age_generations=10, pruned=1, retained=1, skipped held=1, excluded catalog entries=2)"
        );
        assert_eq!(lines[1], "pruned snapshots: old");
        assert_eq!(lines[2], "retained snapshots: new");
        assert_eq!(lines[3], "skipped held snapshots: held");
    }

    #[test]
    fn snapshot_export_args_bindings() {
        let args = SnapshotExportArgs {
            snapshot_name: "mypool@mysnap".into(),
            export_path: PathBuf::from("/mnt/snap"),
            devices: None,
            store_path: None,
        };
        assert_eq!(args.snapshot_name, "mypool@mysnap");
        assert_eq!(args.export_path, PathBuf::from("/mnt/snap"));
    }

    #[test]
    fn snapshot_extract_args_bindings() {
        let args = SnapshotExtractArgs {
            snapshot_name: "mypool@mysnap".into(),
            file_path: "/data/lostfile".into(),
            output: Some(PathBuf::from("/tmp/recovered")),
            devices: None,
        };
        assert_eq!(args.snapshot_name, "mypool@mysnap");
        assert_eq!(args.file_path, "/data/lostfile");
        assert_eq!(args.output, Some(PathBuf::from("/tmp/recovered")));
    }

    #[test]
    fn snapshot_extract_args_defaults_to_stdout() {
        let args = SnapshotExtractArgs {
            snapshot_name: "mypool@daily.0".into(),
            file_path: "/etc/config".into(),
            output: None,
            devices: None,
        };
        assert!(args.output.is_none());
    }

    #[test]
    fn snapshot_export_command_is_registered_in_enum() {
        let cmd = SnapshotCommand::Export(SnapshotExportArgs {
            snapshot_name: "mypool@snap1".into(),
            export_path: PathBuf::from("/mnt/snap"),
            devices: None,
            store_path: None,
        });
        match cmd {
            SnapshotCommand::Export(args) => {
                assert_eq!(args.snapshot_name, "mypool@snap1");
                assert_eq!(args.export_path, PathBuf::from("/mnt/snap"));
            }
            _ => panic!("expected export command"),
        }
    }

    #[test]
    fn snapshot_extract_command_is_registered_in_enum() {
        let cmd = SnapshotCommand::Extract(SnapshotExtractArgs {
            snapshot_name: "mypool@snap1".into(),
            file_path: "/data/file".into(),
            output: None,
            devices: None,
        });
        match cmd {
            SnapshotCommand::Extract(args) => {
                assert_eq!(args.snapshot_name, "mypool@snap1");
                assert_eq!(args.file_path, "/data/file");
            }
            _ => panic!("expected extract command"),
        }
    }
}
