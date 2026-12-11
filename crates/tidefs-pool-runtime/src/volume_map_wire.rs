// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Checked borrowed radix nodes and sparse leaves for the ordinary volume.
use super::{blake3, volume_root_wire::LEAF_BLOCKS};

pub(crate) const MAP_MAGIC: &[u8; 8] = b"TFSVMAP1";
pub(crate) const MAP_VERSION: u16 = 1;
// u64 byte capacity addresses at most 2^44 chunks; six radix bytes suffice.
pub(crate) const MAX_LEVEL: u8 = 5;
pub(crate) const LEAF_MAGIC: &[u8; 8] = b"TFSVSP01";
const CHECKSUM: usize = 32;
const MAP_HEADER: usize = 13;
const MAP_ENTRY: usize = 65;
pub(super) const LEAF_HEADER: usize = 10;
pub(super) const LEAF_ENTRY: usize = 72;

pub(crate) const fn map_len(entries: u64) -> u64 {
    (MAP_HEADER + CHECKSUM) as u64 + MAP_ENTRY as u64 * entries
}
pub(crate) const fn leaf_len(entries: u64) -> u64 {
    (LEAF_HEADER + CHECKSUM) as u64 + LEAF_ENTRY as u64 * entries
}

// Callers own allocation and provide an exact buffer. Row order is the
// caller's order, so a BTreeMap emits the existing canonical sorted form.
pub(crate) fn encode_node(
    bytes: &mut [u8],
    level: u8,
    children: impl ExactSizeIterator<Item = (u8, Reference)>,
) -> Option<()> {
    let count = children.len();
    if !(1..=256).contains(&count)
        || level > MAX_LEVEL
        || bytes.len() as u64 != map_len(count as u64)
    {
        return None;
    }
    let (body, footer) = bytes.split_at_mut(bytes.len() - CHECKSUM);
    body[..8].copy_from_slice(MAP_MAGIC);
    body[8..10].copy_from_slice(&MAP_VERSION.to_le_bytes());
    body[10] = level;
    body[11..13].copy_from_slice(&(count as u16).to_le_bytes());
    for (row, (digit, child)) in body[MAP_HEADER..].chunks_exact_mut(MAP_ENTRY).zip(children) {
        row[0] = digit;
        child.write(&mut row[1..]);
    }
    footer.copy_from_slice(blake3::hash(body).as_bytes());
    Some(())
}

pub(crate) fn encode_leaf(
    bytes: &mut [u8],
    spans: impl ExactSizeIterator<Item = Span>,
) -> Option<()> {
    let count = spans.len();
    if !(1..=usize::from(LEAF_BLOCKS)).contains(&count)
        || bytes.len() as u64 != leaf_len(count as u64)
    {
        return None;
    }
    let (body, footer) = bytes.split_at_mut(bytes.len() - CHECKSUM);
    body[..8].copy_from_slice(LEAF_MAGIC);
    body[8..10].copy_from_slice(&(count as u16).to_le_bytes());
    for (row, span) in body[LEAF_HEADER..].chunks_exact_mut(LEAF_ENTRY).zip(spans) {
        row[..2].copy_from_slice(&span.start.to_le_bytes());
        row[2..4].copy_from_slice(&span.count.to_le_bytes());
        row[4..6].copy_from_slice(&span.offset.to_le_bytes());
        row[6..8].copy_from_slice(&span.object_blocks.to_le_bytes());
        span.reference.write(&mut row[8..]);
    }
    footer.copy_from_slice(blake3::hash(body).as_bytes());
    Some(())
}

#[derive(Clone, Copy)]
pub(crate) struct Reference {
    pub(crate) key: [u8; 32],
    pub(crate) digest: [u8; 32],
}

impl Reference {
    fn write(self, row: &mut [u8]) {
        row[..32].copy_from_slice(&self.key);
        row[32..].copy_from_slice(&self.digest);
    }

    fn decode(row: &[u8]) -> Self {
        Self {
            key: row[..32].try_into().unwrap(),
            digest: row[32..].try_into().unwrap(),
        }
    }
}

fn u16_at(row: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(row[at..at + 2].try_into().unwrap())
}

fn checksum_ok(bytes: &[u8], end: usize) -> bool {
    blake3::hash(&bytes[..end]).as_bytes() == &bytes[end..]
}

