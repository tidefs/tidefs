// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Narrow Linux file-descriptor operations for immutable packs and native
//! block administration. fs-verity uses v1 SHA-256 with 4096-byte blocks.
#![cfg(target_os = "linux")]
use rustix::{
    fs::{statx, AtFlags, StatxAttributes, StatxFlags},
    ioctl::{self, opcode, Setter},
};
use std::{fs::File, io};

// Linux UAPI fsverity.h: first four u32s followed by 112 zero bytes,
// including the null salt/signature pointers and reserved fields.
#[repr(C)]
struct Enable {
    version: u32,
    algorithm: u32,
    block_size: u32,
    salt_size: u32,
    rest: [u64; 14],
}
const _: () = assert!(std::mem::size_of::<Enable>() == 128);
pub fn enable(file: &File) -> io::Result<()> {
    const ENABLE: ioctl::Opcode = opcode::write::<Enable>(b'f', 133);
    let args = Enable {
        version: 1,
        algorithm: 1,
        block_size: 4096,
        salt_size: 0,
        rest: [0; 14],
    };
    // SAFETY: this _IOW opcode copies exactly the fully initialized UAPI
    // record in. It contains no user pointers to dereference and no output.
    unsafe { ioctl::ioctl(file, Setter::<ENABLE, _>::new(args)) }?;
    Ok(())
}
/// Inspect the opened inode, not the current contents of a directory entry.
pub fn enforced(file: &File) -> io::Result<bool> {
    let st = statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::BASIC_STATS)?;
    Ok(st.stx_attributes_mask.contains(StatxAttributes::VERITY)
        && st.stx_attributes.contains(StatxAttributes::VERITY))
}

/// Fold a quiesced native replayable block writer. The descriptor must be
/// the verified native device, opened for writing and exclusively claimed.
pub fn native_checkpoint(block: &File) -> io::Result<()> {
    const CHECKPOINT: ioctl::Opcode = opcode::none(0x7f, 0x22);
    // SAFETY: this command has no pointer argument or output. The native
    // driver validates the descriptor mode and caller privilege.
    unsafe { ioctl::ioctl(block, ioctl::NoArg::<CHECKPOINT>::new()) }?;
    Ok(())
}

/// Read the project and project-inheritance flag on an opened Linux inode.
pub fn project_identity(file: &File) -> io::Result<(u32, bool)> {
    // Linux UAPI struct fsxattr: five u32 fields and eight padding bytes.
    #[repr(C)]
    struct Attributes {
        flags: u32,
        extent_size: u32,
        extents: u32,
        project: u32,
        cow_extent_size: u32,
        padding: [u8; 8],
    }
    const GET: ioctl::Opcode = opcode::read::<Attributes>(b'X', 31);
    const _: () = assert!(std::mem::size_of::<Attributes>() == 28);
    const PROJECT_INHERIT: u32 = 0x200;
    // SAFETY: FS_IOC_FSGETXATTR fills this fsxattr on success. Its fields
    // accept every bit pattern and contain no user pointers.
    let attrs = unsafe { ioctl::ioctl(file, ioctl::Getter::<GET, Attributes>::new()) }?;
    Ok((attrs.project, attrs.flags & PROJECT_INHERIT != 0))
}

pub mod pack_move;
pub mod quota;

/// Private read-only mapping of an exactly sized, permanently sealed file.
pub struct SealedReadMap {
    base: std::ptr::NonNull<u8>,
    len: usize,
}

// SAFETY: the mapping is process-wide and immutable. Moving its sole owner
// does not invalidate it or permit unmapping while a slice is borrowed.
unsafe impl Send for SealedReadMap {}

impl SealedReadMap {
    pub fn new(file: &File, len: usize) -> io::Result<Self> {
        use rustix::fs::{fcntl_get_seals, SealFlags};
        let immutable = SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL;
        if len == 0 || len > isize::MAX as usize
            || !fcntl_get_seals(file)?.contains(immutable) || file.metadata()?.len() != len as u64
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "mapping needs an exact sealed file"));
        }
        use std::os::fd::AsRawFd;
        // SAFETY: no address is requested. The kernel permanently seals the
        // backing bytes and length before mmap. A private read-only mapping
        // remains valid until Drop, including after the fd closes.
        let base = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, file.as_raw_fd(), 0)
        };
        if base == libc::MAP_FAILED { return Err(io::Error::last_os_error()); }
        let Some(base) = std::ptr::NonNull::new(base.cast()) else {
            // SAFETY: this is the just-created mapping at address zero.
            unsafe { libc::munmap(base, len) };
            return Err(io::Error::other("kernel returned a null mapping"));
        };
        Ok(Self { base, len })
    }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: new validated length and immutability before mapping. The
        // slice borrows the owner and cannot outlive or resize the mapping.
        unsafe { std::slice::from_raw_parts(self.base.as_ptr(), self.len) }
    }
}

impl Drop for SealedReadMap {
    fn drop(&mut self) {
        // SAFETY: this owner holds the sole unmap right, and no slice borrows it.
        unsafe { libc::munmap(self.base.as_ptr().cast(), self.len) };
    }
}
