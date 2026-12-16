// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Preserve the ordinary allocator records while replacing the dense EOF range.
use super::{
    envelope::{u16_at, u64_at},
    fold::set64,
    namespace::u32_at,
};
use crate::{
    blake3,
    ordinary::{dirty, unsupported},
};
use kernel::{error::code, prelude::*};

// VFSEMAP1 wraps VXMP v3, which wraps VXPM (inline or paged B-tree).
const TRACK: usize = 42;
const ID_BYTES: usize = 28;
const ENTRY: usize = 81;
const PAGE: usize = 4096;
const PAGE_HEAD: usize = 54;
const PAGE_ENTRY: usize = 89;
const PER_PAGE: usize = (PAGE - PAGE_HEAD) / PAGE_ENTRY;
const INLINE_MAX: usize = 6;
pub(super) const MAX_BYTES: usize = 24 + 16 * 1024;

pub(super) struct Map<'a> {
    bytes: &'a [u8],
    start: usize,
    pub(super) count: usize,
    pub(super) inode: u64,
    pub(super) end: u64,
    next_id: u64,
    paged: bool,
}

fn inner_offset(count: usize) -> usize {
    TRACK + count * ID_BYTES + 4
}

fn entry_offset(start: usize, paged: bool, n: usize) -> usize {
    if paged {
        start + n / PER_PAGE * PAGE + PAGE_HEAD + n % PER_PAGE * PAGE_ENTRY
    } else {
        start + n * ENTRY
    }
}

fn page_checksum(page: &[u8], count: usize) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&page[..22]);
    hash.update(&page[PAGE_HEAD..PAGE_HEAD + count * PAGE_ENTRY]);
    *hash.finalize().as_bytes()
}

impl<'a> Map<'a> {
    pub(super) fn read(bytes: &'a [u8], transaction: u64) -> Result<Self> {
        Self::read_with(bytes, transaction, false)
    }

    // FUSE range fold can split one ingest object into several logical rows
    // at the same locator. Full replacement reads no old payload at these
    // locators. Growth retains its stricter physical-order admission.
    pub(super) fn read_for_fold(bytes: &'a [u8], transaction: u64) -> Result<Self> {
        Self::read_with(bytes, transaction, true)
    }

    fn read_with(bytes: &'a [u8], transaction: u64, folded_ingest: bool) -> Result<Self> {
        if !bytes.starts_with(b"VFSEMAP1") || bytes.get(24..30) != Some(b"VXMP\x03\0") {
            return Err(unsupported());
        }
        let inode = u64_at(bytes, 8)?;
        let birth = u64_at(bytes, 16)?;
        let next_id = u64_at(bytes, 30)?;
        let count = u32_at(bytes, 38)? as usize;
        if inode == 0
            || birth == 0
            || birth > transaction
            || count == 0
            || count > (MAX_BYTES - TRACK) / ID_BYTES
        {
            return Err(dirty());
        }
        let inner = inner_offset(count);
        if u32_at(bytes, inner - 4)? != 0 {
            return Err(unsupported()); // deferred frees
        }
        let start = inner + 17;
        let paged = match bytes.get(inner..inner + 13) {
            Some(b"VXPM\x01\0\0VX11\x01\0") => false,
            Some(b"VXPM\x01\0\x01VX22\x02\0") => true,
            _ => return Err(unsupported()),
        };
        let units = if paged {
            count.div_ceil(PER_PAGE)
        } else {
            count
        };
        if u32_at(bytes, inner + 13)? as usize != units
            || bytes.len() != start + units * if paged { PAGE } else { ENTRY }
        {
            return Err(unsupported());
        }
        if paged {
            for (i, page) in bytes[start..].chunks_exact(PAGE).enumerate() {
                let rows = (count - i * PER_PAGE).min(PER_PAGE);
                if &page[..6] != b"EXMP\0\0"
                    || usize::from(u16_at(page, 6)?) != rows
                    || page[8..22] != [0; 14]
                    || page[22..54] != page_checksum(page, rows)
                {
                    return Err(dirty());
                }
            }
        }
        let mut last_id = 0;
        let mut end = 1;
        for n in 0..count {
            let at = TRACK + n * ID_BYTES;
            let id = u64_at(bytes, at)?;
            let logical = u64_at(bytes, at + 8)?;
            let length = u64_at(bytes, at + 16)?;
            let entry = entry_offset(start, paged, n);
            let row = &bytes[entry..entry + ENTRY];
            let locator = u64_at(row, 18)?;
            if id <= last_id
                || id >= next_id
                || locator == 0
                || (locator < end && !(folded_ingest && row[17] == 8))
                || length == 0
                || u32_at(bytes, at + 24)? != 1
                || u64_at(row, 0)? != logical
                || u64_at(row, 8)? != length
                || row[16] != 0
                || !matches!(row[17], 0 | 8 | 16)
                || row[66..] != [0; 15]
            {
                return Err(unsupported());
            }
            last_id = id;
            end = end.max(locator.checked_add(length).ok_or_else(dirty)?);
        }
        Ok(Self {
            bytes,
            start,
            count,
            inode,
            end,
            next_id,
            paged,
        })
    }

