// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Common fixed holder-service roster, credential loading and exact control retries.
use super::cluster::cluster_message;
use rustls::{RootCertStore, pki_types::{CertificateDer, PrivateKeyDer}};
use std::{
    fs, io,
    net::SocketAddr,
    num::NonZeroU64 as Nz,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tidefs_delegation_rpc::{Access, GrantOffer, Holder, ReturnPermit, Scope};
use tidefs_pool_log::write_rpc::{Client, QueueResult, TryGrant};
use tokio::time::{Instant, sleep, timeout, timeout_at};

pub(super) struct Owner {
    pub scope: Scope,
    roots: RootCertStore,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    dir: PathBuf,
    client: Client,
    seal: [u8; 32],
}

pub(super) fn bad(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

impl Owner {
    pub fn new(
        seal: [u8; 32],
        scope: Scope,
        client: Client,
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
        dir: PathBuf,
    ) -> Self {
        Self {
            scope,
            roots,
            chain,
            key,
            dir,
            client,
            seal,
        }
    }

    pub fn check_state_dir(&self) -> io::Result<()> {
        const WHY: &str = "holder state_dir must be an absolute owner-only directory";
        if !self.dir.is_absolute() {
            return Err(bad(WHY));
        }
        let md = fs::symlink_metadata(&self.dir)?;
        if !md.is_dir() || md.mode() & 0o077 != 0 || md.uid() != rustix::process::geteuid().as_raw() {
            return Err(bad(WHY));
        }
        Ok(())
    }

    pub async fn discover(&self) {
        self.client.discover_block_service(self.scope, self.seal).await;
    }

    #[cfg(all(feature = "block-volume", target_os = "linux", target_endian = "little"))]
    pub fn card_volume(&self) -> ([u8; 32], u64) {
        (self.seal, self.client.volume_bytes())
    }

    #[cfg(all(feature = "block-volume", target_os = "linux", target_endian = "little"))]
    pub fn recover_card_return(self, grant: Nz) -> io::Result<(Client, ReturnPermit)> {
        let enrolled = self.chain.first().cloned().ok_or_else(|| bad("missing enrolled holder leaf"))?;
        self.recover_return(grant, enrolled)
    }

    #[cfg(all(feature = "block-volume", target_os = "linux"))]
    pub fn roster_seal(&self) -> [u8; 32] {
        self.seal
    }

    pub fn start(self) -> io::Result<(Client, Holder)> {
        Ok((
            self.client,
            Holder::start(&self.dir, self.scope, self.roots, self.chain, self.key)?,
        ))
    }

    #[cfg(feature = "block-volume")]
    pub fn recover_return(
        self,
        grant: Nz,
        enrolled: CertificateDer<'static>,
    ) -> io::Result<(Client, tidefs_delegation_rpc::ReturnPermit)> {
        // The live client may use a reissued leaf; the saved drain never
        // changes its enrolled certificate, key or scope.
        let permit = tidefs_delegation_rpc::ReturnPermit::recover(
            &self.dir, self.scope, grant, self.roots, vec![enrolled], self.key,
        )
        .map_err(|e| io::Error::new(e.kind(), format!("no valid checkpoint for grant {grant}: {e}")))?;
        Ok((self.client, permit))
    }
    #[cfg(all(feature = "block-volume", target_os = "linux"))]
    pub fn recover_stopped_ublk(
        self,
        grant: Nz,
        enrolled: CertificateDer<'static>,
        recovery: tidefs_delegation_rpc::UblkRecovery<'_>,
    ) -> io::Result<(Client, tidefs_delegation_rpc::StoppedUblkWriter)> {
        let stopped = tidefs_delegation_rpc::StoppedUblkWriter::recover(
            &self.dir, self.scope, self.seal, grant, recovery, self.roots, enrolled, self.key,
        )?;
        Ok((self.client, stopped))
    }

    pub fn rdma_identity(&self) -> io::Result<tidefs_rdma_stage::peer::Identity> {
        tidefs_rdma_stage::peer::Identity::new(
            self.roots.clone(),
            self.chain.clone(),
            self.key.clone_key(),
        )
    }
}

pub(super) fn check_address(addr: SocketAddr) -> io::Result<()> {
    if addr.ip().is_unspecified() || addr.ip().is_multicast() || addr.port() == 0 {
        return Err(bad("expected a concrete unicast endpoint"));
    }
    Ok(())
}

pub(super) async fn acquire(
    client: &Client,
    holder: &Holder,
    mode: Access,
    first: u64,
) -> io::Result<(u64, GrantOffer)> {
    let (id, answer) = route(client, first, async |id| {
        client.try_acquire(id, holder, mode, Nz::MIN).await
    })
    .await?;
    match answer {
        TryGrant::Granted(o) => Ok((id, o)),
        TryGrant::Busy => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            match mode {
                Access::Read => "reader grant busy; no device attached",
                Access::Write => "writer grant busy; no device attached",
            },
        )),
        TryGrant::Stale => Err(io::Error::other(match mode {
            Access::Read => "reader activation is stale; no device attached",
            Access::Write => "writer activation is stale; no device attached",
        })),
    }
}

