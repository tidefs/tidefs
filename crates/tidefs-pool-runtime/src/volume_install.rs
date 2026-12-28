// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One mounted volume publication, with an optional independently installed
//! prefix. The original export and payment survive both canonical barriers.
use super::*;
use crate::pending_payload::VolumeSeal;
use tidefs_local_object_store::{host_io::HostIo, pool::transactions::CheckpointTurn, pool::{PendingGraphCheck, PendingHostBody, PlacementReceipt}};

#[cfg(test)]
#[path = "volume_install_tests.rs"]
mod tests;

const BUSY: &str = "hosted volume selector busy";

impl PoolRuntimeError {
    pub fn volume_selector_busy() -> Self {
        Self::Io {
            operation: BUSY,
            path: PathBuf::from("Pool volume"),
            source: std::io::ErrorKind::WouldBlock.into(),
        }
    }

    pub fn is_volume_selector_busy(&self) -> bool {
        matches!(self, Self::Io { operation: BUSY, source, .. } if source.kind() == std::io::ErrorKind::WouldBlock)
    }
}

fn stale() -> PoolRuntimeError {
    PoolRuntimeError::InvalidVolume("hosted volume lost its prepared predecessor or body")
}

/// Only the runtime can distinguish a clean refusal from an attempted
/// install. An adapter never gets a pack to submit a second time.
#[must_use]
pub enum HostVolumeTurn<'a> {
    Complete,
    /// Nothing was published and no provider transfer remains. Only this
    /// disposition permits the carrier to wait and use the original pack.
    Deferred(PreparedLocalVolumeFlush<'a>),
    Posted(PendingVolumeInstall<'a>),
}

/// An owner probe is the only carrier-specific part of driving a volume.
#[must_use]
pub enum VolumeCollectStep { OwnerBusy, Pending, Complete }

#[must_use = "collect or fence the original volume install"]
pub struct PendingVolumeInstall<'a> {
    // Drop provider custody before the grant, including on unwind.
    phase: InstallPhase,
    grant: Option<VolumeSeal>,
    flush: Option<PreparedLocalVolumeFlush<'a>>,
    host: HostIo,
    parent: usize,
    wait_for_install: bool,
    standalone: bool,
}

enum InstallPhase {
    Installing(PendingHostBody),
    // The host operation and install turn are gone. The original debit,
    // volume borrow, and exact receipt identities are still held.
    Paid(Vec<PlacementReceipt>),
    Checking(PendingGraphCheck),
    Selecting(Box<VolumeCheckpoint>),
    Finished,
}

struct VolumeCheckpoint {
    // Drop the job and its uncertainty fence before releasing the turn.
    flight: RootFlight,
    _turn: CheckpointTurn,
}

struct Payment<'a> {
    combined: bool,
    #[cfg(test)]
    unspent: u64,
    floor: u64,
    peers: u64,
    protected: u64,
    closure: Option<RootClosure<'a>>,
    len: usize,
}

impl Payment<'_> {
    /// The caller holds the one Pool turn. There is deliberately no second
    /// root price, extra selector, or fresh receipt allocation on a retry.
    fn post(&mut self, runtime: &mut PoolRuntime, turn: &CheckpointTurn, inventory: bool)
        -> Result<Option<RootFlight>>
    {
        let own = self.floor.checked_sub(self.protected).ok_or(PoolRuntimeError::Bounds)?;
        let closure = self.closure.take().ok_or_else(stale)?;
        match runtime.issue_root(turn, RootOffer {
            closure, len: self.len, protected: self.protected,
            contract: RootContract::Volume { own, peers: self.peers, inventory },
        })? {
            RootIssue::Posted(flight) => Ok(Some(flight)),
            RootIssue::Declined(closure) => { self.closure = Some(closure); Ok(None) }
        }
    }

    fn selecting(self, flight: RootFlight, turn: CheckpointTurn) -> InstallPhase {
        InstallPhase::Selecting(Box::new(VolumeCheckpoint { flight, _turn: turn }))
    }
}

