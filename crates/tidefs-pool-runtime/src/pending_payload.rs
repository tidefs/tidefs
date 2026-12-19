// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Unpublished dataset payload on one imported pool. These are transient debits,
//! not allocator receipts, memory limits or durable acknowledgements.
use super::{DatasetId, PoolRuntime, PoolRuntimeError, Result};
use std::sync::{Arc, Mutex};

// Keep each writer's private costs separate from the price of its next
// canonical root. A catalog edit changes every such publication at once.
#[derive(Debug)]
struct Ledger {
    fixed: u64,
    roots: u64,
    staged: u64,
    volumes: u64,
    root_price: u64,
}

impl Ledger {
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
        Self(Mutex::new(Ledger { fixed: 0, roots: 0, staged: 0, volumes: 0, root_price }))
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

    // Preview only growth. A shorter root cannot release capacity before
    // the barrier has selected it. A concurrent drop only reduces the bill.
    pub(super) fn growth(&self, price: u64) -> Option<u64> {
        let ledger = self.lock();
        ledger.roots.checked_mul(price.saturating_sub(ledger.root_price))
    }

    pub(super) fn select(&self, price: u64) -> Option<()> {
        let mut ledger = self.lock();
        ledger.fixed.checked_add(ledger.roots.checked_mul(price)?)?;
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
}
impl PayloadClaim {
    pub(super) fn new(owner: &Arc<PendingPayload>) -> Self {
        Self {
            owner: Arc::clone(owner),
            fixed: 0,
            rooted: false,
            volume: false,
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
        let held = self.reserved_bytes();
        let growth = next.saturating_sub(held);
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
        ledger.fixed = ledger.fixed - self.fixed + fixed;
        ledger.roots = roots;
        if self.volume {
            ledger.volumes = ledger.volumes - u64::from(self.rooted) + u64::from(rooted);
        }
        self.fixed = fixed;
        self.rooted = rooted;
        if std::env::var_os("TIDEFS_QA_SYNCFS_SPENDING").is_some() {
            eprintln!("SPEND-LEDGER {old} {next} {} {} {} {} {floor}", ledger.fixed,
                ledger.roots, ledger.root_price, ledger.staged);
        }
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
        ledger.fixed -= self.fixed;
        ledger.staged += 1;
        self.fixed = 0;
        if std::env::var_os("TIDEFS_QA_SYNCFS_SPENDING").is_some() {
            eprintln!("SPEND-STAGED {} {} {} {}", ledger.fixed, ledger.roots,
                ledger.root_price, ledger.staged);
        }
        drop(ledger);
        StagedFileCheckpoint(self)
    }

    pub(super) fn clear(&mut self) {
        if self.fixed != 0 || self.rooted {
            let mut ledger = self.owner.lock();
            ledger.fixed -= self.fixed;
            ledger.roots -= u64::from(self.rooted);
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
    /// Replace the placeholder with the actual plan for one exclusive turn.
    /// Restore it on return, including on refusal or unwinding.
    pub fn replacing(&mut self) -> impl Drop + '_ {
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
        self.0.owner.lock().staged -= 1;
    }
}
