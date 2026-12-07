// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Mount operations for the disposable ext4 probe. The namespace lives only
//! on its observer thread, and is destroyed on thread exit, including on error.
use std::{
    ffi::CString,
    fs::File,
    io,
    marker::PhantomData,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::Path,
    ptr,
    rc::Rc,
};
fn checked(rc: libc::c_int) -> io::Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
/// Proof of entering a private mount namespace; cannot move to another thread.
pub struct PrivateMounts(PhantomData<Rc<()>>);
impl PrivateMounts {
    /// Enter on a dedicated observer thread, never on a service queue thread.
    pub fn for_thread() -> io::Result<Self> {
        // SAFETY: CLONE_NEWNS affects mount and filesystem state, not the fd
        // table. Propagation flags take no source, type or data pointers.
        unsafe {
            checked(libc::unshare(libc::CLONE_NEWNS))?;
            checked(libc::mount(
                ptr::null(),
                c"/".as_ptr(),
                ptr::null(),
                libc::MS_REC | libc::MS_PRIVATE,
                ptr::null(),
            ))?;
        }
        Ok(Self(PhantomData))
    }
    /// Mount the held disk, not a path rediscovered by device number. Reopened
    /// read-only media must not replay the ext4 journal.
    pub fn mount_ext4(&self, disk: &File, dir: &Path, readonly: bool) -> io::Result<()> {
        let source = CString::new(format!("/proc/self/fd/{}", disk.as_raw_fd()))?;
        let target = CString::new(dir.as_os_str().as_bytes())?;
        let mut flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
        if readonly {
            flags |= libc::MS_RDONLY;
        }
        let opts = if readonly { c"noload" } else { c"" };
        // SAFETY: all four strings and the borrowed device fd live for the call.
        unsafe {
            checked(libc::mount(
                source.as_ptr(),
                target.as_ptr(),
                c"ext4".as_ptr(),
                flags,
                opts.as_ptr().cast(),
            ))
        }
    }
    /// Require an ordinary unmount; a lazy detach is not clean-close evidence.
    pub fn unmount(&self, dir: &Path) -> io::Result<()> {
        let target = CString::new(dir.as_os_str().as_bytes())?;
        // SAFETY: the C string outlives this call.
        unsafe { checked(libc::umount(target.as_ptr())) }
    }
}
