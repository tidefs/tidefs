// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Startup-only registration for cooperating compact QA writers.
use super::{credit::Credit, invalid, open_connection, try_open_connection, Lane, Work};
use rustix::{
    event::{poll, PollFd, PollFlags, Timespec},
    net::{recvmsg, send, sendmsg, RecvAncillaryBuffer, RecvFlags,
        ReturnFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags},
    process::Pid,
};
use std::{
    fs::File, io::{self, IoSlice, IoSliceMut}, mem::MaybeUninit,
    os::{fd::{AsFd, OwnedFd}, unix::fs::MetadataExt}, path::Path,
};

pub(super) const MAGIC: &[u8; 8] = b"TIDARPG1";
const RESPONSE: &[u8; 8] = b"TIDARPA1";
pub(super) const REGISTER_BYTES: usize = MAGIC.len() + 16;

pub(in crate::overwrite_arena) struct Grant {
    control: OwnedFd,
    broker: Pid,
    cap: Credit,
}

impl Grant {
    pub(in crate::overwrite_arena) fn register(directory: &Path, pool: [u8; 16], record: &File) -> io::Result<Self> {
        let (control, broker) = open_connection(directory, Lane::Write)?;
        let fds = [record.as_fd()];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        if !ancillary.push(SendAncillaryMessage::ScmRights(&fds)) {
            return Err(invalid("compact grant record descriptor does not fit"));
        }
        if sendmsg(&control, &[IoSlice::new(MAGIC), IoSlice::new(&pool)], &mut ancillary, SendFlags::NOSIGNAL)? != REGISTER_BYTES {
            return Err(invalid("short compact grant registration"));
        }
        let mut ready = [PollFd::new(&control, PollFlags::IN)];
        if poll(&mut ready, Some(&Timespec { tv_sec: 3, tv_nsec: 0 }))? == 0 {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "compact WRITE grant registration timed out"));
        }
        let mut bytes = [0; 10];
        let response = recvmsg(&control, &mut [IoSliceMut::new(&mut bytes)],
            &mut RecvAncillaryBuffer::default(), RecvFlags::DONTWAIT)?;
        let [jobs, grains] = [bytes[8], bytes[9]];
        if response.bytes != bytes.len() || &bytes[..8] != RESPONSE
            || response.flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
            || !matches!((jobs, grains), (1, 2) | (2, 3))
        {
            return Err(invalid("missing exact compact WRITE startup grant"));
        }
        Ok(Self { control, broker, cap: Credit { jobs: jobs.into(), grains: grains.into() } })
    }

    pub(in crate::overwrite_arena) fn fits(&self, jobs: usize, grains: usize, width: usize) -> bool {
        Credit { jobs, grains }.fits(width, self.cap)
    }

    pub(in crate::overwrite_arena) fn connect(&self, directory: &Path) -> io::Result<Option<OwnedFd>> {
        let connection = try_open_connection(directory, Lane::Write)?;
        // Check the original control channel even when the data listener is
        // full. Pressure at a replacement must not mask a stale grant.
        if connection.as_ref().is_some_and(|(_, broker)| *broker != self.broker)
            || !control_events(&self.control)?.is_empty()
        {
            return Err(invalid("compact WRITE startup grant belongs to a stopped broker"));
        }
        Ok(connection.map(|(socket, _)| socket))
    }
}

// Nothing follows the grant response on this channel. Unexpected data
// closes authorization, but only a hangup can help establish retirement.
fn control_events(socket: &OwnedFd) -> io::Result<PollFlags> {
    let mut events = [PollFd::new(socket, PollFlags::IN)];
    poll(&mut events, Some(&Timespec { tv_sec: 0, tv_nsec: 0 }))?;
    Ok(events[0].revents())
}

pub(super) struct Registered {
    client: OwnedFd,
    pid: Pid,
    record: File,
}

impl Registered {
    pub(super) fn answer(client: OwnedFd, pid: Pid, record: File, cap: Credit) -> io::Result<Self> {
        let mut response = [0; 10];
        response[..8].copy_from_slice(RESPONSE);
        response[8] = cap.jobs.try_into().map_err(|_| invalid("invalid compact grant job cap"))?;
        response[9] = cap.grains.try_into().map_err(|_| invalid("invalid compact grant grain cap"))?;
        if send(&client, &response, SendFlags::NOSIGNAL | SendFlags::DONTWAIT)? != response.len() {
            return Err(invalid("short compact WRITE grant response"));
        }
        Ok(Self { client, pid, record })
    }

    fn same_import(&self, record: &File) -> io::Result<bool> {
        let a = self.record.metadata()?;
        let b = record.metadata()?;
        Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
    }

    pub(super) fn retired_before(&self, replacement: &File) -> io::Result<bool> {
        Ok(!self.same_import(replacement)? && control_events(&self.client)?.contains(PollFlags::HUP))
    }

    pub(super) fn accepts(&self, pid: Pid, record: &File, work: Work) -> io::Result<bool> {
        Ok(pid == self.pid && self.same_import(record)? && control_events(&self.client)?.is_empty()
            && work.first.serial == work.first.birth.1)
    }
}

#[cfg(test)]
mod tests;
