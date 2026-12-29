// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! All-new admission and root placement belong to a single Pool borrow.
//! A receipt refill, retirement or independent installation can use the
//! same calculation, but cannot take the placement across its own effects.
use super::*;

/// The argument is the space other writers must keep. Even at zero, a
/// combined checkpoint cannot draw on the singleton commit reserve.
#[derive(Clone, Copy)]
pub enum CheckpointBudget {
    Combined(u64),
    Guarded(u64),
}

#[derive(Clone, Copy)]
enum Purpose {
    Publish(CheckpointBudget),
    Refill(u64),
    Retirement { held: u64, bytes: u64 },
}

/// Only the prices of an issued singleton may enter the follower budget.
/// Neither is a reservation, receipt, frontier or permission to write.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CheckpointCharge {
    pub all_new: u64,
    pub next_root: u64,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Member {
    pub(super) root: u64,
    pub(super) framed: u64,
    pub(super) spent: u64,
}

impl Member {
    pub(super) fn fits_prefix(self, store: &LocalObjectStore, mirror: bool, protected: u64) -> bool {
        (!mirror && protected == 0) || store.can_share_raw_checkpoint_prefix(self.spent)
    }
}

pub(super) struct Plan {
    pub(super) roster: &'static [usize],
    pub(super) members: [Member; 3],
    pub(super) root: RootAppendPlan,
}

/// A read-only decision until consumed. Neither the predecessor nor the
/// candidates can change before the publisher takes this exact plan.
#[must_use]
pub struct FundedCheckpoint<'pool, 'data> {
    pub(super) pool: &'pool mut Pool,
    pub(super) entries: &'data [(ObjectKey, &'data [u8])],
    pub(super) budget: CheckpointBudget,
    pub(super) plan: Plan,
}

