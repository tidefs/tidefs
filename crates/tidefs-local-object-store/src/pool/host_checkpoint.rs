// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Detached prepare and selection for a funded ordinary raw checkpoint.
use super::*;
use super::transactions::{CheckpointCustody, CheckpointTurn};
use crate::host_io::{Completion, HostIo, Offer, Pending};
use crate::store::{io_error, RawHostCheckpoint, ReadbackSlots};
use std::os::fd::BorrowedFd;

/// The semantic owner specifies what must survive the cut. Only the
/// physical publisher may resolve that into member order and barriers.
pub enum CheckpointProtection {
    Selected,
    Readback { root: ObjectKey, table: ObjectKey },
    MirrorInventory { predecessor: [u8; 32] },
    MirrorHandoff { predecessor: [u8; 32] },
}

/// One outstanding read against the publishing cut. The worker cannot
/// choose either slot. The original turn, not a second reader registration,
/// excludes reuse and pays for the receipt and payload together.
#[derive(Clone, Copy)]
struct Observation {
    member: usize,
    births: [(u64, u64); 2],
}

impl Observation {
    fn positions(pair: super::host_record::Pair) -> [(u64, u64); 2] {
        [pair.0, pair.1].map(|at| (at.record_offset, at.sequence))
    }

    fn post(pool: &Pool, host: &HostIo, offer: Offer, roster: &[usize], member: usize,
        receipt: &PlacementReceipt) -> Result<(Self, Pending)>
    {
        let key = receipt.object_key;
        if !offer.reserved_by(host) || !roster.contains(&member) || !pool.checkpoint_targets(receipt, roster)
            || pool.pending_deletions.has_subject(key) || receipt.epoch != pool.placement_epoch
            || receipt.generation > pool.reserved_placement_receipt_generation_through
        { return Err(invalid("dependency lost its placement authority")); }
        pool.refuse_unfinished_raw_mirror_retirement(key)?;
        let store = pool.devices[member].store();
        let (file, bounds, pair, _) = store.checkpoint_view(host, key, placement_receipt_object_key(key))?;
        let [Some(payload), Some(wire)] = [pair.0, pair.1].map(|at| bounds.hosted_range(at))
            else { return Err(invalid("checkpoint dependency outside member")); };
        let read = offer.read(file, [payload, wire])
            .map_err(|error| io_error("post checkpoint dependency", path(), error))?;
        Ok((Self { member, births: Self::positions(pair) }, read))
    }

    /// Both a pre-selection dependency and a post-selection pair are
    /// owned by the same ticket. Never infer identity from the byte count.
    fn take<'a>(self, pool: &Pool, host: &HostIo, key: ObjectKey, input: &mut &'a [u8])
        -> Result<(&'a [u8], PlacementReceipt)>
    {
        let error = || invalid("checkpoint dependency changed during verification");
        let store = pool.devices[self.member].store();
        let (_, bounds, pair, slots) = store.checkpoint_view(host, key, placement_receipt_object_key(key))?;
        if Self::positions(pair) != self.births || pool.pending_deletions.has_subject(key) { return Err(error()); }
        let (_, n) = bounds.hosted_range(pair.0).ok_or_else(error)?;
        let (_, m) = bounds.hosted_range(pair.1).ok_or_else(error)?;
        let (image, rest) = input.split_at_checked(n.checked_add(m).ok_or_else(error)?).ok_or_else(error)?;
        let (bytes, wire, _) = super::host_record::verify_pair(&bounds, pair, n, image, Some((&slots[0], &slots[1])))?;
        let receipt = decode_strict_receipt(wire, key)?;
        verify_detached_payload(bytes, &receipt)?;
        *input = rest;
        Ok((bytes, receipt))
    }

    fn verify(self, pool: &Pool, host: &HostIo, expected: &[u8], receipt: &PlacementReceipt,
        mut image: &[u8]) -> Result<()>
    {
        let (bytes, observed) = self.take(pool, host, receipt.object_key, &mut image)?;
        if !image.is_empty() || bytes != expected || &observed != receipt {
            return Err(invalid("checkpoint dependency differs from its submitted record"));
        }
        Ok(())
    }
}

/// Pre-publication walk of an already installed graph. While reading,
/// retain both the exact checkpoint ticket and the prior-file exclusion.
/// No receipt is returned as permission to publish a different closure.
#[must_use]
pub struct PendingGraphCheck {
    pending: Option<Pending>,
    owner: Arc<RawMutationGate>,
    host: HostIo,
    turn: Option<CheckpointTurn>,
    receipts: Vec<PlacementReceipt>,
    index: usize,
    check: Observation,
}

impl PendingGraphCheck {
    pub fn readiness(&self) -> BorrowedFd<'_> {
        self.pending.as_ref().expect("checkpoint verification is terminal").readiness()
    }
}

impl Drop for PendingGraphCheck {
    fn drop(&mut self) {
        // An unaccounted loan has to revoke this import before releasing
        // the exclusion. No selector has been sent by this walk.
        if self.pending.as_ref().is_some_and(|p| !p.terminal()) {
            self.owner.fence_transition();
            self.host.disconnect();
        }
        if self.turn.is_some() { self.owner.finish_observation(); }
    }
}

impl Pool {
    pub fn post_graph_check(&self, turn: CheckpointTurn, receipts: Vec<PlacementReceipt>)
        -> Result<PendingGraphCheck>
    {
        let error = || invalid("paid graph lost its checkpoint turn");
        let host = turn.publication_host().ok_or_else(error)?.clone();
        self.require_host(&host)?;
        self.ensure_writable_owner("verify paid checkpoint graph")?;
        if !self.has_host_checkpoint_layout(&[0]) || receipts.is_empty()
            || receipts.len() > LocalObjectStore::MAX_RAW_BODY_OBJECTS
            || receipts.iter().any(|receipt| self.raw_receipt_identity(IoClass::Data, receipt.object_key).is_none())
        { return Err(error()); }
        let offer = turn.take_barrier().ok_or_else(error)?;
        let owner = Arc::clone(&self.raw_store_mutation_allowed);
        if !owner.begin_observation() { return Err(error()); }
        let (check, pending) = Observation::post(self, &host, offer, &[0], 0, &receipts[0])
            .inspect_err(|_| owner.finish_observation())?;
        Ok(PendingGraphCheck { pending: Some(pending), owner, host, turn: Some(turn), receipts, index: 0, check })
    }

