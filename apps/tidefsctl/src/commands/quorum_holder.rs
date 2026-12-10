// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Common fixed holder-service roster, credential loading and exact control retries.
use super::cluster::quorum::{identity, read_der};
use rustls::{
    RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
};
use serde::Deserialize;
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
use tidefs_pool_log::{
    Domain,
    transport::Peer,
    write_rpc::{Client, QueueResult, TryGrant},
};
use tokio::time::{Instant, sleep, timeout, timeout_at};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PeerConfig {
    address: SocketAddr,
    name: String,
    incarnation: Nz,
    certificate: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Quorum {
    pub genesis: String,
    pub volume_bytes: u64,
    pub ca: PathBuf,
    /// Fixed voter slots 1, 2, 3. Pin service leaves, not Raft leaves.
    pub peers: [PeerConfig; 3],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Credential {
    pub id: String,
    pub incarnation: Nz,
    pub certificate: PathBuf,
    pub key: PathBuf,
    pub state_dir: PathBuf,
}

pub(super) struct Owner {
    pub scope: Scope,
    roots: RootCertStore,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    dir: PathBuf,
    client: Client,
}

pub(super) fn bad(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

impl Quorum {
    pub fn open(self, target: &str, credential: Credential) -> io::Result<Owner> {
        let domain = self.domain(target)?;
        self.open_domain(domain, credential)
    }

    pub fn open_domain(self, domain: Domain, credential: Credential) -> io::Result<Owner> {
        if self.domain_values()? != (domain.root, domain.volume_bytes) {
            return Err(bad(
                "holder genesis/capacity does not match the canonical voter",
            ));
        }
        let scope = peer_scope(&domain, &credential.id, credential.incarnation)?;
        let mut roots = RootCertStore::empty();
        roots
            .add(read_der(&self.ca, false)?.into())
            .map_err(io::Error::other)?;
        let chain = vec![CertificateDer::from(read_der(
            &credential.certificate,
            false,
        )?)];
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(read_der(&credential.key, true)?));
        let mut peers = Vec::with_capacity(3);
        for p in self.peers {
            check_address(p.address)?;
            peers.push(Peer {
                addr: p.address,
                name: ServerName::try_from(p.name).map_err(io::Error::other)?,
                incarnation: p.incarnation,
                leaf: read_der(&p.certificate, false)?.into(),
            });
        }
        Owner::prepare(
            domain,
            scope,
            peers.try_into().map_err(|_| bad("expected three voters"))?,
            roots,
            chain,
            key,
            credential.state_dir,
        )
    }

    fn domain_values(&self) -> io::Result<([u8; 32], u64)> {
        let root = *self
            .genesis
            .parse::<blake3::Hash>()
            .map_err(io::Error::other)?
            .as_bytes();
        Ok((root, self.volume_bytes))
    }

    fn domain(&self, target: &str) -> io::Result<Domain> {
        let (p, d) = target
            .split_once('/')
            .ok_or_else(|| bad("cluster target requires POOL_ID/VOLUME_ID"))?;
        let (pool, dataset) = (identity(p).map_err(bad)?, identity(d).map_err(bad)?);
        let (root, volume_bytes) = self.domain_values()?;
        let domain = Domain {
            pool,
            dataset,
            root,
            filesystem: false,
            volume_bytes,
        };
        if volume_bytes == 0 || !volume_bytes.is_multiple_of(4096) || root == [0; 32] {
            return Err(bad(
                "expected a provisioned volume genesis and nonzero 4 KiB aligned capacity",
            ));
        }
        Ok(domain)
    }
}

impl Owner {
    pub fn prepare(
        domain: Domain,
        scope: Scope,
        peers: [Peer; 3],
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
        let client = Client::new(domain, peers, roots.clone(), chain.clone(), key.clone_key())?;
        Ok(Self {
            scope,
            roots,
            chain,
            key,
            dir,
            client,
        })
    }

    pub fn start(self) -> io::Result<(Client, Holder)> {
        Ok((
            self.client,
            Holder::start(&self.dir, self.scope, self.roots, self.chain, self.key)?,
        ))
    }
    pub fn rdma_identity(&self) -> io::Result<tidefs_rdma_stage::peer::Identity> {
        tidefs_rdma_stage::peer::Identity::new(
            self.roots.clone(),
            self.chain.clone(),
            self.key.clone_key(),
        )
    }
}

pub(super) fn peer_scope(domain: &Domain, id: &str, incarnation: Nz) -> io::Result<Scope> {
    Ok(Scope {
        pool: domain.pool,
        dataset: domain.dataset,
        holder: identity(id).map_err(bad)?,
        incarnation,
    })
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
    let (id, answer) = route(first, async |id| {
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
            match route(slot, async |id| client.prepare_return(id, h, grant).await).await {
                Ok((id, Some(permit))) => {
                    slot = id;
                    break permit;
                }
                Ok((_, None)) => return Err(io::Error::other("holder has not drained")),
                Err(e) if routing_error(&e) => sleep(Duration::from_millis(100)).await,
                Err(e) => return Err(e),
            }
        };
        stage = "confirm exact return";
        loop {
            match route(slot, async |id| client.finish_return(id, &permit).await).await {
                Ok((_, committed)) => return Ok(committed.get()),
                Err(e) if routing_error(&e) => (),
                Err(e) => return Err(e),
            }
            // A new leader can require a newer recall round. If the row is
            // already gone, there is no new permit; keep querying its receipt.
            match route(slot, async |id| client.prepare_return(id, h, grant).await).await {
                Ok((id, Some(next))) => {
                    let old = permit.binding().0;
                    let new = next.binding().0;
                    if new.correlation > old.correlation
                        && new.term >= old.term
                        && new.config >= old.config
                    {
                        slot = id;
                        permit = next;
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

fn routing_error(e: &io::Error) -> bool {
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
    first: u64,
    call: impl AsyncFn(u64) -> io::Result<T>,
) -> io::Result<(u64, T)> {
    let mut last = io::Error::from(io::ErrorKind::NotConnected);
    for n in 0..3 {
        let id = (first - 1 + n) % 3 + 1;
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
            match route(slot, async |id| {
                client.queue_writer(id, holder, Nz::MIN).await
            })
            .await
            {
                Ok((id, QueueResult::Granted(offer))) => return Ok((id, offer)),
                Ok((id, QueueResult::Waiting(t))) => {
                    slot = id;
                    if ticket.is_none() {
                        eprintln!(
                            "{log_prefix}: queued writer ticket {t}; waiting for grant returns"
                        );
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
        let (id, outcome) = route(slot, async |id| {
            client.withdraw_writer(id, holder, Nz::MIN).await
        })
        .await?;
        match outcome {
            QueueResult::Cancelled => Ok("withdrawal committed"),
            QueueResult::Issued(serial) => {
                let index = return_serial(client, holder, serial, id).await?;
                eprintln!(
                    "{log_prefix}: previously issued unused grant {serial} returned at committed index {index}"
                );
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RoutePeer {
    pub id: String,
    pub incarnation: Nz,
    pub gid: std::net::Ipv6Addr,
}

impl Owner {
    pub fn peer(
        &self,
        remote: &RoutePeer,
        local_gid: std::net::Ipv6Addr,
    ) -> io::Result<(Scope, [[u8; 16]; 2])> {
        let peer = Scope {
            holder: identity(&remote.id).map_err(bad)?,
            incarnation: remote.incarnation,
            ..self.scope
        };
        let gids = [local_gid.octets(), remote.gid.octets()];
        if peer.holder == self.scope.holder
            || !gids.iter().all(tidefs_rdma_stage::peer::valid_unicast_gid)
        {
            return Err(bad("expected distinct holders and unicast RDMA GIDs"));
        }
        Ok((peer, gids))
    }
}
