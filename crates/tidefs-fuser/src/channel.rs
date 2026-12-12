use std::{fs::File, io, os::unix::prelude::AsRawFd, sync::Arc};

use libc::{c_int, c_void, size_t};

use crate::reply::ReplySender;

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

    #[cfg(target_os = "linux")]
    pub(crate) fn wait_for_kernel(
        &self,
        completions: [Option<std::os::fd::BorrowedFd<'_>>; 5],
        prefer_kernel: bool,
        accept_kernel: bool,
        deadline: Option<std::time::Instant>,
    ) -> io::Result<bool> {
        let mut fds = [
            libc::pollfd { fd: self.0.as_raw_fd(), events: if accept_kernel { libc::POLLIN } else { 0 }, revents: 0 },
            read_completion_fd(completions[0]), read_completion_fd(completions[1]), read_completion_fd(completions[2]),
            read_completion_fd(completions[3]), read_completion_fd(completions[4]),
        ];
        loop {
            // SAFETY: poll writes only within this array. The channel and the
            // borrowed completion descriptor both outlive the call.
            let timeout = deadline.map_or(-1, |deadline| {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                left.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32
            });
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
            if rc == 0 { return Ok(false); }
            if rc > 0 {
                // Let receive report the kernel's actual teardown errno
                // before completing any operation on a dead connection.
                let closed = fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0;
                if closed { return Ok(true); }
                if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
                    return Ok(false);
                }
                let completion_ready = fds[1..].iter().any(|entry| entry.revents != 0);
                return Ok(!completion_ready || (fds[0].revents != 0 && prefer_kernel));
            }
            if rc < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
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

#[cfg(target_os = "linux")]
fn read_completion_fd(fd: Option<std::os::fd::BorrowedFd<'_>>) -> libc::pollfd {
    libc::pollfd { fd: fd.map_or(-1, |fd| fd.as_raw_fd()), events: libc::POLLIN, revents: 0 }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::net::UnixStream;

    #[test]
    fn ready_completion_yields_to_kernel_once() {
        let (kernel, mut request) = UnixStream::pair().unwrap();
        let (completion, mut provider) = UnixStream::pair().unwrap();
        let channel = Channel::new(Arc::new(File::from(OwnedFd::from(kernel))));
        provider.write_all(b"d").unwrap();
        assert!(!channel.wait_for_kernel([Some(completion.as_fd()), None, None], true, true, None).unwrap());
        request.write_all(b"k").unwrap();
        assert!(channel.wait_for_kernel([Some(completion.as_fd()), None, None], true, true, None).unwrap());
        assert!(!channel.wait_for_kernel([None, Some(completion.as_fd()), None], false, true, None).unwrap());
    }

    #[test]
    fn later_read_completion_does_not_wait_for_the_first() {
        let (kernel, _request) = UnixStream::pair().unwrap();
        let (first, _first_provider) = UnixStream::pair().unwrap();
        let (second, mut second_provider) = UnixStream::pair().unwrap();
        let channel = Channel::new(Arc::new(File::from(OwnedFd::from(kernel))));
        second_provider.write_all(b"d").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        assert!(!channel.wait_for_kernel([None, Some(first.as_fd()), Some(second.as_fd())],
            true, true, Some(deadline)).unwrap());
        assert!(std::time::Instant::now() < deadline);
    }

    #[test]
    fn kernel_disconnect_preempts_ready_completion() {
        let (kernel, request) = UnixStream::pair().unwrap();
        let (completion, mut provider) = UnixStream::pair().unwrap();
        let channel = Channel::new(Arc::new(File::from(OwnedFd::from(kernel))));
        provider.write_all(b"d").unwrap();
        drop(request);
        assert!(channel.wait_for_kernel([None, Some(completion.as_fd()), None], false, true, None).unwrap());
        assert_eq!(channel.receive(&mut [0; 1]).unwrap(), 0);
    }
}