impl PreparedLocalVolumeFlush<'_> {
    // Select only the payloads and span leaf emitted together by the
    // existing packer. Never identify an allocation by length alone.
    fn hosted_prefix(&self) -> Option<usize> {
        let mut dirty = self.volume.dirty_ranges.iter();
        let (&index, leaf) = dirty.next()?;
        if dirty.next().is_some() { return None; }
        let generation = self.volume.root.generation.checked_add(1)?;
        let count = leaf.edits.values().filter(|row| row.is_some()).count();
        let mut parts = volume_ranges::payload_object_blocks(count, volume_ranges::PAYLOAD_BLOCKS);
        let mut parent = 0;
        for blocks in parts.by_ref() {
            if parent == 2 { return None; }
            let (key, bytes) = self.prepared.objects.get(parent)?;
            let digest = *blake3::hash(bytes).as_bytes();
            if bytes.len() != blocks * volume_ranges::BLOCK
                || *key != volume_chunk_key(self.volume.dataset_id, index, generation, parent as u16, digest)
            {
                return None;
            }
            parent += 1;
        }
        let (key, bytes) = self.prepared.objects.get(parent)?;
        let digest = *blake3::hash(bytes).as_bytes();
        let expected = volume_keys_wire::leaf(self.volume.dataset_id.as_bytes(), &digest, |name| ObjectKey::from_name(name));
        (parent != 0 && *key == expected).then_some(parent)
    }

    fn current(&self, runtime: &PoolRuntime) -> Result<()> {
        self.volume.check_flush_predecessor(runtime, false)?;
        // Capacity depends on the exact paid prefix. Check only semantic
        // authority here, before validating that prefix on this cut.
        if runtime.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot("pending metadata must publish before volume flush"));
        }
        if self.volume.export_pin.is_none() || !self.is_current_for_pair(runtime)
            || !runtime.can_protect_coupled_raw_root() || runtime.root.member_next_records.is_empty()
        {
            return Err(stale());
        }
        Ok(())
    }

    /// Price the exact closure and the current Pool root, leaving the full
    /// file conversion workspace and every peer's staged preparation alone.
    /// The hosted range is disjoint from the append frontier. Until selection
    /// keep the original debit intact so a failed flush remains retryable.
    fn quote(&self, runtime: &PoolRuntime, grant: &VolumeSeal, paid: usize) -> Result<Option<Payment<'_>>> {
        let PreparedVolumeSuccessor::Ready(root) = &self.prepared.successor else { return Err(stale()); };
        let (own, peers) = grant.payment(runtime, &self.volume.claim)?;
        let protected = peers.checked_add(runtime.volume_write_file_floor()?).ok_or(PoolRuntimeError::Bounds)?;
        let mut next = runtime.next_dataset_root(root.reference)?;
        runtime.check_root_for_selection(&mut next)?;
        let root_len = runtime.quote_dataset_root_replacement(&mut next);
        if root_len as u64 != runtime.canonical_root_len { return Ok(None); }
        let mut due = runtime.pool.data_object_append_cost(root_len as u64)?;
        let mut installed = 0u64;
        let mut deps = Vec::with_capacity(self.prepared.objects.len() + 1);
        let mut keys = BTreeSet::new();
        for (i, (key, bytes)) in self.prepared.objects.iter().map(|(key, bytes)| (*key, bytes.as_slice()))
            .chain(std::iter::once((root.reference.object_key, root.bytes.as_slice()))).enumerate()
        {
            if !keys.insert(key) { return Err(stale()); }
            let price = runtime.pool.data_object_append_cost(bytes.len() as u64)?;
            if i < paid {
                installed = installed.checked_add(price).ok_or(PoolRuntimeError::Bounds)?;
            } else {
                due = due.checked_add(price).ok_or(PoolRuntimeError::Bounds)?;
                deps.push((key, bytes));
            }
        }
        if due.checked_add(installed).is_none_or(|total| total > own) {
            return Err(PoolRuntimeError::InvalidPayloadClaim);
        }
        let floor = protected.checked_add(own).ok_or(PoolRuntimeError::Bounds)?;
        // Installed payload and its receipts are already in live usage.
        // Never charge them a second time against current free space.
        // The original debit still excludes other writers; the actual
        // canonical publication prices its own remaining append below.
        let unspent = own - installed;
        runtime.check_payload_capacity(unspent, protected, unspent)?;
        // A combined-plan decline can also mean receipt refill or a
        // different framing limit. Keep the priced suffix distinct from
        // a changed root shape; the guarded publisher must price that suffix itself.
        let combined = runtime.pool.can_append_combined_raw_checkpoint(&deps, root_len, protected)?;
        Ok(Some(Payment {
            combined, floor, peers, protected, closure: Some(RootClosure { next, entries: deps }), len: root_len,
            #[cfg(test)]
            unspent,
        }))
    }
}

