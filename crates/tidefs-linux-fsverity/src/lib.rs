// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Linux fs-verity v1, SHA-256, 4096-byte blocks. No key, signature or pathname.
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

pub mod pack_move;
