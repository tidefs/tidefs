// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Nonblocking Linux open-description locks on a checked positive interval.
use std::{fs::File, io, os::fd::AsRawFd};

#[derive(Debug)]
pub enum Reservation {
    Held,
    Retry,
    After(u64),
    Blocked,
}

/// Try an exclusive lock; if busy, report the end of one overlapping lock.
/// The returned range is only a search hint, not authority to spend credit.
pub fn try_reserve(file: &File, start: u64, len: u64) -> io::Result<Reservation> {
    let max = libc::off_t::MAX as u64;
    if len == 0 || len > max.saturating_sub(start) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid lock interval"));
    }
    let mut range = libc::flock {
        l_type: libc::F_WRLCK as _,
        l_whence: libc::SEEK_SET as _,
        l_start: start as _,
        l_len: len as _,
        l_pid: 0,
    };
    match ofd(file, libc::F_OFD_SETLK, &mut range) {
        Ok(()) => return Ok(Reservation::Held),
        Err(error) if matches!(error.raw_os_error(), Some(libc::EAGAIN | libc::EACCES)) => (),
        Err(error) => return Err(error),
    }
    ofd(file, libc::F_OFD_GETLK, &mut range)?;
    if range.l_type == libc::F_UNLCK as _ {
        return Ok(Reservation::Retry);
    }
    if range.l_len > 0 && range.l_whence == libc::SEEK_SET as _ {
        if let Some(after) = range.l_start.checked_add(range.l_len)
            .and_then(|n| u64::try_from(n).ok()).filter(|&n| n > start)
        {
            return Ok(Reservation::After(after));
        }
    }
    Ok(Reservation::Blocked)
}

fn ofd(file: &File, command: libc::c_int, request: &mut libc::flock) -> io::Result<()> {
    // SAFETY: Both supported OFD operations use a live fd and an initialized
    // struct flock that lives across the call.
    if unsafe { libc::fcntl(file.as_raw_fd(), command, request as *mut libc::flock) } == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
