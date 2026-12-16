// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;

use io_uring::{opcode, squeue, types};

// Not in either ublk tag command's user_data namespace.
const QUEUE_WAKE: u64 = u64::MAX;

pub(crate) const fn is_queue_wake(user_data: u64) -> bool {
    user_data == QUEUE_WAKE
}

/// Private doorbell for the serving queue. The request and stop outcome
/// travel separately; a notification conveys neither authority nor success.
#[derive(Clone)]
pub struct QueueWaker(Arc<OwnedFd>);

impl QueueWaker {
    /// Make a private Linux eventfd. The caller can keep its timed wait if
    /// creation fails.
    pub fn new() -> io::Result<Self> {
        // SAFETY: eventfd returns a new descriptor or a negative errno result.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: this successful eventfd is uniquely owned here.
        Ok(Self(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) })))
    }

    /// Ring after publishing a control change. A full counter is already
    /// readable; the timed wait covers other errors.
    pub fn notify(&self) {
        let bytes = 1u64.to_ne_bytes();
        loop {
            // SAFETY: the live fd and the eight input bytes cover the syscall.
            let n = unsafe { libc::write(self.0.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
            if n >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return;
            }
        }
    }

    fn entry(&self) -> squeue::Entry128 {
        opcode::PollAdd::new(types::Fd(self.0.as_raw_fd()), libc::POLLIN as u32)
            .build()
            .user_data(QUEUE_WAKE)
            .into()
    }

    fn clear(&self) -> io::Result<()> {
        let mut bytes = [0u8; 8];
        loop {
            // SAFETY: the live fd and the eight output bytes cover the syscall.
            let n =
                unsafe { libc::read(self.0.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
            if n >= 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => return Ok(()),
                _ => return Err(error),
            }
        }
    }
}

/// Valid for one data ring. Only the serving thread arms or reaps the poll.
pub struct QueueWakePoll {
    waker: QueueWaker,
    armed: bool,
    enabled: bool,
}

impl QueueWakePoll {
    /// Begin with no armed poll. The descriptor outlives all uses of its SQE.
    pub fn new(waker: &QueueWaker) -> Self {
        Self {
            waker: waker.clone(),
            armed: false,
            enabled: true,
        }
    }

    /// Submit at most one one-shot poll, together with the next queue wait.
    pub fn arm(&mut self, runtime: &mut super::UblkDataQueueRuntime) {
        if self.enabled && !self.armed {
            // SAFETY: the fd stays open while the serving thread submits;
            // the kernel holds its own file reference once submitted.
            self.armed =
                unsafe { runtime.ring_mut().submission().push(&self.waker.entry()) }.is_ok();
        }
    }

    /// Consume our CQE, not a Linux block I/O slot. The next serving iteration
    /// must check its control sources before rearming.
    pub fn handle(&mut self, user_data: u64, result: i32) -> bool {
        if !is_queue_wake(user_data) {
            return false;
        }
        self.armed = false;
        self.enabled = result >= 0 && self.waker.clear().is_ok();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prearm_notifications_coalesce_without_retiring_a_tag() {
        use crate::target_reset_guard::{InFlightCounter, TargetResetGuard};
        use std::time::Duration;

        let mut ring = io_uring::IoUring::<squeue::Entry128, io_uring::cqueue::Entry>::builder()
            .build(8)
            .expect("io_uring setup");
        let wake = QueueWaker::new().unwrap();
        let counter = InFlightCounter::new();
        assert!(!crate::is_fetch_req_user_data(QUEUE_WAKE));
        assert!(!crate::is_commit_and_fetch_user_data(QUEUE_WAKE));
        wake.notify();
        wake.notify();
        // Both entries reference live descriptors or no data at all.
        unsafe {
            ring.submission().push(&wake.entry()).unwrap();
            ring.submission()
                .push(&opcode::Nop::new().build().user_data(7).into())
                .unwrap();
        }
        counter.increment();
        let time = types::Timespec::from(Duration::from_secs(2));
        let args = types::SubmitArgs::new().timespec(&time);
        ring.submitter().submit_with_args(2, &args).unwrap();
        assert_eq!(ring.completion().len(), 2);
        TargetResetGuard::new(&mut ring, &counter, Duration::ZERO).drain();
        assert_eq!(counter.load(), 0);
        assert!(ring.completion().is_empty());
        wake.clear().unwrap();
        assert_eq!(ring.completion().len(), 0);
    }
}
