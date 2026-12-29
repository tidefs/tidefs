// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! CommitGroupSync: fsync, fdatasync, and syncfs entry points.
//!
//! `CommitGroupSync` provides the durability barrier for individual inode fsync
//! and filesystem-wide syncfs. It blocks until the transaction group
//! containing the inode's dirty data has been committed and the journal
//! record is durable.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex};

use crate::types::{CommitGroupError, CommitGroupId};

// ---------------------------------------------------------------------------
// SyncBarrier
// ---------------------------------------------------------------------------

/// One completion cell per observed obligation, shared by every waiter.
#[derive(Clone, Debug)]
pub struct SyncBarrier {
    inner: Arc<(Mutex<Option<bool>>, Condvar)>,
}

impl SyncBarrier {
    fn new() -> Self {
        Self { inner: Arc::new((Mutex::new(None), Condvar::new())) }
    }

    /// Observe termination without consuming the registration. A failed
    /// obligation is terminal too; only `wait` distinguishes the result.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.inner.0.lock().unwrap().is_some()
    }

    /// Wait for this registration, including an explicit rollback error.
    ///
    /// # Errors
    /// Returns an I/O error for a discarded or fenced image.
    pub fn wait(&self) -> Result<(), CommitGroupError> {
        let (lock, wake) = &*self.inner;
        let mut outcome = lock.lock().unwrap();
        while outcome.is_none() {
            outcome = wake.wait(outcome).unwrap();
        }
        if *outcome == Some(true) { Ok(()) } else { Err(CommitGroupError::Io(std::io::ErrorKind::Other)) }
    }

    fn finish(self, success: bool) {
        let (lock, wake) = &*self.inner;
        *lock.lock().unwrap() = Some(success);
        wake.notify_all();
    }
}

/// No waiter objects on the write path. The row word records the first
/// registration, not the most recent rewrite. Only callers of the wait
/// API need completion cells. Equal frontiers share one cell.
#[derive(Debug, Default)]
struct Obligations {
    inodes: BTreeMap<u64, u64>,
    observed: Option<Box<Observers>>,
}

#[derive(Debug, Default)]
struct Observers {
    file: BTreeMap<u64, SyncBarrier>,
    mount: BTreeMap<u64, SyncBarrier>,
}

impl Observers {
    fn fail_mount(&mut self) {
        for wait in std::mem::take(&mut self.mount).into_values() { wait.finish(false); }
    }
}

impl Obligations {
    fn observers(&mut self) -> &mut Observers { self.observed.get_or_insert_with(Default::default) }

    /// The minimum admission rank among moved keys decides whether
    /// *any* of them precedes each mount observation. Only those waits
    /// can depend on the successor. Do not copy a key list per waiter.
    fn detach(&mut self, ids: &[u64]) -> Self {
        let mut next = Self::default();
        let mut first = u64::MAX;
        for id in ids {
            let rank = self.inodes.remove(id).expect("validated row");
            first = first.min(rank);
            next.inodes.insert(*id, rank);
        }
        if let Some(obs) = &mut self.observed {
            for id in ids {
                if let Some(wait) = obs.file.remove(id) { next.observers().file.insert(*id, wait); }
            }
            if let Some((&last, _)) = obs.mount.last_key_value() {
                if last >= first {
                    let moved = if obs.mount.first_key_value().is_some_and(|(&rank, _)| rank >= first) {
                        std::mem::take(&mut obs.mount)
                    } else { obs.mount.split_off(&first) };
                    next.observers().mount = moved;
                }
            }
        }
        next
    }

    fn fail(self) {
        if let Some(mut obs) = self.observed {
            obs.fail_mount();
            for wait in obs.file.into_values() { wait.finish(false); }
        }
    }
}

/// A shared coordination point for commit group and sync notification.
#[derive(Clone, Debug, Default)]
pub struct SyncGate {
    inner: Arc<Mutex<SyncGateInner>>,
}

#[derive(Debug, Default)]
struct SyncGateInner {
    durable_commit_group: CommitGroupId,
    // Only the live cuts and outstanding waits are retained. Clean inodes
    // do not occupy a slot, nor do commits accumulate until the next sync.
    open: BTreeMap<CommitGroupId, Obligations>,
    // Order only new dirty keys, not requests. A saturated clock disables
    // splitting until the outstanding groups retire together.
    admitted: u64,
    awaiting_sync: Vec<SyncBarrier>,
    fenced: bool,
}

