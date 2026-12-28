// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Paid retaining relocation. Only the exact original owner may select it.
use super::*;
use crate::host_io::{Completion, HostIo, Lane};
use std::time::{Duration, Instant};

const _: () = assert!(raw_span::TARGET == crate::host_io::MAX_RELOCATION as u64);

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
    reader: Arc<HostedReader>,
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
    staged: Option<std::result::Result<RawCheckpointPlan, RepackFailure>>,
    joined: bool,
}

fn invalid(reason: &'static str) -> StoreError { StoreError::InvalidOptions { reason } }

/// A single paid host return at a time. Neither a selected base nor the
/// descriptor controls may change while this whole transaction is owned.
pub(super) struct InventoryReadback<'a> {
    reader: &'a HostedReader,
    host: &'a HostIo,
    path: &'a Path,
    offer: Option<crate::host_io::Offer>,
    deadline: Option<Instant>,
}

pub(super) enum InventoryReadFailure {
    Deferred,
    Fatal(StoreError),
}

impl From<StoreError> for InventoryReadFailure {
    fn from(error: StoreError) -> Self { Self::Fatal(error) }
}

pub(super) type InventoryResult<T> = std::result::Result<T, InventoryReadFailure>;

fn readback_resource_error(error: &io::Error) -> bool {
    use rustix::io::Errno;
    matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
        || [Errno::NOSPC, Errno::NOMEM, Errno::NOBUFS, Errno::MFILE, Errno::NFILE]
            .iter().any(|code| error.raw_os_error() == Some(code.raw_os_error()))
}

impl<'a> InventoryReadback<'a> {
    pub(super) fn new(reader: &'a HostedReader, host: &'a HostIo, path: &'a Path,
        offer: crate::host_io::Offer) -> Self
    {
        Self { reader, host, path, offer: Some(offer), deadline: None }
    }

    fn read(&mut self, offset: u64, len: usize, current: &dyn Fn() -> bool) -> InventoryResult<crate::host_io::Image> {
        let host = self.host;
        let live = || current() && !host.lost();
        if !live() { return Err(invalid("inventory readback lost its owner").into()); }
        let deadline = *self.deadline.get_or_insert_with(|| Instant::now() + Duration::from_secs(30));
        if Instant::now() >= deadline { return Err(InventoryReadFailure::Deferred); }
        let file = self.reader.loan(self.host)?;
        let offer = self.offer.take().ok_or_else(|| invalid("inventory readback lost its return"))?;
        let mut pending = match offer.read(file, [(offset, len), (0, 0)]) {
            Ok(pending) => pending,
            // Rebalance's send timeout proves no transfer. Unknown sends
            // revoke the registration before returning.
            Err(error) if live() && (readback_resource_error(&error) || error.kind() == io::ErrorKind::TimedOut) => {
                return Err(InventoryReadFailure::Deferred);
            }
            Err(error) => return Err(io_error("post retaining readback", self.path, error).into()),
        };
        // Keep the issued request and its descriptors. Intermediate poll
        // wakes only let us check cancellation; they never resend a read.
        let completion = loop {
            if !live() { return Err(invalid("inventory readback lost its owner with a request posted").into()); }
            let until = deadline.min(Instant::now() + Duration::from_millis(100));
            match pending.wait_until(until) {
                Err(error) if error.kind() == io::ErrorKind::TimedOut
                    && !pending.terminal() && Instant::now() < deadline => continue,
                result => break result,
            }
        };
        let image = match completion {
            Ok(Completion::Read(image)) if image.len() == len && live() => image,
            Ok(_) => return Err(invalid("wrong or incomplete retaining readback").into()),
            // Generic EIO also represents protocol contradictions. Do not
            // infer a recoverable read from that status alone.
            Err(error) if pending.terminal() && live() && readback_resource_error(&error) => {
                return Err(InventoryReadFailure::Deferred);
            }
            Err(error) => return Err(io_error("collect retaining readback", self.path, error).into()),
        };
        self.offer = Some(pending.continue_rebalance()
            .map_err(|error| io_error("retain inventory observation", self.path, error))?);
        Ok(image)
    }

    fn installed(&mut self, witness: InventoryInstall, limit: u64, current: &dyn Fn() -> bool) -> InventoryResult<()> {
        let at = witness.destination;
        let len = usize::try_from(LocalObjectStore::checked_record_total_len_u64(at.payload_len))
            .map_err(|_| invalid("relocation frame length"))?;
        let image = self.read(at.record_offset, len, current)?;
        let (_, digest) = VerifiedRepackImage::inspect(self.path, limit, at, image)?;
        Ok(witness.require_digest(digest)?)
    }

