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
pub struct DemandPeer<'a> {
    pub holder: &'a Holder,
    pub pair: &'a ReadPair,
    pub identity: &'a Identity,
    pub gids: [[u8; 16]; 2],
    pub cache: &'a tidefs_delegation_rpc::VolumeCache,
}
#[cfg(feature = "verbs")]
impl<'a> DemandPeer<'a> {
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
    /// Serve a single request; return its ordinal only after a matched SEND WC.
    pub fn serve(&self, socket: TcpStream) -> io::Result<u64> {
        self.serve_with(socket, |_| Err(io::ErrorKind::NotFound.into()))
    }
    /// Only a true cache miss invokes `load`, once, before either peer posts.
    /// The callback gets the source map's exact reference, not a writable frame.
    /// Success must have installed that payload under the source grant. Both
    /// encoding and submission independently recheck that the grant is open.
    pub fn serve_with(
        &self,
        socket: TcpStream,
        load: impl FnOnce(tidefs_canonical_frame::FrameRef) -> io::Result<()>,
    ) -> io::Result<u64> {
        let (ord, prepared) = self.prepare_send_with(socket, load)?;
        let mut sent = prepared.post()?;
        complete(&mut sent, &mut [], Progress::Sent)?;
        Ok(ord)
    }
    /// Prepare one encrypted SEND for a peer that has already posted its
    /// receive. No application memory or reusable routing information is exposed.
    pub fn prepare_send_with(
        &self,
        socket: TcpStream,
        load: impl FnOnce(tidefs_canonical_frame::FrameRef) -> io::Result<()>,
    ) -> io::Result<(u64, PreparedSend<'a>)> {
        self.check(Role::Source)?;
        let mut s = self.identity.server(socket, &self.pair.sink().1)?;
        let req = s.read()?;
        let ord = selected(req)?;
        let call = s.read()?;
        let mut ep = Endpoint::open_inline(
            self.holder,
            self.pair,
            Role::Source,
            self.gids,
            self.cache,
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
    /// Fill one allocated frame in the sink's verified cache. Never receives an
    /// application block or imports a map from the source. Ambiguity retains the pin.
    pub fn fetch(
        &self,
        socket: TcpStream,
        name: ServerName<'static>,
        ordinal: u64,
    ) -> io::Result<()> {
        let (mut rx, len) = self.start_fetch(socket, name, ordinal)?;
        let mut scratch = [0; tidefs_canonical_frame::MAX_PAYLOAD];
        let result = complete(&mut rx, &mut scratch[..len], Progress::Published);
        if matches!(&result,Err(e) if e.kind()==io::ErrorKind::TimedOut) {
            let mut drain = rx.discard_receive().map_err(fail)?;
            let end = Instant::now() + Duration::from_secs(3);
            while drain.poll().map_err(fail)?.is_none() {
                if Instant::now() >= end {
                    break;
                }
                std::thread::yield_now();
            }
        }
        result
    }
    /// Return the posted receive and expected payload length. The caller must
    /// poll this same flight. Dropping it pending does not retire the holder pin.
    pub fn start_fetch(
        &self,
        socket: TcpStream,
        name: ServerName<'static>,
        ordinal: u64,
    ) -> io::Result<(PeerFlight<'a>, usize)> {
        self.check(Role::Sink)?;
        let req = selector(ordinal)?;
        let mut ep = Endpoint::open_inline(
            self.holder,
            self.pair,
            Role::Sink,
            self.gids,
            self.cache,
            ordinal,
        )?
        .0;
        let len = ep.pin.0.as_ref().unwrap().expected().payload_len as usize;
        ep.ctx = binding(ep.ctx, req);
        let mut s = self.identity.client(socket, name, &self.pair.source().1)?;
        s.write(&req)?;
        Ok((ep.sink_on(s)?, len))
    }
}
#[cfg(feature = "verbs")]
fn complete(f: &mut PeerFlight<'_>, dst: &mut [u8], wanted: Progress) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match f.poll(dst).map_err(fail)? {
            p if p == wanted => return Ok(()),
            Progress::Pending if Instant::now() < deadline => std::thread::yield_now(),
            Progress::Pending => return Err(io::ErrorKind::TimedOut.into()),
            _ => return Err(invalid()),
        }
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
