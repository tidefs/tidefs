// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One ref per authenticated ext4 fs-verity cache page. No lower I/O or
//! allocation inside the RCU read section. A worker alone drops retired pins.
use super::pack_image::{self, FRAME, HEADER_BYTES, PAYLOAD};
use core::ptr::NonNull;
use kernel::{
    bindings,
    error::{code, from_err_ptr},
    fs::file::{File, LocalFile},
    page::BorrowedPage,
    prelude::*,
    sync::aref::ARef,
};
extern "C" {
    // Linux read_cache_page(mapping,index,NULL,file); filler is always NULL.
    fn read_cache_page(
        mapping: *mut core::ffi::c_void,
        index: usize,
        filler: *const core::ffi::c_void,
        file: *mut core::ffi::c_void,
    ) -> *mut core::ffi::c_void;
    // release_pages_arg is the kernel's transparent pointer union.
    fn release_pages(pages: *mut *mut core::ffi::c_void, count: i32);
    fn __fput_sync(file: *mut core::ffi::c_void);
}
// Keep the opened inode alive in addition to its pages, even after unlink.
pub(super) struct Source(ARef<File>);
impl Source {
    pub(super) fn from_fd(fd: u32) -> Result<Self> {
        let file = LocalFile::fget(fd).map_err(|_| code::EBADF)?;
        // SAFETY: module load and the block ioctl do not use fdget_pos.
        Ok(Self(unsafe { LocalFile::assume_no_fdget_pos(file) }))
    }
    fn ptr(&self) -> *mut bindings::file {
        self.0.as_ptr()
    }
}
struct PagePin(NonNull<bindings::page>);
// SAFETY: only immutable verity-backed page contents are read through these
// pins. Local mappings are per call and never cross a thread boundary.
unsafe impl Sync for PagePin {}
unsafe impl Send for PagePin {}
impl PagePin {
    fn copy(&self, offset: usize, out: &mut [u8]) -> Result {
        // SAFETY: this owned page ref outlives the borrow; this inode cannot
        // be written/truncated and the destination is a disjoint live slice.
        unsafe { BorrowedPage::from_raw(self.0).read_raw(out.as_mut_ptr(), offset, out.len()) }
    }
}
impl Drop for PagePin {
    fn drop(&mut self) {
        let mut page = self.0.as_ptr().cast();
        // SAFETY: transfer exactly one owned normal page reference, once.
        unsafe { release_pages(&mut page, 1) };
    }
}
pub(super) struct Pages {
    rows: KVec<PagePin>,
    _src: Source,
    pub(super) ino: u64,
    pub(super) dev: u64,
    capacity: usize,
}
impl Pages {
    pub(super) fn build(src: Source, sectors: u64, id: [u8; 32]) -> Result<Self> {
        if kernel::page::PAGE_SIZE != FRAME {
            return Err(code::ENOTSUPP);
        }
        let p = src.ptr();
        // SAFETY: an opened file pins its inode, superblock, and f_mapping.
        // Only admit regular, read-only ext4 files sealed by the kernel. Once
        // S_VERITY is set these file data and i_size are immutable.
        let (mapping, size, ino, dev) = unsafe {
            let i = (*p).f_inode;
            if (*p).f_mode & 3 != 1
                || (*i).i_mode & 0o170000 != 0o100000
                || (*(*i).i_sb).s_magic != 0xef53
                || core::ptr::read_volatile(core::ptr::addr_of!((*i).i_flags)) & (1 << 16) == 0
            {
                return Err(code::EINVAL);
            }
            if (*p).f_mapping != (*i).i_mapping {
                return Err(code::EINVAL);
            }
            (
                (*p).f_mapping,
                (*i).i_size as u64,
                (*i).i_ino as u64,
                (*(*i).i_sb).s_dev as u64,
            )
        };
        let mut rows = KVec::new();
        let mut capacity = 0;
        pack_image::verify(
            sectors,
            id,
            size,
            |n, out| {
                // SAFETY: Linux fills/verifies a page for this pinned verity
                // inode. NULL filler selects its native read_folio operation.
                let ptr = from_err_ptr(unsafe {
                    read_cache_page(mapping.cast(), n, core::ptr::null(), p.cast())
                })?;
                let row = PagePin(NonNull::new(ptr.cast()).ok_or(code::EIO)?);
                row.copy(0, out)?;
                if n != 0 {
                    rows.push(row, GFP_KERNEL)?;
                }
                Ok(())
            },
            |s| {
                capacity += s.len();
                Ok(())
            },
        )?;
        Ok(Self {
            rows,
            _src: src,
            ino,
            dev,
            capacity,
        })
    }
    pub(super) fn read(&self, sector: u64, mut out: &mut [u8]) -> Result {
        let mut pos = sector
            .checked_mul(512)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(code::EINVAL)?;
        if pos
            .checked_add(out.len())
            .is_none_or(|end| end > self.capacity)
        {
            return Err(code::EINVAL);
        }
        while !out.is_empty() {
            let q = pos / PAYLOAD;
            let inside = pos % PAYLOAD;
            let n = out.len().min(PAYLOAD - inside);
            let (head, tail) = out.split_at_mut(n);
            self.rows[q].copy(HEADER_BYTES + inside, head)?;
            pos += n;
            out = tail;
        }
        Ok(())
    }
    /// Only for an admitted ext4 pack, after its last possible RCU reader.
    /// Call in process context without the job lock; final close may sleep.
    pub(super) fn release_retired(self) {
        let Self { rows, _src: Source(file), .. } = self;
        drop(rows);
        // SAFETY: transfer this one owned file reference. Unlike ARef::drop,
        // __fput_sync performs the final close inline if this is the last
        // reference. The admitted regular ext4 file has no callbacks into
        // this block device, and there is no RCU section or job lock held.
        unsafe { __fput_sync(ARef::into_raw(file).cast().as_ptr()) };
    }
    pub(super) fn same_inode(&self, other: &Self) -> bool {
        // SAFETY: both sources hold their respective file+inode references.
        unsafe { (*self._src.ptr()).f_inode == (*other._src.ptr()).f_inode }
    }
}
