// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

//! A sparse leaf for the existing immutable volume radix map. Entries describe
//! non-overlapping ranges of logical blocks in one legacy allocation unit.
//! Each entry names a slice of a verified immutable object. There is no
//! fallback to another leaf generation and no carrier-specific recovery.

use super::{
    volume_map_wire::{self, Leaf},
    ImmutableObjectRef, PoolRuntimeError, Result, DEFAULT_VOLUME_BLOCK_SIZE,
};

pub(super) const BLOCK: usize = DEFAULT_VOLUME_BLOCK_SIZE as usize;
pub(super) const BLOCKS: u16 = super::volume_root_wire::LEAF_BLOCKS;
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
    pub pack_page: Option<u16>,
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
            pack_page: None,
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
            offset: volume_map_wire::Span::slice_offset(self.offset, self.start, start),
            ..self
        }
    }
}

/// Visit the retained slices of the authenticated base spans. The hole
/// indices are increasing. Never merge across an immutable span boundary.
pub(super) fn visit_hole_slices(
    base: &[Span], holes: impl Iterator<Item = u16>, mut visit: impl FnMut(Span),
) {
    let mut holes = holes.peekable();
    for &span in base {
        let mut start = span.start;
        let stop = span.end();
        while let Some(hole) = holes.next_if(|&hole| hole < stop) {
            if start < hole {
                visit(span.slice(start, hole));
            }
            start = start.max(hole + 1);
        }
        if start < stop {
            visit(span.slice(start, stop));
        }
    }
}

pub(super) fn surviving_slices(base: &[Span], holes: impl Iterator<Item = u16>) -> usize {
    let mut spans = 0;
    visit_hole_slices(base, holes, |_| spans += 1);
    spans
}

/// A handle's pending mutations of one leaf. Read the base mapping once;
/// keep only changed blocks, and pack mapped data into bounded immutable
/// allocations at flush. `None` removes a mapping; zero bytes may also stay mapped.
#[derive(Default)]
pub(super) struct DirtyLeaf {
    pub base: Vec<Span>,
    pub edits: std::collections::BTreeMap<u16, Option<Box<[u8]>>>,
}

/// Requested edits only; reads wholly outside a dirty interval stay clean.
pub(super) fn read_edits(dirty: Option<&DirtyLeaf>, within: usize, len: usize)
    -> impl Iterator<Item = u16> + '_
{
    let blocks = (within / BLOCK) as u16..((within + len) / BLOCK) as u16;
    dirty.into_iter().flat_map(move |leaf| leaf.edits.range(blocks.clone()).map(|(&block, _)| block))
}

/// A leaf's admitted base, if present, outranks a newly resolved mapping.
/// The same borrowed edit set masks ordinary and detached payload reads.
#[derive(Clone, Copy)]
pub(super) struct LeafView<'a> {
    base: &'a [Span],
    dirty: Option<&'a DirtyLeaf>,
}

impl<'a> LeafView<'a> {
    pub fn new(base: &'a [Span], dirty: Option<&'a DirtyLeaf>) -> Self {
        Self { base: dirty.map_or(base, |leaf| leaf.base.as_slice()), dirty }
    }

    pub fn clean(self, within: usize, len: usize) -> impl Iterator<Item = Span> + Clone + 'a {
        let end = within + len;
        let lo = within / BLOCK;
        let hi = end / BLOCK;
        super::overlapping_volume_spans(self.base, within, end).iter().flat_map(move |&span| {
            let left = lo.max(usize::from(span.start));
            let right = hi.min(usize::from(span.end()));
            let edits = self.dirty.into_iter().flat_map(move |leaf| {
                leaf.edits.range(left as u16..right as u16).map(|(&block, _)| {
                    let block = usize::from(block);
                    block..block + 1
                })
            });
            super::read_view::uncovered(left..right, edits)
                .map(move |gap| span.slice(gap.start as u16, gap.end as u16))
        })
    }

    /// Ordered intervals in the requested slice. Discards need no copy:
    /// the complement of edits and verified spans is zero by construction.
    fn pieces(self, within: usize, len: usize) -> impl Iterator<Item = (usize, &'a [u8])> + Clone + 'a {
        let start = (within / BLOCK) as u16;
        let end = start + (len / BLOCK) as u16;
        self.dirty.into_iter().flat_map(move |leaf| {
            leaf.edits.range(start..end).filter_map(move |(&block, edit)| {
                edit.as_deref().map(|bytes| (usize::from(block - start) * BLOCK, bytes))
            })
        })
    }

    pub fn supply(self, within: usize, output: &mut [u8]) {
        for (at, bytes) in self.pieces(within, output.len()) {
            output[at..at + BLOCK].copy_from_slice(bytes);
        }
    }
}

/// The exclusive export borrow fixes both dirty sets and their admitted
/// bases. A private result needs neither a fresh map nor a Pool owner turn.
#[derive(Clone, Copy)]
pub(super) struct ExportEdits<'a> {
    pub leaves: [LeafView<'a>; 2],
    pub within: usize,
    pub len: usize,
}