pub(crate) struct Node<'a> {
    pub(crate) level: u8,
    rows: &'a [u8],
}
impl<'a> Node<'a> {
    pub(crate) fn decode(bytes: &'a [u8]) -> Result<Self, &'static str> {
        if bytes.len() < MAP_HEADER + CHECKSUM || &bytes[..8] != MAP_MAGIC {
            return Err("bad volume-map node header");
        }
        if u16_at(bytes, 8) != MAP_VERSION {
            return Err("unsupported volume-map node version");
        }
        let level = bytes[10];
        if level > MAX_LEVEL {
            return Err("volume-map node level is invalid");
        }
        let count = u64::from(u16_at(bytes, 11));
        if count == 0 || count > 256 || bytes.len() as u64 != map_len(count) {
            return Err("volume-map node length is invalid");
        }
        let end = bytes.len() - CHECKSUM;
        if !checksum_ok(bytes, end) {
            return Err("volume-map node checksum mismatch");
        }
        let rows = &bytes[MAP_HEADER..end];
        let mut seen = [0_u64; 4];
        for row in rows.chunks_exact(MAP_ENTRY) {
            let index = row[0];
            let word = &mut seen[usize::from(index) / 64];
            let bit = 1 << (index % 64);
            if *word & bit != 0 {
                return Err("volume-map node contains a duplicate child");
            }
            *word |= bit;
        }
        Ok(Self { level, rows })
    }

    pub(crate) fn children(&self) -> impl ExactSizeIterator<Item = (u8, Reference)> + '_ {
        self.rows
            .chunks_exact(MAP_ENTRY)
            .map(|row| (row[0], Reference::decode(&row[1..])))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Span {
    pub(crate) start: u16,
    pub(crate) count: u16,
    pub(crate) offset: u16,
    pub(crate) object_blocks: u16,
    pub(crate) reference: Reference,
}
impl Span {
    #[allow(dead_code)] // Used by the bounded native writer.
    pub(crate) fn end(self) -> u16 {
        self.start + self.count
    }

    /// Relative position of a retained slice inside its original object.
    pub(crate) fn slice_offset(offset: u16, old_start: u16, start: u16) -> u16 {
        offset + (start - old_start)
    }

    #[allow(dead_code)] // Used by the bounded native writer.
    pub(crate) fn slice(self, start: u16, end: u16) -> Self {
        Self {
            start,
            count: end - start,
            offset: Self::slice_offset(self.offset, self.start, start),
            ..self
        }
    }

    fn decode(row: &[u8]) -> Self {
        Self {
            start: u16_at(row, 0),
            count: u16_at(row, 2),
            offset: u16_at(row, 4),
            object_blocks: u16_at(row, 6),
            reference: Reference::decode(&row[8..]),
        }
    }
}

pub(crate) struct Leaf<'a>(&'a [u8]);
impl<'a> Leaf<'a> {
    pub(crate) fn decode(bytes: &'a [u8]) -> Result<Self, &'static str> {
        if bytes.len() < LEAF_HEADER + CHECKSUM || &bytes[..8] != LEAF_MAGIC {
            return Err("bad sparse volume leaf header");
        }
        let count = u16_at(bytes, 8);
        if count == 0 || count > LEAF_BLOCKS || bytes.len() as u64 != leaf_len(u64::from(count)) {
            return Err("bad sparse volume leaf length");
        }
        let end = bytes.len() - CHECKSUM;
        if !checksum_ok(bytes, end) {
            return Err("sparse volume leaf checksum mismatch");
        }
        let leaf = Self(&bytes[LEAF_HEADER..end]);
        let mut after = 0;
        for row in leaf.0.chunks_exact(LEAF_ENTRY) {
            let start = u16_at(row, 0);
            let count = u16_at(row, 2);
            let offset = u16_at(row, 4);
            let object_blocks = u16_at(row, 6);
            if start < after
                || count == 0
                || object_blocks > LEAF_BLOCKS
                || start.checked_add(count).is_none_or(|end| end > LEAF_BLOCKS)
                || offset
                    .checked_add(count)
                    .is_none_or(|end| end > object_blocks)
            {
                return Err("sparse volume leaf has an invalid span");
            }
            after = start + count;
        }
        Ok(leaf)
    }

    pub(crate) fn spans(&self) -> impl ExactSizeIterator<Item = Span> + '_ {
        self.0.chunks_exact(LEAF_ENTRY).map(Span::decode)
    }
}
