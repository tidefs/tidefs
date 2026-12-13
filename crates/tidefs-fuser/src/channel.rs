use std::{fs::File, io, os::unix::prelude::AsRawFd, sync::Arc};

use libc::{c_int, c_void, size_t};

use crate::reply::ReplySender;
#[cfg(target_os = "linux")]
use crate::{CompletionReady, CompletionSources};

#[cfg(target_os = "linux")]
pub(crate) enum SessionEvent {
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

    #[cfg(target_os = "linux")]
    pub(crate) fn wait_for_event(
        &self,
        sources: CompletionSources<'_>,
        prefer_kernel: bool,
        deadline: Option<std::time::Instant>,
    ) -> io::Result<SessionEvent> {
        let fd = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let mut fds = [
            fd(self.0.as_raw_fd()),
            fd(sources.read.map_or(-1, |read| read.as_raw_fd())),
            fd(sources.write.map_or(-1, |write| write.as_raw_fd())),
            fd(sources.prepare.map_or(-1, |prepare| prepare.as_raw_fd())),
        ];
        loop {
            let timeout = deadline.map_or(-1, |deadline| {
                deadline.saturating_duration_since(std::time::Instant::now())
                    .as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32
            });
            // SAFETY: the borrowed descriptors outlive this call, and
            // poll writes only within the stack array.
            let events = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
            if events < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            // Let the existing receive path handle kernel disconnects.
            if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return Ok(SessionEvent::Kernel);
            }
            if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
                return Ok(SessionEvent::Completion(CompletionReady { read: false, write: false, prepare: false }));
            }
            let ready = CompletionReady {
                read: fds[1].revents != 0,
                write: fds[2].revents != 0,
                prepare: fds[3].revents != 0,
            };
            if (ready.read || ready.write || ready.prepare) && !(prefer_kernel && fds[0].revents != 0) {
                return Ok(SessionEvent::Completion(ready));
            }
            if fds[0].revents != 0 {
                return Ok(SessionEvent::Kernel);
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::net::UnixStream;

    #[test]
    fn wait_for_event_preserves_both_lanes_and_kernel_preference() {
        let (device, mut kernel) = UnixStream::pair().unwrap();
        let (read, mut read_worker) = UnixStream::pair().unwrap();
        let (write, write_worker) = UnixStream::pair().unwrap();
        let (prepare, mut prepare_worker) = UnixStream::pair().unwrap();
        let channel = Channel::new(Arc::new(File::from(OwnedFd::from(device))));
        let sources = || CompletionSources {
            read: Some(read.as_fd()),
            write: Some(write.as_fd()),
            prepare: Some(prepare.as_fd()),
        };
        kernel.write_all(b"request").unwrap();
        read_worker.write_all(b"completion").unwrap();
        drop(write_worker);
        prepare_worker.write_all(b"prepared").unwrap();

        // The write worker's disconnect is terminal readiness, not absence.
        assert!(matches!(
            channel.wait_for_event(sources(), false, None).unwrap(),
            SessionEvent::Completion(CompletionReady { read: true, write: true, prepare: true })
        ));
        assert!(matches!(channel.wait_for_event(sources(), true, None).unwrap(), SessionEvent::Kernel));

        drop(kernel);
        // Kernel teardown takes precedence even with ready completions.
        assert!(matches!(channel.wait_for_event(sources(), false, None).unwrap(), SessionEvent::Kernel));
    }
}
