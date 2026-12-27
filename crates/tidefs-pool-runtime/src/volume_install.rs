// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One mounted volume publication, with an optional independently installed
//! prefix. The original export and payment survive both canonical barriers.
use super::*;
use crate::pending_payload::VolumeSeal;
use tidefs_local_object_store::{host_io::{CheckpointTurn, HostIo}, pool::{PendingHostBody, PendingHostCheckpoint, PlacementReceipt}};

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

/// A guarded turn is possible only before transferring a physical range.
#[must_use]
pub enum HostVolumeTurn<'a> {
    Guarded(PreparedLocalVolumeFlush<'a>),
    Posted(PendingVolumeInstall<'a>),
}

#[must_use = "collect or fence the original volume install"]
pub struct PendingVolumeInstall<'a> {
    // Drop provider custody before the grant, including on unwind.
    phase: InstallPhase,
    grant: Option<VolumeSeal>,
    flush: Option<PreparedLocalVolumeFlush<'a>>,
    host: HostIo,
    parent: usize,
    generations: Vec<u64>,
    wait_for_install: bool,
    standalone: bool,
}

enum InstallPhase {
    Installing(PendingHostBody),
    // The host operation and install turn are gone. The original debit,
    // volume borrow, and exact receipt identities are still held.
    Paid(PlacementReceipt),
    Selecting(Box<VolumeCheckpoint>),
    Finished,
}

// A mirror is not an absent singleton. Preserve which authority paid
// for the predecessor and the exact observation checked before posting.
#[derive(Clone, Copy)]
enum Predecessor {
    Singleton(RawCanonicalSelection),
    InventoryMirror([u8; 32]),
}

impl Predecessor {
    fn current(self, runtime: &PoolRuntime) -> bool {
        match self {
            Self::Singleton(slot) => runtime.raw_canonical_selection == Some(slot),
            // No re-encoding per provider poll. The immutable root cannot
            // change without changing generation under the one owner. The
            // Store holds and rechecks the old choice on both members.
            Self::InventoryMirror(_) => runtime.raw_canonical_selection.is_none()
                && runtime.root.replicated_volume.is_none()
                && runtime.pool.has_complete_raw_protection_mirror(),
        }
    }
}

/// The published volume has fixed geometry, including the canonical
/// root's exact encoded length. The only possible follower is an
/// existing file debit already covered by the quote's protected peers.
#[derive(Debug)]
pub(super) struct VolumeCut {
    own: u64,
    peers: u64,
    can_place_file: bool,
}

struct VolumeCheckpoint {
    // Drop the job (and its uncertainty fence) before releasing the turn.
    job: PendingHostCheckpoint,
    _turn: CheckpointTurn,
    selection: Predecessor,
    generation: u64,
    epoch: u64,
    next: CanonicalPoolRoot,
    len: usize,
}

struct Payment<'a> {
    combined: bool,
    #[cfg(test)]
    unspent: u64,
    floor: u64,
    peers: u64,
    protected: u64,
    next: CanonicalPoolRoot,
    len: usize,
    unpaid: Vec<(ObjectKey, &'a [u8])>,
}

