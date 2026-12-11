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

#[derive(Clone, Copy)]
pub(crate) struct Reference {
    pub(crate) key: [u8; 32],
    pub(crate) digest: [u8; 32],
}

impl Reference {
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

    pub(crate) fn children(&self) -> impl Iterator<Item = (u8, Reference)> + '_ {
        self.rows
            .chunks_exact(MAP_ENTRY)
            .map(|row| (row[0], Reference::decode(&row[1..])))
    }
}

pub(crate) struct Span {
    pub(crate) start: u16,
    pub(crate) count: u16,
    pub(crate) offset: u16,
    pub(crate) object_blocks: u16,
    pub(crate) reference: Reference,
}
impl Span {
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
