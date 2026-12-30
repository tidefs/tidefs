// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Unpublished dataset payload on one imported pool. These are transient debits,
//! not allocator receipts or durable acknowledgements.
use super::{DatasetId, PoolRuntime, PoolRuntimeError, Result};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::num::NonZeroU64;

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
    volume_floor: u64,
}

#[cfg(target_os = "linux")]
impl CheckpointCredit {
    fn available(runtime: &PoolRuntime) -> Result<u64> {
        let (total, used) = runtime.pool.space_geometry();
        runtime.available_after_claims(total, used, 0)
    }

    /// A mirror or changing reservation floor cannot lend the residual
    /// singleton append balance to a younger edit.
    pub(super) fn exclusive(host: &tidefs_local_object_store::host_io::HostIo) -> Self {
        Self { host: host.clone(), available: 0, raw: 0, workspace: 0, next_price: 0,
            file_floor: 0, volume_floor: 0 }
    }

    /// Capture the balance before spending it. Only the exact submitted
    /// Pool plan can supply the draw and price of the next root.
    pub(super) fn snapshot(runtime: &PoolRuntime, host: &tidefs_local_object_store::host_io::HostIo) -> Result<Self> {
        Ok(Self {
            host: host.clone(),
            available: Self::available(runtime)?,
            raw: 0,
            workspace: 0,
            next_price: 0,
            file_floor: runtime.file_claim_grant_floor(runtime.root.file_reservations.total, true)?,
            volume_floor: runtime.volume_write_file_floor()?,
        })
    }

    /// Once the provider owns the cut, inability to observe a safe residual
    /// balance disables new claims. It cannot turn a post into a refusal.
    pub(super) fn after_issue(mut self, runtime: &PoolRuntime,
        charge: Option<tidefs_local_object_store::pool::CheckpointCharge>,
    ) -> Self {
        let Some(charge) = charge else { self.available = 0; return self; };
        self.available = self.available.saturating_sub(charge.all_new);
        self.next_price = charge.next_root;
        if self.available == 0 { return self; }
        let observed = (|| {
            let free = Self::available(runtime).ok()?;
            let raw = runtime.pool.raw_checkpoint_payload_limit(0).ok()??;
            let one = runtime.pool.raw_checkpoint_payload_limit(1).ok()??;
            Some((free, raw, raw.checked_sub(one)?))
        })();
        if let Some((free, raw, workspace)) = observed {
            // They describe one balance, not two debits for the same graph.
            self.available = self.available.min(free);
            self.raw = raw;
            self.workspace = workspace;
        } else {
            self.available = 0;
        }
        self
    }

    pub(super) fn live(&self) -> bool {
        self.available.min(self.raw) != 0 && !self.host.lost() && self.host.transactions().checkpoint_active()
    }

    fn limit(&self, roots: u64) -> Option<u64> {
        let workspace = if roots > 1 { self.workspace.checked_mul(roots)? } else { 0 };
        // The raw workspace belongs to the member tail, not to the
        // separately capped logical balance or its receipt allowance.
        Some(self.available.min(self.raw.saturating_sub(workspace)))
    }

    // Both the pre-effect probe and the actual resize count the same live
    // claims. Only the exact returning writer can replace its old debit.
    fn replacement_limit(&self, ledger: &Ledger, claim: Option<&PayloadClaim>) -> Option<u64> {
        self.remaining(ledger, claim, true)?.checked_add(ledger.root_price)
    }

    pub(super) fn covers_live_ledger(&self, runtime: &PoolRuntime) -> bool {
        self.live() && self.remaining(&runtime.pending_payload.lock(), None, false).is_some()
    }

    fn remaining(&self, ledger: &Ledger, claim: Option<&PayloadClaim>, replace: bool) -> Option<u64> {
        // A file probe (including a new claim with no row yet) must not
        // release the workspace of a sibling that was admitted first.
        let floor = if ledger.volumes != 0 || claim.is_some_and(|row| row.volume) {
            self.file_floor.max(self.volume_floor)
        } else { self.file_floor };
        let held = claim.map_or(0, |row| row.fixed);
        let add_root = u64::from(replace && !claim.is_some_and(|row| row.rooted));
        let roots = ledger.roots.checked_add(ledger.replacing)?.checked_add(add_root)?;
        let staged = if roots > 1 { ledger.staged.checked_add(ledger.replacing)? } else { 0 };
        let price = ledger.root_price.max(self.next_price);
        let protected = staged.checked_mul(tidefs_local_object_store::pool::MAX_SHARED_PREPARE_BYTES)?
            .checked_add(floor)?
            .checked_add(ledger.fixed.checked_sub(held)?)?
            .checked_add(roots.checked_mul(price)?)?;
        self.limit(roots)?.checked_sub(protected)
    }
}

// A pin shares the existing file charge, not another credit pool. Reusing
// its slot after a terminal join cannot alias an old writer's ticket.
const SEALS: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Ticket {
    slot: usize,
    birth: NonZeroU64,
}

#[derive(Debug)]
struct Seal {
    birth: NonZeroU64,
    // While the writer is attached its existing debit covers the operation.
    // Detaching leaves this exact part of the debit with the provider.
    retained: Option<(u64, bool)>,
}

#[derive(Debug)]
pub struct PayloadSeal {
    owner: Arc<PendingPayload>,
    ticket: Ticket,
}

impl PayloadSeal {
    /// Upper bound for an append. The root part and every sibling's
    /// outstanding payment are deliberately excluded.
    #[cfg(target_os = "linux")]
    pub fn file_prefix_credit(&self, claim: &PayloadClaim) -> Option<u64> {
        (self.covers(claim) && claim.rooted && !claim.volume && self.owner.lock().attached(claim.seal))
            .then_some(claim.fixed)
    }

    pub fn covers(&self, claim: &PayloadClaim) -> bool {
        Arc::ptr_eq(&self.owner, &claim.owner) && claim.seal == Some(self.ticket)
            && claim.revision == Some(self.ticket.birth)
    }
}

/// A volume keeps its original claim and exclusive export through the
/// entire installation. The slot is not a second debit, and cannot be
/// converted into a filesystem checkpoint or spent by a sibling.
#[cfg(target_os = "linux")]
pub(super) struct VolumeSeal {
    slot: PayloadSeal,
    fixed: u64,
}

