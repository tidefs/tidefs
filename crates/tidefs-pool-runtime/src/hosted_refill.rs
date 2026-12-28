// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One maintenance turn for the physical inventory. It neither consumes a
//! file permit nor chooses a new filesystem or volume root. Keep the same
//! owner and import interlock as a selecting checkpoint, without its right
//! to accept a successor using the previous append geometry.
use super::{PoolRuntime, PoolRuntimeError, Result, StoreError, publication::{Publisher, PhysicalOperation}, RawRepack};
use tidefs_local_object_store::{pool::transactions::CheckpointTurn, pool::{HostBodyRefill, ObservedIdleRepack, ReservedIdleRepack}};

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
    pub fn prepare_hosted_refill<'t>(&mut self, turn: &'t CheckpointTurn) -> Result<Option<HostedRefill<'t>>> {
        self.ensure_publishable()?;
        if !self.may_drain_mounted_volume() || !turn.is_maintenance() { return Ok(None); }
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
        let credit = Publisher::Physical { host: host.clone(), operation: PhysicalOperation::Retain };
        self.publisher = credit;
        Ok(Some(HostedRefill { member, generation: self.generation(), paid }))
    }

    pub fn join_hosted_refill(&mut self, work: HostedRefill<'_>) -> Result<()> {
        let exact = self.publisher.physical(work.member.turn(), PhysicalOperation::Retain);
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
        self.publisher = Publisher::Idle;
        Ok(())
    }

    pub fn service_hosted_markers(&mut self, turn: &CheckpointTurn) -> Result<()> {
        self.ensure_publishable()?;
        if turn.publication_host().is_none() || !turn.is_maintenance() {
            return Err(self.fence_hosted_filesystem_checkpoint("lost maintenance marker ticket"));
        }
        if !self.host_body_refill_due() { return Ok(()); }
        let floor = self.held_reclaim_payload_bytes(self.root.file_reservations.total)?;
        match self.pool.warm_host_body_without_refill(floor, turn) {
            Ok(_) => Ok(()),
            Err(StoreError::NoSpace) if !self.pool.mutation_requires_reopen() => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

/// A caller can release its own lock. The selected generation and read
/// evidence follow the work; neither can be supplied again by a caller.
pub struct RepackSource {
    generation: u64,
    plan: tidefs_local_object_store::pool::PreparedIdleRepack,
}

pub struct RepackObservation {
    generation: u64,
    plan: ObservedIdleRepack,
}

impl RepackSource {
    pub fn read(self, host: &tidefs_local_object_store::host_io::HostIo) -> Result<Option<RepackObservation>> {
        let plan = self.plan.read(host);
        if host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        match plan {
            Ok(plan) => Ok(Some(RepackObservation { generation: self.generation, plan })),
            // No destination has been reserved. Only a source-port refusal
            // is neutral; frame and syscall failures keep their original result.
            Err(StoreError::Io { operation: "busy repack source" | "post repack source", source, .. })
                if source.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

/// Moving a live body is stronger than retaining it in place. The
/// existing idle-only rule requires zero competing grants or reservations.
#[must_use = "the Runtime must join the debit and the original physical reservation"]
pub struct HostedRepack {
    work: ReservedIdleRepack,
    root: [u8; 32],
    generation: u64,
    floor: u64,
}

impl HostedRepack {
    pub fn run(&mut self) { self.work.run(); }
}

impl PoolRuntime {
    pub fn prepare_standalone_raw_idle(&mut self, turn: &CheckpointTurn) -> Result<Option<RepackSource>> {
        if self.publication_requires_reopen() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        if !self.publisher.idle() || !turn.is_maintenance() || self.standalone_checkpoint_closed() { return Ok(None); }
        let host = turn.publication_host().ok_or(PoolRuntimeError::PublicationRequiresReopen)?;
        self.pool.require_host(host)?;
        if !self.advance_standalone_retirement()? { return Ok(None); }
        self.prepare_consolidate_raw_idle_window()
    }

    pub fn prepare_consolidate_raw_idle_window(&self) -> Result<Option<RepackSource>> {
        if self.standalone_checkpoint_closed() || !self.publisher.idle()
            || !self.has_raw_idle_consolidation_work(RawRepack::Idle) {
            return Ok(None);
        }
        self.ensure_publishable()?;
        let expected = self.selected_canonical_predecessor_digest()?;
        Ok(self.pool.prepare_hosted_idle_repack(expected)?
            .map(|plan| RepackSource { generation: self.generation(), plan }))
    }

    pub fn reserve_consolidate_raw_idle_window(&mut self, observed: RepackObservation, turn: CheckpointTurn)
        -> Result<Option<HostedRepack>>
    {
        if self.generation() != observed.generation || self.standalone_checkpoint_closed()
            || !self.publisher.idle() || !self.has_raw_idle_consolidation_work(RawRepack::Idle)
        { return Ok(None); }
        self.ensure_publishable()?;
        let Some(host) = turn.publication_host().filter(|_| turn.is_maintenance()) else { return Ok(None); };
        let credit = Publisher::Physical { host: host.clone(), operation: PhysicalOperation::Repack };
        let floor = self.held_reclaim_payload_bytes(self.root.file_reservations.total)?;
        if floor != 0 { return Ok(None); }
        let expected = self.selected_canonical_predecessor_digest()?;
        let Some(work) = self.pool.reserve_hosted_idle_repack(expected, observed.plan, turn)? else { return Ok(None); };
        self.publisher = credit;
        Ok(Some(HostedRepack { work, root: expected, generation: self.generation(), floor }))
    }

    pub fn finish_consolidate_raw_idle_window(&mut self, reserved: HostedRepack) -> Result<u64> {
        let exact = self.publisher.physical(reserved.work.turn(), PhysicalOperation::Repack);
        if !exact || !self.may_drain_mounted_volume() || self.generation() != reserved.generation
            || self.selected_canonical_digest != Some(reserved.root)
            || self.pending_payload.total() != 0 || self.root.file_reservations.total != 0
            || !self.held_reclaim_payload_bytes(self.root.file_reservations.total).is_ok_and(|held| held == reserved.floor)
        {
            // Drop physical custody before permitting another owner turn.
            // An unjoined reservation fences the raw gate on drop.
            drop(reserved);
            return Err(self.fence_hosted_filesystem_checkpoint("lost paid idle relocation"));
        }
        let result = self.pool.join_hosted_idle_repack(reserved.root, reserved.work);
        self.publisher = Publisher::Idle;
        if self.pool.mutation_requires_reopen() {
            self.publication_requires_reopen = true;
            return Err(PoolRuntimeError::PublicationOutcomeUncertain(result.err().unwrap_or(
                StoreError::InvalidOptions { reason: "idle relocation lost member custody" }
            )));
        }
        Ok(result?)
    }
}