    pub(super) fn replace_dense(
        &self, tx: u64, locator: u64, generation: u64, data: &[u8],
    ) -> Result<KVVec<u8>> {
        let len = data.len() as u64;
        let mut next = 0u64;
        for n in 0..self.count {
            let row = self.entry(n);
            if u64_at(row, 0)? != next {
                return Err(unsupported());
            }
            next = next.checked_add(u64_at(row, 8)?).ok_or_else(dirty)?;
        }
        if next != len {
            return Err(unsupported());
        }
        locator.checked_add(len).ok_or(code::EOVERFLOW)?;
        let row = record(0, locator, generation, data);
        if self.count == 1 && !self.paged {
            // Preserve the established one-row transcript so a prepared
            // native checkpoint can still be reconstructed exactly.
            let mut out = super::fold::alloc(self.bytes)?;
            set64(&mut out, 16, tx);
            out[self.start..].copy_from_slice(&row);
            return Ok(out);
        }
        // Every old row was singly owned and covered by the new range.
        // Use the existing encoder with no retained rows and a fresh ID.
        encode(self.inode, tx, Some(self), 0, &[row])
    }

    pub(super) fn entry(&self, n: usize) -> &[u8] {
        let at = entry_offset(self.start, self.paged, n);
        &self.bytes[at..at + ENTRY]
    }
}

