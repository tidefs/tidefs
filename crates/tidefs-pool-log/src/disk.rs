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
    io::{self, BufReader, Read, Seek, SeekFrom},
    ops::{Bound, RangeBounds},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
mod journal;
use journal::{Boundary, Span, VolumeJournal};

struct Disk {
    dir: PathBuf,
    _owner: File,
    entries: File,
    binding: blake3::Hasher,
    boundary: Boundary,
    log: Vec<Span>,
    fenced: bool,
}
#[derive(Clone)]
pub struct LogStore(Arc<Mutex<Disk>>);
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid pool log or voter identity",
    )
}
// Even an uncommitted genesis must belong to this locked journal.
fn check_filesystem_slot(boundary: &Boundary, entry: &E) -> io::Result<()> {
    if let (Some(local), openraft::EntryPayload::Membership(m)) =
        (boundary.filesystem_journal, &entry.payload)
    {
        if !matches!(m.get_node(&boundary.node), Some(LogNode::Filesystem(seat)) if seat.journal == local)
        {
            return Err(invalid());
        }
    }
    Ok(())
}
impl Disk {
    fn publish(&mut self, next: Boundary) -> io::Result<()> {
        if next != self.boundary {
            next.publish(&self.dir)?;
            self.boundary = next;
        }
        Ok(())
    }
    fn id_at(&self, index: u64) -> Option<Id> {
        self.log.get(usize::try_from(index).ok()?).map(|s| s.id)
    }
    fn append(&mut self, entries: impl IntoIterator<Item = E>) -> io::Result<()> {
        let mut offset = self.boundary.end;
        let mut last = self.log.last().map(|r| r.id);
        let mut spans = Vec::new();
        self.entries.seek(SeekFrom::Start(offset))?;
        for entry in entries {
            if entry.log_id.index != last.map_or(0, |i| i.index + 1)
                || last.is_some_and(|i| i.leader_id.term > entry.log_id.leader_id.term)
            {
                return Err(invalid());
            }
            check_filesystem_slot(&self.boundary, &entry)?;
            let row = journal::write(
                &mut self.entries,
                &self.binding,
                &self.boundary.domain,
                &entry,
                offset,
            )?;
            last = Some(row.id);
            offset = row.end;
            spans.push(row);
        }
        if !spans.is_empty() {
            self.entries.sync_data()?;
            self.publish(Boundary {
                end: offset,
                ..self.boundary.clone()
            })?;
            self.log.extend(spans);
        }
        Ok(())
    }
    fn truncate(&mut self, index: u64) -> io::Result<()> {
        if self.boundary.committed.is_some_and(|c| index <= c.index) {
            return Err(invalid());
        }
        if let Some(row) = usize::try_from(index).ok().and_then(|i| self.log.get(i)) {
            let row = *row;
            // Publish the shorter boundary before reclaiming bytes. A crash
            // between the two cannot expose a suffix a later append replaces.
            self.publish(Boundary {
                end: row.start,
                ..self.boundary.clone()
            })?;
            self.log.truncate(index as usize);
            self.entries.set_len(row.start)?;
        }
        Ok(())
    }
}
impl LogStore {
    /// `dir` must not exist; its parent must be durable and privately owned.
    /// Never create in place of a forgotten or failed voter.
    pub fn create_node(dir: &Path, domain: Domain, node: u64) -> io::Result<Self> {
        if domain.filesystem || domain.canonical_volume() || !domain.valid_mode() {
            return Err(invalid());
        }
        Self::create(dir, domain, node, None)
    }
    pub(super) fn create_filesystem(
        dir: &Path,
        domain: Domain,
        node: u64,
        identity: [u8; 32],
    ) -> io::Result<Self> {
        if identity == [0; 32] || !domain.filesystem || !domain.valid_mode() {
            return Err(invalid());
        }
        Self::create(dir, domain, node, Some(identity))
    }
    fn create(dir: &Path, domain: Domain, node: u64, filesystem_journal: Option<[u8; 32]>) -> io::Result<Self> {
        let boundary = Self::initial_boundary(domain, node, filesystem_journal, None)?;
        fs::create_dir(dir)?;
        let (owner, entries) = Self::initialize(dir, &boundary)?;
        File::open(dir.parent().ok_or_else(invalid)?)?.sync_all()?;
        Ok(Self::opened(dir, owner, entries, boundary, vec![]))
    }
    pub(super) fn create_volume(
        dir: &Path,
        domain: Domain,
        node: u64,
        roster: [u8; 32],
    ) -> io::Result<(Self, [u8; 32])> {
        if !domain.canonical_volume() || !domain.valid_mode() || roster == [0; 32] {
            return Err(invalid());
        }
        let parent = dir.parent().ok_or_else(invalid)?;
        let parent_fd = File::open(parent)?;
        let mut identity = [0; 32];
        File::open("/dev/urandom")?.read_exact(&mut identity)?;
        if identity == [0; 32] {
            return Err(invalid());
        }
        let boundary =
            Self::initial_boundary(domain, node, None, Some(VolumeJournal { id: identity, roster }))?;
        // The name used to reopen a voter never exposes half a journal.
        // Keep the initialized owner descriptor locked across publication.
        let stage = tempfile::Builder::new().prefix(".volume-journal-").tempdir_in(parent)?;
        let (owner, entries) = Self::initialize(stage.path(), &boundary)?;
        rustix::fs::renameat_with(
            &parent_fd, stage.path().file_name().ok_or_else(invalid)?,
            &parent_fd, dir.file_name().ok_or_else(invalid)?, rustix::fs::RenameFlags::NOREPLACE,
        )?;
        let _ = stage.keep();
        parent_fd.sync_all()?;
        Ok((Self::opened(dir, owner, entries, boundary, vec![]), identity))
    }
    fn initial_boundary(
        domain: Domain,
        node: u64,
        filesystem_journal: Option<[u8; 32]>,
        volume_journal: Option<VolumeJournal>,
    ) -> io::Result<Boundary> {
        if !(1..=3).contains(&node) && !(domain.canonical_volume() && node == block_learner::LEARNER) {
            return Err(invalid());
        }
        Ok(Boundary { domain, node, filesystem_journal, volume_journal, vote: None, committed: None, end: 0 })
    }
    fn initialize(dir: &Path, boundary: &Boundary) -> io::Result<(File, File)> {
        let owner = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(dir.join("owner"))?;
        flock(&owner, FlockOperation::NonBlockingLockExclusive)?;
        owner.sync_all()?;
        let entries = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(dir.join("entries"))?;
        entries.sync_all()?;
        boundary.publish(dir)?;
        Ok((owner, entries))
    }
    pub fn reopen_node(dir: &Path, domain: &Domain, node: u64) -> io::Result<Self> {
        let (store, boundary) = Self::reopen(dir, domain, node, None)?;
        if boundary.volume_journal.is_some() || domain.filesystem || domain.canonical_volume() {
            return Err(invalid());
        }
        Ok(store)
    }
    pub(super) fn reopen_filesystem(dir: &Path, domain: &Domain, node: u64) -> io::Result<(Self, [u8; 32])> {
        let (store, boundary) = Self::reopen(dir, domain, node, None)?;
        Ok((store, boundary.filesystem_journal.ok_or_else(invalid)?))
    }
    pub(super) fn reopen_volume(
        dir: &Path,
        domain: &Domain,
        node: u64,
        roster: [u8; 32],
    ) -> io::Result<(Self, [u8; 32])> {
        let (store, boundary) = Self::reopen(dir, domain, node, Some(roster))?;
        Ok((store, boundary.volume_journal.ok_or_else(invalid)?.id))
    }
    fn reopen(
        dir: &Path,
        domain: &Domain,
        node: u64,
        roster: Option<[u8; 32]>,
    ) -> io::Result<(Self, Boundary)> {
        let owner = OpenOptions::new().write(true).open(dir.join("owner"))?;
        flock(&owner, FlockOperation::NonBlockingLockExclusive)?;
        let boundary = Boundary::read(dir)?;
        if (!(1..=3).contains(&node) && !(domain.canonical_volume() && node == block_learner::LEARNER))
            || !domain.valid_mode()
            || boundary.node != node
            || &boundary.domain != domain
            || boundary.filesystem_journal.is_some() != domain.filesystem
            || (domain.filesystem && domain.volume_bytes != 0)
            || boundary.volume_journal.is_some() != domain.canonical_volume()
            || boundary.filesystem_journal == Some([0; 32])
            || boundary.volume_journal.as_ref().is_some_and(|j| j.id == [0; 32] || j.roster == [0; 32])
        {
            return Err(invalid());
        }
        if boundary.volume_journal.as_ref().map(|j| j.roster) != roster {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "voter journal requires its original authenticated roster",
            ));
        }
        let mut entries = OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join("entries"))?;
        if entries.metadata()?.len() < boundary.end {
            return Err(invalid());
        }
        let binding = boundary.log_binding();
        let mut input = BufReader::new(&mut entries);
        let mut log: Vec<Span> = Vec::new();
        let mut offset = 0;
        while offset < boundary.end {
            let (row, entry) = journal::read(&mut input, &binding, domain, offset, boundary.end)?;
            check_filesystem_slot(&boundary, &entry)?;
            if row.id.index != log.len() as u64
                || log
                    .last()
                    .is_some_and(|prev| prev.id.leader_id.term > row.id.leader_id.term)
            {
                return Err(invalid());
            }
            offset = row.end;
            log.push(row);
        }
        if boundary.committed.is_some_and(|id| {
            usize::try_from(id.index)
                .ok()
                .and_then(|i| log.get(i))
                .map(|r| r.id)
                != Some(id)
        }) {
            return Err(invalid());
        }
        Ok((Self::opened(dir, owner, entries, boundary.clone(), log), boundary))
    }
    /// Reconstruct the exact selected prefix, without attaching a member.
    /// A caller must match its cursor before using this state for recovery.
    pub(super) fn project_filesystem_prefix(
        &self,
        domain: &Domain,
        count: u64,
    ) -> io::Result<Machine> {
        let mut d = self.0.lock().map_err(|_| invalid())?;
        if d.fenced || &d.boundary.domain != domain || !domain.filesystem {
            return Err(invalid());
        }
        let machine = Machine::new(domain.clone(), None);
        if count == 0 {
            return Ok(machine);
        }
        let end = d.boundary.committed.map_or(0, |id| id.index + 1);
        for index in 0..end {
            let Disk {
                entries,
                boundary,
                binding,
                log,
                ..
            } = &mut *d;
            let row = *log
                .get(usize::try_from(index).map_err(|_| invalid())?)
                .ok_or_else(invalid)?;
            let entry = journal::entry_at(entries, boundary, binding, row)?;
            machine.project([entry]).map_err(io::Error::other)?;
            let cursor = machine.filesystem_cursor();
            if cursor.count() == count {
                return Ok(machine);
            }
        }
        Err(io::Error::other(
            "filesystem cursor is ahead of the committed journal",
        ))
    }
    pub(super) fn roster(&self) -> io::Result<Option<[u8; 32]>> {
        let d = self.0.lock().map_err(|_| invalid())?;
        Ok(d.boundary.volume_journal.as_ref().map(|j| j.roster))
    }
    pub(super) fn volume_journal_id(&self) -> io::Result<Option<[u8; 32]>> {
        let d = self.0.lock().map_err(|_| invalid())?;
        Ok(d.boundary.volume_journal.as_ref().map(|j| j.id))
    }
    pub(super) fn committed_id(&self) -> io::Result<Option<Id>> {
        let d = self.0.lock().map_err(|_| invalid())?;
        Ok(d.boundary.committed)
    }
    pub(super) fn has_entries(&self) -> io::Result<bool> {
        Ok(!self.0.lock().map_err(|_| invalid())?.log.is_empty())
    }
    pub(super) fn pristine(&self) -> io::Result<bool> {
        let d = self.0.lock().map_err(|_| invalid())?;
        Ok(d.boundary.vote.is_none() && d.boundary.committed.is_none() && d.log.is_empty())
    }
    fn opened(dir: &Path, owner: File, entries: File, boundary: Boundary, log: Vec<Span>) -> Self {
        Self(Arc::new(Mutex::new(Disk {
            dir: dir.into(),
            _owner: owner,
            entries,
            binding: boundary.log_binding(),
            boundary,
            log,
            fenced: false,
        })))
    }
    #[allow(clippy::result_large_err)]
    fn access<T>(
        &self,
        verb: ErrorVerb,
        f: impl FnOnce(&mut Disk) -> io::Result<T>,
    ) -> Result<T, ErrStore> {
        let mut d = self.0.lock().map_err(|_| failure(verb, "poisoned"))?;
        if d.fenced {
            return Err(failure(verb, "fenced"));
        }
        f(&mut d).map_err(|e| {
            d.fenced = true;
            failure(verb, e)
        })
    }
}
impl RaftLogReader<Types> for LogStore {
    async fn try_get_log_entries<R: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: R,
    ) -> Result<Vec<E>, ErrStore> {
        self.access(ErrorVerb::Read, |d| {
            let start = match range.start_bound() {
                Bound::Unbounded => 0,
                Bound::Included(&n) => n,
                Bound::Excluded(&n) => n.saturating_add(1),
            };
            let end = match range.end_bound() {
                Bound::Unbounded => d.log.len() as u64,
                Bound::Included(&n) => n.saturating_add(1),
                Bound::Excluded(&n) => n,
            }
            .min(d.log.len() as u64);
            if start >= end {
                return Ok(vec![]);
            }
            d.log[start as usize..end as usize]
                .iter()
                .map(|&row| journal::entry_at(&mut d.entries, &d.boundary, &d.binding, row))
                .collect()
        })
    }
}
impl RaftLogStorage<Types> for LogStore {
    type LogReader = Self;
    async fn get_log_state(&mut self) -> Result<LogState<Types>, ErrStore> {
        self.access(ErrorVerb::Read, |d| {
            Ok(LogState {
                last_purged_log_id: None,
                last_log_id: d.log.last().map(|r| r.id),
            })
        })
    }
    async fn get_log_reader(&mut self) -> Self {
        self.clone()
    }
    async fn save_vote(&mut self, vote: &Vote<u64>) -> Result<(), ErrStore> {
        self.access(ErrorVerb::Write, |d| {
            if d.boundary
                .vote
                .as_ref()
                .is_some_and(|v| !vote.partial_cmp(v).is_some_and(|o| o.is_ge()))
            {
                return Err(invalid());
            }
            d.publish(Boundary {
                vote: Some(*vote),
                ..d.boundary.clone()
            })
        })
    }
    async fn read_vote(&mut self) -> Result<Option<Vote<u64>>, ErrStore> {
        self.access(ErrorVerb::Read, |d| Ok(d.boundary.vote))
    }
    async fn read_committed(&mut self) -> Result<Option<Id>, ErrStore> {
        self.access(ErrorVerb::Read, |d| Ok(d.boundary.committed))
    }
    async fn save_committed(&mut self, id: Option<Id>) -> Result<(), ErrStore> {
        self.access(ErrorVerb::Write, |d| {
            if d.boundary.committed.map(|i| i.index) > id.map(|i| i.index)
                || id.is_some_and(|i| d.id_at(i.index) != Some(i))
            {
                return Err(invalid());
            }
            d.publish(Boundary {
                committed: id,
                ..d.boundary.clone()
            })
        })
    }
    async fn append<I>(&mut self, entries: I, cb: LogFlushed<Types>) -> Result<(), ErrStore>
    where
        I: IntoIterator<Item = E> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let res = self.access(ErrorVerb::Write, |d| d.append(entries));
        cb.log_io_completed(
            res.as_ref()
                .map(|_| ())
                .map_err(|e| io::Error::other(e.to_string())),
        );
        res
    }
    async fn truncate(&mut self, id: Id) -> Result<(), ErrStore> {
        self.access(ErrorVerb::Delete, |d| d.truncate(id.index))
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

    #[test]
    fn surrender_requires_its_original_enrollment_for_records_and_reopen() {
        use std::{fs, num::NonZeroU64 as Nz};
        use tidefs_delegation_rpc::{authority::{EnrolledHolder, LogPosition, QueuePlan, Reservations}, Access, Scope};

        let t = tempfile::tempdir().unwrap();
        let old_dir = t.path().join("legacy");
        let new_dir = t.path().join("surrender");
        let legacy = Domain { peer_disk_slots: Some(1), ..crate::test_volume_domain() };
        let enabled = Domain { disk_surrender: true, ..legacy.clone() };
        assert!(!Domain { peer_disk_slots: Some(0), ..enabled.clone() }.valid_mode());
        assert!(!Domain { peer_disk_slots: None, ..enabled.clone() }.valid_mode());
        let mut table = Reservations::with_peer_cache_limits(legacy.pool, legacy.dataset, None, Some(1));
        let holder = EnrolledHolder {
            scope: Scope { pool: legacy.pool, dataset: legacy.dataset, holder: [7; 16], incarnation: Nz::MIN },
            leaf: vec![7].into(),
        };
        let acquire = table.try_acquire_with_tiers(holder.clone(), Access::Read, Nz::MIN, CacheTiers::Disk).unwrap();
        assert!(legacy.valid_reservation_payload(&acquire.log_payload()));
        assert!(enabled.valid_reservation_payload(&acquire.log_payload()));
        let origin = LogPosition { index: Nz::MIN, term: Nz::MIN, config: Nz::MIN };
        let Decision::OfferedDisk(grant) = table.apply_committed(origin, legacy.root, Some(&acquire)).unwrap() else {
            panic!("disk grant");
        };
        let Some(QueuePlan::Propose(surrender)) = table.surrender_disk(&holder, grant.serial) else { panic!("surrender") };
        assert!(!legacy.valid_reservation_payload(&surrender.log_payload()));
        assert!(enabled.valid_reservation_payload(&surrender.log_payload()));

        let roster = [1; 32];
        assert_ne!(crate::transport::wire::peer_root(&legacy, Some(roster)),
                   crate::transport::wire::peer_root(&enabled, Some(roster)));
        for (domain, dir, magic) in [(&legacy, &old_dir, b"TIDERA01"), (&enabled, &new_dir, b"TIDERA02")] {
            let (store, original) = LogStore::create_volume(dir, domain.clone(), 1, roster).unwrap();
            drop(store);
            let image = fs::read(dir.join("image")).unwrap();
            assert_eq!(&image[..8], magic);
            let other = if domain.disk_surrender { &legacy } else { &enabled };
            assert!(LogStore::reopen_volume(dir, other, 1, roster).is_err());
            let (store, same) = LogStore::reopen_volume(dir, domain, 1, roster).unwrap();
            assert_eq!(original, same);
            drop(store);
            assert_eq!(fs::read(dir.join("image")).unwrap(), image);
        }
    }

    #[tokio::test]
    async fn budget_is_bound_to_the_volume_journal_and_restored_on_replay() {
        use std::num::NonZeroU64 as Nz;
        use tidefs_delegation_rpc::{authority::{EnrolledHolder, Reservations}, Access, Scope};

        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("voter");
        let old = crate::test_volume_domain();
        assert!(serde_json::to_value(&old).unwrap().get("peer_cache_slots").is_none());
        let mut old_wire = blake3::Hasher::new_derive_key("TideFS authenticated voter volume domain");
        old_wire.update(&old.root);
        old_wire.update(&old.volume_bytes.to_le_bytes());
        assert_eq!(old.wire_root(), *old_wire.finalize().as_bytes());
        let d = Domain { peer_cache_slots: Some(1), ..old.clone() };
        let zero = Domain { peer_cache_slots: Some(0), ..old.clone() };
        assert_ne!(d.wire_root(), old.wire_root());
        assert_ne!(d.wire_root(), zero.wire_root());
        assert!(!Domain { peer_cache_slots: Some(129), ..old.clone() }.valid_mode());
        assert!(!Domain { filesystem: true, volume_bytes: 0, ..d.clone() }.valid_mode());
        let make = |n, table: &Reservations| {
            table.try_acquire_with_cache(EnrolledHolder {
                scope: Scope { pool: d.pool, dataset: d.dataset, holder: [n; 16], incarnation: Nz::MIN },
                leaf: vec![n].into(),
            }, Access::Read, Nz::MIN, true).unwrap()
        };
        let table = Reservations::with_peer_cache_slots(d.pool, d.dataset, Some(1));
        let id = |term, index| Id::new(CommittedLeaderId::new(term, 0), index);
        let entry = |term, index, domain: &Domain, c: ReservationCommand| E {
            log_id: id(term, index),
            payload: EntryPayload::Normal(domain.record(&c)),
        };
        assert!(!old.valid_entry(&entry(1, 1, &old, make(1, &table))));
        let (mut store, journal) = LogStore::create_volume(&dir, d.clone(), 1, [1; 32]).unwrap();
        store.blocking_append([
            E {
                log_id: id(0, 0),
                payload: EntryPayload::Membership(Membership::new(vec![BTreeSet::from([1, 2, 3])], ())),
            },
            entry(1, 1, &d, make(1, &table)),
        ]).await.unwrap();
        store.save_committed(Some(id(1, 1))).await.unwrap();
        drop(store);
        assert!(LogStore::reopen_volume(&dir, &old, 1, [1; 32]).is_err());
        assert!(LogStore::reopen_volume(&dir, &zero, 1, [1; 32]).is_err());
        let (mut reopened, actual) = LogStore::reopen_volume(&dir, &d, 1, [1; 32]).unwrap();
        assert_eq!(journal, actual);
        let committed = reopened.read_committed().await.unwrap().unwrap();
        let prefix = reopened.try_get_log_entries(..=committed.index).await.unwrap();
        let machine = Machine::from_genesis(d.clone());
        assert!(matches!(machine.project(prefix).unwrap()[..], [Decision::NoChange, Decision::OfferedCached(_)]));
        let [next] = machine.project([entry(2, 2, &d, make(2, &table))]).unwrap().try_into().unwrap();
        assert!(matches!(next, Decision::Offered(_)));
    }

    #[tokio::test]
    async fn unpublished_tail_never_replaces_published_prefix() {
        use std::io::Write;
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("voter");
        let domain = crate::test_volume_domain();
        let (mut s, identity) = LogStore::create_volume(&dir, domain.clone(), 1, [1; 32]).unwrap();
        let id = |term, index| Id::new(CommittedLeaderId::new(term, 0), index);
        s.blocking_append([
            E {
                log_id: id(0, 0),
                payload: EntryPayload::Membership(Membership::new(
                    vec![BTreeSet::from([1, 2, 3])],
                    (),
                )),
            },
            E {
                log_id: id(1, 1),
                payload: EntryPayload::Blank,
            },
        ])
        .await
        .unwrap();
        s.save_committed(Some(id(1, 1))).await.unwrap();
        let tail = Boundary::read(&dir).unwrap().end;
        fs::create_dir(dir.join("image.next")).unwrap();
        assert!(s
            .blocking_append([E {
                log_id: id(2, 2),
                payload: EntryPayload::Blank
            }])
            .await
            .is_err());
        assert!(s.read_committed().await.is_err());
        drop(s);
        assert!(fs::metadata(dir.join("entries")).unwrap().len() > tail);
        fs::remove_dir(dir.join("image.next")).unwrap();

        let (mut s, reopened) = LogStore::reopen_volume(&dir, &domain, 1, [1; 32]).unwrap();
        assert_eq!(identity, reopened);
        assert_eq!(s.get_log_state().await.unwrap().last_log_id, Some(id(1, 1)));
        s.blocking_append([E {
            log_id: id(3, 2),
            payload: EntryPayload::Blank,
        }])
        .await
        .unwrap();
        s.save_committed(Some(id(3, 2))).await.unwrap();
        assert_eq!(
            s.try_get_log_entries(2..).await.unwrap()[0].log_id,
            id(3, 2)
        );
        drop(s);

        let path = dir.join("entries");
        let mut log = OpenOptions::new().write(true).open(path).unwrap();
        log.seek(SeekFrom::Start(tail + 4)).unwrap();
        log.write_all(&[0; 32]).unwrap();
        log.sync_all().unwrap();
        assert!(LogStore::reopen_volume(&dir, &domain, 1, [1; 32]).is_err());
    }

    #[tokio::test]
    async fn truncate_only_the_uncommitted_suffix_and_fence_on_uncertain_io() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("voter");
        let domain = Domain {
            pool: [1; 16],
            dataset: [2; 16],
            root: [3; 32],
            filesystem: false,
            volume_bytes: 0,
            peer_cache_slots: None,
            peer_disk_slots: None,
            disk_surrender: false,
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
