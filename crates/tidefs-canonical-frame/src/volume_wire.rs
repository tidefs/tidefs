// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Canonical sparse-volume geometry, logical keys and ordered range rows.
//! A decoded range is not authority: verify the entire parent frame and bind
//! the exact data frame to its ordinal and admitted capacity before returning bytes.
use super::wire::{DatasetId, FrameKey, Kind, ObjectId, MAX_PAYLOAD};
use core::num::NonZeroU64;

pub const CHUNK: u64 = MAX_PAYLOAD as u64;

pub fn key(id: DatasetId, kind: Kind, ordinal: u64, ver: NonZeroU64) -> FrameKey {
    let tag = match kind {
        Kind::Metadata => *b"TIDE:VOL:MAP:v1\0",
        Kind::Data => *b"TIDE:VOL:RAW:v1\0",
    };
    FrameKey {
        dataset: id,
        object: ObjectId(tag),
        kind,
        version: ver.get(),
        ordinal,
    }
}
/// The format stores full payload chunks except for the final logical chunk.
pub fn chunk_len(capacity: u64, ordinal: u64) -> Option<usize> {
    let start = ordinal.checked_mul(CHUNK).filter(|n| *n < capacity)?;
    Some((capacity - start).min(CHUNK) as usize)
}

const BITS: u32 = 5;
pub const MAX_LEVEL: u8 = 10;
const LEVEL_SHIFT: u32 = 56;
const BASE_MASK: u64 = (1 << LEVEL_SHIFT) - 1;
pub const RADIX: usize = 1 << BITS;
const _: () = assert!(u64::MAX / CHUNK < 1u64 << ((MAX_LEVEL as u32 + 1) * BITS));

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Node {
    pub level: u8,
    pub base: u64,
}
impl Node {
    pub fn containing(level: u8, ordinal: u64) -> Self {
        let mask = Self::span(level) - 1;
        Self {
            level,
            base: ordinal & !mask,
        }
    }
    fn span(level: u8) -> u64 {
        1 << ((u32::from(level) + 1) * BITS)
    }
    pub fn end(self) -> u64 {
        self.base + Self::span(self.level)
    }
    pub fn for_tip(max: u64) -> Self {
        let level = (1..=MAX_LEVEL)
            .find(|&level| max < Self::span(level))
            .expect("admitted ordinal");
        Self { level, base: 0 }
    }
    pub fn from_wire(raw: u64) -> Option<Self> {
        let level = (raw >> LEVEL_SHIFT) as u8;
        let base = raw & BASE_MASK;
        if level >= MAX_LEVEL || base >= Self::span(MAX_LEVEL) {
            return None;
        }
        let node = Self::containing(level, base);
        if node.base != base {
            return None;
        }
        Some(node)
    }
    pub fn contains(self, ordinal: u64) -> bool {
        (self.base..self.end()).contains(&ordinal)
    }

    /// Check that this encoded row is a direct child in canonical range order.
    pub fn child(self, raw: u64, previous_base: Option<u64>) -> Option<Self> {
        let node = Self::from_wire(raw)?;
        (node.level + 1 == self.level
            && node.base >= self.base
            && node.end() <= self.end()
            && previous_base.is_none_or(|p| p < node.base))
        .then_some(node)
    }

    pub fn wire(self) -> u64 {
        (u64::from(self.level) << LEVEL_SHIFT) | self.base
    }
    pub fn page_key(self, id: DatasetId, g: NonZeroU64) -> FrameKey {
        FrameKey {
            object: ObjectId(*b"TIDE:VOL:IDX:v1\0"),
            ..key(id, Kind::Metadata, self.wire(), g)
        }
    }
}

/// Frames in a shape-preserving overwrite: distinct changed data chunks,
/// distinct paths below the manifest, then the manifest, catalog and allocator.
/// The caller supplies sorted, unique logical ordinals already verified to be
/// present. This does not plan promotions, relocations or allocation reuse.
pub(crate) fn overwrite_frames(top: Node, chunks: &[u64]) -> Option<u64> {
    if !(1..=MAX_LEVEL).contains(&top.level)
        || top.base != 0
        || chunks.is_empty()
        || chunks.windows(2).any(|p| p[0] >= p[1])
        || !top.contains(*chunks.last()?)
    {
        return None;
    }
    let mut frames = u64::try_from(chunks.len()).ok()?.checked_add(3)?;
    for level in 0..top.level {
        let mut last = None;
        for &q in chunks {
            let page = Some(Node::containing(level, q));
            if page != last {
                frames = frames.checked_add(1)?;
                last = page;
            }
        }
    }
    Some(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_checkpoint_frame_count_charges_shared_pages_once() {
        let top = Node::for_tip(2048);
        assert_eq!(overwrite_frames(top, &[3]), Some(6));
        assert_eq!(overwrite_frames(top, &[3, 4]), Some(7));
        assert_eq!(overwrite_frames(top, &[31, 32]), Some(8));
        assert_eq!(overwrite_frames(top, &[1023, 1024]), Some(9));
        assert_eq!(overwrite_frames(top, &[4, 3]), None);
        assert_eq!(overwrite_frames(top, &[4, 4]), None);
        assert_eq!(overwrite_frames(top, &[top.end()]), None);
    }

    #[test]
    fn final_partial_chunk_and_overflow_have_distinct_boundaries() {
        assert_eq!(chunk_len(4096, 0), Some(4032));
        assert_eq!(chunk_len(4096, 1), Some(64));
        assert_eq!(chunk_len(4096, 2), None);
        assert_eq!(chunk_len(4096, u64::MAX), None);
    }

    #[test]
    fn ordered_children_cannot_alias_or_cross_parent_ranges() {
        let parent = Node::containing(1, 1200);
        let first = Node::containing(0, 1024);
        let second = Node::containing(0, 1070);
        assert!(parent.child(first.wire(), None) == Some(first));
        assert!(parent.child(second.wire(), Some(first.base)) == Some(second));
        assert!(parent.child(first.wire(), Some(second.base)).is_none());
        assert!(parent.child(first.wire(), Some(first.base)).is_none());
        assert!(parent.child(first.wire() + 1, None).is_none());
        assert!(parent
            .child(Node::containing(0, 2048).wire(), None)
            .is_none());
        assert!(parent.child(parent.wire(), None).is_none());
    }
}
