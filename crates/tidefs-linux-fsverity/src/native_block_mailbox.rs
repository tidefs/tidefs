// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous fd operations for the private native block mailbox. The
//! authenticated holder, not this transport, authorizes each publication.
use rustix::ioctl::{self, opcode, Getter, NoArg, Setter};
use std::{
    fs::{File, OpenOptions}, io, os::{fd::{AsFd, AsRawFd, BorrowedFd}, unix::fs::{FileTypeExt, OpenOptionsExt}},
    thread, time::{Duration, Instant},
};
const BLOCK: usize = 4096;

#[repr(C)]
pub struct Arm {
    pub pool: [u8; 16],
    pub volume: [u8; 16],
    pub grant: u64,
    pub lifetime: u64,
    pub capacity: u64,
}
#[repr(C)]
pub struct Command {
    pub lifetime: u64,
    pub seq: u64,
    pub offset: u64,
    pub kind: u32,
    pub len: u32,
    pub status: u32,
    pub pad: u32,
    pub body: [u8; BLOCK],
}
const _: () = { assert!(std::mem::size_of::<Arm>() == 56); assert!(std::mem::size_of::<Command>() == 4136); };
const ARM: ioctl::Opcode = opcode::write::<Arm>(0x7f, 0x31);
const TAKE: ioctl::Opcode = opcode::read::<Command>(0x7f, 0x32);
const PUT: ioctl::Opcode = opcode::write::<Command>(0x7f, 0x33);
const STOP: ioctl::Opcode = opcode::none(0x7f, 0x34);
const DRAIN: ioctl::Opcode = opcode::none(0x7f, 0x35);
const PUBLISH: ioctl::Opcode = opcode::none(0x7f, 0x36);
pub const READ: u32 = 1;
pub const WRITE: u32 = 2;
pub const FLUSH: u32 = 3;

pub struct Mailbox(File);
impl AsFd for Mailbox {
    fn as_fd(&self) -> BorrowedFd<'_> { self.0.as_fd() }
}
impl Mailbox {
    pub fn open() -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open("/dev/tidefs-cluster-control")?;
        if !file.metadata()?.file_type().is_char_device() {
            return Err(io::Error::other("expected native mailbox character device"));
        }
        // SAFETY: this fixed-width query initializes all bytes on success.
        match unsafe { ioctl::ioctl(&file, Getter::<TAKE, Command>::new()) } {
            Err(rustix::io::Errno::AGAIN) => Ok(Self(file)),
            _ => Err(io::Error::other("native mailbox is not unused")),
        }
    }
    pub fn arm(&self, arm: Arm) -> io::Result<()> {
        // SAFETY: fixed-width input, no pointers to nested data, synchronous.
        unsafe { ioctl::ioctl(&self.0, Setter::<ARM, _>::new(arm)) }?;
        Ok(())
    }
    pub fn take(&self) -> io::Result<Command> {
        // SAFETY: the kernel sets all fields and copies the full command or errors.
        Ok(unsafe { ioctl::ioctl(&self.0, Getter::<TAKE, Command>::new()) }?)
    }
    pub fn stage(&self, reply: Command) -> io::Result<()> {
        // SAFETY: synchronous fixed-size input. This cannot complete a request.
        unsafe { ioctl::ioctl(&self.0, Setter::<PUT, _>::new(reply)) }?;
        Ok(())
    }
    /// Attempt exactly one scalar publication. `WouldBlock` means the kernel
    /// gate was contended and nothing was published. No user pointer or wait.
    pub fn try_publish(&self, seq: u64) -> io::Result<()> {
        // SAFETY: this 64-bit ioctl accepts only a scalar. The descriptor
        // is the exclusive native mailbox opened and checked by `open`.
        let rc = unsafe { libc::ioctl(self.0.as_raw_fd(), PUBLISH as _, seq as libc::c_ulong) };
        if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
    pub fn stop(&self) -> io::Result<()> {
        // SAFETY: no data argument. Stop only serializes with the kernel copy.
        unsafe { ioctl::ioctl(&self.0, NoArg::<STOP>::new()) }?;
        Ok(())
    }
    pub fn drain(&self) -> io::Result<()> {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            // SAFETY: no data argument, called only after stop.
            match unsafe { ioctl::ioctl(&self.0, NoArg::<DRAIN>::new()) } {
                Ok(_) => return Ok(()),
                Err(rustix::io::Errno::BUSY) if Instant::now() < until => thread::sleep(Duration::from_millis(50)),
                Err(e) => return Err(e.into()),
            }
        }
    }
}