/// Keep one claimed reader identity and one acquisition sequence across
/// transient election and transport failures. Busy and stale are decisions.
pub(super) async fn acquire_reader(
    client: &Client,
    holder: &Holder,
    stop: &AtomicBool,
) -> io::Result<(u64, GrantOffer)> {
    const LIMIT: Duration = Duration::from_secs(12);
    const POLL: Duration = Duration::from_millis(100);
    match timeout(LIMIT, async {
        loop {
            if stop.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "reader grant unconfirmed after interrupt; no device attached",
                ));
            }
            match acquire(client, holder, Access::Read, 1).await {
                Err(e) if routing_error(&e) => sleep(POLL).await,
                decision => return decision,
            }
        }
    })
    .await
    {
        Ok(result) => result,
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "reader grant unconfirmed; no device attached; check quorum and reservation status before retrying with another holder",
        )),
    }
}

pub(super) async fn return_grant(
    client: &Client,
    h: &Holder,
    offer: GrantOffer,
    first: u64,
) -> io::Result<u64> {
    return_serial(client, h, offer.serial, first).await
}

/// During withdrawal, an already-issued grant can be returned without an
/// installed offer: this activation never attached a device or began I/O.
pub(super) async fn return_serial(
    client: &Client,
    h: &Holder,
    grant: Nz,
    first: u64,
) -> io::Result<u64> {
    const RETURN_LIMIT: Duration = Duration::from_secs(24);
    let mut slot = first;
    let mut stage = "prepare exact recall";
    let mut saved_checkpoint = false;
    let result = timeout(RETURN_LIMIT, async {
        let mut permit = loop {
            match route(client, slot, async |id| client.prepare_return(id, h, grant).await).await {
                Ok((id, Some(permit))) => {
                    slot = id;
                    break permit;
                }
                Ok((_, None)) => return Err(io::Error::other("holder has not drained")),
                Err(e) if routing_error(&e) => sleep(Duration::from_millis(100)).await,
                Err(e) => return Err(e),
            }
        };
        let mut checkpoint = true;
        loop {
            if checkpoint {
                stage = "checkpoint drained return";
                let saved = permit.clone();
                tokio::task::spawn_blocking(move || saved.checkpoint())
                    .await.map_err(io::Error::other)??;
                checkpoint = false;
                saved_checkpoint = true;
            }
            stage = "confirm exact return";
            match route(client, slot, async |id| client.finish_return(id, &permit).await).await {
                Ok((_, committed)) => return Ok(committed.get()),
                Err(e) if routing_error(&e) => (),
                Err(e) => return Err(e),
            }
            // A new leader can require a newer recall round. If the row is
            // already gone, there is no new permit; keep querying its receipt.
            match route(client, slot, async |id| client.prepare_return(id, h, grant).await).await {
                Ok((id, Some(next))) => {
                    let old = permit.binding().0;
                    let new = next.binding().0;
                    if new.correlation > old.correlation
                        && new.term >= old.term
                        && new.config >= old.config
                    {
                        slot = id;
                        permit = next;
                        checkpoint = true;
                    }
                }
                Ok((_, None)) => return Err(io::Error::other("holder has not drained")),
                Err(e) if routing_error(&e) => (),
                Err(e) => return Err(e),
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()));
    result.map_err(|e| {
        let saved = if saved_checkpoint { "; keep the saved drain checkpoint" } else { "" };
        io::Error::new(e.kind(), format!("grant {grant}: {stage} unconfirmed: {e}{saved}"))
    })
}

/// The saved holder cannot start recall or acquire. Replay first: an exact
/// committed return still has a receipt but no reservation to refresh.
pub(super) async fn replay_return(client: &Client, permit: ReturnPermit) -> io::Result<(u64, Nz)> {
    let first = route(client, 1, async |slot| client.finish_return(slot, &permit).await).await;
    let Err(first) = first else { return first };
    let (slot, recall) = match route(client, 1, async |id| client.renew_return_recall(id, &permit).await).await {
        Ok(round) => round,
        Err(_) => return Err(first),
    };
    if &recall == permit.binding().0 {
        return Err(first);
    }
    let next = tokio::task::spawn_blocking(move || permit.renew_checkpoint(recall))
        .await.map_err(io::Error::other)??;
    route(client, slot, async |id| client.finish_return(id, &next).await).await
}

pub(super) fn report_return(
    scope: Scope, grant: Nz, result: io::Result<(u64, Nz)>,
) -> io::Result<bool> {
    use std::io::Write;
    let holder = super::pool::canonical_hex(scope.holder);
    let inc = scope.incarnation;
    match result {
        Ok((slot, index)) => {
            let receipt = format!(
                "return confirmed: holder {holder} incarnation {inc} grant {grant} committed at index {index} (voter {slot})"
            );
            let mut out = io::stdout().lock();
            writeln!(out, "{receipt}")
                .and_then(|()| out.flush())
                .map_err(|error| io::Error::other(format!(
                    "{receipt}; could not deliver return receipt to stdout: {error}; retry with the same saved checkpoint"
                )))?;
            Ok(true)
        }
        Err(e) => {
            cluster_message(format_args!(
                "return unconfirmed: holder {holder} incarnation {inc} grant {grant}: {e}; keep the holder's saved checkpoint"
            ));
            Ok(false)
        }
    }
}

pub(super) fn routing_error(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(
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
    )
}

// A follower or interrupted connection may not supply a decision. A new
// route repeats only the same attempt/return; it never infers success.
pub(super) async fn route<T>(
    client: &Client,
    first: u64,
    call: impl AsyncFn(u64) -> io::Result<T>,
) -> io::Result<(u64, T)> {
    let mut last = io::Error::from(io::ErrorKind::NotConnected);
    for id in client.route_slots(first)? {
        match call(id).await {
            Ok(value) => return Ok((id, value)),
            Err(e) if routing_error(&e) => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

pub(super) async fn wait_for_handoff(
    client: &Client,
    holder: &Holder,
    stop: &AtomicBool,
    budget: Duration,
    log_prefix: &str,
    unattached: &str,
) -> io::Result<(u64, GrantOffer)> {
    const POLL: Duration = Duration::from_millis(100);
    const CLEANUP: Duration = Duration::from_secs(12);
    let deadline = Instant::now() + budget;
    let mut slot = 1;
    let mut ticket = None;
    let waiting = async {
        loop {
            if stop.load(Ordering::Acquire) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            // Every retry, including an interrupted attempt, uses the same
            // sequence and enrollment. Only a granted offer admits the new consumer.
            match route(client, slot, async |id| {
                client.queue_writer(id, holder, Nz::MIN).await
            })
            .await
            {
                Ok((id, QueueResult::Granted(offer))) => return Ok((id, offer)),
                Ok((id, QueueResult::Waiting(t))) => {
                    slot = id;
                    if ticket.is_none() {
                        cluster_message(format_args!(
                            "{log_prefix}: queued writer ticket {t}; waiting for grant returns"
                        ));
                        ticket = Some(t);
                    }
                }
                Ok((_, QueueResult::Busy)) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "another writer owns the queue",
                    ));
                }
                Ok((_, _)) => {
                    return Err(io::Error::other("writer handoff attempt is no longer live"));
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::InvalidInput
                            | io::ErrorKind::InvalidData
                            | io::ErrorKind::PermissionDenied
                    ) =>
                {
                    return Err(e);
                }
                Err(_) => (),
            }
            sleep(POLL).await;
        }
    };
    let (refusal, unused) = match timeout_at(deadline, waiting).await {
        Ok(Ok((id, offer))) if !stop.load(Ordering::Acquire) => return Ok((id, offer)),
        Ok(Ok((id, offer))) => (
            io::Error::from(io::ErrorKind::Interrupted),
            Some((id, offer.serial)),
        ),
        Ok(Err(e)) => (e, None),
        Err(_) => (io::Error::from(io::ErrorKind::TimedOut), None),
    };
    let cleanup = async {
        if let Some((id, serial)) = unused {
            return_serial(client, holder, serial, id).await?;
            return Ok("unused grant returned");
        }
        // A final lost reply might have created a ticket or issued this grant.
        // Withdraw the same sequence, never a new attempt or another ticket.
        // A sweep can finish before the next leader takes office. Keep
        // withdrawal and any subsequent return inside one cleanup deadline.
        let (id, outcome) = loop {
            match route(client, slot, async |id| {
                client.withdraw_writer(id, holder, Nz::MIN).await
            })
            .await
            {
                Ok(reply) => break reply,
                Err(e) if routing_error(&e) => sleep(POLL).await,
                Err(e) => return Err(e),
            }
        };
        match outcome {
            QueueResult::Cancelled => Ok("withdrawal committed"),
            QueueResult::Issued(serial) => {
                let index = return_serial(client, holder, serial, id).await?;
                cluster_message(format_args!(
                    "{log_prefix}: previously issued unused grant {serial} returned at committed index {index}"
                ));
                Ok("unused grant returned")
            }
            QueueResult::Busy => Ok("attempt refused as busy"),
            _ => Err(io::Error::other("unexpected withdrawal decision")),
        }
    };
    let cleanup = tokio::time::timeout(CLEANUP, cleanup).await;
    let status = match cleanup {
        Ok(Ok(status)) => status.to_owned(),
        Ok(Err(err)) => format!("withdrawal or return unconfirmed: {err}"),
        Err(_) => "withdrawal or return unconfirmed: timed out".to_owned(),
    };
    Err(io::Error::other(format!(
        "writer handoff refused: {refusal}; {status}; {unattached}"
    )))
}

#[cfg(all(feature = "block-volume", target_os = "linux"))]
pub(super) fn ublk_boot_id() -> io::Result<[u8; 36]> {
    tidefs_block_volume_adapter_ublk_control_runtime::block_sysfs::boot_id()?
        .into_bytes().try_into().map_err(|_| bad("invalid Linux boot UUID"))
}

pub(super) fn paired_gids(
    local: std::net::Ipv6Addr,
    remote: std::net::Ipv6Addr,
) -> io::Result<[[u8; 16]; 2]> {
    let gids = [local.octets(), remote.octets()];
    if !gids.iter().all(tidefs_rdma_stage::peer::valid_unicast_gid) {
        return Err(bad("expected distinct holders and unicast RDMA GIDs"));
    }
    Ok(gids)
}
