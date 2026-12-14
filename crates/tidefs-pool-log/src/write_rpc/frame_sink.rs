// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Sink side of quorum-routed peer reads. No device, application buffer, or
//! implicit post retry. A routing hint and a discard observer are not grants.
use super::{block_witness, interrupted, Client};
use tidefs_canonical_frame::FrameRef;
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
pub struct FrameSink<'a> {
    client: &'a Client,
    holder: &'a Holder,
    cache: &'a VolumeCache,
    source: PeerSource<'a>,
    lookup: Lookup,
    name: ServerName<'static>,
    slot: u64,
    pending: Option<ReceiveDrain<'a>>,
    range_reads: bool,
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
        block_witness::offset(&self.domain, 0)?;
        self.peer(first)?;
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
            range_reads: false,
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
    /// Opt in only on a deployment with matching voters.
    pub fn enable_range_reads(&mut self) {
        self.range_reads = true;
    }

    pub fn max_read_blocks(&self) -> usize {
        if self.range_reads { tidefs_delegation_rpc::WITNESSED_READ_BLOCKS } else { 1 }
    }
    /// Before exposing the device, require a quorum-checked pair for the
    /// exact offer. Later cache misses still obtain new decisions.
    pub async fn check_source(&mut self) -> io::Result<u64> {
        let (slot, _) = self.client.locate_read_pair(self.slot, self.lookup).await?;
        self.slot = slot;
        Ok(slot)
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
        let staged = self.cache.prepare_witnessed_block(holder, offer, refs, |reference, dst| {
            self.receive(rt, reference, dst, None)
        });
        Self::read_outcome(staged)
    }

    /// Capture one Linux request. Do not retain its witness for the next one.
    pub fn prepare_range(&mut self, rt: &Runtime, block: u64, count: usize) -> io::Result<Option<PreparedRead<'a>>> {
        if count == 1 { return self.prepare_block(rt, block); }
        if !self.range_reads || self.pending.is_some() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        block_witness::range_offset(&self.client.domain, block, count)?;
        let end = Instant::now() + WAIT;
        let client = self.client;
        let holder = self.holder;
        let offer = self.lookup.own;
        let start = crate::range_phases::clock(block, count);
        let mut attempts = 0;
        let witness = rt.block_on(async {
            tokio::time::timeout_at(end.into(), client.probe_read_roster(self.slot, async |id| {
                if start.is_some() { attempts += 1; }
                client.canonical_range_witness(id, holder, offer, block, count).await
            })).await.map_err(|_| io::ErrorKind::TimedOut)?
        });
        let (slot, (refs, phase)) = match witness {
            Ok(witness) => witness,
            Err(e) if interrupted(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        self.slot = slot;
        use crate::range_phases;
        let roster = range_phases::elapsed(start);
        let prepare = start.map(|_| Instant::now());
        let staged = self.cache.prepare_witnessed_range(holder, offer, block, refs, |reference, dst| {
            self.receive(rt, reference, dst, Some(end))
        });
        if Instant::now() >= end && staged.is_ok() { return Ok(None); }
        if start.is_some() && staged.is_ok() {
            static SAMPLES: range_phases::Series<6> = range_phases::Series::new();
            SAMPLES.record("reader", ["roster", "attempts", "connect", "exchange", "witness", "prepare"],
                [roster, attempts, phase.connect, phase.exchange, phase.total, range_phases::elapsed(prepare)]);
        }
        Self::read_outcome(staged)
    }

    fn read_outcome(staged: Result<PreparedRead<'a>, FillError>) -> io::Result<Option<PreparedRead<'a>>> {
        match staged {
            Ok(read) => Ok(Some(read)),
            Err(FillError::Unavailable) => Ok(None),
            Err(FillError::Stop(e)) => Err(e),
        }
    }

    fn receive(&mut self, rt: &Runtime, reference: FrameRef, dst: &mut [u8], end: Option<Instant>) -> Result<(), FillError> {
        let lookup = self.client.locate_read_pair_outcome(self.slot, self.lookup);
        let decision = rt.block_on(async {
            match end {
                Some(end) => tokio::time::timeout_at(end.into(), lookup).await.map_err(|_| io::ErrorKind::TimedOut)?,
                None => lookup.await,
            }
        });
        let (slot, pair) = match decision {
            Ok(decision) => decision,
            Err(e) if interrupted(&e) => return Err(FillError::Unavailable),
            Err(e) => return Err(FillError::Stop(e)),
        };
        self.slot = slot;
        let pair = pair.ok_or(FillError::Unavailable)?;
        let left = end.map_or(WAIT, |end| end.saturating_duration_since(Instant::now()));
        if left.is_zero() { return Err(FillError::Unavailable); }
        let endpoint = DemandEndpoint {
            holder: self.holder,
            pair: &pair,
            identity: self.source.local_identity,
            gids: self.source.gids,
        };
        let dial = || {
            let timeout = end.map_or(WAIT, |end| end.saturating_duration_since(Instant::now()));
            if timeout.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
            TcpStream::connect_timeout(&self.source.addr, timeout)
        };
        let result = if let Some(end) = end {
            endpoint.try_start_witnessed_receive_until(dial, self.name.clone(), reference, end)
                .and_then(|flight| match flight {
                    Some(flight) => flight.finish_receive_until(dst, end).map(|()| true),
                    None => Ok(false),
                })
        } else {
            endpoint.try_receive_witnessed(dial, self.name.clone(), reference, dst)
        };
        match result {
            Ok(true) => Ok(()),
            Ok(false) => Err(FillError::Unavailable),
            Err(e) => {
                let (cause, drain) = e.into_parts();
                self.pending = drain;
                // A missing discard observer is not proof of no post.
                Err(FillError::Stop(cause))
            }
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
