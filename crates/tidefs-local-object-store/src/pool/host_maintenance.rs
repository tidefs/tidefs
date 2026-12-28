// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Maintenance observations are not a physical release or write grant.
//! Only a paid repack or a replacement with an exact pending death can
//! take a physical write outside the owner.
use super::*;
use crate::host_io::{Completion, HostIo, Image, Lane, Pending, MAX_IMAGE};
use crate::store::{io_error, LeasedRawRecord, RawReadLease};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

const OBSERVATION_TIME: Duration = Duration::from_secs(30);

// Keep the readiness wait local to the detached caller. No host poll is
// performed by an owner turn, and retries share the same absolute deadline.
fn await_observation(pending: &mut Pending, deadline: Instant) -> io::Result<Completion> {
    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    loop {
        if let Some(result) = pending.poll()? { return Ok(result); }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
        let timeout = Timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos() as _ };
        let socket = pending.readiness();
        let mut fds = [PollFd::new(&socket, PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Err(rustix::io::Errno::INTR) | Ok(_) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

struct InFlight<'a> {
    pending: Pending,
    lease: &'a mut RawReadLease,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if !self.pending.terminal() {
            self.lease.abandon_hosted_pin();
        }
    }
}

fn refusal() -> StoreError {
    StoreError::InvalidOptions { reason: "maintenance read lacks exact member authority" }
}

fn fits_maintenance_pair(body: usize, receipt: usize) -> bool {
    body != 0 && receipt != 0 && body.checked_add(receipt).is_some_and(|len| len <= MAX_IMAGE)
}

impl<const N: usize> PreparedMemberMetadata<N> {
    fn maintenance_image(&mut self, host: &HostIo, lane: Lane, ranges: [(u64, usize); 2], deadline: Instant)
        -> Result<Option<Image>>
    {
        let Some(reader) = &self.maintenance_reader else { return Ok(None); };
        let file = reader.loan(host)?;
        let path = Path::new("host maintenance read");
        if Instant::now() >= deadline {
            return Err(io_error("maintenance observation expired before post", path, io::ErrorKind::TimedOut.into()));
        }
        let offer = host.reserve(lane).map_err(|e| io_error("reserve maintenance read", path, e))?
            .ok_or_else(|| io_error("busy maintenance lane", path, io::ErrorKind::WouldBlock.into()))?;
        let pending = offer.read(file, ranges)
            .map_err(|e| io_error("post maintenance read", path, e))?;
        let mut active = InFlight { pending, lease: &mut self.lease };
        let Completion::Read(image) = await_observation(&mut active.pending, deadline)
            .map_err(|e| io_error("collect maintenance read", path, e))? else { return Err(refusal()); };
        if host.lost() { return Err(refusal()); }
        Ok(Some(image))
    }

    fn verify_maintenance_frame(&self, record: &LeasedRawRecord, image: &[u8]) -> Result<Option<Vec<u8>>> {
        let result = self.lease.verify_positioned_frame(record, image);
        Ok(self.accounting.observe(result)?.map(|(bytes, _)| bytes))
    }

    fn maintenance_frame(&mut self, host: &HostIo, lane: Lane, index: usize, receipt: bool, deadline: Instant)
        -> Result<Option<Vec<u8>>>
    {
        let record = if receipt { &self.slots[index].copy } else { &self.slots[index].payload };
        let (_, offset, length) = self.lease.positioned_frame(record).ok_or_else(refusal)?;
        if length > MAX_IMAGE {
            // A legal inline reclaim envelope can fill MAX_IMAGE before
            // framing. This exception is only for the Trim payload path.
            if lane != Lane::Trim { return Ok(None); }
            if receipt || length > MAX_IMAGE + crate::record_wire::RECORD_OVERHEAD_BYTES as usize { return Err(refusal()); }
            let mut frame = Vec::with_capacity(length);
            while frame.len() < length {
                let at = offset.checked_add(frame.len() as u64).ok_or_else(refusal)?;
                let len = (length - frame.len()).min(MAX_IMAGE);
                let Some(image) = self.maintenance_image(host, lane, [(at, len), (0, 0)], deadline)?
                    else { return Ok(None); };
                if image.len() != len { return Err(refusal()); }
                frame.extend_from_slice(&image);
            }
            return self.verify_maintenance_frame(&self.slots[index].payload, &frame);
        }
        let Some(image) = self.maintenance_image(host, lane, [(offset, length), (0, 0)], deadline)?
            else { return Ok(None); };
        let record = if receipt { &self.slots[index].copy } else { &self.slots[index].payload };
        self.verify_maintenance_frame(record, &image)
    }

