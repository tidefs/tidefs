// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#[derive(Clone, Copy, Default)]
pub(super) struct Credit {
    pub(super) jobs: usize,
    pub(super) grains: usize,
}

impl Credit {
    pub(super) fn fits(self, width: usize, cap: Self) -> bool {
        self.jobs < cap.jobs && width <= cap.grains.saturating_sub(self.grains)
    }

    pub(super) fn charge(&mut self, width: usize) {
        self.jobs += 1;
        self.grains += width;
    }

    pub(super) fn release(&mut self, width: usize) {
        self.jobs -= 1;
        self.grains -= width;
    }
}

/// Private compact profile: a wide+narrow leader and a wide peer. The
/// fixture cannot put two wide jobs on the leader at once. No idle credit
/// is lent and neither Pool owns particular workers.
#[cfg(feature = "compact-arena-qa")]
pub struct ProtectedWrite {
    leader: [u8; 16],
    peer: [u8; 16],
    pub(super) prepaid: bool,
}

#[cfg(feature = "compact-arena-qa")]
impl ProtectedWrite {
    pub fn new(leader: [u8; 16], peer: [u8; 16], host_grains: usize) -> std::io::Result<Self> {
        if leader == peer || leader == [0; 16] || peer == [0; 16] || host_grains != Self::HOST.grains {
            return Err(std::io::Error::other(
                "protected compact WRITE requires distinct nonzero Pools and five host payload grains",
            ));
        }
        Ok(Self { leader, peer, prepaid: false })
    }

    pub fn require_startup_grant(mut self) -> Self {
        self.prepaid = true;
        self
    }

    pub(super) const HOST: Credit = Credit {
        jobs: Self::LEADER.jobs + Self::PEER.jobs,
        grains: Self::LEADER.grains + Self::PEER.grains,
    };
    pub(super) const LEADER: Credit = Credit { jobs: 2, grains: 3 };
    const PEER: Credit = Credit { jobs: 1, grains: 2 };

    pub(super) fn cap(&self, pool: [u8; 16]) -> Option<Credit> {
        if pool == self.leader {
            Some(Self::LEADER)
        } else if pool == self.peer {
            Some(Self::PEER)
        } else {
            None
        }
    }
}

#[cfg(all(test, feature = "compact-arena-qa"))]
mod tests;
