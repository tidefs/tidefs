// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One funded immutable file graph on both ordinary raw mirror members.

use super::*;
use crate::host_io::Pending;

const MEMBERS: [usize; 2] = [0, 1];

pub(super) struct MirrorPrefix {
    prefixes: Box<[RawHostPrefix; 2]>,
    // The only outstanding Pending belongs to member 0, then to member 1.
    first_done: bool,
    ceiling: u64,
    next_generation: u64,
}

impl MirrorPrefix {
    pub(super) fn awaiting_first(&self) -> bool { !self.first_done }
}

impl Pool {
    /// A layout hint for mounted close, not credit or a readiness guarantee.
    pub fn host_file_prefix_layout_supported(&self) -> bool {
        !self.read_only && (self.has_host_body_layout(IoClass::Data) || self.has_host_mirror_file_layout())
    }

    pub(in crate::pool) fn has_host_mirror_file_layout(&self) -> bool {
        self.has_hosted_mirror_read_layout()
            && self.label_lifecycle.is_none()
            && self.properties.low_watermark_bytes == 0
            && self.config.devices.iter().all(|member| {
                member.encryption.is_none() && member.compression.is_none()
            })
    }

    fn host_mirror_quiescent(&self) -> bool {
        !self.read_only && !self.host_selector_busy() && self.raw_store_mutation_allowed.allows_mutation()
            && self.devices.iter().all(|member| member.store().hosted_prefix_quiescent())
    }

    fn host_mirror_refill_fits(&self, floor: u64) -> bool {
        self.devices.iter().all(|member| {
            let store = member.store();
            let marker = store.next_receipt_generation_append_cost(RECEIPT_GENERATION_HIGH_WATER_ENCODED_LEN as u64);
            // Do not rotate or fold only one member to make a mirror grant fit.
            store.host_prefix_offset(marker).is_some()
                && store.pool_member_append_capacity().is_some_and(|(capacity, free)| {
                    free.checked_sub(marker).is_some_and(|left| data_append_credit(capacity, left) >= floor)
                })
        })
    }

    pub(super) fn host_mirror_file_refill_due(&self, floor: u64) -> bool {
        self.host_mirror_quiescent() && self.host_mirror_file_pressure(floor)
    }

    pub(super) fn host_mirror_file_pressure(&self, floor: u64) -> bool {
        self.devices.iter().any(|member| member.store().hosted_prefix_stop_due())
            || (self.checkpoint_needs_receipt_refill(GENERATION_RUNWAY / 2) && self.host_mirror_refill_fits(floor))
    }

    pub(super) fn warm_host_mirror_file(&mut self, floor: u64) -> Result<bool> {
        if !self.host_mirror_quiescent() { return Ok(false); }
        self.ensure_writable("reserve hosted mirror file prefix")?;
        for idx in MEMBERS {
            if !self.devices[idx].store_mut().prepare_hosted_empty_stop()? { return Ok(false); }
        }
        if self.checkpoint_needs_receipt_refill(GENERATION_RUNWAY / 2) && self.host_mirror_refill_fits(floor) {
            self.reserve_placement_receipt_generations(GENERATION_RUNWAY)?;
            return Ok(true);
        }
        Ok(self.replacement_generations_fit(3))
    }

