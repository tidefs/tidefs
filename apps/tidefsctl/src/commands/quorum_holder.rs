// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Common fixed holder-service roster, credential loading and exact control retries.
use super::cluster::quorum::{identity, read_der};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
    RootCertStore,
};
use serde::Deserialize;
use std::{
    fs, io, net::SocketAddr, num::NonZeroU64 as Nz, os::unix::fs::MetadataExt, path::PathBuf,
    time::Duration,
};
use tidefs_delegation_rpc::{Access, GrantOffer, Holder, Scope};
use tidefs_pool_log::{
    transport::Peer,
    write_rpc::{Client, TryGrant},
    Domain,
};
use tokio::time::{sleep, timeout};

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
    pub peer_cache_slots: Option<u8>,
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
        if self.domain_values()? != (domain.root, domain.volume_bytes)
            || self.peer_cache_slots != domain.peer_cache_slots
        {
            return Err(bad(
                "holder genesis/capacity/cache budget does not match the canonical voter",
            ));
        }
        let scope = peer_scope(&domain, &credential.id, credential.incarnation)?;
        let dir = credential.state_dir;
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
        let client = Client::new(
            domain,
            peers.try_into().map_err(|_| bad("expected three voters"))?,
            roots.clone(),
            chain.clone(),
            key.clone_key(),
        )?;
        Ok(Owner {
            scope,
            roots,
            chain,
            key,
            dir,
            client,
        })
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
            peer_cache_slots: self.peer_cache_slots,
        };
        if volume_bytes == 0
            || !volume_bytes.is_multiple_of(4096)
            || root == [0; 32]
            || root == Domain::empty_volume(pool, dataset).root
        {
            return Err(bad(
                "expected a non-fixture volume genesis and nonzero 4 KiB aligned capacity",
            ));
        }
        Ok(domain)
    }
}

impl Owner {
    pub fn start(self) -> io::Result<(Client, Holder)> {
        Ok((
            self.client,
            Holder::start(&self.dir, self.scope, self.roots, self.chain, self.key)?,
        ))
    }
    #[cfg(all(feature = "block-volume", target_os = "linux"))]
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
    acquire_inner(client, holder, mode, first, false).await.map(|(id, offer, _)| (id, offer))
}

#[cfg(target_os = "linux")]
pub(super) async fn acquire_reader(
    client: &Client,
    holder: &Holder,
    wants_cache: bool,
) -> io::Result<(u64, GrantOffer, bool)> {
    acquire_inner(client, holder, Access::Read, 1, wants_cache).await
}

async fn acquire_inner(
    client: &Client,
    holder: &Holder,
    mode: Access,
    first: u64,
    wants_cache: bool,
) -> io::Result<(u64, GrantOffer, bool)> {
    let (id, (answer, cached)) = route(first, async |id| {
        if wants_cache {
            client.try_acquire_cached_reader(id, holder, Nz::MIN).await
        } else {
            client.try_acquire(id, holder, mode, Nz::MIN).await.map(|grant| (grant, false))
        }
    })
    .await?;
    match answer {
        TryGrant::Granted(o) => Ok((id, o, cached)),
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
