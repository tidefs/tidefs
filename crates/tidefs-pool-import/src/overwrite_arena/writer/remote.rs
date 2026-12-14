// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{Completion, Placement};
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

#[must_use = "keep both grants until the whole placement reaches a terminal result"]
pub struct PendingPair {
    uncertain: Uncertain,
    pending: host::Pending,
    placements: [Placement; 2],
    digests: [[u8; 32]; 2],
}

impl PendingPair {
    pub fn submit(mut placements: [Placement; 2], directory: &Path) -> Dispatch<Self, [Placement; 2]> {
        let [first, second] = &placements;
        if !Arc::ptr_eq(&first.owner, &second.owner) || first.owner.load(Ordering::Acquire)
            || !first.grant.pair || !second.grant.pair || first.grant.mapping.0 != second.grant.mapping.0
            || first.grant.mapping.1.checked_add(1) != Some(second.grant.mapping.1)
        {
            return Dispatch::Unsent(placements, io::Error::other("arena whole write requires one admitted pair"));
        }
        let stamp = super::super::phase_trace::stamp;
        let started = stamp();
        let digests = std::array::from_fn(|i| *blake3::hash(&placements[i].input).as_bytes());
        let hashed = stamp();
        let tickets = std::array::from_fn(|i| placements[i].ticket(digests[i]));
        let pending = host::pair_buffer([&first.input, &second.input]).and_then(|body| {
            let sealed = stamp();
            for placement in [first, second] {
                placement.trace(started, b'P');
                placement.trace(hashed, b'H');
                placement.trace(sealed, b'C');
            }
            host::submit_pair(directory, tickets, &first.member, &first.custody, &body)
        });
        match pending {
            Ok(pending) => {
                let uncertain = Uncertain::new(&placements[0].owner);
                for placement in &mut placements { placement.input = Box::default(); }
                Dispatch::Posted(Self { uncertain, pending, placements, digests })
            }
            Err(error) => Dispatch::Unsent(placements, error),
        }
    }

    pub fn readiness(&self) -> BorrowedFd<'_> { self.pending.readiness() }

    pub fn poll(slot: &mut Option<Self>) -> io::Result<Option<HostOutcome<[Completion; 2]>>> {
        let Some(pending) = slot.as_ref() else { return Ok(None); };
        let Some(status) = pending.uncertain.poll(&pending.pending)? else { return Ok(None); };
        let mut arrived = slot.take().expect("polled whole WRITE");
        arrived.uncertain.terminal = true;
        let [left, right] = arrived.placements;
        let t = super::super::phase_trace::stamp();
        left.trace(t, b'T');
        right.trace(t, b'T');
        Ok(Some(match status {
            Status::Done => HostOutcome::Terminal([left.complete(Ok(Some(arrived.digests[0]))),
                right.complete(Ok(Some(arrived.digests[1])))]),
            Status::Failed(error) => HostOutcome::Terminal([left.complete(Err(error)), right.cancel()]),
            Status::Busy => HostOutcome::Busy([left.cancel(), right.cancel()]),
        }))
    }
}

impl Placement {
    fn trace(&self, t: Option<u64>, phase: u8) {
        super::super::phase_trace::mark(t, phase, self.identity.pool, self.grant.birth);
    }

    fn ticket(&self, digest: [u8; 32]) -> Ticket {
        Ticket { identity: self.identity, serial: self.grant.birth.1, birth: self.grant.birth,
            grain: self.grant.grain, digest }
    }

    pub fn submit(mut self, directory: &Path) -> Dispatch<PendingPlacement, Self> {
        if self.owner.load(Ordering::Acquire) {
            return Dispatch::Unsent(self, io::Error::other("arena host outcome uncertain"));
        }
        let stamp = super::super::phase_trace::stamp;
        let started = stamp();
        let digest = *blake3::hash(&self.input).as_bytes();
        let hashed = stamp();
        let ticket = self.ticket(digest);
        let pending = host::buffer(Some(&self.input)).and_then(|body| {
            let sealed = stamp();
            self.trace(started, b'P');
            self.trace(hashed, b'H');
            self.trace(sealed, b'C');
            host::submit(directory, Lane::Write, ticket, &self.member, &self.custody, &body)
        });
        match pending {
            Ok(pending) => {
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
        arrived.placement.trace(super::super::phase_trace::stamp(), b'T');
        arrived.uncertain.terminal = true;
        Ok(Some(match status {
            Status::Done => HostOutcome::Terminal(arrived.placement.complete(Ok(Some(arrived.digest)))),
            Status::Failed(error) => HostOutcome::Terminal(arrived.placement.complete(Err(error))),
            Status::Busy => HostOutcome::Busy(arrived.placement.cancel()),
        }))
    }
}
