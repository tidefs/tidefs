// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Unpublished dataset payload on one imported pool. These are transient debits,
//! not allocator receipts, memory limits or durable acknowledgements.
use super::{DatasetId, PoolRuntime, PoolRuntimeError, Result};
use std::sync::{Arc, Mutex};

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PhysicalOperation { Retain, Repack, Repair }

/// A hosted singleton already advanced the append cursor at issue. The
/// pre-issue balance less the all-new draw and the post-issue balance are
/// alternative ceilings, not two debits. Neither is spendable by itself.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub(super) struct CheckpointCredit {
    host: tidefs_local_object_store::host_io::HostIo,
    available: u64,
    raw: u64,
    workspace: u64,
    next_price: u64,
    file_floor: u64,
    physical: Option<PhysicalOperation>,
}

#[cfg(target_os = "linux")]
impl CheckpointCredit {
    fn available(runtime: &PoolRuntime) -> Result<u64> {
        let (total, used) = runtime.pool.space_geometry();
        runtime.available_after_claims(total, used, 0)
    }

    /// A named filesystem or mirror may run on the same host service,
    /// but has no open-group conversion while its root is in flight.
    pub(super) fn exclusive(host: &tidefs_local_object_store::host_io::HostIo) -> Self {
        Self { host: host.clone(), available: 0, raw: 0, workspace: 0, next_price: 0, file_floor: 0, physical: None }
    }

    pub(super) fn quote(
        runtime: &PoolRuntime, host: &tidefs_local_object_store::host_io::HostIo,
        entries: &[(super::ObjectKey, &[u8])], len: usize,
    ) -> Result<Self> {
        let next_price = runtime.pool.data_object_append_cost(len as u64)?;
        let mut draw = next_price;
        for (_, bytes) in entries {
            draw = draw.checked_add(runtime.pool.data_object_append_cost(bytes.len() as u64)?)
                .ok_or(PoolRuntimeError::Bounds)?;
        }
        Ok(Self {
            host: host.clone(),
            available: Self::available(runtime)?.saturating_sub(draw),
            raw: 0,
            workspace: 0,
            next_price,
            physical: None,
            file_floor: runtime.file_claim_grant_floor(runtime.root.file_reservations.total, true)?,
        })
    }

    /// Once the provider owns the cut, inability to observe a safe residual
    /// balance disables new claims. It cannot turn a post into a refusal.
    pub(super) fn after_issue(mut self, runtime: &PoolRuntime) -> Self {
        if self.available == 0 { return self; }
        let observed = (|| {
            let free = Self::available(runtime).ok()?;
            let raw = runtime.pool.raw_checkpoint_payload_limit(0).ok()??;
            let one = runtime.pool.raw_checkpoint_payload_limit(1).ok()??;
            Some((free, raw, raw.checked_sub(one)?))
        })();
        if let Some((free, raw, workspace)) = observed {
            self.available = self.available.min(free);
            self.raw = raw;
            self.workspace = workspace;
        } else {
            self.available = 0;
        }
        self
    }

    /// A post-selection derivative must remain payable in *both*
    /// capacity projections, including when a peer resizes a live grant.
    pub(super) fn protect_tail(mut self, bytes: u64) -> Self {
        self.available = self.available.saturating_sub(bytes);
        self.raw = self.raw.saturating_sub(bytes);
        self
    }

    pub(super) fn maintenance(host: &tidefs_local_object_store::host_io::HostIo, op: PhysicalOperation) -> Self {
        Self { physical: Some(op), ..Self::exclusive(host) }
    }

    pub(super) fn is_maintenance(&self) -> bool { self.physical.is_some() }

    pub(super) fn held_for(&self, turn: &tidefs_local_object_store::host_io::CheckpointTurn,
        op: PhysicalOperation) -> bool
    {
        self.physical == Some(op) && turn.belongs_to(&self.host) && turn.publication_host().is_some()
    }

