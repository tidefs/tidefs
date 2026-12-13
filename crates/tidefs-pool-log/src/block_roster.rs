// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::{transport::Peer, write_rpc::Enrollment, Domain};
use std::{collections::BTreeSet, io};
use tokio_rustls::rustls::pki_types::CertificateDer;
use tidefs_delegation_rpc::Access;

/// Initial authority for one canonical block volume. Consensus and holder
/// service both project from this immutable roster. Addresses and names are
/// routes to the sealed leaves; changing a route does not change admission.
#[derive(Clone)]
pub struct BlockRoster {
    domain: Domain,
    voters: [Peer; 3],
    services: [Peer; 3],
    holders: Vec<Enrollment>,
    operator: Option<CertificateDer<'static>>,
    seal: [u8; 32],
}

impl BlockRoster {
    pub fn new(
        domain: Domain,
        voters: [Peer; 3],
        services: [Peer; 3],
        mut holders: Vec<Enrollment>,
        operator: Option<CertificateDer<'static>>,
    ) -> io::Result<Self> {
        if !domain.canonical_volume() || !domain.valid_mode() || holders.len() > 128 {
            return Err(invalid());
        }
        holders.sort_unstable_by_key(|row| row.holder.scope.holder);
        if holders.windows(2).any(|w| w[0].holder.scope.holder == w[1].holder.scope.holder) {
            return Err(invalid());
        }

        let mut h = blake3::Hasher::new_derive_key("TideFS fixed block admission roster");
        h.update(&domain.pool);
        h.update(&domain.dataset);
        h.update(&domain.wire_root());
        let mut seen = BTreeSet::new();
        for peers in [&voters, &services] {
            for peer in peers {
                h.update(&peer.incarnation.get().to_le_bytes());
                h.update(&distinct_leaf(peer.leaf.as_ref(), &mut seen)?);
            }
        }
        h.update(&(holders.len() as u16).to_le_bytes());
        for row in &holders {
            let scope = row.holder.scope;
            if (scope.pool, scope.dataset) != (domain.pool, domain.dataset) {
                return Err(invalid());
            }
            h.update(&scope.holder);
            h.update(&scope.incarnation.get().to_le_bytes());
            h.update(&[match row.maximum { Access::Read => 0, Access::Write => 1 }]);
            h.update(&distinct_leaf(row.holder.leaf.as_ref(), &mut seen)?);
        }
        // A roster without an operator has no management authority. Adding a
        // pin to its deployment cannot retrofit it into an existing journal.
        if let Some(leaf) = &operator {
            h.update(&distinct_leaf(leaf.as_ref(), &mut seen)?);
        }
        Ok(Self { domain, voters, services, holders, operator, seal: *h.finalize().as_bytes() })
    }

    pub fn seal(&self) -> [u8; 32] { self.seal }

    pub(crate) fn domain(&self) -> &Domain { &self.domain }

    pub(crate) fn voters(&self) -> &[Peer; 3] { &self.voters }

    pub(crate) fn services(&self) -> &[Peer; 3] { &self.services }

    pub(crate) fn holders(&self) -> &[Enrollment] { &self.holders }

    pub(crate) fn operator(&self) -> Option<&CertificateDer<'static>> { self.operator.as_ref() }

    pub(crate) fn contains_pin(&self, pin: [u8; 32]) -> bool {
        self.voters.iter().chain(&self.services).map(|p| &p.leaf)
            .chain(self.holders.iter().map(|h| &h.holder.leaf))
            .chain(self.operator.iter())
            .any(|leaf| blake3::hash(leaf.as_ref()).as_bytes() == &pin)
    }
}

/// Match the client identity retained in the block seal. For a different leaf,
/// callers must separately require a current, directly trusted TLS client leaf.
/// No holder, consensus or service identity uses this rule.
pub fn matches_block_operator_leaf(enrolled: &CertificateDer<'_>, presented: &CertificateDer<'_>) -> bool {
    use x509_parser::prelude::{FromDer, X509Certificate};

    if enrolled == presented {
        return true;
    }
    let (Ok(([], enrolled)), Ok(([], presented))) = (
        X509Certificate::from_der(enrolled.as_ref()),
        X509Certificate::from_der(presented.as_ref()),
    ) else { return false };
    enrolled.public_key().raw == presented.public_key().raw
        && enrolled.issuer().as_raw() == presented.issuer().as_raw()
        && enrolled.subject().as_raw() == presented.subject().as_raw()
        && presented.extended_key_usage().is_ok_and(|usage| usage.is_some_and(|usage| {
            usage.value.client_auth && !usage.value.server_auth && !usage.value.any
        }))
}

fn distinct_leaf(leaf: &[u8], seen: &mut BTreeSet<[u8; 32]>) -> io::Result<[u8; 32]> {
    if leaf.is_empty() || leaf.len() > 16 * 1024 {
        return Err(invalid());
    }
    let pin = *blake3::hash(leaf).as_bytes();
    if !seen.insert(pin) {
        return Err(invalid());
    }
    Ok(pin)
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid or duplicate block roster identity")
}