impl PoolRuntime {
    /// A snapshot of contention only, for the carrier's bounded owner
    /// wait. Actual admission is by the same ticket used to publish.
    pub fn volume_turn_held(&self) -> bool {
        self.hosted_volume_checkpoint_active() || self.pool.host_selector_busy()
    }

    /// Pending waits for the full turn; Ready(true) permits only a
    /// private edit, never a leaf read, checkpoint or publication. A file
    /// group's exact body claim can qualify even with an idle publisher.
    pub fn volume_staging_route(&self, buffered: bool) -> std::task::Poll<bool> {
        if buffered && self.private_volume_window() {
            std::task::Poll::Ready(true)
        } else if self.publisher.idle() && !self.pool.host_selector_busy() {
            std::task::Poll::Ready(false)
        } else {
            std::task::Poll::Pending
        }
    }

    pub fn volume_publication_waiting(&self, host: &HostIo, standalone: bool) -> bool {
        self.volume_turn_held() || host.transactions().checkpoint_active()
            || (standalone && host.transactions().installing())
    }

    pub fn guarded_volume_turn(&self, host: Option<&HostIo>) -> Result<Option<CheckpointTurn>> {
        if self.publication_requires_reopen() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        if !self.publisher.idle() || self.pool.host_selector_busy() {
            return Err(PoolRuntimeError::volume_selector_busy());
        }
        let Some(host) = host else { return Ok(None); };
        self.pool.require_host(host)?;
        if host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        match host.transactions().try_checkpoint() {
            Some(turn) => Ok(Some(turn)),
            None if host.lost() => Err(PoolRuntimeError::PublicationRequiresReopen),
            None => Err(PoolRuntimeError::volume_selector_busy()),
        }
    }
}