    fn maintenance_slot(&mut self, host: &HostIo, lane: Lane, index: usize, deadline: Instant)
        -> Result<Option<(Vec<u8>, PlacementReceipt)>>
    {
        let Some(raw) = self.maintenance_frame(host, lane, index, true, deadline)? else { return Ok(None); };
        let receipt = decode_strict_receipt(&raw, self.slots[index].key)?;
        let [target] = receipt.targets.as_slice() else { return Err(refusal()); };
        if receipt.policy != (PoolRedundancyPolicy::Replicated { copies: 1 })
            || receipt.epoch != self.epoch || target.device_guid != self.device_guid
            || receipt.payload_len != self.slots[index].payload.stored_len()
        {
            return Err(refusal());
        }
        // The first receipt must authorize the body before any body I/O.
        // Then gather the body and receipt reread in one bounded image.
        let slot = &self.slots[index];
        let (_, body, body_len) = self.lease.positioned_frame(&slot.payload).ok_or_else(refusal)?;
        let (_, copy, copy_len) = self.lease.positioned_frame(&slot.copy).ok_or_else(refusal)?;
        let (bytes, current) = if fits_maintenance_pair(body_len, copy_len) {
            let Some(image) = self.maintenance_image(host, lane, [(body, body_len), (copy, copy_len)], deadline)?
                else { return Ok(None); };
            let slot = &self.slots[index];
            let (body_frame, copy_frame) = image.split_at_checked(body_len).ok_or_else(refusal)?;
            let Some(bytes) = self.verify_maintenance_frame(&slot.payload, body_frame)?
                else { return Ok(None); };
            verify_detached_payload(&bytes, &receipt)?;
            let Some(current) = self.verify_maintenance_frame(&slot.copy, copy_frame)?
                else { return Ok(None); };
            (bytes, current)
        } else {
            let Some(bytes) = self.maintenance_frame(host, lane, index, false, deadline)? else { return Ok(None); };
            verify_detached_payload(&bytes, &receipt)?;
            let Some(current) = self.maintenance_frame(host, lane, index, true, deadline)? else { return Ok(None); };
            (bytes, current)
        };
        if current != raw && decode_strict_receipt(&current, self.slots[index].key)? != receipt {
            return Err(refusal());
        }
        Ok(Some((bytes, receipt)))
    }
}

impl Pool {
    /// Reclaim envelopes and their pages do not use the foreground
    /// detached metadata quota. An unavailable hosted position is not
    /// permission to read it through a different carrier.
    pub fn prepare_hosted_reclaim_slots<const N: usize>(&self, keys: [ObjectKey; N], wire_limit: usize)
        -> Result<Option<([RawReceiptIdentity; N], PreparedMemberMetadata<N>)>>
    {
        if !(1..=MAX_IMAGE).contains(&wire_limit) { return Err(refusal()); }
        if self.host_selector_busy() || !self.hosted_reclaim_member_online() { return Ok(None); }
        // Distinguish an unsupported exact slot from pin contention. Never
        // infer absence from an offline, parked or unsettled member.
        let member = self.devices[0].store();
        for key in keys {
            let Some(birth) = self.raw_receipt_identity(IoClass::Metadata, key) else {
                if member.hosted_read_slots_available() { return Err(refusal()); }
                return Ok(None);
            };
            if birth.payload.payload_len > wire_limit as u64 || birth.receipt.payload_len > 4096 {
                return Err(refusal());
            }
        }
        let Some((births, read)) = self.prepare_maintenance_slots(keys, wire_limit as u64)?
            else { return Ok(None); };
        if !read.eligible_for_reclaim() { return Err(refusal()); }
        Ok(Some((births, read)))
    }
}

