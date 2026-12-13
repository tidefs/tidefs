// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable raw geometry trial. The raw selector reserves the arena; it
//! never selects a body. The canonical Pool root supplies that authority.
use super::*;
use std::ops::Range;

pub(crate) const SLOT_BYTES: u64 = 132 * 1024;
pub(crate) const MIN_SLOTS: u16 = 32;
pub(crate) const MAX_SLOTS: u16 = 8192;

pub fn slots_in_detached_range(range: &Range<u64>) -> Option<u16> {
    let bytes = range.end.checked_sub(range.start)?;
    if bytes % SLOT_BYTES != 0 { return None; }
    let slots = u16::try_from(bytes / SLOT_BYTES).ok()?;
    ((MIN_SLOTS..=MAX_SLOTS).contains(&slots) && slots % MIN_SLOTS == 0).then_some(slots)
}
pub(crate) const MAX_BODY: usize = 128 * 1024 + 64;

fn invalid() -> StoreError {
    StoreError::InvalidOptions { reason: "invalid detached allocation group or frame" }
}

pub(crate) struct DetachedReadFrame {
    file: File,
    path: PathBuf,
    location: ObjectLocation,
}

impl DetachedReadFrame {
    #[cfg(target_os = "linux")]
    pub(crate) fn post(&self, directory: &Path, fence: &File) -> Result<crate::host_manifest_read::PendingReadFrames> {
        use std::os::fd::AsRawFd;
        let at = self.location;
        let len = LocalObjectStore::checked_record_total_len_u64(at.payload_len);
        if len > SLOT_BYTES { return Err(invalid()); }
        let member = File::open(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
            .map_err(|error| io_error("open pinned body read-only", &self.path, error))?;
        crate::host_manifest_read::post(directory, &member, fence,
            crate::host_manifest_read::FrameReadKind::Detached, [(0, 0), (at.record_offset, len as usize)])
            .map_err(|error| io_error("post pinned body", directory, error))
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn verify_hosted<'a>(&self, frame: &'a [u8], digest: &[u8; 32]) -> Result<&'a [u8]> {
        let body = LocalObjectStore::verify_host_plain_frame(&self.path,
            self.location.record_offset + SLOT_BYTES, self.location, frame, true)?;
        if blake3::hash(body).as_bytes() != digest { return Err(invalid()); }
        Ok(body)
    }

    pub(crate) fn read(&self, digest: &[u8; 32]) -> Result<Vec<u8>> {
        read_body(&self.file, &self.path, self.location, digest)
    }
}

fn read_body(file: &File, path: &Path, at: ObjectLocation, digest: &[u8; 32]) -> Result<Vec<u8>> {
    let record = LocalObjectStore::read_indexed_frame_once(file, path, at.record_offset + SLOT_BYTES, at)?;
    if record.header.compression_algorithm != 0 || record.header.raw_window_epoch != 0
        || record.header.raw_receipt_parent.is_some() || record.header.raw_receipt_prepared
        || blake3::hash(&record.payload).as_bytes() != digest
    {
        return Err(invalid());
    }
    Ok(record.payload)
}

#[cfg(target_os = "linux")]
pub(crate) struct DetachedWrite {
    gate: Arc<RawMutationGate>,
    install: InventoryInstall,
    transfer: crate::host_manifest_read::PendingAppend,
    terminal: bool,
}

#[cfg(target_os = "linux")]
impl DetachedWrite {
    pub(crate) fn readiness(&self) -> std::os::fd::BorrowedFd<'_> {
        self.transfer.readiness()
    }
}

#[cfg(target_os = "linux")]
impl Drop for DetachedWrite {
    fn drop(&mut self) {
        if !self.terminal {
            self.gate.fence_transition();
        }
    }
}

fn body_header(at: ObjectLocation) -> RecordHeader {
    RecordHeader {
        format_version: RECORD_FORMAT_VERSION,
        raw_window_epoch: 0,
        raw_receipt_parent: None,
        raw_receipt_prepared: false,
        kind: RecordKind::Put,
        sequence: at.sequence,
        key: at.key,
        payload_len: at.payload_len,
        payload_checksum: at.payload_checksum,
        compression_algorithm: 0,
    }
}