/// The edge digest and receipt have already been checked by the caller.
/// Group members affect the locator frontier even when this edit touches
/// another inode. A grouped target is not a standalone replacement edge.
pub(super) fn visit_edge(
    bytes: &[u8],
    transaction: u64,
    folded_ingest: bool,
    mut visit: impl FnMut(Map<'_>, bool) -> Result<()>,
) -> Result<()> {
    use crate::extent_map_group_wire as group;
    if !bytes.starts_with(group::MAGIC) {
        return visit(Map::read_with(bytes, transaction, folded_ingest)?, false);
    }
    group::visit(bytes, dirty, |member| {
        if member.birth > transaction {
            return Err(dirty());
        }
        let map = Map::read_with(member.bytes, transaction, folded_ingest)?;
        if map.inode != member.inode {
            return Err(dirty());
        }
        visit(map, true)
    })
}

/// A dense fold keeps the same number of manifest objects. Growth that
/// would split the selected edge is not eligible for this planner.
pub(super) fn replace_folded_edge(
    edge: &[u8], transaction: u64, inode: u64, tx: u64, locator: u64,
    generation: u64, data: &[u8],
) -> Result<KVVec<u8>> {
    use crate::extent_map_group_wire as group;
    if !edge.starts_with(group::MAGIC) {
        return Map::read_for_fold(edge, transaction)?.replace_dense(tx, locator, generation, data);
    }
    let member = group::member(edge, inode).ok_or_else(dirty)?;
    let map = Map::read_for_fold(member.bytes, transaction)?;
    let body = map.replace_dense(tx, locator, generation, data)?;
    let replacement = group::replacement(edge, inode, &body).ok_or_else(unsupported)?;
    let mut page = KVVec::new();
    for bytes in replacement.pieces() {
        page.extend_from_slice(bytes, GFP_KERNEL)?;
    }
    Ok(page)
}

pub(super) fn record(offset: u64, locator: u64, generation: u64, data: &[u8]) -> [u8; ENTRY] {
    let mut row = [0; ENTRY];
    set64(&mut row, 0, offset);
    set64(&mut row, 8, data.len() as u64);
    row[17] = 8; // finalized ingest extent
    set64(&mut row, 18, locator);
    row[26..58].copy_from_slice(blake3::hash(data).as_bytes());
    set64(&mut row, 58, generation);
    row
}

pub(super) fn encode(
    inode: u64,
    tx: u64,
    before: Option<&Map<'_>>,
    keep: usize,
    new: &[[u8; ENTRY]],
) -> Result<KVVec<u8>> {
    let count = keep + new.len();
    let paged = count > INLINE_MAX;
    let units = if paged {
        count.div_ceil(PER_PAGE)
    } else {
        count
    };
    let inner = inner_offset(count);
    let start = inner + 17;
    let len = start + units * if paged { PAGE } else { ENTRY };
    if len > MAX_BYTES {
        return Err(unsupported()); // transaction extent-map index not in this lane
    }
    let mut out = KVVec::from_elem(0, len, GFP_KERNEL)?;
    let next = before.map_or(1, |map| map.next_id);
    let after = next.checked_add(new.len() as u64).ok_or(code::EOVERFLOW)?;
    out[..8].copy_from_slice(b"VFSEMAP1");
    out[24..30].copy_from_slice(b"VXMP\x03\0");
    for (at, value) in [(8, inode), (16, tx), (30, after)] {
        set64(&mut out, at, value);
    }
    out[38..42].copy_from_slice(&(count as u32).to_le_bytes());
    out[inner..inner + 13].copy_from_slice(if paged {
        b"VXPM\x01\0\x01VX22\x02\0"
    } else {
        b"VXPM\x01\0\0VX11\x01\0"
    });
    out[inner + 13..start].copy_from_slice(&(units as u32).to_le_bytes());
    if let Some(old) = before {
        let stop = TRACK + keep * ID_BYTES;
        out[TRACK..stop].copy_from_slice(&old.bytes[TRACK..stop]);
        for n in 0..keep {
            let at = entry_offset(start, paged, n);
            out[at..at + ENTRY].copy_from_slice(old.entry(n));
        }
    }
    for (i, row) in new.iter().enumerate() {
        let n = keep + i;
        let at = TRACK + n * ID_BYTES;
        set64(&mut out, at, next + i as u64);
        // The ID table tracks logical offsets; locators live in the extent row.
        set64(&mut out, at + 8, u64_at(row, 0)?);
        set64(&mut out, at + 16, u64_at(row, 8)?);
        out[at + 24..at + 28].copy_from_slice(&1u32.to_le_bytes());
        let at = entry_offset(start, paged, n);
        out[at..at + ENTRY].copy_from_slice(row);
    }
    if paged {
        for (i, page) in out[start..].chunks_exact_mut(PAGE).enumerate() {
            let rows = (count - i * PER_PAGE).min(PER_PAGE);
            page[..4].copy_from_slice(b"EXMP");
            page[6..8].copy_from_slice(&(rows as u16).to_le_bytes());
            let checksum = page_checksum(page, rows);
            page[22..54].copy_from_slice(&checksum);
        }
    }
    Ok(out)
}
