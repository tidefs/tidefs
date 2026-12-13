// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{Completion, Placement};
use tidefs_local_member::overwrite_selector::trace_mark;
use crate::overwrite_arena::host::{self, Lane, Status, Ticket};
use std::{io, os::fd::BorrowedFd, path::Path, sync::{Arc, atomic::{AtomicBool, Ordering}}};

pub enum Dispatch<T, W> {
    Posted(T),
    /// Nothing was sent. The carrier may queue this work or cancel it.
    Unsent(W, io::Error),
}

pub enum HostOutcome<T> { Terminal(T), Busy(T) }

pub(super) struct Uncertain {
    owner: Arc<AtomicBool>,
    pub(super) terminal: bool,
}

impl Uncertain {
    pub(super) fn new(owner: &Arc<AtomicBool>) -> Self {
        Self { owner: Arc::clone(owner), terminal: false }
    }

    pub(super) fn poll(&self, pending: &host::Pending) -> io::Result<Option<Status>> {
        pending.poll().inspect_err(|_| self.owner.store(true, Ordering::Release))
    }
}

impl Drop for Uncertain {
    fn drop(&mut self) {
        if !self.terminal { self.owner.store(true, Ordering::Release); }
    }
}

/// The exact reservation stays owned until a valid terminal reply. Socket
/// loss must fence the owner, not be translated into a failed placement.
#[must_use = "keep custody after uncertain transfer until fenced reimport"]
pub struct PendingPlacement {
    uncertain: Uncertain,
    pending: host::Pending,
    placement: Placement,
    digest: [u8; 32],
}

impl Placement {
    pub fn submit(mut self, directory: &Path) -> Dispatch<PendingPlacement, Self> {
        if self.owner.load(Ordering::Acquire) {
            return Dispatch::Unsent(self, io::Error::other("arena host outcome uncertain"));
        }
        trace_mark("placement_begin", self.grant.birth.1);
        let digest = *blake3::hash(&self.input).as_bytes();
        trace_mark("placement_digest", self.grant.birth.1);
        let ticket = Ticket { identity: self.identity, serial: self.grant.birth.1, birth: self.grant.birth,
            grain: self.grant.grain, digest,
        };
        let pending = host::buffer(Some(&self.input)).and_then(|body| {
            trace_mark("placement_sealed", ticket.birth.1);
            host::submit(directory, Lane::Write, ticket, &self.member, &self.custody, &body)
        });
        match pending {
            Ok(pending) => {
                trace_mark("placement_posted", ticket.birth.1);
                // The worker has the sealed copy. No second dirty buffer
                // stays resident in the posting process.
                self.input = Box::default();
                let uncertain = Uncertain::new(&self.owner);
                Dispatch::Posted(PendingPlacement { pending, placement: self, digest, uncertain })
            },
            Err(error) => Dispatch::Unsent(self, error),
        }
    }
}

impl PendingPlacement {
    pub fn readiness(&self) -> BorrowedFd<'_> { self.pending.readiness() }

    pub fn poll(slot: &mut Option<Self>) -> io::Result<Option<HostOutcome<Completion>>> {
        let Some(pending) = slot.as_ref() else { return Ok(None); };
        let Some(status) = pending.uncertain.poll(&pending.pending)? else { return Ok(None); };
        let mut arrived = slot.take().expect("polled placement");
        arrived.uncertain.terminal = true;
        Ok(Some(match status {
            Status::Done => HostOutcome::Terminal(arrived.placement.complete(Ok(Some(arrived.digest)))),
            Status::Failed(error) => HostOutcome::Terminal(arrived.placement.complete(Err(error))),
            Status::Busy => HostOutcome::Busy(arrived.placement.cancel()),
        }))
    }
}
