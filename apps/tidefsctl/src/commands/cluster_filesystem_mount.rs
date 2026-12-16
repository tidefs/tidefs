// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::cluster_message;
use super::quorum::{identity, read_der};
use crate::commands::quorum_holder::{replay_return, report_return, return_grant, return_serial, route};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    RootCertStore,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    io::{self, Write},
    net::SocketAddr,
    num::NonZeroU64 as Nz,
    os::fd::AsFd,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tidefs_delegation_rpc::{authority::WriterWait, Access, GrantOffer, Holder, ReturnPermit, Scope, StoppedFuseWaiter, StoppedFuseWriter};
use tidefs_posix_filesystem_adapter_daemon::HandoffSignals;
use tidefs_pool_log::{
    transport::Peer,
    write_rpc::{Client, QueueResult, TryGrant},
    Domain,
};

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[path = "clustered_native_filesystem.rs"]
mod native;

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
enum Owner {
    Fuse,
    Kernel,
}

#[derive(clap::Args, Debug)]
pub struct Args {
    /// Existing empty directory for the uncached quorum attachment.
    mountpoint: PathBuf,
    /// Select FUSE or the experimental native flat-root rename/read profile.
    #[arg(long, value_enum, default_value = "fuse")]
    owner: Owner,
    /// Request recall and wait up to this many seconds for all grants to return.
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..=600))]
    handoff_timeout: Option<u64>,
    #[command(flatten)]
    cluster: ClusterFilesystem,
}

#[derive(clap::Args, Debug)]
pub struct RecoverReturnArgs {
    #[command(flatten)]
    cluster: ClusterFilesystem,
    /// Exact grant serial from the original holder. A missing row is not a receipt.
    #[arg(long)]
    grant: Nz,
    /// Recover a stopped Linux FUSE writer from its original local state.
    #[arg(long)]
    stopped_fuse: bool,
}

#[derive(clap::Args, Debug)]
pub struct RecoverHandoffArgs {
    #[command(flatten)]
    cluster: ClusterFilesystem,
}

#[derive(clap::Args, Debug)]
pub struct StatusArgs {
    #[command(flatten)]
    service: FilesystemService,
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args, Debug)]
pub(super) struct ClusterFilesystem {
    #[command(flatten)]
    service: FilesystemService,
    /// Private, existing holder state directory. Reusing an incarnation is refused.
    #[arg(long)]
    state_dir: PathBuf,
}

#[derive(clap::Args, Debug)]
struct FilesystemService {
    #[arg(long, value_parser = identity)]
    pool_id: [u8; 16],
    #[arg(long, value_parser = identity)]
    dataset_id: [u8; 16],
    /// Provisioned logical root, not a local member digest.
    #[arg(long)]
    root: blake3::Hash,
    #[arg(long, value_parser = identity)]
    holder_id: [u8; 16],
    #[arg(long)]
    holder_incarnation: Nz,
    #[arg(long)]
    ca: PathBuf,
    #[arg(long)]
    holder_certificate: PathBuf,
    #[arg(long)]
    holder_key: PathBuf,
    #[arg(long, num_args = 3, required = true)]
    service_address: Vec<SocketAddr>,
    #[arg(long, num_args = 3, required = true)]
    service_name: Vec<String>,
    #[arg(long, num_args = 3, required = true)]
    service_incarnation: Vec<Nz>,
    #[arg(long, num_args = 3, required = true)]
    service_certificate: Vec<PathBuf>,
}

fn invalid(text: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text)
}

impl ClusterFilesystem {
    pub(super) fn identity(&self) -> ([u8; 16], [u8; 16], [u8; 32]) {
        (self.service.pool_id, self.service.dataset_id, *self.service.root.as_bytes())
    }

    #[cfg(target_endian = "little")]
    pub(super) fn recover_card_return(
        self, expected: Scope, authority: [u8; 32], grant: Nz,
    ) -> io::Result<(Client, ReturnPermit)> {
        if self.identity() != (expected.pool, expected.dataset, authority)
            || self.service.holder_id != expected.holder
            || self.service.holder_incarnation != expected.incarnation
        {
            return Err(invalid("quorum card return does not match the recorded owner or seed"));
        }
        self.saved_return(grant).map(|(client, _, permit)| (client, permit))
    }

