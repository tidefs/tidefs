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

    /// `Ok(())` requires a positive handback from the trusted manager. The
    /// owner must also check its lane state before exporting the Pool.
    pub fn serve(&self, mut receive: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        // One extra byte detects truncated oversized datagrams even on a
        // descriptor that doesn't report the original packet length.
        let mut frame = [0; MAX_FRAME + 1];
        loop {
            let mut fds = [
                PollFd::new(&self.manager, PollFlags::IN),
                PollFd::new(&self.ethernet, PollFlags::IN),
            ];
            match poll(&mut fds, None) {
                Ok(_) => (),
                Err(Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
            let [control, data] = fds.map(|p| p.revents());
            if !control.is_empty() {
                let mut byte = [0; 1];
                if control.contains(PollFlags::IN)
                    && data.is_empty()
                    && read(self.manager, &mut byte[..])? == 1
                    && byte == *b"D"
                {
                    return Ok(());
                }
                return Err(io::Error::other("card disconnected before handback"));
            }
            if data != PollFlags::IN {
                return Err(io::Error::other("Ethernet link lost"));
            }
            let n = read(self.ethernet, &mut frame[..])?;
            if n == 0 {
                return Err(io::Error::other("empty Ethernet link"));
            }
            receive(&frame[..n])?;
        }
    }
}