impl LocalObjectStore {
    pub(crate) fn trial_body_group(&self) -> Option<([u8; 16], Range<u64>)> {
        Some((self.raw_span?.identity().device_guid, self.raw_allocation_group.clone()?))
    }

    pub(crate) fn trial_verify_allocation_selectors(&mut self) -> Result<()> {
        self.ensure_writable("verify detached allocation selectors")?;
        self.ensure_pool_raw_mutation_allowed()?;
        // Recovery can choose a view with one selector still on its
        // predecessor. Use the existing guarded repair before admitting a
        // range; until then the old bytes must remain intact.
        self.repair_raw_selectors()?;
        self.verify_live_checkpoint_receipt_selector()
    }

    pub(crate) fn trial_reserve_body_group(&mut self, slots: u16) -> Result<()> {
        self.ensure_writable("reserve detached allocation group")?;
        self.ensure_pool_raw_mutation_allowed()?;
        let bytes = u64::from(slots) * SLOT_BYTES;
        if slots_in_detached_range(&(0..bytes)) != Some(slots) { return Err(invalid()); }
        if let Some((_, range)) = self.trial_body_group() {
            return if slots_in_detached_range(&range) == Some(slots) { Ok(()) } else { Err(invalid()) };
        }
        if !self.raw_checkpoint_authority_settled() || !self.supports_raw_retirement() {
            return Err(invalid());
        }
        let active = self.raw_span.ok_or_else(invalid)?;
        let capacity = self.capacity_bytes();
        let mut held = self.raw_checkpoint_locations(&self.history)?;
        let gaps = active.checkpoint_staging_gaps(self.current_offset, capacity, held.clone())?;
        let gap = raw_span::largest_gap(&gaps).ok_or(StoreError::NoSpace)?;
        let projected = self.history.clone();
        let index = self.index.read().unwrap().clone();
        let retired = self.retired_raw_births.clone();
        let omissions = self.raw_mirror_omissions.clone();
        let layout = raw_inventory::Layout::for_member(capacity);
        let size = layout.encoded_len(&projected, &omissions).ok_or(StoreError::NoSpace)? as u64 + 16;
        let metadata = raw_span::Active::checkpoint_metadata_bytes(size).ok_or(StoreError::NoSpace)?;
        let descriptor = gap.end.checked_sub(metadata).ok_or(StoreError::NoSpace)?;
        let start = descriptor.checked_sub(bytes).filter(|start| *start >= gap.start)
            .ok_or(StoreError::NoSpace)?;
        let group = Some(start..descriptor);
        held.extend(group.iter().cloned());
        let window = raw_span::Active::checkpoint_window(capacity, size, descriptor, held)
            .filter(|window| window.end - window.start >= raw_span::TARGET)
            .ok_or(StoreError::NoSpace)?;
        let payload = raw_inventory::encode_with_group(layout, &index, &projected, &retired,
            self.next_sequence, &omissions, &group)?.ok_or(StoreError::NoSpace)?;
        let plan = RawCheckpointPlan {
            transition: active.checkpoint_transition(descriptor, window, payload)?,
            projected, index, retained_retirements: retired, mirror_omissions: omissions, group,
            completed: Vec::new(), omitted_keys: Vec::new(), omitted: 0, copies: Vec::new(),
            online: true, epoch: active.epoch(), frontier: (self.current_offset, self.next_sequence),
        };
        if self.install_raw_checkpoint(plan, &mut Vec::new(), None)?.0 == 0 {
            return Err(invalid());
        }
        Ok(())
    }

    fn trial_body_location(&self, slot: u16, birth: u64, key: ObjectKey,
                           len: u64, checksum: u64) -> Result<ObjectLocation> {
        let (_, group) = self.trial_body_group().ok_or_else(invalid)?;
        if slot >= slots_in_detached_range(&group).ok_or_else(invalid)? || birth == 0
            || len == 0 || len > MAX_BODY as u64
        {
            return Err(invalid());
        }
        let start = group.start + u64::from(slot) * SLOT_BYTES;
        Ok(ObjectLocation { key, segment_id: 0, record_offset: start,
            payload_offset: start + RECORD_HEADER_LEN_U64, sequence: birth,
            payload_len: len, payload_checksum: IntegrityDigest64(checksum) })
    }

