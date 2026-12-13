// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One private leaf/parent prefix and its ordinary placement receipts. Do not put
//! either in the live index until the owner has joined and verified the write.
use super::*;
use crate::host_file_read::{PendingAppend, MAX_APPEND};

fn changed() -> StoreError {
    StoreError::InvalidOptions { reason: "private append lost its exact predecessor" }
}

/// Pins the exact in-memory frontier while a service has physical custody.
/// Dropping a possibly posted ticket fences the gate before clearing the slot.
pub(crate) struct PrivateAppend {
    gate: Arc<RawMutationGate>,
    start: u64,
    tail: u64,
    sequence: u64,
    segment: u64,
    epoch: u64,
    selection: raw_receipt_selection::Selection,
    records: [(InventoryInstall, ObjectDigest); 4],
    may_have_written: bool,
    transfer: PendingAppend,
}

impl Drop for PrivateAppend {
    fn drop(&mut self) {
        if self.may_have_written {
            self.gate.fence_transition();
        }
        self.gate.0.fetch_and(!RawMutationGate::APPEND_RESERVED, Ordering::Release);
    }
}

impl PrivateAppend {
    pub(crate) fn readiness(&self) -> std::os::fd::BorrowedFd<'_> {
        self.transfer.readiness()
    }

    pub(crate) fn poll(&mut self, path: &Path) -> Result<bool> {
        self.transfer.poll()
            .map_err(|error| io_error("collect private append", path, error))
    }
}

impl LocalObjectStore {
    pub(crate) fn post_private_append(
        &mut self, rows: [(ObjectKey, &[u8]); 4], directory: &Path, fence: &File,
    ) -> Result<Option<PrivateAppend>> {
        self.ensure_writable("reserve private append")?;
        self.ensure_pool_raw_mutation_allowed()?;
        let len = rows.iter().map(|(_, payload)| Self::checked_record_total_len_u64(payload.len() as u64)).sum::<u64>();
        if self.reserve_ledger.is_some() || self.fault_injection_config.is_some()
            || self.options.write_throttle_enabled && self.is_low_space()
            || !self.replicas.is_empty() || self.options.replica_count() != 0
            || len > (MAX_APPEND - RECORD_HEADER_LEN) as u64
            || !rows.chunks_exact(2).all(|pair| self.ordinary_raw_slots_are_vacant(pair[0].0, pair[1].0))
            || self.replacement_stage_offset(len).is_none()
        {
            return Ok(None);
        }
        for pair in rows.chunks_exact(2) {
            Self::ensure_public_pool_key_mutation_allowed(pair[0].0)?;
            if is_public_scan_internal_key(pair[0].0) || !crate::is_pool_placement_receipt_key(pair[1].0) {
                return Err(changed());
            }
        }
        self.verify_live_checkpoint_receipt_selector()?;
        let selection = self.raw_receipt_selection.ok_or_else(changed)?;
        let active = self.raw_span.ok_or_else(changed)?;
        let gate = Arc::clone(self.pool_raw_mutation_allowed.as_ref().ok_or_else(changed)?);
        let start = self.current_offset;
        let sequence = self.next_sequence;
        sequence.checked_add(4).ok_or(StoreError::NoSpace)?;
        let mut bytes = Vec::with_capacity(len as usize + RECORD_HEADER_LEN);
        let mut tail = start;
        let mut frame = |(key, payload): (ObjectKey, &[u8]), sequence| -> Result<_> {
            let payload_len = payload_len_u64(payload.len(), self.options.max_object_bytes())?;
            if payload_len > self.options.max_object_bytes() {
                return Err(StoreError::PayloadTooLarge { len: payload_len, max: self.options.max_object_bytes() });
            }
            let header = RecordHeader {
                format_version: RECORD_FORMAT_VERSION, raw_window_epoch: active.epoch(),
                raw_receipt_prepared: false, raw_receipt_parent: None, kind: RecordKind::Put,
                sequence, key, payload_len, payload_checksum: checksum64(payload), compression_algorithm: 0,
            };
            let range = checked_record_range(header, self.current_segment_id, tail)?;
            let destination = ObjectLocation { key, segment_id: self.current_segment_id, record_offset: tail,
                payload_offset: range.payload_offset, payload_len, sequence, payload_checksum: header.payload_checksum };
            let lifetime = ReceiptBoundPhysicalLifetime::from_location(key, destination);
            if self.receipt_bound_physical_lifetimes.contains_key(&lifetime.reclaim_object_id) {
                return Err(changed());
            }
            let frame = encode_record_frame(header, payload);
            let digest = frame.digest;
            frame.append_to(&mut bytes);
            tail = range.end_offset;
            Ok((InventoryInstall { destination, digest }, ObjectDigest::compute(payload, &DomainTag::ReadVerify.derive_key())))
        };
        let records = [frame(rows[0], sequence)?, frame(rows[1], sequence + 1)?,
            frame(rows[2], sequence + 2)?, frame(rows[3], sequence + 3)?];
        if tail - start != len || !self.io_scheduler.admit(self.current_io_class) {
            return Ok(None);
        }
        bytes.resize(bytes.len() + RECORD_HEADER_LEN, 0);
        gate.0.compare_exchange(RawMutationGate::RECEIPT_ALLOWED,
            RawMutationGate::RECEIPT_ALLOWED | RawMutationGate::APPEND_RESERVED,
            Ordering::AcqRel, Ordering::Acquire).map_err(|_| changed())?;
        let posted = crate::host_file_read::post_append(directory, &self.current_file, fence, start, &bytes);
        match posted {
            Ok(Some(transfer)) => Ok(Some(PrivateAppend { gate, start, tail, sequence,
                segment: self.current_segment_id, epoch: active.epoch(), selection, records,
                may_have_written: true, transfer })),
            outcome => {
                if outcome.is_err() { self.fence_raw_checkpoint_predecessor(); }
                gate.0.fetch_and(!RawMutationGate::APPEND_RESERVED, Ordering::Release);
                outcome.map(|_| None).map_err(|error| io_error("post private append", &self.root, error))
            }
        }
    }