    pub(super) fn live(&self) -> bool {
        self.available.min(self.raw) != 0 && !self.host.lost() && self.host.checkpoint_active()
    }

    fn limit(&self, roots: u64) -> Option<u64> {
        let workspace = if roots > 1 { self.workspace.checked_mul(roots)? } else { 0 };
        // The raw workspace belongs to the member tail, not to the
        // separately capped logical balance or its receipt allowance.
        Some(self.available.min(self.raw.saturating_sub(workspace)))
    }

    // Both the pre-effect probe and the actual resize count the same live
    // claims. Only the exact returning writer can replace its old debit.
    fn file_limit(&self, ledger: &Ledger, claim: Option<&PayloadClaim>) -> Option<u64> {
        let held = claim.map_or(0, |row| row.fixed);
        let add_root = u64::from(!claim.is_some_and(|row| row.rooted));
        let roots = ledger.roots.checked_add(ledger.replacing)?.checked_add(add_root)?;
        let staged = if roots > 1 { ledger.staged.checked_add(ledger.replacing)? } else { 0 };
        let price = ledger.root_price.max(self.next_price);
        let protected = staged.checked_mul(tidefs_local_object_store::pool::MAX_SHARED_PREPARE_BYTES)?
            .checked_add(self.file_floor)?
            .checked_add(ledger.fixed.checked_sub(held)?)?
            .checked_add(roots.checked_mul(price)?)?;
        self.limit(roots)?.checked_sub(protected)?.checked_add(ledger.root_price)
    }
}

// A pin shares the existing file charge, not another credit pool. Reusing
// its slot after a terminal join cannot alias an old writer's ticket.
const SEALS: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Ticket {
    slot: usize,
    birth: u64,
}

#[derive(Debug)]
struct Seal {
    birth: u64,
    // While the writer is attached its existing debit covers the operation.
    // Detaching leaves this exact part of the debit with the provider.
    retained: Option<(u64, bool)>,
}

#[derive(Debug)]
pub struct FileSeal {
    owner: Arc<PendingPayload>,
    ticket: Ticket,
}

impl FileSeal {
    /// Upper bound for an append. The root part and every sibling's
    /// outstanding payment are deliberately excluded.
    #[cfg(target_os = "linux")]
    pub fn file_prefix_credit(&self, claim: &PayloadClaim) -> Option<u64> {
        (self.covers(claim) && claim.rooted && !claim.volume && self.owner.lock().attached(claim.seal))
            .then_some(claim.fixed)
    }

    pub fn covers(&self, claim: &PayloadClaim) -> bool {
        Arc::ptr_eq(&self.owner, &claim.owner) && claim.seal == Some(self.ticket)
    }
}

/// A volume keeps its original claim and exclusive export through the
/// entire installation. The slot is not a second debit, and cannot be
/// converted into a filesystem checkpoint or spent by a sibling.
#[cfg(target_os = "linux")]
pub(super) struct VolumeSeal {
    slot: FileSeal,
    fixed: u64,
}

#[cfg(target_os = "linux")]
impl VolumeSeal {
    /// Sample the current root price under the same ledger lock as the
    /// ticket. Do not retain a stale price across another catalog turn.
    pub(super) fn payment(&self, runtime: &PoolRuntime, claim: &PayloadClaim) -> Result<(u64, u64)> {
        if !self.slot.covers(claim) || !claim.volume || !claim.rooted || claim.fixed != self.fixed
            || !Arc::ptr_eq(&runtime.pending_payload, &claim.owner)
        {
            return Err(PoolRuntimeError::InvalidPayloadClaim);
        }
        let ledger = claim.owner.lock();
        if !ledger.attached(claim.seal) { return Err(PoolRuntimeError::InvalidPayloadClaim); }
        let own = claim.cost(&ledger);
        let peers = ledger.total().checked_sub(own)
            .and_then(|n| n.checked_add(ledger.staged_preparation(ledger.roots)?))
            .ok_or(PoolRuntimeError::Bounds)?;
        Ok((own, peers))
    }
}

