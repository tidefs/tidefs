// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous file transport only. These addresses are neither pointers nor DMA mappings.
use crate::WriteBinding;
use tidefs_canonical_frame::{Kind, FRAME_BYTES};

pub type JoinCommand = [u8; 128];
// A racing carry invalidates the low sample. Never return a guessed value
// or spin forever if the transport cannot supply a coherent observation.
pub(super) enum Position {
    Consumer,
    ReceiptConsumer,
    CompletionProducer,
    CompletionConsumer,
    Admission,
}
pub(super) fn read_position(
    position: Position,
    mut word: impl FnMut(u16) -> std::io::Result<u32>,
) -> std::io::Result<u64> {
    let (low, high) = include!("position_words.inc");
    let regressed = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "ring position high word regressed",
        )
    };
    let unstable = || std::io::Error::new(std::io::ErrorKind::WouldBlock, "unstable ring position");
    include!("position_sample.inc")
}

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

#[cfg(test)]
mod consumer_tests {
    use super::{read_position, Position};
    use std::io;

    #[test]
    fn retry_the_whole_consumer_sample_after_carry() {
        // Low is sampled before carry; a reader using only the final high
        // would jump almost a full low-word range ahead of the actual cursor.
        let mut words = [
            (0x5c, 0x7fff_ffff),
            (0x58, 0xffff_ffff),
            (0x5c, 0x8000_0000),
            (0x5c, 0x8000_0000),
            (0x58, 0),
            (0x5c, 0x8000_0000),
        ]
        .into_iter();
        let value = read_position(Position::Consumer, |address| {
            let (expected, word) = words.next().unwrap();
            assert_eq!(address, expected);
            Ok(word)
        })
        .unwrap();
        assert_eq!(value, 0x8000_0000_0000_0000);
        assert_eq!(words.next(), None);
    }

    #[test]
    fn a_retry_cannot_forget_the_high_word_that_caused_it() {
        let mut words = [(0xdc, 0), (0xd8, 41), (0xdc, 1), (0xdc, 0)].into_iter();
        let err = read_position(Position::CompletionConsumer, |addr| {
            let (expected, word) = words.next().expect("read after regression");
            assert_eq!(addr, expected);
            Ok(word)
        })
        .unwrap_err();
        assert_eq!(words.next(), None);
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn sample_max_value_and_propagate_lost_final_high() {
        let mut sample = [u32::MAX; 3].into_iter();
        assert_eq!(
            read_position(Position::Admission, |_| Ok(sample.next().unwrap())).unwrap(),
            u64::MAX
        );
        assert!(sample.next().is_none());
        let mut calls = 0;
        let err = read_position(Position::Admission, |_| {
            calls += 1;
            match calls {
                1 | 2 => Ok(u32::MAX),
                3 => Err(io::ErrorKind::TimedOut.into()),
                _ => panic!("retried lost read"),
            }
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn failed_consumer_reads_return_no_partial_cursor() {
        let mut calls = 0;
        let err = read_position(Position::Consumer, |_| {
            calls += 1;
            Ok(calls)
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(calls, 9);
        let err = read_position(Position::Consumer, |address| match address {
            0x5c => Ok(0),
            _ => Err(io::Error::from(io::ErrorKind::PermissionDenied)),
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }
}
