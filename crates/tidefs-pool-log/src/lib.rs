// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![forbid(unsafe_code)]
//! Three-voter full log: dataset delegations and canonical Pool commits.
use serde::{Deserialize, Serialize};
use openraft::{impls::leader_id_std::LeaderId, type_config::alias::{EntryOf, LogIdOf, VoteOf}};
use std::{fmt, io};
use tidefs_delegation_rpc::authority::{Decision, ReservationCommand};
mod canonical;
mod block_learner;
pub use block_learner::{public_key_pin, BlockLearner, LearnerFrontier, LogNode};
mod block_replacement;
pub use block_replacement::{Replacement, SavedBlockRoute};
mod block_roster;
pub use block_roster::{BlockMemberRebuild, BlockRoster};
mod filesystem_apply;
mod filesystem_enrollment;
pub use filesystem_enrollment::{FilesystemEnrollment, FilesystemSeat};
mod tls;
pub mod transport;
mod volume;
pub mod write_rpc;
pub use volume::{PendingWrite, WriteReply, WriteRequest};
const MAX_BATCH: usize = 16;
const MAX_PAYLOAD: usize = 20 * 1024;
mod disk;
mod machine;
use disk::LogStore;
use machine::Machine;
mod voter;
pub use voter::Voter;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Domain {
    pub pool: [u8; 16],
    pub dataset: [u8; 16],
    /// Genesis root, never the current volume root.
    pub root: [u8; 32],
    /// True only for an enrolled canonical filesystem voter.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub filesystem: bool,
    /// Nonzero only for a volume. A volume voter must match its seed geometry.
    pub volume_bytes: u64,
    /// Immutable count of per-dataset 128 KiB managed-reader allowances.
    /// Absent means no cluster budget; zero forbids retention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_cache_slots: Option<u8>,
}
/// A control record binds its projection independently of voter-local paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    domain: Domain,
    payload: Vec<u8>,
}
impl fmt::Display for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pool log record ({} bytes)", self.payload.len())
    }
}
impl Domain {
    pub(crate) fn canonical_volume(&self) -> bool {
        !self.filesystem && self.volume_bytes != 0
    }

    fn valid_mode(&self) -> bool {
        if self.peer_cache_slots.is_some_and(|n| {
            !self.canonical_volume() || usize::from(n) > tidefs_delegation_rpc::authority::MAX_HOLDERS
        }) {
            return false;
        }
        if self.filesystem {
            self.volume_bytes == 0 && self.root != [0; 32]
        } else {
            !self.canonical_volume()
                || (self.root != [0; 32]
                    && self.volume_bytes.is_multiple_of(tidefs_delegation_rpc::VOLUME_BLOCK_BYTES as u64))
        }
    }

    fn wire_root(&self) -> [u8; 32] {
        let mut h = blake3::Hasher::new_derive_key("TideFS authenticated voter volume domain");
        h.update(&self.root);
        h.update(&self.volume_bytes.to_le_bytes());
        if self.filesystem {
            h.update(b"filesystem");
        } else if let Some(slots) = self.peer_cache_slots {
            h.update(b"peer-cache-slots\0");
            h.update(&[slots]);
        }
        *h.finalize().as_bytes()
    }

    fn valid_entry(&self, e: &E) -> bool {
        if e.log_id.index == u64::MAX {
            return false;
        }
        match &e.payload {
            openraft::EntryPayload::Membership(m) => {
                use tidefs_membership_epoch::block_cutover::BlockVoting;
                let Some(voting) = block_replacement::voting_of(m) else { return false };
                if self.filesystem {
                    return e.log_id.index == 0
                        && e.log_id.leader_id.term == 0
                        && voting == BlockVoting::Original
                        && FilesystemSeat::limit(m).is_some();
                }
                let retired = match voting { BlockVoting::Successor(r) => Some(r.retiring().0), _ => None };
                if !(1..=3).all(|slot| m.get_node(&slot) == (Some(slot) != retired).then_some(&LogNode::Genesis)) {
                    return false;
                }
                let original_nodes = if retired.is_some() { 2 } else { 3 };
                if e.log_id.index == 0 {
                    e.log_id.leader_id.term == 0 && m.nodes().count() == 3 && voting == BlockVoting::Original
                } else {
                    self.canonical_volume() && e.log_id.leader_id.term != 0 && m.nodes().count() == original_nodes + 1
                        && matches!(m.get_node(&block_learner::LEARNER), Some(LogNode::Learner(_)))
                }
            }
            openraft::EntryPayload::Blank => e.log_id.index != 0 && e.log_id.leader_id.term != 0,
            openraft::EntryPayload::Normal(r) => {
                e.log_id.index != 0
                    && e.log_id.leader_id.term != 0
                    && r.domain == *self
                    && r.payload.len() <= MAX_PAYLOAD
                    && (self.valid_reservation_payload(&r.payload)
                        || volume::Entry::decode(self, &r.payload).is_some()
                        || (self.canonical_volume() && block_replacement::Replacement::decode(&r.payload).is_ok())
                        || (self.filesystem && filesystem_apply::RecordEdit::decode(self, &r.payload).is_some()))
            }
        }
    }
    fn valid_reservation_payload(&self, payload: &[u8]) -> bool {
        if self.canonical_volume() && self.peer_cache_slots.is_some() {
            ReservationCommand::valid_budgeted_payload(self.pool, self.dataset, payload)
        } else {
            ReservationCommand::valid_payload(self.pool, self.dataset, self.canonical_volume(), payload)
        }
    }

    fn record(&self, c: &ReservationCommand) -> Record {
        Record {
            domain: self.clone(),
            payload: c.log_payload(),
        }
    }
}
openraft::declare_raft_types!(pub Types: D=Record, R=Decision,
    Node=LogNode, LeaderId=LeaderId<u64, u64>);
type E = EntryOf<Types>;
type Id = LogIdOf<Types>;
type Vote = VoteOf<Types>;
fn failure(verb: openraft::ErrorVerb, msg: impl fmt::Display) -> io::Error {
    io::Error::other(format!("pool log {verb:?}: {msg}"))
}

#[cfg(test)]
fn test_volume_domain() -> Domain {
    Domain {
        pool: [3; 16],
        dataset: [4; 16],
        root: [5; 32],
        filesystem: false,
        volume_bytes: 64 << 20,
        peer_cache_slots: None,
    }
}
