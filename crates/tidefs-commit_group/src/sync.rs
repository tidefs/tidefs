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

/// The inode obligation ends at verified commit. A global wait also
/// needs the carrier sync covering that commit. Re-dirtying a selecting
/// inode creates another row in the open group, never another waiter slot
/// in place of its selecting predecessor.
#[derive(Debug, Default)]
struct Obligations {
    inodes: BTreeMap<u64, Option<SyncBarrier>>,
    global: Option<SyncBarrier>,
}

impl Obligations {
    fn resolve_inodes(&mut self, success: bool) {
        for barrier in std::mem::take(&mut self.inodes).into_values().flatten() {
            barrier.finish(success);
        }
    }

    fn resolve(self, success: bool) {
        if let Some(barrier) = self.global { barrier.finish(success); }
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
    committed: Option<SyncBarrier>,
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
        let slot = self.open.values_mut().rev().find_map(|group| group.inodes.get_mut(&ino))?;
        Some(slot.get_or_insert_with(SyncBarrier::new).clone())
    }

    fn capture_mount(&mut self) -> SyncBarrier {
        if self.fenced {
            let failed = SyncBarrier::new();
            failed.clone().finish(false);
            return failed;
        }
        let slot = match self.open.last_entry() {
            Some(group) => &mut group.into_mut().global,
            None => &mut self.committed,
        };
        slot.get_or_insert_with(SyncBarrier::new).clone()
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
        if !inner.fenced { inner.open.entry(id).or_default().inodes.entry(ino).or_default(); }
    }

    fn movable(inner: &SyncGateInner, ids: &[u64], from: CommitGroupId, to: CommitGroupId) -> bool {
        if ids.is_empty() || inner.fenced || from.0.checked_add(1) != Some(to.0)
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

    /// Retarget the exact open rows and all waits covering the unsplit set.
    /// A pre-existing global wait includes every deferred dirty inode.
    pub fn defer_dirty(&self, ids: &[u64], from: CommitGroupId, to: CommitGroupId) -> bool {
        let mut inner = self.inner.lock().unwrap();
        if !Self::movable(&inner, ids, from, to) { return false; }
        let group = inner.open.get_mut(&from).expect("validated cut");
        let mut next = Obligations { global: group.global.take(), ..Obligations::default() };
        for id in ids {
            let barrier = group.inodes.remove(id).expect("validated row");
            next.inodes.insert(*id, barrier);
        }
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
        if let Some(mut rows) = inner.open.remove(&id) {
            rows.resolve_inodes(true);
            if let Some(barrier) = rows.global.take() {
                // More than one commit can precede one final sync.
                inner.awaiting_sync.push(barrier);
            }
        }
        inner.durable_commit_group = inner.durable_commit_group.max(id);
    }

    /// Confirm only completed roots, never the active successor.
    pub fn notify_synced(&self) {
        let mut inner = self.inner.lock().unwrap();
        if inner.fenced { return; }
        if let Some(barrier) = inner.committed.take() { barrier.finish(true); }
        for barrier in inner.awaiting_sync.drain(..) { barrier.finish(true); }
    }

    /// A refused, retained edit is not a rollback. Use this only when
    /// discarding the accepted image, before reusing its numeric tag.
    pub fn abort_group(&self, id: CommitGroupId) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(mut rows) = inner.open.remove(&id) {
            rows.resolve_inodes(false);
            rows.resolve(false);
            // Every later frontier included this discarded predecessor.
            // A fresh registration after rollback observes a new image.
            for (_, dependent) in inner.open.range_mut(id..) {
                if let Some(barrier) = dependent.global.take() { barrier.finish(false); }
            }
        }
    }

    /// A lost publication invalidates all unresolved obligations of this import.
    pub fn fence(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.fenced = true;
        for mut rows in std::mem::take(&mut inner.open).into_values() {
            rows.resolve_inodes(false);
            rows.resolve(false);
        }
        if let Some(barrier) = inner.committed.take() { barrier.finish(false); }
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
    fn ready_prefix_does_not_notify_or_replace_pending_inode_waiter() {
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
