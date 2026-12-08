// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![forbid(unsafe_code)]
//! Three-voter full log: dataset delegations and bounded inline volume writes.
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use tidefs_delegation_rpc::authority::{Decision, ReservationCommand};
mod canonical;
mod filesystem_apply;
mod filesystem_enrollment;
pub use filesystem_enrollment::FilesystemEnrollment;
mod tls;
pub mod transport;
mod volume;
pub mod write_rpc;
pub use volume::{PendingWrite, WriteReply, WriteRequest, VOLUME_BYTES};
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
    /// Immutable count of 128 KiB managed-reader RAM allowances. Absent on
    /// existing journals; zero explicitly provisions a retention-free domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_cache_slots: Option<u8>,
}
/// A control record binds its projection independently of voter-local paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    domain: Domain,
    payload: Vec<u8>,
}
impl Domain {
    pub(crate) fn canonical_volume(&self) -> bool {
        self.volume_bytes != 0 && !self.inline_volume()
    }

    fn valid_mode(&self) -> bool {
        if self.filesystem {
            return self.peer_cache_slots.is_none() && self.volume_bytes == 0 && self.root != [0; 32];
        }
        self.volume_bytes
            .is_multiple_of(tidefs_delegation_rpc::INLINE_BLOCK_BYTES as u64)
            && self.peer_cache_slots.is_none_or(|slots| {
                self.canonical_volume()
                    && usize::from(slots) <= tidefs_delegation_rpc::authority::MAX_HOLDERS
            })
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
                e.log_id.index == 0
                    && e.log_id.leader_id.term == 0
                    && m.get_joint_config() == &[std::collections::BTreeSet::from([1, 2, 3])]
                    && m.nodes().count() == 3
                    && m.nodes().all(|(_, n)| n == &openraft::BasicNode::default())
            }
            openraft::EntryPayload::Blank => e.log_id.index != 0 && e.log_id.leader_id.term != 0,
            openraft::EntryPayload::Normal(r) => {
                e.log_id.index != 0
                    && e.log_id.leader_id.term != 0
                    && r.domain == *self
                    && r.payload.len() <= MAX_PAYLOAD
                    && (ReservationCommand::valid_payload(self.pool, self.dataset, &r.payload)
                        || (self.has_volume() && volume::Entry::decode(self, &r.payload).is_some())
                        || (self.filesystem && filesystem_apply::RecordEdit::decode(self, &r.payload).is_some()))
            }
        }
    }
    fn record(&self, c: &ReservationCommand) -> Record {
        Record {
            domain: self.clone(),
            payload: c.log_payload(),
        }
    }
}
openraft::declare_raft_types!(pub Types: D=Record, R=Decision);
type E = openraft::Entry<Types>;
type Id = openraft::LogId<u64>;
type ErrStore = openraft::StorageError<u64>;
fn failure(verb: openraft::ErrorVerb, msg: impl std::fmt::Display) -> ErrStore {
    ErrStore::from_io_error(
        openraft::ErrorSubject::Store,
        verb,
        std::io::Error::other(msg.to_string()),
    )
}