impl<'a> PreparedLocalVolumeFlush<'a> {
    pub fn post_volume_install(self, runtime: &mut PoolRuntime, host: &HostIo,
        inventory_retirement_active: bool, withdraw: &mut dyn FnMut()) -> Result<HostVolumeTurn<'a>> {
        self.post_export_install(runtime, host, inventory_retirement_active, false, None, withdraw)
    }

    pub fn post_volume_install_until(self, runtime: &mut PoolRuntime, host: &HostIo,
        inventory_retirement_active: bool, deadline: Instant, withdraw: &mut dyn FnMut()) -> Result<HostVolumeTurn<'a>> {
        self.post_export_install(runtime, host, inventory_retirement_active, false, Some(deadline), withdraw)
    }

    /// Only a serial, locally authoritative export may enter here. A
    /// jointly selected pair already owns both completions. Preserve the
    /// standalone inventory policy even on a later paid-suffix decline.
    pub fn post_standalone_volume_install(self, runtime: &mut PoolRuntime, host: &HostIo)
        -> Result<HostVolumeTurn<'a>>
    {
        self.post_standalone_with_deadline(runtime, host, None)
    }

    pub fn post_standalone_volume_install_until(self, runtime: &mut PoolRuntime, host: &HostIo, deadline: Instant)
        -> Result<HostVolumeTurn<'a>>
    {
        self.post_standalone_with_deadline(runtime, host, Some(deadline))
    }

    fn post_standalone_with_deadline(self, runtime: &mut PoolRuntime, host: &HostIo, deadline: Option<Instant>)
        -> Result<HostVolumeTurn<'a>>
    {
        // A standalone reclaim turn is draining old pins. Return the
        // same pack rather than competing for selection before it opens.
        if runtime.standalone_checkpoint_closed() { return Ok(HostVolumeTurn::Deferred(self)); }
        if runtime.external_mutation_deadline.is_some() || runtime.root.replicated_volume.is_some() {
            return Err(stale());
        }
        self.post_export_install(runtime, host, true, true, deadline, &mut || {})
    }

    fn post_export_install(self, runtime: &mut PoolRuntime, host: &HostIo,
        inventory_retirement_active: bool, standalone: bool, deadline: Option<Instant>,
        withdraw: &mut dyn FnMut()) -> Result<HostVolumeTurn<'a>> {
        if host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        runtime.pool.require_host(host)?;
        let expired = || deadline.is_some_and(|end| Instant::now() >= end);
        if expired() || runtime.volume_publication_waiting(host, standalone) {
            return Ok(HostVolumeTurn::Deferred(self));
        }
        let mut guarded = |runtime: &mut PoolRuntime, pack: Self| {
            let turn = match runtime.guarded_volume_turn(Some(host)) {
                Ok(Some(turn)) => turn,
                Ok(None) => return Err(PoolRuntimeError::PublicationRequiresReopen),
                Err(error) if error.is_volume_selector_busy() => return Ok(HostVolumeTurn::Deferred(pack)),
                Err(error) => return Err(error),
            };
            if expired() { return Ok(HostVolumeTurn::Deferred(pack)); }
            pack.check_detached_flush_map(runtime)?;
            if !turn.guarded_publication_current() {
                runtime.publication_requires_reopen = true;
                return Err(PoolRuntimeError::PublicationRequiresReopen);
            }
            if standalone { pack.flush_standalone(runtime)?; }
            else { pack.flush_with_withdrawal(runtime, inventory_retirement_active, withdraw)?; }
            Ok(HostVolumeTurn::Complete)
        };
        // Authenticate a detached result as evidence, not as permission
        // to enter the synchronous capture path on a different birth.
        self.check_detached_flush_map(runtime)?;
        let mirror = inventory_retirement_active && runtime.root.replicated_volume.is_none()
            && runtime.pool.has_complete_raw_protection_mirror() && runtime.external_mutation_deadline.is_none();
        if !(runtime.can_protect_ordinary_root() || mirror) || runtime.root.member_next_records.is_empty()
            || !matches!(self.prepared.successor, PreparedVolumeSuccessor::Ready(_))
            || self.volume.export_pin.is_none() || !self.is_current_for_pair(runtime)
        {
            return guarded(runtime, self);
        }
        self.current(runtime)?;
        let Some(grant) = self.volume.claim.pin_volume(runtime)? else { return Ok(HostVolumeTurn::Deferred(self)); };
        let Some(mut payment) = self.quote(runtime, &grant, 0)? else {
            drop(grant);
            return guarded(runtime, self);
        };
        // A ready closure already includes its immutable graph. A free
        // publisher can prepare it once, without an intermediate inventory
        // or a subsequent read of a separately installed prefix. Only an
        // actual pre-effect wait may justify placing disjoint bytes first.
        let Some(turn) = runtime.pool.try_host_checkpoint(host, None) else {
            if host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
            let can_place = payment.combined && !mirror && !runtime.volume_publication_waiting(host, standalone)
                && !host.transactions().installing() && !runtime.pool.checkpoint_needs_receipt_refill(5)
                && runtime.pool.raw_primary_store().raw_hosted_runway_ready(payment.floor);
            drop(payment);
            if let Some(parent) = can_place.then(|| self.hosted_prefix()).flatten() {
                let objects = &self.prepared.objects;
                let leaves: Vec<_> = objects[..parent].iter().map(|(key, bytes)| (*key, bytes.as_slice())).collect();
                let (key, bytes) = &objects[parent];
                if expired() { return Ok(HostVolumeTurn::Deferred(self)); }
                if let Some(body) = runtime.pool.post_host_body_with_parent(host, &leaves, *key, |_| bytes.as_slice())? {
                    return Ok(HostVolumeTurn::Posted(PendingVolumeInstall {
                        phase: InstallPhase::Installing(body), grant: Some(grant), flush: Some(self),
                        host: host.clone(), parent, wait_for_install: false, standalone,
                    }));
                }
            }
            return Ok(HostVolumeTurn::Deferred(self));
        };
        if expired() {
            drop(payment);
            return Ok(HostVolumeTurn::Deferred(self));
        }
        // The real cut, not the preflight probe, authorizes this closure.
        self.current(runtime)?;
        let posted = if payment.combined { payment.post(runtime, &turn, mirror)? } else { None };
        let Some(job) = posted else {
            if turn.publication_host().is_none() || runtime.publication_requires_reopen() {
                runtime.publication_requires_reopen = true;
                return Err(PoolRuntimeError::PublicationRequiresReopen);
            }
            if !turn.belongs_to(host) || expired() {
                drop(payment);
                return Ok(HostVolumeTurn::Deferred(self));
            }
            if !turn.guarded_publication_current() {
                runtime.publication_requires_reopen = true;
                return Err(PoolRuntimeError::PublicationRequiresReopen);
            }
            // No canonical custody transferred. Change only the physical
            // quote; this is still the very same checked closure.
            drop(guarded);
            let RootClosure { next, entries } = payment.closure.take().ok_or_else(stale)?;
            runtime.select_volume_writeback(next, &entries, payment.peers,
                if standalone { LocalVolumePublication::STANDALONE }
                else { LocalVolumePublication::mounted(inventory_retirement_active) }, withdraw)
                .inspect_err(|_| withdraw())?;
            drop(entries);
            drop(payment);
            drop(grant);
            let PreparedVolumeSuccessor::Ready(root) = self.prepared.successor else { unreachable!() };
            self.volume.accept_dirty_successor(runtime, root.root, root.reference);
            return Ok(HostVolumeTurn::Complete);
        };
        Ok(HostVolumeTurn::Posted(PendingVolumeInstall {
            phase: payment.selecting(job, turn), grant: Some(grant), flush: Some(self),
            host: host.clone(), parent: 0, wait_for_install: false, standalone,
        }))
    }
}