impl SyncGateInner {
    fn capture_inode(&mut self, ino: u64) -> Option<SyncBarrier> {
        if self.fenced {
            let failed = SyncBarrier::new();
            failed.clone().finish(false);
            return Some(failed);
        }
        let group = self.open.values_mut().rev().find(|group| group.inodes.contains_key(&ino))?;
        Some(group.observers().file.entry(ino).or_insert_with(SyncBarrier::new).clone())
    }

    fn capture_mount(&mut self) -> SyncBarrier {
        if self.fenced {
            let failed = SyncBarrier::new();
            failed.clone().finish(false);
            return failed;
        }
        if let Some(group) = self.open.last_entry() {
            return group.into_mut().observers().mount.entry(self.admitted).or_insert_with(SyncBarrier::new).clone();
        }
        // Every selected group awaits the same next carrier sync.
        if let Some(wait) = self.awaiting_sync.last() { return wait.clone(); }
        let wait = SyncBarrier::new();
        self.awaiting_sync.push(wait.clone());
        wait
    }
}

impl SyncGate {
    /// Create a new sync gate.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a sync gate whose durable pointer starts at the commit group
    /// selected by recovery.
    #[must_use]
    pub fn with_durable_commit_group(durable_commit_group: CommitGroupId) -> Self {
        Self {
            inner: Arc::new(Mutex::new(SyncGateInner {
                durable_commit_group,
                ..SyncGateInner::default()
            })),
        }
    }

    /// Return the highest durable (committed + synced) commit_group id.
    #[must_use]
    pub fn durable_commit_group(&self) -> CommitGroupId {
        self.inner.lock().unwrap().durable_commit_group
    }

    /// Metadata-only edits still belong to a filesystem-wide fence.
    pub fn register_group(&self, id: CommitGroupId) {
        let mut inner = self.inner.lock().unwrap();
        if !inner.fenced { inner.open.entry(id).or_default(); }
    }

    /// Repeated edits to the same open version preserve its waiters.
    pub fn register_dirty(&self, ino: u64, id: CommitGroupId) {
        let mut inner = self.inner.lock().unwrap();
        if inner.fenced { return; }
        let SyncGateInner { open, admitted, .. } = &mut *inner;
        open.entry(id).or_default().inodes.entry(ino).or_insert_with(|| {
            *admitted = admitted.saturating_add(1);
            *admitted
        });
    }

    fn movable(inner: &SyncGateInner, ids: &[u64], from: CommitGroupId, to: CommitGroupId) -> bool {
        if ids.is_empty() || inner.fenced || inner.admitted == u64::MAX || from.0.checked_add(1) != Some(to.0)
            || from < inner.durable_commit_group || inner.open.contains_key(&to)
        { return false; }
        let Some(group) = inner.open.get(&from) else { return false; };
        ids.windows(2).all(|pair| pair[0] < pair[1]) && ids.iter().all(|id| group.inodes.contains_key(id))
    }

    /// Validate before offering physical work. The filesystem owner excludes
    /// registration and completion until the corresponding move or refusal.
    #[must_use]
    pub fn can_defer_dirty(&self, ids: &[u64], from: CommitGroupId, to: CommitGroupId) -> bool {
        Self::movable(&self.inner.lock().unwrap(), ids, from, to)
    }

    /// Retarget the exact open rows and the waits that still cover them.
    pub fn defer_dirty(&self, ids: &[u64], from: CommitGroupId, to: CommitGroupId) -> bool {
        let mut inner = self.inner.lock().unwrap();
        if !Self::movable(&inner, ids, from, to) { return false; }
        let next = inner.open.get_mut(&from).expect("validated cut").detach(ids);
        inner.open.insert(to, next);
        true
    }

    /// Commit releases only this exact set. The global waiter remains
    /// pending until the caller confirms the member sync.
    pub fn notify_committed(&self, id: CommitGroupId) {
        let mut inner = self.inner.lock().unwrap();
        if inner.fenced { return; }
        // The serialized publisher never installs across an unresolved
        // predecessor. A malformed completion must not release a newer
        // frontier that also owes that predecessor.
        if inner.open.first_key_value().is_some_and(|(first, _)| *first < id) { return; }
        if let Some(obs) = inner.open.remove(&id).and_then(|rows| rows.observed) {
            for wait in obs.file.into_values() { wait.finish(true); }
            inner.awaiting_sync.extend(obs.mount.into_values());
        }
        if inner.open.is_empty() { inner.admitted = 0; }
        inner.durable_commit_group = inner.durable_commit_group.max(id);
    }

