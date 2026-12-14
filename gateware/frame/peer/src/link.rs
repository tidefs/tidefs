// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Dedicated, already provisioned Ethernet frame descriptor and separate
//! local management channel. Never interpret a frame as a control message.
use super::{io, MAX_FRAME};
use rustix::event::{poll, PollFd, PollFlags};
use rustix::io::{read, write, Errno};
use std::os::fd::BorrowedFd;

/// The manager reserves both descriptors for this owner. The first carries
/// whole frames (e.g. IFF_TAP | IFF_NO_PI without vnet headers). The second
/// is a private stream; write a single D only after draining the function.
pub struct Link<'a> {
    pub ethernet: BorrowedFd<'a>,
    pub manager: BorrowedFd<'a>,
}

impl Link<'_> {
    /// A frame must be written atomically. Never turn a short write into
    /// two packets. In particular a failed send after a mutation is fatal.
    pub fn send(&self, bytes: &[u8]) -> io::Result<()> {
        if write(self.ethernet, bytes)? != bytes.len() {
            return Err(io::Error::other("short Ethernet write"));
        }
        Ok(())
    }

    /// Only for a frame socket. Do not block while the holder gate is held.
    pub fn send_now(&self, bytes: &[u8]) -> io::Result<()> {
        use rustix::net::{send, SendFlags};
        if send(self.ethernet, bytes, SendFlags::DONTWAIT | SendFlags::NOSIGNAL)? != bytes.len() {
            return Err(io::Error::other("short Ethernet write"));
        }
        Ok(())
    }

    /// One owner may poll two independent links without transferring Pool
    /// custody. A stopped port is no longer allowed to dispatch packets.
    #[cfg(feature = "named-pool")]
    pub(crate) fn serve_pair(
        links: [&Self; 2],
        mut receive: impl FnMut(usize, Option<&[u8]>) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut active = [true; 2];
        let mut frame = [0; MAX_FRAME + 1];
        while active.iter().any(|&running| running) {
            let mut fds = Vec::with_capacity(4);
            let live = active;
            for i in 0..2 {
                if live[i] {
                    fds.push(PollFd::new(&links[i].manager, PollFlags::IN));
                    fds.push(PollFd::new(&links[i].ethernet, PollFlags::IN));
                }
            }
            match poll(&mut fds, None) {
                Ok(_) => (),
                Err(Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
            for (i, pair) in (0..2).filter(|&i| live[i]).zip(fds.chunks_exact(2)) {
                let (control, data) = (pair[0].revents(), pair[1].revents());
                if !control.is_empty() {
                    links[i].drain_request(control, data)?;
                    receive(i, None)?;
                    active[i] = false;
                } else if !data.is_empty() {
                    receive(i, Some(links[i].read_frame(data, &mut frame)?))?;
                }
            }
        }
        Ok(())
    }

    fn drain_request(&self, control: PollFlags, data: PollFlags) -> io::Result<()> {
        let mut byte = [0; 1];
        if control.contains(PollFlags::IN)
            && data.is_empty()
            && read(self.manager, &mut byte[..])? == 1
            && byte == *b"D"
        {
            Ok(())
        } else {
            Err(io::Error::other("card disconnected before handback"))
        }
    }

    fn read_frame<'a>(&self, data: PollFlags, frame: &'a mut [u8]) -> io::Result<&'a [u8]> {
        if data != PollFlags::IN {
            return Err(io::Error::other("Ethernet link lost"));
        }
        let n = read(self.ethernet, &mut *frame)?;
        if n == 0 {
            return Err(io::Error::other("empty Ethernet link"));
        }
        Ok(&frame[..n])
    }

    /// `Ok(())` requires a positive handback from the trusted manager. The
    /// owner must also check its lane state before exporting the Pool.
    pub fn serve(&self, receive: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        self.serve_until(None, receive)
    }

    pub fn serve_until(
        &self,
        stop: Option<BorrowedFd<'_>>,
        mut receive: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        // One extra byte detects truncated oversized datagrams even on a
        // descriptor that doesn't report the original packet length.
        let mut frame = [0; MAX_FRAME + 1];
        loop {
            let mut fds = [
                PollFd::new(&self.manager, PollFlags::IN),
                PollFd::new(&self.ethernet, PollFlags::IN),
                PollFd::from_borrowed_fd(stop.unwrap_or(self.manager), PollFlags::IN),
            ];
            match poll(&mut fds[..2 + usize::from(stop.is_some())], None) {
                Ok(_) => (),
                Err(Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
            let [control, data, recalled] = fds.map(|p| p.revents());
            if !recalled.is_empty() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "card writer recalled"));
            }
            if !control.is_empty() {
                return self.drain_request(control, data);
            }
            receive(self.read_frame(data, &mut frame)?)?;
        }
    }
}
