// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Sink side of quorum-routed peer reads. No device, application buffer, or
//! implicit post retry. A routing hint and a discard observer are not grants.
use super::{block_witness, index, interrupted, Client};
use std::{
    io,
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};
use tidefs_canonical_frame::FrameRef;
use tidefs_delegation_rpc::{
    authority::pairing::Lookup, CacheReadError, GrantOffer, Holder, PreparedRead, Scope,
    VolumeCache,
};
use tidefs_rdma_stage::peer::{
    valid_unicast_gid, DemandEndpoint, DemandPeer, Identity, ReceiveDrain, Role,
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
        let mut sink = self.frame_sink(first, holder, offer, cache, source)?;
        sink.slot = self
            .prepare_reader_map(first, cache, holder, offer.serial)
            .await?;
        Ok(sink)
    }
    /// For an acquired canonical read grant; never imports a fixture map.
    pub fn canonical_frame_sink<'a>(
        &'a self,
        first: u64,
        holder: &'a Holder,
        offer: GrantOffer,
        cache: &'a VolumeCache,
        source: PeerSource<'a>,
    ) -> io::Result<FrameSink<'a>> {
        block_witness::offset(&self.domain, 0)?;
        self.frame_sink(first, holder, offer, cache, source)
    }
    fn frame_sink<'a>(
        &'a self,
        first: u64,
        holder: &'a Holder,
        offer: GrantOffer,
        cache: &'a VolumeCache,
        source: PeerSource<'a>,
    ) -> io::Result<FrameSink<'a>> {
        index(first)?;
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
        Self::Stop(super::read::cache_err(e))
    }
}
impl<'a> FrameSink<'a> {
    pub fn preferred(&self) -> u64 {
        self.slot
    }
    /// Before exposing the device, require a quorum-checked pair for the
    /// exact offer. Later cache misses still obtain new decisions.
    pub async fn check_source(&mut self) -> io::Result<u64> {
        let (slot, _) = self.client.locate_read_pair(self.slot, self.lookup).await?;
        self.slot = slot;
        Ok(slot)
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
        let offer = self.lookup.own;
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
                // Every earlier callback returned only after a verified
                // receive completed. This lookup is before the next post.
                let (slot, pair) = match rt
                    .block_on(client.locate_read_pair_outcome(self.slot, self.lookup))
                {
                    Ok(decision) => decision,
                    Err(e) if interrupted(&e) => return Err(FillError::Unavailable),
                    Err(e) => return Err(FillError::Stop(e)),
                };
                self.slot = slot;
                // A checked absence authorizes no peer post. It says nothing
                // about the local grant, which still gates every publication.
                let Some(pair) = pair else {
                    return Err(FillError::Unavailable);
                };
                let received = DemandEndpoint {
                    holder,
                    pair: &pair,
                    identity: self.source.local_identity,
                    gids: self.source.gids,
                }
                .try_receive_witnessed(
                    || TcpStream::connect_timeout(&self.source.addr, WAIT),
                    self.name.clone(),
                    reference,
                    dst,
                )
                .map_err(|e| {
                    let (cause, drain) = e.into_parts();
                    self.pending = drain;
                    FillError::Stop(cause)
                })?;
                if received {
                    Ok(())
                } else {
                    Err(FillError::Unavailable)
                }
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
