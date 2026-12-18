use std::{fs::File, io, os::fd::BorrowedFd, os::unix::prelude::AsRawFd, sync::Arc};

use libc::{c_int, c_void, size_t};

use crate::reply::ReplySender;
#[cfg(target_os = "linux")]
use crate::{CompletionReady, CompletionSources};
#[cfg(target_os = "linux")]
use std::time::Instant;

#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SessionEvent {
    Stop,
    Kernel,
    Completion(CompletionReady),
}

/// A raw communication channel to the FUSE kernel driver
#[derive(Debug)]
pub struct Channel(Arc<File>);

impl Channel {
    /// Create a new communication channel to the kernel driver by mounting the
    /// given path. The kernel driver will delegate filesystem operations of
    /// the given path to the channel.
    pub(crate) fn new(device: Arc<File>) -> Self {
        Self(device)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn set_nonblocking(&self) -> io::Result<()> {
        let fd = self.0.as_raw_fd();
        // SAFETY: the channel keeps fd open; F_GETFL takes no third argument.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        // SAFETY: F_SETFL takes an integer status flag mask for the live fd.
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Wait for input, giving the stop descriptor priority over a new request.
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn request_ready(&self, stop: BorrowedFd<'_>) -> io::Result<bool> {
        let mut fds = [stop.as_raw_fd(), self.0.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        loop {
            // SAFETY: poll writes only the two pollfd records in this array.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) } < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if fds[0].revents & libc::POLLIN != 0 {
                return Ok(false);
            }
            if fds[0].revents != 0 {
                return Err(io::Error::other("FUSE stop descriptor failed"));
            }
            if fds[1].revents != 0 {
                // Let the normal receive path interpret disconnect or abort.
                return Ok(true);
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn wait_for_event(
        &self,
        stop: Option<BorrowedFd<'_>>,
        sources: CompletionSources<'_>,
        prefer_kernel: bool,
        receive_kernel: bool,
    ) -> io::Result<SessionEvent> {
        let mut fds = [stop.map(|fd| fd.as_raw_fd()).unwrap_or(-1), self.0.as_raw_fd(),
            sources.reads[0].map(|fd| fd.as_raw_fd()).unwrap_or(-1),
            sources.reads[1].map(|fd| fd.as_raw_fd()).unwrap_or(-1),
            sources.write.map(|fd| fd.as_raw_fd()).unwrap_or(-1),
            sources.body.map(|fd| fd.as_raw_fd()).unwrap_or(-1)]
            .map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        if !receive_kernel {
            // Honor hangup/error, but leave ordinary frames in the kernel
            // until the suspended owner can consume one from the FIFO.
            fds[1].events = 0;
        }
        loop {
            let timeout = sources.deadline.map_or(-1, |deadline| {
                // Round up without moving the absolute deadline. Linux poll
                // uses milliseconds and can be interrupted before it expires.
                let remaining = deadline.saturating_duration_since(Instant::now());
                remaining.as_nanos().div_ceil(1_000_000).min(c_int::MAX as u128) as c_int
            });
            // SAFETY: the live descriptors are borrowed and poll writes only within fds.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) } < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            let [stop, kernel, first_read, second_read, write, body] = fds.map(|fd| fd.revents);
            if stop & libc::POLLIN != 0 {
                return Ok(SessionEvent::Stop);
            }
            if stop != 0 {
                return Err(io::Error::other("FUSE stop descriptor failed"));
            }
            // Only the existing receive path interprets kernel disconnect or abort.
            if kernel & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return Ok(SessionEvent::Kernel);
            }
            if (first_read | second_read | write | body) & libc::POLLNVAL != 0 {
                return Err(io::Error::other("FUSE completion descriptor is invalid"));
            }
            let expired = sources.deadline.is_some_and(|deadline| Instant::now() >= deadline);
            if (expired || (first_read | second_read | write | body) != 0) && !(kernel != 0 && prefer_kernel) {
                return Ok(SessionEvent::Completion(CompletionReady {
                    reads: [first_read != 0, second_read != 0],
                    write: write != 0,
                    body: body != 0,
                    expired,
                }));
            }
            if kernel != 0 {
                return Ok(SessionEvent::Kernel);
            }
        }
    }

    #[cfg(all(target_os = "linux", any(test, feature = "test-receive-gate")))]
    pub(crate) fn test_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        std::os::fd::AsFd::as_fd(&*self.0)
    }

    /// Receives data up to the capacity of the given buffer (can block).
    pub fn receive(&self, buffer: &mut [u8]) -> io::Result<usize> {
        // SAFETY: read(2) is safe because the buffer pointer and length are
        // properly derived from a live &mut [u8]; the fd refers to the open
        // FUSE device file opened during mount, kept alive by self.0.
        let rc = unsafe {
            libc::read(
                self.0.as_raw_fd(),
                buffer.as_ptr() as *mut c_void,
                buffer.len() as size_t,
            )
        };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(rc as usize)
        }
    }

    /// Returns a sender object for this channel. The sender object can be
    /// used to send to the channel. Multiple sender objects can be used
    /// and they can safely be sent to other threads.
    pub fn sender(&self) -> ChannelSender {
        // Since write/writev syscalls are threadsafe, we can simply create
        // a sender by using the same file and use it in other threads.
        ChannelSender(self.0.clone())
    }
}

#[derive(Clone, Debug)]
pub struct ChannelSender(Arc<File>);

impl ReplySender for ChannelSender {
    fn send(&self, bufs: &[io::IoSlice<'_>]) -> io::Result<()> {
        // SAFETY: writev(2) is safe because IoSlice is ABI-compatible with
        // iovec (same layout), the slice pointer and length are correctly
        // derived from a live &[IoSlice], and the fd is the open FUSE device.
        let rc = unsafe {
            libc::writev(
                self.0.as_raw_fd(),
                bufs.as_ptr() as *const libc::iovec,
                bufs.len() as c_int,
            )
        };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            debug_assert_eq!(bufs.iter().map(|b| b.len()).sum::<usize>(), rc as usize);
            Ok(())
        }
    }
}


#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::net::UnixStream;

    #[test]
    fn poll_distinguishes_completion_kernel_disconnect_and_stop() {
        let (device, mut kernel) = UnixStream::pair().unwrap();
        let (stop, mut signal_stop) = UnixStream::pair().unwrap();
        let (read, mut read_worker) = UnixStream::pair().unwrap();
        let (write, write_worker) = UnixStream::pair().unwrap();
        let channel = Channel::new(Arc::new(File::from(OwnedFd::from(device))));
        let sources = || CompletionSources { reads: [Some(read.as_fd()), None], write: Some(write.as_fd()), body: None, deadline: None };
        let ready = SessionEvent::Completion(CompletionReady { reads: [true, false], write: true, body: false, expired: false });

        read_worker.write_all(b"completion").unwrap();
        drop(write_worker);
        assert_eq!(channel.wait_for_event(Some(stop.as_fd()), sources(), true, true).unwrap(), ready);
        kernel.write_all(b"request").unwrap();
        assert_eq!(channel.wait_for_event(None, sources(), false, true).unwrap(), ready);
        assert_eq!(channel.wait_for_event(None, sources(), true, true).unwrap(), SessionEvent::Kernel);
        drop(kernel);
        assert_eq!(channel.wait_for_event(None, sources(), false, true).unwrap(), SessionEvent::Kernel);
        signal_stop.write_all(b"stop").unwrap();
        assert_eq!(channel.wait_for_event(Some(stop.as_fd()), sources(), false, true).unwrap(), SessionEvent::Stop);
    }

    #[test]
    fn poll_combines_expiration_and_completion_but_stop_wins() {
        let (device, _kernel) = UnixStream::pair().unwrap();
        let (stop, mut signal_stop) = UnixStream::pair().unwrap();
        let (write, _silent_worker) = UnixStream::pair().unwrap();
        let channel = Channel::new(Arc::new(File::from(OwnedFd::from(device))));
        let sources = || CompletionSources {
            write: Some(write.as_fd()),
            body: None,
            deadline: Some(Instant::now()),
            ..CompletionSources::default()
        };
        assert_eq!(channel.wait_for_event(None, sources(), false, true).unwrap(),
            SessionEvent::Completion(CompletionReady { reads: [false, false], write: false, body: false, expired: true }));
        drop(_silent_worker);
        assert_eq!(channel.wait_for_event(None, sources(), false, true).unwrap(),
            SessionEvent::Completion(CompletionReady { reads: [false, false], write: true, body: false, expired: true }));
        signal_stop.write_all(b"stop").unwrap();
        assert_eq!(channel.wait_for_event(Some(stop.as_fd()), sources(), false, true).unwrap(), SessionEvent::Stop);
    }

}
