// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One authenticated selection on the *same* stream as the route exchange.
//! No cache search by caller-provided digest and no untrusted provider address.
use super::*;
#[cfg(feature = "verbs")]
use tidefs_canonical_frame::FrameRef;
use tidefs_delegation_rpc::VOLUME_BLOCK_BYTES;
// Two frame ordinals per aligned block, within a u64 byte-addressed volume.
const ORDINALS: u64 = 2 * (u64::MAX / VOLUME_BLOCK_BYTES as u64);
fn selector(ordinal: u64) -> io::Result<[u8; 16]> {
    if ordinal >= ORDINALS {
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
    /// The selection is only a request. Validate it against the volume before
    /// opening a provider endpoint or reading any bytes.
    pub fn ordinal(&self) -> u64 {
        self.ordinal
    }
    /// The caller obtained `reference` independently of this stream. `load`
    /// can stage source bytes only; it cannot change the expected reference.
    pub fn prepare_witnessed_send<'a>(
        self,
        participant: &DemandEndpoint<'a, '_>,
        reference: FrameRef,
        load: impl FnOnce(&mut [u8; FRAME_BYTES]) -> io::Result<()>,
    ) -> io::Result<PreparedSend<'a>> {
        if self.ordinal != reference.key.ordinal {
            return Err(invalid());
        }
        participant.check(Role::Source)?;
        if self.local != participant.pair.source().1 || self.remote != participant.pair.sink().1 {
            return Err(denied());
        }
        let mut ep = participant
            .open(Role::Source, reference)?
            .ok_or(io::ErrorKind::WouldBlock)?;
        ep.ctx = binding(ep.ctx, self.req);
        peer(self.call, 1, ep.ctx, ep.gid, ep.idle.route())?;
        let mut bytes = [0; FRAME_BYTES];
        load(&mut bytes)?;
        if verify(&reference, &bytes).is_err() {
            return Err(invalid());
        }
        ep.prepare_on(self.link, self.call, &bytes)
    }
}

/// Shared one-frame demand transport, independent of how the trusted volume
/// selected the immutable reference. It never accepts a peer-supplied digest.
#[cfg(feature = "verbs")]
pub struct DemandEndpoint<'a, 'p> {
    pub holder: &'a Holder,
    pub pair: &'p ReadPair,
    pub identity: &'p Identity,
    pub gids: [[u8; 16]; 2],
}

#[cfg(feature = "verbs")]
impl<'a> DemandEndpoint<'a, '_> {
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
    fn open(
        &self,
        role: Role,
        reference: FrameRef,
    ) -> io::Result<Option<Setup<'a, crate::native::Native>>> {
        let (offer, _) = match role {
            Role::Source => self.pair.source(),
            Role::Sink => self.pair.sink(),
        };
        Setup::with_frame(
            crate::native::Native::try_for_peer,
            self.holder,
            self.pair,
            role,
            self.gids,
            |_| FrameUse::begin_witnessed(self.holder, *offer, reference),
        )
    }
    /// Copy verified payload to private staging. `Ok(false)` means no
    /// endpoint was available or connect was refused before receive setup.
    /// A timeout after posting may return a drain, not a settled refusal.
    pub fn try_receive_witnessed(
        &self,
        dial: impl FnOnce() -> io::Result<TcpStream>,
        name: ServerName<'static>,
        reference: FrameRef,
        dst: &mut [u8],
    ) -> Result<bool, ReceiveError<'a>> {
        if dst.len() != reference.payload_len as usize {
            return Err(invalid().into());
        }
        let Some(flight) = self.try_start_witnessed_receive(dial, name, reference)? else {
            return Ok(false);
        };
        flight.finish_receive_until(dst, Instant::now() + Duration::from_secs(3))?;
        Ok(true)
    }
    /// Post one receive against the caller's authenticated grant witness.
    /// The owner must observe this flight's completion or definite discard.
    pub fn try_start_witnessed_receive(
        &self,
        dial: impl FnOnce() -> io::Result<TcpStream>,
        name: ServerName<'static>,
        reference: FrameRef,
    ) -> Result<Option<PeerFlight<'a>>, ReceiveError<'a>> {
        self.start_witnessed_receive(dial, name, reference, None)
    }

    /// Use the caller's existing deadline before and after the provider post.
    pub fn try_start_witnessed_receive_until(
        &self,
        dial: impl FnOnce() -> io::Result<TcpStream>,
        name: ServerName<'static>,
        reference: FrameRef,
        end: Instant,
    ) -> Result<Option<PeerFlight<'a>>, ReceiveError<'a>> {
        self.start_witnessed_receive(dial, name, reference, Some(end))
    }

    fn start_witnessed_receive(
        &self,
        dial: impl FnOnce() -> io::Result<TcpStream>,
        name: ServerName<'static>,
        reference: FrameRef,
        end: Option<Instant>,
    ) -> Result<Option<PeerFlight<'a>>, ReceiveError<'a>> {
        self.check(Role::Sink)?;
        let req = selector(reference.key.ordinal)?;
        let Some(mut ep) = self.open(Role::Sink, reference)? else {
            return Ok(None);
        };
        ep.ctx = binding(ep.ctx, req);
        let socket = match dial() {
            Ok(s) => s,
            // No stream or receive; this is still an idle endpoint.
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let peer = &self.pair.source().1;
        let mut s = match end {
            Some(end) => self.identity.client_until(socket, name, peer, end)?,
            None => self.identity.client(socket, name, peer)?,
        };
        s.write(&req)?;
        if end.is_none() {
            s.allow_demand_control();
        }
        Ok(Some(ep.sink_on(s)?))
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
        for n in [0, 1, 17, 32767, ORDINALS - 2] {
            let b = selector(n).unwrap();
            assert_eq!(selected(b).unwrap(), n);
            assert_ne!(binding(ctx, b), ctx);
            for i in 0..8 {
                let mut bad = b;
                bad[i] ^= 1;
                assert!(selected(bad).is_err());
            }
            let next = selector(n + 1).unwrap();
            assert_ne!(binding(ctx, b), binding(ctx, next));
        }
        assert_eq!(
            selected(selector((64 << 20) / 2048 - 1).unwrap()).unwrap(),
            32767
        );
        assert_eq!(
            selected(selector(ORDINALS - 1).unwrap()).unwrap(),
            ORDINALS - 1
        );
        assert!(selector(ORDINALS).is_err());
        let mut bad = selector(0).unwrap();
        bad[8..].fill(0xff);
        assert!(selected(bad).is_err());
    }
}
