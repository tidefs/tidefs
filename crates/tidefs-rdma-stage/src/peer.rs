// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One two-sided encrypted frame between two read holders. A socket exchange
//! cannot turn an already used endpoint back into a fresh lane.
use super::*;
use ring::{aead, digest};
use rustls::{
    pki_types::{CertificateDer, ServerName},
    RootCertStore,
};
use std::{
    net::TcpStream,
    time::{Duration, Instant},
};
use tidefs_delegation_rpc::authority::ReadPair;
mod link;
mod receive;
pub use link::Identity;
pub use receive::ReceiveError;
const LABEL: &[u8] = b"EXPORTER-TideFS-RC-one-frame-v1";
fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn fail(e: Error) -> io::Error {
    io::Error::other(format!("stage: {e:?}"))
}
pub use tidefs_delegation_rpc::authority::pairing::Side as Role;
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(super) struct Route {
    pub(super) gid: [u8; 16],
    pub(super) qpn: u32,
    pub(super) psn: u32,
}
/// Both provisioned and wire RC routes require a nonzero unicast GID.
pub fn valid_unicast_gid(g: &[u8; 16]) -> bool {
    *g != [0; 16] && g[0] != 0xff
}
impl Route {
    fn encode(self) -> [u8; 24] {
        let mut b = [0; 24];
        b[..16].copy_from_slice(&self.gid);
        b[16..20].copy_from_slice(&self.qpn.to_le_bytes());
        b[20..].copy_from_slice(&self.psn.to_le_bytes());
        b
    }
    fn decode(b: [u8; 24], gid: [u8; 16]) -> io::Result<Self> {
        let r = Self {
            gid: b[..16].try_into().unwrap(),
            qpn: u32::from_le_bytes(b[16..20].try_into().unwrap()),
            psn: u32::from_le_bytes(b[20..].try_into().unwrap()),
        };
        if !valid_unicast_gid(&gid)
            || r.gid != gid
            || r.qpn == 0
            || r.qpn >= 1 << 24
            || r.psn >= 1 << 24
        {
            return Err(denied());
        }
        Ok(r)
    }
}
pub(super) trait Idle: Port + Sized + 'static {
    fn route(&self) -> Route;
    fn connect(&mut self, remote: Route) -> io::Result<()>;
}
fn context(pair: &ReadPair, r: tidefs_canonical_frame::FrameRef) -> [u8; 32] {
    let mut h = digest::Context::new(&digest::SHA256);
    h.update(b"TideFS-RC/v1:source,sink,frame\0");
    for (o, leaf) in [pair.source(), pair.sink()] {
        let s = o.scope;
        h.update(&s.pool);
        h.update(&s.dataset);
        h.update(&s.holder);
        h.update(&s.incarnation.get().to_le_bytes());
        h.update(&o.serial.get().to_le_bytes());
        h.update(&o.view.applied_index.get().to_le_bytes());
        h.update(&o.view.root_digest);
        h.update(digest::digest(&digest::SHA256, leaf).as_ref());
    }
    h.update(&r.key.ordinal.to_le_bytes());
    h.update(&r.digest);
    h.finish().as_ref().try_into().unwrap()
}
fn header(kind: u8, ctx: [u8; 32], route: Route) -> [u8; 64] {
    let mut b = [0; 64];
    b[..4].copy_from_slice(b"TDRS");
    b[4] = 1;
    b[5] = kind;
    b[8..40].copy_from_slice(&ctx);
    b[40..].copy_from_slice(&route.encode());
    b
}
fn peer(h: [u8; 64], kind: u8, ctx: [u8; 32], gid: [u8; 16], local: Route) -> io::Result<Route> {
    let r = Route::decode(h[40..].try_into().unwrap(), gid)?;
    if h != header(kind, ctx, r) || (r.gid, r.qpn) == (local.gid, local.qpn) {
        return Err(denied());
    }
    Ok(r)
}
fn transcript(a: &[u8; 64], b: &[u8; 64]) -> [u8; 32] {
    let mut h = digest::Context::new(&digest::SHA256);
    h.update(a);
    h.update(b);
    h.finish().as_ref().try_into().unwrap()
}
// There is exactly one message for each fresh exporter key. Neither the key
// nor any method which can seal twice is exposed to callers.
fn nonce() -> aead::Nonce {
    aead::Nonce::assume_unique_for_key([0; 12])
}
struct Opening {
    key: aead::LessSafeKey,
    tag: [u8; 16],
    context: [u8; 32],
}
#[must_use = "poll to definite local completion, or retain staging and the pin"]
pub struct PeerFlight<'a> {
    lane: Lane<'a>,
    open: Option<Opening>,
}
impl<'a> PeerFlight<'a> {
    #[cfg(test)]
    pub(super) fn scripted(lane: Lane<'a>) -> Self {
        Self { lane, open: None }
    }
    /// Stop this dedicated receive QP and discard, never publish, its result.
    /// Moving the QP to ERR requests a flush but does not prove local drain.
    /// A failed transition or an abandoned drain retains staging and the pin.
    pub fn discard_receive(mut self) -> Result<ReceiveDrain<'a>, Error> {
        if self.lane.quarantined {
            return Err(Error::Quarantined);
        }
        if self.lane.flight.as_ref().map(|f| f.op) != Some(Op::Recv) {
            return Err(Error::UnexpectedCompletion);
        }
        if let Err(e) = self.lane.port.flush() {
            self.lane.quarantine();
            return Err(Error::Provider(e));
        }
        Ok(ReceiveDrain { lane: self.lane })
    }
    /// Wait only for this posted SEND. An expired budget leaves the flight
    /// with the caller; a later wait polls the same CQ and cannot repost it.
    pub fn wait_send_until(&mut self, end: Instant) -> io::Result<()> {
        if self.lane.quarantined {
            return Err(fail(Error::Quarantined));
        }
        if self.lane.flight.as_ref().map(|f| f.op) != Some(Op::Send) {
            return Err(invalid());
        }
        while Instant::now() < end {
            match self.poll(&mut []).map_err(fail)? {
                Progress::Sent => return Ok(()),
                Progress::Pending => std::thread::yield_now(),
                Progress::Published => return Err(invalid()),
            }
        }
        Err(io::ErrorKind::TimedOut.into())
    }
    pub fn poll(&mut self, dst: &mut [u8]) -> Result<Progress, Error> {
        self.poll_into(Some(dst))
    }
    fn poll_into(&mut self, dst: Option<&mut [u8]>) -> Result<Progress, Error> {
        self.lane.poll_with(dst, |b| {
            // The closure runs only for a matched receive. A missing key must
            // never turn a remote endpoint into a plaintext lane.
            let o = self.open.take().ok_or_else(denied)?;
            o.key
                .open_in_place_separate_tag(
                    nonce(),
                    aead::Aad::from(o.context),
                    o.tag.into(),
                    b,
                    0..,
                )
                .map_err(|_| denied())?;
            Ok(())
        })
    }
}
/// A private CQ for one receive on a terminal queue pair. No publication or
/// repost operation is available. Drop before completion quarantines the lane.
#[must_use = "poll to definite local discard; requesting a flush alone does not drain"]
pub struct ReceiveDrain<'a> {
    lane: Lane<'a>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscardedReceive {
    Flushed,
    AlreadyCompleted,
}
impl ReceiveDrain<'_> {
    /// Empty CQ means still pinned. Other errors and mismatches are ambiguous.
    /// Neither terminal result acknowledges any remote operation or grant.
    pub fn poll(&mut self) -> Result<Option<DiscardedReceive>, Error> {
        let lane = &mut self.lane;
        if lane.quarantined {
            return Err(Error::Quarantined);
        }
        let f = lane.flight.as_ref().ok_or(Error::UnexpectedCompletion)?;
        let c = match lane.port.poll() {
            Ok(None) => return Ok(None),
            Ok(Some(c)) => c,
            Err(e) => {
                lane.quarantine();
                return Err(Error::Provider(e));
            }
        };
        let result = if c.id == f.id && c.qp == lane.port.qp() {
            match c.kind {
                CompletionKind::Flushed => Some(DiscardedReceive::Flushed),
                CompletionKind::Success(Op::Recv) if c.len as usize <= FRAME_BYTES => {
                    Some(DiscardedReceive::AlreadyCompleted)
                }
                _ => None,
            }
        } else {
            None
        };
        let Some(out) = result else {
            lane.quarantine();
            return Err(Error::UnexpectedCompletion);
        };
        lane.flight.take().unwrap().frame.finish()?;
        Ok(Some(out))
    }
}
struct IdleUse<'a>(Option<FrameUse<'a>>);
impl Drop for IdleUse<'_> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            let _ = f.finish();
        }
    }
}
/// The peer confirmed its receive post, but the local SEND has not been posted.
/// Dropping this releases only the local idle use. It cannot cancel or drain the
/// remote receive. Keep the negotiation and submission in one bounded operation.
#[must_use = "the remote receive needs a matching SEND or independent evidence of quiescence"]
pub struct PreparedSend<'a> {
    lane: Lane<'a>,
    pin: IdleUse<'a>,
    sealed: [u8; FRAME_BYTES],
}
/// The local provider boundary, not a receipt for the remote receive.
#[derive(Debug)]
pub enum SendError {
    /// Recall closed the local gate before entering the provider.
    NotPosted(io::Error),
    /// No exact completion proved the SEND retired. Retain the grant.
    Uncertain(io::Error),
}
impl<'a> PreparedSend<'a> {
    /// Consume this setup exactly once. Recall is checked again inside the
    /// bounded provider post; no new work is admitted by the old negotiation.
    pub fn post(mut self) -> Result<PeerFlight<'a>, SendError> {
        self.lane
            .post(self.pin.0.take().unwrap(), Some(&self.sealed))
            .map_err(|error| match error {
                // Lane returns Read only when the gate refused the provider
                // and the attempt's local pin was finished (or refused).
                Error::Read(_) => SendError::NotPosted(fail(error)),
                _ => SendError::Uncertain(fail(error)),
            })?;
        Ok(PeerFlight {
            lane: self.lane,
            open: None,
        })
    }
}
struct Setup<'a, P> {
    idle: P,
    pin: IdleUse<'a>,
    ctx: [u8; 32],
    role: Role,
    local: CertificateDer<'static>,
    remote: CertificateDer<'static>,
    gid: [u8; 16],
}
impl<'a, P: Idle> Setup<'a, P> {
    fn new(
        open: impl FnOnce() -> io::Result<Option<P>>,
        h: &'a Holder,
        pair: &ReadPair,
        role: Role,
        gids: [[u8; 16]; 2],
        map: &VolumeProjection<'_>,
        ordinal: u64,
    ) -> io::Result<Self> {
        Self::with_frame(open, h, pair, role, gids, |serial| {
            FrameUse::begin(h, serial, map, ordinal)
        })?
        .ok_or_else(|| io::ErrorKind::WouldBlock.into())
    }
    fn with_frame(
        open: impl FnOnce() -> io::Result<Option<P>>,
        h: &'a Holder,
        pair: &ReadPair,
        role: Role,
        gids: [[u8; 16]; 2],
        begin: impl FnOnce(NonZeroU64) -> Result<FrameUse<'a>, CacheReadError>,
    ) -> io::Result<Option<Self>> {
        let ((o, local), (_, remote)) = match role {
            Role::Source => (pair.source(), pair.sink()),
            Role::Sink => (pair.sink(), pair.source()),
        };
        if h.principal() != (o.scope, local) || !gids.iter().all(valid_unicast_gid) {
            return Err(denied());
        }
        let f = begin(o.serial).map_err(|e| fail(Error::Read(e)))?;
        let ctx = context(pair, f.expected());
        let v = f.view();
        let pin = IdleUse(Some(f));
        if v != o.view {
            return Err(denied());
        }
        // No WR has been posted. Keep the idle pin across provider setup, but
        // do not hold the holder lock while allocating the QP and registering memory.
        let Some(port) = open()? else {
            return Ok(None);
        };
        let route = port.route();
        Route::decode(route.encode(), gids[0])?;
        Ok(Some(Self {
            idle: port,
            pin,
            ctx,
            role,
            local: local.clone(),
            remote: remote.clone(),
            gid: gids[1],
        }))
    }
    fn sink(
        self,
        id: &Identity,
        socket: TcpStream,
        name: ServerName<'static>,
    ) -> Result<PeerFlight<'a>, ReceiveError<'a>> {
        if self.role != Role::Sink || id.leaf() != &self.local {
            return Err(denied().into());
        }
        let s = id.client(socket, name, &self.remote)?;
        self.sink_on(s)
    }
    fn sink_on(mut self, mut s: link::Link) -> Result<PeerFlight<'a>, ReceiveError<'a>> {
        let local = self.idle.route();
        let call = header(1, self.ctx, local);
        s.write(&call)?;
        let rep = s.read()?;
        let tag = s.read()?;
        s.end()?;
        let remote = peer(rep, 2, self.ctx, self.gid, local)?;
        let ctx = transcript(&call, &rep);
        let open = Opening {
            key: s.key(ctx)?,
            context: ctx,
            tag,
        };
        self.idle.connect(remote)?;
        let mut lane = Lane::new(Box::new(self.idle));
        lane.post(self.pin.0.take().unwrap(), None).map_err(fail)?;
        PeerFlight {
            lane,
            open: Some(open),
        }
        .announce_receive(|| {
            s.write(&ctx)?;
            s.close()
        })
    }
    fn source(
        self,
        id: &Identity,
        socket: TcpStream,
        frame: &[u8; FRAME_BYTES],
    ) -> io::Result<PeerFlight<'a>> {
        if self.role != Role::Source || id.leaf() != &self.local {
            return Err(denied());
        }
        if verify(&self.pin.0.as_ref().unwrap().expected(), frame).is_err() {
            return Err(invalid());
        }
        let mut s = id.server(socket, &self.remote)?;
        let call = s.read()?;
        self.prepare_on(s, call, frame)?.post().map_err(|e| match e {
            SendError::NotPosted(e) | SendError::Uncertain(e) => e,
        })
    }
    fn prepare_on(
        mut self,
        mut s: link::Link,
        call: [u8; 64],
        frame: &[u8; FRAME_BYTES],
    ) -> io::Result<PreparedSend<'a>> {
        let local = self.idle.route();
        let remote = peer(call, 1, self.ctx, self.gid, local)?;
        let rep = header(2, self.ctx, local);
        let ctx = transcript(&call, &rep);
        let mut sealed = *frame;
        let tag = s
            .key(ctx)?
            .seal_in_place_separate_tag(nonce(), aead::Aad::from(ctx), &mut sealed)
            .map_err(|_| invalid())?;
        self.idle.connect(remote)?;
        s.write(&rep)?;
        s.write(tag.as_ref())?;
        s.close()?;
        if s.read::<32>()? != ctx {
            return Err(denied());
        }
        s.end()?;
        Ok(PreparedSend {
            lane: Lane::new(Box::new(self.idle)),
            pin: self.pin,
            sealed,
        })
    }
}

