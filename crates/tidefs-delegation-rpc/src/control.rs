// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Push a committed offer or recall to the exact enrolled holder. No callback
//! reply can retire a reservation. The holder returns separately after drain.
use crate::{
    tls_client, Access, BoundView, GrantOffer, Holder, Recall, ReturnPermit, Scope, Until,
};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, ServerName},
    ClientConfig, ClientConnection, RootCertStore, ServerConnection, StreamOwned,
};
use std::{
    io::{self, Read, Write},
    net::TcpStream,
    num::NonZeroU64 as Nz,
    sync::Arc,
    time::Instant,
};
pub const CONTROL_ALPN: &[u8] = b"tidefs-grant/1";
const HEADER: usize = 84;
const TARGET: usize = 48;
const OFFER: usize = TARGET + 1 + 8 + 32;
const MAX: usize = HEADER + OFFER;
const OFFER_KIND: u16 = 0x0101;
const RECALL_KIND: u16 = 0x0102;
fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid delegation callback")
}
fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}
/// A control key belongs to one non-Byzantine pool authority incarnation.
/// The trusted roster is in voter order. Do not enroll holder/return keys here.
#[derive(Clone)]
pub struct AuthorityPin {
    pub incarnation: Nz,
    pub leaf: CertificateDer<'static>,
}
#[derive(Clone, Copy)]
struct Sender {
    node: Nz,
    incarnation: Nz,
}
#[derive(Clone)]
pub(crate) enum Message {
    Offer {
        grant: GrantOffer,
        term: Nz,
        config: Nz,
    },
    Recall(Recall),
}
/// Immutable callback and target leaf from one applied reservation snapshot.
#[derive(Clone)]
pub struct Delivery {
    pub(crate) message: Message,
    pub(crate) holder_leaf: CertificateDer<'static>,
}
impl Message {
    fn encode(&self, from: Sender) -> ([u8; MAX], usize) {
        let (kind, len, scope, serial, round, term, config) = match self {
            Self::Offer {
                grant,
                term,
                config,
            } => (
                OFFER_KIND,
                OFFER,
                grant.scope,
                grant.serial,
                grant.view.applied_index,
                *term,
                *config,
            ),
            Self::Recall(r) => (
                RECALL_KIND,
                TARGET,
                r.scope,
                r.grant,
                r.correlation,
                r.term,
                r.config,
            ),
        };
        let mut b = [0; MAX];
        b[..4].copy_from_slice(b"TDRP");
        b[4..6].copy_from_slice(&1u16.to_le_bytes());
        b[8..10].copy_from_slice(&kind.to_le_bytes());
        b[12..16].copy_from_slice(&(HEADER as u32).to_le_bytes());
        b[16..20].copy_from_slice(&(len as u32).to_le_bytes());
        b[20..36].copy_from_slice(&scope.pool);
        b[36..44].copy_from_slice(&from.node.get().to_le_bytes());
        for (o, n) in [
            (52, from.incarnation),
            (60, round),
            (68, term),
            (76, config),
            (100, scope.incarnation),
            (124, serial),
        ] {
            b[o..o + 8].copy_from_slice(&n.get().to_le_bytes())
        }
        b[84..100].copy_from_slice(&scope.holder);
        b[108..124].copy_from_slice(&scope.dataset);
        if let Self::Offer { grant, .. } = self {
            b[132] = match grant.mode {
                Access::Read => 1,
                Access::Write => 2,
            };
            b[133..141].copy_from_slice(&grant.view.applied_index.get().to_le_bytes());
            b[141..173].copy_from_slice(&grant.view.root_digest)
        }
        (b, HEADER + len)
    }
    fn read(mut s: impl Read, scope: Scope, from: Sender, config: Nz) -> io::Result<Self> {
        let mut b = [0; MAX];
        s.read_exact(&mut b[..HEADER])?;
        let kind = u16::from_le_bytes(b[8..10].try_into().unwrap());
        let len = match kind {
            OFFER_KIND => OFFER,
            RECALL_KIND => TARGET,
            _ => return Err(bad()),
        };
        if b[16..20] != (len as u32).to_le_bytes() {
            return Err(bad());
        }
        let end = HEADER + len;
        s.read_exact(&mut b[HEADER..end])?;
        if s.read(&mut [0])? != 0 {
            return Err(bad());
        }
        let nz =
            |i: usize| Nz::new(u64::from_le_bytes(b[i..i + 8].try_into().unwrap())).ok_or_else(bad);
        let serial = nz(124)?;
        let term = nz(68)?;
        let m = if kind == RECALL_KIND {
            Self::Recall(Recall {
                scope,
                correlation: nz(60)?,
                grant: serial,
                term,
                config,
            })
        } else {
            let mode = match b[132] {
                1 => Access::Read,
                2 => Access::Write,
                _ => return Err(bad()),
            };
            Self::Offer {
                grant: GrantOffer {
                    scope,
                    serial,
                    mode,
                    view: BoundView {
                        applied_index: nz(133)?,
                        root_digest: b[141..173].try_into().unwrap(),
                    },
                },
                term,
                config,
            }
        };
        // Rebuild using independently known scope, sender and config. Includes
        // reserved bytes, all lengths and equality of offer round to view index.
        if m.encode(from).0 != b {
            return Err(bad());
        }
        Ok(m)
    }
}
/// The private identity at the authority end of the callback (TLS client).
#[derive(Clone)]
pub struct Dispatcher {
    from: Sender,
    tls: Arc<ClientConfig>,
}
impl Dispatcher {
    pub fn new(
        node: Nz,
        incarnation: Nz,
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        if node.get() > 3 {
            return Err(denied());
        }
        Ok(Self {
            from: Sender { node, incarnation },
            tls: tls_client(roots, chain, key, CONTROL_ALPN)?,
        })
    }
    /// A successful write means neither holder acceptance nor release.
    pub fn send(
        &self,
        d: &Delivery,
        socket: TcpStream,
        name: ServerName<'static>,
        deadline: Instant,
    ) -> io::Result<()> {
        let mut tls = ClientConnection::new(self.tls.clone(), name).map_err(io::Error::other)?;
        let mut socket = Until { socket, deadline };
        while tls.is_handshaking() {
            tls.complete_io(&mut socket)?;
        }
        if tls.alpn_protocol() != Some(CONTROL_ALPN)
            || tls.peer_certificates().and_then(|c| c.first()) != Some(&d.holder_leaf)
        {
            return Err(denied());
        }
        let mut s = StreamOwned::new(tls, socket);
        let (b, n) = d.message.encode(self.from);
        s.write_all(&b[..n])?;
        s.conn.send_close_notify();
        s.flush()
    }
}
pub enum Received {
    Offered,
    Draining,
    Ready(ReturnPermit),
}
/// Bound to the live gate, its same-incarnation TLS identity, and a fixed
/// local roster. Socket waits are outside the gate. Caller bounds workers.
pub struct Inbox<'a> {
    tls: Arc<rustls::ServerConfig>,
    holder: &'a Holder,
    pins: [AuthorityPin; 3],
    config: Nz,
}
impl<'a> Inbox<'a> {
    pub fn new(
        holder: &'a Holder,
        pins: [AuthorityPin; 3],
        config: Nz,
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        if chain.first() != Some(&holder.leaf)
            || pins.iter().enumerate().any(|(i, p)| {
                p.leaf.is_empty()
                    || p.leaf == holder.leaf
                    || pins[..i].iter().any(|q| q.leaf == p.leaf)
            })
        {
            return Err(denied());
        }
        Ok(Self {
            tls: crate::tls_server(roots, chain, key, CONTROL_ALPN)?,
            holder,
            pins,
            config,
        })
    }
    pub fn receive(&self, socket: TcpStream, deadline: Instant) -> io::Result<Received> {
        let mut socket = Until { socket, deadline };
        let mut tls = ServerConnection::new(self.tls.clone()).map_err(io::Error::other)?;
        while tls.is_handshaking() {
            tls.complete_io(&mut socket)?;
        }
        if tls.alpn_protocol() != Some(CONTROL_ALPN) {
            return Err(denied());
        }
        let leaf = tls
            .peer_certificates()
            .and_then(|c| c.first())
            .ok_or_else(denied)?;
        let i = self
            .pins
            .iter()
            .position(|p| &p.leaf == leaf)
            .ok_or_else(denied)?;
        let m = Message::read(
            StreamOwned::new(tls, socket),
            self.holder.scope(),
            Sender {
                node: Nz::new(i as u64 + 1).unwrap(),
                incarnation: self.pins[i].incarnation,
            },
            self.config,
        )?;
        match m {
            Message::Offer { grant, .. } => self.holder.offer(grant).map(|_| Received::Offered),
            Message::Recall(r) => self
                .holder
                .recall(&r)
                .map(|p| p.map_or(Received::Draining, Received::Ready)),
        }
        .map_err(|e| io::Error::other(format!("holder refused callback: {e:?}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn nz(n: u64) -> Nz {
        Nz::new(n).unwrap()
    }
    #[test]
    fn decode_independent_offer_and_reject_wrong_target_or_incomplete_record() {
        let scope = Scope {
            pool: [7; 16],
            dataset: [8; 16],
            holder: [9; 16],
            incarnation: nz(6),
        };
        let sender = Sender {
            node: nz(2),
            incarnation: nz(11),
        };
        let mut b =
            b"TDRP\x01\x00\x00\x00\x01\x01\x00\x00\x54\x00\x00\x00\x59\x00\x00\x00".to_vec();
        b.extend([7; 16]);
        b.extend(2u128.to_le_bytes());
        for x in [11u64, 18, 3, 1] {
            b.extend(x.to_le_bytes())
        }
        b.extend([9; 16]);
        b.extend(6u64.to_le_bytes());
        b.extend([8; 16]);
        b.extend(4u64.to_le_bytes());
        b.push(2);
        b.extend(18u64.to_le_bytes());
        b.extend([10; 32]);
        let decode = |b: &[u8]| Message::read(b, scope, sender, Nz::MIN);
        let Message::Offer {
            grant,
            term,
            config,
        } = decode(&b).unwrap()
        else {
            panic!("wrong family")
        };
        assert_eq!(
            (
                grant.scope,
                grant.serial,
                grant.mode,
                grant.view,
                term,
                config
            ),
            (
                scope,
                nz(4),
                Access::Write,
                BoundView {
                    applied_index: nz(18),
                    root_digest: [10; 32]
                },
                nz(3),
                Nz::MIN
            )
        );
        for offset in [
            0, 4, 6, 8, 10, 12, 16, 20, 36, 44, 52, 60, 76, 84, 100, 108, 132, 133,
        ] {
            let mut f = b.clone();
            f[offset] ^= 1;
            assert!(decode(&f).is_err(), "offset {offset}");
        }
        for n in 0..b.len() {
            assert!(decode(&b[..n]).is_err());
        }
        b.push(0);
        assert!(decode(&b).is_err());
    }
}
