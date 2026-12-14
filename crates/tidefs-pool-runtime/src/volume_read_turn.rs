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
