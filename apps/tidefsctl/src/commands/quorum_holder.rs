// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Common fixed holder-service roster, credential loading and exact control retries.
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
use tidefs_delegation_rpc::{Access, GrantOffer, Holder, Scope};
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
    pub fn prepare(
        seal: [u8; 32],
        scope: Scope,
        client: Client,
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
        dir: PathBuf,
    ) -> io::Result<Self> {
        let md = fs::symlink_metadata(&dir)?;
        if !dir.is_absolute()
            || !md.is_dir()
            || md.mode() & 0o077 != 0
            || md.uid() != rustix::process::geteuid().as_raw()
        {
            return Err(bad(
                "holder state_dir must be an absolute owner-only directory",
            ));
        }
        Ok(Self {
            scope,
            roots,
            chain,
            key,
            dir,
            client,
            seal,
        })
    }

    pub async fn discover(&self) {
        self.client.discover_block_service(self.scope, self.seal).await;
    }

    pub fn start(self) -> io::Result<(Client, Holder)> {
        Ok((
            self.client,
            Holder::start(&self.dir, self.scope, self.roots, self.chain, self.key)?,
        ))
    }

    #[cfg(feature = "block-volume")]
    pub fn recover_return(self, grant: Nz) -> io::Result<(Client, tidefs_delegation_rpc::ReturnPermit)> {
        let permit = tidefs_delegation_rpc::ReturnPermit::recover(
            &self.dir, self.scope, grant, self.roots, self.chain, self.key,
        )
        .map_err(|e| io::Error::new(e.kind(), format!("no valid checkpoint for grant {grant}: {e}")))?;
        Ok((self.client, permit))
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
    acquire_managed_reader(client, holder, stop, false).await.map(|(id, grant, _)| (id, grant))
}

pub(super) async fn acquire_managed_reader(
    client: &Client,
    holder: &Holder,
    stop: &AtomicBool,
    cache: bool,
) -> io::Result<(u64, GrantOffer, bool)> {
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
            let decision = if cache {
                route(client, 1, async |id| client.try_acquire_cached_reader(id, holder, Nz::MIN).await)
                    .await.and_then(|(id, (grant, charged))| match grant {
                        TryGrant::Granted(offer) => Ok((id, offer, charged)),
                        TryGrant::Busy => Err(io::Error::new(io::ErrorKind::WouldBlock, "reader grant busy; no device attached")),
                        TryGrant::Stale => Err(io::Error::other("reader activation is stale; no device attached")),
                    })
            } else {
                acquire(client, holder, Access::Read, 1).await.map(|(id, grant)| (id, grant, false))
            };
            match decision {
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
        // Filesystem returns use the same live retries but no block checkpoint.
        let block = client.volume_bytes() != 0;
        let mut checkpoint = block;
        loop {
            if checkpoint {
                stage = "checkpoint drained return";
                let saved = permit.clone();
                tokio::task::spawn_blocking(move || saved.checkpoint())
                    .await.map_err(io::Error::other)??;
                checkpoint = false;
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
                        checkpoint = block;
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
    result.map_err(|e| io::Error::new(e.kind(), format!("grant {grant}: {stage} unconfirmed: {e}")))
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

// A blocked pipe must not hold up the handoff timer or withdrawal. A
// writable poll races other writers, and O_NONBLOCK on fd 2 would also
// change the caller's descriptor. Copy one staged line without waiting.
pub(super) fn handoff_message(message: std::fmt::Arguments<'_>) {
    use rustix::fs::{FileType, fstat};
    use rustix::pipe::{PIPE_BUF, PipeFlags, SpliceFlags, pipe_with, tee};
    use std::io::Write;

    let stderr = io::stderr();
    let Ok(stat) = fstat(&stderr) else { return };
    if FileType::from_raw_mode(stat.st_mode) != FileType::Fifo {
        let _ = writeln!(stderr.lock(), "{message}");
        return;
    }
    let mut bytes = [0; PIPE_BUF];
    let mut line = io::Cursor::new(&mut bytes[..]);
    if writeln!(line, "{message}").is_err() {
        return;
    }
    let len = line.position() as usize;
    let Ok((read, write)) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK) else {
        return;
    };
    if rustix::io::write(&write, &bytes[..len]) == Ok(len) {
        let _ = tee(&read, &stderr, len, SpliceFlags::NONBLOCK);
    }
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
                        handoff_message(format_args!(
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
                handoff_message(format_args!(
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