impl PreparedMemberMetadata<2> {
    /// Two content records under the same shared pin. Keep per-record
    /// authority checks and count only complete observations.
    pub fn scrub_pair(mut self, host: &HostIo) -> Result<Option<[(Vec<u8>, PlacementReceipt); 2]>> {
        let deadline = Instant::now() + OBSERVATION_TIME;
        let Some(first) = self.maintenance_slot(host, Lane::Scrub, 0, deadline)? else { return Ok(None); };
        self.maintenance_budget.observe_host_scrub();
        let Some(second) = self.maintenance_slot(host, Lane::Scrub, 1, deadline)? else { return Ok(None); };
        self.maintenance_budget.observe_host_scrub();
        Ok(Some([first, second]))
    }

    /// Checked source for the live-root protection walk before retiring old
    /// placements. Re-read each receipt around its exact payload; the owner
    /// must still compare both births and authenticate the canonical root.
    pub fn read_reclaim_envelope(self, host: &HostIo) -> Result<Option<[Vec<u8>; 2]>> {
        self.protection_pair(host, Lane::Trim)
    }

    fn protection_pair(mut self, host: &HostIo, lane: Lane) -> Result<Option<[Vec<u8>; 2]>> {
        let deadline = Instant::now() + OBSERVATION_TIME;
        let Some((a, _)) = self.maintenance_slot(host, lane, 0, deadline)? else { return Ok(None); };
        let Some((b, _)) = self.maintenance_slot(host, lane, 1, deadline)? else { return Ok(None); };
        Ok(Some([a, b]))
    }

}

impl<const N: usize> PreparedMemberMetadata<N> {
    /// A scan observation only. The caller must rematch the exact record
    /// pair and selected mounted state after reacquiring the owner.
    pub fn eligible_for_host_scan(&self) -> bool {
        self.maintenance_reader.is_some() && self.slots.iter().all(|slot| {
            [&slot.payload, &slot.copy].into_iter().all(|record| {
                self.lease.positioned_frame(record).is_some_and(|(_, _, len)| len <= MAX_IMAGE)
            })
        })
    }

    fn eligible_for_reclaim(&self) -> bool {
        self.maintenance_reader.is_some() && self.slots.iter().all(|slot| {
            self.lease.positioned_frame(&slot.payload).is_some_and(|(_, _, len)| {
                len <= MAX_IMAGE + crate::record_wire::RECORD_OVERHEAD_BYTES as usize
            }) && self.lease.positioned_frame(&slot.copy).is_some_and(|(_, _, len)| len <= MAX_IMAGE)
        })
    }

}

impl PreparedMemberMetadata {
    pub fn read_reclaim_page(mut self, host: &HostIo) -> Result<Option<Vec<u8>>> {
        Ok(self.maintenance_slot(host, Lane::Trim, 0, Instant::now() + OBSERVATION_TIME)?
            .map(|(bytes, _)| bytes))
    }

    pub fn scrub_slot(mut self, host: &HostIo) -> Result<Option<(Vec<u8>, PlacementReceipt)>> {
        let observed = self.maintenance_slot(host, Lane::Scrub, 0, Instant::now() + OBSERVATION_TIME)?;
        if observed.is_some() { self.maintenance_budget.observe_host_scrub(); }
        Ok(observed)
    }
}

/// One source from the actual planned relocation list. The private plan
/// still has no write reservation or publication authority while detached.
pub struct PreparedIdleRepack {
    root: [u8; 32],
    plan: crate::store::PreparedRawRepack,
}

