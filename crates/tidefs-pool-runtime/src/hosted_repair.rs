// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Mounted repair has an existing durable generation and death row.
//! It is neither an ordinary new-object grant nor a retaining checkpoint.
use super::{PlacementReceipt, PoolRuntime, StoreError, publication::{Publisher, PhysicalOperation}};
use tidefs_local_object_store::{host_io::HostIo, pool::{
    RepairStep, ReplicatedRepairFailure, ReplicatedRepairReceiptPublicationState, ReplicatedRepairResult, ReservedRepair,
}};

#[must_use = "retain the import and old lifetime until repair rejoins"]
pub struct HostedRepair {
    work: ReservedRepair,
    generation: u64,
}

impl HostedRepair {
    pub fn run(&mut self) { self.work.run(); }
    pub fn abandon(self) -> ReplicatedRepairFailure { self.work.abandon() }
}

fn refused() -> ReplicatedRepairFailure {
    ReplicatedRepairFailure {
        error: StoreError::InvalidOptions { reason: "mounted repair requires the exclusive quiescent Pool publication turn" },
        writeback_started: false,
        replacement_generation: None,
        receipt_publication: ReplicatedRepairReceiptPublicationState::NotAttempted,
    }
}

impl PoolRuntime {
    fn quiescent_for_repair(&self) -> bool {
        self.may_drain_mounted_volume() && self.pending_payload.total() == 0
            && !self.hosted_volume_checkpoint_active()
    }

    pub fn reserve_mounted_repair(&mut self, host: &HostIo, previous: &PlacementReceipt, source: u32, target: u32)
        -> Result<RepairStep<HostedRepair>, ReplicatedRepairFailure>
    {
        if !self.quiescent_for_repair() || self.ensure_publishable().is_err() { return Err(refused()); }
        // A held file reservation must not pay for a detached repair. The
        // existing guarded repair owns the full call for this geometry.
        if self.root.file_reservations.total != 0 {
            self.pool.require_host(host).map_err(|error| ReplicatedRepairFailure { error, ..refused() })?;
            let _turn = host.transactions().try_maintenance().ok_or_else(refused)?;
            return self.pool.repair_current_replicated_target(super::DeviceIoClass::Data,
                previous.object_key, previous, source, target).map(RepairStep::Complete);
        }
        let turn = host.transactions().try_maintenance().ok_or_else(refused)?;
        match self.pool.reserve_mounted_repair(turn, previous, source, target)? {
            RepairStep::Complete(result) => Ok(RepairStep::Complete(result)),
            RepairStep::Pending(work) => {
                self.publisher = Publisher::Physical { host: host.clone(), operation: PhysicalOperation::Repair };
                Ok(RepairStep::Pending(HostedRepair { work, generation: self.generation() }))
            }
        }
    }

    pub fn join_mounted_repair(&mut self, reserved: HostedRepair)
        -> Result<ReplicatedRepairResult, ReplicatedRepairFailure>
    {
        let exact = self.publisher.physical(reserved.work.turn(), PhysicalOperation::Repair);
        if !exact || !self.quiescent_for_repair() || self.generation() != reserved.generation
            || self.root.file_reservations.total != 0
        {
            self.publication_requires_reopen = true;
            return Err(reserved.work.abandon());
        }
        let result = self.pool.join_mounted_repair(reserved.work);
        self.publisher = Publisher::Idle;
        if self.pool.mutation_requires_reopen() { self.publication_requires_reopen = true; }
        result
    }
}
