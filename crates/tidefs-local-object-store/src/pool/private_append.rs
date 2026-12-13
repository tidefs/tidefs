// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::store::private_append::PrivateAppend;

/// The exact leaf and parent dependencies of a close; no selected root.
#[must_use = "settle the host write before reusing its frontier"]
pub struct PendingFileSeal {
    pool: [u8; 16],
    member: [u8; 16],
    ceiling: u64,
    receipts: [PlacementReceipt; 2],
    append: PrivateAppend,
}

impl PendingFileSeal {
    pub fn readiness(&self) -> std::os::fd::BorrowedFd<'_> {
        self.append.readiness()
    }
}

impl Pool {
    /// Reserve one fresh leaf and manifest in the existing singleton stream.
    /// The bounded encoder receives the exact leaf generation before posting.
    pub fn post_private_file_seal(&mut self, keys: [ObjectKey; 2], leaf: &[u8],
        encode_manifest: impl FnOnce(PrepublicationLeaf) -> Vec<u8>, directory: &Path, fence: &fs::File,
    ) -> Result<Option<PendingFileSeal>> {
        self.ensure_writable("reserve private file seal")?;
        let class = IoClass::Data;
        if leaf.is_empty() || leaf.len() > 132 * 1024 || keys[0] == keys[1]
            || !self.has_single_raw_checkpoint_inventory() || !self.devices[0].is_online_direct_member()
            || self.config.devices[0].backing != DeviceBacking::RegularFileDev
            || self.persisted_label_epoch != Some(self.placement_epoch)
            || !self.replacement_generations_fit(2)
            || keys.iter().any(|&key| key == Self::canonical_root_key()
                || crate::is_pool_placement_scan_internal_key(key)
                || self.pending_deletion_for_subject(class, key).is_some()
                || !self.raw_primary_store().ordinary_raw_slots_are_vacant(key, placement_receipt_object_key(key)))
        {
            return Ok(None);
        }
        self.validate_receipt_generation_high_water()?;
        let first = self.next_placement_receipt_generation;
        let manifest = encode_manifest(PrepublicationLeaf { generation: first, checksum: crate::store::checksum64(leaf) });
        if manifest.is_empty() || manifest.len() > 8192 { return Ok(None); }
        self.check_write_admission(class, (leaf.len() + manifest.len()) as u64)?;
        let mut credit = self.batch_member_credit(class, &[0], 2, false)?;
        let mut plan = |key, payload: &[u8], generation| -> Result<_> {
            let mut receipt = self.plan_pool_wide_placement_with_credit(class, key, payload.len(), &[0], &credit, true)?;
            if let Some(free) = credit.get_mut(&0) {
                *free = free.checked_sub(self.devices[0].payload_append_cost(payload.len() as u64)).ok_or(StoreError::NoSpace)?;
            }
            receipt.generation = generation;
            receipt.payload_digest = digest32(payload);
            let [target] = receipt.targets.as_mut_slice() else { return Err(StoreError::NoSpace); };
            target.stored_digest = receipt.payload_digest;
            self.validate_placement_receipt_publication(&receipt, ReceiptPublicationDurability::PreflightedAbsentBatch)?;
            let wire = receipt.encode()?;
            Ok((receipt, wire))
        };
        let (first_receipt, first_wire) = plan(keys[0], leaf, first)?;
        let (last_receipt, last_wire) = plan(keys[1], &manifest, first + 1)?;
        let rows = [(keys[0], leaf), (placement_receipt_object_key(keys[0]), first_wire.as_slice()),
            (keys[1], manifest.as_slice()), (placement_receipt_object_key(keys[1]), last_wire.as_slice())];
        let Some(append) = self.devices[0].store_mut().post_private_append(rows, directory, fence)? else { return Ok(None); };
        Ok(Some(PendingFileSeal { pool: self.pool_guid, member: self.device_guids[0],
            ceiling: self.reserved_placement_receipt_generation_through, receipts: [first_receipt, last_receipt], append }))
    }

    /// Join the exact member barrier and verify its record prefix before
    /// publishing either receipt in the live object index.
    pub fn collect_private_file_seal(&mut self, mut pending: PendingFileSeal)
        -> Result<std::result::Result<PlacementReceipt, PendingFileSeal>>
    {
        if self.pool_guid != pending.pool || self.device_guids.as_slice() != [pending.member]
            || self.placement_epoch != pending.receipts[0].epoch || self.persisted_label_epoch != Some(self.placement_epoch)
            || self.next_placement_receipt_generation != pending.receipts[0].generation
            || self.reserved_placement_receipt_generation_through != pending.ceiling
            || !self.has_single_raw_checkpoint_inventory() || !self.devices[0].is_online_direct_member()
            || self.canonical_root_selection_uncertain || self.read_only
            || pending.receipts.iter().any(|receipt| self.pending_deletion_for_subject(IoClass::Data, receipt.object_key).is_some())
        {
            return Err(StoreError::InvalidOptions { reason: "private seal lost its live Pool authority" });
        }
        if !pending.append.poll(&self.config.devices[0].path)? { return Ok(Err(pending)); }
        self.validate_loaded_receipt_generation_high_water()?;
        self.devices[0].store_mut().install_private_append(&mut pending.append)?;
        self.next_placement_receipt_generation += 2;
        for receipt in &pending.receipts {
            self.record_device_write_result(0, receipt.payload_len as usize, true);
        }
        Ok(Ok(pending.receipts[1].clone()))
    }
}
