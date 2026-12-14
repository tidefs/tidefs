// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::{block_learner::{LEARNER, MAX_LEAF}, BlockLearner, BlockRoster, LearnerFrontier, LogNode};
use openraft::Membership;
use std::{collections::{BTreeMap, BTreeSet}, io, net::SocketAddr, sync::Arc};
use tidefs_membership_epoch::block_cutover::{BlockReplacement, BlockVoting};
use tidefs_membership_epoch::MemberId;
use tokio_rustls::rustls::{pki_types::{CertificateDer, ServerName}, RootCertStore};

pub(crate) const SERVICE_PROBE: &[u8] = b"tidefs-candidate-service/1";
pub(crate) const MAGIC: &[u8; 4] = b"TBRP";
pub(crate) const MAX_REPLACEMENT: usize = 4 + 1 + LearnerFrontier::LEN
    + 2 * (2 + crate::block_learner::MAX_DESCRIPTOR) + MAX_LEAF;
type Members = Membership<u64, LogNode>;

fn bad() -> io::Error { io::ErrorKind::InvalidData.into() }

/// A locally trusted copy of a published route, not a quorum receipt or a
/// signed statement. Import it only from the same custody as the deployment.
#[derive(Clone)]
pub struct SavedBlockRoute {
    seal: [u8; 32],
    pub(crate) plan: Replacement,
}

impl SavedBlockRoute {
    pub const MAX_BYTES: usize = 32 + MAX_REPLACEMENT;

    pub(crate) fn published(seal: [u8; 32], plan: Replacement) -> Self {
        Self { seal, plan }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = self.seal.to_vec();
        bytes.extend(self.plan.encode());
        bytes
    }

    pub fn from_bytes(bytes: &[u8], seal: [u8; 32]) -> io::Result<Self> {
        let plan = bytes.strip_prefix(&seal).filter(|_| bytes.len() <= Self::MAX_BYTES)
            .ok_or_else(bad)?;
        Ok(Self { seal, plan: Replacement::decode(plan)? })
    }

    pub(crate) fn matches_seal(&self, seal: [u8; 32]) -> bool { self.seal == seal }

    pub fn validate(&self, roster: &BlockRoster) -> io::Result<()> {
        let peer = self.plan.service();
        if self.seal != roster.seal() || roster.contains_pin(self.plan.route.pin)
            || roster.voters().iter().chain(roster.services()).any(|p| p.addr == peer.addr)
        {
            return Err(bad());
        }
        Ok(())
    }
}

/// The exact service endpoint is written once in the old quorum's intent.
/// Its public leaf is needed by existing clients to pin the new holder service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Replacement {
    pub(crate) seat: BlockReplacement,
    pub(crate) ready: LearnerFrontier,
    candidate: BlockLearner,
    route: BlockLearner,
    leaf: CertificateDer<'static>,
}

impl Replacement {
    /// Encode proposed operands, not an authenticated endpoint. A new intent
    /// must pass current certificate checks and live probes at the voter.
    pub fn request(
        retire: u64, ready: LearnerFrontier, addr: SocketAddr, name: String,
        leaf: CertificateDer<'static>, candidate: BlockLearner,
    ) -> io::Result<Self> {
        let seat = BlockReplacement::new(MemberId(retire)).ok_or_else(bad)?;
        let route = BlockLearner::new(addr, name, *blake3::hash(leaf.as_ref()).as_bytes())?;
        if !(1..=MAX_LEAF).contains(&leaf.len()) || candidate.addr == addr || candidate.pin == route.pin {
            return Err(bad());
        }
        Ok(Self { seat, ready, candidate, route, leaf })
    }

    pub(crate) fn verify_new_service(&self, roster: &BlockRoster, roots: Arc<RootCertStore>) -> io::Result<()> {
        let verified = BlockLearner::verified_service(self.route.addr, self.route.name.clone(), &self.leaf, roster, roots)?;
        if !self.matches_service(&verified) { return Err(bad()); }
        Ok(())
    }

