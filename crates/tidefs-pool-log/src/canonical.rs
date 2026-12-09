// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::Domain;
use std::{collections::VecDeque, io};
use tidefs_pool_runtime::{CommittedVolumeWrite, PoolRuntime, PublishedVolumeWrite};

// The current logical root is rebuilt by the committed log, even when the
// selected Pool root is already ahead of the particular replay entry.
pub(super) struct Canonical {
    owner: PoolRuntime,
    path: String,
    root: [u8; 32],
    bytes: u64,
    published: VecDeque<PublishedVolumeWrite>,
}

fn bad() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "canonical write history differs from the committed journal",
    )
}

impl Canonical {
    pub(super) fn open(
        mut owner: PoolRuntime,
        path: String,
        d: &Domain,
        create: bool,
    ) -> io::Result<Self> {
        if !d.canonical_volume() || !d.valid_mode() || owner.pool().pool_guid() != d.pool {
            return Err(bad());
        }
        let v = owner.open_volume(&path).map_err(io::Error::other)?;
        let bytes = v.geometry().capacity_bytes;
        if v.dataset_id().as_bytes() != &d.dataset
            || v.geometry().block_size_bytes != 4096
            || bytes != d.volume_bytes
        {
            return Err(bad());
        }
        if create {
            owner
                .verify_volume_commit(&path, d.dataset, d.root)
                .map_err(io::Error::other)?;
            owner
                .bind_replicated_volume(&path, d.dataset, d.root)
                .map_err(io::Error::other)?;
        }
        owner
            .verify_replicated_volume(&path, d.dataset, d.root)
            .map_err(io::Error::other)?;
        let published: VecDeque<_> = owner
            .replicated_volume_history()
            .map_err(io::Error::other)?
            .into();
        if create && !published.is_empty() {
            return Err(bad());
        }
        Ok(Self {
            owner,
            path,
            root: d.root,
            bytes,
            published,
        })
    }
    pub(super) fn root(&self) -> [u8; 32] {
        self.root
    }

    pub(super) fn apply(
        &mut self,
        index: u64,
        term: u64,
        entry: [u8; 32],
        before: [u8; 32],
        at: u64,
        data: &[u8],
    ) -> io::Result<[u8; 32]> {
        let write = CommittedVolumeWrite {
            index,
            term,
            entry,
            before,
        };
        if let Some(saved) = self.published.front() {
            if saved.write != write {
                return Err(bad());
            }
            self.root = saved.after;
            self.published.pop_front();
        } else {
            self.root = self
                .owner
                .apply_replicated_volume_write(&self.path, write, at / 4096, data)
                .map_err(io::Error::other)?;
        }
        Ok(self.root)
    }
    pub(super) fn after_apply(&self, index: u64) -> io::Result<()> {
        if self
            .published
            .front()
            .is_some_and(|s| s.write.index <= index)
        {
            Err(bad())
        } else {
            Ok(())
        }
    }
    pub(super) fn after_replay(&self) -> io::Result<()> {
        if self.published.is_empty() {
            Ok(())
        } else {
            Err(bad())
        }
    }
    pub(super) fn read(&self, at: u64, n: usize) -> io::Result<Vec<u8>> {
        self.check_read(at, n)?;
        self.owner
            .open_volume(&self.path)
            .and_then(|v| v.read_blocks(&self.owner, at / 4096, 1))
            .map_err(io::Error::other)
    }

    pub(super) fn prepare_read(&self, at: u64, n: usize) -> io::Result<crate::volume::PreparedRead> {
        self.check_read(at, n)?;
        let volume = self.owner.open_volume(&self.path).map_err(io::Error::other)?;
        match volume
            .prepare_committed_block_read(&self.owner, at / 4096)
            .map_err(io::Error::other)?
        {
            tidefs_pool_runtime::CommittedVolumeBlockRead::Detached(read) => {
                Ok(crate::volume::PreparedRead::Detached(read))
            }
            tidefs_pool_runtime::CommittedVolumeBlockRead::Complete(bytes) => {
                Ok(crate::volume::PreparedRead::Complete(bytes))
            }
            tidefs_pool_runtime::CommittedVolumeBlockRead::Locked(volume) => volume
                .read_blocks(&self.owner, at / 4096, 1)
                .map(crate::volume::PreparedRead::Complete)
                .map_err(io::Error::other),
        }
    }

    fn check_read(&self, at: u64, n: usize) -> io::Result<()> {
        self.after_replay()?;
        if n != 4096
            || !at.is_multiple_of(4096)
            || at.checked_add(4096).is_none_or(|end| end > self.bytes)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(())
    }
}
