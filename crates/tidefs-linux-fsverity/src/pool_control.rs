// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous requests to the native POSIX module's control device.
use rustix::ioctl::{self, opcode, Setter};
use std::{fs::File, io, os::fd::AsRawFd};

#[repr(C)]
struct Request {
    member: i32,
    reserved: u32,
    name: [u8; 64],
}
const _: () = assert!(std::mem::size_of::<Request>() == 72);
const IMPORT_RO: ioctl::Opcode = opcode::write::<Request>(b'T', 0x70);
const IMPORT_RW: ioctl::Opcode = opcode::write::<Request>(b'T', 0x72);
const EXPORT: ioctl::Opcode = opcode::write::<Request>(b'T', 0x71);

fn control(pool: &str, member: Option<(&File, bool)>) -> io::Result<()> {
    let mut request = Request {
        member: -1,
        reserved: 0,
        name: [0; 64],
    };
    if pool.len() >= request.name.len() || pool.is_empty() || pool.contains(['/', '\0']) {
        return Err(io::Error::other("invalid Pool name"));
    }
    request.name[..pool.len()].copy_from_slice(pool.as_bytes());
    let ctl = File::open("/dev/tidefs-pool-control")?;
    // SAFETY: the two _IOW operations take a fully initialized, fixed-size
    // input with no user pointers or output. The borrowed member stays live
    // until the ioctl has completed its own descriptor lookup and admission.
    unsafe {
        if let Some((file, writable)) = member {
            request.member = file.as_raw_fd();
            if writable {
                ioctl::ioctl(&ctl, Setter::<IMPORT_RW, _>::new(request))?;
            } else {
                ioctl::ioctl(&ctl, Setter::<IMPORT_RO, _>::new(request))?;
            }
        } else {
            ioctl::ioctl(&ctl, Setter::<EXPORT, _>::new(request))?;
        }
    }
    Ok(())
}

/// Claim one member until explicit export. The module checks the
/// descriptor, device identity, admission state and caller privilege.
pub fn import(pool: &str, member: &File, writable: bool) -> io::Result<()> {
    control(pool, Some((member, writable)))
}

/// Release a previously imported kernel Pool if no native mounts remain.
pub fn export(pool: &str) -> io::Result<()> {
    control(pool, None)
}
