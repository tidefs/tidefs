// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Voting sets for one planned replacement in the canonical block profile.
//!
//! This derives membership from a committed journal position. It does not
//! approve a replacement or maintain a second epoch counter. The carrier
//! must serialize the exact replacement intent with its maintenance hold.
use crate::{EpochId, MemberId};
use std::num::NonZeroU64;

pub const ORIGINAL: [MemberId; 3] = [MemberId(1), MemberId(2), MemberId(3)];
pub const CANDIDATE: MemberId = MemberId(4);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlockReplacement(MemberId);

impl BlockReplacement {
    pub fn new(retiring: MemberId) -> Option<Self> {
        ORIGINAL.contains(&retiring).then_some(Self(retiring))
    }

    pub fn retiring(self) -> MemberId { self.0 }

    pub fn successor(self) -> [MemberId; 3] {
        let mut next = ORIGINAL.map(|id| if id == self.0 { CANDIDATE } else { id });
        next.sort_unstable();
        next
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockVoting {
    Original,
    Joint(BlockReplacement),
    Successor(BlockReplacement),
}

impl BlockVoting {
    /// A compact WAL decoder may read these cells, but the apply projection
    /// must still validate their order and the exact committed intent.
    pub fn sets(self) -> ([MemberId; 3], Option<[MemberId; 3]>) {
        match self {
            Self::Original => (ORIGINAL, None),
            Self::Joint(r) => (ORIGINAL, Some(r.successor())),
            Self::Successor(r) => (r.successor(), None),
        }
    }

    /// A routing or transport success alone is not permission to serve.
    /// Retired and incoming replicas can vote in joint, but holder ingress
    /// stays on the common replicas until the successor commits.
    pub fn holds_service(self, member: MemberId) -> bool {
        let (one, other) = self.sets();
        one.contains(&member) && other.is_none_or(|set| set.contains(&member))
    }

    pub fn epoch(self, committed: NonZeroU64) -> Option<EpochId> {
        match self {
            Self::Original => Some(EpochId::new(1)),
            _ => committed.get().checked_add(1).map(EpochId::new),
        }
    }

    pub fn permits(self, proposed: Self, intent: BlockReplacement) -> bool {
        match self {
            Self::Original => proposed == Self::Joint(intent),
            Self::Joint(r) => r == intent && proposed == Self::Successor(intent),
            Self::Successor(_) => false,
        }
    }
}
