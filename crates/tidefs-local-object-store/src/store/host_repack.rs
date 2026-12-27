// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Paid retaining relocation. Only the exact original owner may select it.
use super::*;
use crate::host_io::{Completion, HostIo, Lane};
use std::time::{Duration, Instant};

struct RepackFailure {
    error: StoreError,
    refund: bool,
    fence: bool,
}

impl RepackFailure {
    fn fenced(error: StoreError) -> Self { Self { error, refund: false, fence: true } }

    fn write(error: StoreError) -> Self {
        Self { refund: LocalObjectStore::raw_checkpoint_copy_retry(&error), error, fence: false }
    }

    fn defer(path: &Path) -> Self {
        Self { error: io_error("defer hosted relocation", path, io::ErrorKind::WouldBlock.into()),
            refund: true, fence: false }
    }

    fn predecessor(error: StoreError) -> Self {
        let refund = matches!(error, StoreError::Io { .. });
        Self { error, refund, fence: !refund }
    }
}

#[must_use = "join the exact repack or fence its import"]
pub(crate) struct ReservedRawRepack {
    gate: Arc<RawMutationGate>,
    file: File,
    path: PathBuf,
    limit: u64,
    active: raw_span::Active,
    receipt: raw_receipt_selection::Selection,
    frontier: (u64, u64),
    index: Arc<RwLock<StoreIndex>>,
    history: Arc<RwLock<StoreHistory>>,
    retired: Arc<RwLock<BTreeSet<u64>>>,
    generation: Arc<AtomicU64>,
    frozen: u64,
    plan: Option<RawCheckpointPlan>,
    attempt: Option<RawCheckpointAttempt>,
    staged: Option<std::result::Result<StagedRepack, RepackFailure>>,
    joined: bool,
}

struct StagedRepack {
    plan: RawCheckpointPlan,
    lifetimes: BTreeMap<ReclaimObjectKey, ReceiptBoundPhysicalLifetime>,
}

