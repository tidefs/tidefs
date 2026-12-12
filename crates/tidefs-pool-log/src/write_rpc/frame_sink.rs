// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Sink side of quorum-routed peer reads. No device, application buffer, or
//! implicit post retry. A routing hint and a discard observer are not grants.
use super::{block_witness, interrupted, Client};
use std::{
    io,
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};
use tidefs_delegation_rpc::{
    authority::pairing::Lookup, CacheReadError, GrantOffer, Holder, PreparedRead, Scope,
    VolumeCache,
};
use tidefs_rdma_stage::peer::{
    valid_unicast_gid, DemandEndpoint, Identity, ReceiveDrain, Role,
};
use tokio::runtime::Runtime;
use tokio_rustls::rustls::pki_types::ServerName;
const WAIT: Duration = Duration::from_secs(3);
/// Provisioned route, not authority to fetch. The pair supplies the peer leaf.
pub struct PeerSource<'a> {
    pub scope: Scope,
    pub addr: SocketAddr,
    pub name: &'a str,
    pub gids: [[u8; 16]; 2],
    pub local_identity: &'a Identity,
}
struct Route<'a> {
    source: PeerSource<'a>,
    lookup: Lookup,
    name: ServerName<'static>,
}
impl<'a> Route<'a> {
    fn new(offer: GrantOffer, source: PeerSource<'a>) -> io::Result<Self> {
        if source.scope.pool != offer.scope.pool
            || source.scope.dataset != offer.scope.dataset
            || source.scope.holder == offer.scope.holder
            || !source.gids.iter().all(valid_unicast_gid)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let name = source.name.to_owned().try_into()
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        let lookup = Lookup { own: offer, other: source.scope, side: Role::Sink };
        Ok(Self { source, lookup, name })
    }
}
pub struct FrameSink<'a> {
    client: &'a Client,
    holder: &'a Holder,
    cache: &'a VolumeCache,
    routes: [Option<Route<'a>>; 2],
    active: usize,
    slot: u64,
    pending: Option<ReceiveDrain<'a>>,
}
impl Client {
    /// For an acquired canonical read grant; never imports a fixture map.
    pub fn canonical_frame_sink<'a>(
        &'a self,
        first: u64,
        holder: &'a Holder,
        offer: GrantOffer,
        cache: &'a VolumeCache,
        source: PeerSource<'a>,
    ) -> io::Result<FrameSink<'a>> {
        self.canonical_frame_sink_with_standby(first, holder, offer, cache, source, None)
    }

    /// Admit at most one explicitly provisioned standby; addresses, GIDs and
    /// names are route hints, never identity or authority to fetch.
    pub fn canonical_frame_sink_with_standby<'a>(
        &'a self,
        first: u64,
        holder: &'a Holder,
        offer: GrantOffer,
        cache: &'a VolumeCache,
        source: PeerSource<'a>,
        standby: Option<PeerSource<'a>>,
    ) -> io::Result<FrameSink<'a>> {
        block_witness::offset(&self.domain, 0)?;
        self.peer(first)?;
        self.check_read_offer(holder, offer)?;
        if standby.as_ref().is_some_and(|s| s.scope.holder == source.scope.holder) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(FrameSink {
            client: self,
            holder,
            cache,
            routes: [Some(Route::new(offer, source)?), standby.map(|s| Route::new(offer, s)).transpose()?],
            active: 0,
            slot: first,
            pending: None,
        })
    }
}
enum FillError {
    Unavailable,
    Stop(io::Error),
}
impl From<CacheReadError> for FillError {
    fn from(e: CacheReadError) -> Self {
        Self::Stop(io::Error::other(format!("delegated read: {e:?}")))
    }
}
impl<'a> FrameSink<'a> {
    pub fn preferred(&self) -> u64 {
        self.slot
    }
    /// Before exposing the device, require a quorum-checked pair for the
    /// exact offer. Later cache misses still obtain new decisions.
    pub async fn check_source(&mut self) -> io::Result<u64> {
        for (index, route) in self.routes.iter().enumerate() {
            let Some(route) = route else { continue };
            let (slot, pair) = self.client.locate_read_pair_outcome(self.slot, route.lookup).await?;
            self.slot = slot;
            if pair.is_some() {
                self.active = index;
                return Ok(slot);
            }
        }
        Err(io::ErrorKind::PermissionDenied.into())
    }
    /// Capture a canonical read by two independent verified receives. The
    /// device owner publishes the entire private block against its read gate.
    /// `None` refuses this I/O with no outstanding receive. The next request
    /// must get a fresh witness; private fragments from this read are discarded.
    pub fn prepare_block(&mut self, rt: &Runtime, block: u64) -> io::Result<Option<PreparedRead<'a>>> {
        block_witness::offset(&self.client.domain, block)?;
        if self.pending.is_some() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let client = self.client;
        let holder = self.holder;
        let offer = self.routes[0].as_ref().expect("primary route").lookup.own;
        let witness = rt.block_on(client.probe_read_roster(self.slot, |id| {
            client.canonical_block_witness(id, holder, offer, block)
        }));
        let (slot, refs) = match witness {
            Ok(witness) => witness,
            Err(e) if interrupted(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        self.slot = slot;
        match self.cache
            .prepare_witnessed_block(holder, offer, refs, |reference, dst| {
                // Only a checked absence or an endpoint refusal before
                // posting advances to the other route. Every other outcome
                // ends this request; a drain remains owned by this sink.
                for index in [self.active, 1 - self.active] {
                    let Some(route) = &self.routes[index] else { continue };
                    let (slot, pair) = match rt
                        .block_on(client.locate_read_pair_outcome(self.slot, route.lookup))
                    {
                        Ok(decision) => decision,
                        Err(e) if interrupted(&e) => return Err(FillError::Unavailable),
                        Err(e) => return Err(FillError::Stop(e)),
                    };
                    self.slot = slot;
                    let Some(pair) = pair else { continue };
                    let received = DemandEndpoint {
                        holder,
                        pair: &pair,
                        identity: route.source.local_identity,
                        gids: route.source.gids,
                    }
                    .try_receive_witnessed(
                        || TcpStream::connect_timeout(&route.source.addr, WAIT),
                        route.name.clone(),
                        reference,
                        dst,
                    )
                    .map_err(|e| {
                        let (cause, drain) = e.into_parts();
                        self.pending = drain;
                        FillError::Stop(cause)
                    })?;
                    if received {
                        self.active = index;
                        return Ok(());
                    }
                }
                Err(FillError::Unavailable)
            }) {
            Ok(block) => Ok(Some(block)),
            Err(FillError::Unavailable) => Ok(None),
            Err(FillError::Stop(e)) => Err(e),
        }
    }
    /// Require a definite discard before an owner can confirm teardown. If
    /// the wait fails, the same observer remains; drop is not a completion.
    pub fn drain(&mut self) -> io::Result<()> {
        self.drain_until(Instant::now() + WAIT)
    }
    /// A timeout retains the same discard, even if its completion is already
    /// waiting in the CQ. Neither timeout nor a provider error is a receipt.
    pub fn drain_until(&mut self, end: Instant) -> io::Result<()> {
        if let Some(d) = self.pending.as_mut() {
            let receipt = d.wait_until(end)?;
            self.pending = None;
            eprintln!("cluster frame sink: receive discarded: {receipt:?}");
        }
        Ok(())
    }
}
