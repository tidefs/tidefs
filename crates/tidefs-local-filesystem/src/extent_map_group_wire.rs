// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded, borrowed view of the physical page. Callers verify its receipt
//! and digest and apply their extent and transaction checks to each member.

pub(crate) const MAGIC: &[u8; 8] = b"VFSEMGRP";
pub(crate) const MAX_ROWS: usize = 16;
pub(crate) const MAX_BYTES: usize = 4096;

struct Rows<'a> {
    tail: &'a [u8],
    count: usize,
}

impl<'a> Rows<'a> {
    fn parse(bytes: &'a [u8]) -> Option<Self> {
        let tail = bytes.strip_prefix(MAGIC)?;
        let (count, tail) = tail.split_at_checked(2)?;
        let count = usize::from(u16::from_le_bytes(count.try_into().ok()?));
        (bytes.len() <= MAX_BYTES && (2..=MAX_ROWS).contains(&count))
            .then_some(Self { tail, count })
    }

    fn take(&mut self) -> Option<&'a [u8]> {
        let (size, tail) = self.tail.split_at_checked(2)?;
        let size = usize::from(u16::from_le_bytes(size.try_into().ok()?));
        let (row, rest) = tail.split_at_checked(size)?;
        self.tail = rest;
        Some(row)
    }
}

pub(crate) struct Member<'a> {
    pub(crate) inode: u64,
    pub(crate) birth: u64,
    pub(crate) bytes: &'a [u8],
}

fn owner(bytes: &[u8]) -> Option<(u64, u64)> {
    const IDS: usize = 42;
    const ID_BYTES: usize = 28;
    const INLINE_ENTRY_BYTES: usize = 81;
    if !(63..=MAX_BYTES).contains(&bytes.len()) || &bytes[..8] != b"VFSEMAP1"
        || &bytes[24..30] != b"VXMP\x03\0"
    {
        return None;
    }
    let inode = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
    let birth = u64::from_le_bytes(bytes[16..24].try_into().ok()?);
    let count = u32::from_le_bytes(bytes[38..IDS].try_into().ok()?) as usize;
    if inode == 0 || birth == 0 || count > MAX_BYTES / ID_BYTES {
        return None;
    }
    let tail = IDS + count * ID_BYTES;
    if bytes.get(tail..tail + 17)? != b"\0\0\0\0VXPM\x01\0\0VX11\x01\0"
        || u32::from_le_bytes(bytes.get(tail + 17..tail + 21)?.try_into().ok()?) as usize != count
        || bytes.len() != tail + 21 + count * INLINE_ENTRY_BYTES
    {
        return None;
    }
    Some((inode, birth))
}

pub(crate) fn visit<E>(
    bytes: &[u8],
    invalid: impl Fn() -> E,
    mut visit: impl FnMut(Member<'_>) -> Result<(), E>,
) -> Result<(), E> {
    let mut rows = Rows::parse(bytes).ok_or_else(&invalid)?;
    let mut group = None;
    let mut previous = 0;
    for _ in 0..rows.count {
        let bytes = rows.take().ok_or_else(&invalid)?;
        let (inode, birth) = owner(bytes).ok_or_else(&invalid)?;
        let range = (inode - 1) / MAX_ROWS as u64;
        if inode <= previous || *group.get_or_insert(range) != range {
            return Err(invalid());
        }
        previous = inode;
        visit(Member { inode, birth, bytes })?;
    }
    if !rows.tail.is_empty() {
        return Err(invalid());
    }
    Ok(())
}
