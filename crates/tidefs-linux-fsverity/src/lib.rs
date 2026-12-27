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
    if !st.stx_attributes.contains(StatxAttributes::VERITY) {
        return Ok(false);
    }
    if st.stx_attributes_mask.contains(StatxAttributes::VERITY) {
        return Ok(true);
    }

    // Btrfs can mark a sealed inode without advertising the attribute in
    // the mask. Ask the same inode for its fs-verity digest rather than
    // trusting an unadvertised bit. The caller still verifies exact bytes.
    #[repr(C)]
    struct Digest {
        algorithm: u16,
        size: u16,
        digest: [u8; 64],
    }
    const MEASURE: ioctl::Opcode = opcode::read_write::<[u16; 2]>(b'f', 134);
    let mut args = Digest { algorithm: 0, size: 64, digest: [0; 64] };
    // SAFETY: the opcode encodes the four-byte flexible-array header.
    // The ioctl copies at most `size` bytes into its 64-byte trailing array.
    match unsafe { ioctl::ioctl(file, ioctl::Updater::<MEASURE, _>::new(&mut args)) } {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::NODATA) => Ok(false),
        Err(error) => Err(error.into()),
    }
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

pub mod host_buffer;
pub mod pack_move;
pub mod quota;
pub mod pool_control;

#[cfg(all(target_endian = "little", target_pointer_width = "64"))]
pub mod native_block_mailbox;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub mod native_vfs_endpoint;