pub struct ObservedIdleRepack {
    root: [u8; 32],
    plan: crate::store::ObservedRawRepack,
    host: HostIo,
}

/// Keep the same import and original publication turn across the
/// physical copy. The Store's guard drops before that turn on abandonment.
#[must_use = "join the exact reserved repack even after a transfer error"]
pub struct ReservedIdleRepack {
    plan: crate::store::ReservedRawRepack,
    root: [u8; 32],
    receipt: ([u8; 16], u64, u64),
    turn: crate::pool::transactions::CheckpointTurn,
}

impl ReservedIdleRepack {
    pub fn turn(&self) -> &crate::pool::transactions::CheckpointTurn { &self.turn }

    pub fn run(&mut self) {
        if let Some(host) = self.turn.publication_host() { self.plan.run(host); }
    }
}

impl PreparedIdleRepack {
    pub fn read(self, host: &HostIo) -> Result<ObservedIdleRepack> {
        let plan = self.plan.observe(|reader, offset, len, lease| {
            let file = reader.loan(host)?;
            let path = Path::new("host idle repack source");
            let deadline = Instant::now() + OBSERVATION_TIME;
            let offer = host.reserve(Lane::Rebalance)
                .map_err(|error| io_error("reserve repack source", path, error))?
                .ok_or_else(|| io_error("busy repack source", path, io::ErrorKind::WouldBlock.into()))?;
            let pending = offer.read(file, [(offset, len), (0, 0)])
                .map_err(|error| io_error("post repack source", path, error))?;
            let mut active = InFlight { pending, lease };
            let result = await_observation(&mut active.pending, deadline);
            if host.lost() { return Err(refusal()); }
            match result {
                Ok(Completion::Read(image)) => Ok(Ok(image)),
                // Preserve the existing relocation read failure path, but
                // only after the provider terminal proves it released the pin.
                Err(error) if active.pending.terminal() => {
                    Ok(Err(io_error("read_exact_at record", path, error)))
                }
                Err(error) => Err(io_error("collect repack source", path, error)),
                Ok(_) => Err(refusal()),
            }
        })?;
        Ok(ObservedIdleRepack { root: self.root, plan, host: host.clone() })
    }
}

impl Pool {
    pub fn prepare_hosted_idle_repack(&self, expected_root: [u8; 32]) -> Result<Option<PreparedIdleRepack>> {
        if !self.raw_idle_consolidation_due(crate::store::RawRepack::Idle) { return Ok(None); }
        Ok(self.devices[0].store().prepare_hosted_idle_repack()?
            .map(|plan| PreparedIdleRepack { root: expected_root, plan }))
    }

    pub fn reserve_hosted_idle_repack(&mut self, expected_root: [u8; 32], observed: ObservedIdleRepack,
        turn: crate::pool::transactions::CheckpointTurn)
        -> Result<Option<ReservedIdleRepack>>
    {
        self.require_host(&observed.host)?;
        if !turn.is_maintenance() || !turn.belongs_to(&observed.host) || turn.publication_host().is_none() || observed.root != expected_root
            || !self.raw_idle_consolidation_due(crate::store::RawRepack::Idle)
            || !self.devices[0].store().hosted_idle_repack_current(&observed.plan)
        { return Ok(None); }
        // Source bytes never stand in for the canonical Runtime root and
        // current receipt. Re-observe both after the unlocked interval.
        let Some(proof) = self.check_raw_pool_checkpoint_projection(Self::canonical_root_key(), |bytes| {
            digest32(bytes) == expected_root
        })? else { return Ok(None); };
        let receipt = (proof.pool_guid, proof.epoch, proof.generation);
        if turn.publication_host().is_none() { return Ok(None); }
        Ok(self.devices[0].store_mut().reserve_hosted_idle_repack(observed.plan)?
            .map(|plan| ReservedIdleRepack { plan, root: expected_root, receipt, turn }))
    }

