// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Verify the exact data for a bounded read-only view. Holes stay sparse.
use super::{
    envelope::{metadata_key, u16_at, u64_at},
    namespace::u32_at,
};
use crate::{
    ordinary::{
        dirty,
        object::{Object, Objects},
        record_wire::checksum64,
        unsupported,
    },
    root_authentication_wire as wire,
};
use kernel::{prelude::*, rbtree::RBTree, sync::Arc};

pub(super) type Manifest = RBTree<[u8; 32], (u16, u64)>;
pub(super) const RESIDENT_BUDGET: usize = 32 * 1024 * 1024;
const MAX_LAYOUT_BYTES: usize = 1024 * 1024;
const MAX_CHUNK: u64 = 1024 * 1024;
const LAYOUT_HEADER: usize = 52;
const CHUNK_ROW: usize = 40;
const CHUNK_HEADER: usize = 44;

pub(super) struct Extent {
    pub(super) start: u64,
    pub(super) bytes: Arc<KVVec<u8>>,
    pub(super) payload: usize,
    // Present only for chunk records checked against a receipted placement.
    record: Option<Object>,
    checksum: u64,
}

pub(super) type File = KVVec<Extent>;

fn retain(
    file: &mut File,
    start: u64,
    bytes: Arc<KVVec<u8>>,
    payload: usize,
    record: Option<Object>,
    checksum: u64,
    budget: &mut usize,
) -> Result<()> {
    *budget = budget
        .checked_sub(bytes.len().saturating_add(core::mem::size_of::<Extent>()))
        .ok_or_else(unsupported)?;
    file.push(
        Extent {
            start,
            bytes,
            payload,
            record,
            checksum,
        },
        GFP_KERNEL,
    )?;
    Ok(())
}

#[inline(never)]
fn read_layout(
    objects: &Objects<'_>,
    entries: &Manifest,
    id: [u8; 16],
    n: u64,
    version: u64,
    size: u64,
) -> Result<Option<KVVec<u8>>> {
    let key = metadata_key(id, &wire::content_name(n, version));
    let expected = match entries.get(&key) {
        Some(&(4, checksum)) => checksum,
        None if size == 0 => return Ok(None),
        _ => return Err(dirty()),
    };
    let layout = objects.read_receipted(key, MAX_LAYOUT_BYTES)?;
    if checksum64(&layout) != expected
        || u16_at(&layout, 8)? != wire::FILESYSTEM_FORMAT_VERSION
        || u64_at(&layout, 12)? != n
        || u64_at(&layout, 20)? != version
        || u64_at(&layout, 28)? != size
    {
        return Err(dirty());
    }
    Ok(Some(layout))
}

#[inline(never)]
fn read_chunk(
    objects: &Objects<'_>,
    record: &Object,
    inode: u64,
    index: u64,
    version: u64,
    len: usize,
    checksum: u64,
) -> Result<KVVec<u8>> {
    let bytes = record.read(objects.member, CHUNK_HEADER + len)?;
    if !bytes.starts_with(&wire::CONTENT_CHUNK_MAGIC) {
        return Err(unsupported());
    }
    if u16_at(&bytes, 10)? != 0 {
        return Err(unsupported());
    }
    if u16_at(&bytes, 8)? != wire::FILESYSTEM_FORMAT_VERSION
        || u64_at(&bytes, 12)? != inode
        || u64_at(&bytes, 20)? != version
        || u64_at(&bytes, 28)? != index
        || u64_at(&bytes, 36)? != len as u64
        || bytes.len() != CHUNK_HEADER + len
        || checksum64(&bytes) != checksum
    {
        return Err(dirty());
    }
    Ok(bytes)
}

