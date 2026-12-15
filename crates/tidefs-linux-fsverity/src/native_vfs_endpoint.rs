// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous fd protocol for the private quorum filesystem endpoint.
use rustix::ioctl::{self, Getter, NoArg, Setter, opcode};
use std::{
    fs::{File, OpenOptions},
    io,
    mem::size_of,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::fs::{FileTypeExt, OpenOptionsExt},
    },
};

pub const WIRE_BYTES: usize = 4096;
pub const BARRIER: u32 = 1;
pub const LOOKUP: u32 = 2;
pub const INODE: u32 = 3;
pub const READ: u32 = 4;
pub const RENAME: u32 = 5;
pub const DIRECTORY: u32 = 6;

#[repr(C)]
pub struct Arm {
    pub pool: [u8; 16],
    pub dataset: [u8; 16],
    pub holder: [u8; 16],
    pub root: [u8; 32],
    pub grant: u64,
    pub incarnation: u64,
    pub applied: u64,
}
#[repr(C)]
pub struct Message {
    pub incarnation: u64,
    pub ticket: u64,
    pub inode: u64,
    pub offset: u64,
    pub operation: u32,
    pub count: u32,
    pub bytes: u32,
    pub status: u32,
    pub found: u64,
    pub size: u32,
    pub links: u32,
    pub data: [u8; WIRE_BYTES],
}
const _: () = assert!(size_of::<Arm>() == 104 && size_of::<Message>() == 4160);

const ARM: ioctl::Opcode = opcode::write::<Arm>(0x7f, 0x41);
const TAKE: ioctl::Opcode = opcode::read::<Message>(0x7f, 0x42);
const STAGE: ioctl::Opcode = opcode::write::<Message>(0x7f, 0x43);
const PUBLISH: ioctl::Opcode = opcode::none(0x7f, 0x44);
const STOP: ioctl::Opcode = opcode::none(0x7f, 0x45);
const DRAIN: ioctl::Opcode = opcode::none(0x7f, 0x46);

pub struct Endpoint(File);
impl AsFd for Endpoint {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl Endpoint {
    pub fn open() -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open("/dev/tidefs-vfs-quorum")?;
        if !file.metadata()?.file_type().is_char_device() {
            return Err(io::Error::other(
                "expected native VFS control character device",
            ));
        }
        let ep = Self(file);
        // A newly opened endpoint must have no pending slot.
        match ep.take() {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(ep),
            _ => Err(io::Error::other(
                "expected unused native VFS control endpoint",
            )),
        }
    }
    pub fn arm(&self, arm: Arm) -> io::Result<()> {
        // SAFETY: the module's fixed-size synchronized setter consumes an Arm.
        unsafe { ioctl::ioctl(&self.0, Setter::<ARM, _>::new(arm)) }?;
        Ok(())
    }
    pub fn take(&self) -> io::Result<Message> {
        // SAFETY: success initializes the whole integer/byte structure.
        Ok(unsafe { ioctl::ioctl(&self.0, Getter::<TAKE, Message>::new()) }?)
    }
    pub fn stage(&self, msg: Message) -> io::Result<()> {
        // SAFETY: the module copies exactly one Message synchronously.
        unsafe { ioctl::ioctl(&self.0, Setter::<STAGE, _>::new(msg)) }?;
        Ok(())
    }
    pub fn try_publish(&self, ticket: u64) -> io::Result<()> {
        // SAFETY: the private 64-bit ioctl accepts only a scalar.
        let rc = unsafe { libc::ioctl(self.0.as_raw_fd(), PUBLISH as _, ticket as libc::c_ulong) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    pub fn stop(&self) -> io::Result<()> {
        // SAFETY: the private command takes no data.
        unsafe { ioctl::ioctl(&self.0, NoArg::<STOP>::new()) }?;
        Ok(())
    }
    pub fn drained(&self) -> io::Result<()> {
        // SAFETY: the private command takes no data.
        unsafe { ioctl::ioctl(&self.0, NoArg::<DRAIN>::new()) }?;
        Ok(())
    }
}