    pub fn join_hosted_idle_repack(&mut self, expected_root: [u8; 32], work: ReservedIdleRepack) -> Result<u64> {
        if work.turn.publication_host().is_none() || !work.turn.permits_follower()
            || !self.has_single_raw_checkpoint_inventory() || !self.raw_checkpoint_roster_ready()
            || !self.pending_deletions.is_empty() || work.root != expected_root
            || !self.check_raw_pool_checkpoint_projection(Self::canonical_root_key(), |bytes| {
                digest32(bytes) == expected_root
            })?.is_some_and(|proof| (proof.pool_guid, proof.epoch, proof.generation) == work.receipt)
            || work.turn.publication_host().is_none()
        {
            return Err(StoreError::InvalidOptions { reason: "idle relocation lost the original Pool root or writer" });
        }
        // Recheck the same turn after Store's final predecessor reads and
        // again before adopting the two durable choices.
        let ReservedIdleRepack { plan, turn, .. } = work;
        self.devices[0].store_mut().join_hosted_idle_repack(plan, || turn.publication_host().is_some())
    }
}

/// A second, independent read of both exact targets selected by the
/// initial comparison. This carries read custody only, never write credit.
pub struct RepairTargetRefresh {
    receipt: PlacementReceipt,
    targets: [PinnedRepairTarget; 2],
}

struct PinnedRepairTarget {
    birth: RawReceiptIdentity,
    location: LeasedRawRecord,
    reader: Arc<crate::store::HostedReader>,
    lease: RawReadLease,
    accounting: Arc<crate::device::SingleReadAccounting>,
}

/// Private observations can only become evidence after owner rejoin.
pub struct ObservedRepairTargets {
    receipt: PlacementReceipt,
    targets: Option<Vec<ReplicatedTargetEvidence>>,
    bindings: [(RawReceiptIdentity, LeasedRawRecord); 2],
}

impl PinnedRepairTarget {
    fn observe(mut self, host: &HostIo, receipt: &PlacementReceipt,
               target: &PlacementReceiptTarget, deadline: Instant)
        -> Result<((RawReceiptIdentity, LeasedRawRecord), Option<ReplicatedTargetEvidence>)>
    {
        let (_, start, len) = self.lease.positioned_frame(&self.location).ok_or_else(refusal)?;
        let file = self.reader.loan(host)?;
        let path = Path::new("host repair target refresh");
        if Instant::now() >= deadline { return Err(refusal()); }
        let offer = host.reserve(Lane::Scrub).map_err(|error| io_error("reserve repair target", path, error))?
            .ok_or_else(|| io_error("busy repair target", path, io::ErrorKind::WouldBlock.into()))?;
        let pending = offer.read(file, [(start, len), (0, 0)])
            .map_err(|error| io_error("post repair target", path, error))?;
        let outcome = {
            let mut active = InFlight { pending, lease: &mut self.lease };
            let Completion::Read(image) = await_observation(&mut active.pending, deadline)
                .map_err(|error| io_error("collect repair target", path, error))?
                else { return Err(refusal()); };
            if host.lost() { return Err(refusal()); }
            // Bytes from one member are never substituted for the other.
            // Only a completed frame can yield the ordinary target outcome;
            // a refusal, transport error or historical transform cannot.
            let checked = self.accounting.observe(active.lease.verify_positioned_frame(&self.location, &image));
            match checked {
                Ok(None) => None, // A historical transform still needs Device::get.
                result => Some(Pool::repair_target_evidence(receipt, target,
                    result.map(|row| row.map(|(payload, _)| payload)))),
            }
        };
        Ok(((self.birth, self.location), outcome))
    }
}

