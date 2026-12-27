// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One maintenance turn for the physical inventory. It neither consumes a
//! file permit nor chooses a new filesystem or volume root. Keep the same
//! owner and import interlock as a selecting checkpoint, without its right
//! to accept a successor using the previous append geometry.
use super::{PoolRuntime, PoolRuntimeError, Result, StoreError, pending_payload::{CheckpointCredit, PhysicalOperation}, encode_pool_root, RawRepack};
use tidefs_local_object_store::{host_io::CheckpointTurn, pool::{HostBodyRefill, ObservedIdleRepack, ReservedIdleRepack}};

#[must_use = "a selected inventory must be joined to the original owner"]
pub struct HostedRefill<'t> {
    member: HostBodyRefill<'t>,
    generation: u64,
    paid: u64,
}

impl HostedRefill<'_> {
    /// No mutable Pool handle, new executor or queue on this side.
    pub fn run(&mut self) -> Result<()> { Ok(self.member.run()?) }
}

impl PoolRuntime {
    pub fn hosted_exclusive_writer(&self) -> bool {
        self.hosted_volume_checkpoint_active()
            || self.checkpoint_credit.as_ref().is_some_and(CheckpointCredit::is_maintenance)
    }

    pub fn prepare_hosted_refill<'t>(&mut self, turn: &'t CheckpointTurn) -> Result<Option<HostedRefill<'t>>> {
        self.ensure_publishable()?;
        if !self.may_drain_mounted_volume() || !turn.permits_follower() { return Ok(None); }
        let host = turn.publication_host().ok_or(PoolRuntimeError::PublicationRequiresReopen)?;
        let paid = self.held_reclaim_payload_bytes(self.root.file_reservations.total)?;
        let share_append = self.can_protect_ordinary_root() && self.pending_metadata.is_none()
            && self.root.catalog.len() == 1 && self.root.dataset_roots.len() == 1
            && self.root.dataset_roots.contains_key(&super::ROOT_DATASET_ID)
            && self.root.file_reservations.total == 0;
        let mut member = match self.pool.prepare_host_body_refill(paid, turn) {
            Ok(Some(member)) => member,
            Ok(None) => return Ok(None),
            Err(StoreError::NoSpace) if !self.pool.mutation_requires_reopen() => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if share_append { member.share_root_append(); }
        let credit = CheckpointCredit::maintenance(host, PhysicalOperation::Retain);
        self.checkpoint_credit = Some(credit);
        Ok(Some(HostedRefill { member, generation: self.generation(), paid }))
    }

    pub fn join_hosted_refill(&mut self, work: HostedRefill<'_>) -> Result<()> {
        let exact = self.checkpoint_credit.as_ref().is_some_and(|credit| credit.held_for(work.member.turn(), PhysicalOperation::Retain));
        if !exact || !self.may_drain_mounted_volume() || self.generation() != work.generation
            || !self.held_reclaim_payload_bytes(self.root.file_reservations.total)
                .is_ok_and(|held| held <= work.paid)
        {
            return Err(self.fence_hosted_filesystem_checkpoint("lost retaining inventory cut"));
        }
        if let Err(error) = self.pool.join_host_body_refill(work.member) {
            self.publication_requires_reopen = true;
            return Err(PoolRuntimeError::PublicationOutcomeUncertain(error));
        }
        self.checkpoint_credit = None;
        Ok(())
    }

    pub fn service_hosted_markers(&mut self, turn: &CheckpointTurn) -> Result<()> {
        self.ensure_publishable()?;
        if turn.publication_host().is_none() || !turn.permits_follower() {
            return Err(self.fence_hosted_filesystem_checkpoint("lost maintenance marker ticket"));
        }
        if !self.host_body_refill_due() { return Ok(()); }
        let floor = self.held_reclaim_payload_bytes(self.root.file_reservations.total)?;
        match self.pool.warm_host_body_without_refill(floor) {
            Ok(_) => Ok(()),
            Err(StoreError::NoSpace) if !self.pool.mutation_requires_reopen() => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

/// Moving a live body is stronger than retaining it in place. The
/// existing idle-only rule requires zero competing grants or reservations.
#[must_use = "the Runtime must join the debit and the original physical reservation"]
pub struct HostedRepack {
    work: ReservedIdleRepack,
    generation: u64,
    floor: u64,
}

impl HostedRepack {
    pub fn run(&mut self) { self.work.run(); }
}

impl PoolRuntime {
    pub fn reserve_consolidate_raw_idle_window(&mut self, observed: ObservedIdleRepack, turn: CheckpointTurn)
        -> Result<Option<HostedRepack>>
    {
        if !self.has_raw_idle_consolidation_work(RawRepack::Idle) { return Ok(None); }
        self.ensure_publishable()?;
        let Some(host) = turn.publication_host() else { return Ok(None); };
        let credit = CheckpointCredit::maintenance(host, PhysicalOperation::Repack);
        let floor = self.held_reclaim_payload_bytes(self.root.file_reservations.total)?;
        if floor != 0 { return Ok(None); }
        let expected = *blake3::hash(&encode_pool_root(&self.root)).as_bytes();
        let Some(work) = self.pool.reserve_hosted_idle_repack(expected, observed, turn)? else { return Ok(None); };
        self.checkpoint_credit = Some(credit);
        Ok(Some(HostedRepack { work, generation: self.generation(), floor }))
    }

    pub fn finish_consolidate_raw_idle_window(&mut self, reserved: HostedRepack) -> Result<u64> {
        let exact = self.checkpoint_credit.as_ref().is_some_and(|credit| credit.held_for(reserved.work.turn(), PhysicalOperation::Repack));
        if !exact || !self.may_drain_mounted_volume() || self.generation() != reserved.generation
            || self.pending_payload.total() != 0 || self.root.file_reservations.total != 0
            || !self.held_reclaim_payload_bytes(self.root.file_reservations.total).is_ok_and(|held| held == reserved.floor)
        {
            return Err(self.fence_hosted_filesystem_checkpoint("lost paid idle relocation"));
        }
        let expected = *blake3::hash(&encode_pool_root(&self.root)).as_bytes();
        let result = self.pool.join_hosted_idle_repack(expected, reserved.work);
        self.checkpoint_credit = None;
        if self.pool.mutation_requires_reopen() {
            self.publication_requires_reopen = true;
            return Err(PoolRuntimeError::PublicationOutcomeUncertain(result.err().unwrap_or(
                StoreError::InvalidOptions { reason: "idle relocation lost member custody" }
            )));
        }
        Ok(result?)
    }
}
