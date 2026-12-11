// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Offline attachment of one voter journal to one canonical filesystem member.
use crate::{Domain, LogStore};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};
use tidefs_local_member::{
    DatasetId, FilesystemBinding, LocalPool, MemberIdentity, MemberReader, RootStamp,
};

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
