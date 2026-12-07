// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Fixed V1 ioctl records for moving an ext4 verity-backed native pack.
use rustix::ioctl::{self, Setter, Updater};
use std::{fs::File, io, os::fd::AsRawFd};
#[path = "pack_move_wire.rs"]
#[allow(dead_code)] // The complementary directions are compiled by Kbuild.
mod wire;
pub use wire::Status;
pub fn status(block: &File) -> io::Result<Status> {
    let mut b = [0u8; 72];
    // SAFETY: this command writes 72 bytes. Use initialized storage even for
    // a non-TideFS device; never interpret an uninitialized output record.
    unsafe { ioctl::ioctl(block, Updater::<{ wire::STATUS }, _>::new(&mut b)) }?;
    Status::decode(&b).ok_or_else(|| io::Error::other("not a V1 native pack job status"))
}
pub fn submit(block: &File, replica: &File, instance: [u8; 16], epoch: u64) -> io::Result<()> {
    let b = wire::Request {
        instance,
        epoch,
        fd: replica.as_raw_fd() as u32,
    }
    .encode();
    // SAFETY: this command takes exactly 40 input bytes. Both FDs live until
    // the kernel has taken its own reference to the candidate file.
    unsafe { ioctl::ioctl(block, Setter::<{ wire::SUBMIT }, _>::new(b)) }?;
    Ok(())
}
