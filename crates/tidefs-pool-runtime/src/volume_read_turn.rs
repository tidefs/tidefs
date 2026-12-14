// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One reusable plan per import, with no raw pin between requests.
use super::*;
use std::ops::Range;
use tidefs_local_object_store::pool::ParkedMirrorRead;

pub(super) type RepeatPath = (u64, usize, Box<ResolvedVolumeLeaves<ObservedMirrorMapNode>>);

pub(super) struct Repeat {
    handle: u64,
    root: DatasetRootRef,
    path: RepeatPath,
    slice: Range<usize>,
    allocation: ParkedMirrorRead,
}

// A slot in Reading cannot be replaced by a cold reader or offered by
// another file operation. Closing revokes admission, never an active pin.
#[derive(Default)]
pub(super) enum Slot {
    #[default]
    Empty,
    Parked(Repeat),
    Offered(Repeat),
    Reading { open: bool },
}

impl fmt::Debug for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "empty",
            Self::Parked(_) => "parked",
            Self::Offered(_) => "offered",
            Self::Reading { .. } => "reading",
        })
    }
}

// FileTurnRead.waiter. Only a matching parked read can arm, under the
// slot lock. Keep the registration through an early wake, until drop.
const IDLE: u8 = 0;
const ARMED: u8 = 1;
const SIGNALLED: u8 = 2;

struct Waiting<'a>(&'a ActiveVolumeExports);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.repeat_waiter.store(IDLE, Ordering::Release);
    }
}

impl<'a> Waiting<'a> {
    fn wait(&self) -> Option<std::sync::MutexGuard<'a, Slot>> {
        let slot = self.0.repeat.lock().ok()?;
        let (slot, _) = self.0.repeat_changed.wait_timeout_while(
            slot, Duration::from_millis(500), |slot| {
                matches!(slot, Slot::Parked(_)) && self.0.repeat_waiter.load(Ordering::Acquire) == ARMED
            },
        ).ok()?;
        Some(slot)
    }
}

/// Shared by the mounted owner's handles. No lease or read authority.
#[derive(Clone)]
pub struct MountedReadWake(Arc<ActiveVolumeExports>);

impl MountedReadWake {
    /// Notify after unlocking so a reader that loses the offer can take
    /// the owner. Never take the slot lock on an uncontended release.
    pub fn owner_released(&self) {
        if self.0.repeat_waiter.load(Ordering::Acquire) == ARMED {
            if let Ok(_slot) = self.0.repeat.lock() {
                self.0.signal_waiter();
            }
        }
    }
}

impl ActiveVolumeExports {
    // Both signal sources synchronize with the condition wait on repeat.
    fn signal_waiter(&self) {
        if self.repeat_waiter.load(Ordering::Relaxed) == ARMED
            && self.repeat_waiter.compare_exchange(ARMED, SIGNALLED, Ordering::Release, Ordering::Relaxed).is_ok()
        {
            self.repeat_changed.notify_one();
        }
    }

    pub(super) fn discard_repeat(&self, id: DatasetId) {
        let mut slot = self.repeat.lock().unwrap();
        if matches!(&*slot, Slot::Parked(plan) | Slot::Offered(plan) if plan.root.dataset_id == id) {
            *slot = Slot::Empty;
        }
    }
}

/// Held only under the mounted owner, never across checkpoint admission.
#[must_use]
pub struct MountedFileTurn(Arc<ActiveVolumeExports>);

impl Drop for MountedFileTurn {
    fn drop(&mut self) {
        let mut slot = self.0.repeat.lock().unwrap();
        *slot = match std::mem::take(&mut *slot) {
            Slot::Offered(plan) => Slot::Parked(plan),
            Slot::Reading { .. } => Slot::Reading { open: false },
            state => state,
        };
    }
}

impl PoolRuntime {
    pub fn mounted_read_wake(&self) -> MountedReadWake {
        MountedReadWake(Arc::clone(&self.active_volume_exports))
    }

    fn can_repeat(&self, plan: &Repeat) -> bool {
        self.root.replicated_volume.is_none() && self.external_mutation_deadline.is_none()
            && self.pending_metadata.is_none() && !self.publication_requires_reopen()
            && self.dataset_root(plan.root.dataset_id) == Some(&plan.root)
            && !self.mounted_mirror_near_scan_limit()
            && plan.allocation.is_current(&self.pool)
            && plan.path.2.is_current(|node| node.is_current(&self.pool))
    }