    /// Advance at most one pair. Restoring the original offer does not
    /// authorize selection; the semantic owner must validate and price the
    /// remaining closure again under that very turn.
    pub fn collect_graph_check(&self, job: &mut PendingGraphCheck, objects: &[(ObjectKey, Vec<u8>)])
        -> Result<Option<(CheckpointTurn, Vec<PlacementReceipt>)>>
    {
        let error = || invalid("paid graph lost its installed dependencies");
        if !Arc::ptr_eq(&self.raw_store_mutation_allowed, &job.owner) || !job.owner.observing()
            || !job.owner.allows_mutation() || job.host.lost() || !self.has_host_checkpoint_layout(&[0])
            || objects.len() != job.receipts.len()
        { return Err(error()); }
        let pending = job.pending.as_mut().ok_or_else(error)?;
        match pending.poll().map_err(|e| io_error("collect checkpoint dependency", path(), e))? {
            None => return Ok(None),
            Some(Completion::Read(image)) => {
                let (key, bytes) = &objects[job.index];
                let receipt = &job.receipts[job.index];
                if *key != receipt.object_key || receipt.epoch != self.placement_epoch { return Err(error()); }
                job.check.verify(self, &job.host, bytes, receipt, &image)?;
            }
            Some(_) => return Err(error()),
        }
        let offer = job.pending.take().ok_or_else(error)?.continue_barrier()
            .map_err(|e| io_error("advance paid checkpoint graph", path(), e))?;
        job.index += 1;
        if let Some(next) = job.receipts.get(job.index) {
            let (check, pending) = Observation::post(self, &job.host, offer, &[0], 0, next)?;
            job.check = check;
            job.pending = Some(pending);
            return Ok(None);
        }
        if !job.turn.as_mut().ok_or_else(error)?.restore_checked_barrier(offer) { return Err(error()); }
        let turn = job.turn.take().ok_or_else(error)?;
        job.owner.finish_observation();
        Ok(Some((turn, std::mem::take(&mut job.receipts))))
    }
}

struct ReusedDependency {
    bytes: Vec<u8>,
    receipt: PlacementReceipt,
}

// These duties are mutually exclusive. In particular a full mirror
// handoff cannot be replaced by a single selected member's readback.
enum Return {
    Plain,
    Pairs { keys: [ObjectKey; 2], slots: ReadbackSlots, length: usize },
    Handoff([ObsoletePhysicalPlacement; 2]),
}

#[derive(Clone, Copy)]
enum Phase {
    Prepare(usize),
    Recheck(usize, Observation),
    Inspect { chosen: bool, marker: (u64, u64) },
    Select(usize),
    Handoff(usize),
    Finished { birth: u64 },
    Aborted,
}

/// The Pool is not lent to the provider. This ticket owns only the exact
/// append and selecting witnesses, the copied member descriptor and port.
#[must_use = "collect the original hosted checkpoint or fence its import"]
pub struct PendingHostCheckpoint {
    owner: Arc<RawMutationGate>,
    host: HostIo,
    custody: Option<CheckpointCustody>,
    pending: Option<Pending>,
    raw: Vec<RawHostCheckpoint>,
    roster: &'static [usize],
    ceiling: u64,
    receipt: PlacementReceipt,
    duty: Return,
    reused: Vec<ReusedDependency>,
    fresh: Vec<usize>,
    phase: Phase,
    // The logical owner can consume this exact final barrier once.
    full: Option<(u64, [u64; 2])>,
}

impl PendingHostCheckpoint {
    /// Physical selection alone cannot start the filesystem commit tail:
    /// it may still owe a checked return to the semantic owner.
    pub fn settled(&self) -> bool {
        matches!(self.phase, Phase::Finished { .. }) && self.pending.is_none()
    }

    pub fn readiness(&self) -> BorrowedFd<'_> {
        self.pending.as_ref().filter(|pending| !pending.terminal())
            .expect("hosted checkpoint has no in-flight barrier").readiness()
    }

    /// Fence a pending selection before returning WORK, the port or any
    /// member hold. A completed flight only loses its reusable sync evidence.
    pub fn abort(&mut self) {
        self.full = None;
        if self.custody.is_none() {
            self.phase = Phase::Aborted;
            self.pending.take();
            return;
        }
        // A checked terminal errno retires the exact loan, not the
        // publication debt. A stale turn, local validation error or lost
        // reply still requires disconnect before releasing any resource.
        let returned = self.pending.as_ref().is_some_and(Pending::reported_failure) && self.current_turn();
        self.owner.fence_transition();
        if !returned { self.host.disconnect(); }
        self.pending.take();
        self.raw.clear();
        if let Some(ticket) = self.custody.take() {
            if returned { ticket.release_returned(); }
        }
        self.phase = Phase::Aborted;
    }

    fn current_turn(&self) -> bool {
        self.custody.as_ref().is_some_and(CheckpointCustody::current)
    }

    fn observe_reused(&mut self, pool: &Pool, row: usize, member: usize) -> Result<()> {
        let offer = self.next_barrier()?;
        let (check, pending) = Observation::post(pool, &self.host, offer, self.roster,
            self.roster[member], &self.reused[row].receipt)?;
        self.phase = Phase::Recheck(row, check);
        self.pending = Some(pending);
        Ok(())
    }

    fn next_barrier(&mut self) -> Result<Offer> {
        if !self.current_turn() { return Err(invalid("hosted checkpoint lost its checkpoint turn")); }
        self.pending.take().ok_or_else(|| invalid("missing hosted barrier lease"))?
            .continue_barrier().map_err(|error| io_error("advance hosted barrier lease", path(), error))
    }

    fn observe_member(&mut self, pool: &Pool, chosen: bool) -> Result<bool> {
        let offer = self.next_barrier()?;
        let pairs = match &mut self.duty {
            Return::Pairs { keys, slots, .. } if chosen => Some((*keys, slots)),
            _ => None,
        };
        let (pending, marker) = pool.devices[0].store().observe_checkpoint(
            &self.host, &self.raw[0], offer, chosen, pairs,
        )?;
        self.pending = Some(pending);
        self.phase = Phase::Inspect { chosen, marker };
        Ok(false)
    }

    fn finish(&mut self) {
        if !matches!(self.duty, Return::Pairs { .. }) { self.pending.take(); }
        // Preserve the actual selected receipt, not a position computed
        // from the end of the append (which can include reclaim rows).
        self.phase = Phase::Finished { birth: self.raw[0].birth() };
        self.raw.clear();
        self.custody.take().expect("terminal checkpoint custody").release_returned();
    }
}

