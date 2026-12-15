// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::{
    io::{self, Read},
    marker::PhantomData,
    mem::{MaybeUninit, size_of},
    os::fd::FromRawFd,
    rc::Rc,
};

/// Linux interrupt source for a foreground handoff or mount. Install before
/// starting workers; `Drop` restores this thread's original signal mask.
pub struct HandoffSignals {
    ready: std::fs::File,
    previous: libc::sigset_t,
    thread_bound: PhantomData<Rc<()>>,
}

impl HandoffSignals {
    pub fn new() -> io::Result<Self> {
        let mut mask = MaybeUninit::uninit();
        let mut previous = MaybeUninit::uninit();
        // SAFETY: mask and previous designate live local storage. sigemptyset
        // initializes the mask before either sigaddset or pthread_sigmask.
        unsafe {
            libc::sigemptyset(mask.as_mut_ptr());
            libc::sigaddset(mask.as_mut_ptr(), libc::SIGINT);
            libc::sigaddset(mask.as_mut_ptr(), libc::SIGTERM);
            let rc = libc::pthread_sigmask(libc::SIG_BLOCK, mask.as_ptr(), previous.as_mut_ptr());
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc));
            }
            let raw = libc::signalfd(-1, mask.as_ptr(), libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            if raw < 0 {
                let error = io::Error::last_os_error();
                libc::pthread_sigmask(libc::SIG_SETMASK, previous.as_ptr(), std::ptr::null_mut());
                return Err(error);
            }
            Ok(Self {
                ready: std::fs::File::from_raw_fd(raw),
                previous: previous.assume_init(),
                thread_bound: PhantomData,
            })
        }
    }

    pub fn fd(&self) -> &std::fs::File {
        &self.ready
    }

    /// Drain all queued stop signals before returning to ordinary delivery.
    pub fn take_pending(&self) -> io::Result<bool> {
        let mut record = [0; size_of::<libc::signalfd_siginfo>()];
        let mut interrupted = false;
        let mut ready = &self.ready;
        loop {
            match ready.read(&mut record) {
                Ok(n) if n == record.len() => interrupted = true,
                Ok(_) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(interrupted),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for HandoffSignals {
    fn drop(&mut self) {
        let _ = self.take_pending();
        // SAFETY: the previous mask was initialized by pthread_sigmask;
        // this !Send guard can only drop on the thread that saved it.
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.previous, std::ptr::null_mut());
        }
    }
}