    /// A file-only action cannot change the exported volume. Check the
    /// exact physical slots before allowing concurrent positioned reads.
    pub fn offer_mounted_volume_read(&self) -> Option<MountedFileTurn> {
        // Serialize with registration. No admission holds this mutex
        // across owner acquisition or member I/O.
        let mut slot = self.active_volume_exports.repeat.lock().ok()?;
        if !matches!(*slot, Slot::Parked(_)) { return None; }
        let Slot::Parked(plan) = std::mem::take(&mut *slot) else { unreachable!() };
        if !self.can_repeat(&plan) { return None; }
        *slot = Slot::Offered(plan);
        self.active_volume_exports.signal_waiter();
        Some(MountedFileTurn(Arc::clone(&self.active_volume_exports)))
    }
}

/// A miss returns the owner for a cold walk. A failed verification must
/// go straight to the guarded reader, not a second speculative walk.
pub enum MountedVolumeRead<G> {
    Miss(G),
    Guarded,
    Complete(Vec<u8>),
}

impl PoolVolume {
    pub(super) fn park_after_read(
        &self, plan: Box<PreparedMirrorPayloadRead>, path: RepeatPath, slice: Range<usize>,
    ) -> Result<Option<Vec<u8>>> {
        let Some((mut bytes, allocation)) = plan.read_and_park() else { return Ok(None); };
        retain_volume_slice(&mut bytes, &slice)?;
        if let Some(export) = &self.export_pin {
            let mut slot = export.owner.repeat.lock().unwrap();
            if matches!(*slot, Slot::Empty | Slot::Parked(_)) {
                *slot = Slot::Parked(Repeat {
                    handle: self.read_pin.id, root: self.committed_reference, path, slice, allocation,
                });
            }
        }
        Ok(Some(bytes))
    }

    /// Take an open file offer without the owner. Between file operations,
    /// the reader can instead validate and pin for just this request.
    pub fn read_mounted_repeat<G: AsRef<PoolRuntime>>(
        &self, start_block: u64, block_count: u64,
        try_acquire: impl FnOnce() -> Option<G>, acquire: impl Fn() -> G,
    ) -> MountedVolumeRead<G> {
        use MountedVolumeRead::*;
        let Some(export) = self.export_pin.as_ref() else { return Miss(acquire()); };
        let repeat = &export.owner.repeat;
        let matches = |plan: &Repeat| {
            let Ok((offset, len)) = self.read_bounds(start_block, block_count) else { return false; };
            let chunk = (offset / VOLUME_CHUNK_SIZE) as u64;
            self.read_pin.id == plan.handle && self.committed_reference == plan.root
                && chunk == plan.path.0 && offset % VOLUME_CHUNK_SIZE == plan.path.1
                && len == plan.slice.len() && !self.dirty_ranges.contains_key(&chunk)
        };
        // Register before trying the owner, but never hold the slot
        // across that attempt. On wake inspect the live offer, not the
        // plan we saw before sleeping. Do not join the wait a second time.
        let mut slot = repeat.lock().ok();
        let mut guard = None;
        if matches!(slot.as_deref(), Some(Slot::Parked(plan)) if matches(plan))
            && export.owner.repeat_waiter.compare_exchange(IDLE, ARMED, Ordering::AcqRel, Ordering::Relaxed).is_ok()
        {
            let waiting = Waiting(&export.owner);
            drop(slot.take());
            guard = try_acquire();
            if guard.is_none() {
                slot = waiting.wait();
            }
        }
        let (mut slot, guard) = match slot {
            Some(locked) if matches!(*locked, Slot::Offered(_)) => (locked, None),
            other => {
                drop(other);
                let owner = guard.unwrap_or_else(&acquire);
                let Ok(locked) = repeat.try_lock() else { return Miss(owner); };
                (locked, Some(owner))
            }
        };
        let open = guard.is_none();
        let mut plan = match std::mem::take(&mut *slot) {
            Slot::Offered(plan) if open && matches(&plan) => plan,
            Slot::Parked(plan) if !open && matches(&plan) => plan,
            other => {
                *slot = other;
                drop(slot);
                return Miss(guard.unwrap_or_else(acquire));
            }
        };
        if let Some(owner) = guard.as_ref() {
            let runtime = owner.as_ref();
            if !Arc::ptr_eq(&runtime.active_volume_exports, &export.owner) || !runtime.can_repeat(&plan) {
                return Miss(guard.unwrap());
            }
        }
        let Some(pinned) = plan.allocation.resume() else {
            drop(slot);
            return Miss(guard.unwrap_or_else(acquire));
        };
        *slot = Slot::Reading { open };
        drop(slot);
        drop(guard);
        let result = plan.path.2.is_current(|node| pinned.verifies_map_node(node))
            .then(move || pinned.read_and_park()).flatten();
        // Both leases are parked or dropped before taking the lock again.
        let mut slot = export.owner.repeat.lock().unwrap();
        let open = matches!(std::mem::take(&mut *slot), Slot::Reading { open: true });
        let Some((mut bytes, parked)) = result else { return Guarded; };
        plan.allocation = parked;
        let slice = plan.slice.clone();
        *slot = if open { Slot::Offered(plan) } else { Slot::Parked(plan) };
        drop(slot);
        if retain_volume_slice(&mut bytes, &slice).is_err() { return Guarded; }
        Complete(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use volume_ranges::BLOCK;
    use MountedVolumeRead::*;

    struct Owner<'a>(&'a PoolRuntime);

    impl AsRef<PoolRuntime> for Owner<'_> {
        fn as_ref(&self) -> &PoolRuntime { self.0 }
    }