impl Payment<'_> {
    /// The caller holds the one Pool turn. There is deliberately no second
    /// root price, extra selector, or fresh receipt allocation on a retry.
    fn post(&mut self, runtime: &mut PoolRuntime, host: &HostIo, inventory: bool)
        -> Result<Option<(PendingHostCheckpoint, Predecessor)>>
    {
        let prior = if let Some(slot) = runtime.raw_canonical_selection {
            if runtime.pool.raw_canonical_selection() != Some(slot) { return Ok(None); }
            Predecessor::Singleton(slot)
        } else if inventory && runtime.root.replicated_volume.is_none()
            && runtime.pool.has_complete_raw_protection_mirror() && runtime.external_mutation_deadline.is_none()
        {
            let bytes = encode_pool_root(&runtime.root);
            if bytes.len() as u64 != runtime.canonical_root_len { return Ok(None); }
            Predecessor::InventoryMirror(*blake3::hash(&bytes).as_bytes())
        } else { return Ok(None); };
        let encode = |frontiers| {
            self.next.member_next_records = frontiers;
            encode_pool_root(&self.next)
        };
        let result = match prior {
            Predecessor::Singleton(_) => runtime.pool.post_host_checkpoint(host, &self.unpaid, self.len,
                self.protected, encode),
            Predecessor::InventoryMirror(digest) => runtime.pool.post_host_checkpoint_with_mirror_inventory(
                host, &self.unpaid, self.len, self.protected, inventory, digest, encode),
        };
        match result {
            Ok(Some(job)) => Ok(Some((job, prior))),
            Err(error) if host.lost() || runtime.publication_requires_reopen() => {
                runtime.publication_requires_reopen = true;
                Err(PoolRuntimeError::PublicationOutcomeUncertain(error))
            }
            Ok(None) if host.lost() || runtime.publication_requires_reopen() => {
                runtime.publication_requires_reopen = true;
                Err(PoolRuntimeError::PublicationRequiresReopen)
            }
            Ok(None) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn selecting(self, runtime: &mut PoolRuntime, (job, selection): (PendingHostCheckpoint, Predecessor),
        turn: CheckpointTurn) -> InstallPhase {
        runtime.volume_selecting = Some(VolumeCut {
            own: self.floor - self.protected,
            peers: self.peers,
            can_place_file: matches!(selection, Predecessor::Singleton(_)) && turn.permits_follower(),
        });
        InstallPhase::Selecting(Box::new(VolumeCheckpoint {
            job, _turn: turn, selection,
            generation: runtime.root.generation, epoch: runtime.pool.placement_epoch(),
            next: self.next, len: self.len,
        }))
    }
}

impl PoolRuntime {
    /// No ordinary buffered or administrative edit may spend the saved
    /// floor. Only the original job may enter the checkpoint collector.
    pub fn hosted_volume_checkpoint_active(&self) -> bool { self.volume_selecting.is_some() }

    /// A placement is not a new admission. Preserve the entire quote,
    /// including every staged conversion and the canonical replacement.
    pub fn volume_covers_file(&self, claim: &PayloadClaim) -> bool {
        self.volume_selecting.as_ref().is_some_and(|cut| {
            cut.can_place_file && !self.publication_requires_reopen() && self.pool.host_selector_busy()
                && self.checkpoint_credit.is_none() && self.pending_metadata.is_none()
                && self.pool.has_single_raw_checkpoint_inventory()
                && claim.covered_by_volume_peers(self, cut.own, cut.peers)
        })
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
        runtime.validate_root_publication(&next)?;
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
            combined, floor, peers, protected, next, len: root_len, unpaid: deps,
            #[cfg(test)]
            unspent,
        }))
    }
}

impl<'a> PreparedLocalVolumeFlush<'a> {
    pub fn post_volume_install(self, runtime: &mut PoolRuntime, host: &HostIo,
        inventory_retirement_active: bool) -> Result<HostVolumeTurn<'a>> {
        self.post_export_install(runtime, host, inventory_retirement_active, false)
    }

    /// Only a serial, locally authoritative export may enter here. A
    /// jointly selected pair already owns both completions. Preserve the
    /// standalone inventory policy even on a later paid-suffix decline.
    pub fn post_standalone_volume_install(self, runtime: &mut PoolRuntime, host: &HostIo)
        -> Result<HostVolumeTurn<'a>>
    {
        if runtime.external_mutation_deadline.is_some() || runtime.root.replicated_volume.is_some() {
            return Err(stale());
        }
        if runtime.standalone_checkpoint_closed() || runtime.hosted_volume_checkpoint_active() {
            return Err(PoolRuntimeError::volume_selector_busy());
        }
        self.post_export_install(runtime, host, true, true)
    }

    fn post_export_install(self, runtime: &mut PoolRuntime, host: &HostIo,
        inventory_retirement_active: bool, standalone: bool) -> Result<HostVolumeTurn<'a>> {
        if host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        if runtime.pool.host_selector_busy() || host.checkpoint_active() {
            return Err(PoolRuntimeError::volume_selector_busy());
        }
        let mirror = inventory_retirement_active && runtime.root.replicated_volume.is_none()
            && runtime.pool.has_complete_raw_protection_mirror() && runtime.external_mutation_deadline.is_none();
        if !(runtime.can_protect_ordinary_root() || mirror) || runtime.root.member_next_records.is_empty()
            || !matches!(self.prepared.successor, PreparedVolumeSuccessor::Ready(_))
            || self.volume.export_pin.is_none() || !self.is_current_for_pair(runtime)
        {
            return Ok(HostVolumeTurn::Guarded(self));
        }
        self.current(runtime)?;
        let Some(grant) = self.volume.claim.pin_volume(runtime)? else { return Err(PoolRuntimeError::volume_selector_busy()); };
        let Some(mut payment) = self.quote(runtime, &grant, 0)? else { return Ok(HostVolumeTurn::Guarded(self)); };
        if !payment.combined { return Ok(HostVolumeTurn::Guarded(self)); }
        // Only quiescent maintenance may refill the runway. With no
        // eligible prefix (e.g. a discard), the same canonical publisher
        // can take the entire prepared closure in one turn.
        if let Some(parent) = self.hosted_prefix().filter(|_| {
            !mirror && !host.installing() && !runtime.pool.checkpoint_needs_receipt_refill(5)
                && runtime.pool.raw_primary_store().raw_hosted_runway_ready(payment.floor)
        }) {
            let objects = &self.prepared.objects;
            let leaves: Vec<_> = objects[..parent].iter().map(|(key, bytes)| (*key, bytes.as_slice())).collect();
            let (key, bytes) = &objects[parent];
            // Volume spans already name whole allocation digests. The Pool's
            // reserved generations are placement facts, not span wire fields.
            let mut generations = Vec::with_capacity(parent);
            let body = runtime.pool.post_host_body_with_parent(host, &leaves, *key, |rows| {
                generations.extend(rows.iter().map(|row| row.generation));
                bytes.as_slice()
            })?;
            if let Some(body) = body {
                drop(payment);
                return Ok(HostVolumeTurn::Posted(PendingVolumeInstall {
                    phase: InstallPhase::Installing(body), grant: Some(grant), flush: Some(self),
                    host: host.clone(), parent, generations, wait_for_install: false, standalone,
                }));
            }
        }
        let Some(turn) = runtime.pool.try_host_volume_checkpoint(host) else {
            if host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
            return Err(PoolRuntimeError::volume_selector_busy());
        };
        let Some(job) = payment.post(runtime, host, mirror)? else {
            if host.installing() { return Err(PoolRuntimeError::volume_selector_busy()); }
            return Ok(HostVolumeTurn::Guarded(self));
        };
        Ok(HostVolumeTurn::Posted(PendingVolumeInstall {
            phase: payment.selecting(runtime, job, turn), grant: Some(grant), flush: Some(self),
            host: host.clone(), parent: 0, generations: Vec::new(), wait_for_install: false, standalone,
        }))
    }
}