    pub(super) fn compare(&mut self, mut offset: u64, bytes: &[u8], current: &dyn Fn() -> bool) -> InventoryResult<()> {
        for window in bytes.chunks(crate::host_io::MAX_RELOCATION) {
            let end = offset.checked_add(window.len() as u64).ok_or_else(|| invalid("inventory offset overflow"))?;
            if &self.read(offset, window.len(), current)?[..] != window {
                return Err(invalid("raw checkpoint changed after sync").into());
            }
            offset = end;
        }
        Ok(())
    }
}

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

    fn gather(&self, host: &HostIo, offer: crate::host_io::Offer, from: ObjectLocation)
        -> std::result::Result<(VerifiedRepackImage, crate::host_io::Offer), RepackFailure>
    {
        if !self.current() || host.lost() {
            return Err(RepackFailure::fenced(invalid("relocation lost its frozen generation")));
        }
        let path = &self.path;
        let member = self.reader.loan(host).map_err(RepackFailure::fenced)?;
        let len = LocalObjectStore::checked_record_total_len_u64(from.payload_len) as usize;
        let mut pending = offer.read(member, [(from.record_offset, len), (0, 0)])
            .map_err(|error| RepackFailure::fenced(io_error("post relocation source", path, error)))?;
        let image = match pending.wait_until(Instant::now() + Duration::from_secs(30)) {
            Ok(Completion::Read(image)) if !host.lost() && self.current() => image,
            Err(error) if pending.terminal() && !host.lost() && self.current() => {
                let error = io_error("read_exact_at record", path, error);
                return Err(RepackFailure { error, refund: true, fence: false });
            }
            Err(error) => return Err(RepackFailure::fenced(io_error("collect relocation source", path, error))),
            Ok(_) => return Err(RepackFailure::fenced(invalid("relocation source lost custody"))),
        };
        let image = VerifiedRepackImage::check(path, self.limit, from, image).map_err(RepackFailure::fenced)?;
        Ok((image, Self::continue_batch(pending, path)?))
    }

    fn continue_batch(pending: crate::host_io::Pending, path: &Path) -> std::result::Result<crate::host_io::Offer, RepackFailure> {
        pending.continue_rebalance().map_err(|error| RepackFailure::fenced(io_error("advance relocation batch", path, error)))
    }

    fn relocate(&self, host: &HostIo, offer: crate::host_io::Offer, to: ObjectLocation, source: VerifiedRepackImage)
        -> std::result::Result<(InventoryInstall, crate::host_io::Offer), RepackFailure>
    {
        if !self.current() || host.lost() {
            return Err(RepackFailure::fenced(invalid("relocation lost its paid turn")));
        }
        let path = &self.path;
        let VerifiedRepackImage { header, image, payload } = source;
        let (metadata, witness) = {
            let (frame, witness) = LocalObjectStore::inventory_only_frame(to, header, &image[payload.clone()])
                .map_err(RepackFailure::fenced)?;
            (frame.relocation_metadata(), witness)
        };
        let mut pending = offer.relocate(&self.file, to.record_offset, image, payload, &metadata)
            .map_err(|error| RepackFailure::fenced(io_error("post relocation destination", path, error)))?;
        match pending.wait_until(Instant::now() + Duration::from_secs(30)) {
            Ok(Completion::Done) if !host.lost() && self.current() => Ok((witness, Self::continue_batch(pending, path)?)),
            Err(error) if pending.terminal() && !host.lost() && self.current() => {
                Err(RepackFailure::write(io_error("stage inventory-only record", path, error)))
            }
            Err(error) => Err(RepackFailure::fenced(io_error("collect relocation destination", path, error))),
            Ok(_) => Err(RepackFailure::fenced(invalid("relocation lost terminal custody"))),
        }
    }

    fn stage(&self, mut plan: RawCheckpointPlan, host: &HostIo)
        -> std::result::Result<RawCheckpointPlan, RepackFailure>
    {
        if !self.current() || host.lost() {
            return Err(RepackFailure::fenced(invalid("repack lost raw custody before staging")));
        }
        self.gate.require_host(host).map_err(RepackFailure::fenced)?;
        let (file, path, limit) = (&self.file, &self.path, self.limit);
        let mut offer = host.reserve(Lane::Rebalance)
            .map_err(|error| RepackFailure::fenced(io_error("reserve relocation batch", path, error)))?
            .ok_or_else(|| RepackFailure::defer(path))?;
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
            let (witness, next) = self.relocate(host, offer, plan.copies[i].1, source)?;
            installed.push(witness);
            offer = next;
            Some(i)
        } else { None };
        for (i, (from, to)) in plan.copies.iter().copied().enumerate() {
            if captured == Some(i) { continue; }
            let (source, next) = self.gather(host, offer, from)?;
            let (witness, next) = self.relocate(host, next, to, source)?;
            installed.push(witness);
            offer = next;
        }
        let mut readback = InventoryReadback::new(&self.reader, host, path, offer);
        if !self.current() || host.lost() {
            return Err(RepackFailure::fenced(invalid("repack lost raw custody before inventory")));
        }
        let positioned = if self.active.epoch() != 0 { once } else { RawPositionedIo::Recovery };
        plan.transition.stage(file, path, positioned).map_err(|error| {
            let refund = matches!(positioned, RawPositionedIo::SingleAttempt) && raw_span::short_inventory_stage(&error);
            RepackFailure { error, refund, fence: !refund }
        })?;
        file.sync_data().map_err(|error| RepackFailure::fenced(io_error("sync raw member inventory", path, error)))?;
        let current = || self.current() && !host.lost();
        let readback_failed = |failure| match failure {
            InventoryReadFailure::Fatal(error) => RepackFailure::fenced(error),
            InventoryReadFailure::Deferred => {
                match confirm_inventory_predecessor(file, path, self.active, self.receipt, &current) {
                    Ok(()) => RepackFailure::defer(path),
                    Err(error) => RepackFailure::fenced(error),
                }
            }
        };
        for copy in installed {
            readback.installed(copy, limit, &current).map_err(&readback_failed)?;
        }
        plan.transition.verify_prepared_with(file, path, positioned, |offset, bytes| readback.compare(offset, bytes, &current))
            .map_err(readback_failed)?;
        Ok(plan)
    }
}