fn invalid(reason: &'static str) -> StoreError { StoreError::InvalidOptions { reason } }

impl ReservedRawRepack {
    fn current(&self) -> bool {
        self.gate.owns(PhysicalDuty::Repack)
            && self.generation.load(Ordering::Acquire) == self.frozen
    }

    /// Run once on the current management thread, outside the mutable
    /// owner. Rejoin even on a known transfer failure so Store can return
    /// or spend the original attempt. Drop without rejoin fences instead.
    pub(crate) fn run(&mut self, host: &HostIo) {
        let Some(plan) = self.plan.take() else {
            self.gate.fence_transition();
            return;
        };
        // Keep both gates closed until the exact owner consumes the result.
        // Fencing here would short-circuit upper rejoin and hide the original
        // I/O error behind its generic "already fenced" check.
        self.staged = Some(self.stage(plan, host));
    }

    fn relocate(&self, host: &HostIo, file: &File, path: &Path, to: ObjectLocation, source: VerifiedRepackImage)
        -> std::result::Result<InventoryInstall, RepackFailure>
    {
        if !self.current() || host.lost() {
            return Err(RepackFailure::fenced(invalid("relocation lost its paid turn")));
        }
        let offer = host.reserve(Lane::Rebalance)
            .map_err(|error| RepackFailure::fenced(io_error("reserve relocation destination", path, error)))?
            .ok_or_else(|| RepackFailure::defer(path))?;
        let VerifiedRepackImage { header, image, payload } = source;
        let (metadata, witness) = {
            let (frame, witness) = LocalObjectStore::inventory_only_frame(to, header, &image[payload.clone()])
                .map_err(RepackFailure::fenced)?;
            (frame.relocation_metadata(), witness)
        };
        let mut pending = offer.relocate(file, to.record_offset, image, payload, &metadata)
            .map_err(|error| {
                if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) && !host.lost() {
                    RepackFailure::defer(path)
                } else { RepackFailure::fenced(io_error("post relocation destination", path, error)) }
            })?;
        match pending.wait_until(Instant::now() + Duration::from_secs(30)) {
            Ok(Completion::Done) if !host.lost() && self.current() => Ok(witness),
            Err(error) if pending.terminal() && !host.lost() && self.current() => {
                Err(RepackFailure::write(io_error("stage inventory-only record", path, error)))
            }
            Err(error) => Err(RepackFailure::fenced(io_error("collect relocation destination", path, error))),
            Ok(_) => Err(RepackFailure::fenced(invalid("relocation lost terminal custody"))),
        }
    }

    fn stage(&self, mut plan: RawCheckpointPlan, host: &HostIo)
        -> std::result::Result<StagedRepack, RepackFailure>
    {
        if !self.current() || host.lost() {
            return Err(RepackFailure::fenced(invalid("repack lost raw custody before staging")));
        }
        let lifetimes = build_receipt_bound_physical_lifetime_index(&plan.projected)
            .map_err(|error| RepackFailure { error, refund: false, fence: false })?;
        let (file, path, limit) = (&self.file, &self.path, self.limit);
        let once = RawPositionedIo::SingleAttempt;
        file.sync_data().map_err(|error| RepackFailure::fenced(io_error("sync raw records before checkpoint", path, error)))?;
        let replay_limit = if plan.replay_unselected_tail || self.active.has_empty_checkpoint(self.frontier.0) {
            limit
        } else {
            let mut stop = [0xff; RECORD_HEADER_LEN];
            once.read_at(file, &mut stop, self.frontier.0)
                .map_err(|error| RepackFailure::predecessor(io_error("block_device_compact_read_tail_terminator", path, error)))?;
            if stop != [0; RECORD_HEADER_LEN] {
                return Err(RepackFailure::fenced(invalid(RAW_TAIL_TERMINATOR_CHANGED)));
            }
            self.frontier.0
        };
        LocalObjectStore::verify_raw_checkpoint_image(file, path, limit, self.active,
            replay_limit, self.frontier, self.receipt, &self.index.read().unwrap(), &self.history.read().unwrap(),
            &self.retired.read().unwrap(), &RawMirrorOmissions::new(), &RawIntentShadow::new(), true)
            .map_err(RepackFailure::predecessor)?;
        let mut installed = Vec::with_capacity(plan.copies.len());
        let captured = if let Some((i, source)) = plan.repack_source.take() {
            let source = source.map_err(|error| {
                let refund = LocalObjectStore::raw_checkpoint_copy_retry(&error);
                let fence = !matches!(error, StoreError::Io { .. });
                RepackFailure { error, refund, fence }
            })?;
            // Stage the captured pair first. A full/busy Rebalance port
            // must not leave other copies staged by this attempt. All
            // destinations were already proved pairwise disjoint.
            installed.push(self.relocate(host, file, path, plan.copies[i].1, source)?);
            Some(i)
        } else { None };
        for (i, (from, to)) in plan.copies.iter().copied().enumerate() {
            if captured == Some(i) { continue; }
            if !self.current() || host.lost() {
                return Err(RepackFailure::fenced(invalid("repack lost raw custody before a remaining copy")));
            }
            #[cfg(test)]
            INLINE_RELOCATION_READS.set(INLINE_RELOCATION_READS.get() + 1);
            let source = LocalObjectStore::read_raw_record_tail_with_read(file, path, limit, from, once)
                .and_then(|source| source.into_verified_record(path, from))
                .map_err(|error| {
                    let refund = LocalObjectStore::raw_checkpoint_copy_retry(&error);
                    let fence = !matches!(error, StoreError::Io { .. });
                    RepackFailure { error, refund, fence }
                })?;
            installed.push(LocalObjectStore::write_inventory_only_put(file, path, to, source.header, &source.payload)
                .map_err(RepackFailure::write)?);
        }
        if !self.current() || host.lost() {
            return Err(RepackFailure::fenced(invalid("repack lost raw custody before inventory")));
        }
        let positioned = if self.active.epoch() != 0 { once } else { RawPositionedIo::Recovery };
        plan.transition.stage(file, path, positioned).map_err(|error| {
            let refund = matches!(positioned, RawPositionedIo::SingleAttempt) && raw_span::short_inventory_stage(&error);
            RepackFailure { error, refund, fence: !refund }
        })?;
        file.sync_data().map_err(|error| RepackFailure::fenced(io_error("sync raw member inventory", path, error)))?;
        for copy in installed { copy.verify_readback(file, path, limit).map_err(RepackFailure::fenced)?; }
        plan.transition.verify_prepared(file, path, positioned).map_err(RepackFailure::fenced)?;
        Ok(StagedRepack { plan, lifetimes })
    }
}

