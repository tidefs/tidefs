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
pub struct FrameSink<'a> {
    client: &'a Client,
    holder: &'a Holder,
    cache: &'a VolumeCache,
    source: PeerSource<'a>,
    lookup: Lookup,
    name: ServerName<'static>,
    slot: u64,
    pending: Option<ReceiveDrain<'a>>,
    trace_phases: bool,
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
            trace_phases: std::env::var_os("TIDEFS_TEST_SINK_PHASES").is_some(),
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
        let trace = self.trace_phases;
        let started = trace.then(Instant::now);
        let mut phases = [[0; 4]; 2];
        let mut fills = 0;
        let witness = rt.block_on(client.probe_read_roster(self.slot, |id| {
            client.canonical_block_witness(id, holder, offer, block)
        }));
        let witness_ns = started.map_or(0, |at| at.elapsed().as_nanos());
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
                let pair_start = trace.then(Instant::now);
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
                let receive_start = trace.then(Instant::now);
                let mut before_dial = 0;
                let mut dial = 0;
                let received = DemandEndpoint {
                    holder,
                    pair: &pair,
                    identity: self.source.local_identity,
                    gids: self.source.gids,
                }
                .try_receive_witnessed(
                    || {
                        if let Some(at) = receive_start {
                            before_dial = at.elapsed().as_nanos();
                            let at = Instant::now();
                            let connection = TcpStream::connect_timeout(&self.source.addr, WAIT);
                            dial = at.elapsed().as_nanos();
                            connection
                        } else {
                            TcpStream::connect_timeout(&self.source.addr, WAIT)
                        }
                    },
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
                    if let (Some(pair), Some(receive)) = (pair_start, receive_start) {
                        phases[fills] = [(receive - pair).as_nanos(), receive.elapsed().as_nanos(), before_dial, dial];
                        fills += 1;
                    }
                    Ok(())
                } else {
                    Err(FillError::Unavailable)
                }
            }) {
            Ok(prepared) => {
                if let Some(at) = started {
                    let [a, b] = phases;
                    eprintln!("CUT-SINK-PHASE {block} {fills} {witness_ns} {} {} {} {} {} {} {} {} {}",
                        at.elapsed().as_nanos(), a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3]);
                }
                Ok(Some(prepared))
            }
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