    pub(crate) fn trial_write_body(&mut self, slot: u16, birth: u64, key: ObjectKey,
                                   bytes: &[u8]) -> Result<u64> {
        self.ensure_writable("write detached allocation")?;
        self.ensure_pool_raw_mutation_allowed()?;
        let sum = checksum64(bytes);
        let at = self.trial_body_location(slot, birth, key, bytes.len() as u64, sum.get())?;
        let installed = Self::write_inventory_only_put(&self.current_file, &self.root, at, body_header(at), bytes)?;
        self.sync_raw_records(&self.root, true, "sync detached allocation")?;
        installed.verify_readback(&self.current_file, &self.root, at.record_offset + SLOT_BYTES)?;
        Ok(sum.get())
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn post_detached_body(
        &mut self, writer: &crate::host_manifest_read::AppendWriter,
        body: crate::pool::DetachedBody, bytes: &[u8],
    ) -> Result<DetachedWrite> {
        self.ensure_writable("reserve hosted detached body")?;
        self.ensure_pool_raw_mutation_allowed()?;
        let at = self.trial_body_location(body.slot, body.birth, body.key, body.len, body.sum)?;
        if at.payload_len != bytes.len() as u64 { return Err(invalid()); }
        let frame = encode_record_frame(body_header(at), bytes);
        let mut wire = Vec::with_capacity(Self::checked_record_total_len_u64(at.payload_len) as usize);
        frame.append_to(&mut wire);
        if wire.len() > SLOT_BYTES as usize { return Err(invalid()); }
        let install = InventoryInstall { destination: at, digest: frame.digest };
        let gate = Arc::clone(self.pool_raw_mutation_allowed.as_ref().ok_or_else(invalid)?);
        match writer.post(&self.current_file, at.record_offset, &wire) {
            Ok(Some(transfer)) => Ok(DetachedWrite { gate, install, transfer, terminal: false }),
            outcome => {
                if outcome.is_err() { self.fence_raw_checkpoint_predecessor(); }
                Err(io_error("post hosted detached body", &self.root,
                    outcome.err().unwrap_or_else(|| io::ErrorKind::WouldBlock.into())))
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn collect_detached_body(&mut self, pending: &mut DetachedWrite,
                                       body: crate::pool::DetachedBody) -> Result<bool> {
        let at = self.trial_body_location(body.slot, body.birth, body.key, body.len, body.sum)?;
        if pending.terminal || at != pending.install.destination || self.read_only
            || self.raw_span_transition_uncertain
            || self.pool_raw_mutation_allowed.as_ref().is_none_or(|gate| !Arc::ptr_eq(gate, &pending.gate))
            || !pending.gate.allows_mutation()
        {
            return Err(invalid());
        }
        if pending.transfer.poll().map_err(|error| io_error("collect hosted detached body", &self.root, error))?.is_none() {
            return Ok(false);
        }
        pending.terminal = true;
        Ok(true)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn verify_detached_body_after_barrier(&self, body: crate::pool::DetachedBody, write: &DetachedWrite) -> Result<()> {
        let at = self.trial_body_location(body.slot, body.birth, body.key, body.len, body.sum)?;
        if !write.terminal || at != write.install.destination || self.read_only || self.raw_span_transition_uncertain
            || self.pool_raw_mutation_allowed.as_ref().is_none_or(|gate| !Arc::ptr_eq(gate, &write.gate))
            || !write.gate.allows_mutation()
        {
            return Err(invalid());
        }
        write.install.verify_readback(&self.current_file, &self.root, at.record_offset + SLOT_BYTES)
    }

    pub(crate) fn trial_read_body(&self, slot: u16, birth: u64, key: ObjectKey,
                                  len: u64, sum: u64, digest: &[u8; 32]) -> Result<Vec<u8>> {
        let at = self.trial_body_location(slot, birth, key, len, sum)?;
        read_body(&self.current_file, &self.root, at, digest)
    }

    pub(crate) fn trial_prepare_body(&self, slot: u16, birth: u64, key: ObjectKey,
                                     len: u64, sum: u64) -> Result<DetachedReadFrame> {
        let location = self.trial_body_location(slot, birth, key, len, sum)?;
        let file = self.current_file.try_clone()
            .map_err(|error| io_error("retain detached body file", &self.root, error))?;
        Ok(DetachedReadFrame { file, path: self.root.clone(), location })
    }
}