#[inline(never)]
pub(super) fn load(
    objects: &Objects<'_>,
    entries: &Manifest,
    id: [u8; 16],
    inode: u64,
    version: u64,
    size: u64,
    budget: &mut usize,
    resident: Option<&File>,
) -> Result<File> {
    if size > i64::MAX as u64 {
        return Err(unsupported());
    }
    let mut file = File::new();
    let Some(layout) = read_layout(objects, entries, id, inode, version, size)? else {
        return Ok(file);
    };
    let kind = u16_at(&layout, 10)?;
    if layout.starts_with(&wire::CONTENT_MAGIC) {
        let end = layout
            .len()
            .checked_sub(8)
            .filter(|end| end.checked_sub(36).map(|n| n as u64) == Some(size))
            .ok_or_else(dirty)?;
        if kind != wire::CONTENT_INLINE_CHECKSUM_ENCODING_VERSION
            || checksum64(&layout[..end]) != u64_at(&layout, end)?
        {
            return Err(dirty());
        }
        // Read extents uniformly: retain only the header and the checked data.
        let mut layout = layout;
        layout.truncate(end);
        return retain(
            &mut file,
            0,
            Arc::new(layout, GFP_KERNEL)?,
            36,
            None,
            0,
            budget,
        )
        .map(|()| file);
    }
    if !(layout.starts_with(&wire::CONTENT_MANIFEST_MAGIC) && kind == 0
        || layout.starts_with(&wire::CONTENT_MANIFEST_SPARSE_MAGIC) && kind == 1)
    {
        return Err(unsupported());
    }
    let grain = u64::from(u32_at(&layout, 36)?);
    let count = usize::try_from(u64_at(&layout, 44)?).map_err(|_| dirty())?;
    if !(512..=MAX_CHUNK).contains(&grain)
        || !grain.is_power_of_two()
        || u32_at(&layout, 40)? != 0
        || count
            .checked_mul(CHUNK_ROW)
            .and_then(|n| n.checked_add(LAYOUT_HEADER))
            != Some(layout.len())
    {
        return Err(dirty());
    }
    let mut previous = None;
    // The signed layout and resident extents are both strictly ordered.
    let mut resident = resident.into_iter().flat_map(|f| f.iter()).peekable();
    for row in layout[LAYOUT_HEADER..].chunks_exact(CHUNK_ROW) {
        let index = u64_at(row, 0)?;
        let data = u64_at(row, 8)?;
        let len = u64::from(u32_at(row, 16)?);
        let checksum = u64_at(row, 24)?;
        let generation = u64_at(row, 32)?;
        let start = index
            .checked_mul(grain)
            .filter(|&n| n < size)
            .ok_or_else(dirty)?;
        if previous.is_some_and(|p| p >= index)
            || u32_at(row, 20)? != 0
            || data > version
            || len != (size - start).min(grain)
        {
            return Err(dirty());
        }
        previous = Some(index);
        if data == 0 {
            if checksum != 0 || generation != 0 {
                return Err(dirty());
            }
            continue;
        }
        let key = metadata_key(id, &wire::chunk_name(inode, data, index));
        if entries.get(&key) != Some(&(5, checksum)) {
            return Err(dirty());
        }
        let record = objects.locate_receipted_at(key, (generation != 0).then_some(generation))?;
        while resident.peek().is_some_and(|extent| extent.start < start) {
            resident.next();
        }
        // Placement is resolved from the new admitted index, never from RAM.
        // Record equality includes offset, sequence/epoch, full digest and
        // receipt generation. Still bind the candidate to this layout row.
        let reused = resident.peek().filter(|extent| {
            extent.start == start
                && extent.record == Some(record)
                && extent.bytes.len() == CHUNK_HEADER + len as usize
                && u64_at(&extent.bytes, 12).ok() == Some(inode)
                && u64_at(&extent.bytes, 20).ok() == Some(data)
                && u64_at(&extent.bytes, 28).ok() == Some(index)
                && extent.checksum == checksum
        });
        let bytes = if let Some(extent) = reused {
            extent.bytes.clone()
        } else {
            Arc::new(
                read_chunk(objects, &record, inode, index, data, len as usize, checksum)?,
                GFP_KERNEL,
            )?
        };
        retain(
            &mut file,
            start,
            bytes,
            CHUNK_HEADER,
            Some(record),
            checksum,
            budget,
        )?;
    }
    Ok(file)
}