/// A refused scratch observation does not authorize either choice. Verify
/// that the same frozen predecessor still owns the member before deferring.
pub(super) fn confirm_inventory_predecessor(file: &File, path: &Path, active: raw_span::Active,
    receipt: raw_receipt_selection::Selection, current: &dyn Fn() -> bool,
) -> Result<()> {
    if !current() { return Err(invalid("inventory verification lost its original custody")); }
    active.verify_settled_selectors(file, path)?;
    receipt.verify_checkpoint_predecessor(file, path)?;
    if !current() { return Err(invalid("inventory verification lost its original custody")); }
    Ok(())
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
            && plan.copies.iter().all(|(from, _)| {
                let len = Self::checked_record_total_len_u64(from.payload_len);
                len <= crate::host_io::MAX_RELOCATION as u64
                    && from.record_offset.checked_add(len).is_some_and(|end| end <= self.capacity_bytes())
            })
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
        if !plan.predecessor.current(self) || !self.raw_checkpoint_authority_context_ready()
            || !self.can_stage_hosted_repack() || !self.hosted_repack_plan_supported(&plan) || plan.repack_source.is_none()
        { return Ok(None); }
        let active = plan.predecessor.active;
        let Some(receipt) = plan.predecessor.receipt else { return Ok(None); };
        let Some(gate) = self.pool_raw_mutation_allowed.clone() else { return Ok(None); };
        let Some(file) = self.lend_maintenance_file()? else { return Ok(None); };
        let Some(reader) = self.raw_read_source()?.and_then(|raw| raw.hosted_file) else { return Ok(None); };
        self.check_physical_change(&plan)?;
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
            gate, file, reader, path: self.root.clone(), limit: self.capacity_bytes(), active, receipt,
            frontier: plan.predecessor.frontier,
            index: Arc::clone(&self.index), history: Arc::clone(&self.history), retired: Arc::clone(&self.retired_raw_births),
            generation: Arc::clone(&self.raw_read_generation), frozen, plan: Some(plan), attempt: Some(attempt),
            staged: None, joined: false,
        }))
    }

    pub(crate) fn join_hosted_idle_repack(&mut self, mut work: ReservedRawRepack,
        live_turn: impl Fn() -> bool,
    ) -> Result<u64> {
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
            Ok(plan) => {
                if !plan.predecessor.current(self) || self.raw_checkpoint_conflicts(&plan) {
                    return Err(invalid("paid raw repack lost its settled authority or reserved destinations"));
                }
                let keeps_append = plan.transition.keeps_append;
                let bytes = plan.transition.checkpoint_bytes();
                let positioned = if work.active.epoch() != 0 { RawPositionedIo::SingleAttempt } else { RawPositionedIo::Recovery };
                self.raw_span_transition_uncertain = true;
                let authorize = || {
                    if work.current() && live_turn() { Ok(()) }
                    else { Err(invalid("raw repack lost its original selector turn")) }
                };
                let next = plan.transition.publish_staged(&self.current_file, &self.root, positioned, || {
                    work.receipt.verify_checkpoint_predecessor(&self.current_file, &self.root)?;
                    authorize()
                })
                    .inspect_err(|_| self.fence_raw_checkpoint_predecessor())?;
                // A first choice might already be durable. Never refund or
                // reopen the old in-core view if the original turn was lost.
                authorize().inspect_err(|_| self.fence_raw_checkpoint_predecessor())?;
                if !keeps_append { self.current_offset = next.start; }
                self.raw_span = Some(next);
                self.raw_span_transition_uncertain = false;
                self.install_physical_change(plan.physical, plan.hosted_runway);
                plan.projected.install(self);
                *self.retired_raw_births.write().unwrap() = plan.retained_retirements;
                self.raw_mirror_omissions = plan.mirror_omissions;
                Ok(bytes)
            }
            Err(failure) => {
                if !live_turn() { return Err(invalid("paid raw repack lost its original selector turn")); }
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