    fn saved_return(self, grant: Nz) -> io::Result<(Client, Scope, ReturnPermit)> {
        if !self.state_dir.is_absolute() {
            return Err(invalid("holder state must be an absolute owner-only directory"));
        }
        check_state_dir(&self.state_dir)?;
        let FilesystemClient { client, scope, roots, chain, key } = load_client(self.service)?;
        let permit = ReturnPermit::recover(&self.state_dir, scope, grant, roots, chain, key)
            .map_err(|e| io::Error::new(e.kind(), format!("no valid checkpoint for grant {grant}: {e}")))?;
        Ok((client, scope, permit))
    }
}

pub(super) fn run(args: Args) -> io::Result<()> {
    use rustix::fs::{open, Mode, OFlags};

    let path = args.mountpoint.canonicalize()?;
    // Keep the original directory alive across handoff so its inode cannot
    // be recycled while waiting. This does not prevent an operator rename.
    let target = std::fs::File::from(open(
        &path,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    if std::fs::read_dir(&path)?.next().is_some()
        || args.cluster.state_dir.canonicalize()?.starts_with(&path)
    {
        return Err(invalid(
            "need an empty mountpoint outside the holder state directory",
        ));
    }
    if matches!(args.owner, Owner::Fuse) {
        tidefs_posix_filesystem_adapter_daemon::check_quorum_fuse_mount(&path, &target)?;
    }
    // Keep signal delivery blocked across acquisition, the request loop, and
    // the authenticated return. Do not lose a stop between those phases.
    let signals = HandoffSignals::new()?;
    let start = match args.handoff_timeout {
        Some(seconds) => WriterStart::Handoff { seconds, signals: &signals },
        None => WriterStart::NativeDirect(&signals),
    };
    if matches!(args.owner, Owner::Kernel) {
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        {
            let control = native::open()?;
            return with_writer(args.cluster, start, None, |c, h, rt, slot, grant| {
                native::serve(control, &path, &target, &signals, c, h, rt, slot, grant)
            });
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        return Err(io::ErrorKind::Unsupported.into());
    }
    let seed = args.cluster.identity().2;
    with_writer(
        args.cluster,
        start,
        Some(seed),
        |c, h, rt, slot, grant| {
            let serial = grant.serial;
            let mut queue = c.attach_filesystem_queue(h, grant, slot)?;
            let mut report = tidefs_posix_filesystem_adapter_daemon::QuorumMountReport::default();
            let served = (|| {
                if signals.take_pending()? {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "mount interrupted before attachment",
                    ));
                }
                tidefs_posix_filesystem_adapter_daemon::run_quorum_mount(
                    &path,
                    &target,
                    &mut queue,
                    rt,
                    &mut report,
                    &signals,
                )
            })();
            // The blocking session has closed its FUSE channel before we
            // confirm any saved edit. No new request can enter this queue.
            let confirmed = if served.is_ok() {
                rt.block_on(queue.confirm_stopped_fuse_edit())
            } else {
                Ok(())
            };
            let size_warning = report.writes_need_remount.then(|| {
                if queue.pending() {
                    "file size change unresolved at unmount; writer grant not returned"
                } else {
                    "kernel file size may be stale; writes were blocked until remount"
                }
            });
            let returned = confirmed.and_then(|()| rt.block_on(queue.finish_quiesced(return_grant)));
            for message in [
                report.first_write_failure.as_deref(),
                report.first_resize_failure.as_deref(),
                report.first_rename_failure.as_deref(),
                size_warning,
                report.first_directory_failure.as_deref(),
                report.first_inode_failure.as_deref(),
                report.first_read_failure.as_deref(),
                report.first_lookup_failure.as_deref(),
                report.first_sync_failure.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                cluster_message(format_args!("cluster filesystem-mount: {message}"));
            }
            match (served, returned) {
                (Err(mount), Err(handback)) => Err(io::Error::new(
                    mount.kind(),
                    format!("{mount}; writer grant return unconfirmed: {handback}"),
                )),
                (Err(mount), Ok(index)) => Err(io::Error::new(
                    mount.kind(),
                    format!("{mount}; writer grant {serial} returned at committed index {index}"),
                )),
                (Ok(()), returned) => returned.map(|_| ()),
            }
        },
    )
}

struct FilesystemClient {
    client: Client,
    scope: Scope,
    roots: RootCertStore,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

fn load_client(cfg: FilesystemService) -> io::Result<FilesystemClient> {
    if [
        cfg.service_address.len(),
        cfg.service_name.len(),
        cfg.service_incarnation.len(),
        cfg.service_certificate.len(),
    ] != [3; 4]
    {
        return Err(invalid(
            "need exactly three service endpoints in voter slot order",
        ));
    }
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(read_der(&cfg.ca, false)?))
        .map_err(io::Error::other)?;
    let chain = vec![CertificateDer::from(read_der(
        &cfg.holder_certificate,
        false,
    )?)];
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(read_der(&cfg.holder_key, true)?));
    let mut peers = Vec::new();
    for i in 0..3 {
        let addr = cfg.service_address[i];
        if addr.ip().is_unspecified() || addr.ip().is_multicast() || addr.port() == 0 {
            return Err(invalid("invalid holder service address"));
        }
        peers.push(Peer {
            addr,
            name: cfg.service_name[i]
                .clone()
                .try_into()
                .map_err(|_| invalid("invalid holder service name"))?,
            incarnation: cfg.service_incarnation[i],
            leaf: CertificateDer::from(read_der(&cfg.service_certificate[i], false)?),
        });
    }
    let domain = Domain {
        pool: cfg.pool_id,
        dataset: cfg.dataset_id,
        root: *cfg.root.as_bytes(),
        filesystem: true,
        volume_bytes: 0,
    };
    let client = Client::new(
        domain,
        peers
            .try_into()
            .map_err(|_| invalid("need three holder services"))?,
        roots.clone(),
        chain.clone(),
        key.clone_key(),
    )?;
    Ok(FilesystemClient {
        client,
        scope: Scope {
            pool: cfg.pool_id,
            dataset: cfg.dataset_id,
            holder: cfg.holder_id,
            incarnation: cfg.holder_incarnation,
        },
        roots,
        chain,
        key,
    })
}

