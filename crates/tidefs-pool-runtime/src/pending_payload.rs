// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Unpublished dataset payload on one imported pool. These are transient debits,
//! not allocator receipts, memory limits or durable acknowledgements.
use super::{DatasetId, PoolRuntime, PoolRuntimeError, Result};
use std::sync::{Arc, Mutex};

#[derive(Default, Debug)]
pub(super) struct PendingPayload(Mutex<u64>);
impl PendingPayload {
    pub(super) fn total(&self) -> u64 {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// One dataset writer's unpublished physical append cost, in Pool credit units.
/// Dropping the claim abandons its reservation, not any durable data.
#[derive(Debug)]
pub struct PayloadClaim {
    owner: Arc<PendingPayload>,
    bytes: u64,
}
impl PayloadClaim {
    pub(super) fn new(owner: &Arc<PendingPayload>) -> Self {
        Self {
            owner: Arc::clone(owner),
            bytes: 0,
        }
    }
    pub(super) fn check_owner(&self, runtime: &PoolRuntime, id: DatasetId) -> Result<()> {
        if Arc::ptr_eq(&self.owner, &runtime.pending_payload) {
            Ok(())
        } else {
            Err(PoolRuntimeError::StaleVolumeHandle(id))
        }
    }
    pub fn reserved_bytes(&self) -> u64 {
        self.bytes
    }

    /// Resize this writer's reservation without changing any sibling's share.
    /// A refusal leaves the original reservation in place.
    pub fn replace(&mut self, runtime: &PoolRuntime, next: u64, request: u64) -> Result<()> {
        self.replace_protecting(runtime, 0, next, request)
    }

    /// Protect the active filesystem's unconverted floor along with all peer grants.
    pub fn replace_filesystem(
        &mut self,
        runtime: &PoolRuntime,
        dataset: DatasetId,
        local_floor: u64,
        dirty_siblings: impl Iterator<Item = (DatasetId, u64)>,
        next: u64,
    ) -> Result<()> {
        let growth = next.saturating_sub(self.bytes);
        let protected = if growth == 0 {
            0
        } else {
            let logical = runtime.other_file_reservations(dataset, dirty_siblings)
                .and_then(|peers| peers.checked_add(local_floor))
                .ok_or(PoolRuntimeError::PhysicalNoSpace { requested_bytes: growth, available_bytes: 0 })?;
            runtime.file_append_floor(logical)?
        };
        self.replace_protecting(runtime, protected, next, growth)
    }

    pub(super) fn replace_protecting(
        &mut self,
        runtime: &PoolRuntime,
        floor: u64,
        next: u64,
        request: u64,
    ) -> Result<()> {
        if !Arc::ptr_eq(&self.owner, &runtime.pending_payload) {
            return Err(PoolRuntimeError::InvalidPayloadClaim);
        }
        if self.bytes == next {
            return Ok(());
        }
        let mut sum = self
            .owner
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let others = *sum - self.bytes;
        if next > self.bytes {
            let protected = others.checked_add(floor).ok_or(PoolRuntimeError::Bounds)?;
            runtime.check_payload_capacity(next, protected, request)?;
        }
        *sum = others.checked_add(next).ok_or(PoolRuntimeError::Bounds)?;
        self.bytes = next;
        Ok(())
    }
    pub(super) fn check_flush(&self, runtime: &PoolRuntime) -> Result<()> {
        runtime.check_payload_capacity(self.bytes, self.owner.total() - self.bytes, self.bytes)
    }
    /// Recheck a smaller publication bound without releasing the original claim.
    pub(super) fn check_planned_flush(&self, runtime: &PoolRuntime, planned: u64) -> Result<()> {
        if planned > self.bytes {
            return Err(PoolRuntimeError::PhysicalNoSpace {
                requested_bytes: planned,
                available_bytes: self.bytes,
            });
        }
        runtime.check_payload_capacity(planned, self.owner.total() - self.bytes, planned)
    }
    pub(super) fn clear(&mut self) {
        if self.bytes != 0 {
            *self
                .owner
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) -= self.bytes;
            self.bytes = 0;
        }
    }
}
impl Drop for PayloadClaim {
    fn drop(&mut self) {
        self.clear();
    }
}
