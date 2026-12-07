// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous file transport. Position ownership does not imply DMA ordering.
use crate::{Error, VerifyInput};

const DEPTH: usize = 64;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReceiptOffer {
    pub position: u64,
    pub record: [u8; 64],
}

impl ReceiptOffer {
    /// Overwrite only receipt-valid and the 512 record pins in the next reply.
    pub fn drive(&self, input: &mut VerifyInput) {
        input[151] = (input[151] & 15) | 16 | (self.record[0] << 5);
        for (byte, pair) in input[152..215].iter_mut().zip(self.record.windows(2)) {
            *byte = (pair[0] >> 3) | (pair[1] << 5);
        }
        input[215] = (input[215] & 0xe0) | (self.record[63] >> 3);
    }
    pub(super) fn sampled(&self, input: &VerifyInput) -> bool {
        input[151] & 16 != 0
            && self
                .record
                .iter()
                .enumerate()
                .all(|(i, &v)| v == (input[151 + i] >> 5) | (input[152 + i] << 3))
    }
}

#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
pub struct ReceiptPositions {
    pub producer: u64,
    pub consumer: u64,
    pub discarded: u64,
}

pub(super) struct ReceiptQueue {
    records: Box<[[u8; 64]; DEPTH]>,
    pub(super) positions: ReceiptPositions,
}
impl ReceiptQueue {
    pub(super) fn new() -> Self {
        Self {
            records: Box::new([[0; 64]; DEPTH]),
            positions: ReceiptPositions::default(),
        }
    }
    pub(super) fn publish(&mut self, record: [u8; 64]) -> Result<(), Error> {
        let p = self.positions.producer;
        if p - self.positions.consumer == DEPTH as u64 {
            return Err(Error::ReceiptQueueFull);
        }
        let next = p.checked_add(1).ok_or(Error::ReceiptIdExhausted)?;
        self.records[p as usize % DEPTH] = record;
        self.positions.producer = next;
        Ok(())
    }
    pub(super) fn head(&self) -> Option<ReceiptOffer> {
        let p = self.positions.consumer;
        (p < self.positions.producer).then(|| ReceiptOffer {
            position: p,
            record: self.records[p as usize % DEPTH],
        })
    }
    pub(super) fn advance(&mut self, stale: bool) {
        debug_assert!(self.positions.consumer < self.positions.producer);
        self.positions.consumer += 1;
        self.positions.discarded += u64::from(stale);
    }
}
