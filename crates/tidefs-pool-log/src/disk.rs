// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use openraft::{
    storage::{LogFlushed, RaftLogStorage},
    ErrorVerb, LogState, OptionalSend, RaftLogReader, Vote,
};
use rustix::fs::{flock, FlockOperation};
use std::{
    fmt::Debug,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    ops::RangeBounds,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

// Reference control lane: deliberately refuse to purge or grow without bound.
// This rewrites the small whole image; not the production bulk-frame WAL.
const LIMIT: usize = 8 * 1024 * 1024;
#[derive(Clone, Serialize, Deserialize)]
struct Image {
    domain: Domain,
    node: u64,
    vote: Option<Vote<u64>>,
    committed: Option<Id>,
    log: Vec<E>,
}
struct Disk {
    dir: PathBuf,
    _owner: File,
    image: Image,
    fenced: bool,
}
#[derive(Clone)]
pub struct LogStore(Arc<Mutex<Disk>>);
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid pool log image or identity",
    )
}
impl Disk {
    fn save(&self, image: &Image) -> io::Result<()> {
        let data = serde_json::to_vec(image)?;
        if data.len() > LIMIT {
            return Err(io::Error::other("control log full"));
        }
        let tmp = self.dir.join("image.next");
        let mut file = File::create(&tmp)?;
        file.write_all(b"TIDERA01")?;
        file.write_all(blake3::hash(&data).as_bytes())?;
        file.write_all(&data)?;
        file.sync_all()?;
        fs::rename(tmp, self.dir.join("image"))?;
        File::open(&self.dir)?.sync_all()
    }
}
impl LogStore {
    /// `dir` must not exist; its parent must be durable and privately owned.
    /// Never create in place of a forgotten or failed voter.
    pub fn create_node(dir: &Path, domain: Domain, node: u64) -> io::Result<Self> {
        if !(1..=3).contains(&node) {
            return Err(invalid());
        }
        fs::create_dir(dir)?;
        let owner = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(dir.join("owner"))?;
        flock(&owner, FlockOperation::NonBlockingLockExclusive)?;
        owner.sync_all()?;
        let d = Disk {
            dir: dir.into(),
            _owner: owner,
            image: Image {
                domain,
                node,
                vote: None,
                committed: None,
                log: vec![],
            },
            fenced: false,
        };
        d.save(&d.image)?;
        File::open(dir.parent().ok_or_else(invalid)?)?.sync_all()?;
        Ok(Self(Arc::new(Mutex::new(d))))
    }
    pub fn reopen_node(dir: &Path, domain: &Domain, node: u64) -> io::Result<Self> {
        let owner = OpenOptions::new().write(true).open(dir.join("owner"))?;
        flock(&owner, FlockOperation::NonBlockingLockExclusive)?;
        let mut bytes = Vec::new();
        File::open(dir.join("image"))?
            .take((LIMIT + 41) as u64)
            .read_to_end(&mut bytes)?;
        if !(40..=LIMIT + 40).contains(&bytes.len())
            || &bytes[..8] != b"TIDERA01"
            || blake3::hash(&bytes[40..]).as_bytes() != &bytes[8..40]
        {
            return Err(invalid());
        }
        let image: Image = serde_json::from_slice(&bytes[40..])?;
        if !(1..=3).contains(&node)
            || image.node != node
            || image.domain != *domain
            || image.log.len() > MAX_ENTRIES
            || image
                .log
                .windows(2)
                .any(|p| p[0].log_id.leader_id.term > p[1].log_id.leader_id.term)
            || image
                .log
                .iter()
                .enumerate()
                .any(|(i, e)| e.log_id.index != i as u64 || !domain.valid_entry(e))
            || image
                .committed
                .is_some_and(|id| image.log.get(id.index as usize).map(|e| e.log_id) != Some(id))
        {
            return Err(invalid());
        }
        Ok(Self(Arc::new(Mutex::new(Disk {
            dir: dir.into(),
            _owner: owner,
            image,
            fenced: false,
        }))))
    }
    #[allow(clippy::result_large_err)] // Raft storage trait error, returned unchanged
    fn read<T>(&self, f: impl FnOnce(&Image) -> T) -> Result<T, ErrStore> {
        let d = self
            .0
            .lock()
            .map_err(|_| failure(ErrorVerb::Read, "poisoned"))?;
        if d.fenced {
            return Err(failure(ErrorVerb::Read, "fenced"));
        }
        Ok(f(&d.image))
    }
    #[allow(clippy::result_large_err)] // Raft storage trait error, returned unchanged
    fn change(&self, f: impl FnOnce(&mut Image) -> io::Result<()>) -> Result<(), ErrStore> {
        let mut d = self
            .0
            .lock()
            .map_err(|_| failure(ErrorVerb::Write, "poisoned"))?;
        if d.fenced {
            return Err(failure(ErrorVerb::Write, "fenced"));
        }
        let mut n = d.image.clone();
        if let Err(e) = f(&mut n).and_then(|_| d.save(&n)) {
            d.fenced = true;
            return Err(failure(ErrorVerb::Write, e));
        }
        d.image = n;
        Ok(())
    }
}
impl RaftLogReader<Types> for LogStore {
    async fn try_get_log_entries<R: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: R,
    ) -> Result<Vec<E>, ErrStore> {
        self.read(|s| {
            s.log
                .iter()
                .filter(|e| range.contains(&e.log_id.index))
                .cloned()
                .collect()
        })
    }
}
impl RaftLogStorage<Types> for LogStore {
    type LogReader = Self;
    async fn get_log_state(&mut self) -> Result<LogState<Types>, ErrStore> {
        self.read(|s| LogState {
            last_purged_log_id: None,
            last_log_id: s.log.last().map(|e| e.log_id),
        })
    }
    async fn get_log_reader(&mut self) -> Self {
        self.clone()
    }
    async fn save_vote(&mut self, v: &Vote<u64>) -> Result<(), ErrStore> {
        self.change(|s| {
            if s.vote
                .as_ref()
                .is_some_and(|prev| !(v.partial_cmp(prev).is_some_and(|o| o.is_ge())))
            {
                return Err(invalid());
            }
            s.vote = Some(*v);
            Ok(())
        })
    }
    async fn read_vote(&mut self) -> Result<Option<Vote<u64>>, ErrStore> {
        self.read(|s| s.vote)
    }
    async fn read_committed(&mut self) -> Result<Option<Id>, ErrStore> {
        self.read(|s| s.committed)
    }
    async fn save_committed(&mut self, id: Option<Id>) -> Result<(), ErrStore> {
        self.change(|s| {
            if s.committed.map(|i| i.index) > id.map(|i| i.index)
                || id.is_some_and(|i| s.log.get(i.index as usize).map(|e| e.log_id) != Some(i))
            {
                return Err(invalid());
            }
            s.committed = id;
            Ok(())
        })
    }
    async fn append<I>(&mut self, entries: I, cb: LogFlushed<Types>) -> Result<(), ErrStore>
    where
        I: IntoIterator<Item = E> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let res = self.change(|s| {
            for e in entries {
                if e.log_id.index != s.log.len() as u64 || s.log.len() >= MAX_ENTRIES {
                    return Err(invalid());
                }
                if !s.domain.valid_entry(&e)
                    || s.log
                        .last()
                        .is_some_and(|p| p.log_id.leader_id.term > e.log_id.leader_id.term)
                {
                    return Err(invalid());
                }
                s.log.push(e);
            }
            Ok(())
        });
        cb.log_io_completed(
            res.as_ref()
                .map(|_| ())
                .map_err(|e| io::Error::other(e.to_string())),
        );
        res
    }
    async fn truncate(&mut self, id: Id) -> Result<(), ErrStore> {
        self.change(|s| {
            if s.committed.is_some_and(|c| id.index <= c.index) {
                return Err(invalid());
            }
            s.log.truncate(id.index as usize);
            Ok(())
        })
    }
    async fn purge(&mut self, _: Id) -> Result<(), ErrStore> {
        Err(failure(
            ErrorVerb::Delete,
            "no checkpoint in full-log profile",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openraft::{storage::RaftLogStorageExt, CommittedLeaderId, EntryPayload, Membership};
    use std::collections::BTreeSet;
    #[tokio::test]
    async fn truncate_only_the_uncommitted_suffix_and_fence_on_uncertain_io() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("voter");
        let domain = Domain {
            pool: [1; 16],
            dataset: [2; 16],
            root: [3; 32],
        };
        let mut s = LogStore::create_node(&dir, domain.clone(), 1).unwrap();
        assert!(LogStore::reopen_node(&dir, &domain, 1).is_err());
        let id = |term, index| Id::new(CommittedLeaderId::new(term, 1), index);
        let gen = E {
            log_id: id(0, 0),
            payload: EntryPayload::Membership(Membership::new(vec![BTreeSet::from([1, 2, 3])], ())),
        };
        let entry = |i| E {
            log_id: id(1, i),
            payload: EntryPayload::Blank,
        };
        s.save_vote(&Vote::new_committed(1, 1)).await.unwrap();
        s.blocking_append([gen, entry(1), entry(2)]).await.unwrap();
        s.save_committed(Some(id(1, 1))).await.unwrap();
        s.truncate(id(1, 2)).await.unwrap();
        assert!(s.truncate(id(1, 1)).await.is_err());
        drop(s);
        let mut s = LogStore::reopen_node(&dir, &domain, 1).unwrap();
        assert_eq!(s.get_log_state().await.unwrap().last_log_id, Some(id(1, 1)));
        assert_eq!(s.read_committed().await.unwrap(), Some(id(1, 1)));
        // Force write preparation to fail on a private scratch path. Do not send
        // a successful durable acknowledgement, and do not use stale RAM state.
        fs::create_dir(dir.join("image.next")).unwrap();
        assert!(s.save_vote(&Vote::new(2, 2)).await.is_err());
        assert!(s.read_vote().await.is_err());
        drop(s);
        let mut s = LogStore::reopen_node(&dir, &domain, 1).unwrap();
        assert_eq!(
            s.read_vote().await.unwrap(),
            Some(Vote::new_committed(1, 1))
        );
        drop(s);
        assert!(LogStore::reopen_node(&dir, &domain, 2).is_err());
        fs::write(dir.join("image"), b"broken").unwrap();
        assert!(LogStore::reopen_node(&dir, &domain, 1).is_err());
    }
}