impl RepairTargetRefresh {
    pub fn observe(self, host: &HostIo) -> Result<ObservedRepairTargets> {
        let Self { receipt, targets: [left, right] } = self;
        let [first, second] = receipt.targets.as_slice() else { return Err(refusal()); };
        let deadline = Instant::now() + OBSERVATION_TIME;
        let (left_binding, left) = left.observe(host, &receipt, first, deadline)?;
        let (right_binding, right) = right.observe(host, &receipt, second, deadline)?;
        let targets = left.zip(right).map(|(left, right)| {
            let mut rows = vec![left, right];
            rows.sort_by_key(|target| target.target.device_index);
            rows
        });
        Ok(ObservedRepairTargets {
            receipt, targets,
            bindings: [left_binding, right_binding],
        })
    }
}

impl ObservedRepairTargets {
    pub fn rejoin(self, pool: &Pool) -> Result<Option<ReplicatedReceiptEvidence>> {
        let key = self.receipt.object_key;
        if !pool.can_refresh_repair_targets() { return Err(refusal()); }
        for (target, (birth, record)) in self.receipt.targets.iter().zip(&self.bindings) {
            let index = pool.resolve_receipt_target(target).ok_or_else(refusal)?;
            let member = pool.devices[index].store();
            if pool.repair_target_birth(index, key) != Some(*birth) || !record.checksum_is_current(member) {
                return Err(refusal());
            }
        }
        // Placement-copy authority is still established by the original
        // strict owner reader, not inferred from the payload digests.
        let (current, exact) = pool.observe_current_placement_receipt_strict(&[0, 1], key, false)?;
        if current.as_ref() != Some(&self.receipt) { return Err(refusal()); }
        pool.verify_observed_receipt_target_copies(&self.receipt, exact)?;
        Ok(self.targets.map(|targets| ReplicatedReceiptEvidence { receipt: self.receipt, targets }))
    }
}

impl Pool {
    fn can_refresh_repair_targets(&self) -> bool {
        self.has_complete_raw_protection_mirror()
            && self.expected_device_count == 2
            && self.class_map.get(IoClass::Data) == [0, 1]
            && self.device_guids == self.durable_device_guids
            && self.device_label_indices.as_slice() == [0, 1]
            && !self.locked && !self.read_only
            && self.allocation_fenced_device_guid.is_none()
            && self.receipt_generation_authority_state == ReceiptGenerationAuthorityState::Converged
            && !self.mutation_requires_reopen() && !self.host_selector_busy()
            && !self.missing_member_rebuild_active && self.replacement.is_none()
            && self.replacement_evidence.is_none() && self.device_removal_marker.is_none()
    }

    fn repair_target_birth(&self, index: usize, key: ObjectKey) -> Option<RawReceiptIdentity> {
        let (payload, receipt) = self.devices.get(index)?.store()
            .raw_evidence_locations(key, placement_receipt_object_key(key))?;
        Some(RawReceiptIdentity { member: self.device_guids[index], topology: self.placement_epoch, payload, receipt })
    }

