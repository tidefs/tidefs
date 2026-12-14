// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Offline attachment of one voter journal to one canonical filesystem member.
use crate::{Domain, LogNode, LogStore};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};
use tidefs_local_member::{
    DatasetId, FilesystemBinding, LocalPool, MemberIdentity, MemberReader, RootStamp,
};

/// A fixed slot's ceiling at enrollment, not a quote of its free space
/// after abandoned writes. Only reclaimable members have no append ceiling.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FilesystemSeat {
    pub(crate) journal: [u8; 32],
    pub(crate) frames: Option<u64>,
}

impl FilesystemSeat {
    pub(crate) const LEN: usize = 40;

    pub(crate) fn encode(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        bytes[..32].copy_from_slice(&self.journal);
        bytes[32..].copy_from_slice(&self.frames.unwrap_or(u64::MAX).to_le_bytes());
        bytes
    }

    pub(crate) fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() != Self::LEN {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let frames = u64::from_le_bytes(bytes[32..].try_into().unwrap());
        let seat = Self {
            journal: bytes[..32].try_into().unwrap(),
            frames: (frames != u64::MAX).then_some(frames),
        };
        if !seat.valid() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(seat)
    }

    fn valid(self) -> bool {
        self.journal != [0; 32]
            && self
                .frames
                .is_none_or(|n| n <= u64::MAX / tidefs_canonical_frame::FRAME_BYTES as u64)
    }

    pub(crate) fn limit(m: &openraft::Membership<u64, LogNode>) -> Option<u64> {
        let mut limit = u64::MAX;
        let mut journals = [[0; 32]; 3];
        for i in 0..3 {
            let LogNode::Filesystem(seat) = m.get_node(&(i as u64 + 1))? else {
                return None;
            };
            if !seat.valid() || journals[..i].contains(&seat.journal) {
                return None;
            }
            journals[i] = seat.journal;
            limit = limit.min(seat.frames.unwrap_or(u64::MAX));
        }
        (m.nodes().count() == 3).then_some(limit)
    }
}

pub struct FilesystemEnrollment;
impl FilesystemEnrollment {
    /// Create a new journal only while the exact unbound seed is locked.
    /// This operation cannot become a voter or serve a holder.
    pub fn create(
        path: &Path,
        member: MemberIdentity,
        dir: &Path,
        dataset: DatasetId,
        seed: [u8; 32],
        slot: u64,
    ) -> io::Result<RootStamp> {
        let domain = Domain {
            pool: member.pool,
            dataset: dataset.0,
            root: seed,
            filesystem: true,
            volume_bytes: 0,
            peer_cache_slots: None,
            peer_disk_slots: None,
            disk_surrender: false,
        };
        let (stamp, _journal) =
            LocalPool::bind_filesystem(path, member, dataset, slot, seed, || {
                let mut identity = [0; 32];
                File::open("/dev/urandom")?.read_exact(&mut identity)?;
                let journal = LogStore::create_filesystem(dir, domain, slot, identity)?;
                Ok((journal, identity))
            })
            .map_err(io::Error::other)?;
        Ok(stamp)
    }

    /// Check the exact durable journal and member together, without attaching
    /// either storage or transport for writes.
    pub fn verify(
        path: &Path,
        member: MemberIdentity,
        dir: &Path,
        dataset: DatasetId,
        seed: [u8; 32],
        slot: u64,
    ) -> io::Result<RootStamp> {
        let domain = Domain {
            pool: member.pool,
            dataset: dataset.0,
            root: seed,
            filesystem: true,
            volume_bytes: 0,
            peer_cache_slots: None,
            peer_disk_slots: None,
            disk_surrender: false,
        };
        let (store, binding) = open_journal(member, dir, &domain, slot)?;
        let reader = MemberReader::open_filesystem_member(path, member).map_err(io::Error::other)?;
        let (stamp, selected) = reader
            .inspect_filesystem_binding(binding)
            .map_err(io::Error::other)?;
        let prefix = store.project_filesystem_prefix(&domain, selected.count())?;
        if prefix.filesystem_cursor() != selected {
            return Err(io::Error::other(
                tidefs_local_member::Error::FilesystemBindingMismatch,
            ));
        }
        Ok(stamp)
    }
}

pub(super) fn open_journal(
    member: MemberIdentity,
    dir: &Path,
    domain: &Domain,
    slot: u64,
) -> io::Result<(LogStore, FilesystemBinding)> {
    if member.pool != domain.pool || !domain.filesystem || !domain.valid_mode() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let (journal, identity) = LogStore::reopen_filesystem(dir, domain, slot)?;
    Ok((
        journal,
        FilesystemBinding {
            dataset: DatasetId(domain.dataset),
            slot,
            seed: domain.root,
            journal: identity,
        },
    ))
}
