// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{FreedGrain, Writer};
use crate::overwrite_arena::host::{self, Lane, Status, Ticket};
use std::{fs::File, io, os::fd::BorrowedFd, path::Path, sync::Arc};

pub(super) enum Trim {
    Idle,
    Posted { pending: host::Pending, grain: u64, _custody: File },
    // Without an exact terminal reply, leave this grain out of `free` for
    // the rest of the import. No need to fence disjoint mounted work.
    Unknown,
}

impl Writer {
    /// No waiting, retry, or extra durability barrier. A failed or busy
    /// worker cannot undo the free transition that authorized this request.
    pub fn try_trim(&mut self, directory: &Path, freed: FreedGrain) -> io::Result<()> {
        if !matches!(self.trim, Trim::Idle) || self.free.len() < 2
            || !Arc::ptr_eq(&self.owner, &freed.owner) || freed.generation != self.choice.generation
            || self.publication_in_flight() || self.check_transport().is_err()
        { return Ok(()); }
        if !self.member.member().metadata()?.is_file() { return Ok(()); }
        let custody = self.member.retain_member_io().map_err(|error| io::Error::other(error.to_string()))?;
        let ticket = Ticket { identity: self.member.identity(), serial: freed.generation,
            birth: freed.birth, grain: freed.grain, digest: [0; 32] };
        if !self.free.remove(freed.grain) { return Ok(()); }
        // SOCK_SEQPACKET submits the complete packet (including custody)
        // or submits nothing. A sent packet can outlive the sender.
        match host::submit(directory, Lane::Trim, ticket, self.member.member(), &custody, None) {
            Ok(pending) => {
                self.trim = Trim::Posted { pending, grain: freed.grain, _custody: custody };
                Ok(())
            }
            Err(error) => {
                assert!(self.free.insert(freed.grain));
                Err(error)
            }
        }
    }

    pub fn trim_ready_fd(&self) -> Option<BorrowedFd<'_>> {
        match &self.trim { Trim::Posted { pending, .. } => Some(pending.readiness()), _ => None }
    }

    pub fn poll_trim(&mut self) -> io::Result<()> {
        let Trim::Posted { pending, grain, .. } = &self.trim else { return Ok(()); };
        match pending.poll() {
            Ok(None) => Ok(()),
            Ok(Some(status)) => {
                assert!(self.free.insert(*grain));
                self.trim = Trim::Idle;
                match status { Status::Failed(error) => Err(error), Status::Done | Status::Busy => Ok(()) }
            }
            Err(error) => {
                self.trim = Trim::Unknown;
                Err(error)
            }
        }
    }
}