    fn offered_only() -> Owner<'static> {
        panic!("a verified offer must not wait for the owner");
    }

    fn prime(pool: &PoolRuntime, volume: &PoolVolume) {
        let read = volume.prepare_volume_map_read(pool, 1, 1, false).unwrap().unwrap()
            .read().unwrap().finish(pool, false).unwrap().unwrap();
        let LocalExportBlockRead::Detached(plan) = read else { panic!("expected a pinned read"); };
        assert_eq!(plan.read().unwrap().unwrap(), [4; BLOCK]);
        assert!(matches!(*pool.active_volume_exports.repeat.lock().unwrap(), Slot::Parked(_)));
    }

    #[test]
    fn file_turn_rechecks_both_maps_and_refuses_a_dirty_or_relocated_leaf() {
        use std::io::{Read, Seek, SeekFrom, Write};
        let dir = tempfile::tempdir().unwrap();
        let images = [dir.path().join("a"), dir.path().join("b")];
        for image in &images {
            OpenOptions::new().create_new(true).write(true).open(image).unwrap()
                .set_len(32 << 20).unwrap();
        }
        let mut pool = PoolRuntime::open_block_devices(
            dir.path(), &images, "tank", PoolRedundancyPolicy::Replicated { copies: 2 },
            &StoreOptions::default(),
        ).unwrap();
        pool.create_volume("vol", DatasetId::from_bytes([6; 16]), 1 << 40,
            Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let mut volume = pool.open_volume_export("vol").unwrap();
        volume.write_blocks(&pool, 0, &[[3; BLOCK], [4; BLOCK]].concat()).unwrap();
        volume.flush(&mut pool).unwrap();
        prime(&pool, &volume);
        let turn = pool.offer_mounted_volume_read().unwrap();
        assert!(matches!(volume.read_mounted_repeat(0, 1, || Some(Owner(&pool)), || Owner(&pool)), Miss(_)));
        assert!(matches!(volume.read_mounted_repeat(1, 2, || Some(Owner(&pool)), || Owner(&pool)), Miss(_)));
        for _ in 0..2 {
            assert!(matches!(volume.read_mounted_repeat(1, 1, || None, offered_only), Complete(data) if data == [4; BLOCK]));
        }
        drop(turn);
        // Drop the owner with both pins in hand, but no open offer.
        struct Checked<'a>(&'a PoolRuntime);
        impl AsRef<PoolRuntime> for Checked<'_> {
            fn as_ref(&self) -> &PoolRuntime { self.0 }
        }
        impl Drop for Checked<'_> {
            fn drop(&mut self) {
                assert!(matches!(*self.0.active_volume_exports.repeat.try_lock().unwrap(), Slot::Reading { open: false }));
                assert!(self.0.offer_mounted_volume_read().is_none());
            }
        }
        for _ in 0..2 {
            let read = volume.read_mounted_repeat(1, 1, || Some(Checked(&pool)), || panic!("already acquired"));
            assert!(matches!(read, Complete(data) if data == [4; BLOCK]));
            assert!(matches!(*pool.active_volume_exports.repeat.lock().unwrap(), Slot::Parked(_)));
        }
        // A file offer between registration and sleep must not be lost.
        let registry = &pool.active_volume_exports;
        let mut turn = None;
        let read = volume.read_mounted_repeat(1, 1, || {
            assert_eq!(registry.repeat_waiter.load(Ordering::Acquire), ARMED);
            turn = Some(pool.offer_mounted_volume_read().unwrap());
            assert_eq!(registry.repeat_waiter.load(Ordering::Acquire), SIGNALLED);
            None
        }, offered_only);
        assert!(matches!(read, Complete(data) if data == [4; BLOCK]));
        drop(turn);
        // A withdrawn offer and an unlock without an offer both need a
        // fresh owner. A second contender cannot steal either wake.
        for withdraw in [false, true] {
            let read = volume.read_mounted_repeat(1, 1, || {
                if withdraw {
                    drop(pool.offer_mounted_volume_read().unwrap());
                } else {
                    pool.mounted_read_wake().owner_released();
                }
                assert_eq!(registry.repeat_waiter.load(Ordering::Acquire), SIGNALLED);
                let second = volume.read_mounted_repeat(1, 1, || panic!("waiter occupied"), || Owner(&pool));
                assert!(matches!(second, Complete(data) if data == [4; BLOCK]));
                assert_eq!(registry.repeat_waiter.load(Ordering::Acquire), SIGNALLED);
                None
            }, || {
                assert_eq!(registry.repeat_waiter.load(Ordering::Acquire), IDLE);
                Owner(&pool)
            });
            assert!(matches!(read, Complete(data) if data == [4; BLOCK]));
            assert_eq!(registry.repeat_waiter.load(Ordering::Acquire), IDLE);
        }
        // Both raw member slots must be free between requests.
        let map = volume.root.map_root.unwrap();
        let pin = || pool.pool().prepare_mirror_map_pair([Some((map.object_key, map.digest)), None]).unwrap();
        let a = pin().unwrap();
        let b = pin().unwrap();
        let turn = pool.offer_mounted_volume_read().unwrap();
        assert!(matches!(volume.read_mounted_repeat(1, 1, || Some(Owner(&pool)), || Owner(&pool)), Miss(_)));
        drop((turn, a, b));
        let offset = pool.pool().raw_primary_store().location_of(map.object_key).unwrap().payload_offset;
        let root = load_immutable_ref(pool.pool(), map).unwrap();
        for (path, offered) in images.iter().flat_map(|path| [(path, true), (path, false)]) {
            prime(&pool, &volume);
            let turn = offered.then(|| pool.offer_mounted_volume_read().unwrap());
            let mut image = OpenOptions::new().read(true).write(true).open(path).unwrap();
            image.seek(SeekFrom::Start(offset)).unwrap();
            let mut bytes = vec![0; root.len()];
            image.read_exact(&mut bytes).unwrap();
            assert_eq!(bytes, root);
            image.seek(SeekFrom::Start(offset)).unwrap();
            image.write_all(&[root[0] ^ 1]).unwrap();
            let read = volume.read_mounted_repeat(1, 1, || {
                assert!(!offered);
                Some(Owner(&pool))
            }, || panic!("unexpected second acquisition"));
            assert!(matches!(read, Guarded));
            image.seek(SeekFrom::Start(offset)).unwrap();
            image.write_all(&root[..1]).unwrap();
            drop(turn);
            assert!(pool.offer_mounted_volume_read().is_none());
        }
        prime(&pool, &volume);
        pool.pool_mut().put_with_receipt(DeviceIoClass::Data, map.object_key, &root).unwrap();
        assert!(matches!(volume.read_mounted_repeat(1, 1, || Some(Owner(&pool)), || Owner(&pool)), Miss(_)));
        assert!(pool.offer_mounted_volume_read().is_none());
        prime(&pool, &volume);
        volume.write_blocks(&pool, 1, &[6; BLOCK]).unwrap();
        assert!(matches!(volume.read_mounted_repeat(1, 1, || Some(Owner(&pool)), || Owner(&pool)), Miss(_)));
        let turn = pool.offer_mounted_volume_read().unwrap();
        assert!(matches!(volume.read_mounted_repeat(1, 1, || Some(Owner(&pool)), || Owner(&pool)), Miss(_)));
        drop(turn);
        volume.flush(&mut pool).unwrap();
        assert!(pool.offer_mounted_volume_read().is_none());
    }
}
