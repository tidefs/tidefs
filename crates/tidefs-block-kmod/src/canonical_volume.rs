// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only named export from a pinned regular canonical member. Admission
//! can sleep; queue reads revisit authenticated 4 KiB cache pages without
//! lower I/O or sleeping. This pins a bounded set of shared lower pages, not
//! a dense image or a userspace-generated replacement map.
use core::{
    ffi::{c_char, c_void},
    ptr::NonNull,
};
use kernel::{
    alloc::{
        flags::{GFP_ATOMIC, GFP_KERNEL},
        KVVec, KVec,
    },
    bindings,
    error::{code, from_err_ptr},
    page::BorrowedPage,
    prelude::*,
};

#[path = "../../tidefs-canonical-frame/src/fs_graph.rs"]
mod fs_graph;
#[path = "../../tidefs-canonical-frame/src/intent_wire.rs"]
mod intent_wire;
#[path = "../../tidefs-canonical-frame/src/redo_layout.rs"]
mod redo_layout;
#[path = "../../tidefs-canonical-frame/src/redo_wire.rs"]
mod redo_wire;
#[path = "../../tidefs-canonical-frame/src/leaf_wire.rs"]
mod leaf_wire;
#[path = "../../tidefs-canonical-frame/src/member_label.rs"]
mod member_label;
#[path = "../../tidefs-canonical-frame/src/namespace_wire.rs"]
mod namespace_wire;
#[path = "../../tidefs-canonical-frame/src/root_history.rs"]
mod root_history;
#[path = "../../tidefs-canonical-frame/src/root_wire.rs"]
mod root_wire;
#[path = "../../tidefs-canonical-frame/src/volume_wire.rs"]
mod volume_wire;
#[path = "../../tidefs-canonical-frame/src/wire.rs"]
mod wire;

#[path = "canonical_volume_rw.rs"]
pub(crate) mod writable;

use fs_graph::{GraphError, Volume, Workspace, VOLUME_SECTORS};
use wire::FRAME_BYTES;
const MAX_PLACEMENTS: usize = 8192;
type Sector = [u8; FRAME_BYTES];

unsafe extern "C" {
    fn tidefs_block_canonical_spec() -> *const c_char;
    fn tidefs_block_pin(fd: u32) -> *mut c_void;
    fn tidefs_block_unpin(file: *mut c_void);
    fn tidefs_block_lower_bytes(file: *mut c_void) -> u64;
    fn tidefs_block_page(file: *mut c_void, off: u64) -> *mut c_void;
    fn release_pages(pages: *mut *mut c_void, count: i32);
}

pub(super) fn spec() -> &'static kernel::str::CStr {
    // SAFETY: module load serializes parameter parsing before init; the C
    // parameter is NUL-terminated, static and not writable through sysfs.
    unsafe { kernel::str::CStr::from_char_ptr(tidefs_block_canonical_spec().cast()) }
}

struct Source(NonNull<c_void>);
struct PagePin(NonNull<bindings::page>);
// SAFETY: only immutable file data are read. The deny_write_access pin and
// page references live until the block queue has drained.
unsafe impl Sync for Source {}
unsafe impl Send for Source {}
unsafe impl Sync for PagePin {}
unsafe impl Send for PagePin {}
impl Drop for Source {
    fn drop(&mut self) {
        unsafe { tidefs_block_unpin(self.0.as_ptr()) }
    }
}
impl Drop for PagePin {
    fn drop(&mut self) {
        let mut page = self.0.as_ptr().cast();
        unsafe { release_pages(&mut page, 1) }
    }
}
impl Source {
    fn pin(fd: u32) -> Result<Self> {
        let p = from_err_ptr(unsafe { tidefs_block_pin(fd) })?;
        Ok(Self(NonNull::new(p).ok_or(code::EIO)?))
    }
    fn page(&self, offset: u64) -> Result<PagePin> {
        let p = from_err_ptr(unsafe { tidefs_block_page(self.0.as_ptr(), offset) })?;
        Ok(PagePin(NonNull::new(p.cast()).ok_or(code::EIO)?))
    }
}
impl PagePin {
    fn copy(&self, out: &mut Sector) -> Result<()> {
        // SAFETY: this page reference and the lower immutable inode are held;
        // PAGE_SIZE was checked before acquiring any page.
        unsafe { BorrowedPage::from_raw(self.0).read_raw(out.as_mut_ptr(), 0, out.len()) }
    }
}