    /// Confirm only completed roots, never the active successor.
    pub fn notify_synced(&self) {
        let mut inner = self.inner.lock().unwrap();
        if inner.fenced { return; }
        for barrier in inner.awaiting_sync.drain(..) { barrier.finish(true); }
    }

    /// A refused, retained edit is not a rollback. Use this only when
    /// discarding the accepted image, before reusing its numeric tag.
    pub fn abort_group(&self, id: CommitGroupId) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(rows) = inner.open.remove(&id) {
            rows.fail();
            if inner.open.is_empty() { inner.admitted = 0; }
            // Every later frontier included this discarded predecessor.
            // A fresh registration after rollback observes a new image.
            for (_, dependent) in inner.open.range_mut(id..) {
                if let Some(obs) = &mut dependent.observed { obs.fail_mount(); }
            }
        }
    }

    /// A lost publication invalidates all unresolved obligations of this import.
    pub fn fence(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.fenced = true;
        for rows in std::mem::take(&mut inner.open).into_values() { rows.fail(); }
        for barrier in inner.awaiting_sync.drain(..) { barrier.finish(false); }
    }

    /// Join exactly the frontier present at registration, even if a later
    /// checkpoint splits it. Waiters for the same frontier share one cell.
    pub fn prepare_syncfs(&self) -> SyncBarrier {
        self.inner.lock().unwrap().capture_mount()
    }

}

// ---------------------------------------------------------------------------
// CommitGroupSync
// ---------------------------------------------------------------------------

/// Durability coordinator: fsync(ino) and syncfs().
///
/// `CommitGroupSync` uses a `SyncGate` to coordinate between the commit path
/// (which calls `notify_committed`) and fsync/syncfs callers (which wait
/// on barriers).
#[derive(Clone, Debug)]
pub struct CommitGroupSync {
    gate: SyncGate,
}

impl CommitGroupSync {
    /// Create a new sync coordinator.
    #[must_use]
    pub fn new(gate: SyncGate) -> Self {
        Self { gate }
    }

    /// Return a reference to the underlying sync gate.
    #[must_use]
    pub fn gate(&self) -> &SyncGate {
        &self.gate
    }

    /// Block until all data for `ino` up through the currently accumulating
    /// commit_group has been committed (journal record written).
    ///
    /// This is `fsync(ino)` semantics: after return, a crash will not lose
    /// data or metadata for `ino`.
    ///
    /// # Errors
    ///
    /// Returns `CommitGroupError::Io` if the wait is interrupted.
    pub fn fsync(&self, ino: u64) -> Result<(), CommitGroupError> {
        let barrier = {
            let mut inner = self.gate.inner.lock().unwrap();
            if inner.fenced { return Err(CommitGroupError::Io(std::io::ErrorKind::Other)); }
            inner.capture_inode(ino)
        };
        barrier.map_or(Ok(()), |b| b.wait())
    }

    /// Block until all pending transactions have been committed *and*
    /// synced (journal records are durable).
    ///
    /// This is `syncfs()` semantics.
    ///
    /// # Errors
    ///
    /// Returns `CommitGroupError::Io` if the wait is interrupted.
    pub fn syncfs(&self) -> Result<(), CommitGroupError> {
        self.gate.prepare_syncfs().wait()
    }

