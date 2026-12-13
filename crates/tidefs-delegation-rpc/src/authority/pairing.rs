// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only planning; a reply never installs an offer or pins a queue. The
//! client constructs ReadPair only from a complete reply on the pinned stream.
use super::{EnrolledHolder, ReadPair, Reservations, MAX_LEAF};
use crate::{
    envelope::{header, HEADER},
    Access, BoundView, GrantOffer, Scope,
};
use rustls::{pki_types::CertificateDer, ProtocolVersion};
use std::{io, num::NonZeroU64 as Nz};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::{client, server};
pub const ALPN: &[u8] = b"tidefs-reader-pair/2";
const CALL: u16 = 0x030d;
const REPLY: u16 = 0x030e;
const ABSENT: u16 = 0x0311;
const BODY: usize = 105;
const REQUEST: usize = HEADER + BODY;
const FIXED: usize = REQUEST + 18; // echoed call, remote serial/index, local leaf size
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Source,
    Sink,
}
#[derive(Clone, Copy)]
pub struct Lookup {
    pub own: GrantOffer,
    pub other: Scope,
    pub side: Side,
}
#[derive(Clone, Copy)]
struct Target {
    slot: u64,
    inc: Nz,
    round: Nz,
}
fn bad() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}
fn nz(b: &[u8], i: usize) -> io::Result<Nz> {
    Nz::new(u64::from_le_bytes(b[i..i + 8].try_into().unwrap())).ok_or_else(bad)
}
async fn end(s: &mut (impl AsyncRead + Unpin)) -> io::Result<()> {
    if s.read(&mut [0]).await? == 0 {
        Ok(())
    } else {
        Err(bad())
    }
}
async fn send(s: &mut (impl AsyncWrite + Unpin), b: &[u8]) -> io::Result<()> {
    s.write_all(b).await?;
    s.shutdown().await
}
impl Target {
    fn reply(self, pool: [u8; 16], kind: u16, len: usize) -> [u8; HEADER] {
        header(
            pool,
            (self.slot as u128).to_le_bytes(),
            self.inc,
            self.round,
            kind,
            len,
        )
    }
}
impl Lookup {
    fn call(self, t: Target) -> io::Result<[u8; REQUEST]> {
        let o = self.own;
        let s = o.scope;
        // The committed block replacement can route to service slot 4.
        // The pinned service leaf and its fresh read barrier still authorize
        // the reply; the slot number only bounds the wire address.
        if !(1..=4).contains(&t.slot)
            || o.mode != Access::Read
            || s.pool != self.other.pool
            || s.dataset != self.other.dataset
            || s.holder == self.other.holder
        {
            return Err(denied());
        }
        let mut b = [0; REQUEST];
        b[..HEADER].copy_from_slice(&header(
            s.pool,
            s.holder,
            s.incarnation,
            t.round,
            CALL,
            BODY,
        ));
        let v = &mut b[HEADER..];
        v[..16].copy_from_slice(&s.dataset);
        for (i, n) in [
            (16, t.slot),
            (24, t.inc.get()),
            (32, o.serial.get()),
            (40, o.view.applied_index.get()),
            (96, self.other.incarnation.get()),
        ] {
            v[i..i + 8].copy_from_slice(&n.to_le_bytes());
        }
        v[48..80].copy_from_slice(&o.view.root_digest);
        v[80..96].copy_from_slice(&self.other.holder);
        v[104] = match self.side {
            Side::Source => 1,
            Side::Sink => 2,
        };
        Ok(b)
    }
    /// `pin` is the service leaf independently authenticated against the
    /// provisioned route, never learned from a reply. The caller sets its
    /// deadline, verifies the server name and limits calls.
    pub async fn fetch(
        self,
        s: &mut client::TlsStream<TcpStream>,
        pin: &CertificateDer<'_>,
        own_leaf: &CertificateDer<'_>,
        slot: u64,
        inc: Nz,
        round: Nz,
    ) -> io::Result<Option<ReadPair>> {
        let conn = s.get_ref().1;
        if own_leaf == pin
            || !(1..=MAX_LEAF).contains(&own_leaf.len())
            || conn.protocol_version() != Some(ProtocolVersion::TLSv1_3)
            || conn.alpn_protocol() != Some(ALPN)
            || conn.peer_certificates().and_then(|c| c.first()) != Some(pin)
        {
            return Err(denied());
        }
        let t = Target { slot, inc, round };
        let call = self.call(t)?;
        send(s, &call).await?;
        let mut h = [0; HEADER];
        s.read_exact(&mut h).await?;
        let len = u32::from_le_bytes(h[16..20].try_into().unwrap()) as usize;
        // A miss echoes this entire canonical call and the authenticated
        // requester leaf; it discloses no details about the other reservation.
        if h == t.reply(self.own.scope.pool, ABSENT, REQUEST + own_leaf.len()) {
            let mut absent = vec![0; REQUEST + own_leaf.len()];
            s.read_exact(&mut absent).await?;
            end(s).await?;
            if absent[..REQUEST] != call || &absent[REQUEST..] != own_leaf.as_ref() {
                return Err(bad());
            }
            return Ok(None);
        }
        if !(FIXED + 2..=FIXED + MAX_LEAF * 2).contains(&len)
            || h != t.reply(self.own.scope.pool, REPLY, len)
        {
            return Err(bad());
        }
        let mut b = vec![0; len];
        s.read_exact(&mut b).await?;
        end(s).await?;
        if b[..REQUEST] != call {
            return Err(bad());
        }
        let n = u16::from_le_bytes(b[FIXED - 2..FIXED].try_into().unwrap()) as usize;
        if !(1..=MAX_LEAF).contains(&n)
            || FIXED + n >= len
            || len - FIXED - n > MAX_LEAF
            || &b[FIXED..FIXED + n] != own_leaf.as_ref()
        {
            return Err(bad());
        }
        let leaf = &b[FIXED + n..];
        if leaf == own_leaf.as_ref() || leaf == pin.as_ref() || own_leaf == pin {
            return Err(denied());
        }
        let peer = GrantOffer {
            scope: self.other,
            mode: Access::Read,
            serial: nz(&b, REQUEST)?,
            view: BoundView {
                applied_index: nz(&b, REQUEST + 8)?,
                root_digest: self.own.view.root_digest,
            },
        };
        let mut members = [
            (self.own, CertificateDer::from(own_leaf.to_vec())),
            (peer, CertificateDer::from(leaf.to_vec())),
        ];
        if self.side == Side::Sink {
            members.swap(0, 1)
        }
        Ok(Some(ReadPair { members }))
    }
}
/// Carries the observed TLS principal and one canonical, fully received request.
pub struct Incoming<'a> {
    stream: &'a mut server::TlsStream<TcpStream>,
    lookup: Lookup,
    leaf: CertificateDer<'static>,
    target: Target,
}
impl<'a> Incoming<'a> {
    pub async fn receive(
        s: &'a mut server::TlsStream<TcpStream>,
        local: &EnrolledHolder,
        slot: u64,
        inc: Nz,
    ) -> io::Result<Self> {
        let conn = s.get_ref().1;
        if !(1..=MAX_LEAF).contains(&local.leaf.len())
            || conn.protocol_version() != Some(ProtocolVersion::TLSv1_3)
            || conn.alpn_protocol() != Some(ALPN)
            || conn.peer_certificates().and_then(|c| c.first()) != Some(&local.leaf)
        {
            return Err(denied());
        }
        let mut call = [0; REQUEST];
        s.read_exact(&mut call).await?;
        end(s).await?;
        let v = &call[HEADER..];
        let target = Target {
            slot,
            inc,
            round: nz(&call, 60)?,
        };
        let scope = local.scope;
        let lookup = Lookup {
            own: GrantOffer {
                scope,
                mode: Access::Read,
                serial: nz(v, 32)?,
                view: BoundView {
                    applied_index: nz(v, 40)?,
                    root_digest: v[48..80].try_into().unwrap(),
                },
            },
            other: Scope {
                holder: v[80..96].try_into().unwrap(),
                incarnation: nz(v, 96)?,
                ..scope
            },
            side: match v[104] {
                1 => Side::Source,
                2 => Side::Sink,
                _ => return Err(bad()),
            },
        };
        if call != lookup.call(target)? {
            return Err(bad());
        }
        Ok(Self {
            stream: s,
            target,
            lookup,
            leaf: local.leaf.clone(),
        })
    }
    /// Consume this request against one applied snapshot after a successful
    /// read barrier. The reply cannot be supplied by a different lookup.
    pub fn resolve(self, table: &Reservations) -> Resolved<'a> {
        let pair = self.pair_in(table);
        Resolved {
            request: self,
            pair,
        }
    }
    fn pair_in(&self, table: &Reservations) -> Option<ReadPair> {
        let q = self.lookup;
        if table.read_leaf(q.own) != Some(&self.leaf) {
            return None;
        }
        let other = table.blockers().find(|o| o.scope == q.other)?;
        match q.side {
            Side::Source => table.read_pair(q.own, other),
            Side::Sink => table.read_pair(other, q.own),
        }
    }
}
/// A checked pair or absence bound to the exact incoming stream and request.
pub struct Resolved<'a> {
    request: Incoming<'a>,
    pair: Option<ReadPair>,
}
impl Resolved<'_> {
    pub async fn reply(self) -> io::Result<()> {
        let Self { request, pair } = self;
        let q = request.lookup;
        let Some(pair) = pair else {
            let len = REQUEST + request.leaf.len();
            let mut b = Vec::with_capacity(HEADER + len);
            b.extend(request.target.reply(q.own.scope.pool, ABSENT, len));
            b.extend(q.call(request.target)?);
            b.extend(request.leaf.as_ref());
            return send(request.stream, &b).await;
        };
        let (own, other) = match q.side {
            Side::Source => (pair.source(), pair.sink()),
            Side::Sink => (pair.sink(), pair.source()),
        };
        if own.0 != q.own || own.1 != request.leaf || other.0.scope != q.other {
            return Err(denied());
        }
        let len = FIXED + own.1.len() + other.1.len();
        let mut b = Vec::with_capacity(HEADER + len);
        b.extend(request.target.reply(q.own.scope.pool, REPLY, len));
        b.extend(q.call(request.target)?);
        b.extend(other.0.serial.get().to_le_bytes());
        b.extend(other.0.view.applied_index.get().to_le_bytes());
        b.extend((own.1.len() as u16).to_le_bytes());
        b.extend(own.1.as_ref());
        b.extend(other.1.as_ref());
        send(request.stream, &b).await
    }
}
