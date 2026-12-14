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

impl ActiveVolumeExports {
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
    /// A file-only action cannot change the exported volume. Check the
    /// exact physical slots before allowing concurrent positioned reads.
    pub fn offer_mounted_volume_read(&self) -> Option<MountedFileTurn> {
        let mut slot = self.active_volume_exports.repeat.try_lock().ok()?;
        if !matches!(*slot, Slot::Parked(_)) { return None; }
        let Slot::Parked(plan) = std::mem::take(&mut *slot) else { unreachable!() };
        if self.root.replicated_volume.is_some() || self.external_mutation_deadline.is_some()
            || self.pending_metadata.is_some() || self.publication_requires_reopen()
            || self.dataset_root(plan.root.dataset_id) != Some(&plan.root)
            || self.mounted_mirror_near_scan_limit()
            || !plan.allocation.is_current(&self.pool)
            || !plan.path.2.is_current(|node| node.is_current(&self.pool))
        {
            return None;
        }
        *slot = Slot::Offered(plan);
        Some(MountedFileTurn(Arc::clone(&self.active_volume_exports)))
    }
}

/// A failed speculative verification goes straight to the guarded reader,
/// not through a second speculative map walk.
pub enum MountedVolumeRead {
    Miss,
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

    /// Use the same exclusive export, with no dirty overlay on this leaf.
    /// A miss or refusal releases both pins before normal admission.
    pub fn read_during_file_turn(&self, start_block: u64, block_count: u64) -> MountedVolumeRead {
        use MountedVolumeRead::*;
        let Some(export) = self.export_pin.as_ref() else { return Miss; };
        let Ok(mut slot) = export.owner.repeat.try_lock() else { return Miss; };
        let Slot::Offered(plan) = &*slot else { return Miss; };
        let Ok((offset, len)) = self.read_bounds(start_block, block_count) else { return Miss; };
        let chunk = (offset / VOLUME_CHUNK_SIZE) as u64;
        if self.read_pin.id != plan.handle || self.committed_reference != plan.root
            || chunk != plan.path.0 || offset % VOLUME_CHUNK_SIZE != plan.path.1
            || len != plan.slice.len() || self.dirty_ranges.contains_key(&chunk)
        {
            return Miss;
        }
        let Slot::Offered(mut plan) = std::mem::take(&mut *slot) else { unreachable!() };
        let Some(pinned) = plan.allocation.resume() else { return Miss; };
        *slot = Slot::Reading { open: true };
        drop(slot);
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

    fn prime(pool: &PoolRuntime, volume: &PoolVolume) {
        let read = volume.prepare_volume_map_read(pool, 1, 1, false).unwrap().unwrap()
            .read().unwrap().finish(pool, false).unwrap().unwrap();
        let LocalExportBlockRead::Detached(plan) = read else { panic!("expected a pinned read"); };
        assert_eq!(plan.read().unwrap().unwrap(), [4; BLOCK]);
        assert!(matches!(volume.read_during_file_turn(1, 1), Miss));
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
        assert!(matches!(volume.read_during_file_turn(0, 1), Miss));
        assert!(matches!(volume.read_during_file_turn(1, 2), Miss));
        for _ in 0..2 {
            assert!(matches!(volume.read_during_file_turn(1, 1), Complete(data) if data == [4; BLOCK]));
        }
        drop(turn);
        assert!(matches!(volume.read_during_file_turn(1, 1), Miss));
        // Both raw member slots must be free between requests.
        let map = volume.root.map_root.unwrap();
        let pin = || pool.pool().prepare_mirror_map_pair([Some((map.object_key, map.digest)), None]).unwrap();
        let a = pin().unwrap();
        let b = pin().unwrap();
        let turn = pool.offer_mounted_volume_read().unwrap();
        assert!(matches!(volume.read_during_file_turn(1, 1), Miss));
        drop((turn, a, b));
        let offset = pool.pool().raw_primary_store().location_of(map.object_key).unwrap().payload_offset;
        let root = load_immutable_ref(pool.pool(), map).unwrap();
        for path in &images {
            prime(&pool, &volume);
            let turn = pool.offer_mounted_volume_read().unwrap();
            let mut image = OpenOptions::new().read(true).write(true).open(path).unwrap();
            image.seek(SeekFrom::Start(offset)).unwrap();
            let mut bytes = vec![0; root.len()];
            image.read_exact(&mut bytes).unwrap();
            assert_eq!(bytes, root);
            image.seek(SeekFrom::Start(offset)).unwrap();
            image.write_all(&[root[0] ^ 1]).unwrap();
            assert!(matches!(volume.read_during_file_turn(1, 1), Guarded));
            image.seek(SeekFrom::Start(offset)).unwrap();
            image.write_all(&root[..1]).unwrap();
            drop(turn);
            assert!(pool.offer_mounted_volume_read().is_none());
        }
        prime(&pool, &volume);
        pool.pool_mut().put_with_receipt(DeviceIoClass::Data, map.object_key, &root).unwrap();
        assert!(pool.offer_mounted_volume_read().is_none());
        prime(&pool, &volume);
        volume.write_blocks(&pool, 1, &[6; BLOCK]).unwrap();
        let turn = pool.offer_mounted_volume_read().unwrap();
        assert!(matches!(volume.read_during_file_turn(1, 1), Miss));
        drop(turn);
        volume.flush(&mut pool).unwrap();
        assert!(pool.offer_mounted_volume_read().is_none());
    }
}
