// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::cluster_message;
use super::quorum::{identity, read_der};
use crate::commands::quorum_holder::{replay_return, report_return, return_grant};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    RootCertStore,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    io,
    net::SocketAddr,
    num::NonZeroU64 as Nz,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    time::{Duration, Instant},
};
use tidefs_delegation_rpc::{Access, GrantOffer, Holder, ReturnPermit, Scope};
use tidefs_pool_log::{
    transport::Peer,
    write_rpc::{Client, TryGrant},
    Domain,
};

#[derive(clap::Args, Debug)]
pub struct Args {
    /// Existing empty directory for the uncached canonical FUSE attachment.
    mountpoint: PathBuf,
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
}

#[derive(clap::Args, Debug)]
pub(super) struct ClusterFilesystem {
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
    /// Private, existing holder state directory. Reusing an incarnation is refused.
    #[arg(long)]
    state_dir: PathBuf,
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

pub(super) fn run(args: Args) -> io::Result<()> {
    let path = args.mountpoint.canonicalize()?;
    if std::fs::read_dir(&path)?.next().is_some()
        || args.cluster.state_dir.canonicalize()?.starts_with(&path)
    {
        return Err(invalid(
            "need an empty mountpoint outside the holder state directory",
        ));
    }
    with_writer(
        args.cluster,
        args.handoff_timeout,
        |c, h, rt, slot, grant| {
            let mut queue = c.attach_filesystem_queue(h, grant, slot)?;
            let mut report = tidefs_posix_filesystem_adapter_daemon::QuorumMountReport::default();
            let served = tidefs_posix_filesystem_adapter_daemon::run_quorum_mount(
                &path,
                &mut queue,
                rt,
                &mut report,
            );
            // The blocking session has either stopped or failed before it attached.
            // Return an idle queue in both cases. An unresolved edit still makes
            // finish_unmounted fail and keeps the reservation pinned.
            let size_warning = report.writes_need_remount.then(|| {
                if queue.pending() {
                    "file size change unresolved at unmount; writer grant not returned"
                } else {
                    "kernel file size may be stale; writes were blocked until remount"
                }
            });
            let returned = rt.block_on(queue.finish_unmounted(return_grant));
            for message in [
                report.first_write_failure.as_deref(),
                size_warning,
                report.first_directory_failure.as_deref(),
                report.first_inode_failure.as_deref(),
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
                (served, returned) => served.and(returned),
            }
        },
    )
}

struct FilesystemHolder {
    client: Client,
    scope: Scope,
    dir: PathBuf,
    roots: RootCertStore,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

fn load_holder(cfg: ClusterFilesystem) -> io::Result<FilesystemHolder> {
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
    let dir = std::fs::symlink_metadata(&cfg.state_dir)?;
    if !dir.is_dir() || dir.mode() & 0o077 != 0 || dir.uid() != rustix::process::geteuid().as_raw()
    {
        return Err(invalid("holder state must be an owner-only directory"));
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
    Ok(FilesystemHolder {
        client,
        scope: Scope {
            pool: cfg.pool_id,
            dataset: cfg.dataset_id,
            holder: cfg.holder_id,
            incarnation: cfg.holder_incarnation,
        },
        dir: cfg.state_dir,
        roots,
        chain,
        key,
    })
}

pub(super) fn recover_return(args: RecoverReturnArgs) -> io::Result<bool> {
    let _local = crate::commands::authz::require_local_only("cluster filesystem-recover-return");
    let g = args.grant;
    if !args.cluster.state_dir.is_absolute() {
        return Err(invalid("holder state must be an absolute owner-only directory"));
    }
    let FilesystemHolder { client, scope, dir, roots, chain, key } = load_holder(args.cluster)?;
    let permit = ReturnPermit::recover(&dir, scope, g, roots, chain, key)
        .map_err(|e| io::Error::new(e.kind(), format!("no valid checkpoint for grant {g}: {e}")))?;
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(replay_return(&client, permit));
    report_return(scope, g, result)
}

pub(super) fn with_writer<T>(
    cfg: ClusterFilesystem,
    handoff_timeout: Option<u64>,
    serve: impl FnOnce(&Client, &Holder, &tokio::runtime::Runtime, u64, GrantOffer) -> io::Result<T>,
) -> io::Result<T> {
    let FilesystemHolder { client: c, scope, dir, roots, chain, key } = load_holder(cfg)?;
    let h = Holder::start(&dir, scope, roots, chain, key)?;
    // Block the signals before starting the handoff reactor. No FUSE
    // kernel session or blocking runtime task has been started at this point.
    let signals = handoff_timeout
        .map(|_| tidefs_posix_filesystem_adapter_daemon::HandoffSignals::new())
        .transpose()?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (slot, grant) = if let Some((seconds, signals)) = handoff_timeout.zip(signals) {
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
            if signals.take_pending()? {
                return_grant(&c, &h, offer.1, offer.0).await?;
                return Err(io::Error::other(
                    "writer handoff interrupted; unused grant returned; no filesystem mounted",
                ));
            }
            Ok::<_, io::Error>(offer)
        });
        drop(signals);
        granted?
    } else {
        rt.block_on(async {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                for id in 1..=3 {
                    match c.try_acquire(id, &h, Access::Write, Nz::MIN).await {
                        Ok(TryGrant::Granted(grant)) => return Ok((id, grant)),
                        Ok(TryGrant::Busy) => {
                            let snapshot = c.filesystem_busy_reservations(id, &h, Nz::MIN).await;
                            let message = blocked_message(snapshot);
                            return Err(io::Error::new(io::ErrorKind::PermissionDenied, message));
                        }
                        Ok(TryGrant::Stale) => {
                            return Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "filesystem writer is blocked; acquisition attempt is stale",
                            ));
                        }
                        Err(_) => (),
                    }
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "filesystem writer grant unconfirmed; a reservation may remain",
                    ));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })?
    };
    serve(&c, &h, &rt, slot, grant)
}

fn blocked_message(
    snapshot: io::Result<Option<tidefs_delegation_rpc::authority::WriterWait>>,
) -> String {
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
        let mode = if row.mode == Access::Write {
            "write"
        } else {
            "read"
        };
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
