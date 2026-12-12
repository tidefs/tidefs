// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::store::private_append::PrivateAppend;

/// One reserved, hidden data/receipt prefix. A completed transfer still needs
/// the Pool owner's member barrier and readback. A dropped ticket fences writes.
#[must_use = "collect the reserved append before publishing or reusing its range"]
pub struct PendingDataAppend {
    pool: [u8; 16],
    member: [u8; 16],
    ceiling: u64,
    receipt: PlacementReceipt,
    append: PrivateAppend,
}

impl PendingDataAppend {
    /// A readable socket signals a result, not a durable append.
    pub fn readiness(&self) -> std::os::fd::BorrowedFd<'_> {
        self.append.readiness()
    }
}

impl Pool {
    /// One posted foreground prefix temporarily excludes live mutation.
    pub fn private_append_pending(&self) -> bool {
        self.raw_store_mutation_allowed.append_pending()
    }

    /// Post one fresh immutable payload on an opted-in plain singleton.
    /// The caller can release its borrow while this ticket owns the prefix.
    /// This does not change the live index or select a filesystem root.
    pub fn post_private_data_append(&mut self, key: ObjectKey, payload: &[u8]) -> Result<Option<PendingDataAppend>> {
        self.ensure_writable("reserve private data append")?;
        let class = IoClass::Data;
        if payload.is_empty() || payload.len() > crate::host_manifest_read::MAX_APPEND
            || key == Self::canonical_root_key() || crate::is_pool_placement_scan_internal_key(key)
            || !self.has_single_raw_checkpoint_inventory() || !self.devices[0].is_online_direct_member()
            || self.config.devices[0].backing != DeviceBacking::RegularFileDev
            || self.persisted_label_epoch != Some(self.placement_epoch)
            || self.pending_deletion_for_subject(class, key).is_some()
            || !self.replacement_generations_fit(1)
        {
            return Ok(None);
        }
        let receipt_key = placement_receipt_object_key(key);
        if !self.raw_primary_store().ordinary_raw_slots_are_vacant(key, receipt_key) {
            return Ok(None);
        }
        self.validate_receipt_generation_high_water()?;
        self.check_write_admission(class, payload.len() as u64)?;
        let credit = self.batch_member_credit(class, &[0], 1, false)?;
        let mut receipt = self.plan_pool_wide_placement_with_credit(class, key, payload.len(), &[0], &credit, true)?;
        let generation = self.next_placement_receipt_generation;
        receipt.generation = generation;
        receipt.payload_digest = digest32(payload);
        let [target] = receipt.targets.as_mut_slice() else { return Ok(None); };
        target.stored_digest = receipt.payload_digest;
        self.validate_placement_receipt_publication(&receipt, ReceiptPublicationDurability::PreflightedAbsentBatch)?;
        let wire = receipt.encode()?;
        let Some(append) = self.devices[0].store_mut().post_private_append((key, payload), (receipt_key, &wire))? else {
            return Ok(None);
        };
        Ok(Some(PendingDataAppend { pool: self.pool_guid, member: self.device_guids[0],
            ceiling: self.reserved_placement_receipt_generation_through, receipt, append }))
    }

    /// Join and install a private prefix through this exact live owner. If
    /// no status is ready, return the ticket. On any failure its drop fences
    /// the originating owner, even if passed to a different Pool by mistake.
    pub fn collect_private_data_append(&mut self, mut pending: PendingDataAppend)
        -> Result<std::result::Result<PlacementReceipt, PendingDataAppend>> {
        if self.pool_guid != pending.pool || self.device_guids.as_slice() != [pending.member]
            || self.placement_epoch != pending.receipt.epoch || self.persisted_label_epoch != Some(self.placement_epoch)
            || self.next_placement_receipt_generation != pending.receipt.generation
            || self.reserved_placement_receipt_generation_through != pending.ceiling
            || !self.has_single_raw_checkpoint_inventory() || !self.devices[0].is_online_direct_member()
            || self.canonical_root_selection_uncertain || self.read_only
            || self.pending_deletion_for_subject(IoClass::Data, pending.receipt.object_key).is_some()
        {
            return Err(StoreError::InvalidOptions { reason: "private append lost its live Pool authority" });
        }
        if !pending.append.poll(&self.config.devices[0].path)? {
            return Ok(Err(pending));
        }
        self.validate_loaded_receipt_generation_high_water()?;
        self.devices[0].store_mut().install_private_append(&mut pending.append)?;
        self.next_placement_receipt_generation += 1;
        self.record_device_write_result(0, pending.receipt.payload_len as usize, true);
        Ok(Ok(pending.receipt))
    }
}