impl Drop for PendingHostCheckpoint {
    fn drop(&mut self) {
        self.abort();
    }
}

fn path() -> &'static Path { Path::new("host canonical checkpoint barrier") }
fn invalid(reason: &'static str) -> StoreError { StoreError::InvalidOptions { reason } }

impl Pool {
    /// Advisory carrier eligibility only. The caller still owns the
    /// retirement contract and must price the exact admitted checkpoint.
    pub fn host_canonical_checkpoint_layout_supported(&self) -> bool {
        self.has_host_checkpoint_layout(&[0]) || self.has_host_checkpoint_layout(&[0, 1])
    }

    fn has_host_checkpoint_layout(&self, roster: &[usize]) -> bool {
        if roster == [0, 1] {
            return !self.read_only && self.has_host_mirror_file_layout();
        }
        !self.read_only && self.has_single_raw_checkpoint_inventory()
            && self.has_complete_raw_canonical_roster(IoClass::Data, Self::canonical_root_key(), &[0])
            && self.properties.low_watermark_bytes == 0
            && self.persisted_label_epoch == Some(self.placement_epoch)
            && self.devices[0].is_online_direct_member()
            && self.pending_deletions.is_empty()
            && self.label_lifecycle.is_none()
            && self.config.devices.first().is_some_and(|member| {
                member.encryption.is_none() && member.compression.is_none()
            })
    }

    /// One admission decision for a fully funded root. A file proposal
    /// can require a particular predecessor: if that hold has gone away,
    /// the request cannot be upgraded to an ordinary guarded writer here.
    /// The Store independently certifies the exact live grant on transfer.
    pub fn try_host_checkpoint(&self, host: &HostIo, required: Option<&super::PreparingFile>)
        -> Option<crate::pool::transactions::CheckpointTurn>
    {
        self.require_host(host).ok()?;
        let transactions = host.transactions();
        if required.is_none() {
            if let Some(turn) = transactions.try_checkpoint() { return Some(turn); }
        }
        let prior = self.prior_file.as_ref()?;
        if required.is_some_and(|file| !prior.same(&file.0))
            || self.host_selector_busy() || !self.has_host_checkpoint_layout(&[0]) { return None; }
        transactions.cut_over_file()
    }
}

impl FundedCheckpoint<'_, '_> {
    /// One closure and exactly one live Pool ticket. The funded plan
    /// covers the graph and the selected root, including its peer floor.
    pub fn post_host_checkpoint<Image: Into<CanonicalImage>>(
        self, turn: &CheckpointTurn, protection: CheckpointProtection,
        encode: impl FnOnce(BTreeMap<[u8; 16], u64>) -> Image,
    ) -> Result<Option<(PendingHostCheckpoint, Option<CheckpointCharge>)>> {
        let Self { pool, entries, budget, plan } = self;
        let CheckpointBudget::Combined(protected_data) = budget else { return Ok(None); };
        let checkpoint_funding::Plan { root, members, roster: funded } = plan;
        let len = root.len;
        let Some(host) = turn.publication_host() else {
            pool.raw_store_mutation_allowed.fence_transition();
            return Err(invalid("hosted canonical checkpoint lost its turn"));
        };
        pool.require_host(host)?;
        use CheckpointProtection::*;
        let pairs = match protection {
            Readback { root, table } => Some([root, table]),
            _ => None,
        };
        let (roster, expected_predecessor_digest, handoff): (&'static [usize], _, _) = match protection {
            Selected | Readback { .. } => (&[0], None, false),
            MirrorInventory { predecessor } => (&[0, 1], Some(predecessor), false),
            MirrorHandoff { predecessor } => (&[0, 1], Some(predecessor), true),
        };
        pool.ensure_writable_owner("post hosted canonical checkpoint")?;
        if pool.raw_store_mutation_allowed.host_selecting() {
            return Err(io_error("wait for hosted canonical selector", path(), std::io::ErrorKind::WouldBlock.into()));
        }
        if entries.is_empty() || roster != funded || !pool.has_host_checkpoint_layout(roster)
        { return Ok(None); }
        if host.lost() {
            pool.raw_store_mutation_allowed.fence_transition();
            return Err(invalid("hosted canonical checkpoint lost its import"));
        }
        let mut custody = turn.claim_checkpoint()
            .ok_or_else(|| invalid("hosted canonical checkpoint has no live checkpoint turn"))?;
        let key = root.key;
        let mirror = roster == [0, 1];
        let pending_bytes = if handoff { LocalObjectStore::root_handoff_append_cost() / 2 } else { 0 };
        let mut prior = if custody.prior_file() {
            let Some(key) = pool.prior_file.as_ref() else { return Ok(None); };
            if mirror { return Ok(None); }
            let Some(certificate) = pool.devices[0].store().certify_prior_body(key) else { return Ok(None); };
            Some(certificate)
        } else { None };
        let mut firsts = [0; 2];
        for &idx in roster {
            let store = pool.devices[idx].store();
            let charge = members[idx];
            let bound = charge.framed.saturating_add(pending_bytes);
            if bound > MAX_SHARED_PREPARE_BYTES
                || store.hosted_checkpoint_offset_with_prior(bound.saturating_add(pending_bytes), prior.as_ref()).is_none()
                || handoff && !store.full_sync_only_barriers_raw_member()
                || !charge.fits_prefix(store, mirror, protected_data)
            { return Ok(None); }
            firsts[idx] = store.raw_member_next_record().ok_or_else(|| invalid("hosted checkpoint requires a raw append frontier"))?;
        }
        let Some(predecessor) = root.predecessor.as_ref().filter(|prior| prior.epoch == pool.placement_epoch) else { return Ok(None); };
        if mirror {
            if !pool.checkpoint_targets(predecessor, roster)
                || expected_predecessor_digest != Some(predecessor.payload_digest)
            { return Ok(None); }
            pool.verify_mirror_checkpoint_predecessor(predecessor)?;
        }
        let obsolete = if handoff {
            // A recoverable hidden predecessor is not the lifetime being
            // enqueued. The ordinary serial path handles that case.
            if pool.devices.iter().any(|member| member.store().raw_replacement_predecessor_locations(key).is_none()) {
                return Ok(None);
            }
            let placements = pool.obsolete_physical_placements(predecessor)?;
            let [left, right] = placements.as_slice() else { return Ok(None); };
            if [left, right].into_iter().enumerate().any(|(idx, row)| {
                row.device_index != idx || row.object_key != key
                    || !pool.devices[idx].store().can_host_pending_root_reclaim(row.reclaim_object_id)
            }) { return Ok(None); }
            Some([*left, *right])
        } else { None };
        pool.validate_receipt_generation_high_water()?;
        pool.check_write_admission(IoClass::Data, len as u64)?;
        let mut unique = BTreeMap::new();
        for &(dependency, bytes) in entries {
            if crate::is_pool_placement_scan_internal_key(dependency)
                || crate::store::is_pool_pending_deletion_key(dependency)
                || (handoff && crate::store::is_dead_object_reclaim_entry_state_key(dependency))
            { return Err(invalid("hosted canonical dependency uses a reserved key")); }
            if unique.insert(dependency, bytes).is_some_and(|previous| previous != bytes) {
                return Err(invalid("hosted canonical dependency repeats a key with different bytes"));
            }
        }
        let duty = if let Some(rows) = obsolete {
            Return::Handoff(rows)
        } else if mirror {
            Return::Plain
        } else {
            let shape = if let Some([root, table]) = pairs {
                // The table is a previously settled input, not a row of
                // this append. The typed root, fresh or reused, must be one.
                if unique.contains_key(&table) { return Ok(None); }
                let Some(bytes) = unique.get(&root) else { return Ok(None); };
                Some((bytes.len(), table))
            } else { None };
            if !pool.devices[0].store().fits_checkpoint_return(host, shape)? { return Ok(None); }
            match pairs {
                Some(keys) => Return::Pairs { keys, slots: Default::default(), length: 0 },
                None => Return::Plain,
            }
        };
        let mut reused = Vec::new();
        let mut absent = Vec::new();
        let mut physical_names = BTreeSet::from([key, placement_receipt_object_key(key)]);
        for (dependency, bytes) in unique {
            if (mirror || prior.is_some()) && (!physical_names.insert(dependency)
                || !physical_names.insert(placement_receipt_object_key(dependency)))
            { return Err(invalid("hosted checkpoint has overlapping physical names")); }
            match pool.read_prepublication_input(IoClass::Data, dependency)? {
                Some((current, receipt)) if current.as_slice() == bytes => {
                    if !pool.checkpoint_targets(&receipt, roster) || receipt.epoch != pool.placement_epoch
                        || receipt.generation > pool.reserved_placement_receipt_generation_through
                    { return Ok(None); }
                    if mirror { pool.verify_host_mirror_dependency(&receipt, bytes, roster)?; }
                    // Price the entire recheck before the prepare write.
                    for &idx in roster {
                        let store = pool.devices[idx].store();
                        let (_, bounds, pair, _) = store.checkpoint_view(host, dependency, placement_receipt_object_key(dependency))?;
                        let [Some(payload), Some(wire)] = [pair.0, pair.1].map(|at| bounds.hosted_range(at))
                            else { return Err(invalid("checkpoint dependency outside member")); };
                        if payload.1.saturating_add(wire.1) > crate::host_io::MAX_IMAGE { return Ok(None); }
                    }
                    reused.push(ReusedDependency { bytes: current, receipt });
                }
                Some(_) => return Err(StoreError::ImmutableKeyOccupied { key: dependency }),
                None => {
                    if (mirror || prior.is_some()) && roster.iter().any(|&idx| !pool.devices[idx].store()
                        .raw_body_slots_available(dependency, placement_receipt_object_key(dependency)))
                    { return Ok(None); }
                    absent.push((dependency, bytes));
                }
            }
        }
        let mut data_credit = pool.batch_member_credit_at(IoClass::Data, roster, absent.len(), false, true)?;
        let initial_generation = pool.next_placement_receipt_generation;
        let mut wires = Vec::with_capacity(absent.len());
        for (i, &(dependency, bytes)) in absent.iter().enumerate() {
            let mut receipt = pool.plan_pool_wide_placement_with_credit(IoClass::Data, dependency,
                bytes.len(), roster, &data_credit, true)?;
            if !pool.checkpoint_targets(&receipt, roster) {
                return Err(invalid("hosted canonical dependency lost its admitted target"));
            }
            for &idx in roster {
                let left = data_credit.get_mut(&idx).ok_or(StoreError::NoSpace)?;
                *left = left.checked_sub(pool.devices[idx].payload_append_cost(bytes.len() as u64)).ok_or(StoreError::NoSpace)?;
            }
            receipt.generation = initial_generation + i as u64;
            receipt.payload_digest = digest32(bytes);
            for target in &mut receipt.targets { target.stored_digest = receipt.payload_digest; }
            pool.validate_placement_receipt_publication(&receipt, ReceiptPublicationDurability::PreflightedAbsentBatch)?;
            wires.push(receipt.encode()?);
        }
        let mut receipt = root.placement.ok_or_else(|| invalid("hosted canonical checkpoint lost its planned root"))?;
        if !pool.checkpoint_targets(&receipt, roster) { return Ok(None); }
        let mut frontiers = BTreeMap::new();
        for &idx in roster {
            let first = firsts[idx];
            let frontier = first.checked_add(2 * absent.len() as u64).ok_or(StoreError::NoSpace)?;
            // Two canonical records and, for strict handoff, the pending
            // and final attached row. The encoder still names the root birth.
            frontier.checked_add(if handoff { 4 } else { 2 }).ok_or(StoreError::NoSpace)?;
            frontiers.insert(pool.device_guids[idx], frontier);
        }
        receipt.generation = initial_generation + absent.len() as u64;
        let bytes: CanonicalImage = encode(frontiers).into();
        if bytes.len() != len { return Err(invalid("encoded canonical root size differs from its append plan")); }
        receipt.payload_digest = bytes.digest();
        let encoded = if mirror { pool.prepare_mirror_checkpoint_receipt(&mut receipt)? }
            else { pool.prepare_single_raw_checkpoint(&mut receipt, Some(predecessor))? };
        if !mirror && (encoded.len() > crate::store::CHECKPOINT_RECEIPT_LIMIT
            || wires.iter().any(|wire| wire.len() > crate::store::CHECKPOINT_RECEIPT_LIMIT))
        { return Err(invalid("checkpoint receipt outside preflighted observation limit")); }
        let rows = absent.iter().zip(&wires).map(|(&(key, bytes), wire)| (key, bytes, wire.as_slice())).collect::<Vec<_>>();
        let mut places = Vec::with_capacity(roster.len());
        for &idx in roster {
            let first = firsts[idx];
            let bound = members[idx].framed + pending_bytes;
            let store = pool.devices[idx].store();
            let prefix = rows.iter().try_fold(store.payload_append_cost(len as u64)
                .saturating_add(store.payload_append_cost(encoded.len() as u64)).saturating_add(pending_bytes), |sum, &(_, bytes, wire)| {
                sum.checked_add(store.payload_append_cost(bytes.len() as u64))?
                    .checked_add(store.payload_append_cost(wire.len() as u64))
            }).ok_or(StoreError::NoSpace)?;
            let start = store.hosted_checkpoint_offset_with_prior(prefix, prior.as_ref())
                .filter(|_| prefix <= bound).ok_or_else(|| invalid("hosted canonical append exceeds its admitted range"))?;
            places.push((idx, start, prefix, first));
        }
        if !custody.current() { return Err(invalid("hosted canonical checkpoint lost its turn before staging")); }
        // All clean shape refusals leave the offer with the admission
        // turn. After transfer, only this job can finish its barriers.
        let Some(offer) = turn.take_barrier() else {
            pool.raw_store_mutation_allowed.fence_transition();
            return Err(invalid("checkpoint lost its reserved barrier port"));
        };
        custody.begin_effects();
        let mut job = PendingHostCheckpoint {
            owner: Arc::clone(&pool.raw_store_mutation_allowed), host: host.clone(), custody: Some(custody),
            pending: None, raw: Vec::with_capacity(roster.len()), roster,
            ceiling: pool.reserved_placement_receipt_generation_through, receipt, reused, duty,
            fresh: rows.iter().map(|(_, bytes, _)| bytes.len()).collect(),
            phase: Phase::Prepare(0), full: None,
        };
        let posted = (|| {
            // High water and every target have been validated; no refill or
            // label write can sneak into the funded append.
            pool.next_placement_receipt_generation = job.receipt.generation + 1;
            pool.close_joined_rebuild_reader();
            if let Some(expected) = obsolete {
                for &(idx, start, prefix, first) in &places {
                    pool.devices[idx].store_mut().fund_host_pending_root_reclaim(start, prefix, first)?;
                }
                let staged = pool.persist_pending_obsolete_placements(predecessor, job.receipt.generation)?;
                if staged.as_slice() != expected.as_slice() {
                    return Err(invalid("hosted mirror handoff lost its exact obsolete lifetimes"));
                }
            }
            // Hold all gathered images before either provider write.
            for (idx, start, prefix, first) in places {
                let store = pool.devices[idx].store_mut();
                let raw = match (prior.take(), obsolete) {
                    (Some(prior), None) => store.stage_host_checkpoint_with_prior(start, prefix, first, &rows, &bytes, &encoded, Some(prior))?,
                    (None, Some(obsolete)) => {
                        let generation = job.receipt.generation;
                        let entry = DeadObjectEntry::new(obsolete[idx].reclaim_object_id, pool.pool_guid, generation, true, generation);
                        store.stage_host_checkpoint_with_reclaim(start, prefix, first, &rows, &bytes, &encoded, entry)?
                    }
                    (None, None) => store.stage_host_checkpoint(start, prefix, first, &rows, &bytes, &encoded)?,
                    (Some(_), Some(_)) => return Err(invalid("hosted mirror handoff cannot cut over a prior file")),
                };
                job.raw.push(raw);
            }
            let barrier = job.raw[0].barrier(true, false, path())?;
            if !job.current_turn() || !job.owner.begin_host_selection() {
                return Err(invalid("hosted canonical checkpoint lost its Pool selector ticket"));
            }
            job.pending = Some(job.raw[0].post(barrier, offer, path())?);
            RawHostCheckpoint::reserve_peers(&job.raw)
        })();
        if let Err(error) = posted {
            job.abort();
            pool.finish_host_checkpoint_attempt(&job, false);
            return Err(error);
        }
        // The layout check above excludes transforms. Physical framing
        // equals the Runtime's logical draw on this direct singleton only.
        let charge = (!mirror).then_some(CheckpointCharge {
            all_new: members[0].framed, next_root: members[0].root,
        });
        Ok(Some((job, charge)))
    }
}

impl Pool {
    pub fn collect_host_checkpoint(&mut self, job: &mut PendingHostCheckpoint) -> Result<bool> {
        if !Arc::ptr_eq(&job.owner, &self.raw_store_mutation_allowed) {
            job.abort();
            return Err(invalid("hosted canonical checkpoint belongs to a different Pool"));
        }
        if matches!(job.phase, Phase::Finished { .. } | Phase::Aborted) {
            return Err(invalid("hosted canonical checkpoint is already terminal"));
        }
        let result = self.advance_host_checkpoint(job);
        if result.is_err() {
            job.abort();
            self.finish_host_checkpoint_attempt(job, false);
        }
        result
    }

    fn advance_host_checkpoint(&mut self, job: &mut PendingHostCheckpoint) -> Result<bool> {
        self.ensure_writable_owner("collect hosted canonical checkpoint")?;
        if job.host.lost() || !job.current_turn() || !job.owner.host_selecting() || !self.has_host_checkpoint_layout(job.roster)
            || self.placement_epoch != job.receipt.epoch || !self.checkpoint_targets(&job.receipt, job.roster)
            || job.custody.as_ref().and_then(|cut| cut.next_generation(job.receipt.generation))
                != Some(self.next_placement_receipt_generation)
            || self.reserved_placement_receipt_generation_through != job.ceiling
            || job.raw.len() != job.roster.len()
        { return Err(invalid("hosted canonical checkpoint lost its exact Pool turn")); }
        match job.pending.as_mut().ok_or_else(|| invalid("missing hosted canonical completion"))?.poll() {
            Ok(None) => return Ok(false),
            Ok(Some(Completion::Done)) if matches!(job.phase, Phase::Prepare(_) | Phase::Select(_) | Phase::Handoff(_)) => {}
            Ok(Some(Completion::Read(image))) => match job.phase {
                Phase::Recheck(row, check) => {
                    let prior = &job.reused[row];
                    check.verify(self, &job.host, &prior.bytes, &prior.receipt, &image)?;
                }
                Phase::Inspect { chosen, marker } if job.roster == [0] => {
                    self.ensure_receipt_generation_authority_converged()?;
                    let (water, receipt, length) = self.devices[0].store().check_checkpoint_return(
                        &job.host, &job.raw[0], chosen, marker, &image,
                    )?;
                    let observed = decode_receipt_generation_high_water(water)?;
                    if observed.pool_guid != self.pool_guid || observed.reserved_through != job.ceiling {
                        return Err(invalid("checkpoint returned a different placement ceiling"));
                    }
                    if let Some(wire) = receipt {
                        // The Store already checked exact wire equality
                        // against the sealed gather. Check meaning as well.
                        if decode_strict_receipt(wire, job.receipt.object_key)? != job.receipt {
                            return Err(invalid("selected receipt differs from the issued placement"));
                        }
                    }
                    if let (Return::Pairs { length: n, .. }, true) = (&mut job.duty, chosen) {
                        *n = length;
                        job.pending.as_mut().expect("observed member").retain_observation(image)
                            .map_err(|error| io_error("retain checkpoint pairs", path(), error))?;
                    } else if length != 0 { return Err(invalid("unrequested checkpoint data")); }
                }
                _ => return Err(invalid("unsolicited checkpoint dependency")),
            },
            Ok(Some(_)) => return Err(invalid("unexpected hosted canonical completion")),
            Err(error) => return Err(io_error("collect hosted canonical barrier", path(), error)),
        }
        // The outstanding read has no selector rights. Rejoin the full
        // write set at each barrier and immediately before selection, not
        // once per record (which would make a mixed closure quadratic).
        if let Phase::Recheck(row, check) = job.phase {
            let (row, member) = if check.member + 1 == job.roster.len() { (row + 1, 0) }
                else { (row, check.member + 1) };
            if row < job.reused.len() {
                job.observe_reused(self, row, member)?;
                return Ok(false);
            }
        }
        if let Phase::Handoff(idx) = job.phase {
            self.validate_receipt_generation_high_water()?;
            for (i, (&member, raw)) in job.roster.iter().zip(&job.raw).enumerate() {
                self.devices[member].store().recheck_host_checkpoint_handoff(raw, i <= idx, i < idx)?;
            }
            self.devices[job.roster[idx]].store_mut().finish_host_checkpoint_handoff(&mut job.raw[idx])?;
            if idx == 0 { return Self::post_next_host_handoff(job, 1); }
            self.verify_placement_receipt_publication(job.roster, &job.receipt)?;
            job.owner.finish_host_selection();
            return self.join_host_checkpoint(job);
        }
        for (i, (&idx, raw)) in job.roster.iter().zip(&job.raw).enumerate() {
            let posted = !matches!(job.phase, Phase::Prepare(up_to) if i > up_to);
            let store = self.devices[idx].store();
            if job.roster == [0] { store.check_host_checkpoint_hold(raw, posted)?; }
            else { store.recheck_host_checkpoint(raw, posted)?; }
        }
        if let Phase::Prepare(i) = job.phase {
            self.devices[job.roster[i]].store_mut().finish_host_checkpoint_prepare(&mut job.raw[i])?;
        }
        let next = match job.phase {
            Phase::Prepare(idx) if idx + 1 < job.raw.len() => Some(Phase::Prepare(idx + 1)),
            Phase::Prepare(_) | Phase::Recheck(..) => {
                // Reused records are outside the prepared image. Only the
                // last observation may fall through to selector issue.
                if matches!(job.phase, Phase::Prepare(_)) && !job.reused.is_empty() {
                    job.observe_reused(self, 0, 0)?;
                    return Ok(false);
                }
                #[cfg(test)]
                if std::mem::take(&mut self.fail_placement_receipt_verification_once) {
                    return Err(invalid("test fault: placement receipt verification failed"));
                }
                if job.roster == [0] { return job.observe_member(self, false); }
                self.validate_receipt_generation_high_water()?;
                Some(Phase::Select(0))
            }
            Phase::Select(idx) if idx + 1 < job.raw.len() => Some(Phase::Select(idx + 1)),
            Phase::Select(_) if job.roster == [0] => return job.observe_member(self, true),
            Phase::Inspect { chosen: false, .. } => Some(Phase::Select(0)),
            Phase::Inspect { chosen: true, .. } | Phase::Select(_) => None,
            _ => return Err(invalid("unexpected canonical barrier phase")),
        };
        if let Some(phase) = next {
            let (idx, prepare) = match phase {
                Phase::Prepare(idx) => (idx, true),
                Phase::Select(idx) => (idx, false),
                _ => return Err(invalid("unexpected canonical barrier successor")),
            };
            let barrier = job.raw[idx].barrier(prepare, !prepare && job.roster == [0], path())?;
            let offer = job.next_barrier()?;
            job.pending = Some(job.raw[idx].post(barrier, offer, path())?);
            job.phase = phase;
            return Ok(false);
        }
        if job.host.lost() || !job.current_turn() { return Err(invalid("hosted canonical checkpoint lost its checkpoint turn")); }
        if job.roster != [0] { self.validate_receipt_generation_high_water()?; }
        for (&idx, raw) in job.roster.iter().zip(&job.raw) {
            self.devices[idx].store_mut().finish_host_checkpoint(raw)?;
        }
        if job.roster == [0] {
            if !self.devices[0].store().installed_host_receipt(&job.raw[0]) {
                return Err(invalid("checkpoint did not install the verified receipt"));
            }
        } else { self.verify_placement_receipt_publication(job.roster, &job.receipt)?; }
        // The existing Store attachment emitter needs the ordinary gate.
        // Unpark only under this exclusive borrow; repark before posting.
        job.owner.finish_host_selection();
        if let Return::Handoff(obsolete) = job.duty {
            self.cleanup_stale_replicated_copies(job.receipt.object_key, job.roster, &job.receipt);
            self.attach_obsolete_placement_receipt(&obsolete, &job.receipt)?;
            self.health = compute_health(&self.devices);
            self.record_health_transitions();
            if !self.has_complete_raw_protection_mirror() {
                return Err(invalid("hosted mirror handoff lost its full roster after selection"));
            }
            for (row, raw) in obsolete.iter().zip(&mut job.raw) {
                let replacement = dead_object_replacement_receipt_for_object(row.object_key, row.reclaim_object_id, &job.receipt)?;
                self.devices[row.device_index].store_mut().stage_host_checkpoint_handoff(raw, replacement)?;
            }
            if !job.current_turn() || !job.owner.begin_host_selection() {
                return Err(invalid("hosted mirror handoff lost its Pool selector ticket"));
            }
            return Self::post_next_host_handoff(job, 0);
        } else if job.roster.iter().zip(&job.raw).any(|(&idx, raw)| {
            // Coverage includes the ordinary mutation gate. Check it
            // only after returning selector custody, under this owner.
            !self.devices[idx].store().selector_covers_final_barrier(raw.birth())
        }) {
            return Err(invalid("hosted canonical selection did not cover its final barrier"));
        }
        self.join_host_checkpoint(job)
    }

    fn post_next_host_handoff(job: &mut PendingHostCheckpoint, idx: usize) -> Result<bool> {
        if job.host.lost() || !job.current_turn() || !job.owner.host_selecting() {
            return Err(invalid("hosted mirror handoff lost its original custody"));
        }
        let offer = job.next_barrier()?;
        job.pending = Some(job.raw[idx].post_handoff(offer, path())?);
        job.phase = Phase::Handoff(idx);
        Ok(false)
    }

    fn join_host_checkpoint(&mut self, job: &mut PendingHostCheckpoint) -> Result<bool> {
        if job.host.lost() || !job.current_turn() { return Err(invalid("hosted canonical checkpoint lost custody during final join")); }
        for &idx in job.roster {
            for &len in &job.fresh { self.record_device_write_result(idx, len, true); }
        }
        self.finish_host_checkpoint_attempt(job, true);
        if job.roster == [0] || matches!(job.phase, Phase::Handoff(1)) {
            let mut end = [0; 2];
            for &idx in job.roster {
                end[idx] = self.devices[idx].store().raw_member_next_record()
                    .ok_or_else(|| invalid("full checkpoint has no raw member frontier"))?;
            }
            job.full = Some((job.custody.as_ref().expect("current checkpoint").stamp(), end));
        }
        job.finish();
        Ok(true)
    }

    /// Both pairs are borrowed directly from the service result. The
    /// caller checks the selected semantic reference and table contents
    /// under the same owner, before the terminal port can be released.
    pub fn with_checkpoint_readback<T, E: From<StoreError>>(&self, job: &mut PendingHostCheckpoint,
        root: ObjectKey, digest: [u8; 32], table: ObjectKey,
        check: impl FnOnce(Option<[&[u8]; 2]>) -> std::result::Result<T, E>) -> std::result::Result<T, E>
    {
        let result = self.checkpoint_readback(job, root, digest, table).map_err(E::from).and_then(check);
        if result.is_err() {
            job.abort();
        } else {
            job.pending.take();
        }
        result
    }

    fn checkpoint_readback<'a>(&self, job: &'a PendingHostCheckpoint, root: ObjectKey,
        digest: [u8; 32], table: ObjectKey) -> Result<Option<[&'a [u8]; 2]>>
    {
        let error = || invalid("posted checkpoint lost its selected dependencies");
        if !matches!(job.phase, Phase::Finished { .. }) || job.host.lost()
            || !Arc::ptr_eq(&job.owner, &self.raw_store_mutation_allowed)
        { return Err(error()); }
        if job.roster != [0] { return Ok(None); }
        let Return::Pairs { keys, slots, length } = &job.duty else { return Err(error()); };
        let (stamp, end) = job.full.ok_or_else(error)?;
        let store = self.devices[0].store();
        if !job.host.transactions().holds_stamp(stamp) || self.placement_epoch != job.receipt.epoch
            || *keys != [root, table] || store.raw_member_next_record() != Some(end[0])
            || self.reserved_placement_receipt_generation_through != job.ceiling
        { return Err(error()); }
        let mut frames = job.pending.as_ref().and_then(Pending::observation)
            .and_then(|image| image.get(..*length)).ok_or_else(error)?;
        let mut data = [&[][..]; 2];
        for (i, &key) in keys.iter().enumerate() {
            let observation = Observation { member: 0, births: slots[i] };
            let (payload, receipt) = observation.take(self, &job.host, key, &mut frames)?;
            if !self.checkpoint_targets(&receipt, job.roster) || receipt.epoch != self.placement_epoch
                || receipt.generation > job.ceiling || i == 0 && receipt.payload_digest != digest
            { return Err(error()); }
            data[i] = payload;
        }
        if !frames.is_empty() { return Err(error()); }
        Ok(Some(data))
    }

    /// Reuse only the full sync performed by this still-held publication.
    /// A mirror owes its two attached rows, not just its selected receipts.
    /// Any later append, dirty queue or additional Store work keeps
    /// the ordinary final barrier. This never repairs a selector or retries
    /// a failed barrier. The original completion is single-use.
    pub fn try_reuse_hosted_full_sync(&mut self, job: &mut PendingHostCheckpoint) -> Result<bool> {
        if matches!(job.phase, Phase::Aborted) {
            return Err(invalid("hosted checkpoint was abandoned"));
        }
        let Some((stamp, end)) = job.full.take() else { return Ok(false); };
        let Phase::Finished { birth } = job.phase else { return Err(invalid("unfinished hosted full sync")); };
        if job.pending.is_some() || job.host.lost() || !Arc::ptr_eq(&job.owner, &self.raw_store_mutation_allowed)
            || !job.host.transactions().holds_stamp(stamp) || self.placement_epoch != job.receipt.epoch
        { return Err(invalid("lost hosted full sync authority")); }
        if !self.has_host_checkpoint_layout(job.roster) || !self.checkpoint_targets(&job.receipt, job.roster)
            || job.roster.iter().any(|&idx| {
                let store = self.devices[idx].store();
                store.raw_member_next_record() != Some(end[idx]) || store.space_accounting_dirty()
                    || !store.full_sync_only_barriers_raw_member()
            })
        { return Ok(false); }
        self.ensure_writable("complete hosted full sync")?;
        if job.roster == [0] {
            // The final operation on this uninterrupted ticket observed
            // the member controls *after* the full sync. The original
            // receipt must still be the sole selector at that frontier.
            self.ensure_receipt_generation_authority_converged()?;
            let store = self.devices[0].store();
            let at = store.location_of(canonical_root_receipt_key()).ok_or_else(|| invalid("lost selected receipt"))?;
            if !self.raw_store_mutation_allowed.allows_mutation()
                || self.reserved_placement_receipt_generation_through != job.ceiling
                || at.sequence != birth || !store.selector_covers_final_barrier(birth)
            { return Err(invalid("changed ceiling or selector after full sync")); }
            return Ok(true);
        }
        self.validate_receipt_generation_high_water()?;
        for &idx in job.roster {
            self.devices[idx].store_mut().verify_live_checkpoint_receipt_selector()?;
        }
        Ok(true)
    }

    fn verify_host_mirror_dependency(
        &self, receipt: &PlacementReceipt, bytes: &[u8], roster: &[usize],
    ) -> Result<()> {
        self.verify_placement_receipt_publication(roster, receipt)?;
        for &idx in roster {
            if self.devices[idx].get(receipt.object_key)?.as_deref() != Some(bytes) {
                return Err(invalid("hosted mirror checkpoint lost an exact reused payload copy"));
            }
        }
        Ok(())
    }

    fn finish_host_checkpoint_attempt(&mut self, job: &PendingHostCheckpoint, succeeded: bool) {
        let len = job.receipt.payload_len as usize;
        if job.roster == [0] {
            self.finish_single_raw_checkpoint_attempt(len, succeeded);
            return;
        }
        for &idx in job.roster {
            self.devices[idx].clear_prepublication_batch_readback();
            if succeeded { self.record_device_write_result(idx, len, true); }
        }
        if !succeeded {
            // A provider or rejoin error does not identify a failed disk.
            // Fence publication without evicting either target or retrying.
            self.canonical_root_selection_uncertain = true;
            self.raw_store_mutation_allowed.set_receipt_allowed(false);
        }
        self.health = compute_health(&self.devices);
        self.record_health_transitions();
    }
}
