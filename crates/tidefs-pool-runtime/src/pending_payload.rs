// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Unpublished dataset payload on one imported pool. These are transient debits,
//! not allocator receipts, memory limits or durable acknowledgements.
use super::{DatasetId, PoolRuntime, PoolRuntimeError, Result};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

// Keep each writer's private costs separate from the price of its next
// canonical root. A catalog edit changes every such publication at once.
#[derive(Debug)]
struct Ledger {
    fixed: u64,
    roots: u64,
    staged: u64,
    root_price: u64,
    parked: Option<ParkedAppend>,
}

impl Ledger {
    fn total(&self) -> u64 {
        // Both resize and selection check the aggregate before installing it.
        self.fixed + self.roots * self.root_price + self.parked.as_ref().map_or(0, |p| p.bytes)
    }
}

#[derive(Debug)]
pub(super) struct PendingPayload(Mutex<Ledger>);
impl PendingPayload {
    pub(super) fn new(root_price: u64) -> Self {
        Self(Mutex::new(Ledger { fixed: 0, roots: 0, staged: 0, root_price, parked: None }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn total(&self) -> u64 {
        self.lock().total()
    }

    // The usual commit reserve can carry a lone checkpoint. If another
    // writer must still use Data afterwards, a catalog edit must leave the
    // bounded filesystem dependencies above that reserve as well.
    pub(super) fn administrative_floor(&self) -> Option<u64> {
        let ledger = self.lock();
        let staged = if ledger.roots > 1 { ledger.staged } else { 0 };
        let dependencies = staged.checked_mul(tidefs_local_object_store::pool::MAX_SHARED_PREPARE_BYTES)?;
        ledger.total().checked_add(dependencies)
    }

    pub(super) fn root_price(&self) -> u64 {
        self.lock().root_price
    }

    // Preview only growth. A shorter root cannot release capacity before
    // the barrier has selected it. A concurrent drop only reduces the bill.
    pub(super) fn growth(&self, price: u64) -> Option<u64> {
        let ledger = self.lock();
        ledger.roots.checked_mul(price.saturating_sub(ledger.root_price))
    }

    pub(super) fn select(&self, price: u64) -> Option<()> {
        let mut ledger = self.lock();
        ledger.fixed.checked_add(ledger.roots.checked_mul(price)?)?
            .checked_add(ledger.parked.as_ref().map_or(0, |p| p.bytes))?;
        ledger.root_price = price;
        Some(())
    }

    pub(super) fn replacement_protection(
        owner: &Arc<Self>,
        staged: Option<&StagedFileCheckpoint>,
        root_price: u64,
    ) -> Result<Option<u64>> {
        let ledger = owner.lock();
        let replaced = u64::from(staged.is_some());
        if ledger.parked.is_some() || ledger.staged != replaced
            || staged.is_some_and(|row| !row.0.rooted || !Arc::ptr_eq(&row.0.owner, owner))
        {
            return Ok(None);
        }
        // Price the root and every peer at the greater of the installed
        // and proposed prices. The exact closure pays for the replaced row.
        let roots = ledger.roots.checked_sub(replaced).ok_or(PoolRuntimeError::InvalidPayloadClaim)?;
        let protection = roots.checked_mul(root_price.max(ledger.root_price))
            .and_then(|n| n.checked_add(ledger.fixed)).ok_or(PoolRuntimeError::Bounds)?;
        Ok(Some(protection))
    }

    pub(super) fn park(
        owner: &Arc<Self>, bytes: u64, staged: &mut Option<StagedFileCheckpoint>,
    ) -> Result<Option<ParkedAppendHold>> {
        let mut ledger = owner.lock();
        let replaced = u64::from(staged.is_some());
        if ledger.parked.is_some() || ledger.staged != replaced
            || staged.as_ref().is_some_and(|row| !row.0.rooted || !Arc::ptr_eq(&row.0.owner, owner))
        {
            return Ok(None);
        }
        let roots = ledger.roots.checked_sub(replaced).ok_or(PoolRuntimeError::InvalidPayloadClaim)?;
        ledger.fixed.checked_add(roots.checked_mul(ledger.root_price).ok_or(PoolRuntimeError::Bounds)?)
            .and_then(|n| n.checked_add(bytes)).ok_or(PoolRuntimeError::Bounds)?;
        let id = Arc::new(AtomicU8::new(ParkPhase::Ready as u8));
        ledger.roots = roots;
        ledger.staged -= replaced;
        let mut staged = staged.take();
        if let Some(row) = &mut staged {
            debug_assert_eq!(row.0.fixed, 0);
            row.0.rooted = false;
        }
        ledger.parked = Some(ParkedAppend { id: Arc::clone(&id), bytes });
        Ok(Some(ParkedAppendHold { owner: Arc::clone(owner), id, started: false, staged }))
    }

    pub(super) fn parked(&self) -> bool {
        self.lock().parked.is_some()
    }

    pub(super) fn parked_requires_reopen(&self) -> bool {
        self.lock().parked.as_ref().is_some_and(|p| p.phase_is(ParkPhase::Fenced))
    }

}

#[derive(Clone, Copy)]
#[repr(u8)]
enum ParkPhase { Ready, Installed, Canceled, Fenced }

#[derive(Debug)]
struct ParkedAppend {
    id: Arc<AtomicU8>,
    bytes: u64,
}

impl ParkedAppend {
    fn phase_is(&self, phase: ParkPhase) -> bool {
        self.id.load(Ordering::Acquire) == phase as u8
    }
}

/// The prepared checkpoint's debit stays in the ledger through selection.
/// Cancellation can return a staged row to its original owner. Dropping
/// an owned row without returning it, or losing a submitted turn, keeps
/// the debit and fences the owner until reopen.
#[derive(Debug)]
pub(super) struct ParkedAppendHold {
    owner: Arc<PendingPayload>,
    id: Arc<AtomicU8>,
    started: bool,
    staged: Option<StagedFileCheckpoint>,
}

impl ParkedAppendHold {
    pub(super) fn is_owned_by(&self, runtime: &PoolRuntime) -> bool {
        Arc::ptr_eq(&self.owner, &runtime.pending_payload)
    }

    pub(super) fn slot(&self, claim: PayloadClaim) -> ParkedFileWriteSlot {
        ParkedFileWriteSlot { id: Arc::clone(&self.id), claim }
    }

    pub(super) fn submitted(&mut self) {
        self.started = true;
    }

    pub(super) fn decline(mut self, staged: &mut Option<StagedFileCheckpoint>) {
        assert!(staged.is_none(), "a parked turn must return to an empty staging slot");
        let mut ledger = self.owner.lock();
        if let Some(mut row) = self.staged.take() {
            row.0.rooted = true;
            ledger.roots += 1;
            ledger.staged += 1;
            *staged = Some(row);
        }
        self.id.store(ParkPhase::Canceled as u8, Ordering::Release);
        ledger.parked = None;
    }

    pub(super) fn install(self) {
        let mut ledger = self.owner.lock();
        ledger.parked = None;
        self.id.store(ParkPhase::Installed as u8, Ordering::Release);
    }
}

impl Drop for ParkedAppendHold {
    fn drop(&mut self) {
        let mut ledger = self.owner.lock();
        if let Some(parked) = &mut ledger.parked {
            if Arc::ptr_eq(&parked.id, &self.id) {
                if self.started || self.staged.is_some() {
                    self.id.store(ParkPhase::Fenced as u8, Ordering::Release);
                } else {
                    self.id.store(ParkPhase::Canceled as u8, Ordering::Release);
                    ledger.parked = None;
                }
            }
        }
    }
}

/// One precharged file slot; taking it during a parked append issues no
/// member I/O and transfers the existing claim without a refund or resize.
/// A claim alone does not permit a filesystem mutation or a write reply.
#[derive(Debug)]
pub struct ParkedFileWriteSlot {
    id: Arc<AtomicU8>,
    claim: PayloadClaim,
}

impl ParkedFileWriteSlot {
    pub fn take(self, cost: u64) -> Option<ParkedFileWrite> {
        let ledger = self.claim.owner.lock();
        if cost == 0 || cost > self.claim.cost(&ledger)
            || !ledger.parked.as_ref().is_some_and(|p| p.phase_is(ParkPhase::Ready) && Arc::ptr_eq(&p.id, &self.id))
        {
            return None;
        }
        drop(ledger);
        Some(ParkedFileWrite { id: self.id, claim: self.claim })
    }
}

/// The slot was accepted while the turn was parked. Its original debit
/// moves into normal buffering only after this exact turn has installed.
#[must_use]
#[derive(Debug)]
pub struct ParkedFileWrite {
    id: Arc<AtomicU8>,
    claim: PayloadClaim,
}

impl ParkedFileWrite {
    pub fn reserved_bytes(&self) -> u64 {
        self.claim.reserved_bytes()
    }

    pub fn into_payload(self, runtime: &PoolRuntime) -> Option<PayloadClaim> {
        if self.id.load(Ordering::Acquire) != ParkPhase::Installed as u8
            || !Arc::ptr_eq(&self.claim.owner, &runtime.pending_payload)
            || runtime.publication_requires_reopen()
        {
            return None;
        }
        Some(self.claim)
    }
}

/// One dataset writer's unpublished physical append cost, in Pool credit units.
/// Dropping the claim abandons its reservation, not any durable data.
#[derive(Debug)]
pub struct PayloadClaim {
    owner: Arc<PendingPayload>,
    fixed: u64,
    rooted: bool,
}
impl PayloadClaim {
    pub(super) fn new(owner: &Arc<PendingPayload>) -> Self {
        Self {
            owner: Arc::clone(owner),
            fixed: 0,
            rooted: false,
        }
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
    pub fn replace_filesystem(
        &mut self,
        runtime: &PoolRuntime,
        dataset: DatasetId,
        local_floor: u64,
        dirty_siblings: impl Iterator<Item = (DatasetId, u64)>,
        next: u64,
    ) -> Result<()> {
        let held = self.reserved_bytes();
        let growth = next.saturating_sub(held);
        let protected = if growth == 0 {
            0
        } else {
            let logical = runtime.other_file_reservations(dataset, dirty_siblings)
                .and_then(|peers| peers.checked_add(local_floor))
                .ok_or(PoolRuntimeError::PhysicalNoSpace { requested_bytes: growth, available_bytes: 0 })?;
            runtime.file_append_floor(logical)?
        };
        // Admission prices the entire replacement claim. This caller asks
        // for its growth, so an error must report headroom beyond the held
        // prefix. The shared runtime borrow keeps this claim's root price
        // fixed across the quote and resize.
        self.resize(runtime, protected, next, growth, next != 0).map_err(|error| match error {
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
        if !Arc::ptr_eq(&self.owner, &runtime.pending_payload) {
            return Err(PoolRuntimeError::InvalidPayloadClaim);
        }
        let mut ledger = self.owner.lock();
        let old = self.cost(&ledger);
        if old == next && self.rooted == rooted {
            return Ok(());
        }
        let fixed = next.checked_sub(if rooted { ledger.root_price } else { 0 })
            .ok_or(PoolRuntimeError::InvalidPayloadClaim)?;
        let others = ledger.total() - old;
        let roots = ledger.roots - u64::from(self.rooted) + u64::from(rooted);
        if next > old {
            if let Some(parked) = &ledger.parked {
                return Err(if parked.phase_is(ParkPhase::Fenced) { PoolRuntimeError::PublicationRequiresReopen } else {
                    PoolRuntimeError::PhysicalNoSpace { requested_bytes: request, available_bytes: 0 }
                });
            }
            let protected = others.checked_add(floor).ok_or(PoolRuntimeError::Bounds)?;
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
        ledger.fixed = ledger.fixed - self.fixed + fixed;
        ledger.roots = roots;
        self.fixed = fixed;
        self.rooted = rooted;
        Ok(())
    }

    pub(super) fn check_flush(&self, runtime: &PoolRuntime) -> Result<()> {
        let ledger = self.owner.lock();
        let own = self.cost(&ledger);
        let others = ledger.total() - own;
        drop(ledger);
        runtime.check_payload_capacity(own, others, own)
    }

    /// Transfer one buffered file's root to its filesystem's checkpoint.
    pub fn into_staged_checkpoint(mut self) -> StagedFileCheckpoint {
        assert!(self.rooted);
        let mut ledger = self.owner.lock();
        ledger.fixed -= self.fixed;
        ledger.staged += 1;
        self.fixed = 0;
        drop(ledger);
        StagedFileCheckpoint(self)
    }

    pub(super) fn clear(&mut self) {
        if self.fixed != 0 || self.rooted {
            let mut ledger = self.owner.lock();
            ledger.fixed -= self.fixed;
            ledger.roots -= u64::from(self.rooted);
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
    /// Replace the placeholder with the actual plan for one exclusive turn.
    /// Restore it on return, including on refusal or unwinding.
    pub fn replacing(&mut self) -> impl Drop + '_ {
        assert!(self.0.rooted, "a settled staged row cannot be reused");
        struct Restore<'a>(&'a PendingPayload);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                let mut ledger = self.0.lock();
                ledger.roots += 1;
                ledger.staged += 1;
            }
        }
        let mut ledger = self.0.owner.lock();
        ledger.roots -= 1;
        ledger.staged -= 1;
        Restore(&self.0.owner)
    }
}

impl Drop for StagedFileCheckpoint {
    fn drop(&mut self) {
        if self.0.rooted {
            self.0.owner.lock().staged -= 1;
        }
    }
}