fn check_state_dir(path: &Path) -> io::Result<()> {
    let md = std::fs::symlink_metadata(path)?;
    if !md.is_dir() || md.mode() & 0o077 != 0 || md.uid() != rustix::process::geteuid().as_raw() {
        return Err(invalid("holder state must be an owner-only directory"));
    }
    Ok(())
}

pub(super) fn status(args: StatusArgs) -> io::Result<bool> {
    use crate::commands::pool::canonical_hex;
    let FilesystemClient { client, scope, .. } = load_client(args.service)?;
    let client = Arc::new(client);
    let observed = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut probes = tokio::task::JoinSet::new();
            for id in 1..=3 {
                let client = client.clone();
                probes.spawn(async move {
                    client.filesystem_reservations(id, scope).await.map(|view| (id, view))
                });
            }
            while let Some(result) = probes.join_next().await {
                if let Ok(Ok((id, Some(view)))) = result {
                    return Some((id, view));
                }
            }
            None
        });
    let pool = canonical_hex(scope.pool);
    let dataset = canonical_hex(scope.dataset);
    let confirmed = observed.is_some();
    let mut out = io::stdout().lock();
    let write = || -> io::Result<()> {
        match (observed, args.json) {
            (Some((id, view)), true) => {
                let grants: Vec<_> = view.blockers.iter().map(|g| serde_json::json!({
                    "holder": canonical_hex(g.holder), "incarnation": g.incarnation, "serial": g.serial,
                    "mode": access_name(g.mode), "recall_requested": g.recall_requested,
                })).collect();
                writeln!(out, "{}", serde_json::json!({"pool_id": pool, "dataset_id": dataset,
                    "status": "confirmed", "source": "quorum", "voter_slot": id,
                    "applied_index": view.applied_index, "grants": grants}))?;
            }
            (Some((id, view)), false) => {
                writeln!(out, "Filesystem {pool}/{dataset}: quorum confirmed by voter {id} at applied index {}", view.applied_index)?;
                if view.blockers.is_empty() {
                    writeln!(out, "No committed grants.")?;
                }
                for g in view.blockers {
                    writeln!(out, "{} grant {}: holder {} incarnation {}, recall-requested={}",
                        access_name(g.mode), g.serial, canonical_hex(g.holder), g.incarnation, g.recall_requested)?;
                }
            }
            (None, true) => writeln!(out, "{}", serde_json::json!({"pool_id": pool, "dataset_id": dataset,
                "status": "unknown", "reason": "no quorum-confirmed reservation view"}))?,
            (None, false) => writeln!(out, "Filesystem {pool}/{dataset}: unknown; no quorum-confirmed reservation view")?,
        }
        out.flush()
    };
    write().map_err(|e| io::Error::other(format!("could not deliver filesystem reservation status to stdout: {e}")))?;
    Ok(confirmed)
}

