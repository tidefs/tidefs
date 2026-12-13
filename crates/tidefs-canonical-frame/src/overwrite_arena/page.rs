// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Verify an allocation-arena page against an exact parent reference.

use super::{ArenaRef, ARENA_SLOTS};
use crate::{DatasetId, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES};

pub const SLOT_LIMIT: usize = 32;
const INTERNAL_BYTES: usize = 120;
const HEADER: usize = 64;
const PAYLOAD: usize = HEADER + SLOT_LIMIT * INTERNAL_BYTES;
const OPEN_END: u64 = 1;
const MAX_LEVEL: u16 = 3;

type Key = [u8; 32];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum Tree {
    LogicalGrain = 1,
    PhysicalGrain = 2,
    Retirement = 3,
    Inode = 4,
    Retained = 5,
}

impl Tree {
    pub const fn leaf_bytes(self) -> usize {
        match self {
            Self::LogicalGrain => 88,
            Self::PhysicalGrain => 48,
            Self::Retirement => 32,
            Self::Inode => 104,
            Self::Retained => 72,
        }
    }

    fn key_fields(self) -> usize {
        match self {
            Self::LogicalGrain => 3,
            Self::Retirement => 4,
            Self::PhysicalGrain | Self::Retained => 1,
            Self::Inode => 2,
        }
    }

    /// Leaves store little-endian fields. Fence keys put the same unsigned
    /// fields in big-endian order so byte comparison follows numeric order.
    fn leaf_key(self, row: &[u8]) -> Key {
        let mut key = [0; 32];
        for (src, dst) in row.chunks_exact(8).zip(key.chunks_exact_mut(8)).take(self.key_fields()) {
            dst.copy_from_slice(&u64::from_le_bytes(src.try_into().unwrap()).to_be_bytes());
        }
        key
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExpectedPage {
    pub reference: ArenaRef,
    pub dataset: DatasetId,
    pub tree: Tree,
    pub level: u16,
    pub lower: Key,
    pub upper: Option<Key>,
    pub is_root: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageError {
    Reference,
    Authentication(crate::FrameError),
    Header,
    SlotOrder,
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

impl ExpectedPage {
    fn frame_key(self) -> FrameKey {
        let mut id = *b"TIDE:ARENA:V1\0\0\0";
        id[15] = self.tree as u8;
        FrameKey {
            kind: Kind::Metadata,
            object: ObjectId(id),
            version: self.reference.epoch,
            ordinal: self.reference.slot,
            dataset: self.dataset,
        }
    }

    /// The caller obtains these bounds from a verified parent, never from
    /// this page. Returns only slots covered by the frame digest and fences.
    pub fn verify(self, frame: &[u8; FRAME_BYTES]) -> Result<VerifiedPage<'_>, PageError> {
        if self.reference.slot >= ARENA_SLOTS || self.reference.epoch == 0
            || self.reference.sequence == 0 || self.level > MAX_LEVEL
            || (self.tree == Tree::Retirement && self.level > 1)
            || self.upper.is_some_and(|upper| self.lower >= upper)
        {
            return Err(PageError::Reference);
        }
        let payload = crate::verify(&FrameRef {
            key: self.frame_key(), payload_len: PAYLOAD as u32, digest: self.reference.digest,
        }, frame).map_err(PageError::Authentication)?;
        let count = usize::from(u16_at(payload, 6));
        let flags = super::u64_at(payload, 16);
        let minimum = match (self.is_root, self.level) {
            (true, 0) => 0,
            (true, _) => 2,
            (false, _) => SLOT_LIMIT / 2,
        };
        if u16_at(payload, 0) != 1 || u16_at(payload, 2) != self.tree as u16
            || u16_at(payload, 4) != self.level || count < minimum || count > SLOT_LIMIT
            || super::u64_at(payload, 8) != self.reference.sequence
            || payload[24..56] != self.lower || payload[56..64] != [0; 8]
            || flags != if self.level != 0 && self.upper.is_none() { OPEN_END } else { 0 }
        {
            return Err(PageError::Header);
        }
        let width = if self.level == 0 { self.tree.leaf_bytes() } else { INTERNAL_BYTES };
        let end = HEADER + count * width;
        if payload[end..].iter().any(|&byte| byte != 0) {
            return Err(PageError::Header);
        }
        let slots = &payload[HEADER..end];
        if self.level == 0 {
            let mut last = None;
            for row in slots.chunks_exact(width) {
                let key = self.tree.leaf_key(row);
                if key < self.lower || self.upper.is_some_and(|high| key >= high)
                    || last.is_some_and(|last| key <= last)
                {
                    return Err(PageError::SlotOrder);
                }
                last = Some(key);
            }
        } else {
            let mut bound = Some(self.lower);
            for (i, row) in slots.chunks_exact(width).enumerate() {
                let child = decode_child(row, flags == OPEN_END && i + 1 == count);
                if bound != Some(child.lower) || child.upper.is_some_and(|high| child.lower >= high)
                    || child.reference.slot >= ARENA_SLOTS || child.reference.epoch == 0
                    || child.reference.sequence == 0 || child.reference == self.reference
                {
                    return Err(PageError::SlotOrder);
                }
                bound = child.upper;
            }
            if bound != self.upper {
                return Err(PageError::SlotOrder);
            }
        }
        Ok(VerifiedPage { expected: self, slots, width, open_end: flags == OPEN_END })
    }
}

#[derive(Clone, Copy)]
struct Child {
    lower: Key,
    upper: Option<Key>,
    reference: ArenaRef,
}

fn decode_child(row: &[u8], open_end: bool) -> Child {
    Child {
        lower: row[..32].try_into().unwrap(),
        upper: (!open_end).then(|| row[32..64].try_into().unwrap()),
        reference: ArenaRef {
            slot: super::u64_at(row, 64),
            epoch: super::u64_at(row, 72),
            sequence: super::u64_at(row, 80),
            digest: row[88..120].try_into().unwrap(),
        },
    }
}

pub struct VerifiedPage<'a> {
    expected: ExpectedPage,
    slots: &'a [u8],
    width: usize,
    open_end: bool,
}

impl<'a> VerifiedPage<'a> {
    pub fn leaves(&self) -> impl Iterator<Item = &'a [u8]> {
        self.slots.chunks_exact(self.width).filter(|_| self.expected.level == 0)
    }

    pub fn children(&self) -> impl Iterator<Item = ExpectedPage> + '_ {
        let slots = self.slots.chunks_exact(self.width);
        let count = slots.len();
        slots.enumerate().filter(|_| self.expected.level != 0).map(move |(i, row)| {
            let child = decode_child(row, self.open_end && i + 1 == count);
            ExpectedPage {
                reference: child.reference,
                dataset: self.expected.dataset,
                tree: self.expected.tree,
                level: self.expected.level - 1,
                lower: child.lower,
                upper: child.upper,
                is_root: false,
            }
        })
    }
}