    pub(super) fn post_host_mirror_file(
        &mut self, host: &HostIo, leaves: &[(ObjectKey, &[u8])], parent: ObjectKey,
        paid: u64, encode: impl FnOnce(&[PrepublicationLeaf]) -> Vec<u8>,
    ) -> Result<Option<PendingHostBody>> {
        self.require_host(host)?;
        self.ensure_writable_owner("post hosted mirrored file")?;
        if self.host_selector_busy() || !self.has_host_mirror_file_layout() { return Ok(None); }
        let Some(turn) = host.transactions().begin_install(crate::pool::transactions::Placement::Independent) else { return Ok(None); };
        let count = leaves.len() + 1;
        let first = self.next_placement_receipt_generation;
        let ceiling = self.reserved_placement_receipt_generation_through;
        let Some(next_generation) = first.checked_add(count as u64) else { return Ok(None); };
        if first == 0 || next_generation - 1 > ceiling { return Ok(None); }

        let parent = PrepublicationParent { key: parent, leaves: 0..leaves.len() };
        if !self.fresh_graph_names(leaves, std::slice::from_ref(&parent), &MEMBERS) { return Ok(None); }
        let credit = match self.batch_member_credit_at(IoClass::Data, &MEMBERS, count, false, true) {
            Ok(credit) if credit.len() == MEMBERS.len() => credit,
            Ok(_) | Err(StoreError::NoSpace) => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut encode = Some(encode);
        let Some((receipts, graph)) = self.plan_host_graph(IoClass::Data, &MEMBERS, credit, leaves, &[parent],
            |_, rows| encode.take().expect("one mirrored parent")(rows))? else { return Ok(None); };
        let mut slots = [(ObjectKey::default(), &[][..], &[][..]); GRAPH_OBJECTS];
        let rows = graph.rows(&receipts, leaves, &mut slots);
        let mut quotes = [(0, 0, 0); 2];
        for idx in MEMBERS {
            let store = self.devices[idx].store();
            let bytes = rows.iter().try_fold(0u64, |sum, &(_, payload, wire)| {
                sum.checked_add(store.payload_append_cost(payload.len() as u64))?
                    .checked_add(store.payload_append_cost(wire.len() as u64))
            }).ok_or(StoreError::NoSpace)?;
            let Some((capacity, free)) = store.pool_member_append_capacity() else { return Ok(None); };
            // File credit is replica-equivalent. Preserve each raw Data
            // floor and charge this graph in full on both members.
            if bytes > paid || bytes > data_append_credit(capacity, free) { return Ok(None); }
            let Some(start) = store.host_prefix_offset(bytes) else { return Ok(None); };
            let Some(birth) = store.raw_member_next_record() else { return Ok(None); };
            quotes[idx] = (start, bytes, birth);
        }
        let Some(offer) = host.reserve(Lane::Barrier).map_err(|error| {
            self.raw_store_mutation_allowed.fence_transition();
            io_error("reserve hosted mirror append barrier", path(), error)
        })? else { return Err(super::FileBodyWait::new(Lane::Barrier, None).error()); };
        self.validate_receipt_generation_high_water()?;
        self.close_joined_rebuild_reader();
        let result = (|| {
            let [(a, alen, abirth), (b, blen, bbirth)] = quotes;
            let left = self.devices[0].store_mut().stage_host_prefix(a, alen, abirth, rows)?;
            let right = self.devices[1].store_mut().stage_host_prefix(b, blen, bbirth, rows)?;
            if !self.raw_store_mutation_allowed.begin_host_selection() {
                return Err(invalid("hosted mirror lost its exact append turn"));
            }
            self.next_placement_receipt_generation = next_generation;
            let pending = left.post(offer, path())?;
            right.reserve_peer(&left)?;
            Ok(PendingHostBody {
                owner: Arc::clone(&self.raw_store_mutation_allowed), host: host.clone(), _turn: turn,
                private_volume: false,
                posted: Some(PostedBody { io: BodyIo::Pending(pending), class: IoClass::Data, receipts,
                    placement: Placement::MirrorPrefix(MirrorPrefix {
                        prefixes: Box::new([left, right]), first_done: false, ceiling, next_generation,
                    }) }),
            })
        })();
        if result.is_err() { self.raw_store_mutation_allowed.fence_transition(); }
        result.map(Some)
    }

    fn check_host_mirror_file(&self, host: &HostIo, mirror: &MirrorPrefix, receipts: &[PlacementReceipt]) -> Result<()> {
        if host.lost() || !self.host_selector_busy() || !self.has_host_mirror_file_layout()
            || self.next_placement_receipt_generation != mirror.next_generation
            || self.reserved_placement_receipt_generation_through != mirror.ceiling
            || receipts.iter().any(|receipt| receipt.epoch != self.placement_epoch
                || !self.hosted_exact_targets(receipt, &MEMBERS)
                || self.raw_mirror_split_omission(receipt.object_key).is_some())
        { return Err(invalid("hosted mirror lost its exact Pool placement authority")); }
        Ok(())
    }

    /// The original left request proved no write. The right hold must
    /// still be unposted, and both media predecessors must match before
    /// either staged hold is released.
    pub(super) fn cancel_unwritten_host_mirror(&mut self, host: &HostIo, mirror: MirrorPrefix,
        receipts: &[PlacementReceipt], terminal: &Pending,
    ) -> Result<()> {
        if mirror.first_done { return Err(invalid("mirror mate cannot cancel a completed first leg")); }
        self.check_host_mirror_file(host, &mirror, receipts)?;
        self.validate_receipt_generation_high_water()?;
        let [left, right] = *mirror.prefixes;
        let left = self.devices[0].store_mut().verify_unwritten_host_prefix(left, Some(terminal))?;
        let right = self.devices[1].store_mut().verify_unwritten_host_prefix(right, None)?;
        if host.lost() { return Err(invalid("unwritten mirror prefix lost its original host")); }
        self.devices[0].store_mut().release_unwritten_host_prefix(left)?;
        self.devices[1].store_mut().release_unwritten_host_prefix(right)?;
        Ok(())
    }

    // Invoked only after consuming Done from the exact current Pending.
    // Caller owns all attempted-error fencing. Keep the port through the mate.
    pub(super) fn advance_host_mirror(
        &mut self, body: &mut PendingHostBody, mut mirror: MirrorPrefix, receipts: Vec<PlacementReceipt>, previous: Pending,
    ) -> Result<Option<Vec<PlacementReceipt>>> {
        self.check_host_mirror_file(&body.host, &mirror, &receipts)?;
        self.devices[0].store().recheck_host_prefix(&mirror.prefixes[0], true)?;
        self.devices[1].store().recheck_host_prefix(&mirror.prefixes[1], mirror.first_done)?;
        if !mirror.first_done {
            let offer = previous.continue_barrier()
                .map_err(|error| io_error("advance hosted mirror barrier", path(), error))?;
            let pending = mirror.prefixes[1].post(offer, path())?;
            mirror.first_done = true;
            body.posted = Some(PostedBody { io: BodyIo::Pending(pending), class: IoClass::Data, receipts,
                placement: Placement::MirrorPrefix(mirror) });
            return Ok(None);
        }

        // Neither first-member Done nor a visible frame is a published
        // mirror. Both range images have synced and verified at this point.
        self.validate_receipt_generation_high_water()?;
        for idx in MEMBERS { self.devices[idx].store().verify_raw_receipt_selector()?; }
        let [left, right] = *mirror.prefixes;
        self.devices[0].store_mut().finish_host_prefix(left)?;
        self.devices[1].store_mut().finish_host_prefix(right)?;
        for idx in MEMBERS {
            for receipt in &receipts {
                self.record_device_write_result(idx, receipt.payload_len as usize, true);
            }
        }
        self.ensure_writable_owner("finish hosted mirrored file")?;
        self.raw_store_mutation_allowed.finish_host_selection();
        Ok(Some(receipts))
    }
}
