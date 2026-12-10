// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

//! A sparse leaf for the existing immutable volume radix map. Entries describe
//! non-overlapping ranges of logical blocks in one legacy allocation unit.
//! Each entry names a slice of a verified immutable object. There is no
//! fallback to another leaf generation and no carrier-specific recovery.

use super::{
    CHECKSUM_LEN, DEFAULT_VOLUME_BLOCK_SIZE, ImmutableObjectRef, ObjectKey, PoolRuntimeError,
    Result, VOLUME_CHUNK_SIZE, take_array, take_u16,
};

const MAGIC: &[u8; 8] = b"TFSVSP01";
const HEADER: usize = MAGIC.len() + 2;
const ENTRY: usize = 2 * 4 + 32 + 32;
pub(super) const BLOCK: usize = DEFAULT_VOLUME_BLOCK_SIZE as usize;
pub(super) const BLOCKS: u16 = (VOLUME_CHUNK_SIZE / BLOCK) as u16;
pub(super) const PAYLOAD_BLOCKS: usize = 64 * 1024 / BLOCK;

pub(super) fn payload_object_blocks(payloads: usize, limit: usize) -> impl Iterator<Item = usize> {
    std::iter::repeat_n(limit, payloads / limit)
        .chain(Some(payloads % limit).filter(|&blocks| blocks != 0))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Span {
    pub start: u16,
    pub count: u16,
    pub offset: u16,
    pub object_blocks: u16,
    pub reference: ImmutableObjectRef,
}

impl Span {
    #[cfg(test)]
    pub fn dense(reference: ImmutableObjectRef) -> Self {
        Self {
            start: 0,
            count: BLOCKS,
            offset: 0,
            object_blocks: BLOCKS,
            reference,
        }
    }

    pub fn end(self) -> u16 {
        self.start + self.count
    }

    pub fn slice(self, start: u16, end: u16) -> Self {
        debug_assert!(self.start <= start && start < end && end <= self.end());
        Self {
            start,
            count: end - start,
            offset: self.offset + (start - self.start),
            ..self
        }
    }

    fn valid(self, after: u16) -> bool {
        self.start >= after
            && self.count != 0
            && self.object_blocks <= BLOCKS
            && self
                .start
                .checked_add(self.count)
                .is_some_and(|end| end <= BLOCKS)
            && self
                .offset
                .checked_add(self.count)
                .is_some_and(|end| end <= self.object_blocks)
    }
}

/// A handle's pending mutations of one leaf. Read the base mapping once;
/// keep only changed blocks, and pack their nonzero data into bounded immutable
/// allocations at flush. Zero edits remain explicit until the root commits.
#[derive(Default)]
pub(super) struct DirtyLeaf {
    pub base: Vec<Span>,
    pub edits: std::collections::BTreeMap<u16, Option<Box<[u8]>>>,
}

impl DirtyLeaf {
    pub fn contains_base(&self, block: u16) -> bool {
        self.base
            .iter()
            .any(|span| span.start <= block && block < span.end())
    }

    pub fn append_bytes(
        edits: usize,
        payloads: usize,
        base: usize,
        limit: usize,
    ) -> impl Iterator<Item = u64> {
        // Each edit can split one predecessor span and insert one new run.
        let spans = (base + 2 * edits).min(usize::from(BLOCKS));
        payload_object_blocks(payloads, limit)
            .map(|blocks| (blocks * BLOCK) as u64)
            .chain((edits != 0 && spans != 0).then_some(encoded_len(spans as u64)))
    }
}

/// Start from an exact, ordered extent list and replace the entire interval.
/// `None` clears it. Retained pieces keep the same reference and physical
/// object offset; no payload has to be loaded to perform this edit.
pub(super) fn replace(entries: &mut Vec<Span>, start: u16, end: u16, replacement: Option<Span>) {
    debug_assert!(start < end && end <= BLOCKS);
    debug_assert!(replacement.is_none_or(|span| span.start == start && span.end() == end));
    let left = entries.partition_point(|entry| entry.end() <= start);
    let right = left + entries[left..].partition_point(|entry| entry.start < end);
    let before = entries
        .get(left)
        .copied()
        .filter(|entry| left < right && entry.start < start)
        .map(|entry| entry.slice(entry.start, start));
    let after = right
        .checked_sub(1)
        .and_then(|last| entries.get(last))
        .copied()
        .filter(|entry| left < right && entry.end() > end)
        .map(|entry| entry.slice(end, entry.end()));
    entries.splice(
        left..right,
        before.into_iter().chain(replacement).chain(after),
    );
}

pub(super) fn encoded_len(entries: u64) -> u64 {
    (HEADER + CHECKSUM_LEN) as u64 + ENTRY as u64 * entries
}

pub(super) fn encode(entries: &[Span]) -> Vec<u8> {
    debug_assert!(!entries.is_empty() && entries.len() <= usize::from(BLOCKS));
    let mut bytes = Vec::with_capacity(encoded_len(entries.len() as u64) as usize);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for &entry in entries {
        bytes.extend_from_slice(&entry.start.to_le_bytes());
        bytes.extend_from_slice(&entry.count.to_le_bytes());
        bytes.extend_from_slice(&entry.offset.to_le_bytes());
        bytes.extend_from_slice(&entry.object_blocks.to_le_bytes());
        bytes.extend_from_slice(entry.reference.object_key.as_bytes());
        bytes.extend_from_slice(&entry.reference.digest);
    }
    let digest = blake3::hash(&bytes);
    bytes.extend_from_slice(digest.as_bytes());
    bytes
}

pub(super) fn decode(bytes: &[u8]) -> Result<Vec<Span>> {
    decode_rows(bytes, Vec::with_capacity, Vec::push)
}

/// Keep only the span containing this block, but reject an invalid leaf
/// even if the invalid row follows the selected span.
pub(super) fn select(bytes: &[u8], block: u16) -> Result<Option<Span>> {
    decode_rows(bytes, |_| None, |selected, span| {
        if span.start <= block && block < span.end() {
            *selected = Some(span);
        }
    })
}

fn decode_rows<T>(
    bytes: &[u8],
    start: impl FnOnce(usize) -> T,
    mut add: impl FnMut(&mut T, Span),
) -> Result<T> {
    if bytes.len() < HEADER + CHECKSUM_LEN || &bytes[..MAGIC.len()] != MAGIC {
        return Err(PoolRuntimeError::InvalidVolume(
            "bad sparse volume leaf header",
        ));
    }
    let mut at = MAGIC.len();
    let count = take_u16(bytes, &mut at)?;
    if count == 0 || count > BLOCKS || bytes.len() as u64 != encoded_len(u64::from(count)) {
        return Err(PoolRuntimeError::InvalidVolume(
            "bad sparse volume leaf length",
        ));
    }
    let payload_len = bytes.len() - CHECKSUM_LEN;
    if blake3::hash(&bytes[..payload_len]).as_bytes() != &bytes[payload_len..] {
        return Err(PoolRuntimeError::InvalidVolume(
            "sparse volume leaf checksum mismatch",
        ));
    }
    let mut spans = start(usize::from(count));
    let mut after = 0;
    for _ in 0..count {
        let span = Span {
            start: take_u16(bytes, &mut at)?,
            count: take_u16(bytes, &mut at)?,
            offset: take_u16(bytes, &mut at)?,
            object_blocks: take_u16(bytes, &mut at)?,
            reference: ImmutableObjectRef {
                object_key: ObjectKey::from_bytes32(take_array(bytes, &mut at)?),
                digest: take_array(bytes, &mut at)?,
            },
        };
        if !span.valid(after) {
            return Err(PoolRuntimeError::InvalidVolume(
                "sparse volume leaf has an invalid span",
            ));
        }
        after = span.end();
        add(&mut spans, span);
    }
    Ok(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(name: u8) -> ImmutableObjectRef {
        ImmutableObjectRef {
            object_key: ObjectKey::from_bytes32([name; 32]),
            digest: [name; 32],
        }
    }

    #[test]
    fn replacement_and_discard_preserve_exact_slices() {
        let dense = Span::dense(reference(1));
        let replacement = Span {
            start: 7,
            count: 3,
            offset: 0,
            object_blocks: 3,
            reference: reference(2),
        };
        let mut spans = vec![dense];
        replace(&mut spans, 7, 10, Some(replacement));
        assert_eq!(
            spans,
            [dense.slice(0, 7), replacement, dense.slice(10, BLOCKS)]
        );
        replace(&mut spans, 8, 12, None);
        assert_eq!(
            spans,
            [
                dense.slice(0, 7),
                replacement.slice(7, 8),
                dense.slice(12, BLOCKS)
            ]
        );
        let bytes = encode(&spans);
        assert_eq!(decode(&bytes).unwrap(), spans);
        replace(&mut spans, 0, BLOCKS, None);
        assert!(spans.is_empty());
    }

    #[test]
    fn sparse_leaf_rejects_bad_order_overlap_and_object_bounds() {
        let dense = Span::dense(reference(1));
        let invalid = Span {
            count: 2,
            offset: BLOCKS - 1,
            ..dense
        };
        assert!(decode(&encode(&[invalid])).is_err());
        assert!(decode(&encode(&[dense.slice(7, 12), dense.slice(11, 14)])).is_err());
        assert!(decode(&encode(&[dense.slice(7, 12), dense.slice(4, 6)])).is_err());
        assert!(decode(&encode(&[Span { count: 0, ..dense }])).is_err());
        let mut bytes = encode(&[dense]);
        bytes[ENTRY] ^= 0x40;
        assert!(decode(&bytes).is_err());
    }

    #[test]
    fn sparse_point_checks_every_row_before_returning_hit_or_hole() {
        let rows: Vec<_> = (0..BLOCKS)
            .step_by(2)
            .map(|start| Span {
                start,
                count: 1,
                offset: start,
                object_blocks: BLOCKS,
                reference: reference(start as u8),
            })
            .collect();
        let bytes = encode(&rows);
        let decoded = decode(&bytes).unwrap();
        for block in 0..BLOCKS {
            let expected = decoded.iter().copied()
                .find(|span| span.start <= block && block < span.end());
            assert_eq!(select(&bytes, block).unwrap(), expected);
        }

        // Damage a late row both without and with a recomputed checksum.
        let mut damaged = bytes;
        damaged[HEADER + ENTRY * (rows.len() - 1)] ^= 1;
        let mut overlapping = rows;
        overlapping.last_mut().unwrap().start -= 2;
        for bytes in [&damaged, &encode(&overlapping)] {
            assert!(decode(bytes).is_err());
            assert!(select(bytes, 0).is_err());
            assert!(select(bytes, 1).is_err());
        }
    }
}