pub(super) fn recover_return(args: RecoverReturnArgs) -> io::Result<bool> {
    let _local = crate::commands::authz::require_local_only("cluster filesystem-recover-return");
    let g = args.grant;
    if args.stopped_fuse {
        return recover_stopped_fuse(args.cluster, g);
    }
    let (client, scope, permit) = args.cluster.saved_return(g)?;
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(replay_return(&client, permit));
    report_return(scope, g, result)
}

fn recover_stopped_fuse(cfg: ClusterFilesystem, grant: Nz) -> io::Result<bool> {
    if !cfg.state_dir.is_absolute() {
        return Err(invalid("holder state must be an absolute owner-only directory"));
    }
    check_state_dir(&cfg.state_dir)?;
    let seed = cfg.identity().2;
    let FilesystemClient { client, scope, roots, chain, key } = load_client(cfg.service)?;
    let stopped = StoppedFuseWriter::recover(&cfg.state_dir, scope, seed, grant, roots, chain, key)?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let permit = if let Some(permit) = stopped.saved_return()? {
        permit
    } else {
        let recall = rt.block_on(route(&client, 1, async |id| {
            let view = client.filesystem_reservations(id, scope).await?
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
            if !view.blockers.iter().any(|row| row.holder == scope.holder
                && row.incarnation == scope.incarnation && row.serial == grant
                && row.mode == Access::Write)
            {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied,
                    "no exact committed Linux FUSE writer grant"));
            }
            // The voter checks the full enrolled leaf again on recall. The
            // diagnostic view is not an offer or a usable fence by itself.
            client.recall_stopped_fuse(id, &stopped).await
        }));
        let (_, recall) = match recall {
            Ok(recall) => recall,
            Err(error) => {
                cluster_message(format_args!("grant {grant}: recall unconfirmed: {error}; keep the Linux FUSE writer state"));
                return Ok(false);
            }
        };
        stopped.checkpoint_recall(recall)?
    };
    report_return(scope, grant, rt.block_on(replay_return(&client, permit)))
}

pub(super) fn recover_handoff(args: RecoverHandoffArgs) -> io::Result<bool> {
    let _local = crate::commands::authz::require_local_only("cluster filesystem-recover-handoff");
    let cfg = args.cluster;
    if !cfg.state_dir.is_absolute() {
        return Err(invalid("holder state must be an absolute owner-only directory"));
    }
    check_state_dir(&cfg.state_dir)?;
    let seed = cfg.identity().2;
    let FilesystemClient { client, scope, chain, key, .. } = load_client(cfg.service)?;
    let stopped = StoppedFuseWaiter::recover(&cfg.state_dir, scope, seed, &chain, &key)?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let result = rt.block_on(route(&client, 1, async |slot| {
        client.withdraw_stopped_fuse(slot, &stopped).await
    }));
    match result {
        Ok((slot, QueueResult::Cancelled)) => {
            let holder = crate::commands::pool::canonical_hex(scope.holder);
            let mut out = io::stdout().lock();
            writeln!(out, "withdrawal confirmed: holder {holder} incarnation {} (voter {slot})", scope.incarnation)?;
            out.flush()?;
            Ok(true)
        }
        Ok((_, QueueResult::Issued(grant))) => {
            cluster_message(format_args!(
                "handoff issued grant {grant}; withdrawal not confirmed; use filesystem-recover-return --stopped-fuse --grant {grant}"
            ));
            Ok(false)
        }
        Ok((_, QueueResult::Busy | QueueResult::Stale)) => {
            cluster_message(format_args!("withdrawal unconfirmed: quorum did not accept the original queue attempt"));
            Ok(false)
        }
        Ok(_) => Err(invalid("unexpected handoff recovery decision")),
        Err(error) => {
            cluster_message(format_args!("withdrawal unconfirmed: {error}; keep the Linux FUSE waiter state"));
            Ok(false)
        }
    }
}