impl Drop for FileSeal {
    fn drop(&mut self) {
        let mut ledger = self.owner.lock();
        let seal = ledger.seals[self.ticket.slot].take().expect("funded seal");
        assert_eq!(seal.birth, self.ticket.birth);
        if let Some((fixed, rooted)) = seal.retained {
            ledger.fixed -= fixed;
            ledger.roots -= u64::from(rooted);
        }
    }
}

// Keep each writer's private costs separate from the price of its next
// canonical root. A catalog edit changes every such publication at once.
#[derive(Debug)]
struct Ledger {
    fixed: u64,
    roots: u64,
    staged: u64,
    replacing: u64,
    volumes: u64,
    root_price: u64,
    last_seal: u64,
    seals: [Option<Seal>; SEALS],
}

impl Ledger {
    fn attached(&self, ticket: Option<Ticket>) -> bool {
        ticket.is_some_and(|ticket| self.seals[ticket.slot].as_ref()
            .is_some_and(|seal| seal.birth == ticket.birth && seal.retained.is_none()))
    }

    fn retain(&mut self, ticket: Option<Ticket>, fixed: u64, rooted: bool) -> bool {
        if !self.attached(ticket) { return false; }
        let slot = ticket.expect("attached ticket").slot;
        self.seals[slot].as_mut().expect("attached seal").retained = Some((fixed, rooted));
        true
    }

    fn total(&self) -> u64 {
        // Both resize and selection check the aggregate before installing it.
        self.fixed + self.roots * self.root_price
    }

    // One staged filesystem can use the regular commit reserve while alone.
    // A competing independent turn must leave that preparation above the floor.
    fn staged_preparation(&self, roots: u64) -> Option<u64> {
        let staged = if roots > 1 { self.staged } else { 0 };
        staged.checked_mul(tidefs_local_object_store::pool::MAX_SHARED_PREPARE_BYTES)
    }
}