impl Drop for ReservedRawRepack {
    fn drop(&mut self) {
        // Never open the read world on unknown publication or on a wrong
        // owner. Cold import owns repair; the old live generation stays shut.
        if !self.joined { self.gate.fence_transition(); }
    }
}

impl LocalObjectStore {
    pub(super) fn can_stage_hosted_repack(&self) -> bool {
        self.raw_mirror_omissions.is_empty() && self.raw_intent_shadow.is_empty()
            && self.hosted_prefix_hold.is_none() && self.hosted_checkpoint_hold.is_none()
            && self.prepared_receipt_activation.is_none() && self.funded_prefix_end.is_none()
            && self.pool_raw_mutation_allowed.as_ref().is_some_and(|gate| gate.allows_mutation() && !gate.host_selecting())
    }

    pub(super) fn hosted_repack_plan_supported(&self, plan: &RawCheckpointPlan) -> bool {
        plan.verify_live_predecessor && !plan.copies.is_empty() && plan.completed.is_empty()
            && plan.omitted_keys.is_empty() && plan.mirror_omissions.is_empty()
            && !self.raw_checkpoint_conflicts(plan)
    }

    pub(crate) fn reserve_hosted_idle_repack(&mut self, observed: ObservedRawRepack) -> Result<Option<ReservedRawRepack>> {
        if !self.hosted_idle_repack_current(&observed) { return Ok(None); }
        self.reserve_hosted_repack_plan(observed.plan)
    }