impl PendingVolumeInstall<'_> {
    /// Only the synchronous carrier waits on this socket. A wake is
    /// not a completion, and the final barrier can have a different socket.
    pub fn checkpoint_readiness(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        match &self.phase {
            InstallPhase::Selecting(checkpoint) => Some(checkpoint.job.readiness()),
            _ => None,
        }
    }

    /// Wait outside the Pool owner. A competing selector has no fd for
    /// this volume, and an INSTALL fd can already be readable while blocked.
    pub fn wait_ready(&self, deadline: Instant) -> Result<()> {
        if self.host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        match &self.phase {
            InstallPhase::Installing(body) if !body.waiting_on_selector() => {
                body.wait_volume_ready(deadline).map_err(|source| PoolRuntimeError::Io {
                    operation: "wait for hosted volume member", path: PathBuf::from("Pool volume"), source,
                })
            }
            InstallPhase::Installing(_) | InstallPhase::Paid(_) | InstallPhase::Selecting(_) => {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(1)));
                Ok(())
            }
            InstallPhase::Finished => Err(stale()),
        }
    }

    fn join_body(&mut self, runtime: &mut PoolRuntime) -> Result<bool> {
        if self.host.lost() || runtime.publication_requires_reopen() {
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        let body = match &mut self.phase {
            InstallPhase::Installing(body) => body,
            InstallPhase::Paid(_) => return Ok(true),
            InstallPhase::Selecting(_) | InstallPhase::Finished => return Err(stale()),
        };
        if body.waiting_on_selector() { return Ok(false); }
        let Some(receipt) = runtime.pool.collect_host_body(body)? else { return Ok(false); };
        // Returning the lower turn here is what makes a later cut possible.
        self.phase = InstallPhase::Paid(receipt);
        Ok(true)
    }

    /// True acknowledges canonical selection, not the physical body join.
    /// Busy turns retain the same paid work and do not withdraw read views.
    pub fn collect(&mut self, runtime: &mut PoolRuntime, withdraw: &mut dyn FnMut()) -> Result<bool> {
        if matches!(self.phase, InstallPhase::Selecting(_)) {
            return self.collect_checkpoint(runtime);
        }
        if !self.join_body(runtime)? || runtime.pool.host_selector_busy() { return Ok(false); }
        if self.wait_for_install && self.host.installing() { return Ok(false); }
        let Some(turn) = runtime.pool.try_host_volume_checkpoint(&self.host) else {
            if self.host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
            return Ok(false);
        };
        let flush = self.flush.as_ref().ok_or_else(stale)?;
        let grant = self.grant.as_ref().ok_or_else(stale)?;
        flush.current(runtime)?;
        let InstallPhase::Paid(receipt) = &self.phase else { return Err(stale()); };
        // A fresh cut must still name this export, its exact immutable
        // dependencies and its protected peers. Busy retries do not reread.
        for (i, (key, expected)) in flush.prepared.objects[..=self.parent].iter().enumerate() {
            let generation = if i == self.parent { receipt.generation } else {
                *self.generations.get(i).ok_or_else(stale)?
            };
            let live = runtime.pool.rejoin_hosted_volume_body(*key, expected, generation)?;
            if i == self.parent && &live != receipt { return Err(stale()); }
        }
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
        let posted = if payment.combined {
            payment.post(runtime, &self.host, false)?
        } else {
            if self.host.lost() || runtime.publication_requires_reopen() {
                runtime.publication_requires_reopen = true;
                return Err(PoolRuntimeError::PublicationRequiresReopen);
            }
            None
        };
        if let Some(job) = posted {
            self.phase = payment.selecting(runtime, job, turn);
            return Ok(false);
        }
        if !turn.belongs_to(&self.host) {
            // A prior-file cut can only post the certified disjoint append.
            // Do not repeatedly re-read a paid graph while that WRITE runs.
            self.wait_for_install = true;
            return Ok(false);
        }
        // No canonical custody was transferred. Retain the already paid
        // prefix and use the same guarded publisher for only the suffix.
        let PreparedVolumeSuccessor::Ready(root) = &flush.prepared.successor else { return Err(stale()); };
        runtime.publish_volume_writeback(root.reference, &payment.unpaid, payment.peers,
            if self.standalone { LocalVolumePublication::STANDALONE } else { LocalVolumePublication::ORDINARY },
            withdraw)?;
        drop(payment);
        self.accept(runtime);
        drop(turn);
        Ok(true)
    }

    fn collect_checkpoint(&mut self, runtime: &mut PoolRuntime) -> Result<bool> {
        let InstallPhase::Selecting(checkpoint) = &mut self.phase else { return Err(stale()); };
        let flush = self.flush.as_ref().ok_or_else(stale)?;
        let grant = self.grant.as_ref().ok_or_else(stale)?;
        // Raw evidence is deliberately hidden until the member joins.
        // Compare the captured semantic predecessor, not a fresh raw read.
        // The lower job independently checks the exact turn and frontier.
        let covered = runtime.volume_selecting.as_ref().is_some_and(|cut| {
            grant.payment(runtime, &flush.volume.claim).is_ok_and(|(own, peers)| own == cut.own && peers <= cut.peers)
        });
        if self.host.lost() || runtime.publication_requires_reopen() || !covered
            || runtime.pending_metadata.is_some() || runtime.external_mutation_deadline.is_some()
            || runtime.root.generation != checkpoint.generation || runtime.pool.placement_epoch() != checkpoint.epoch
            || !checkpoint.selection.current(runtime)
            || flush.volume.check_hosted_view(runtime).is_err()
        {
            runtime.publication_requires_reopen = true;
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        match runtime.pool.collect_host_checkpoint(&mut checkpoint.job) {
            Ok(false) => return Ok(false),
            Ok(true) => (),
            Err(error) => {
                runtime.publication_requires_reopen = true;
                return Err(PoolRuntimeError::PublicationOutcomeUncertain(error));
            }
        }
        if self.host.lost() || runtime.publication_requires_reopen() {
            runtime.publication_requires_reopen = true;
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        let InstallPhase::Selecting(checkpoint) = std::mem::replace(&mut self.phase, InstallPhase::Finished)
            else { unreachable!() };
        runtime.finish_root_publication(checkpoint.next, checkpoint.len, true)?;
        runtime.volume_selecting = None;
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

    /// Cancel at the callback's deadline, without waiting on the provider.
    /// A verified graph is inert; an unjoined selection fences on drop.
    pub fn cancel_at_deadline(mut self) -> PoolRuntimeError {
        let outcome = match std::mem::replace(&mut self.phase, InstallPhase::Finished) {
            InstallPhase::Installing(mut body) => body.drain(),
            InstallPhase::Paid(_) => Ok(true),
            InstallPhase::Selecting(_) => return PoolRuntimeError::PublicationRequiresReopen,
            InstallPhase::Finished => return stale(),
        };
        if self.host.lost() { return PoolRuntimeError::PublicationRequiresReopen; }
        match outcome {
            Ok(true) => PoolRuntimeError::volume_selector_busy(),
            Ok(false) => PoolRuntimeError::PublicationRequiresReopen,
            Err(error) => error.into(),
        }
    }
}