impl Pool {
    pub fn fund_checkpoint<'pool, 'data>(&'pool mut self, entries: &'data [(ObjectKey, &'data [u8])],
        len: usize, budget: CheckpointBudget,
    ) -> Result<Option<FundedCheckpoint<'pool, 'data>>> {
        let Some(plan) = self.plan_checkpoint(entries, len, Purpose::Publish(budget))? else { return Ok(None); };
        Ok(Some(FundedCheckpoint { pool: self, entries, budget, plan }))
    }

    pub(super) fn can_fund_refill(&self, entries: &[(ObjectKey, &[u8])], len: usize, protected: u64) -> Result<bool> {
        Ok(self.plan_checkpoint(entries, len, Purpose::Refill(protected))?.is_some())
    }

    pub(super) fn can_append_checkpoint_after_retirement(&self, entries: &[(ObjectKey, &[u8])],
        len: usize, held: u64, bytes: u64,
    ) -> Result<bool> {
        Ok(self.plan_checkpoint(entries, len, Purpose::Retirement { held, bytes })?.is_some())
    }

    fn plan_checkpoint(&self, entries: &[(ObjectKey, &[u8])], len: usize, purpose: Purpose) -> Result<Option<Plan>> {
        use Purpose::*;
        use CheckpointBudget::*;
        let key = Self::canonical_root_key();
        let held = match purpose {
            Publish(Combined(held) | Guarded(held)) | Refill(held) | Retirement { held, .. } => held,
        };
        let guarded = matches!(purpose, Publish(Guarded(_)));
        let retiring = matches!(purpose, Retirement { .. });
        let empty_retirement = retiring && entries.is_empty();
        let erasure = (empty_retirement || matches!(purpose, Publish(Combined(_))))
            && self.has_complete_raw_retirement_erasure();
        let roster: &'static [usize] = if erasure { &[0, 1, 2] }
            else if (!retiring || empty_retirement) && self.has_complete_raw_protection_mirror() { &[0, 1] }
            else if self.has_single_raw_checkpoint_inventory()
                && self.has_complete_raw_canonical_roster(IoClass::Data, key, &[0])
                && self.devices[0].status().state == DeviceState::Online { &[0] }
            else { return Ok(None); };
        let count = entries.len() + 1;
        if (!guarded && (count > 128 || !self.pending_deletions.is_empty()))
            || (guarded && entries.is_empty()) || self.persisted_label_epoch != Some(self.placement_epoch)
            || self.properties.low_watermark_bytes != 0 || self.next_placement_receipt_generation == 0
            || self.next_placement_receipt_generation.checked_add(entries.len() as u64).is_none_or(|last| {
                last == u64::MAX || (matches!(purpose, Publish(_)) && last > self.reserved_placement_receipt_generation_through)
            })
        { return Ok(None); }
        if matches!(purpose, Publish(_)) && entries.iter().any(|(dependency, _)| *dependency == key) {
            return Err(StoreError::InvalidOptions { reason: "invalid canonical root key in root append plan" });
        }
        self.ensure_writable("price raw checkpoint")?;
        let mut root = RootAppendPlan::new(len, Some(held), None);
        // A shared prefix is replayed with every body already withheld.
        // A coupled publication reserves its root first, then places leaves
        // from the residual balance. Preserve that order for replay, and
        // leave refill and retirement as pure forecasts of the latter.
        let prefix = !erasure && matches!(purpose, Publish(_));
        let mut members = [Member::default(); 3];
        let receipt = self.placement_receipt_record_bytes()?;
        // Price every input, including a duplicate or an exact retry. The
        // actual dependency batch still has to prove absence or exact reuse.
        let credit = (|| {
            let mut credit = self.credit_after_receipts(IoClass::Data, roster, count, true, erasure, receipt)?;
            if !prefix { self.reserve_root_append(&mut root, roster, &mut credit)?; }
            for &idx in roster {
                let device = &self.devices[idx];
                let cost = |n: usize| device.payload_append_cost(self.properties.redundancy_policy.target_payload_len(n as u64));
                let bodies = entries.iter().fold(0u64, |sum, (_, bytes)| sum.saturating_add(cost(bytes.len())));
                let charge = &mut members[idx];
                charge.root = cost(len).saturating_add(receipt);
                charge.framed = charge.root.saturating_add(bodies).saturating_add(receipt.saturating_mul(entries.len() as u64));
                if charge.framed > MAX_SHARED_PREPARE_BYTES { return Err(StoreError::NoSpace); }
                if prefix {
                    let left = credit.get_mut(&idx).ok_or(StoreError::NoSpace)?;
                    *left = left.checked_sub(bodies).ok_or(StoreError::NoSpace)?;
                } else {
                    charge.spent = bodies;
                }
            }
            if prefix { self.reserve_root_append(&mut root, roster, &mut credit)?; }
            Ok(credit)
        })();
        let credit = match credit {
            Ok(credit) => credit,
            Err(StoreError::NoSpace) => return Ok(None),
            Err(error) => return Err(error),
        };
        if root.predecessor.is_none() && !(guarded && roster == [0] && self.has_unselected_canonical_genesis(IoClass::Data, key, roster)) {
            return Ok(None);
        }
        for &idx in roster {
            let store = self.devices[idx].store();
            let Some((capacity, free)) = store.pool_member_append_capacity() else { return Ok(None); };
            let Some(mut spent) = credit.get(&idx).and_then(|left| free.checked_sub(*left))
                .and_then(|cost| cost.checked_add(members[idx].spent)) else { return Ok(None); };
            members[idx].spent = spent;
            if guarded && roster == [0] && held == 0 { continue; }
            if matches!(purpose, Refill(_)) && !store.can_share_raw_checkpoint_prefix(spent) {
                return Ok(None);
            }
            if let Retirement { bytes, .. } = purpose {
                let Some(total) = spent.checked_add(bytes) else { return Ok(None); };
                spent = total;
                // A seal uses bytes but no birth. An empty retirement can
                // cross a span only with room for all subsequent selectors.
                let births = spent / LocalObjectStore::checked_record_total_len_u64(0);
                if store.raw_member_next_record().and_then(|next| next.checked_add(births)).is_none_or(|end| end == u64::MAX) {
                    return Ok(None);
                }
                if !store.can_append_raw_deletion_prefix(spent) {
                    if erasure || !empty_retirement { return Ok(None); }
                    let phases = if roster.len() == 2 { 4 } else { 3 };
                    let Some(total) = store.serial_raw_deletion_seal_reserve(phases, 5).and_then(|reserve| spent.checked_add(reserve))
                        else { return Ok(None); };
                    spent = total;
                }
            }
            if spent.checked_add(self.protected_root_member_floor(held)).is_none_or(|total| total > data_append_credit(capacity, free)) {
                return Ok(None);
            }
        }
        if matches!(purpose, Refill(_)) && roster == [0, 1] {
            self.verify_mirror_checkpoint_predecessor(root.predecessor.as_ref().expect("funded refill"))?;
        }
        if erasure && matches!(purpose, Publish(_)) { root.leaf_credit = Some(credit); }
        Ok(Some(Plan { roster, members, root }))
    }
}

impl FundedCheckpoint<'_, '_> {
    /// A shared prepare needs one clean prefix, even when the guarded
    /// publisher can fall back to a serial, coupled append. No credit or
    /// frontier survives that decline. A failed transfer is never a decline.
    pub fn select_shared<Image: Into<CanonicalImage>>(self, inventory_owns_mirror_predecessor: bool,
        write_started: &mut bool, before_unscoped: &mut dyn FnMut(),
        mut encode: impl FnMut(BTreeMap<[u8; 16], u64>) -> Image,
    ) -> Result<bool> {
        let Self { pool, entries, plan, budget } = self;
        let Plan { roster: indices, root, members } = plan;
        let mirror = indices == [0, 1];
        if !mirror && indices != [0] || entries.is_empty() { return Ok(false); }
        let held = match budget { CheckpointBudget::Combined(held) | CheckpointBudget::Guarded(held) => held };
        for &idx in indices {
            let store = pool.devices[idx].store();
            if !store.can_share_raw_checkpoint_prefix(members[idx].framed)
                || !members[idx].fits_prefix(store, mirror, held)
            { return Ok(false); }
        }
        if mirror {
            let Some(predecessor) = root.predecessor.as_ref() else { return Ok(false); };
            pool.verify_mirror_checkpoint_predecessor(predecessor)?;
        }
        if !pool.checkpoint_targets(root.placement.as_ref().expect("funded checkpoint"), indices) {
            return Ok(false);
        }
        // The first publication after an administrative epoch change keeps
        // the general handoff. Until then the named inventory cannot prune.
        let inventory_owns_mirror_predecessor = mirror && inventory_owns_mirror_predecessor
            && root.predecessor.as_ref().is_some_and(|receipt| receipt.epoch == pool.placement_epoch);
        let mut seal = |frontiers| -> CanonicalImage { encode(frontiers).into() };
        let mut attempt = SharedCheckpoint {
            root, inventory_owns_mirror_predecessor,
            encode: &mut seal, write_started, before_unscoped,
        };
        let result = pool.put_prepublication_batch_and_dependent(
            IoClass::Data, entries, Some(BatchParent::SharedCheckpoint(&mut attempt)),
        );
        if result.is_err() && *write_started {
            for &idx in indices {
                pool.devices[idx].clear_prepublication_batch_readback();
            }
            pool.canonical_root_selection_uncertain = true;
            pool.raw_store_mutation_allowed.set_receipt_allowed(false);
        }
        result.map(|_| true)
    }

    /// The 2+1 layout seals absent shards before it publishes the root.
    /// Both phases spend the same complete-roster plan. The caller still
    /// owns the final Pool barrier unless the selector covered it.
    pub fn select_erasure<Image: Into<CanonicalImage>>(self, root_started: &mut bool,
        encode: impl FnOnce(BTreeMap<[u8; 16], u64>) -> Image,
    ) -> Result<bool> {
        let Self { pool, entries, plan, .. } = self;
        if plan.roster != [0, 1, 2] || plan.root.leaf_credit.is_none() {
            return Err(StoreError::InvalidOptions { reason: "coupled erasure checkpoint requires funded shards" });
        }
        let first = pool.put_canonical_root_after_dependencies(entries, plan.root,
            CanonicalWriteStart::RootAppend(root_started), None, false, encode)?;
        pool.canonical_root_barrier_complete(first)
    }
}