    pub fn capture_repair_targets(&self, receipt: &PlacementReceipt) -> Result<Option<RepairTargetRefresh>> {
        if !self.can_refresh_repair_targets()
            || receipt.policy != self.properties.redundancy_policy || receipt.epoch != self.placement_epoch
            || crate::store::is_strict_pool_authority_key(receipt.object_key)
        { return Ok(None); }
        let [left, right] = receipt.targets.as_slice() else { return Err(refusal()); };
        let left_index = self.resolve_receipt_target(left).ok_or_else(refusal)?;
        let right_index = self.resolve_receipt_target(right).ok_or_else(refusal)?;
        if left_index == right_index { return Err(refusal()); }
        let pin = |index: usize| -> Result<Option<PinnedRepairTarget>> {
            let device @ Device::Single(single) = &self.devices[index] else { return Ok(None); };
            if !device.has_single_raw_receipt_slot() { return Ok(None); }
            let member = device.store();
            let Some(birth) = self.repair_target_birth(index, receipt.object_key) else { return Ok(None); };
            let Some(raw) = member.raw_read_source()? else { return Ok(None); };
            let Some(reader) = raw.hosted_file.clone() else { return Ok(None); };
            let Some((lease, location)) = member.lease_published_repair_record(receipt.object_key, receipt.payload_len)
                else { return Ok(None); };
            if !location.is_at(birth.payload)
                || lease.positioned_frame(&location).is_none_or(|(_, _, n)| n > MAX_IMAGE)
            { return Ok(None); }
            Ok(Some(PinnedRepairTarget { birth, location, reader, lease, accounting: single.read_accounting() }))
        };
        let Some(left) = pin(left_index)? else { return Ok(None); };
        let Some(right) = pin(right_index)? else { return Ok(None); };
        Ok(Some(RepairTargetRefresh { receipt: receipt.clone(), targets: [left, right] }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maintenance_gather_prices_whole_frames_including_receipt() {
        assert!(fits_maintenance_pair(MAX_IMAGE - 4096, 4096));
        assert!(!fits_maintenance_pair(MAX_IMAGE - 4095, 4096));
        assert!(!fits_maintenance_pair(usize::MAX, 1));
        assert!(!fits_maintenance_pair(0, 4096));
    }
}

/// The scrub verdict is evidence, not permission to overwrite the bad
/// location. The existing repair publisher first reserves its generation
/// and names that exact predecessor in its durable pending-death entry.
#[must_use]
pub enum RepairStep<T> {
    Complete(ReplicatedRepairResult),
    Pending(T),
}

#[must_use = "a posted replacement must be joined or fence its import"]
pub struct ReservedRepair {
    write: crate::device::ReservedRepairWrite,
    repair: PreparedRepair,
    births: [RawReceiptIdentity; 2],
    turn: crate::pool::transactions::CheckpointTurn,
}

impl ReservedRepair {
    pub fn turn(&self) -> &crate::pool::transactions::CheckpointTurn { &self.turn }

    pub fn run(&mut self) {
        if self.turn.publication_host().is_some() { self.write.run(); }
    }

    pub fn abandon(self) -> ReplicatedRepairFailure {
        self.repair.progress.failure(StoreError::InvalidOptions { reason: "lost mounted repair custody" })
    }
}

impl Pool {
    pub fn reserve_mounted_repair(&mut self, turn: crate::pool::transactions::CheckpointTurn,
        previous: &PlacementReceipt, source: u32, target: u32,
    ) -> std::result::Result<RepairStep<ReservedRepair>, ReplicatedRepairFailure> {
        let lost = || StoreError::InvalidOptions { reason: "mounted repair lost its original publication turn" };
        let Some(host) = turn.publication_host().filter(|_| turn.is_maintenance()) else {
            return Err(ReplicatedRepairProgress::new().failure(lost()));
        };
        self.require_host(host).map_err(|error| ReplicatedRepairProgress::new().failure(error))?;
        let key = previous.object_key;
        let repair = self.prepare_replicated_repair(IoClass::Data, key, previous, source, target)?;
        let Some(host) = turn.publication_host() else { return Err(repair.progress.failure(lost())); };
        if self.can_refresh_repair_targets() && !crate::store::is_strict_pool_authority_key(key) {
            if let (Some(a), Some(b)) = (self.repair_target_birth(0, key), self.repair_target_birth(1, key)) {
                let index = repair.obsolete_target.device_index;
                if [a, b][index].payload != repair.target_lifetime.location {
                    return Err(repair.progress.failure(lost()));
                }
                // The queue insertion *stages* a raw delta. Unlike the
                // ordinary locked put, a detached append cannot rely on its
                // subsequent target sync to establish that predecessor.
                // Publish the exact death before lending the append stop.
                self.devices[index].sync_strict_pool_authority()
                    .map_err(|error| repair.progress.failure(error))?;
                if turn.publication_host().is_none() || self.repair_target_birth(0, key) != Some(a)
                    || self.repair_target_birth(1, key) != Some(b)
                    || self.devices[index].store().receipt_bound_dead_object_entry_pool_internal(
                        &repair.obsolete_target.reclaim_object_id) != Some(repair.pending_entry)
                { return Err(repair.progress.failure(lost())); }
                match self.devices[index].reserve_repair_write(
                    host, repair.target_lifetime, repair.pending_entry, &repair.source_payload,
                ) {
                    Ok(Some(write)) => return Ok(RepairStep::Pending(ReservedRepair { write, repair, births: [a, b], turn })),
                    Ok(None) => (),
                    Err(error) => {
                        if !crate::store::repair_body_is_backpressure(&error) {
                            self.record_device_write_result(index, repair.source_payload.len(), false);
                        }
                        return Err(repair.progress.failure(error));
                    }
                }
            }
        }
        // Unsupported before a physical offer only. Do not retry the
        // generation, death enqueue, or upload on an ambiguous transfer.
        if turn.publication_host().is_none() { return Err(repair.progress.failure(lost())); }
        self.put_prepared_repair(repair).map(RepairStep::Complete)
    }

    fn recheck_repair_reservation(&self, work: &ReservedRepair) -> Result<()> {
        let repair = &work.repair;
        let target = repair.obsolete_target.device_index;
        let changed = || StoreError::InvalidOptions { reason: "reserved repair predecessor or receipt changed" };
        if work.turn.publication_host().is_none() || self.mutation_requires_reopen()
            || self.device_guids != self.durable_device_guids || self.device_guids.len() != 2
            || self.devices.len() != 2 || self.class_map.get(repair.class) != repair.indices.as_slice()
            || self.placement_epoch != repair.previous_receipt.epoch || self.read_only || self.locked
            || self.allocation_fenced_device_guid.is_some() || self.replacement.is_some()
            || self.device_removal_marker.is_some() || self.replacement_evidence.is_some()
            || self.missing_member_rebuild_active || self.pool_guid != repair.pending_entry.dataset_uuid
            || self.receipt_generation_authority_state != ReceiptGenerationAuthorityState::Converged
        { return Err(changed()); }
        for (index, birth) in work.births.iter().enumerate() {
            if self.repair_target_birth(index, repair.key).as_ref() != Some(birth) { return Err(changed()); }
            let row = self.devices[index].store().receipt_bound_dead_object_entry_pool_internal(
                &repair.obsolete_target.reclaim_object_id,
            );
            if row != (index == target).then_some(repair.pending_entry) { return Err(changed()); }
        }
        if self.devices[target].store().current_receipt_bound_physical_lifetime_pool_internal(repair.key)?
            != repair.target_lifetime { return Err(changed()); }
        let (receipt, reads) = self.observe_current_placement_receipt_strict(&repair.indices, repair.key, true)?;
        if receipt.as_ref() != Some(&repair.previous_receipt) { return Err(changed()); }
        self.verify_observed_receipt_target_copies(&repair.previous_receipt, reads)?;
        self.ensure_receipt_replay_authority(&repair.replacement_receipt)?;
        if work.turn.publication_host().is_none() { return Err(changed()); }
        Ok(())
    }

    pub fn join_mounted_repair(&mut self, work: ReservedRepair)
        -> std::result::Result<ReplicatedRepairResult, ReplicatedRepairFailure>
    {
        // The unjoined device guard fences the import on loss of authority.
        self.recheck_repair_reservation(&work).map_err(|error| work.repair.progress.failure(error))?;
        let ReservedRepair { write, repair, turn, .. } = work;
        let index = repair.obsolete_target.device_index;
        let result = self.devices[index].join_repair_write(write, &repair.source_payload);
        if result.as_ref().is_err_and(crate::store::repair_body_is_backpressure) {
            return Err(repair.progress.failure(result.unwrap_err()));
        }
        if result.is_ok() && turn.publication_host().is_none() {
            self.raw_store_mutation_allowed.fence_transition();
            return Err(repair.progress.failure(StoreError::InvalidOptions { reason: "lost writer before target sync" }));
        }
        // This is the ordinary target accounting, strict sync, full readback,
        // receipt publication, obsolete-target attachment and final verify.
        self.finish_replicated_repair(repair, result)
    }
}