#[cfg(target_os = "linux")]
impl VolumeSeal {
    pub(super) fn fence(&self) { self.slot.owner.fence(); }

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

impl Drop for PayloadSeal {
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
    rooted_volume_fixed: u64,
    root_price: u64,
    frontier: u64,
    seals: [Option<Seal>; SEALS],
    #[cfg(target_os = "linux")]
    drains: [Option<Draining>; SEALS],
    #[cfg(target_os = "linux")]
    drain_serial: u64,
}

impl Ledger {
    /// One balance for a prospective disjoint write and for the real
    /// resize. All other fixed debits include the older pinned bodies.
    fn check_growth(&self, runtime: &PoolRuntime, roots: u64, others: u64,
        floor: u64, next: u64, request: u64) -> Result<()> {
        let protected = self.staged_preparation(roots)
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
        Ok(())
    }

    // Allocate on successful funding, never at worker dispatch. A rejected
    // revision cannot invalidate a live image or advance its cover.
    fn issue(&mut self, amount: u64) -> Result<Option<NonZeroU64>> {
        if amount == 0 { return Ok(None); }
        self.frontier = self.frontier.checked_add(1).ok_or(PoolRuntimeError::Bounds)?;
        Ok(NonZeroU64::new(self.frontier))
    }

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
pub(super) struct PendingPayload {
    ledger: Mutex<Ledger>,
    // Logical dirty bytes have a different lifetime from physical payment.
    // A volume can return space after releasing the Pool owner. A file
    // retains its permits even when its physical debit becomes a seal.
    dirty: OnceLock<DirtyBudget>,
    // One import, one publication authority. A lost completion must be
    // able to revoke it while a different attachment holds the owner.
    fenced: std::sync::atomic::AtomicBool,
}

/// One limit for all open and detached writers on an import. Independent
/// of scratch, read replies and the space to publish already accepted data.
pub const MAX_DIRTY_BYTES: u64 = 256 << 20;

#[derive(Debug)]
struct DirtyBudget {
    limit: u64,
    used: AtomicU64,
}

impl DirtyBudget {
    fn used(&self) -> u64 { self.used.load(Ordering::Acquire) }
}

/// One nontransferable balance per filesystem issuer or volume handle.
/// No entry per write. Returning a balance only subtracts this holder's
/// share from the *current* total, never an old snapshot of sibling use.
#[derive(Debug)]
pub struct DirtyWindow {
    owner: Arc<PendingPayload>,
    held: u64,
}

impl PoolRuntime {
    /// Includes other filesystems, detached publication cuts and volumes.
    /// A snapshot is not a reservation.
    pub fn dirty_bytes(&self) -> u64 {
        self.pending_payload.dirty.get().map_or(0, DirtyBudget::used)
    }

    pub fn dirty_limit(&self) -> u64 {
        self.pending_payload.dirty.get().map_or(MAX_DIRTY_BYTES, |budget| budget.limit)
    }

    // First admission fixes the policy even for an offline writer. Never
    // replace a balance already shared with a detached handle.
    #[cfg(target_os = "linux")]
    pub(super) fn set_import_dirty_limit(&self, mib: Option<u64>) -> std::io::Result<()> {
        let limit = mib.unwrap_or(MAX_DIRTY_BYTES >> 20);
        if !(4..=(MAX_DIRTY_BYTES >> 20)).contains(&limit) {
            return Err(std::io::Error::other("expected dirty-mib in 4..=256"));
        }
        if self.pending_payload.budget(limit << 20).limit != limit << 20 {
            return Err(std::io::Error::other("Pool already admitted a different dirty limit"));
        }
        Ok(())
    }

    pub fn dirty_window(&self) -> DirtyWindow {
        DirtyWindow { owner: Arc::clone(&self.pending_payload), held: 0 }
    }
}

impl DirtyWindow {
    #[cfg(feature = "root-sync-fault")]
    pub fn isolated_for_test() -> Self {
        Self { owner: Arc::new(PendingPayload::new(0)), held: 0 }
    }

    pub const fn bytes(&self) -> u64 { self.held }

    /// Scheduling only. Check the real price at admission even if this
    /// probe succeeded. Neither replacement nor release needs free space.
    pub fn can_hold(&self, next: u64) -> bool {
        next <= self.held || next - self.held <= self.owner.dirty.get()
            .map_or(MAX_DIRTY_BYTES, |budget| budget.limit - budget.used())
    }

    /// Start draining substantial contributors with a quarter of the Pool
    /// window still free. Do not turn every small writer into a sync writer
    /// behind a large one. Inside the last MiB any holder can help.
    pub fn writeback_due(&self) -> bool {
        if self.held == 0 { return false; }
        let budget = self.owner.dirty.get().expect("funded window");
        let free = budget.limit - budget.used();
        free <= budget.limit / 4 && (self.held >= budget.limit / 4 || free <= 1 << 20)
    }

    /// Charge the high water before dropping the owner or changing a map.
    /// A failed claim returns the excess to the same account.
    #[must_use]
    pub fn try_grow_to(&mut self, next: u64) -> bool {
        let extra = next.checked_sub(self.held).expect("dirty growth cannot release a live edit");
        if extra == 0 { return true; }
        let budget = self.owner.budget(MAX_DIRTY_BYTES);
        if budget.used.fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            current.checked_add(extra).filter(|n| *n <= budget.limit)
        }).is_err() { return false; }
        self.held = next;
        true
    }

    pub fn release_to(&mut self, next: u64) {
        let freed = self.held.checked_sub(next).expect("dirty debit underflow");
        if freed == 0 { return; }
        let budget = self.owner.dirty.get().expect("funded window");
        let prior = budget.used.fetch_sub(freed, Ordering::AcqRel);
        assert!(prior >= freed);
        self.held = next;
    }
}

impl Drop for DirtyWindow {
    fn drop(&mut self) { self.release_to(0); }
}

impl PendingPayload {
    fn budget(&self, limit: u64) -> &DirtyBudget {
        self.dirty.get_or_init(|| DirtyBudget { limit, used: AtomicU64::new(0) })
    }

