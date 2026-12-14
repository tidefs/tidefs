// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::{Domain, LogStore};
use std::{collections::VecDeque, fs, io, path::Path};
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

pub(super) enum OpenMode {
    Create,
    Reopen,
    Rebuild([u8; 32]),
}

fn bad() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "canonical write history differs from the committed journal",
    )
}

impl Canonical {
    pub(super) fn open(
        mut open_member: impl FnMut(bool) -> io::Result<PoolRuntime>,
        path: String,
        d: &Domain,
        dir: &Path,
        node: u64,
        roster: [u8; 32],
        mode: OpenMode,
    ) -> io::Result<(Self, LogStore)> {
        let create = matches!(mode, OpenMode::Create);
        let probe = open_member(true)?;
        if !probe.pool().is_read_only() || !d.canonical_volume() || !d.valid_mode()
            || probe.pool().pool_guid() != d.pool
        {
            return Err(bad());
        }
        let v = probe.open_volume(&path).map_err(io::Error::other)?;
        let bytes = v.geometry().capacity_bytes;
        if v.dataset_id().as_bytes() != &d.dataset
            || v.geometry().block_size_bytes != 4096
            || bytes != d.volume_bytes
        {
            return Err(bad());
        }
        drop(v);
        let binding = probe.replicated_volume_journal(&path, d.dataset, d.root)
            .map_err(io::Error::other)?;
        if binding.is_none() {
            if matches!(mode, OpenMode::Reopen) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput,
                    "canonical volume not enrolled; use --create for a new voter or --rebuild-member for an existing journal"));
            }
            probe.verify_volume_commit(&path, d.dataset, d.root).map_err(io::Error::other)?;
        }
        let (store, identity) = match fs::symlink_metadata(dir) {
            Ok(metadata) if metadata.is_dir() => LogStore::reopen_volume(dir, d, node, roster)?,
            Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidInput, "voter journal must be a directory, not a symlink")),
            Err(e) if e.kind() == io::ErrorKind::NotFound && create && binding.is_none() => {
                LogStore::create_volume(dir, d.clone(), node, roster)?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && binding.is_some() => {
                return Err(io::Error::new(io::ErrorKind::NotFound,
                    "bound volume requires its original voter journal; restore the exact pair"));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && matches!(mode, OpenMode::Rebuild(_)) => {
                return Err(io::Error::new(io::ErrorKind::NotFound,
                    "member rebuild requires the surviving original voter journal"));
            }
            Err(e) => return Err(e),
        };
        if binding.is_some_and(|id| id != identity) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "canonical volume belongs to a different voter journal"));
        }
        if create && !store.pristine()? {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists,
                "voter journal already contains Raft state; reopen without --create"));
        }
        if let OpenMode::Rebuild(expected) = mode {
            if expected != identity {
                return Err(io::Error::new(io::ErrorKind::InvalidInput,
                    "member rebuild journal does not match the recorded journal ID"));
            }
            if store.committed_id()?.is_none() {
                return Err(io::Error::new(io::ErrorKind::InvalidData,
                    "member rebuild requires a committed voter journal prefix"));
            }
        }
        // Keep the journal locked across writable open. The caller holds
        // Pool custody across both opens.
        drop(probe);
        let mut owner = open_member(false)?;
        if owner.pool().is_read_only() || owner.pool().pool_guid() != d.pool
            || owner.replicated_volume_journal(&path, d.dataset, d.root).map_err(io::Error::other)? != binding
        {
            return Err(bad());
        }
        if binding.is_none() {
            // A previous process may have published the complete journal but
            // stopped before its parent was synced. Seal that name first.
            fs::File::open(dir.parent().ok_or_else(bad)?)?.sync_all()?;
            owner.bind_replicated_volume(&path, d.dataset, d.root, identity)
                .map_err(io::Error::other)?;
        }
        let published: VecDeque<_> = owner
            .replicated_volume_history()
            .map_err(io::Error::other)?
            .into();
        if create && !published.is_empty() {
            return Err(bad());
        }
        Ok((Self {
            owner,
            path,
            root: d.root,
            bytes,
            published,
        }, store))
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

    pub(super) fn read_witness_range(&self, at: u64, count: usize) -> io::Result<Vec<u8>> {
        use tidefs_delegation_rpc::{VOLUME_BLOCK_BYTES as BLOCK, WITNESSED_READ_BLOCKS};
        self.after_replay()?;
        if !(2..=WITNESSED_READ_BLOCKS).contains(&count) || !at.is_multiple_of(BLOCK as u64)
            || at.checked_add((count * BLOCK) as u64).is_none_or(|end| end > self.bytes)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.owner.open_volume(&self.path)
            .and_then(|v| v.read_blocks(&self.owner, at / BLOCK as u64, count as u64))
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

#[cfg(test)]
mod tests {
    use super::*;
    use openraft::{storage::{RaftLogStorage, RaftLogStorageExt}, EntryPayload, LogId, Membership};
    use std::{collections::BTreeSet, path::PathBuf};
    use tidefs_dataset_catalog::{DatasetFlags, DatasetId, SyncGuarantee};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    struct Seed {
        dir: tempfile::TempDir,
        member: PathBuf,
        domain: Domain,
    }

    impl Seed {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let member = dir.path().join("member");
            fs::File::create(&member).unwrap().set_len(96 << 20).unwrap();
            let mut owner = Self::open_member(dir.path(), &member, false).unwrap();
            let dataset = DatasetId::from_bytes([42; 16]);
            owner.create_volume("vol", dataset, 64 << 20, vec![], DatasetFlags::NONE,
                SyncGuarantee::Local).unwrap();
            let (root, geometry) = owner.verified_cluster_seed("vol").unwrap();
            let domain = Domain { pool: owner.pool().pool_guid(), dataset: *dataset.as_bytes(),
                root: root.digest, filesystem: false, volume_bytes: geometry.capacity_bytes };
            Self { dir, member, domain }
        }

        fn open_member(dir: &Path, member: &Path, read_only: bool) -> io::Result<PoolRuntime> {
            let open = if read_only {
                PoolRuntime::open_block_devices_read_only
            } else {
                PoolRuntime::open_block_devices
            };
            open(dir, &[member.to_owned()], "tank",
                PoolRedundancyPolicy::default(), &StoreOptions::default()).map_err(io::Error::other)
        }

        fn owner(&self) -> PoolRuntime {
            Self::open_member(self.dir.path(), &self.member, true).unwrap()
        }

        fn open(&self, dir: &Path, create: bool) -> io::Result<(Canonical, LogStore)> {
            Canonical::open(
                |read_only| Self::open_member(self.dir.path(), &self.member, read_only),
                "vol".to_owned(), &self.domain, dir, 1, [1; 32],
                if create { OpenMode::Create } else { OpenMode::Reopen },
            )
        }
    }

    #[test]
    fn interrupted_volume_enrollment_resumes_only_with_its_original_journal() {
        let seed = Seed::new();
        let dir = seed.dir.path().join("voter");
        let (store, identity) = LogStore::create_volume(&dir, seed.domain.clone(), 1, [1; 32]).unwrap();
        drop(store);
        let image = fs::read(dir.join("image")).unwrap();
        assert!(seed.open(&dir, false).is_err());

        // Cut after journal publication, then after member selection.
        drop(seed.open(&dir, true).unwrap());
        drop(seed.open(&dir, true).unwrap());
        drop(seed.open(&dir, false).unwrap());
        assert_eq!(fs::read(dir.join("image")).unwrap(), image);
        assert_eq!(seed.owner().replicated_volume_journal("vol", seed.domain.dataset,
            seed.domain.root).unwrap(), Some(identity));

        let missing = seed.dir.path().join("missing");
        assert_eq!(seed.open(&missing, true).err().unwrap().kind(), io::ErrorKind::NotFound);
        assert!(!missing.exists());
        let (store, wrong) = LogStore::create_volume(&missing, seed.domain.clone(), 1, [1; 32]).unwrap();
        assert_ne!(identity, wrong);
        drop(store);
        let other = fs::read(missing.join("image")).unwrap();
        for create in [false, true] {
            assert!(seed.open(&missing, create).err().unwrap().to_string().contains("different voter journal"));
        }
        assert_eq!(fs::read(missing.join("image")).unwrap(), other);
        assert_eq!(fs::read(dir.join("image")).unwrap(), image);
    }

    #[tokio::test]
    async fn fresh_member_cannot_bind_to_a_journal_that_entered_raft() {
        let seed = Seed::new();
        let dir = seed.dir.path().join("voter");
        let (mut store, _) = LogStore::create_volume(&dir, seed.domain.clone(), 1, [1; 32]).unwrap();
        store.blocking_append([crate::E {
            log_id: LogId::default(),
            payload: EntryPayload::Membership(Membership::new(vec![BTreeSet::from([1, 2, 3])], ())),
        }]).await.unwrap();
        drop(store);
        let image = fs::read(dir.join("image")).unwrap();
        assert!(seed.open(&dir, true).err().unwrap().to_string().contains("already contains Raft state"));
        assert!(seed.open(&dir, false).is_err());
        assert!(seed.owner().replicated_volume_journal("vol", seed.domain.dataset,
            seed.domain.root).unwrap().is_none());
        assert_eq!(fs::read(dir.join("image")).unwrap(), image);
    }
    #[tokio::test]
    async fn rebuild_admits_only_the_recorded_committed_journal_before_writable_open() {
        let seed = Seed::new();
        let dir = seed.dir.path().join("voter");
        let (mut store, identity) = LogStore::create_volume(&dir, seed.domain.clone(), 1, [1; 32]).unwrap();
        let genesis = LogId::default();
        store.blocking_append([crate::E {
            log_id: genesis,
            payload: EntryPayload::Membership(Membership::new(vec![BTreeSet::from([1, 2, 3])], ())),
        }]).await.unwrap();
        drop(store);

        let open = |expected, writable| Canonical::open(
            |read_only| {
                assert!(read_only || writable, "refusal must precede writable open");
                Seed::open_member(seed.dir.path(), &seed.member, read_only)
            },
            "vol".to_owned(), &seed.domain, &dir, 1, [1; 32], OpenMode::Rebuild(expected),
        );
        assert!(open(identity, false).err().unwrap().to_string().contains("committed voter journal prefix"));
        let (mut store, _) = LogStore::reopen_volume(&dir, &seed.domain, 1, [1; 32]).unwrap();
        store.save_committed(Some(genesis)).await.unwrap();
        drop(store);

        let image = fs::read(dir.join("image")).unwrap();
        let mut wrong = identity;
        wrong[0] ^= 1;
        assert!(open(wrong, false).err().unwrap().to_string().contains("does not match the recorded journal ID"));
        drop(open(identity, true).unwrap());
        drop(open(identity, true).unwrap());
        assert_eq!(seed.owner().replicated_volume_journal("vol", seed.domain.dataset,
            seed.domain.root).unwrap(), Some(identity));
        assert_eq!(fs::read(dir.join("image")).unwrap(), image);
    }
}