impl<'a> ExportEdits<'a> {
    pub fn pieces(self) -> impl Iterator<Item = (usize, &'a [u8])> + Clone + 'a {
        let first = self.len.min(super::VOLUME_CHUNK_SIZE - self.within);
        let [left, right] = self.leaves;
        left.pieces(self.within, first).chain(right.pieces(0, self.len - first)
            .map(move |(at, bytes)| (first + at, bytes)))
    }

    pub fn supply(self, output: &mut [u8]) {
        for (at, bytes) in self.pieces() { output[at..at + BLOCK].copy_from_slice(bytes); }
    }

    pub fn assemble(self) -> Vec<u8> {
        let mut bytes = vec![0; self.len];
        self.supply(&mut bytes);
        bytes
    }
}

/// Both hosted and immutable reads select the same requested, uncovered
/// pieces. The caller owns its envelope and any format-specific admission.
pub(super) fn clean_read_spans<'a>([left, right]: [LeafView<'a>; 2], within: usize, len: usize)
    -> impl Iterator<Item = (Span, usize)> + 'a
{
    let first = len.min(super::VOLUME_CHUNK_SIZE - within);
    left.clean(within, first).map(|span| (span, 0))
        .chain(right.clean(0, len - first).map(|span| (span, super::VOLUME_CHUNK_SIZE)))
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
        hole_spans: Option<usize>,
    ) -> impl Iterator<Item = u64> {
        // A data edit can split one predecessor span and insert one new run.
        let spans = hole_spans.unwrap_or_else(|| (base + 2 * edits).min(usize::from(BLOCKS)));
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
    volume_map_wire::leaf_len(entries)
}

pub(super) fn encode(entries: &[Span]) -> Vec<u8> {
    let mut bytes = vec![0; encoded_len(entries.len() as u64) as usize];
    let spans = entries.iter().map(|entry| volume_map_wire::Span {
        start: entry.start,
        count: entry.count,
        offset: entry.offset,
        object_blocks: entry.object_blocks,
        pack_page: entry.pack_page,
        reference: volume_map_wire::Reference {
            key: *entry.reference.object_key.as_bytes(),
            digest: entry.reference.digest,
        },
    });
    volume_map_wire::encode_leaf(&mut bytes, spans).expect("valid sparse volume leaf");
    bytes
}

pub(super) fn decode(bytes: &[u8]) -> Result<Vec<Span>> {
    let leaf = Leaf::decode_layout(bytes, true).map_err(PoolRuntimeError::InvalidVolume)?;
    Ok(leaf.spans().map(span_from_wire).collect())
}

/// Keep only the span containing this block, but reject an invalid leaf
/// even if the invalid row follows the selected span.
pub(super) fn select(bytes: &[u8], block: u16) -> Result<Option<Span>> {
    let leaf = Leaf::decode_layout(bytes, true).map_err(PoolRuntimeError::InvalidVolume)?;
    let selected = leaf
        .spans()
        .map(span_from_wire)
        .find(|span| span.start <= block && block < span.end());
    Ok(selected)
}

fn span_from_wire(span: volume_map_wire::Span) -> Span {
    Span {
        start: span.start,
        count: span.count,
        offset: span.offset,
        object_blocks: span.object_blocks,
        pack_page: span.pack_page,
        reference: super::volume_map_child_ref(span.reference),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        volume_map_wire::{LEAF_ENTRY as ENTRY, LEAF_HEADER as HEADER},
        ObjectKey,
    };

    fn reference(name: u8) -> ImmutableObjectRef {
        ImmutableObjectRef {
            object_key: ObjectKey::from_bytes32([name; 32]),
            digest: [name; 32],
        }
    }

    #[test]
    fn hole_slices_and_price_match_single_block_clears() {
        let dense = Span::dense(reference(1));
        let other = Span::dense(reference(2));
        let base = [dense.slice(2, 6), other.slice(6, 8), dense.slice(9, 12)];
        // Include holes on span boundaries, holes before/after all spans,
        // every way of clearing a whole span and adjacency across objects.
        for mask in 0u16..1 << 13 {
            let holes = (0..13).filter(|block| mask & (1 << block) != 0);
            let mut reference = base.to_vec();
            for block in holes.clone() {
                replace(&mut reference, block, block + 1, None);
            }
            let mut actual = Vec::new();
            visit_hole_slices(&base, holes.clone(), |slice| actual.push(slice));
            assert_eq!(actual, reference, "mask {mask:#b}");
            let edits = holes.count();
            let price = DirtyLeaf::append_bytes(edits, 0, base.len(), 16, Some(actual.len()))
                .collect::<Vec<_>>();
            if edits == 0 || reference.is_empty() {
                assert!(price.is_empty());
            } else {
                assert_eq!(price, [encode(&reference).len() as u64]);
            }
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
            pack_page: None,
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
                pack_page: None,
                reference: reference(start as u8),
            })
            .collect();
        let bytes = encode(&rows);
        let decoded = decode(&bytes).unwrap();
        for block in 0..BLOCKS {
            let expected = decoded
                .iter()
                .copied()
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