    /// Block until `ino`'s data is durable, then also call syncfs.
    ///
    /// This is `fsync` + `syncfs` combined; used when the caller wants
    /// both guarantees.
    ///
    /// # Errors
    ///
    /// Returns `CommitGroupError::Io` if the wait is interrupted.
    pub fn fsync_and_syncfs(&self, ino: u64) -> Result<(), CommitGroupError> {
        let (file, mount) = {
            let mut inner = self.gate.inner.lock().unwrap();
            (inner.capture_inode(ino), inner.capture_mount())
        };
        if let Some(file) = file { file.wait()?; }
        mount.wait()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn rollback_and_reuse_cannot_acknowledge_discarded_bytes() {
        let gate = SyncGate::new();
        let id = CommitGroupId(1);
        gate.register_dirty(1, id);
        let inode = gate.inner.lock().unwrap().capture_inode(1).unwrap();
        let mount = gate.prepare_syncfs();
        gate.abort_group(id);
        gate.register_dirty(1, id);
        gate.notify_committed(id);
        gate.notify_synced();
        assert!(inode.wait().is_err());
        assert!(mount.wait().is_err());
        gate.fence();
        assert!(gate.prepare_syncfs().wait().is_err());
    }

    #[test]
    fn two_selections_keep_the_oldest_file_and_global_waits_together() {
        let gate = SyncGate::new();
        let [first, second, third] = [1, 2, 3].map(CommitGroupId);
        for id in [9, 7, 8] { gate.register_dirty(id, first); }
        let [old, middle, ready] = [9, 7, 8].map(|id| gate.inner.lock().unwrap().capture_inode(id).unwrap());
        let mount = gate.prepare_syncfs();
        assert!(gate.defer_dirty(&[7, 9], first, second));
        gate.notify_committed(first);
        gate.notify_synced();
        assert!(ready.is_finished() && !middle.is_finished() && !old.is_finished() && !mount.is_finished());
        let peer = gate.prepare_syncfs();
        gate.register_dirty(9, second);
        assert!(gate.defer_dirty(&[9], second, third));
        gate.notify_committed(second);
        gate.notify_synced();
        assert!(middle.is_finished() && !old.is_finished() && !mount.is_finished() && !peer.is_finished());
        gate.notify_committed(third);
        assert!(old.is_finished() && !mount.is_finished());
        gate.notify_synced();
        for wait in [old, middle, ready, mount, peer] {
            assert!(wait.is_finished());
            wait.wait().unwrap();
        }
    }

    #[test]
    fn mount_wait_never_follows_a_new_peer_past_its_last_dependency() {
        for abort in [false, true] {
            let gate = SyncGate::new();
            let [first, second, third] = [1, 2, 3].map(CommitGroupId);
            gate.register_dirty(30, first);
            gate.register_dirty(10, first);
            let original = gate.prepare_syncfs();
            assert!(gate.defer_dirty(&[30], first, second));
            gate.notify_committed(first);
            gate.notify_synced();
            assert!(!original.is_finished());
            gate.register_dirty(20, second);
            let later = gate.prepare_syncfs();
            gate.register_dirty(30, second);
            assert!(gate.defer_dirty(&[20], second, third));
            gate.notify_committed(second);
            assert!(!original.is_finished());
            if abort { gate.abort_group(third); }
            gate.notify_synced();
            assert!(original.is_finished());
            original.wait().unwrap();
            assert_eq!(later.is_finished(), abort);
            if !abort { gate.notify_committed(third); gate.notify_synced(); }
            assert!(later.is_finished());
            assert_eq!(later.wait().is_err(), abort);
        }
    }

    #[test]
    fn ready_set_does_not_notify_or_replace_pending_inode_waiter() {
        let first = CommitGroupId(1);
        let gate = SyncGate::with_durable_commit_group(first);
        let last = CommitGroupId(2);
        gate.register_dirty(7, first);
        gate.register_dirty(8, first);
        let waiter = |ino| gate.inner.lock().unwrap().capture_inode(ino).unwrap();
        let early = waiter(7);
        let late = waiter(8);
        assert!(!gate.defer_dirty(&[8], first, CommitGroupId(4)));
        let before = gate.prepare_syncfs();
        assert!(gate.defer_dirty(&[8], first, last));
        assert!(!gate.defer_dirty(&[8], first, last));
        let global = gate.prepare_syncfs();
        let peer = gate.prepare_syncfs();
        gate.register_dirty(8, last);
        gate.register_dirty(7, last);
        let next = waiter(7);
        gate.notify_committed(first);
        gate.notify_synced();
        assert_eq!(*global.inner.0.lock().unwrap(), None);
        assert_eq!(*next.inner.0.lock().unwrap(), None);
        assert_eq!(*early.inner.0.lock().unwrap(), Some(true));
        assert_eq!(*late.inner.0.lock().unwrap(), None);
        assert!(!gate.defer_dirty(&[7], first, last));
        gate.notify_committed(last);
        assert_eq!(*late.inner.0.lock().unwrap(), Some(true));
        gate.notify_synced();
        assert_eq!(*before.inner.0.lock().unwrap(), Some(true));
        assert_eq!(*peer.inner.0.lock().unwrap(), Some(true));
        assert_eq!(*global.inner.0.lock().unwrap(), Some(true));
    }

    #[test]
    fn fsync_no_dirty_data_returns_immediately() {
        let gate = SyncGate::new();
        let sync = CommitGroupSync::new(gate);
        assert!(sync.fsync(42).is_ok());
    }

    #[test]
    fn fsync_blocks_until_notified() {
        let gate = SyncGate::new();
        let sync = CommitGroupSync::new(gate.clone());

        gate.register_dirty(1, CommitGroupId(1));

        let handle = thread::spawn(move || {
            sync.fsync(1).unwrap();
        });

        // Give the thread a moment to block.
        thread::sleep(std::time::Duration::from_millis(50));

        gate.notify_committed(CommitGroupId(1));

        handle.join().unwrap();
    }

    #[test]
    fn syncfs_blocks_until_notified() {
        let gate = SyncGate::new();
        let sync = CommitGroupSync::new(gate.clone());

        let handle = thread::spawn(move || {
            sync.syncfs().unwrap();
        });

        thread::sleep(std::time::Duration::from_millis(50));

        gate.notify_synced();

        handle.join().unwrap();
    }

    #[test]
    fn durable_commit_group_advances() {
        let gate = SyncGate::new();
        assert_eq!(gate.durable_commit_group(), CommitGroupId(0));
        gate.notify_committed(CommitGroupId(1));
        assert_eq!(gate.durable_commit_group(), CommitGroupId(1));
        gate.notify_committed(CommitGroupId(5));
        assert_eq!(gate.durable_commit_group(), CommitGroupId(5));
    }

    #[test]
    fn recovered_durable_commit_group_is_the_initial_floor() {
        let gate = SyncGate::with_durable_commit_group(CommitGroupId(9));
        assert_eq!(gate.durable_commit_group(), CommitGroupId(9));
        gate.notify_committed(CommitGroupId(4));
        assert_eq!(gate.durable_commit_group(), CommitGroupId(9));
        gate.notify_committed(CommitGroupId(10));
        assert_eq!(gate.durable_commit_group(), CommitGroupId(10));
    }

    #[test]
    fn durable_commit_group_does_not_regress() {
        let gate = SyncGate::new();
        gate.notify_committed(CommitGroupId(10));
        gate.notify_committed(CommitGroupId(3));
        assert_eq!(gate.durable_commit_group(), CommitGroupId(10));
    }

    #[test]
    fn fsync_and_syncfs_combined() {
        let gate = SyncGate::new();
        let sync = CommitGroupSync::new(gate.clone());

        gate.register_dirty(7, CommitGroupId(2));

        let handle = thread::spawn(move || {
            sync.fsync_and_syncfs(7).unwrap();
        });

        thread::sleep(std::time::Duration::from_millis(50));

        gate.notify_committed(CommitGroupId(2));
        // After notify_committed, fsync proceeds; syncfs needs notify_synced
        thread::sleep(std::time::Duration::from_millis(50));
        gate.notify_synced();

        handle.join().unwrap();
    }

    #[test]
    fn multiple_inode_fsync() {
        let gate = SyncGate::new();
        gate.register_dirty(1, CommitGroupId(1));
        gate.register_dirty(2, CommitGroupId(1));
        gate.register_dirty(3, CommitGroupId(2));

        let sync1 = CommitGroupSync::new(gate.clone());
        let sync2 = CommitGroupSync::new(gate.clone());
        let sync3 = CommitGroupSync::new(gate.clone());

        let h1 = thread::spawn(move || sync1.fsync(1).unwrap());
        let h2 = thread::spawn(move || sync2.fsync(2).unwrap());
        let h3 = thread::spawn(move || sync3.fsync(3).unwrap());

        thread::sleep(std::time::Duration::from_millis(50));
        gate.notify_committed(CommitGroupId(1));
        // ino 1 and 2 should unblock, ino 3 still waits
        h1.join().unwrap();
        h2.join().unwrap();

        thread::sleep(std::time::Duration::from_millis(50));
        gate.notify_committed(CommitGroupId(2));
        h3.join().unwrap();
    }
}
