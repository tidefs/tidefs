// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable file carrier. The Pool's owner alone writes this arena; a
//! staged body is readable by commit validation but occupies space until a
//! canonical selection resolves it. Raw append sees neither its birth nor key.
use super::*;
use crate::store::raw_allocation_group::DetachedReadFrame;
use std::sync::Mutex;

pub use crate::store::raw_allocation_group::slots_in_detached_range;

pub const DETACHED_FILE_BIRTH: u64 = 1 << 63;
pub const MAX_DETACHED_BODY: usize = crate::store::raw_allocation_group::MAX_BODY;
pub const DETACHED_SLOT_BYTES: u64 = crate::store::raw_allocation_group::SLOT_BYTES;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DetachedBody {
    pub slot: u16,
    pub birth: u64,
    pub len: u64,
    pub sum: u64,
    pub key: ObjectKey,
    pub digest: [u8; 32],
}

impl DetachedBody {
    pub fn file_leaf(self) -> PrepublicationLeaf {
        PrepublicationLeaf {
            generation: DETACHED_FILE_BIRTH | self.birth,
            checksum: IntegrityDigest64(self.sum),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct State {
    enabled: bool,
    selected: BTreeMap<ObjectKey, DetachedBody>,
    pending: BTreeMap<ObjectKey, DetachedBody>,
    free: BTreeSet<u16>,
    slots: u16,
    pins: Arc<Mutex<BTreeSet<u16>>>,
    #[cfg(target_os = "linux")]
    hosted_writer: Option<crate::host_manifest_read::AppendWriter>,
    #[cfg(target_os = "linux")]
    completed_write: Option<CompletedDetachedWrite>,
    #[cfg(target_os = "linux")]
    transfer_slots: Arc<Mutex<BTreeSet<u16>>>,
    #[cfg(target_os = "linux")]
    transfer_keys: BTreeMap<ObjectKey, u16>,
}

/// A live position is admitted while holding the Pool owner. A slot enters
/// reuse only after the synchronous operation or its abandoned plan drops
/// this pin. Readers never change the selected map.
pub struct DetachedFileRead {
    frame: DetachedReadFrame,
    digest: [u8; 32],
    pin: SlotRead,
}

struct SlotRead {
    slots: Arc<Mutex<BTreeSet<u16>>>,
    slot: Option<u16>,
}

impl Drop for SlotRead {
    fn drop(&mut self) {
        if let Some(slot) = self.slot { self.slots.lock().unwrap().remove(&slot); }
    }
}

impl DetachedFileRead {
    pub fn read(self) -> Result<Vec<u8>> {
        let Self { frame, digest, pin } = self;
        let bytes = frame.read(&digest);
        drop(pin);
        bytes
    }
}

#[cfg(target_os = "linux")]
pub struct PendingDetachedFileRead {
    plan: DetachedFileRead,
    frames: crate::host_manifest_read::PendingReadFrames,
}

#[cfg(target_os = "linux")]
impl PendingDetachedFileRead {
    pub fn readiness(&self) -> std::os::fd::BorrowedFd<'_> { self.frames.readiness() }

    pub fn poll_retired(&mut self) -> Result<bool> {
        self.frames.poll_retired().map(|status| status.is_some())
            .map_err(|error| crate::store::io_error("retire hosted detached body", "host read lane", error))
    }

    pub fn poll(&mut self) -> Result<Option<Vec<u8>>> {
        let Some(mut frame) = self.frames.poll()
            .map_err(|error| crate::store::io_error("collect hosted detached body", "host read lane", error))?
        else { return Ok(None); };
        let len = self.plan.frame.verify_hosted(&frame, &self.plan.digest)?.len();
        frame.copy_within(crate::RECORD_HEADER_LEN..crate::RECORD_HEADER_LEN + len, 0);
        frame.truncate(len);
        Ok(Some(frame))
    }
}

#[cfg(target_os = "linux")]
impl Drop for PendingDetachedFileRead {
    fn drop(&mut self) {
        // EOF/short status is not proof of terminal custody. Leave the slot
        // charged until reopen, whose import fence is held by the provider.
        if !self.frames.has_terminal_status() { self.plan.pin.slot = None; }
    }
}

#[cfg(target_os = "linux")]
impl DetachedFileRead {
    pub fn post(self, directory: &Path, fence: &fs::File) -> Result<PendingDetachedFileRead> {
        let frames = self.frame.post(directory, fence)?;
        Ok(PendingDetachedFileRead { plan: self, frames })
    }
}

/// A held physical write does not name a filesystem or allocation root.
#[cfg(target_os = "linux")]
#[must_use = "collect the detached body transfer before selecting it"]
pub struct PendingDetachedFileWrite {
    body: DetachedBody,
    write: crate::store::raw_allocation_group::DetachedWrite,
    slot: TransferSlot,
    arena: ([u8; 16], std::ops::Range<u64>),
}

#[cfg(target_os = "linux")]
impl PendingDetachedFileWrite {
    pub fn readiness(&self) -> std::os::fd::BorrowedFd<'_> { self.write.readiness() }
}

#[cfg(target_os = "linux")]
struct CompletedDetachedWrite {
    body: DetachedBody,
    write: crate::store::raw_allocation_group::DetachedWrite,
    slot: TransferSlot,
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for CompletedDetachedWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompletedDetachedWrite").field("body", &self.body).finish_non_exhaustive()
    }
}

#[cfg(target_os = "linux")]
impl Drop for CompletedDetachedWrite {
    fn drop(&mut self) { self.slot.release(); }
}

// A writer can outlive the FUSE reply and its live Pool. Only a terminal,
// joined transfer can return this reservation to the live allocator.
#[cfg(target_os = "linux")]
struct TransferSlot {
    slots: Arc<Mutex<BTreeSet<u16>>>,
    slot: u16,
}

#[cfg(target_os = "linux")]
impl TransferSlot {
    fn release(&self) {
        self.slots.lock().unwrap().remove(&self.slot);
    }
}

fn invalid() -> StoreError {
    StoreError::InvalidOptions { reason: "invalid detached filesystem body or owner" }
}

impl Pool {
    pub fn trial_detached_file_enabled(&self) -> bool {
        self.detached_file.enabled
    }

    pub fn trial_select_file_bodies(&mut self, slots: u16, bodies: BTreeMap<ObjectKey, DetachedBody>) {
        let state = &mut self.detached_file;
        if state.slots != slots {
            state.free = (0..slots).collect();
            state.slots = slots;
        } else {
            for body in state.selected.values().chain(state.pending.values()) {
                if !bodies.contains_key(&body.key) { state.free.insert(body.slot); }
            }
        }
        for body in bodies.values() { state.free.remove(&body.slot); }
        state.selected = bodies;
        state.pending.clear();
        state.enabled = true;
    }

    pub fn trial_enable_detached_file(&mut self, slots: u16) -> Result<()> {
        self.trial_check_detached_file_writer()?;
        self.trial_verify_allocation_selectors()?;
        self.trial_reserve_body_group(slots)?;
        self.trial_select_file_bodies(slots, BTreeMap::new());
        Ok(())
    }

    pub fn trial_check_detached_file_writer(&self) -> Result<()> {
        self.ensure_writable("detach file chunks")?;
        self.trial_body_group()?;
        if self.config.devices[0].backing != DeviceBacking::RegularFileDev
            || self.devices[0].is_encrypted() || self.raw_singleton_read_pins_active()
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub fn trial_file_bodies(&self) -> impl Iterator<Item = DetachedBody> + '_ {
        self.detached_file.selected.values().chain(self.detached_file.pending.values()).copied()
    }

    pub fn trial_pending_file_bodies(&self) -> impl Iterator<Item = DetachedBody> + '_ {
        self.detached_file.pending.values().copied()
    }

    pub fn trial_file_body(&self, key: ObjectKey) -> Option<DetachedBody> {
        self.detached_file.selected.get(&key).or_else(|| self.detached_file.pending.get(&key)).copied()
    }

    /// Apply a checked update only after the Pool selected its directory.
    pub fn trial_apply_file_body_edits(&mut self, edits: &BTreeMap<ObjectKey, bool>) {
        let state = &mut self.detached_file;
        for (&key, &live) in edits {
            let pending = state.pending.remove(&key);
            if live {
                if let Some(body) = pending { state.selected.insert(key, body); }
            } else if let Some(body) = pending.or_else(|| state.selected.remove(&key)) {
                state.free.insert(body.slot);
            }
        }
        debug_assert!(state.pending.is_empty());
    }

    fn free_detached_file_slots(&self, count: usize) -> Vec<u16> {
        let state = &self.detached_file;
        let pins = state.pins.lock().unwrap();
        #[cfg(target_os = "linux")]
        let transfers = state.transfer_slots.lock().unwrap();
        state.free.iter().copied().filter(|slot| {
            #[cfg(target_os = "linux")]
            if transfers.contains(slot) { return false; }
            !pins.contains(slot)
        }).take(count).collect()
    }

    pub(super) fn trial_require_free_file_slot(&self, slot: u16) -> Result<()> {
        let state = &self.detached_file;
        let busy = (state.enabled && !state.free.contains(&slot)) || state.pins.lock().unwrap().contains(&slot);
        #[cfg(target_os = "linux")]
        let busy = busy || state.transfer_slots.lock().unwrap().contains(&slot);
        if busy {
            return Err(crate::store::io_error("write reserved detached slot", &self.config.root_path,
                std::io::ErrorKind::WouldBlock.into()));
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub fn trial_enable_hosted_detached_writer(&mut self, directory: PathBuf, import_fence: &Arc<fs::File>) -> Result<()> {
        self.trial_check_detached_file_writer()?;
        if !self.trial_detached_file_enabled() { return Err(invalid()); }
        self.detached_file.hosted_writer = Some(crate::host_manifest_read::AppendWriter {
            directory, import_fence: Arc::downgrade(import_fence),
        });
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub fn trial_post_detached_file_write(&mut self, key: ObjectKey, bytes: &[u8]) -> Result<Option<PendingDetachedFileWrite>> {
        if self.detached_file.hosted_writer.is_none() { return Ok(None); }
        self.trial_check_detached_file_writer()?;
        if bytes.is_empty() || bytes.len() > MAX_DETACHED_BODY || self.detached_file.completed_write.is_some()
            || !self.raw_retirement_slots_empty(key) || self.trial_file_body(key).is_some()
        {
            return Err(invalid());
        }
        // Two independent frames can be held, even when both belong to
        // the same Pool. They may not propose the same immutable key.
        if self.detached_file.transfer_keys.len() >= 2 || self.detached_file.transfer_keys.contains_key(&key) {
            return Err(crate::store::io_error("reserve hosted detached body", &self.config.root_path,
                std::io::ErrorKind::WouldBlock.into()));
        }
        let slot = self.free_detached_file_slots(1).into_iter().next().ok_or(StoreError::NoSpace)?;
        self.trial_verify_allocation_selectors()?;
        let arena = self.trial_body_group()?.ok_or_else(invalid)?;
        let birth = self.allocate_placement_receipt_generation()?;
        if birth == 0 || birth & DETACHED_FILE_BIRTH != 0 { return Err(invalid()); }
        let body = DetachedBody { slot, birth, len: bytes.len() as u64, key,
            sum: crate::checksum64(bytes).get(), digest: *blake3::hash(bytes).as_bytes() };
        let write = self.devices[0].store_mut().post_detached_body(
            self.detached_file.hosted_writer.as_ref().unwrap(), body, bytes)?;
        // Posting and registration take place in the same Pool owner turn.
        let slots = Arc::clone(&self.detached_file.transfer_slots);
        slots.lock().unwrap().insert(slot);
        self.detached_file.transfer_keys.insert(key, slot);
        Ok(Some(PendingDetachedFileWrite { body, write, slot: TransferSlot { slots, slot }, arena }))
    }

    #[cfg(target_os = "linux")]
    pub fn trial_collect_detached_file_write(&mut self, mut pending: PendingDetachedFileWrite, keep: bool)
        -> Result<Option<PendingDetachedFileWrite>>
    {
        if self.trial_body_group()?.as_ref() != Some(&pending.arena)
            || self.canonical_root_selection_uncertain || self.detached_file.completed_write.is_some()
            || !Arc::ptr_eq(&self.detached_file.transfer_slots, &pending.slot.slots)
            || !self.detached_file.transfer_slots.lock().unwrap().contains(&pending.slot.slot)
            || self.detached_file.transfer_keys.get(&pending.body.key) != Some(&pending.body.slot)
            || !self.detached_file.free.contains(&pending.body.slot)
            || self.detached_file.pins.lock().unwrap().contains(&pending.body.slot)
            || pending.body.birth > self.reserved_placement_receipt_generation_through
        { return Err(invalid()); }
        if !self.devices[0].store_mut().collect_detached_body(&mut pending.write, pending.body)? {
            return Ok(Some(pending));
        }
        self.detached_file.transfer_keys.remove(&pending.body.key);
        if keep {
            self.detached_file.completed_write = Some(CompletedDetachedWrite {
                body: pending.body, write: pending.write, slot: pending.slot,
            });
        } else {
            pending.slot.release();
        }
        Ok(None)
    }

    #[cfg(target_os = "linux")]
    pub fn trial_finish_detached_file_write(&mut self) -> bool {
        self.detached_file.completed_write.take().is_none()
    }

    pub fn trial_prepare_file_read(&self, key: ObjectKey, expected: PrepublicationLeaf,
                                   len: u64) -> Result<Option<DetachedFileRead>> {
        let body = self.detached_file.selected.get(&key).ok_or_else(invalid)?;
        if body.file_leaf() != expected || body.birth > self.reserved_placement_receipt_generation_through {
            return Err(invalid());
        }
        if body.len != len {
            return Ok(None);
        }
        self.trial_body_group()?;
        let slots = &self.detached_file.pins;
        if !slots.lock().unwrap().insert(body.slot) { return Ok(None); }
        let pin = SlotRead { slots: Arc::clone(slots), slot: Some(body.slot) };
        let frame = self.devices[0].store().trial_prepare_body(body.slot, body.birth, key, len, body.sum)?;
        Ok(Some(DetachedFileRead { frame, digest: body.digest, pin }))
    }

    pub fn trial_read_file_body(&self, key: ObjectKey, generation: u64) -> Result<Vec<u8>> {
        let body = self.detached_file.selected.get(&key)
            .or_else(|| self.detached_file.pending.get(&key)).ok_or_else(invalid)?;
        if body.file_leaf().generation != generation {
            return Err(invalid());
        }
        self.trial_read_body(body.slot, body.birth, key, body.len, body.sum, &body.digest)
    }
}

impl PoolStoreMut<'_> {
    pub fn trial_read_file_body(&self, key: ObjectKey, generation: u64) -> Result<Vec<u8>> {
        self.pool.trial_read_file_body(key, generation)
    }

    pub fn trial_try_seal_file_chunks(
        &mut self,
        rows: &[(ObjectKey, &[u8])],
        parent: ObjectKey,
        mut encode: impl FnMut(&[PrepublicationLeaf]) -> Vec<u8>,
    ) -> Result<PlacementReceipt> {
        if !self.pool.trial_detached_file_enabled() || rows.is_empty()
        {
            return self.put_prepublication_data_with_parent(rows, parent, encode);
        }
        let pool = &mut *self.pool;
        pool.trial_check_detached_file_writer()?;
        // Preflight parent and unambiguous immutable keys before taking any
        // ranges. A recovered stale owner cannot select a different receipt.
        if !pool.raw_retirement_slots_empty(parent) {
            return Err(StoreError::ImmutableKeyOccupied { key: parent });
        }
        let mut keys = BTreeSet::new();
        for (key, bytes) in rows {
            if bytes.len() > MAX_DETACHED_BODY || !keys.insert(*key) || *key == parent {
                return Err(invalid());
            }
            if !pool.raw_retirement_slots_empty(*key) || pool.detached_file.selected.contains_key(key)
                || pool.detached_file.pending.contains_key(key)
            {
                return Err(StoreError::ImmutableKeyOccupied { key: *key });
            }
        }
        #[cfg(target_os = "linux")]
        let completed = pool.detached_file.completed_write.as_ref().map(|completed| completed.body)
            .filter(|body| rows.iter().any(|(key, _)| *key == body.key));
        #[cfg(not(target_os = "linux"))]
        let completed: Option<DetachedBody> = None;
        let mut bodies = Vec::with_capacity(rows.len());
        if let Some(body) = completed {
            let [(key, bytes)] = rows else { return Err(invalid()); };
            if body.key != *key || body.len != bytes.len() as u64 || body.digest != *blake3::hash(bytes).as_bytes() {
                return Err(invalid());
            }
            bodies.push(body);
        } else {
            let slots = pool.free_detached_file_slots(rows.len());
            if slots.len() != rows.len() { return Err(StoreError::NoSpace); }
            pool.trial_verify_allocation_selectors()?;
            for ((key, bytes), slot) in rows.iter().copied().zip(slots) {
                let (birth, sum) = pool.trial_write_body(slot, key, bytes)?;
                if birth == 0 || birth & DETACHED_FILE_BIRTH != 0 { return Err(invalid()); }
                bodies.push(DetachedBody { slot, birth, len: bytes.len() as u64, sum, key,
                    digest: *blake3::hash(bytes).as_bytes() });
            }
        }
        let leaves: Vec<_> = bodies.iter().map(|body| body.file_leaf()).collect();
        let payload = encode(&leaves);
        let entries = [(parent, payload.as_slice())];
        #[cfg(target_os = "linux")]
        let completed = if completed.is_some() {
            pool.detached_file.completed_write.take()
        } else { None };
        #[cfg(target_os = "linux")]
        let mut parents = if let Some(completed) = &completed {
            pool.put_prepublication_batch_and_dependent(IoClass::Data, &entries,
                Some(super::BatchParent::DetachedBody(completed.body, &completed.write)))?.placements
        } else {
            pool.put_prepublication_batch_with_receipts(IoClass::Data, &entries)?
        };
        #[cfg(not(target_os = "linux"))]
        let mut parents = pool.put_prepublication_batch_with_receipts(IoClass::Data, &entries)?;
        let (receipt, _) = parents.pop().ok_or_else(invalid)?;
        for body in bodies {
            pool.detached_file.free.remove(&body.slot);
            pool.detached_file.pending.insert(body.key, body);
        }
        Ok(receipt)
    }
}
