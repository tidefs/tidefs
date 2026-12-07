// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous v1 Join completion queue. There is no shared memory or DMA here.
use crate::{Error, WriteBinding};

const DEPTH: usize = 64;
pub type CompletionRecord = [u8; 64];

/// Private host/card ABI v1. Code 1 is Verify-only; zero is never success.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum JoinStatus {
    StableLocal = 2,
    Invalid = 3,
    IntegrityMismatch = 4,
    Aborted = 5,
}

/// Polled only after checking the wire record against the retained host binding.
pub struct JoinCompletion {
    pub binding: WriteBinding,
    pub status: JoinStatus,
    record: CompletionRecord,
}
impl JoinCompletion {
    pub fn record(&self) -> &CompletionRecord {
        &self.record
    }
    pub fn digest(&self) -> &[u8; 32] {
        self.record[32..].try_into().unwrap()
    }
}

pub(super) fn encode(b: WriteBinding, status: JoinStatus, digest: [u8; 32]) -> CompletionRecord {
    let mut record = [0; 64];
    record[..8].copy_from_slice(&b.session.get().to_le_bytes());
    record[8..16].copy_from_slice(&b.operation.get().to_le_bytes());
    record[16..24].copy_from_slice(&b.ticket.get().to_le_bytes());
    record[24..28].copy_from_slice(&(status as u32).to_le_bytes());
    record[32..].copy_from_slice(&digest);
    record
}

struct Entry {
    binding: WriteBinding,
    record: CompletionRecord,
}

pub(super) struct CompletionQueue {
    entries: Box<[Option<Entry>; DEPTH]>,
    producer: u64,
    consumer: u64,
}

impl CompletionQueue {
    pub(super) fn new() -> Self {
        Self {
            entries: Box::new(std::array::from_fn(|_| None)),
            producer: 0,
            consumer: 0,
        }
    }

    pub(super) fn bindings(&self) -> impl Iterator<Item = &WriteBinding> {
        self.entries.iter().flatten().map(|e| &e.binding)
    }
    pub(super) fn positions(&self) -> (u64, u64) {
        (self.producer, self.consumer)
    }
    pub(super) fn is_empty(&self) -> bool {
        self.producer == self.consumer
    }

    /// Each live slot owns one future publication. Preparation borrows the
    /// session exclusively until submit or drop, so this check cannot race.
    pub(super) fn reserve(&self, live: usize) -> Result<(), Error> {
        if self.producer - self.consumer + live as u64 >= DEPTH as u64 {
            return Err(Error::CompletionQueueFull);
        }
        self.producer
            .checked_add(live as u64 + 1)
            .ok_or(Error::CompletionPositionExhausted)?;
        Ok(())
    }

    pub(super) fn publish(&mut self, b: WriteBinding, status: JoinStatus, digest: [u8; 32]) {
        self.publish_record(b, encode(b, status, digest));
    }

    pub(super) fn publish_record(&mut self, b: WriteBinding, record: CompletionRecord) {
        let slot = &mut self.entries[self.producer as usize % DEPTH];
        debug_assert!(slot.is_none());
        *slot = Some(Entry { binding: b, record });
        // Exclusive Rust access, NOT a DMA publication barrier. reserve()
        // also reserved this increment; positions never wrap in a session.
        self.producer += 1;
    }

    pub(super) fn poll(&mut self) -> Result<Option<JoinCompletion>, Error> {
        if self.is_empty() {
            return Ok(None);
        }
        let slot = &mut self.entries[self.consumer as usize % DEPTH];
        let e = slot.as_ref().expect("published completion");
        let b = e.binding;
        let r = &e.record;
        if r[..8] != b.session.get().to_le_bytes()
            || r[8..16] != b.operation.get().to_le_bytes()
            || r[16..24] != b.ticket.get().to_le_bytes()
            || r[28..32] != [0; 4]
        {
            return Err(Error::InvalidJoinCompletion);
        }
        let status = match u32::from_le_bytes(r[24..28].try_into().unwrap()) {
            2 if r[32..] == b.placement.frame.digest => JoinStatus::StableLocal,
            3 => JoinStatus::Invalid,
            4 => JoinStatus::IntegrityMismatch,
            5 => JoinStatus::Aborted,
            _ => return Err(Error::InvalidJoinCompletion),
        };
        let result = JoinCompletion {
            binding: b,
            status,
            record: *r,
        };
        *slot = None;
        self.consumer += 1;
        Ok(Some(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outstanding_reservations_cannot_cross_the_last_producer_position() {
        let mut q = CompletionQueue::new();
        q.consumer = u64::MAX - 2;
        q.producer = q.consumer;
        assert!(q.reserve(1).is_ok());
        assert!(matches!(
            q.reserve(2),
            Err(Error::CompletionPositionExhausted)
        ));
        q.producer = u64::MAX;
        assert!(matches!(
            q.reserve(0),
            Err(Error::CompletionPositionExhausted)
        ));
    }
}