    pub(crate) fn matches_service(&self, verified: &BlockLearner) -> bool { &self.route == verified }

    pub(crate) fn matches_candidate(&self, candidate: &BlockLearner) -> bool {
        &self.candidate == candidate && self.route.addr != candidate.addr && self.route.pin != candidate.pin
    }

    pub(crate) fn service(&self) -> crate::transport::Peer {
        crate::transport::Peer {
            addr: self.route.addr,
            name: ServerName::try_from(self.route.name.clone()).expect("validated service name"),
            incarnation: std::num::NonZeroU64::MIN,
            leaf: self.leaf.clone(),
        }
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut b = Vec::new();
        let mut route = Vec::new();
        self.route.encode(&mut route);
        b.extend(MAGIC);
        b.push(self.seat.retiring().0 as u8);
        b.extend(self.ready.encode());
        let at = b.len();
        b.extend([0; 2]);
        self.candidate.encode(&mut b);
        let len = (b.len() - at - 2) as u16;
        b[at..at + 2].copy_from_slice(&len.to_le_bytes());
        b.extend((route.len() as u16).to_le_bytes());
        b.extend(route);
        b.extend(self.leaf.as_ref());
        b
    }

    pub(crate) fn decode(b: &[u8]) -> io::Result<Self> {
        let b = b.strip_prefix(MAGIC).ok_or_else(bad)?;
        let (&retire, b) = b.split_first().ok_or_else(bad)?;
        let seat = BlockReplacement::new(MemberId(retire.into())).ok_or_else(bad)?;
        let (ready, b) = b.split_at_checked(LearnerFrontier::LEN).ok_or_else(bad)?;
        let ready = LearnerFrontier::decode(ready)?;
        let (candidate, b) = take_descriptor(b)?;
        let (route, leaf) = take_descriptor(b)?;
        if !(1..=MAX_LEAF).contains(&leaf.len()) || blake3::hash(leaf).as_bytes() != &route.pin {
            return Err(bad());
        }
        Ok(Self { seat, ready, candidate, route, leaf: CertificateDer::from(leaf.to_vec()) })
    }
}

fn take_descriptor(b: &[u8]) -> io::Result<(BlockLearner, &[u8])> {
    let (len, b) = b.split_at_checked(2).ok_or_else(bad)?;
    let (desc, tail) = b.split_at_checked(u16::from_le_bytes(len.try_into().unwrap()) as usize).ok_or_else(bad)?;
    Ok((BlockLearner::decode(desc)?, tail))
}

pub(crate) fn build_sets(voting: BlockVoting) -> Vec<BTreeSet<u64>> {
    let (a, b) = voting.sets();
    std::iter::once(a).chain(b).map(|s| s.map(|m| m.0).into()).collect()
}

pub(crate) fn member_record(voting: BlockVoting, candidate: BlockLearner) -> Members {
    let mut nodes = BTreeMap::from([
        (1, LogNode::Genesis), (2, LogNode::Genesis), (3, LogNode::Genesis),
        (LEARNER, LogNode::Learner(candidate)),
    ]);
    if let BlockVoting::Successor(seat) = voting { nodes.remove(&seat.retiring().0); }
    Membership::new(build_sets(voting), nodes).expect("fixed replacement roster includes every voter")
}

pub(crate) fn voting_of(m: &Members) -> Option<BlockVoting> {
    let original = BlockVoting::Original;
    if build_sets(original) == *m.get_joint_config() { return Some(original); }
    for id in tidefs_membership_epoch::block_cutover::ORIGINAL {
        let r = BlockReplacement::new(id)?;
        for p in [BlockVoting::Joint(r), BlockVoting::Successor(r)] {
            if build_sets(p) == *m.get_joint_config() { return Some(p); }
        }
    }
    None
}