    /// After the worker barrier, check the exact frontier and every frame before changing
    /// any live indexes. Merely receiving the worker result changes nothing.
    pub(crate) fn install_private_append(&mut self, pending: &mut PrivateAppend) -> Result<()> {
        if self.pool_raw_mutation_allowed.as_ref().is_none_or(|gate| !Arc::ptr_eq(gate, &pending.gate))
            || pending.gate.0.load(Ordering::Acquire) != (RawMutationGate::RECEIPT_ALLOWED | RawMutationGate::APPEND_RESERVED)
            || self.read_only || self.raw_span_transition_uncertain
            || self.current_offset != pending.start || self.next_sequence != pending.sequence
            || self.current_segment_id != pending.segment || self.raw_receipt_selection != Some(pending.selection)
            || !self.raw_span.is_some_and(|span| span.epoch() == pending.epoch && span.stays_in_append_span(pending.tail))
            || !pending.records.chunks_exact(2).all(|pair| self.ordinary_raw_slots_are_vacant(pair[0].0.destination.key, pair[1].0.destination.key))
        {
            return Err(changed());
        }
        self.verify_raw_receipt_selector()?;
        self.verify_block_device_tail_terminator_with_read(pending.tail, RawPositionedIo::SingleAttempt)?;
        for (frame, _) in &pending.records {
            InventoryInstall { destination: frame.destination, digest: frame.digest }.verify_readback(&self.current_file, &self.root, self.capacity_bytes())?;
        }
        self.verify_block_device_tail_terminator_with_read(pending.tail, RawPositionedIo::SingleAttempt)?;
        // Preflight every lifetime ID before installing any record.
        let lifetimes = pending.records.each_ref().map(|(frame, _)|
            ReceiptBoundPhysicalLifetime::from_location(frame.destination.key, frame.destination));
        if lifetimes.iter().enumerate().any(|(i, entry)| {
            self.receipt_bound_physical_lifetimes.contains_key(&entry.reclaim_object_id)
                || lifetimes[..i].iter().any(|prior| entry.reclaim_object_id == prior.reclaim_object_id)
        })
        {
            return Err(changed());
        }
        for ((frame, checksum), lifetime) in pending.records.iter().zip(lifetimes) {
            let location = frame.destination;
            self.receipt_bound_physical_lifetimes.insert(lifetime.reclaim_object_id, lifetime);
            self.history.entry(location.key).or_default().push(location);
            self.set_index_location(location.key, location);
            self.checksums.insert(location.key, *checksum);
            self.segment_record_digests.push(frame.digest);
            self.enospc_bytes_written = self.enospc_bytes_written.saturating_add(location.payload_len);
        }
        self.reclaim_consumer.live_counts_mut().apply_delta(pending.segment, 2);
        self.current_offset = pending.tail;
        self.next_sequence = pending.sequence + 4;
        self.segment_write_count = self.segment_write_count.saturating_add(4);
        pending.may_have_written = false;
        Ok(())
    }
}