pub(super) struct Canonical {
    pages: KVVec<(u64, PagePin)>,
    // Drops after the page refs, never before.
    _source: Source,
    volume: Volume,
}
fn hash(data: &[u8]) -> [u8; 32] {
    *crate::blake3::hash_sector(data).as_bytes()
}

impl Canonical {
    pub(super) fn load(fd: u32, spec: &kernel::str::CStr) -> Result<Self> {
        if kernel::page::PAGE_SIZE != FRAME_BYTES {
            return Err(code::ENOTSUPP);
        }
        let req = fs_graph::request(spec.to_bytes()).ok_or(code::EINVAL)?;
        let source = Source::pin(fd)?;
        let bytes = unsafe { tidefs_block_lower_bytes(source.0.as_ptr()) };
        let mut admission = KVVec::from_elem(0u8, FRAME_BYTES * (3 + VOLUME_SECTORS), GFP_KERNEL)?;
        let (leaf, map) = admission
            .as_mut_slice()
            .as_chunks_mut::<FRAME_BYTES>()
            .0
            .split_at_mut(3);
        let mut marks = KVVec::from_elem(None, MAX_PLACEMENTS, GFP_KERNEL)?;
        let volume = fs_graph::inspect_volume(
            bytes,
            req,
            Workspace {
                sectors: leaf.try_into().unwrap(),
                marks: marks.as_mut_slice(),
            },
            map.try_into().unwrap(),
            |off, out| {
                if off > bytes.saturating_sub(FRAME_BYTES as u64) {
                    return Err(GraphError::InvalidFrame);
                }
                source
                    .page(off)
                    .and_then(|p| p.copy(out))
                    .map_err(|_| GraphError::Io)
            },
            hash,
        )
        .map_err(|e| match e {
            GraphError::Io | GraphError::InvalidFrame => code::EIO,
            GraphError::Workspace => code::EFBIG,
            GraphError::MissingFilesystem => code::ENOENT,
            GraphError::NeedsReplay => kernel::error::Error::from_errno(-(bindings::EUCLEAN as i32)),
            GraphError::StaleRoot => kernel::error::Error::from_errno(-(bindings::ESTALE as i32)),
            _ => code::EINVAL,
        })?;
        if volume.capacity() > i64::MAX as u64 {
            return Err(code::EFBIG);
        }
        marks.sort_unstable_by_key(|e| e.map_or(u64::MAX, |p| p.offset));
        let mut pages = KVVec::new();
        let mut prev = None;
        for p in marks.iter().flatten() {
            if prev != Some(p.offset) {
                pages.push((p.offset, source.page(p.offset)?), GFP_KERNEL)?;
                prev = Some(p.offset);
            }
        }
        Ok(Self {
            pages,
            _source: source,
            volume,
        })
    }
    pub(super) fn sectors(&self) -> u64 {
        self.volume.capacity() / 512
    }
    pub(super) fn read(&self, sector: u64, out: &mut [u8]) -> Result<()> {
        let offset = sector.checked_mul(512).ok_or(code::EIO)?;
        let mut scratch = KVec::from_elem(0u8, FRAME_BYTES, GFP_ATOMIC)?;
        fs_graph::read_volume(
            self.volume,
            offset,
            out,
            scratch.as_mut_slice().try_into().unwrap(),
            |off, b| {
                let index = self
                    .pages
                    .binary_search_by_key(&off, |p| p.0)
                    .map_err(|_| GraphError::InvalidGraph)?;
                self.pages[index].1.copy(b).map_err(|_| GraphError::Io)
            },
            hash,
        )
        .map_err(|_| code::EIO)
    }
}
