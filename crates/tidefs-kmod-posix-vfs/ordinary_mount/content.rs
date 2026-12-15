// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Verify the exact data for a bounded read-only view. Holes stay sparse.
use super::{
    envelope::{metadata_key, u16_at, u64_at},
    fold::set64,
    namespace::u32_at,
};
use crate::{
    ordinary::{
        dirty,
        object::{Object, Objects, SelectedObject},
        record_wire::checksum64,
        unsupported, Member,
    },
    root_authentication_wire as wire,
};
use kernel::{alloc::KBox, prelude::*, rbtree::RBTree, sync::Arc};

pub(super) type Manifest = RBTree<[u8; 32], (u16, u64)>;
pub(super) const RESIDENT_BUDGET: usize = 32 * 1024 * 1024;
const MAX_LAYOUT_BYTES: usize = 1024 * 1024;
const MAX_CHUNK: u64 = 1024 * 1024;
const LAYOUT_HEADER: usize = 52;
const CHUNK_ROW: usize = 40;
pub(super) const CHUNK_HEADER: usize = 44;

pub(super) fn raw_chunk(
    inode: u64, generation: u64, index: u64, prev: &[u8], append: &[u8],
) -> Result<KVVec<u8>> {
    let mut bytes = KVVec::from_elem(0, CHUNK_HEADER, GFP_KERNEL)?;
    bytes[..8].copy_from_slice(&wire::CONTENT_CHUNK_MAGIC);
    bytes[8..10].copy_from_slice(&wire::FILESYSTEM_FORMAT_VERSION.to_le_bytes());
    let len = prev.len().checked_add(append.len()).ok_or_else(dirty)?;
    for (offset, value) in [(12, inode), (20, generation), (28, index), (36, len as u64)] {
        set64(&mut bytes, offset, value);
    }
    bytes.extend_from_slice(prev, GFP_KERNEL)?;
    bytes.extend_from_slice(append, GFP_KERNEL)?;
    Ok(bytes)
}

/// The ordinary dense one-chunk layout used by short userspace symlinks.
pub(super) fn link_layout(
    inode: u64, generation: u64, size: u32, chunk: &[u8], birth: u64,
) -> Result<KVVec<u8>> {
    let mut layout = KVVec::from_elem(0, LAYOUT_HEADER + CHUNK_ROW, GFP_KERNEL)?;
    layout[..8].copy_from_slice(&wire::CONTENT_MANIFEST_MAGIC);
    layout[8..10].copy_from_slice(&wire::FILESYSTEM_FORMAT_VERSION.to_le_bytes());
    layout[36..40].copy_from_slice(&131_072u32.to_le_bytes());
    layout[68..72].copy_from_slice(&size.to_le_bytes());
    for (at, field) in [
        (12, inode), (20, generation), (28, u64::from(size)), (44, 1),
        (60, generation), (76, checksum64(chunk)), (84, birth),
    ] {
        set64(&mut layout, at, field);
    }
    Ok(layout)
}


pub(super) struct Extent {
    pub(super) start: u64,
    pub(super) len: usize,
    payload: usize,
    data: Backing,
}

enum Backing {
    Resident {
        bytes: Arc<KVVec<u8>>,
        chunk: Option<(Object, u64)>,
    },
    // Exact read-only, mount-verified chunk on the still-held member.
    Selected(KBox<SelectedObject>),
}

impl Extent {
    pub(super) fn is_selected(&self) -> bool {
        matches!(self.data, Backing::Selected(_))
    }

    pub(super) fn charge(&self) -> usize {
        let payload = match &self.data {
            Backing::Resident { bytes, .. } => bytes.len(),
            Backing::Selected(_) => core::mem::size_of::<SelectedObject>(),
        };
        core::mem::size_of::<Self>() + payload
    }

    pub(super) fn resident(&self) -> Result<&[u8]> {
        let Backing::Resident { bytes, .. } = &self.data else { return Err(dirty()); };
        self.slice(bytes, 0, self.len)
    }