    pub(super) fn reserve_hosted_repack_plan(&mut self, plan: RawCheckpointPlan) -> Result<Option<ReservedRawRepack>> {
        self.ensure_writable("reserve paid raw repack")?;
        self.ensure_pool_raw_mutation_allowed()?;
        let Some(active) = self.raw_span.filter(|active| active.selector() == plan.selector) else { return Ok(None); };
        let Some(receipt) = self.raw_receipt_selection else { return Ok(None); };
        if (self.current_offset, self.next_sequence) != plan.frontier || !self.raw_checkpoint_authority_ready()
            || !self.can_stage_hosted_repack() || !self.hosted_repack_plan_supported(&plan) || plan.repack_source.is_none()
        { return Ok(None); }
        let Some(gate) = self.pool_raw_mutation_allowed.clone() else { return Ok(None); };
        let Some(file) = self.lend_maintenance_file()? else { return Ok(None); };
        if !gate.acquire(PhysicalDuty::Repack) { return Ok(None); }
        let unit = RawReadLease::PIN_MASK + 1;
        let closed = self.raw_read_generation.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            // Refuse existing pins and reserve a second generation so that
            // even a source captured during staging cannot pin after join.
            (state & RawReadLease::PIN_MASK == 0).then(|| state.checked_add(2 * unit)).flatten()
                .map(|upper| (upper - unit) | RawReadLease::EXCLUSIVE)
        });
        let Ok(old) = closed else { gate.release(PhysicalDuty::Repack); return Ok(None); };
        let frozen = (old + unit) | RawReadLease::EXCLUSIVE;
        let Some(attempt) = self.record_raw_checkpoint_attempt(None, true) else {
            self.raw_read_generation.store(old + 2 * unit, Ordering::Release);
            gate.release(PhysicalDuty::Repack);
            return Ok(None);
        };
        Ok(Some(ReservedRawRepack {
            gate, file, path: self.root.clone(), limit: self.capacity_bytes(), active, receipt, frontier: plan.frontier,
            index: Arc::clone(&self.index), history: Arc::clone(&self.history), retired: Arc::clone(&self.retired_raw_births),
            generation: Arc::clone(&self.raw_read_generation), frozen, plan: Some(plan), attempt: Some(attempt),
            staged: None, joined: false,
        }))
    }

    pub(crate) fn join_hosted_idle_repack(&mut self, mut work: ReservedRawRepack) -> Result<u64> {
        if !self.pool_raw_mutation_allowed.as_ref().is_some_and(|gate| Arc::ptr_eq(gate, &work.gate))
            || !Arc::ptr_eq(&self.raw_read_generation, &work.generation)
        { return Err(invalid("paid raw repack belongs to another import")); }
        // Preserve the original I/O result even if the run already fenced.
        let outcome = work.staged.take().ok_or_else(|| invalid("paid raw repack was not run"))?;
        let staged = match outcome {
            Err(failure) if failure.fence => {
                self.fence_raw_checkpoint_predecessor();
                return Err(failure.error);
            }
            other => other,
        };
        if !work.current() || self.capacity_bytes() != work.limit
            || (self.current_offset, self.next_sequence) != work.frontier
            || self.raw_span.is_none_or(|active| active.selector() != work.active.selector() || active.identity() != work.active.identity())
            || self.raw_receipt_selection != Some(work.receipt)
            || !Arc::ptr_eq(&self.index, &work.index) || !Arc::ptr_eq(&self.history, &work.history)
            || !Arc::ptr_eq(&self.retired_raw_births, &work.retired) || !self.raw_checkpoint_authority_ready()
        { return Err(invalid("paid raw repack lost its exact settled predecessor")); }
        let bytes = match staged {
            Ok(StagedRepack { plan, lifetimes }) => {
                if self.raw_checkpoint_conflicts(&plan) { return Err(invalid("paid raw repack lost its reserved destinations")); }
                work.receipt.verify_checkpoint_predecessor(&self.current_file, &self.root)
                    .inspect_err(|_| self.fence_raw_checkpoint_predecessor())?;
                let keeps_append = plan.transition.keeps_append;
                let bytes = plan.transition.checkpoint_bytes();
                let positioned = if work.active.epoch() != 0 { RawPositionedIo::SingleAttempt } else { RawPositionedIo::Recovery };
                self.raw_span_transition_uncertain = true;
                let next = plan.transition.publish_staged(&self.current_file, &self.root, positioned)
                    .inspect_err(|_| self.fence_raw_checkpoint_predecessor())?;
                if !keeps_append { self.current_offset = next.start; }
                self.raw_span = Some(next);
                self.raw_span_transition_uncertain = false;
                self.replace_index(plan.index);
                *self.history.write().unwrap() = plan.projected;
                *self.retired_raw_births.write().unwrap() = plan.retained_retirements;
                self.raw_mirror_omissions = plan.mirror_omissions;
                self.receipt_bound_physical_lifetimes = lifetimes;
                if let Some(range) = plan.hosted_runway { self.accept_hosted_checkpoint_runway(range); }
                Ok(bytes)
            }
            Err(failure) => {
                if failure.refund { self.refund_raw_checkpoint_attempt(work.attempt.take().expect("paid raw repack")); }
                match failure.error {
                    StoreError::Io { operation: "defer hosted relocation", .. } => Ok(0),
                    error => Err(error),
                }
            }
        };
        // Owner and read generation change only after the joined outcome.
        let reopened = (work.frozen & !RawReadLease::PIN_MASK) + (RawReadLease::PIN_MASK + 1);
        self.raw_read_generation.store(reopened, Ordering::Release);
        work.joined = true;
        work.gate.release(PhysicalDuty::Repack);
        bytes
    }
}