pub(super) enum WriterStart<'a> {
    Direct,
    NativeDirect(&'a HandoffSignals),
    Handoff { seconds: u64, signals: &'a HandoffSignals },
}

pub(super) fn with_writer<T>(
    cfg: ClusterFilesystem,
    start: WriterStart<'_>,
    fuse_seed: Option<[u8; 32]>,
    serve: impl FnOnce(&Client, &Holder, &tokio::runtime::Runtime, u64, GrantOffer) -> io::Result<T>,
) -> io::Result<T> {
    check_state_dir(&cfg.state_dir)?;
    let FilesystemClient { client: c, scope, roots, chain, key } = load_client(cfg.service)?;
    let h = Holder::start(&cfg.state_dir, scope, roots, chain, key)?;
    // Keep exclusive custody through acquisition, attachment and handback.
    let queued = matches!(start, WriterStart::Handoff { .. });
    let _fuse_arm = fuse_seed.map(|seed| h.arm_fuse_writer(seed, queued)).transpose()?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (slot, grant) = if let WriterStart::Handoff { seconds, signals } = start {
        let stop = AtomicBool::new(false);
        let granted = rt.block_on(async {
            let fd = tokio::io::unix::AsyncFd::new(signals.fd().try_clone()?)?;
            let waiting = crate::commands::quorum_holder::wait_for_handoff(
                &c,
                &h,
                &stop,
                Duration::from_secs(seconds),
                "cluster filesystem",
                "no filesystem mounted",
            );
            tokio::pin!(waiting);
            let offer = tokio::select! {
                biased;
                _ = fd.readable() => {
                    stop.store(true, Ordering::Release);
                    waiting.await
                }
                offer = &mut waiting => offer,
            }?;
            // Catch a signal that arrived as the last queue reply was received.
            // A granted offer at this point has never been attached.
            match signals.take_pending() {
                Ok(false) => Ok(offer),
                Ok(true) => {
                    return_grant(&c, &h, offer.1, offer.0).await?;
                    Err(io::Error::other(
                        "writer handoff interrupted; unused grant returned; no filesystem mounted",
                    ))
                }
                Err(check) => {
                    let serial = offer.1.serial;
                    let outcome = match return_grant(&c, &h, offer.1, offer.0).await {
                        Ok(index) => format!(
                            "unused writer grant {serial} returned at committed index {index}"
                        ),
                        Err(error) => format!("unused writer grant return unconfirmed: {error}"),
                    };
                    Err(io::Error::new(check.kind(), format!(
                        "writer handoff signal check failed: {check}; {outcome}; no filesystem mounted"
                    )))
                }
            }
        });
        granted?
    } else {
        let signals = match start {
            WriterStart::NativeDirect(signals) => Some(signals),
            _ => None,
        };
        rt.block_on(acquire_writer(&c, &h, scope, signals))?
    };
    serve(&c, &h, &rt, slot, grant)
}

async fn acquire_writer(
    client: &Client,
    holder: &Holder,
    scope: Scope,
    signals: Option<&HandoffSignals>,
) -> io::Result<(u64, GrantOffer)> {
    let stop = signals.map(|s| tokio::io::unix::AsyncFd::new(s.fd().as_fd())).transpose()?;
    let acquisition = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            for id in 1..=3 {
                match client.try_acquire(id, holder, Access::Write, Nz::MIN).await {
                    Ok(TryGrant::Granted(grant)) => return Ok((id, grant)),
                    Ok(TryGrant::Busy) => {
                        let snapshot = client.filesystem_reservations(id, scope).await;
                        return Err(io::Error::new(io::ErrorKind::PermissionDenied, blocked_message(snapshot)));
                    }
                    Ok(TryGrant::Stale) => return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "filesystem writer is blocked; acquisition attempt is stale",
                    )),
                    Err(_) => (),
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    let interrupted = tokio::select! {
        biased;
        ready = async {
            match &stop {
                Some(fd) => fd.readable().await,
                None => std::future::pending().await,
            }
        } => Some(ready.err().map_or_else(
            || io::Error::new(io::ErrorKind::Interrupted, "filesystem writer acquisition interrupted"),
            |error| io::Error::new(error.kind(), format!("filesystem writer acquisition signal check failed: {error}")),
        )),
        answer = acquisition => match answer {
            Ok(decision) => return decision,
            Err(_) => None,
        },
    };
    let report = |outcome: String| match &interrupted {
        Some(error) => io::Error::new(error.kind(), format!("{error}; {outcome}")),
        None => io::Error::new(io::ErrorKind::TimedOut, outcome),
    };

    // Dropping acquisition does not withdraw a request already sent. Only
    // inspect status now, and return the exact unused grant if it is found.
    let row = route(client, 1, async |id| {
        client.filesystem_reservations(id, scope).await?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))
    }).await.ok().and_then(|(id, view)| {
        view.blockers.into_iter().find(|row| row.holder == scope.holder
            && row.incarnation == scope.incarnation && row.mode == Access::Write)
            .map(|row| (id, row.serial))
    });
    let Some((id, serial)) = row else {
        // Even a confirmed empty observation is not a decision for a request
        // that could still be in flight.
        return Err(report(
            "filesystem writer grant unconfirmed; a reservation may remain; no filesystem mounted".into(),
        ));
    };
    let outcome = match return_serial(client, holder, serial, id).await {
        Ok(index) => format!("unused filesystem writer grant {serial} returned at committed index {index}; no filesystem mounted"),
        Err(e) => format!("unused filesystem writer return unconfirmed; {e}; no filesystem mounted"),
    };
    Err(report(outcome))
}