    fn slice<'a>(&self, bytes: &'a [u8], offset: usize, len: usize) -> Result<&'a [u8]> {
        let start = self.payload.checked_add(offset).ok_or_else(dirty)?;
        let end = start.checked_add(len).ok_or_else(dirty)?;
        bytes.get(start..end).ok_or_else(dirty)
    }

    pub(super) fn read_slice<R>(
        &self, member: &Member, offset: usize, len: usize, with: impl FnOnce(&[u8]) -> R,
    ) -> Result<R> {
        match &self.data {
            Backing::Resident { bytes, .. } => Ok(with(self.slice(bytes, offset, len)?)),
            Backing::Selected(object) => {
                let bytes = object.read(member, read_leaves)?;
                Ok(with(self.slice(&bytes, offset, len)?))
            }
        }
    }
}

fn read_leaves(data: &crate::blake3::ChunkBatch, counter: u64, out: &mut crate::blake3::LeafBatch) -> bool {
    unsafe extern "C" {
        fn tidefs_blake3_read_leaves(data: *const u8, counter: u64, out: *mut [u32; 8]) -> bool;
    }
    // SAFETY: data covers eight full chunks, and out has room for all eight
    // disjoint chaining values. The C wrapper owns the CPU-state checks.
    unsafe { tidefs_blake3_read_leaves(data.as_ptr(), counter, out.as_mut_ptr()) }
}

pub(super) fn resident_chunk_charge(len: usize) -> usize {
    core::mem::size_of::<Extent>() + CHUNK_HEADER + len
}

pub(super) type File = KVVec<Extent>;

fn retain(file: &mut File, extent: Extent, budget: &mut usize) -> Result<()> {
    *budget = budget.checked_sub(extent.charge()).ok_or_else(unsupported)?;
    Ok(file.push(extent, GFP_KERNEL)?)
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

fn check_chunk(bytes: &[u8], inode: u64, index: u64, version: u64, len: usize, checksum: u64) -> Result<()> {
    if !bytes.starts_with(&wire::CONTENT_CHUNK_MAGIC) {
        return Err(unsupported());
    }
    if u16_at(bytes, 10)? != 0 {
        return Err(unsupported());
    }
    if u16_at(bytes, 8)? != wire::FILESYSTEM_FORMAT_VERSION
        || u64_at(bytes, 12)? != inode
        || u64_at(bytes, 20)? != version
        || u64_at(bytes, 28)? != index
        || u64_at(bytes, 36)? != len as u64
        || bytes.len() != CHUNK_HEADER + len
        || checksum64(bytes) != checksum
    {
        return Err(dirty());
    }
    Ok(())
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
    stream_chunks: bool,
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
            Extent {
                start: 0,
                len: end - 36,
                payload: 36,
                data: Backing::Resident { bytes: Arc::new(layout, GFP_KERNEL)?, chunk: None },
            },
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
        let len = len as usize;
        let backing = if stream_chunks {
            let (bytes, selected) = record.select(objects.member, CHUNK_HEADER + len)?;
            check_chunk(&bytes, inode, index, data, len, checksum)?;
            Backing::Selected(selected)
        } else {
            let reused = resident.peek().and_then(|extent| match &extent.data {
                Backing::Resident { bytes, chunk: Some(checked) }
                    if extent.start == start
                        && *checked == (record, checksum)
                        && bytes.len() == CHUNK_HEADER + len
                        && u64_at(bytes, 12).ok() == Some(inode)
                        && u64_at(bytes, 20).ok() == Some(data)
                        && u64_at(bytes, 28).ok() == Some(index) => Some(bytes.clone()),
                _ => None,
            });
            let bytes = match reused {
                Some(bytes) => bytes,
                None => {
                    let bytes = record.read(objects.member, CHUNK_HEADER + len)?;
                    check_chunk(&bytes, inode, index, data, len, checksum)?;
                    Arc::new(bytes, GFP_KERNEL)?
                }
            };
            Backing::Resident { bytes, chunk: Some((record, checksum)) }
        };
        retain(&mut file, Extent { start, len, payload: CHUNK_HEADER, data: backing }, budget)?;
    }
    Ok(file)
}
