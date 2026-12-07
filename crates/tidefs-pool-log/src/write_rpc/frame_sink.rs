// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Sink side of quorum-routed peer reads. No device, application buffer, or
//! implicit post retry. A routing hint and a discard observer are not grants.
use super::Client;
use std::{
    io,
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};
use tidefs_canonical_frame::FrameRef;
use tidefs_delegation_rpc::{authority::pairing::Lookup, GrantOffer, Holder, Scope, VolumeCache};
use tidefs_rdma_stage::peer::{valid_unicast_gid, DemandPeer, Identity, ReceiveDrain, Role};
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
pub struct FrameSink<'a> {
    client: &'a Client,
    holder: &'a Holder,
    cache: &'a VolumeCache,
    source: PeerSource<'a>,
    lookup: Lookup,
    name: ServerName<'static>,
    slot: u64,
    pending: Option<ReceiveDrain<'a>>,
}
impl Client {
    /// Validate the local reader and map before exposing a receiver. A warm
    /// map needs no network round; the slot remains only a preferred route.
    pub async fn prepare_frame_sink<'a>(
        &'a self,
        first: u64,
        holder: &'a Holder,
        offer: GrantOffer,
        cache: &'a VolumeCache,
        source: PeerSource<'a>,
    ) -> io::Result<FrameSink<'a>> {
        self.check_read_offer(holder, offer)?;
        if source.scope.pool != offer.scope.pool
            || source.scope.dataset != offer.scope.dataset
            || source.scope.holder == offer.scope.holder
            || !source.gids.iter().all(valid_unicast_gid)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let name = source
            .name
            .to_owned()
            .try_into()
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        let slot = self
            .prepare_reader_map(first, cache, holder, offer.serial)
            .await?;
        let lookup = Lookup {
            own: offer,
            other: source.scope,
            side: Role::Sink,
        };
        Ok(FrameSink {
            client: self,
            holder,
            cache,
            source,
            lookup,
            name,
            slot,
            pending: None,
        })
    }
}
impl FrameSink<'_> {
    pub fn preferred(&self) -> u64 {
        self.slot
    }
    /// Drive the owner runtime (including its I/O driver on current-thread
    /// runtimes). Only a verified pair can start a peer connection. `Ok(())`
    /// asks the caller to check the cache; it does not promise a resident frame.
    pub fn try_fill(&mut self, rt: &Runtime, r: FrameRef) -> io::Result<()> {
        if self.pending.is_some() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        // An interrupted lookup supplied neither a pair nor frame bytes. No
        // peer connection or receive exists yet. Don't retire the device for
        // this miss, or treat a later transport failure as safe to retry.
        let (slot, pair) =
            match rt.block_on(self.client.locate_read_pair_outcome(self.slot, self.lookup)) {
                Ok(answer) => answer,
                Err(e) if super::interrupted(&e) => return Ok(()),
                Err(e) => return Err(e),
            };
        self.slot = slot;
        let Some(pair) = pair else {
            return Ok(());
        };
        DemandPeer {
            holder: self.holder,
            pair: &pair,
            identity: self.source.local_identity,
            gids: self.source.gids,
            cache: self.cache,
        }
        .fill_if_available(
            || TcpStream::connect_timeout(&self.source.addr, WAIT),
            self.name.clone(),
            r.key.ordinal,
        )
        .map_err(|e| {
            let (cause, drain) = e.into_parts();
            self.pending = drain;
            cause
        })?;
        Ok(())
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
            d.wait_until(end)?;
            self.pending = None;
        }
        Ok(())
    }
}
