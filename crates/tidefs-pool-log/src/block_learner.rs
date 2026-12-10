// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use serde::{Deserialize, Serialize};
use std::{io, net::SocketAddr, num::NonZeroU64};
use tokio_rustls::rustls::pki_types::ServerName;

pub(crate) const LEARNER: u64 = 4;

pub(crate) fn member_seal(genesis: [u8; 32], pin: [u8; 32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("TideFS local block learner journal");
    h.update(&genesis);
    h.update(&pin);
    *h.finalize().as_bytes()
}

/// A separate consensus identity. The leaf itself is supplied by TLS; the
/// only trusted route and leaf digest on the voting side are in Raft's log.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BlockLearner {
    pub(crate) addr: SocketAddr,
    pub(crate) name: String,
    pub(crate) pin: [u8; 32],
}

impl BlockLearner {
    pub fn new(addr: SocketAddr, name: String, pin: [u8; 32]) -> io::Result<Self> {
        // A text address must round trip unchanged through the bounded wire
        // form. In particular there is no interface-local IPv6 scope ID.
        if pin == [0; 32] || addr.ip().is_unspecified() || addr.ip().is_multicast()
            || addr.port() == 0 || name.len() > 253 || !name.is_ascii()
            || matches!(addr, SocketAddr::V6(v6) if v6.scope_id() != 0 || v6.flowinfo() != 0)
            || ServerName::try_from(name.as_str()).is_err()
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid block learner identity or route"));
        }
        Ok(Self { addr, name, pin })
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        let address = self.addr.to_string();
        out.push(address.len() as u8);
        out.extend(address.as_bytes());
        out.push(self.name.len() as u8);
        out.extend(self.name.as_bytes());
        out.extend(self.pin);
    }

    pub(crate) fn decode(bytes: &[u8]) -> io::Result<Self> {
        let bad = || io::Error::from(io::ErrorKind::InvalidData);
        let (&len, rest) = bytes.split_first().ok_or_else(bad)?;
        let (addr, rest) = rest.split_at_checked(len as usize).ok_or_else(bad)?;
        let addr = std::str::from_utf8(addr).map_err(|_| bad())?;
        let parsed: SocketAddr = addr.parse().map_err(|_| bad())?;
        if parsed.to_string() != addr {
            return Err(bad());
        }
        let (&len, rest) = rest.split_first().ok_or_else(bad)?;
        let (name, pin) = rest.split_at_checked(len as usize).ok_or_else(bad)?;
        let name = std::str::from_utf8(name).map_err(|_| bad())?;
        Self::new(parsed, name.to_owned(), pin.try_into().map_err(|_| bad())?)
    }
}

/// Only additional block members have a nonempty node descriptor. For the
/// original trio all routes and pins continue to come from the genesis seal.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum LogNode {
    #[default]
    Genesis,
    Learner(BlockLearner),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LearnerFrontier {
    pub admission: NonZeroU64,
    pub hold: NonZeroU64,
    pub term: NonZeroU64,
    pub index: NonZeroU64,
    pub root: [u8; 32],
}

impl LearnerFrontier {
    pub(crate) const LEN: usize = 64;

    pub(crate) fn encode(self) -> [u8; Self::LEN] {
        let mut b = [0; Self::LEN];
        for (out, n) in b[..32].chunks_exact_mut(8).zip([self.admission, self.hold, self.term, self.index]) {
            out.copy_from_slice(&n.get().to_le_bytes());
        }
        b[32..].copy_from_slice(&self.root);
        b
    }

    pub(crate) fn decode(b: &[u8]) -> io::Result<Self> {
        let bad = || io::Error::from(io::ErrorKind::InvalidData);
        if b.len() != Self::LEN {
            return Err(bad());
        }
        let nz = |at: usize| NonZeroU64::new(u64::from_le_bytes(b[at..at + 8].try_into().unwrap())).ok_or_else(bad);
        let s = Self { admission: nz(0)?, hold: nz(8)?, term: nz(16)?, index: nz(24)?, root: b[32..].try_into().unwrap() };
        if s.admission > s.index || s.hold > s.index || s.root == [0; 32] {
            return Err(bad());
        }
        Ok(s)
    }
}
