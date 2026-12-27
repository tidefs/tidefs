use std::{fs::File, io, os::fd::BorrowedFd, os::unix::prelude::AsRawFd, sync::Arc};

use libc::{c_int, c_void, size_t};

use crate::reply::ReplySender;
#[cfg(target_os = "linux")]
use crate::{CompletionReady, CompletionSources, MAX_COMPLETION_FDS_PER_LANE};
#[cfg(target_os = "linux")]
use std::time::Instant;

#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SessionEvent {
    Stop,
    DeviceFault,
    Kernel(Option<CompletionReady>),
    Reconsider,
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
    #[cfg(test)]
    pub(crate) fn wait_for_event(
        &self,
        stop: Option<BorrowedFd<'_>>,
        sources: CompletionSources<'_>,
    ) -> io::Result<SessionEvent> {
        self.wait_for_ingress(stop, sources, None)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn wait_for_ingress(
        &self,
        stop: Option<BorrowedFd<'_>>,
        sources: CompletionSources<'_>,
        // Independent of the filesystem's own deadline: a sibling's release
        // must never manufacture an expired completion callback.
        deferred: Option<(bool, Instant)>,
    ) -> io::Result<SessionEvent> {
        const WIDTH: usize = MAX_COMPLETION_FDS_PER_LANE;
        let mut fds = [libc::pollfd { fd: -1, events: libc::POLLIN, revents: 0 }; 3 + 2 * WIDTH];
        fds[0].fd = stop.map_or(-1, |fd| fd.as_raw_fd());
        fds[1].fd = self.0.as_raw_fd();
        // Compact just the live descriptors for poll. Keep their original slot
        // indices in a bitmap so sparse lanes don't change the callback identity.
        let base = if let Some(fd) = sources.liveness {
            fds[2].fd = fd.as_raw_fd();
            fds[2].events = 0;
            3
        } else { 2 };
        let mut len = base;
        let mut slots = 0u64;
        for (index, source) in sources.read.iter().chain(&sources.write).enumerate() {
            if let Some(fd) = source {
                fds[len].fd = fd.as_raw_fd();
                len += 1;
                slots |= 1 << index;
            }
        }
        // Leave the device registered even when not asking for POLLIN. Poll
        // still reports ERR/HUP/NVAL, and replies use the same live transport.
        // A stop fd can shut down the loop, but cannot reopen admission.
        let read_kernel = !deferred.is_some_and(|(full, _)| full)
            && !(sources.pause_input && (slots != 0 || sources.deadline.is_some()));
        if !read_kernel {
            fds[1].events = 0;
        }
        let fds = &mut fds[..len];
        loop {
            let wake = match (sources.deadline, deferred) {
                (Some(a), Some((_, b))) => Some(a.min(b)),
                (None, Some((_, b))) => Some(b),
                (original, None) => original,
            };
            let timeout = wake.map_or(-1, |deadline| {
                let left = deadline.saturating_duration_since(Instant::now());
                left.as_nanos().div_ceil(1_000_000).min(c_int::MAX as u128) as c_int
            });
            // SAFETY: the live descriptors are borrowed and poll writes only within fds.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) } < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            let stop = fds[0].revents;
            let kernel = fds[1].revents;
            if stop & libc::POLLIN != 0 {
                return Ok(SessionEvent::Stop);
            }
            if stop != 0 {
                return Err(io::Error::other("FUSE stop descriptor failed"));
            }
            // The session usually asks receive to distinguish disconnect
            // from abort; a retained receiver cannot be touched here.
            if kernel & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return Ok(SessionEvent::DeviceFault);
            }
            if sources.liveness.is_some() && fds[2].revents != 0 {
                return Ok(SessionEvent::Completion(CompletionReady {
                    disconnected: true, read: 0, write: 0, expired: false,
                }));
            }
            let kernel_readable = read_kernel && kernel & libc::POLLIN != 0;
            let mut candidates = slots;
            let mut ready = 0u64;
            for entry in &fds[base..] {
                let bit = 1u64 << candidates.trailing_zeros();
                candidates &= candidates - 1;
                if entry.revents & libc::POLLNVAL != 0 {
                    return Err(io::Error::other("FUSE completion descriptor is invalid"));
                }
                if entry.revents != 0 {
                    ready |= bit;
                }
            }
            let expired = sources.deadline.is_some_and(|deadline| Instant::now() >= deadline);
            if kernel_readable && expired {
                // Settle deadlines before any ingress. Re-poll for readiness:
                // the callback may remove or replace sources.
                return Ok(SessionEvent::Completion(CompletionReady {
                    disconnected: false, read: 0, write: 0, expired: true,
                }));
            }
            let completion = (expired || ready != 0).then_some(CompletionReady {
                disconnected: false,
                read: ready as u32,
                write: (ready >> WIDTH) as u32,
                expired,
            });
            if kernel_readable {
                return Ok(SessionEvent::Kernel(completion));
            }
            if let Some(ready) = completion {
                return Ok(SessionEvent::Completion(ready));
            }
            if deferred.is_some_and(|(_, at)| Instant::now() >= at) {
                return Ok(SessionEvent::Reconsider);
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
    fn a_sibling_reply_is_not_a_disconnect_or_a_local_completion() {
        let (device, mut kernel) = UnixStream::pair().unwrap();
        let channel = Channel::new(Arc::new(File::from(OwnedFd::from(device))));
        let (port, mut peer) = UnixStream::pair().unwrap();
        let sources = || CompletionSources {
            liveness: Some(port.as_fd()), ..Default::default()
        };
        peer.write_all(&[1]).unwrap();
        kernel.write_all(&[1]).unwrap();
        assert_eq!(channel.wait_for_ingress(None, sources(), None).unwrap(), SessionEvent::Kernel(None));
        drop(peer);
        assert_eq!(channel.wait_for_ingress(None, sources(), None).unwrap(),
            SessionEvent::Completion(CompletionReady { disconnected: true, read: 0, write: 0, expired: false }));
    }

    #[test]
    fn poll_distinguishes_completion_kernel_disconnect_and_stop() {
        let (device, mut kernel) = UnixStream::pair().unwrap();
        let (stop, mut signal_stop) = UnixStream::pair().unwrap();
        let (read, mut read_worker) = UnixStream::pair().unwrap();
        let (write, write_worker) = UnixStream::pair().unwrap();
        let channel = Channel::new(Arc::new(File::from(OwnedFd::from(device))));
        let sources = || {
            let mut sources = CompletionSources::default();
            sources.read[1] = Some(read.as_fd());
            sources.write[31] = Some(write.as_fd());
            sources
        };
        let ready = CompletionReady { disconnected: false, read: 1 << 1, write: 1 << 31, expired: false };

        read_worker.write_all(b"completion").unwrap();
        drop(write_worker);
        assert_eq!(channel.wait_for_event(Some(stop.as_fd()), sources()).unwrap(),
            SessionEvent::Completion(ready));
        kernel.write_all(b"request").unwrap();
        assert_eq!(channel.wait_for_event(None, sources()).unwrap(), SessionEvent::Kernel(Some(ready)));
        drop(kernel);
        assert_eq!(channel.wait_for_event(None, sources()).unwrap(), SessionEvent::DeviceFault);
        signal_stop.write_all(b"stop").unwrap();
        assert_eq!(channel.wait_for_event(Some(stop.as_fd()), sources()).unwrap(), SessionEvent::Stop);
    }

    #[test]
    fn poll_combines_expiration_and_completion_but_stop_wins() {
        let (device, _kernel) = UnixStream::pair().unwrap();
        let (stop, mut signal_stop) = UnixStream::pair().unwrap();
        let (write, _silent_worker) = UnixStream::pair().unwrap();
        let channel = Channel::new(Arc::new(File::from(OwnedFd::from(device))));
        let sources = || {
            let mut sources = CompletionSources { deadline: Some(Instant::now()), ..Default::default() };
            sources.write[0] = Some(write.as_fd());
            sources
        };
        assert_eq!(channel.wait_for_event(None, sources()).unwrap(),
            SessionEvent::Completion(CompletionReady { disconnected: false, read: 0, write: 0, expired: true }));
        drop(_silent_worker);
        assert_eq!(channel.wait_for_event(None, sources()).unwrap(),
            SessionEvent::Completion(CompletionReady { disconnected: false, read: 0, write: 1, expired: true }));
        signal_stop.write_all(b"stop").unwrap();
        assert_eq!(channel.wait_for_event(Some(stop.as_fd()), sources()).unwrap(), SessionEvent::Stop);
    }

    #[test]
    fn retained_receiver_masks_input_but_not_completion_or_device_fault() {
        let (device, mut kernel) = UnixStream::pair().unwrap();
        let (read, mut worker) = UnixStream::pair().unwrap();
        let channel = Channel::new(Arc::new(File::from(OwnedFd::from(device))));
        let sources = || {
            let mut sources = CompletionSources::default();
            sources.read[2] = Some(read.as_fd());
            sources
        };
        let paused = Some((true, Instant::now()));
        kernel.write_all(b"queued").unwrap();
        assert_eq!(channel.wait_for_ingress(None, sources(), paused).unwrap(), SessionEvent::Reconsider);
        worker.write_all(b"terminal").unwrap();
        assert_eq!(channel.wait_for_ingress(None, sources(), paused).unwrap(),
            SessionEvent::Completion(CompletionReady { disconnected: false, read: 1 << 2, write: 0, expired: false }));
        drop(kernel);
        assert_eq!(channel.wait_for_ingress(None, sources(), paused).unwrap(), SessionEvent::DeviceFault);
    }

}
