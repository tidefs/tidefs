// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous file transport only. These addresses are neither pointers nor DMA mappings.
use crate::WriteBinding;
use tidefs_canonical_frame::{Kind, FRAME_BYTES};

pub type JoinCommand = [u8; 128];
// A private, 4 KiB aligned address window per simulated transport session.
const STAGING_BASE: u64 = 0x100_0000_0000;

pub(super) fn page_address(page: usize) -> u64 {
    STAGING_BASE + page as u64 * FRAME_BYTES as u64
}

pub(super) fn page(command: &JoinCommand, pages: usize) -> Option<usize> {
    let address = u64::from_le_bytes(command[24..32].try_into().unwrap());
    let offset = address.checked_sub(STAGING_BASE)?;
    if offset % FRAME_BYTES as u64 != 0 {
        return None;
    }
    let page = usize::try_from(offset / FRAME_BYTES as u64).ok()?;
    (page < pages).then_some(page)
}

pub(super) fn encode(binding: &WriteBinding, page: usize) -> JoinCommand {
    let mut out = [0; 128];
    let frame = &binding.placement.frame;
    let key = &frame.key;
    // page is allocated exclusively from the bounded file transport window.
    let address = page_address(page);
    out[..2].copy_from_slice(&1u16.to_le_bytes());
    out[2] = 2; // Join; flags and reserved bytes stay zero
    out[8..16].copy_from_slice(&binding.session.get().to_le_bytes());
    out[16..24].copy_from_slice(&binding.operation.get().to_le_bytes());
    out[24..32].copy_from_slice(&address.to_le_bytes());
    out[32..36].copy_from_slice(&(FRAME_BYTES as u32).to_le_bytes());
    let kind: u16 = match key.kind {
        Kind::Data => 1,
        Kind::Metadata => 2,
    };
    out[36..38].copy_from_slice(&kind.to_le_bytes());
    out[38..40].copy_from_slice(&1u16.to_le_bytes());
    out[40..56].copy_from_slice(&key.object.0);
    out[56..64].copy_from_slice(&key.version.to_le_bytes());
    out[64..72].copy_from_slice(&key.ordinal.to_le_bytes());
    out[72..104].copy_from_slice(&frame.digest);
    out[104..112].copy_from_slice(&binding.ticket.get().to_le_bytes());
    out[112..120].copy_from_slice(&binding.handle.get().to_le_bytes());
    out
}

// Single producer and single consumer under exclusive Rust access. The sidecar
// operation comes from submit, never from bytes fetched from a queue entry.
const COMMAND_DEPTH: usize = 64;
pub(super) struct CommandQueue {
    records: Box<[Option<(std::num::NonZeroU64, JoinCommand)>; COMMAND_DEPTH]>,
    producer: u64,
    consumer: u64,
}
impl CommandQueue {
    pub(super) fn new() -> Self {
        Self {
            records: Box::new([None; COMMAND_DEPTH]),
            producer: 0,
            consumer: 0,
        }
    }
    pub(super) fn positions(&self) -> (u64, u64) {
        (self.producer, self.consumer)
    }
    pub(super) fn publish(&mut self, op: std::num::NonZeroU64, record: JoinCommand) {
        // Every submitted operation consumed a fresh nonwrapping preparation
        // number. At most 16 operations can be waiting in this 64-entry ring.
        debug_assert!(
            self.producer < op.get() && self.producer - self.consumer < COMMAND_DEPTH as u64
        );
        self.records[self.producer as usize % COMMAND_DEPTH] = Some((op, record));
        self.producer += 1;
    }
    pub(super) fn head(&self) -> Option<&(std::num::NonZeroU64, JoinCommand)> {
        self.at(self.consumer)
    }
    pub(super) fn at(&self, position: u64) -> Option<&(std::num::NonZeroU64, JoinCommand)> {
        if position < self.consumer || position >= self.producer {
            return None;
        }
        self.records[position as usize % COMMAND_DEPTH].as_ref()
    }
    pub(super) fn advance(&mut self) {
        debug_assert!(self.consumer < self.producer);
        self.records[self.consumer as usize % COMMAND_DEPTH] = None;
        self.consumer += 1;
    }
}