impl PendingVolumeInstall<'_> {
    pub fn drive_until<E>(mut self, deadline: Instant, map: impl Fn(PoolRuntimeError) -> E,
        mut collect: impl FnMut(&mut Self) -> std::result::Result<VolumeCollectStep, E>,
        cancel: impl FnOnce(Self) -> PoolRuntimeError,
    ) -> std::result::Result<(), E> {
        let mut busy = false;
        while Instant::now() < deadline {
            let ready = if busy { self.wait_for_owner(deadline) } else { self.wait_for_progress(deadline) };
            match ready {
                Ok(()) => (),
                Err(PoolRuntimeError::Io { source, .. }) if source.kind() == std::io::ErrorKind::TimedOut => break,
                Err(error) => return Err(map(error)),
            }
            if Instant::now() >= deadline { break; }
            match collect(&mut self)? {
                VolumeCollectStep::OwnerBusy => busy = true,
                VolumeCollectStep::Pending => busy = false,
                VolumeCollectStep::Complete => return Ok(()),
            }
        }
        Err(map(cancel(self)))
    }

    /// Only the synchronous carrier waits on this socket. A wake is
    /// not a completion, and the final barrier can have a different socket.
    pub fn checkpoint_readiness(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        match &self.phase {
            InstallPhase::Selecting(checkpoint) => Some(checkpoint.flight.pending.readiness()),
            _ => None,
        }
    }

    /// Reap only disjoint WRITE custody outside the owner. Its exact
    /// reservation stays live until the Pool joins or cancels that body.
    pub fn wait_for_progress(&mut self, deadline: Instant) -> Result<()> {
        if let InstallPhase::Installing(body) = &mut self.phase {
            if body.waiting_on_selector() {
                body.reap_install()?;
            }
        }
        self.wait_ready(deadline)
    }

    pub fn wait_ready(&self, deadline: Instant) -> Result<()> {
        let ready = match &self.phase {
            InstallPhase::Installing(body) if !body.waiting_on_selector() => body.completion_readiness(),
            InstallPhase::Installing(_) | InstallPhase::Paid(_) => None,
            InstallPhase::Checking(check) => Some(check.readiness()),
            InstallPhase::Selecting(checkpoint) => Some(checkpoint.flight.pending.readiness()),
            InstallPhase::Finished => return Err(stale()),
        };
        self.host.wait_event(ready, deadline).map_err(|source| {
            if self.host.lost() { PoolRuntimeError::PublicationRequiresReopen }
            else { PoolRuntimeError::Io { operation: "wait for hosted volume progress", path: PathBuf::from("Pool volume"), source } }
        })
    }

    /// Wait after failing to borrow the Pool even if the operation's
    /// terminal fd is already readable. Never consume a reply here.
    pub fn wait_for_owner(&self, deadline: Instant) -> Result<()> {
        self.host.wait_event(None, deadline).map_err(|source| {
            if self.host.lost() { PoolRuntimeError::PublicationRequiresReopen }
            else { PoolRuntimeError::Io { operation: "wait for volume owner", path: PathBuf::from("Pool volume"), source } }
        })
    }

    fn join_body(&mut self, runtime: &mut PoolRuntime) -> Result<bool> {
        if self.host.lost() || runtime.publication_requires_reopen() {
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        let body = match &mut self.phase {
            InstallPhase::Installing(body) => body,
            InstallPhase::Paid(_) | InstallPhase::Checking(_) => return Ok(true),
            InstallPhase::Selecting(_) | InstallPhase::Finished => return Err(stale()),
        };
        if body.waiting_on_selector() { return Ok(false); }
        let Some(receipts) = runtime.pool.collect_host_graph(body)? else { return Ok(false); };
        if receipts.len() != self.parent + 1 { return Err(stale()); }
        // Retain every original receipt, including the leaves. Returning
        // the lower turn here is what makes a later cut possible.
        self.phase = InstallPhase::Paid(receipts);
        Ok(true)
    }

    /// True acknowledges canonical selection, not the physical body join.
    /// Busy turns retain the same paid work and do not withdraw read views.
    pub fn collect(&mut self, runtime: &mut PoolRuntime, withdraw: &mut dyn FnMut()) -> Result<bool> {
        self.collect_with_deadline(runtime, None, withdraw)
    }

    pub fn collect_until(&mut self, runtime: &mut PoolRuntime, deadline: Instant, withdraw: &mut dyn FnMut()) -> Result<bool> {
        self.collect_with_deadline(runtime, Some(deadline), withdraw)
    }

    fn collect_with_deadline(&mut self, runtime: &mut PoolRuntime, deadline: Option<Instant>,
        withdraw: &mut dyn FnMut()) -> Result<bool>
    {
        if matches!(self.phase, InstallPhase::Selecting(_)) {
            return self.collect_checkpoint(runtime);
        }
        if !self.join_body(runtime)? { return Ok(false); }
        let flush = self.flush.as_ref().ok_or_else(stale)?;
        let grant = self.grant.as_ref().ok_or_else(stale)?;
        let InstallPhase::Checking(check) = &mut self.phase else {
            if runtime.pool.host_selector_busy() || self.wait_for_install && self.host.transactions().installing() {
                return Ok(false);
            }
            let Some(turn) = runtime.pool.try_host_checkpoint(&self.host, None) else {
                if self.host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
                return Ok(false);
            };
            flush.current(runtime)?;
            if deadline.is_some_and(|end| Instant::now() >= end) { return Ok(false); }
            let InstallPhase::Paid(receipts) = &mut self.phase else { return Err(stale()); };
            self.phase = InstallPhase::Checking(runtime.pool.post_graph_check(turn, std::mem::take(receipts))?);
            return Ok(false);
        };
        let objects = flush.prepared.objects.get(..=self.parent).ok_or_else(stale)?;
        let Some((turn, receipts)) = runtime.pool.collect_graph_check(check, objects)? else { return Ok(false); };
        // The Pool released the observation duty, not its original cut.
        // Reprice the suffix before spending that cut or waiting again.
        self.phase = InstallPhase::Paid(receipts);
        flush.current(runtime)?;
        let mut payment = match flush.quote(runtime, grant, self.parent + 1) {
            Ok(Some(payment)) => payment,
            Ok(None) if !turn.belongs_to(&self.host) => {
                // The exact joined debit survives a wait for a disjoint
                // grant. No synchronous publication on a prior-file cut.
                self.wait_for_install = true;
                return Ok(false);
            }
            // A changed canonical width is not a space measurement. Do
            // not use a previous payment against a different root shape.
            Ok(None) => return Err(stale()),
            Err(error) if error.is_volume_selector_busy() => return Ok(false),
            Err(error) => return Err(error),
        };
        // A shape decline has the same pre-custody disposition as a
        // declined post, never the disposition of an issued job. Only a
        // confirmed lack of transfer permits the guarded suffix below.
        if deadline.is_some_and(|end| Instant::now() >= end) { return Ok(false); }
        let posted = if payment.combined {
            payment.post(runtime, &turn, false)?
        } else {
            if self.host.lost() || runtime.publication_requires_reopen() {
                runtime.publication_requires_reopen = true;
                return Err(PoolRuntimeError::PublicationRequiresReopen);
            }
            None
        };
        if let Some(job) = posted {
            self.phase = payment.selecting(job, turn);
            return Ok(false);
        }
        if turn.publication_host().is_none() || runtime.publication_requires_reopen() {
            runtime.publication_requires_reopen = true;
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        if !turn.belongs_to(&self.host) {
            // A prior-file cut can only post the certified disjoint append.
            // Do not repeatedly re-read a paid graph while that WRITE runs.
            self.wait_for_install = true;
            return Ok(false);
        }
        if deadline.is_some_and(|end| Instant::now() >= end) { return Ok(false); }
        if !turn.guarded_publication_current() {
            runtime.publication_requires_reopen = true;
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        // No canonical custody was transferred. Retain the already paid
        // prefix and use the same guarded publisher for only the suffix.
        let RootClosure { next, entries } = payment.closure.take().ok_or_else(stale)?;
        runtime.select_volume_writeback(next, &entries, payment.peers,
            if self.standalone { LocalVolumePublication::STANDALONE } else { LocalVolumePublication::ORDINARY },
            withdraw)?;
        drop(entries);
        drop(payment);
        self.accept(runtime);
        drop(turn);
        Ok(true)
    }

    fn collect_checkpoint(&mut self, runtime: &mut PoolRuntime) -> Result<bool> {
        let InstallPhase::Selecting(checkpoint) = &mut self.phase else { return Err(stale()); };
        let flush = self.flush.as_ref().ok_or_else(stale)?;
        let grant = self.grant.as_ref().ok_or_else(stale)?;
        let dependency = RootDependency::Volume {
            seal: grant, claim: &flush.volume.claim,
            current: flush.volume.check_hosted_view(runtime).is_ok(),
        };
        if !runtime.join_root(&self.host, &mut checkpoint.flight, dependency)? {
            return Ok(false);
        }
        // Accept under the same owner, with the original turn still held.
        self.accept(runtime);
        Ok(true)
    }

    fn accept(&mut self, runtime: &mut PoolRuntime) {
        drop(self.grant.take());
        let flush = self.flush.take().expect("published volume flush");
        let PreparedVolumeSuccessor::Ready(root) = flush.prepared.successor else { unreachable!(); };
        flush.volume.accept_dirty_successor(runtime, root.root, root.reference);
        self.phase = InstallPhase::Finished;
    }

    /// Inspect a supplied owner for a known fence, but do not require one
    /// merely to return an exact terminal private install. The Store owns
    /// that proof and never waits or releases selected work here.
    pub fn cancel_with_owner(mut self, owner: Option<&PoolRuntime>) -> PoolRuntimeError {
        if self.host.lost() || owner.is_some_and(|runtime|
            runtime.publication_requires_reopen() || runtime.pool.require_host(&self.host).is_err())
        {
            return PoolRuntimeError::PublicationRequiresReopen;
        }
        let clean = match &mut self.phase {
            InstallPhase::Paid(_) => true,
            InstallPhase::Installing(body) => match body.drain_volume() {
                Ok(done) => done,
                Err(error) if !body.volume_in_flight() && !self.host.lost() => {
                    self.phase = InstallPhase::Finished;
                    return error.into();
                }
                Err(_) => false,
            },
            InstallPhase::Finished => return stale(),
            _ => false,
        };
        if clean && !self.host.lost() {
            self.phase = InstallPhase::Finished;
            PoolRuntimeError::volume_selector_busy()
        } else {
            PoolRuntimeError::PublicationRequiresReopen
        }
    }

    pub fn cancel_at_deadline(self) -> PoolRuntimeError { self.cancel_with_owner(None) }
}

impl Drop for PendingVolumeInstall<'_> {
    fn drop(&mut self) {
        match &mut self.phase {
            InstallPhase::Installing(body) => body.abort_volume(),
            InstallPhase::Selecting(checkpoint) => checkpoint.flight.abort(),
            // The protected check owns the physical exclusion and its loan.
            InstallPhase::Paid(_) | InstallPhase::Checking(_) | InstallPhase::Finished => (),
        }
    }
}
