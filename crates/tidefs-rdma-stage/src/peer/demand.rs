// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One authenticated selection on the *same* stream as the route exchange.
//! No cache search by caller-provided digest and no untrusted provider address.
use super::*;
use tidefs_delegation_rpc::INLINE_CHUNKS;
fn selector(ordinal: u64) -> io::Result<[u8; 16]> {
    if ordinal >= INLINE_CHUNKS as u64 {
        return Err(invalid());
    }
    let mut s = [0; 16];
    s[..5].copy_from_slice(b"TDFQ\x01");
    s[8..].copy_from_slice(&ordinal.to_le_bytes());
    Ok(s)
}
fn selected(b: [u8; 16]) -> io::Result<u64> {
    let n = u64::from_le_bytes(b[8..].try_into().unwrap());
    if b != selector(n)? {
        return Err(invalid());
    }
    Ok(n)
}
fn binding(ctx: [u8; 32], req: [u8; 16]) -> [u8; 32] {
    let mut d = digest::Context::new(&digest::SHA256);
    d.update(b"TideFS-RC/demand/v1\0");
    d.update(&req);
    d.update(&ctx);
    d.finish().as_ref().try_into().unwrap()
}
/// A caller-provisioned participant in one quorum-discovered ordered pair.
/// Each call consumes a fresh stream and QP. The server chooses neither a
/// grant nor a key from wire fields. No implicit reconnect after a post.
#[cfg(feature = "verbs")]
pub struct DemandPeer<'a, 'p> {
    pub holder: &'a Holder,
    pub pair: &'p ReadPair,
    pub identity: &'p Identity,
    pub gids: [[u8; 16]; 2],
    pub cache: &'a tidefs_delegation_rpc::VolumeCache,
}
#[cfg(feature = "verbs")]
impl<'a> DemandPeer<'a, '_> {
    fn check(&self, role: Role) -> io::Result<()> {
        let (o, leaf) = match role {
            Role::Source => self.pair.source(),
            Role::Sink => self.pair.sink(),
        };
        if self.holder.principal() != (o.scope, leaf) || self.identity.leaf() != leaf {
            return Err(denied());
        }
        Ok(())
    }
    /// Prepare one encrypted SEND for a peer that has already posted its
    /// receive. No application memory or reusable routing information is exposed.
    pub fn prepare_send_with(
        &self,
        socket: TcpStream,
        load: impl FnOnce(tidefs_canonical_frame::FrameRef) -> io::Result<()>,
    ) -> io::Result<(u64, PreparedSend<'a>)> {
        self.check(Role::Source)?;
        IncomingDemand::accept(self.identity, socket, &self.pair.sink().1)?
            .prepare_send_with(self, load)
    }
}
/// A bounded selector and route header from one leaf-pinned TLS connection.
/// Has not acquired a grant, allocated a QP, loaded a payload or replied.
/// Keeping it across a pair lookup preserves the same TLS exporter.
#[cfg(feature = "verbs")]
pub struct IncomingDemand {
    link: link::Link,
    local: CertificateDer<'static>,
    remote: CertificateDer<'static>,
    req: [u8; 16],
    call: [u8; 64],
    ordinal: u64,
}
#[cfg(feature = "verbs")]
impl IncomingDemand {
    pub fn accept(
        identity: &Identity,
        socket: TcpStream,
        expected_sink: &CertificateDer<'static>,
    ) -> io::Result<Self> {
        let mut link = identity.server(socket, expected_sink)?;
        let req = link.read()?;
        let ordinal = selected(req)?;
        let call = link.read()?;
        link.allow_demand_control();
        Ok(Self {
            link,
            req,
            ordinal,
            call,
            local: identity.leaf().clone(),
            remote: expected_sink.clone(),
        })
    }
    /// Recheck the accepted stream against this pair. Only a verified cache
    /// miss calls `load`; the callback cannot supply bytes or mark a frame ready.
    pub fn prepare_send_with<'a>(
        self,
        participant: &DemandPeer<'a, '_>,
        load: impl FnOnce(tidefs_canonical_frame::FrameRef) -> io::Result<()>,
    ) -> io::Result<(u64, PreparedSend<'a>)> {
        let Self {
            link: s,
            req,
            ordinal: ord,
            call,
            local,
            remote,
        } = self;
        participant.check(Role::Source)?;
        if local != participant.pair.source().1 || remote != participant.pair.sink().1 {
            return Err(denied());
        }
        let mut ep = Endpoint::open_inline(
            participant.holder,
            participant.pair,
            Role::Source,
            participant.gids,
            participant.cache,
            ord,
        )?
        .0;
        ep.ctx = binding(ep.ctx, req);
        peer(call, 1, ep.ctx, ep.gid, ep.idle.route())?;
        let mut bytes = [0; FRAME_BYTES];
        let f = ep.pin.0.as_ref().unwrap();
        match f.encode_cached(&mut bytes) {
            Ok(()) => (),
            Err(tidefs_delegation_rpc::CacheReadError::NotCached) => {
                load(f.expected())?;
                f.encode_cached(&mut bytes)
                    .map_err(|e| fail(Error::Read(e)))?;
            }
            Err(e) => return Err(fail(Error::Read(e))),
        };
        Ok((ord, ep.prepare_on(s, call, &bytes)?))
    }
}
#[cfg(feature = "verbs")]
impl<'a> DemandPeer<'a, '_> {
    /// Fill one allocated frame in the sink's verified cache. Never receives an
    /// application block or imports a map from the source. Ambiguity retains the pin.
    pub fn fetch(
        &self,
        socket: TcpStream,
        name: ServerName<'static>,
        ordinal: u64,
    ) -> Result<(), ReceiveError<'a>> {
        let (rx, _) = self.start_fetch(socket, name, ordinal)?;
        rx.finish_into(None, Instant::now() + Duration::from_secs(3))
    }
    /// Fill the cache if this sink can reserve a local endpoint. On budget
    /// refusal, do not dial or post: the caller must check the verified cache
    /// for the selected frame. A refused TCP connect has the same cache-miss
    /// behavior. Other errors, including any on an established stream, propagate.
    pub fn fill_if_available(
        &self,
        dial: impl FnOnce() -> io::Result<TcpStream>,
        name: ServerName<'static>,
        ordinal: u64,
    ) -> Result<(), ReceiveError<'a>> {
        let Some((rx, _)) = self.try_start_fetch(dial, name, ordinal)? else {
            return Ok(());
        };
        rx.finish_into(None, Instant::now() + Duration::from_secs(3))
    }
    /// Return the posted receive and expected payload length. The caller must
    /// poll this same flight. Dropping it pending does not retire the holder pin.
    pub fn start_fetch(
        &self,
        socket: TcpStream,
        name: ServerName<'static>,
        ordinal: u64,
    ) -> Result<(PeerFlight<'a>, usize), ReceiveError<'a>> {
        self.try_start_fetch(|| Ok(socket), name, ordinal)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::WouldBlock).into())
    }
    fn try_start_fetch(
        &self,
        dial: impl FnOnce() -> io::Result<TcpStream>,
        name: ServerName<'static>,
        ordinal: u64,
    ) -> Result<Option<(PeerFlight<'a>, usize)>, ReceiveError<'a>> {
        self.check(Role::Sink)?;
        let req = selector(ordinal)?;
        let Some(Endpoint(mut ep)) = Endpoint::try_open_inline(
            self.holder,
            self.pair,
            Role::Sink,
            self.gids,
            self.cache,
            ordinal,
        )?
        else {
            return Ok(None);
        };
        let len = ep.pin.0.as_ref().unwrap().expected().payload_len as usize;
        ep.ctx = binding(ep.ctx, req);
        let socket = match dial() {
            Ok(s) => s,
            // No stream or posted receive. Dropping this idle endpoint releases its pin.
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut s = self.identity.client(socket, name, &self.pair.source().1)?;
        s.write(&req)?;
        s.allow_demand_control();
        Ok(Some((ep.sink_on(s)?, len)))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn route_context_rejects_another_selector_or_pair() {
        let a = selector(1).unwrap();
        let b = selector(2).unwrap();
        let local = Route {
            gid: [1; 16],
            qpn: 1,
            psn: 2,
        };
        let remote = Route {
            gid: [2; 16],
            qpn: 2,
            psn: 3,
        };
        let call = header(1, binding([4; 32], a), remote);
        assert!(peer(call, 1, binding([4; 32], a), remote.gid, local).is_ok());
        for wrong in [binding([4; 32], b), binding([5; 32], a), [4; 32]] {
            assert!(peer(call, 1, wrong, remote.gid, local).is_err());
        }
    }
    #[test]
    fn request_is_canonical_bounded_and_separate_from_scheduled_setup() {
        let ctx = [0x35; 32];
        for n in 0..INLINE_CHUNKS as u64 {
            let b = selector(n).unwrap();
            assert_eq!(selected(b).unwrap(), n);
            assert_ne!(binding(ctx, b), ctx);
            for i in 0..8 {
                let mut bad = b;
                bad[i] ^= 1;
                assert!(selected(bad).is_err());
            }
            let next = selector((n + 1) % INLINE_CHUNKS as u64).unwrap();
            assert_ne!(binding(ctx, b), binding(ctx, next));
        }
        assert!(selector(INLINE_CHUNKS as u64).is_err());
        let mut bad = selector(0).unwrap();
        bad[8..].fill(0xff);
        assert!(selected(bad).is_err());
    }
}