fn access_name(mode: Access) -> &'static str {
    match mode {
        Access::Read => "read",
        Access::Write => "write",
    }
}

fn blocked_message(snapshot: io::Result<Option<WriterWait>>) -> String {
    use crate::commands::pool::canonical_hex;
    use std::fmt::Write;
    let snapshot = match snapshot {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => {
            return "filesystem writer is blocked; outstanding reservations unknown (no verified snapshot)".into();
        }
        Err(_) => {
            return "filesystem writer is blocked; outstanding reservations unknown (status request failed)".into();
        }
    };
    if snapshot.blockers.is_empty() {
        return format!(
            "filesystem writer is blocked; no outstanding holder at applied index {}",
            snapshot.applied_index
        );
    }
    let mut message = format!(
        "filesystem writer is blocked; outstanding reservations at applied index {}:",
        snapshot.applied_index
    );
    for row in snapshot.blockers {
        let mode = access_name(row.mode);
        let _ = write!(
            message,
            " holder={} incarnation={} grant={} mode={} recall-requested={};",
            canonical_hex(row.holder),
            row.incarnation,
            row.serial,
            mode,
            row.recall_requested
        );
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidefs_delegation_rpc::authority::WriterWait;

    #[test]
    fn blocked_mount_distinguishes_empty_missing_and_failed_status() {
        assert_eq!(
            blocked_message(Ok(None)),
            "filesystem writer is blocked; outstanding reservations unknown (no verified snapshot)"
        );
        assert_eq!(
            blocked_message(Err(io::Error::other("internal route details"))),
            "filesystem writer is blocked; outstanding reservations unknown (status request failed)"
        );
        assert_eq!(
            blocked_message(Ok(Some(WriterWait {
                applied_index: Nz::MIN,
                blockers: vec![]
            }))),
            "filesystem writer is blocked; no outstanding holder at applied index 1"
        );
    }
}