#[derive(Debug)]
pub(super) struct PendingPayload(Mutex<Ledger>);
impl PendingPayload {
    pub(super) fn new(root_price: u64) -> Self {
        Self(Mutex::new(Ledger { fixed: 0, roots: 0, staged: 0, replacing: 0, volumes: 0, root_price, last_seal: 0, seals: [const { None }; SEALS] }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn total(&self) -> u64 {
        self.lock().total()
    }

    // The usual commit reserve can carry a lone checkpoint. Once an
    // independent writer also owns a turn, keep the staged filesystem's
    // bounded preparation above that reserve until its exclusive selection.
    pub(super) fn protected_turn_floor(&self) -> Option<u64> {
        self.maintenance_turn_floor(0)
    }

    /// An independent maintenance turn cannot convert the file grants.
    /// Charge the shared workspace once if any volume publication is held.
    pub(super) fn maintenance_turn_floor(&self, workspace: u64) -> Option<u64> {
        self.maintenance_turn_budget(workspace).map(|(_, floor)| floor)
    }

    pub(super) fn maintenance_turn_budget(&self, workspace: u64) -> Option<(u64, u64)> {
        let ledger = self.lock();
        let floor = ledger.total().checked_add(ledger.staged_preparation(ledger.roots)?)?
            .checked_add(if ledger.volumes == 0 { 0 } else { workspace })?;
        Some((ledger.roots, floor))
    }

    pub(super) fn root_price(&self) -> u64 {
        self.lock().root_price
    }

    #[cfg(target_os = "linux")]
    pub(super) fn can_fund_successor(&self, credit: &CheckpointCredit, claim: Option<&PayloadClaim>, next: u64) -> bool {
        let ledger = self.lock();
        if claim.is_some_and(|row| !std::ptr::eq(self, row.owner.as_ref()) || row.volume
            || ledger.attached(row.seal) || (!row.rooted && row.fixed != 0))
        {
            return false;
        }
        next >= ledger.root_price && credit.file_limit(&ledger, claim).is_some_and(|limit| next <= limit)
    }

    // Preview only growth. A shorter root cannot release capacity before
    // the barrier has selected it. A concurrent drop only reduces the bill.
    pub(super) fn growth(&self, price: u64) -> Option<u64> {
        let ledger = self.lock();
        ledger.roots.checked_mul(price.saturating_sub(ledger.root_price))
    }

    pub(super) fn select(&self, price: u64) -> Option<()> {
        let mut ledger = self.lock();
        let roots = ledger.roots.checked_add(ledger.replacing)?;
        ledger.fixed.checked_add(roots.checked_mul(price)?)?;
        ledger.root_price = price;
        Some(())
    }
}

/// One dataset writer's unpublished physical append cost, in Pool credit units.
/// Dropping the claim abandons its reservation, not any durable data.
#[derive(Debug)]
pub struct PayloadClaim {
    owner: Arc<PendingPayload>,
    fixed: u64,
    rooted: bool,
    volume: bool,
    seal: Option<Ticket>,
}
impl PayloadClaim {
    pub(super) fn new(owner: &Arc<PendingPayload>) -> Self {
        Self {
            owner: Arc::clone(owner),
            fixed: 0,
            rooted: false,
            volume: false,
            seal: None,
        }
    }

    pub(super) fn new_volume(owner: &Arc<PendingPayload>) -> Self {
        let mut claim = Self::new(owner);
        claim.volume = true;
        claim
    }

    pub(super) fn check_owner(&self, runtime: &PoolRuntime, id: DatasetId) -> Result<()> {
        if Arc::ptr_eq(&self.owner, &runtime.pending_payload) {
            Ok(())
        } else {
            Err(PoolRuntimeError::StaleVolumeHandle(id))
        }
    }
    fn cost(&self, ledger: &Ledger) -> u64 {
        self.fixed + if self.rooted { ledger.root_price } else { 0 }
    }

    /// Hold a writer's already-priced body and selecting root across loss
    /// of its inode slot. A rejected preflight drops only the extra reference.
    pub fn pin_file(&mut self, runtime: &PoolRuntime) -> Result<Option<FileSeal>> {
        if !Arc::ptr_eq(&self.owner, &runtime.pending_payload) || self.volume || !self.rooted {
            return Err(PoolRuntimeError::InvalidPayloadClaim);
        }
        self.pin_slot(runtime)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn pin_volume(&mut self, runtime: &PoolRuntime) -> Result<Option<VolumeSeal>> {
        if !Arc::ptr_eq(&self.owner, &runtime.pending_payload) || !self.volume || !self.rooted {
            return Err(PoolRuntimeError::InvalidPayloadClaim);
        }
        let fixed = self.fixed;
        Ok(self.pin_slot(runtime)?.map(|slot| VolumeSeal { slot, fixed }))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn covered_by_volume_peers(&self, runtime: &PoolRuntime, volume: u64, peers: u64) -> bool {
        if self.volume || !self.rooted || self.fixed == 0 || !Arc::ptr_eq(&runtime.pending_payload, &self.owner) {
            return false;
        }
        let ledger = self.owner.lock();
        ledger.roots >= 2 && ledger.volumes != 0 && !ledger.attached(self.seal)
            && self.cost(&ledger) <= peers && ledger.total().checked_sub(volume)
                .and_then(|n| n.checked_add(ledger.staged_preparation(ledger.roots)?))
                .is_some_and(|price| price <= peers)
    }

    fn pin_slot(&mut self, runtime: &PoolRuntime) -> Result<Option<FileSeal>> {
        #[cfg(target_os = "linux")]
        if runtime.checkpoint_credit.is_some() {
            // The current prefix is no longer available for a fresh
            // quote. Pin only the exact residual-bound overwrite debit;
            // no extra payload, preparation or root conversion here.
            if self.volume || !self.rooted || !runtime.pool.has_single_raw_checkpoint_inventory()
                || !runtime.can_fund_checkpoint_file(Some(self), self.reserved_bytes())
            { return Ok(None); }
        } else if runtime.hosted_volume_checkpoint_active() {
            if !runtime.volume_covers_file(self) { return Ok(None); }
        } else { self.check_flush(runtime)?; }
        #[cfg(not(target_os = "linux"))]
        self.check_flush(runtime)?;
        let mut ledger = self.owner.lock();
        if ledger.attached(self.seal) { return Ok(None); }
        let Some(slot) = ledger.seals.iter().position(Option::is_none) else { return Ok(None); };
        let birth = ledger.last_seal.checked_add(1).ok_or(PoolRuntimeError::Bounds)?;
        ledger.last_seal = birth;
        let ticket = Ticket { slot, birth };
        ledger.seals[slot] = Some(Seal { birth, retained: None });
        self.seal = Some(ticket);
        Ok(Some(FileSeal { owner: Arc::clone(&self.owner), ticket }))
    }

    pub fn reserved_bytes(&self) -> u64 {
        if self.rooted { self.cost(&self.owner.lock()) } else { self.fixed }
    }

    /// Resize this writer's reservation without changing any sibling's share.
    /// A refusal leaves the original reservation in place.
    pub fn replace(&mut self, runtime: &PoolRuntime, next: u64, request: u64) -> Result<()> {
        self.resize(runtime, 0, next, request, false)
    }

    /// Protect the active filesystem's unconverted floor along with all peer grants.
    /// A nonempty bound includes one canonical root at the current price.
    /// `independent` means this write converts none of the active file grant.
    pub fn replace_filesystem(
        &mut self,
        runtime: &PoolRuntime,
        dataset: DatasetId,
        local_floor: u64,
        dirty_siblings: impl Iterator<Item = (DatasetId, u64)>,
        next: u64,
        independent: bool,
    ) -> Result<()> {
        let held = {
            let ledger = self.owner.lock();
            if ledger.attached(self.seal) { 0 } else { self.cost(&ledger) }
        };
        let growth = next.saturating_sub(held);
        #[cfg(target_os = "linux")]
        let successor = runtime.checkpoint_credit.is_some();
        #[cfg(not(target_os = "linux"))]
        let successor = false;
        if successor && (!independent || self.volume || dataset != super::ROOT_DATASET_ID
            || local_floor != runtime.filesystem_reserved_bytes(dataset)
            || !runtime.can_admit_checkpoint_successor())
        {
            return Err(PoolRuntimeError::InvalidPayloadClaim);
        }
        let protected = if growth == 0 && !successor {
            0
        } else {
            let logical = runtime.other_file_reservations(dataset, dirty_siblings)
                .and_then(|peers| peers.checked_add(local_floor))
                .ok_or(PoolRuntimeError::PhysicalNoSpace { requested_bytes: growth, available_bytes: 0 })?;
            if successor && logical != runtime.root.file_reservations.total {
                return Err(PoolRuntimeError::InvalidPayloadClaim);
            }
            runtime.file_claim_grant_floor(logical, independent)?
        };
        // Admission prices the entire replacement claim. This caller asks
        // for its growth, so an error must report headroom beyond the held
        // prefix. The shared runtime borrow keeps this claim's root price
        // fixed across the quote and resize.
        self.resize_inner(runtime, protected, next, growth, next != 0, successor).map_err(|error| match error {
            PoolRuntimeError::PhysicalNoSpace { requested_bytes, available_bytes } => {
                PoolRuntimeError::PhysicalNoSpace {
                    requested_bytes,
                    available_bytes: available_bytes.saturating_sub(held),
                }
            }
            other => other,
        })
    }

    pub(super) fn resize(
        &mut self,
        runtime: &PoolRuntime,
        floor: u64,
        next: u64,
        request: u64,
        rooted: bool,
    ) -> Result<()> {
        self.resize_inner(runtime, floor, next, request, rooted, false)
    }

    fn resize_inner(
        &mut self, runtime: &PoolRuntime, floor: u64, next: u64,
        request: u64, rooted: bool, successor: bool,
    ) -> Result<()> {
        if !Arc::ptr_eq(&self.owner, &runtime.pending_payload) {
            return Err(PoolRuntimeError::InvalidPayloadClaim);
        }
        #[cfg(target_os = "linux")]
        if runtime.hosted_volume_checkpoint_active() { return Err(PoolRuntimeError::volume_selector_busy()); }
        let mut ledger = self.owner.lock();
        let pinned = ledger.attached(self.seal);
        let old = if pinned { 0 } else { self.cost(&ledger) };
        #[cfg(target_os = "linux")]
        if runtime.checkpoint_credit.is_some() && (!successor || pinned || !rooted) {
            return Err(PoolRuntimeError::InvalidPayloadClaim);
        }
        if !pinned && old == next && self.rooted == rooted { return Ok(()); }
        let fixed = next.checked_sub(if rooted { ledger.root_price } else { 0 })
            .ok_or(PoolRuntimeError::InvalidPayloadClaim)?;
        let others = ledger.total() - old;
        let roots = ledger.roots - u64::from(self.rooted && !pinned) + u64::from(rooted);
        if successor {
            #[cfg(target_os = "linux")]
            {
                let credit = runtime.checkpoint_credit.as_ref().ok_or(PoolRuntimeError::InvalidPayloadClaim)?;
                if !credit.live() || self.volume || floor != credit.file_floor {
                    return Err(PoolRuntimeError::InvalidPayloadClaim);
                }
                let available = credit.file_limit(&ledger, Some(self)).unwrap_or(0);
                if next > available {
                    return Err(PoolRuntimeError::PhysicalNoSpace {
                        requested_bytes: request,
                        available_bytes: available,
                    });
                }
            }
            #[cfg(not(target_os = "linux"))]
            return Err(PoolRuntimeError::InvalidPayloadClaim);
        } else if next > old {
            let protected = ledger.staged_preparation(roots)
                .and_then(|bytes| others.checked_add(bytes))
                .and_then(|bytes| bytes.checked_add(floor))
                .ok_or(PoolRuntimeError::Bounds)?;
            runtime.check_payload_capacity(next, protected, request)?;
            // With a peer, neither publisher may borrow the other's barrier
            // space. A solo checkpoint can use the Pool's commit reserve.
            if roots > 1 {
                if let Some(limit) = runtime.pool.raw_checkpoint_payload_limit(roots)? {
                    let available = limit.saturating_sub(protected);
                    if next > available {
                        return Err(PoolRuntimeError::PhysicalNoSpace {
                            requested_bytes: request,
                            available_bytes: available,
                        });
                    }
                }
            }
        }
        others.checked_add(next).ok_or(PoolRuntimeError::Bounds)?;
        // Change shared ownership only after every capacity check succeeds.
        if !ledger.retain(self.seal.take(), self.fixed, self.rooted) { ledger.fixed -= self.fixed; }
        ledger.fixed += fixed;
        ledger.roots = roots;
        if self.volume {
            ledger.volumes = ledger.volumes - u64::from(self.rooted) + u64::from(rooted);
        }
        self.fixed = fixed;
        self.rooted = rooted;
        Ok(())
    }

    pub(super) fn check_flush(&self, runtime: &PoolRuntime) -> Result<()> {
        let ledger = self.owner.lock();
        let own = self.cost(&ledger);
        let others = ledger.total() - own;
        let others = ledger.staged_preparation(ledger.roots)
            .and_then(|bytes| others.checked_add(bytes))
            .ok_or(PoolRuntimeError::Bounds)?;
        drop(ledger);
        runtime.check_payload_capacity(own, others, own)
    }

    /// Transfer one buffered file's root to its filesystem's checkpoint.
    pub fn into_staged_checkpoint(mut self) -> StagedFileCheckpoint {
        assert!(self.rooted && !self.volume);
        let mut ledger = self.owner.lock();
        if !ledger.retain(self.seal.take(), self.fixed, false) { ledger.fixed -= self.fixed; }
        ledger.staged += 1;
        self.fixed = 0;
        drop(ledger);
        StagedFileCheckpoint(self)
    }

    pub(super) fn clear(&mut self) {
        if self.fixed != 0 || self.rooted {
            let mut ledger = self.owner.lock();
            if !ledger.retain(self.seal.take(), self.fixed, self.rooted) {
                ledger.fixed -= self.fixed;
                ledger.roots -= u64::from(self.rooted);
            }
            if self.volume && self.rooted {
                ledger.volumes -= 1;
            }
            self.fixed = 0;
            self.rooted = false;
        }
    }
}
impl Drop for PayloadClaim {
    fn drop(&mut self) {
        self.clear();
    }
}

/// A group can include many staged inodes but selects just one Pool root.
#[derive(Debug)]
pub struct StagedFileCheckpoint(PayloadClaim);

impl StagedFileCheckpoint {
    /// A clean root on a single-dataset import can pay for a run of
    /// ordinary creates. Unlike a staged body, preparation has not yet
    /// happened. Keep the entire debit, not just its root. Subsequent
    /// file writes still buy their own payload grants in the same ledger.
    #[cfg(target_os = "linux")]
    pub fn try_metadata_group(runtime: &PoolRuntime) -> Result<Option<Self>> {
        if !runtime.can_protect_ordinary_root() || runtime.pending_metadata.is_some()
            || runtime.checkpoint_credit.is_some() || runtime.pending_payload.total() != 0
            || runtime.root.catalog.len() != 1 || runtime.root.dataset_roots.len() != 1
            || !runtime.root.dataset_roots.contains_key(&super::ROOT_DATASET_ID)
            || runtime.root.file_reservations.total != 0
        {
            return Ok(None);
        }
        let price = runtime.canonical_root_append_cost()
            .checked_add(tidefs_local_object_store::pool::MAX_SHARED_PREPARE_BYTES)
            .ok_or(PoolRuntimeError::Bounds)?;
        let Some(limit) = runtime.pool.raw_checkpoint_payload_limit(1)? else { return Ok(None); };
        if price > limit { return Ok(None); }
        let mut claim = runtime.payload_claim();
        match claim.replace_filesystem(runtime, super::ROOT_DATASET_ID, 0,
            std::iter::empty(), price, true)
        {
            Ok(()) => (),
            Err(PoolRuntimeError::PhysicalNoSpace { .. }) => return Ok(None),
            Err(error) => return Err(error),
        }
        claim.owner.lock().staged += 1;
        Ok(Some(Self(claim)))
    }

    /// A converted body always relinquishes all fixed bytes. Only this
    /// second kind of debit can authorize an open namespace group.
    #[cfg(target_os = "linux")]
    pub fn funds_metadata_group(&self) -> bool { self.0.fixed != 0 }

    /// Replace the placeholder with the actual plan for one exclusive turn.
    /// Restore it on return, including on refusal or unwinding.
    pub fn replacing(&mut self) -> impl Drop + '_ {
        struct Restore<'a>(&'a PayloadClaim);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                let mut ledger = self.0.owner.lock();
                ledger.fixed += self.0.fixed;
                ledger.replacing -= 1;
                ledger.roots += 1;
                ledger.staged += 1;
            }
        }
        let mut ledger = self.0.owner.lock();
        ledger.fixed -= self.0.fixed;
        ledger.replacing += 1;
        ledger.roots -= 1;
        ledger.staged -= 1;
        Restore(&self.0)
    }
}

impl Drop for StagedFileCheckpoint {
    fn drop(&mut self) {
        self.0.owner.lock().staged -= 1;
    }
}
