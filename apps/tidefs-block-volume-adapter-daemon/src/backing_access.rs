// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};

pub(crate) enum Failure {
    Flags(io::Error),
    ReadOnly,
    AppendPosition,
}
impl From<Failure> for io::Error {
    fn from(f: Failure) -> Self {
        match f {
            Failure::Flags(e) => e,
            Failure::ReadOnly => io::Error::from_raw_os_error(libc::EBADF),
            Failure::AppendPosition => io::Error::from_raw_os_error(libc::EINVAL),
        }
    }
}

#[allow(unsafe_code)]
pub(crate) fn check(fd: BorrowedFd<'_>, positioned: bool) -> Result<(), Failure> {
    // SAFETY: F_GETFL takes only the borrowed fd and reads its current flags.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(Failure::Flags(io::Error::last_os_error()));
    }
    crate::backing_write_check::check(
        matches!(flags & libc::O_ACCMODE, libc::O_WRONLY | libc::O_RDWR),
        flags & libc::O_APPEND != 0,
        positioned,
    )
}
