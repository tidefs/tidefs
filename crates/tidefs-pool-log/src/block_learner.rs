// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use serde::{Deserialize, Serialize};
use std::{io, net::SocketAddr, num::NonZeroU64, sync::Arc};
use tokio_rustls::rustls::{
    self,
    client::{danger::ServerCertVerifier, WebPkiServerVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::{ParsedCertificate, WebPkiClientVerifier},
    RootCertStore,
};
use crate::BlockRoster;

pub(crate) const LEARNER: u64 = 4;
pub(crate) const MAX_LEAF: usize = 4096;
pub(crate) const MAX_DESCRIPTOR: usize = 2 + 53 + 253 + 32;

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
    /// Verify the proposed consensus leaf before it can consume the single
    /// admission slot. Both the CLI and the server use this check; only the
    /// server's decision precedes a Raft membership change.
    pub fn verified(
        addr: SocketAddr,
        name: String,
        leaf: &CertificateDer<'_>,
        roster: &BlockRoster,
        roots: Arc<RootCertStore>,
    ) -> io::Result<Self> {
        let candidate = Self::verified_service(addr, name, leaf, roster, roots.clone())?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        WebPkiClientVerifier::builder_with_provider(roots, provider)
            .build().map_err(io::Error::other)?
            .verify_client_cert(leaf, &[], UnixTime::now())
            .map_err(io::Error::other)?;
        Ok(candidate)
    }

    pub(crate) fn verified_service(
        addr: SocketAddr, name: String, leaf: &CertificateDer<'_>, roster: &BlockRoster,
        roots: Arc<RootCertStore>,
    ) -> io::Result<Self> {
        let candidate = Self::service_identity(addr, name, leaf, roster)?;
        let name = ServerName::try_from(candidate.name.as_str()).map_err(io::Error::other)?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let now = UnixTime::now();
        WebPkiServerVerifier::builder_with_provider(roots.clone(), provider.clone())
            .build().map_err(io::Error::other)?
            .verify_server_cert(leaf, &[], &name, &[], now)
            .map_err(io::Error::other)?;
        Ok(candidate)
    }

    /// Check route and role separation independently of the active TLS leaf.
    /// A promoted reissue must still match this exact descriptor in the log.
    pub(crate) fn service_identity(
        addr: SocketAddr, name: String, leaf: &CertificateDer<'_>, roster: &BlockRoster,
    ) -> io::Result<Self> {
        let invalid = |reason| io::Error::new(io::ErrorKind::InvalidInput, reason);
        if leaf.is_empty() || leaf.len() > MAX_LEAF || roster.operator().is_none() {
            return Err(invalid("missing operator or invalid learner leaf length"));
        }
        let candidate = Self::new(addr, name, *blake3::hash(leaf.as_ref()).as_bytes())?;
        let candidate_key = public_key_pin(leaf)?;
        let peers = roster.voters().iter().chain(roster.services());
        if peers.clone().any(|peer| peer.addr == addr) {
            return Err(invalid("learner address belongs to an existing identity"));
        }
        for assigned in peers.map(|p| &p.leaf)
            .chain(roster.holders().iter().map(|h| &h.holder.leaf))
            .chain(roster.operator())
        {
            if public_key_pin(assigned)? == candidate_key {
                return Err(invalid("learner key belongs to an existing identity"));
            }
        }
        Ok(candidate)
    }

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

/// Pin the key rather than only one leaf encoding, so reissue cannot reuse
/// a consensus, service, holder or operator key in a distinct role.
pub fn public_key_pin(leaf: &CertificateDer<'_>) -> io::Result<[u8; 32]> {
    let cert = ParsedCertificate::try_from(leaf).map_err(io::Error::other)?;
    Ok(*blake3::hash(cert.subject_public_key_info().as_ref()).as_bytes())
}

/// Genesis block and control nodes have no inline descriptor. Filesystem
/// nodes carry the journal identity and its lifetime append ceiling.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum LogNode {
    #[default]
    Genesis,
    Learner(BlockLearner),
    Filesystem(crate::FilesystemSeat),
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
