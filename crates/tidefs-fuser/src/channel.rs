use std::{fs::File, io, os::fd::BorrowedFd, os::unix::prelude::AsRawFd, sync::Arc};

use libc::{c_int, c_void, size_t};

use crate::reply::ReplySender;

#[cfg(target_os = "linux")]
pub(crate) enum ReceiverReady { Stop, Kernel, Completion }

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
    pub(crate) fn completion_ready(
        &self, stop: Option<BorrowedFd<'_>>, completion: BorrowedFd<'_>, prefer_kernel: bool,
    ) -> io::Result<ReceiverReady> {
        let mut fds = [stop.map_or(-1, |fd| fd.as_raw_fd()), self.0.as_raw_fd(), completion.as_raw_fd()]
            .map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        loop {
            // SAFETY: poll writes only to the stack array of live borrowed descriptors.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) } < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted { continue; }
                return Err(error);
            }
            if fds[0].revents & libc::POLLIN != 0 { return Ok(ReceiverReady::Stop); }
            if fds[0].revents != 0 { return Err(io::Error::other("FUSE stop descriptor failed")); }
            if fds[1].revents != 0 && (prefer_kernel || fds[2].revents == 0) {
                return Ok(ReceiverReady::Kernel);
            }
            if fds[2].revents != 0 { return Ok(ReceiverReady::Completion); }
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
