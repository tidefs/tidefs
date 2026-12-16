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
    start: usize,
}

pub(crate) fn range(inode: u64) -> u64 {
    (inode - 1) / MAX_ROWS as u64
}

pub(crate) fn owner(bytes: &[u8]) -> Option<(u64, u64)> {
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

pub(crate) fn visit<'a, E>(
    bytes: &'a [u8],
    invalid: impl Fn() -> E,
    mut visit: impl FnMut(Member<'a>) -> Result<(), E>,
) -> Result<(), E> {
    let mut rows = Rows::parse(bytes).ok_or_else(&invalid)?;
    let page_len = bytes.len();
    let mut group = None;
    let mut previous = 0;
    for _ in 0..rows.count {
        let bytes = rows.take().ok_or_else(&invalid)?;
        let (inode, birth) = owner(bytes).ok_or_else(&invalid)?;
        let range = range(inode);
        if inode <= previous || *group.get_or_insert(range) != range {
            return Err(invalid());
        }
        previous = inode;
        let start = page_len - rows.tail.len() - bytes.len();
        visit(Member { inode, birth, bytes, start })?;
    }
    if !rows.tail.is_empty() {
        return Err(invalid());
    }
    Ok(())
}

/// Find one authenticated member, checking the framing of the whole page.
#[allow(dead_code)]
pub(crate) fn member(page: &[u8], target: u64) -> Option<Member<'_>> {
    let mut matched = None;
    visit(page, || (), |member| {
        if member.inode == target {
            matched = Some(member);
        }
        Ok(())
    }).ok()?;
    matched
}

pub(crate) struct Replacement<'a> {
    prefix: &'a [u8],
    size: [u8; 2],
    row: &'a [u8],
    suffix: &'a [u8],
}

impl Replacement<'_> {
    #[allow(dead_code)]
    pub(crate) fn pieces(&self) -> [&[u8]; 4] {
        [self.prefix, &self.size, self.row, self.suffix]
    }
}

/// The exact framing for a one-edge edit. The caller supplies the bounded
/// output allocation. Siblings and the page header stay as read.
#[allow(dead_code)]
pub(crate) fn replacement<'a>(
    page: &'a [u8],
    target: u64,
    after: &'a [u8],
) -> Option<Replacement<'a>> {
    let before = member(page, target)?;
    let (inode, birth) = owner(after)?;
    if inode != target || birth <= before.birth
        || page.len() - before.bytes.len() + after.len() > MAX_BYTES
    {
        return None;
    }
    Some(Replacement {
        prefix: &page[..before.start - 2],
        size: (after.len() as u16).to_le_bytes(),
        row: after,
        suffix: &page[before.start + before.bytes.len()..],
    })
}

#[allow(dead_code)]
pub(crate) enum Removal<'a> {
    Standalone(&'a [u8]),
    Group {
        count: [u8; 2],
        prefix: &'a [u8],
        suffix: &'a [u8],
    },
}

/// Remove only the named member. A one-member group has no wire form;
/// keep its survivor's standalone body, including its original birth.
#[allow(dead_code)]
pub(crate) fn removal(page: &[u8], target: u64) -> Option<Removal<'_>> {
    let mut matched = None;
    let mut survivor = None;
    visit(page, || (), |member| {
        if member.inode == target {
            matched = Some(member);
        } else {
            survivor = Some(member.bytes);
        }
        Ok(())
    }).ok()?;
    let before = matched?;
    let count = u16::from_le_bytes(page[8..10].try_into().ok()?) - 1;
    if count == 1 {
        Some(Removal::Standalone(survivor?))
    } else {
        Some(Removal::Group {
            count: count.to_le_bytes(),
            prefix: &page[10..before.start - 2],
            suffix: &page[before.start + before.bytes.len()..],
        })
    }
}

#[allow(dead_code)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Placement {
    Stage,
    CheckExisting,
}

/// The selected source page bounds reuse. If reconstructing a prepared
/// transaction, both records must also be in its predecessor prefix.
#[allow(dead_code)]
pub(crate) fn placement(
    occupied: [bool; 2],
    sequence: [Option<u64>; 2],
    anchor: Option<u64>,
    before: Option<u64>,
) -> Option<Placement> {
    match occupied {
        [false, false] => Some(Placement::Stage),
        [true, true] => {
            let object = sequence[0]?;
            let receipt = sequence[1]?;
            (object < receipt && receipt < anchor? && before.is_none_or(|first| receipt < first))
                .then_some(Placement::CheckExisting)
        }
        _ => None,
    }
}
