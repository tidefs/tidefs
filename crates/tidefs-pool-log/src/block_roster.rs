// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::{block_learner::{self, BlockLearner}, tls, transport::Peer, write_rpc::Enrollment, Domain};
use std::{collections::BTreeSet, io, net::SocketAddr, sync::Arc, time::Duration};
use tokio_rustls::rustls::{
    self, client::danger::ServerCertVerifier,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime}, RootCertStore,
};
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

/// Original slot and sealed identity for stopped-member replay. This has no
/// TLS configuration and cannot be used to open a live voter.
pub struct BlockMemberRebuild {
    pub(crate) domain: Domain,
    pub(crate) slot: u64,
    pub(crate) seal: [u8; 32],
}

impl BlockMemberRebuild {
    /// Restore the same slot using the original keys from a checked roster.
    pub fn original(
        roster: &BlockRoster,
        slot: u64,
        consensus_key: PrivateKeyDer<'static>,
        holder_service_key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        let local = slot.checked_sub(1).filter(|i| *i < 3).ok_or_else(invalid)? as usize;
        check_key(&roster.voters[local].leaf, consensus_key)?;
        check_key(&roster.services[local].leaf, holder_service_key)?;
        Ok(Self { domain: roster.domain.clone(), slot, seal: roster.seal })
    }

    /// Check the exact original candidate leaf. A valid expired leaf still
    /// identifies the stopped journal; its replacement cannot match the seal.
    pub fn learner(
        roster: &BlockRoster,
        address: SocketAddr,
        name: String,
        leaf: &CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        roots: RootCertStore,
    ) -> io::Result<Self> {
        let candidate = BlockLearner::distinct_identity(address, name, leaf, roster)?;
        let name = ServerName::try_from(candidate.name).map_err(io::Error::other)?;
        let last_valid = tls::not_after(leaf)?;
        let at = UnixTime::since_unix_epoch(Duration::from_secs(UnixTime::now().as_secs().min(last_valid)));
        tls::server_verifier(Arc::new(roots.clone()))?.verify_server_cert(leaf, &[], &name, &[], at)
            .map_err(io::Error::other)?;
        tls::client_verifier(roots)?.verify_client_cert(leaf, &[], at).map_err(io::Error::other)?;
        check_key(leaf, key)?;
        Ok(Self {
            domain: roster.domain.clone(), slot: block_learner::LEARNER,
            seal: block_learner::member_seal(roster.seal, candidate.pin),
        })
    }

    pub fn slot(&self) -> u64 { self.slot }

    pub fn pool(&self) -> [u8; 16] { self.domain.pool }
}

fn check_key(leaf: &CertificateDer<'static>, key: PrivateKeyDer<'static>) -> io::Result<()> {
    rustls::sign::CertifiedKey::from_der(vec![leaf.clone()], key, &rustls::crypto::ring::default_provider())
        .and_then(|cert| cert.keys_match()).map_err(io::Error::other)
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