/// Both GIDs are trusted configuration, not discovered from the socket. The
/// local choice must match the provider port; the peer cannot redirect it.
/// Both constructors bind the local read grant and map-selected frame before
/// reserving a provider slot. Setup pins the frame but does not authorize a
/// later post: the lane checks the grant again at submission.
#[cfg(feature = "verbs")]
pub struct Endpoint<'a>(Setup<'a, crate::native::Native>);
#[cfg(feature = "verbs")]
impl<'a> Endpoint<'a> {
    pub fn open(
        h: &'a Holder,
        pair: &ReadPair,
        role: Role,
        gids: [[u8; 16]; 2],
        map: &VolumeProjection<'_>,
        ordinal: u64,
    ) -> io::Result<Self> {
        Ok(Self(Setup::new(
            crate::native::Native::try_for_peer,
            h,
            pair,
            role,
            gids,
            map,
            ordinal,
        )?))
    }
    /// The receiver needs only a verified map; the sender must also have the
    /// canonical payload in its cache when it calls `send_cached`.
    pub fn open_inline(
        h: &'a Holder,
        pair: &ReadPair,
        role: Role,
        gids: [[u8; 16]; 2],
        cache: &'a tidefs_delegation_rpc::VolumeCache,
        ordinal: u64,
    ) -> io::Result<Self> {
        Self::try_open_inline(h, pair, role, gids, cache, ordinal)?
            .ok_or_else(|| io::ErrorKind::WouldBlock.into())
    }
    fn try_open_inline(
        h: &'a Holder,
        pair: &ReadPair,
        role: Role,
        gids: [[u8; 16]; 2],
        cache: &'a tidefs_delegation_rpc::VolumeCache,
        ordinal: u64,
    ) -> io::Result<Option<Self>> {
        Ok(Setup::with_frame(
            crate::native::Native::try_for_peer,
            h,
            pair,
            role,
            gids,
            |serial| FrameUse::begin_inline(h, serial, cache, ordinal),
        )?
        .map(Self))
    }
    pub fn send_cached(self, id: &Identity, socket: TcpStream) -> io::Result<PeerFlight<'a>> {
        let mut frame = [0; FRAME_BYTES];
        self.0
            .pin
            .0
            .as_ref()
            .unwrap()
            .encode_cached(&mut frame)
            .map_err(|e| fail(Error::Read(e)))?;
        self.send(id, socket, &frame)
    }
    pub fn receive(
        self,
        id: &Identity,
        socket: TcpStream,
        source_name: ServerName<'static>,
    ) -> Result<PeerFlight<'a>, ReceiveError<'a>> {
        self.0.sink(id, socket, source_name)
    }
    pub fn send(
        self,
        id: &Identity,
        socket: TcpStream,
        frame: &[u8; FRAME_BYTES],
    ) -> io::Result<PeerFlight<'a>> {
        self.0.source(id, socket, frame)
    }
}

#[cfg(test)]
mod tests;

#[cfg(any(test, feature = "verbs"))]
mod demand;
#[cfg(feature = "verbs")]
pub use demand::{DemandEndpoint, DemandPeer, IncomingDemand};