    pub(super) fn new(root_price: u64) -> Self {
        Self {
            dirty: OnceLock::new(),
            ledger: Mutex::new(Ledger {
                fixed: 0, roots: 0, staged: 0, replacing: 0, volumes: 0, rooted_volume_fixed: 0,
                root_price, frontier: 0, seals: [const { None }; SEALS],
                #[cfg(target_os = "linux")]
                drains: [const { None }; SEALS],
                #[cfg(target_os = "linux")]
                drain_serial: 0,
            }),
            fenced: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn fence(&self) {
        self.fenced.store(true, std::sync::atomic::Ordering::Release);
    }

    pub(super) fn fenced(&self) -> bool {
        self.fenced.load(std::sync::atomic::Ordering::Acquire)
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

    /// Releasing a *selected* volume cursor can share the Pool with
    /// private volume edits, never a body already entering publication.
    /// A fixed-only grant or staged file does not establish this right.
    #[cfg(target_os = "linux")]
    pub(super) fn private_release_budget(&self, workspace: u64) -> Option<(u64, u64)> {
        let ledger = self.lock();
        if ledger.volumes == 0 || ledger.roots != ledger.volumes
            || ledger.fixed != ledger.rooted_volume_fixed || ledger.staged != 0 || ledger.replacing != 0
            || ledger.seals.iter().any(Option::is_some) || ledger.drains.iter().any(Option::is_some)
        {
            return None;
        }
        Some((ledger.roots, ledger.total().checked_add(workspace)?))
    }

    pub(super) fn root_price(&self) -> u64 {
        self.lock().root_price
    }

    #[cfg(target_os = "linux")]
    fn check_file_successor(&self, ledger: &Ledger, credit: &CheckpointCredit,
        claim: Option<&PayloadClaim>, next: u64) -> Result<()> {
        if claim.is_some_and(|row| !std::ptr::eq(self, row.owner.as_ref()) || row.volume
            || (!row.rooted && row.fixed != 0) || (row.rooted && row.revision.is_none()))
        {
            return Err(PoolRuntimeError::InvalidPayloadClaim);
        }
        if credit.host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        if !credit.live() || next < ledger.root_price
            || claim.is_some_and(|row| ledger.attached(row.seal))
            || !credit.replacement_limit(ledger, claim).is_some_and(|limit| next <= limit)
        {
            return Err(PoolRuntimeError::FileSuccessorDeferred);
        }
        Ok(())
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

/// A finite boundary on existing obligations, not a reservation or a
/// receipt. The capturing semantic owner keeps the runtime alive and
/// checks import identity under the same owner turn as the dirty lookup.
#[derive(Debug)]
pub struct PayloadCut {
    import: Arc<PendingPayload>,
    through: u64,
}

impl PoolRuntime {
    /// The volume must be able to apply its whole edit privately. During
    /// a body handoff there is no issued root to borrow credit from: the
    /// normal resize sees the complete live ledger and the old body cost.
    #[cfg(target_os = "linux")]
    pub fn private_volume_window(&self) -> bool {
        if self.publication_requires_reopen() || self.pending_metadata.is_some()
            || !self.pool.host_selector_busy() || !self.can_protect_ordinary_root() { return false; }
        match &self.publisher {
            super::Publisher::File(credit) => credit.live(),
            super::Publisher::Idle => self.pending_payload.lock().drains.iter().flatten().any(|drain| {
                drain.abandoned_group.is_none()
                    && drain.placement.as_ref().is_some_and(|body| body.current(self.pool()))
            }),
            _ => false,
        }
    }

    #[cfg(target_os = "linux")]
    fn file_successor_floor(&self, dataset: DatasetId, local_floor: u64,
        siblings: impl Iterator<Item = (DatasetId, u64)>, independent: bool) -> Result<u64> {
        if self.publication_requires_reopen() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        let Some(credit) = self.publisher.residual() else { return Err(PoolRuntimeError::FileSuccessorDeferred); };
        if credit.host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        if !self.can_admit_checkpoint_successor() { return Err(PoolRuntimeError::FileSuccessorDeferred); }
        let logical = self.unchanged_grants(dataset, local_floor, siblings, independent)?;
        let floor = self.file_claim_grant_floor(logical, independent)?;
        if floor != credit.file_floor { return Err(PoolRuntimeError::FileSuccessorDeferred); }
        Ok(floor)
    }

    #[cfg(target_os = "linux")]
    fn unchanged_grants(&self, dataset: DatasetId, local_floor: u64,
        siblings: impl Iterator<Item = (DatasetId, u64)>, independent: bool) -> Result<u64> {
        if !independent
            || self.dataset_root(dataset).is_none_or(|root| root.kind != super::DatasetRootKind::Filesystem)
            || local_floor != self.filesystem_reserved_bytes(dataset)
        {
            return Err(PoolRuntimeError::FileSuccessorDeferred);
        }
        let logical = self.other_file_reservations(dataset, siblings)
            .and_then(|peers| peers.checked_add(local_floor))
            .ok_or(PoolRuntimeError::Bounds)?;
        if logical != self.root.file_reservations.total { return Err(PoolRuntimeError::FileSuccessorDeferred); }
        Ok(logical)
    }

    /// Check the exact replacement offer, but do not change the live debit.
    /// A positive answer is not transferable beyond this owner observation.
    #[cfg(target_os = "linux")]
    pub fn preview_checkpoint_file(&self, dataset: DatasetId, local_floor: u64,
        siblings: impl Iterator<Item = (DatasetId, u64)>, claim: Option<&PayloadClaim>, next: u64) -> Result<()> {
        self.file_successor_floor(dataset, local_floor, siblings, true)?;
        let credit = self.publisher.residual().ok_or(PoolRuntimeError::FileSuccessorDeferred)?;
        let ledger = self.pending_payload.lock();
        if ledger.frontier == u64::MAX { return Err(PoolRuntimeError::Bounds); }
        self.pending_payload.check_file_successor(&ledger, credit, claim, next)
    }

    pub fn payload_cut(&self) -> PayloadCut {
        PayloadCut { import: Arc::clone(&self.pending_payload), through: self.pending_payload.lock().frontier }
    }

    pub fn funded_at(&self, cut: &PayloadCut, claim: &PayloadClaim) -> bool {
        Arc::ptr_eq(&self.pending_payload, &cut.import)
            && file_revision(&cut.import, claim).is_some_and(|version| version.get() <= cut.through)
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
struct Draining {
    dataset: [u8; 16],
    ticket: u64,
    abandoned_group: Option<u64>,
    placement: Option<tidefs_local_object_store::pool::BodyWindow>,
    // Present only when the filesystem offers a reversible file cut. No
    // allocation until an actual disjoint writer uses it.
    tail: Option<DrainTail>,
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
struct DrainTail {
    through: u64,
    generation: u64,
    rows: std::collections::BTreeMap<u64, DrainRow>,
}

/// The semantic owner supplies the identity, not a purported permission
/// to commit. The ledger binds it to the live debit before any handoff.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FileVersion {
    pub inode: u64,
    pub birth: u64,
    pub version: u64,
    pub base: u64,
}

/// A live grant can cover only one import and kind. A drain remembers
/// its exact revision across turns. A partition moves the grant itself.
fn file_revision(owner: &Arc<PendingPayload>, claim: &PayloadClaim) -> Option<NonZeroU64> {
    if claim.volume || !claim.rooted || !Arc::ptr_eq(&claim.owner, owner) { return None; }
    claim.revision
}

/// The filesystem has verified the preimage, length and dependency edges.
/// A remaining grant means the file has not spent a close tick. An installed
/// row has converted that debit and must be included in this publication.
#[cfg(target_os = "linux")]
pub struct FileEdit<'a> {
    pub file: FileVersion,
    pub first: u64,
    pub writes: u32,
    pub inherited: u32,
    pub bytes: u64,
    pub pending: Option<&'a PayloadClaim>,
}

/// Two clocks, even when they have the same value: the selected base and
/// the issuance floor at the last handoff. No per-request history is kept.
#[cfg(target_os = "linux")]
pub struct FileBatch {
    pub selected: u64,
    pub issued: u64,
    pub live: u64,
    pub writes: u64,
    pub bytes: u64,
    pub pending: usize,
    pub close_ticks: u64,
    pub successor_limit: u64,
}

/// Prepared under publication exclusion. Only the deferred keys are saved;
/// both the allocator and the sync gate use this same sorted move plan.
#[cfg(target_os = "linux")]
pub struct FilePartition {
    funding: PayloadCut,
    ids: Vec<u64>,
    selected: u64,
    successor: u64,
    writes: u64,
    bytes: u64,
}

#[cfg(target_os = "linux")]
impl FilePartition {
    pub fn deferred(&self) -> &[u64] { &self.ids }
    pub fn selected(&self) -> u64 { self.selected }
    pub fn successor(&self) -> u64 { self.successor }
    pub fn pending_writes(&self) -> u64 { self.writes }
    pub fn pending_bytes(&self) -> u64 { self.bytes }

    pub fn retains(&self, runtime: &PoolRuntime, claim: &PayloadClaim) -> bool {
        runtime.funded_at(&self.funding, claim)
    }
}

#[cfg(target_os = "linux")]
impl PoolRuntime {
    /// A root covers installed versions, not an interval of arrival times.
    /// Every other edit must still be paid for and independently movable.
    /// Fail before the owner gives up any preimage, grant or waiter.
    pub fn partition_files<'a>(&self, dataset: DatasetId, batch: FileBatch,
        rows: impl ExactSizeIterator<Item = Option<FileEdit<'a>>>,
    ) -> Option<FilePartition> {
        if batch.pending == 0 || batch.pending >= rows.len() || batch.issued < batch.selected
            || batch.live < batch.issued || batch.live == u64::MAX
            || batch.close_ticks > (rows.len() - batch.pending) as u64
            || self.projection_source(dataset)?.semantic_generation != batch.selected
        { return None; }
        let mut plan = FilePartition {
            funding: self.payload_cut(), ids: Vec::with_capacity(batch.pending),
            selected: batch.selected.checked_add(1)?, successor: batch.live, writes: 0, bytes: 0,
        };
        let mut prior = None;
        let (mut writes, mut bytes, mut issued) = (0u64, 0u64, batch.issued);
        for row in rows {
            let FileEdit { file, first, writes: n, inherited, bytes: len, pending } = row?;
            let fresh = u64::from(n.checked_sub(inherited)?);
            if prior.is_some_and(|id| id >= file.inode) || len == 0 || n == 0 || n == u32::MAX
                || file.base > batch.selected || file.base >= first || file.version > batch.live
                || first.checked_add(u64::from(n) - 1)? > file.version
                || (inherited == 0 && first <= batch.issued)
                || (inherited != 0 && first.checked_add(u64::from(inherited) - 1)? > batch.issued)
                || (fresh == 0 && file.version > batch.issued)
                || (fresh != 0 && batch.issued.checked_add(fresh)? > file.version)
            { return None; }
            prior = Some(file.inode);
            issued = issued.checked_add(fresh)?;
            writes = writes.checked_add(u64::from(n))?;
            bytes = bytes.checked_add(len)?;
            if let Some(claim) = pending {
                if plan.ids.len() == batch.pending || !plan.retains(self, claim) { return None; }
                plan.ids.push(file.inode);
                plan.writes = plan.writes.checked_add(u64::from(n))?;
                plan.bytes = plan.bytes.checked_add(len)?;
            } else {
                plan.selected = plan.selected.max(file.version);
            }
        }
        if plan.ids.len() != batch.pending || plan.writes > batch.successor_limit
            || writes != batch.writes || bytes != batch.bytes || issued != batch.live
            || plan.selected > batch.live
        { return None; }
        // If the latest write is installed, advance the next root's floor,
        // not an already prepared file's version or its grant revision.
        plan.successor = batch.live.max(plan.selected.checked_add(1)?);
        (plan.successor < u64::MAX).then_some(plan)
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
struct DrainRow {
    file: FileVersion,
    revision: NonZeroU64,
    joined: bool,
}

#[cfg(target_os = "linux")]
impl DrainRow {
    fn current(&self, displayed: FileVersion, claim: Option<&PayloadClaim>, owner: &Arc<PendingPayload>) -> bool {
        let file = self.file;
        if displayed.inode != file.inode || displayed.birth != file.birth || displayed.version != file.version {
            return false;
        }
        if self.joined { return claim.is_none(); }
        displayed.base == file.base && claim.and_then(|c| file_revision(owner, c)) == Some(self.revision)
    }
}

#[cfg(target_os = "linux")]
pub enum FileAdmission {
    Open,
    Wait,
    Disjoint(DrainEdit),
}

/// Valid for one semantic owner turn, never for a provider wait.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct DrainEdit {
    import: Arc<PendingPayload>,
    slot: usize,
    ticket: u64,
    generation: u64,
    admitted: usize,
}

#[cfg(target_os = "linux")]
impl DrainEdit {
    pub fn ticket(&self) -> u64 { self.ticket }
    pub fn permits(&self, generation: u64, limit: u64) -> bool {
        generation == self.generation && self.admitted < SEALS && (self.admitted as u64) < limit
    }

    /// The existing selector has not posted yet. Do not invent residual
    /// credit. Price the whole fresh row on the normal live balances with
    /// the materializing bodies and every other outstanding claim present.
    pub fn preview(&self, runtime: &PoolRuntime, dataset: DatasetId, local_floor: u64,
        siblings: impl Iterator<Item = (DatasetId, u64)>, next: u64) -> Result<bool> {
        if runtime.publication_requires_reopen() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        if !Arc::ptr_eq(&runtime.pending_payload, &self.import) { return Err(PoolRuntimeError::InvalidPayloadClaim); }
        if !runtime.publisher.idle() || !runtime.can_protect_ordinary_root() { return Ok(false); }
        let logical = match runtime.unchanged_grants(dataset, local_floor, siblings, true) {
            Ok(value) => value,
            Err(PoolRuntimeError::FileSuccessorDeferred) => return Ok(false),
            Err(error) => return Err(error),
        };
        let file = runtime.file_claim_grant_floor(logical, true)?;
        let ledger = self.import.lock();
        let Some(active) = &ledger.drains[self.slot] else { return Ok(false); };
        if active.ticket != self.ticket || DatasetId::from_bytes(active.dataset) != dataset || active.abandoned_group.is_some()
            || !active.placement.as_ref().is_some_and(|body| body.current(runtime.pool()))
            || !active.tail.as_ref().is_some_and(|tail| tail.generation == self.generation
                && tail.rows.len() < SEALS) || next < ledger.root_price { return Ok(false); }
        let floor = if ledger.volumes == 0 { file } else { file.max(runtime.volume_write_file_floor()?) };
        let roots = ledger.roots.checked_add(1).ok_or(PoolRuntimeError::Bounds)?;
        match ledger.check_growth(runtime, roots, ledger.total(), floor, next, next) {
            Ok(()) => Ok(true),
            Err(PoolRuntimeError::PhysicalNoSpace { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// The caller still holds the owner. Never authorize a second row
    /// with the same predecessor, or move an old claim across the cut.
    pub fn accept(&self, runtime: &PoolRuntime, file: FileVersion, claim: &PayloadClaim) -> bool {
        if runtime.publication_requires_reopen() || !runtime.publisher.idle()
            || !Arc::ptr_eq(&runtime.pending_payload, &self.import)
            || self.generation.checked_add(1) != Some(file.version) || file.base >= file.version
        { return false; }
        let Some(revision) = file_revision(&self.import, claim) else { return false; };
        let mut ledger = self.import.lock();
        if ledger.attached(claim.seal) { return false; }
        let Some(active) = &mut ledger.drains[self.slot] else { return false; };
        if active.ticket != self.ticket || active.abandoned_group.is_some() { return false; }
        let Some(tail) = &mut active.tail else { return false; };
        if !active.placement.as_ref().is_some_and(|body| body.current(runtime.pool()))
            || tail.rows.len() >= SEALS || tail.generation != self.generation || revision.get() <= tail.through
        { return false; }
        let std::collections::btree_map::Entry::Vacant(slot) = tail.rows.entry(file.inode) else { return false; };
        slot.insert(DrainRow { file, revision, joined: false });
        tail.generation = file.version;
        true
    }
}

/// Shared by the import's attachments. This is a handle to the actual
/// funding ledger, not a snapshot of a receiver or a second set of locks.
#[derive(Clone)]
pub struct ImportDependencies(Arc<PendingPayload>);

impl ImportDependencies {
    pub fn fence(&self) {
        self.0.fence();
    }

    pub fn fenced(&self) -> bool {
        self.0.fenced()
    }
}

#[cfg(target_os = "linux")]
impl ImportDependencies {
    /// A loss reported by this import's provider closes admission even if
    /// no collector currently owns the Pool. A healthy provider cannot
    /// clear an earlier failure. No lock, I/O or wait on the owner.
    pub fn provider_lost(&self, host: Option<&tidefs_local_object_store::host_io::HostIo>) -> bool {
        if host.is_some_and(|host| host.lost()) {
            if !self.fenced() { self.fence(); }
            return true;
        }
        false
    }

    pub fn unavailable(&self, host: Option<&tidefs_local_object_store::host_io::HostIo>) -> bool {
        self.provider_lost(host) || self.fenced()
    }

    pub fn file_admission(&self, dataset: [u8; 16]) -> FileAdmission {
        let ledger = self.0.lock();
        let Some((slot, active)) = ledger.drains.iter().enumerate().find_map(|(slot, entry)| {
            entry.as_ref().filter(|d| d.dataset == dataset && d.abandoned_group.is_none()).map(|d| (slot, d))
        }) else { return FileAdmission::Open; };
        let Some(tail) = &active.tail else { return FileAdmission::Wait; };
        if active.placement.is_none() || tail.rows.len() >= SEALS { return FileAdmission::Wait; }
        FileAdmission::Disjoint(DrainEdit { import: Arc::clone(&self.0), slot, ticket: active.ticket,
            generation: tail.generation, admitted: tail.rows.len() })
    }

    /// Only a non-partitionable live group needs this exclusion. The
    /// selector opens a priced successor immediately on taking custody.
    pub fn materializing(&self, dataset: [u8; 16]) -> bool {
        !self.permits(dataset, None)
    }

    pub fn permits(&self, dataset: [u8; 16], ticket: Option<u64>) -> bool {
        let ledger = self.0.lock();
        ledger.drains.iter().flatten().find(|d| d.dataset == dataset && d.abandoned_group.is_none())
            .map(|row| row.ticket) == ticket
    }

    /// A live ticket prevents takeover. An abandoned group instead needs
    /// the departing owner's terminal barrier before the engine may leave.
    pub fn owes_file_drain(&self, dataset: [u8; 16]) -> bool {
        self.0.lock().drains.iter().flatten().any(|row| row.dataset == dataset)
    }

    pub fn abandoned_drain(&self) -> Option<([u8; 16], u64)> {
        self.0.lock().drains.iter().flatten()
            .find_map(|row| row.abandoned_group.map(|group| (row.dataset, group)))
    }

    pub fn complete_abandoned_drain(&self, dataset: [u8; 16], group: u64) {
        let mut ledger = self.0.lock();
        if let Some(slot) = ledger.drains.iter_mut().find(|slot| {
            slot.as_ref().is_some_and(|row| row.dataset == dataset && row.abandoned_group == Some(group))
        }) { *slot = None; }
    }

    /// Discharge only abandoned duties proved by this dataset's selected
    /// group and a subsequent successful final member barrier.
    pub fn finish_file_drains(&self, dataset: [u8; 16], through: u64) {
        let mut ledger = self.0.lock();
        for slot in &mut ledger.drains {
            if slot.as_ref().is_some_and(|row| row.dataset == dataset
                && row.abandoned_group.is_some_and(|group| group <= through))
            {
                *slot = None;
            }
        }
    }
}

/// Where a spent placement went. Merely returning from an operation
/// does not prove that anybody took over its publication obligation.
#[cfg(target_os = "linux")]
pub enum FileDrainHandoff {
    Publishing(u64),
    SyncedThrough(u64),
}

/// Non-cloneable custody. No removal or reuse of the slot is possible
/// until handoff to the selector, cancellation or terminal failure.
#[cfg(target_os = "linux")]
#[must_use]
pub struct FileDrain {
    cut: PayloadCut,
    dataset: [u8; 16],
    slot: usize,
    ticket: u64,
    publish_on_drop: Option<u64>,
    rows: Box<[DrainRow]>,
}

#[cfg(target_os = "linux")]
impl FileDrain {
    pub const WIDTH: usize = SEALS;

    pub fn fits_group(count: usize) -> bool { (2..=Self::WIDTH).contains(&count) }

    pub fn ticket(&self, runtime: &PoolRuntime, dataset: [u8; 16]) -> Option<u64> {
        (Arc::ptr_eq(&runtime.pending_payload, &self.cut.import) && self.dataset == dataset)
            .then_some(self.ticket)
    }

    /// Only the live ticket can release this duty. It stays armed across
    /// waits, errors and cancellation. The admission decision to leave
    /// dirty data in the open group must precede any placement.
    #[must_use]
    pub fn handoff(&mut self, dataset: [u8; 16], to: FileDrainHandoff) -> bool {
        if self.dataset != dataset { return false; }
        let Some(owed) = self.publish_on_drop else { return true; };
        let covered = match to {
            FileDrainHandoff::Publishing(group) => owed == group,
            FileDrainHandoff::SyncedThrough(through) => owed <= through,
        };
        if covered { self.publish_on_drop = None; }
        covered
    }

    /// One member operation has actually posted or returned. This is
    /// specific to this drain; activity elsewhere on the Pool is irrelevant.
    pub fn place(&self, body: Option<&tidefs_local_object_store::pool::PendingHostBody>) {
        let mut ledger = self.cut.import.lock();
        let active = ledger.drains[self.slot].as_mut().expect("live drain");
        debug_assert_eq!(active.ticket, self.ticket);
        active.placement = body.and_then(|pending| pending.buffer_window());
    }

    pub fn matches_row(&self, runtime: &PoolRuntime, file: FileVersion, claim: &PayloadClaim) -> bool {
        self.rows.binary_search_by_key(&file.inode, |row| row.file.inode).ok().is_some_and(|at| {
            let row = &self.rows[at];
            !row.joined && runtime.funded_at(&self.cut, claim)
                && row.current(file, Some(claim), &self.cut.import)
        })
    }

    pub fn generation(&self, frozen: u64) -> u64 {
        let ledger = self.cut.import.lock();
        ledger.drains[self.slot].as_ref().and_then(|d| d.tail.as_ref())
            .map_or(frozen, |tail| tail.generation)
    }

    /// Only ordered collection can mark a row joined. A missing live
    /// claim on its own is not evidence that the file was materialized.
    pub fn record_join(&mut self, group: u64, start: usize, count: usize) {
        assert_eq!(*self.publish_on_drop.get_or_insert(group), group);
        for row in &mut self.rows[start..start + count] { row.joined = true; }
    }

    /// The callback inspects only the locked filesystem's inode/buffer
    /// indices. It must not enter the ledger or perform I/O. Count plus
    /// disjoint membership proves exact coverage, including the open tail.
    pub fn covers<'a>(&self, runtime: &PoolRuntime, dataset: [u8; 16], live: usize,
        mut lookup: impl FnMut(u64) -> Option<(FileVersion, Option<&'a PayloadClaim>)>) -> bool
    {
        if self.ticket(runtime, dataset).is_none() { return false; }
        let mut expected = 0;
        for row in &self.rows {
            let Some((file, claim)) = lookup(row.file.inode) else { return false; };
            if !row.current(file, claim, &self.cut.import) { return false; }
            expected += usize::from(!row.joined);
        }
        let ledger = self.cut.import.lock();
        let Some(active) = &ledger.drains[self.slot] else { return false; };
        if active.ticket != self.ticket || active.abandoned_group.is_some() { return false; }
        if let Some(tail) = &active.tail {
            if active.placement.is_some() { return false; }
            for (&id, row) in &tail.rows {
                if self.rows.binary_search_by_key(&id, |old| old.file.inode).is_ok() { return false; }
                let Some((file, claim)) = lookup(id) else { return false; };
                if !row.current(file, claim, &self.cut.import) { return false; }
            }
            expected += tail.rows.len();
        }
        expected == live
    }

    pub fn all_installed(&self) -> bool {
        self.rows.iter().all(|row| row.joined)
    }

    pub fn batch(&self, start: usize) -> ([u64; SEALS], usize) {
        let mut batch = [0; SEALS];
        let rows = &self.rows[start..];
        let count = rows.len().min(SEALS);
        for (slot, row) in batch.iter_mut().zip(rows) { *slot = row.file.inode; }
        (batch, count)
    }
}

#[cfg(target_os = "linux")]
impl Drop for FileDrain {
    fn drop(&mut self) {
        let mut ledger = self.cut.import.lock();
        let slot = &mut ledger.drains[self.slot];
        // The entire import is already unusable after a fence. Never
        // turn a lost provider or publisher into a retryable sync.
        if let Some(group) = self.publish_on_drop.filter(|_| {
            !self.cut.import.fenced()
        }) {
            let abandoned = slot.as_mut().expect("live drain slot");
            abandoned.abandoned_group = Some(group);
            abandoned.tail = None;
        } else {
            *slot = None;
        }
    }
}

impl PoolRuntime {
    pub fn import_dependencies(&self) -> ImportDependencies {
        ImportDependencies(Arc::clone(&self.pending_payload))
    }
}

#[cfg(target_os = "linux")]
impl PoolRuntime {
    /// Called by the semantic owner with exclusive admission held. It
    /// supplies its existing ordered, unique dirty keys before yielding.
    pub fn begin_file_drain<'a>(&self, dataset: [u8; 16], allow_tail_at: Option<u64>,
        claims: impl ExactSizeIterator<Item = Option<(FileVersion, &'a PayloadClaim)>>,
    ) -> Result<Option<FileDrain>> {
        self.freeze_files(dataset, allow_tail_at, None, claims)
    }

    /// A sync can take the group's one physical turn only if the entire
    /// set, including the requested version, fits right now. An existing
    /// install is not a reason to wait for a peer or split an offer.
    pub fn offer_file_group<'a>(&self, dataset: [u8; 16], allow_tail_at: Option<u64>, target: FileVersion,
        claims: impl ExactSizeIterator<Item = Option<(FileVersion, &'a PayloadClaim)>>,
    ) -> Result<Option<FileDrain>> {
        if !FileDrain::fits_group(claims.len()) { return Ok(None); }
        self.freeze_files(dataset, allow_tail_at, Some(target), claims)
    }

    fn freeze_files<'a>(&self, dataset: [u8; 16], allow_tail_at: Option<u64>, target: Option<FileVersion>,
        claims: impl ExactSizeIterator<Item = Option<(FileVersion, &'a PayloadClaim)>>,
    ) -> Result<Option<FileDrain>> {
        let invalid = || PoolRuntimeError::InvalidPayloadClaim;
        let mut rows = Vec::with_capacity(claims.len());
        for entry in claims {
            let (file, claim) = entry.ok_or_else(invalid)?;
            let revision = file_revision(&self.pending_payload, claim).ok_or_else(invalid)?;
            if rows.last().is_some_and(|last: &DrainRow| last.file.inode >= file.inode) { return Err(invalid()); }
            rows.push(DrainRow { file, revision, joined: false });
        }
        if rows.is_empty() { return Err(invalid()); }
        let mut ledger = self.pending_payload.lock();
        if let Some(target) = target {
            if !rows.iter().any(|row| row.file == target)
                || ledger.seals.iter().filter(|slot| slot.is_none()).count() < rows.len()
                || ledger.seals.iter().flatten().any(|seal| rows.iter().any(|row| row.revision == seal.birth))
            { return Ok(None); }
        }
        if ledger.drains.iter().flatten().any(|d| d.dataset == dataset) { return Ok(None); }
        let Some(slot) = ledger.drains.iter().position(Option::is_none) else { return Ok(None); };
        let cut = PayloadCut { import: Arc::clone(&self.pending_payload), through: ledger.frontier };
        let ticket = ledger.drain_serial.checked_add(1).ok_or(PoolRuntimeError::Bounds)?;
        ledger.drain_serial = ticket;
        let tail = allow_tail_at.map(|generation| DrainTail { through: cut.through, generation,
            rows: std::collections::BTreeMap::new() });
        ledger.drains[slot] = Some(Draining { dataset, ticket, tail, placement: None, abandoned_group: None });
        Ok(Some(FileDrain { cut, slot, dataset, ticket, publish_on_drop: None, rows: rows.into_boxed_slice() }))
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
    revision: Option<NonZeroU64>,
    seal: Option<Ticket>,
}
impl PayloadClaim {
    pub(super) fn new(owner: &Arc<PendingPayload>) -> Self {
        Self {
            owner: Arc::clone(owner),
            fixed: 0,
            rooted: false,
            volume: false,
            revision: None,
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
    pub fn pin_file(&mut self, runtime: &PoolRuntime) -> Result<Option<PayloadSeal>> {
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

    fn pin_slot(&mut self, runtime: &PoolRuntime) -> Result<Option<PayloadSeal>> {
        #[cfg(target_os = "linux")]
        let successor = match &runtime.publisher {
            super::Publisher::Idle => { self.check_flush(runtime)?; None }
            super::Publisher::File(credit) if !self.volume && self.rooted
                && runtime.pool.has_single_raw_checkpoint_inventory()
                && runtime.can_admit_checkpoint_successor() => Some(credit),
            super::Publisher::Volume { .. } if runtime.volume_covers_file(self) => None,
            _ => return Ok(None),
        };
        #[cfg(not(target_os = "linux"))]
        self.check_flush(runtime)?;
        let mut ledger = self.owner.lock();
        #[cfg(target_os = "linux")]
        if let Some(credit) = successor {
            match runtime.pending_payload.check_file_successor(&ledger, credit, Some(self), self.cost(&ledger)) {
                Ok(()) => (),
                Err(PoolRuntimeError::FileSuccessorDeferred) => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        if ledger.attached(self.seal) { return Ok(None); }
        let Some(slot) = ledger.seals.iter().position(Option::is_none) else { return Ok(None); };
        let birth = self.revision.ok_or(PoolRuntimeError::InvalidPayloadClaim)?;
        let ticket = Ticket { slot, birth };
        ledger.seals[slot] = Some(Seal { birth, retained: None });
        self.seal = Some(ticket);
        Ok(Some(PayloadSeal { owner: Arc::clone(&self.owner), ticket }))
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
        let successor = match runtime.publisher {
            super::Publisher::Idle => false,
            super::Publisher::File(_) | super::Publisher::Volume { .. } => true,
            super::Publisher::Physical { .. } => return Err(PoolRuntimeError::InvalidPayloadClaim),
        };
        #[cfg(not(target_os = "linux"))]
        let successor = false;
        #[cfg(target_os = "linux")]
        if successor {
            if self.volume || !Arc::ptr_eq(&self.owner, &runtime.pending_payload) {
                return Err(PoolRuntimeError::InvalidPayloadClaim);
            }
            let floor = runtime.file_successor_floor(dataset, local_floor, dirty_siblings, independent)?;
            return self.resize_inner(runtime, floor, next, growth, next != 0, true);
        }
        let protected = if growth == 0 {
            0
        } else {
            let logical = runtime.other_file_reservations(dataset, dirty_siblings)
                .and_then(|peers| peers.checked_add(local_floor))
                .ok_or(PoolRuntimeError::PhysicalNoSpace { requested_bytes: growth, available_bytes: 0 })?;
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
        let successor = self.volume && runtime.can_admit_checkpoint_successor();
        self.resize_inner(runtime, floor, next, request, rooted, successor)
    }

    fn resize_inner(
        &mut self, runtime: &PoolRuntime, floor: u64, next: u64,
        request: u64, rooted: bool, successor: bool,
    ) -> Result<()> {
        if !Arc::ptr_eq(&self.owner, &runtime.pending_payload) {
            return Err(PoolRuntimeError::InvalidPayloadClaim);
        }
        #[cfg(target_os = "linux")]
        match runtime.publisher {
            super::Publisher::Volume { .. } if self.volume || !successor => return Err(PoolRuntimeError::volume_selector_busy()),
            super::Publisher::Physical { .. } => return Err(PoolRuntimeError::InvalidPayloadClaim),
            _ => (),
        }
        let mut ledger = self.owner.lock();
        let pinned = ledger.attached(self.seal);
        let old = if pinned { 0 } else { self.cost(&ledger) };
        #[cfg(target_os = "linux")]
        if let Some(credit) = runtime.publisher.residual() {
            if self.volume {
                // No file reservation can be converted by a sibling volume.
                // Include the larger live floor through the complete root
                // transition, even for an equal-price overwrite.
                if credit.host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
                if !successor || !rooted || pinned || !credit.live() || next < ledger.root_price
                    || floor != credit.volume_floor
                    || !credit.replacement_limit(&ledger, Some(self))
                        .is_some_and(|limit| next <= limit)
                { return Err(PoolRuntimeError::volume_selector_busy()); }
            } else {
                if !successor { return Err(PoolRuntimeError::InvalidPayloadClaim); }
                if !rooted || floor != credit.file_floor { return Err(PoolRuntimeError::FileSuccessorDeferred); }
                self.owner.check_file_successor(&ledger, credit, Some(self), next)?;
            }
        } else if successor {
            return Err(PoolRuntimeError::FileSuccessorDeferred);
        }
        if !pinned && old == next && self.rooted == rooted {
            self.revision = ledger.issue(next)?;
            return Ok(());
        }
        let fixed = next.checked_sub(if rooted { ledger.root_price } else { 0 })
            .ok_or(PoolRuntimeError::InvalidPayloadClaim)?;
        let others = ledger.total() - old;
        let roots = ledger.roots - u64::from(self.rooted && !pinned) + u64::from(rooted);
        if !successor && next > old {
            ledger.check_growth(runtime, roots, others, floor, next, request)?;
        }
        others.checked_add(next).ok_or(PoolRuntimeError::Bounds)?;
        // Change shared ownership only after every capacity check succeeds.
        self.revision = ledger.issue(next)?;
        if !ledger.retain(self.seal.take(), self.fixed, self.rooted) { ledger.fixed -= self.fixed; }
        ledger.fixed += fixed;
        ledger.roots = roots;
        if self.volume {
            ledger.volumes = ledger.volumes - u64::from(self.rooted) + u64::from(rooted);
            ledger.rooted_volume_fixed = ledger.rooted_volume_fixed
                - if self.rooted { self.fixed } else { 0 }
                + if rooted { fixed } else { 0 };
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
                ledger.rooted_volume_fixed -= self.fixed;
            }
            self.fixed = 0;
            self.revision = None;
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
    /// A namespace grant never pays for a buffered body. Inspect the
    /// borrowed live rows under the same ledger cut, without detaching
    /// any credit or allocating a drain. The dataset checks the births.
    /// Iterate only resident claims; the iterator must not reenter the ledger.
    #[cfg(target_os = "linux")]
    pub fn covers_open_files<'a>(&self, runtime: &PoolRuntime, dataset: [u8; 16],
        files: impl Iterator<Item = &'a PayloadClaim>) -> bool
    {
        if dataset != *super::ROOT_DATASET_ID.as_bytes() || !self.funds_metadata_group()
            || !Arc::ptr_eq(&runtime.pending_payload, &self.0.owner) || !runtime.publisher.idle()
        { return false; }
        let ledger = self.0.owner.lock();
        if ledger.staged == 0 || ledger.attached(self.0.seal)
            || ledger.drains.iter().flatten().any(|drain| drain.dataset == dataset)
        { return false; }
        for claim in files {
            if !claim.rooted || claim.volume || !Arc::ptr_eq(&claim.owner, &self.0.owner)
                || ledger.attached(claim.seal)
                || claim.revision.is_none_or(|revision| revision.get() > ledger.frontier)
            { return false; }
        }
        true
    }

    /// A clean root on a single-dataset import can pay for a run of
    /// ordinary creates. Unlike a staged body, preparation has not yet
    /// happened. Keep the entire debit, not just its root. Subsequent
    /// file writes still buy their own payload grants in the same ledger.
    #[cfg(target_os = "linux")]
    pub fn try_metadata_group(runtime: &PoolRuntime) -> Result<Option<Self>> {
        if !runtime.can_protect_ordinary_root() || runtime.pending_metadata.is_some()
            || !runtime.publisher.idle() || runtime.pending_payload.total() != 0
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
    pub fn funds_metadata_group(&self) -> bool {
        self.0.rooted && !self.0.volume && self.0.fixed != 0
    }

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

#[cfg(all(test, target_os = "linux"))]
mod drain_custody_tests {
    use super::*;

    #[test]
    fn cancelling_spent_drain_leaves_exact_debt_without_excluding_a_sibling() {
        let import = Arc::new(PendingPayload::new(0));
        let deps = ImportDependencies(Arc::clone(&import));
        let dataset = [1; 16];
        import.lock().drains[0] = Some(Draining { dataset, ticket: 7, placement: None, tail: None, abandoned_group: None });
        let mut drain = FileDrain {
            cut: PayloadCut { import, through: 0 }, dataset, slot: 0, ticket: 7,
            publish_on_drop: None, rows: Box::new([DrainRow {
                file: FileVersion { inode: 9, birth: 1, version: 2, base: 1 }, revision: NonZeroU64::MIN, joined: false,
            }]),
        };
        assert!(!deps.permits(dataset, None));
        assert!(!deps.permits(dataset, Some(6)));
        assert!(deps.permits(dataset, Some(7)));
        assert!(deps.permits([2; 16], None));
        drain.record_join(13, 0, 1);
        assert!(!drain.handoff(dataset, FileDrainHandoff::Publishing(14)));
        assert!(!drain.handoff([2; 16], FileDrainHandoff::SyncedThrough(13)));
        assert!(!drain.handoff(dataset, FileDrainHandoff::SyncedThrough(12)));
        drop(drain);
        assert!(!deps.materializing(dataset));
        assert_eq!(deps.abandoned_drain(), Some((dataset, 13)));
        deps.finish_file_drains(dataset, 12);
        deps.finish_file_drains([2; 16], 13);
        assert_eq!(deps.abandoned_drain(), Some((dataset, 13)));
        deps.0.lock().drains[1] = Some(Draining { dataset: [2; 16], ticket: 8, placement: None, tail: None, abandoned_group: Some(11) });
        deps.finish_file_drains(dataset, 13);
        assert_eq!(deps.abandoned_drain(), Some(([2; 16], 11)));
    }
}
