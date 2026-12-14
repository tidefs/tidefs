// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! READ work owns one exact physical pin until the Pool collects it.

use super::{refusal, Locator, MappingKey, Result, Writer};
use std::{fs::File, io, ops::Range, sync::{Arc, atomic::{AtomicBool, Ordering}}};
use tidefs_canonical_frame::overwrite_arena::GRAIN_BYTES;
#[cfg(target_os = "linux")]
use tidefs_canonical_frame::overwrite_arena::Identity;
#[cfg(test)]
use std::os::unix::fs::FileExt;
#[cfg(target_os = "linux")]
use super::remote::{Dispatch, HostOutcome, Uncertain};

pub(super) const READ_LIMIT: usize = 2;
pub(super) type ReadCredits = Arc<[AtomicBool; READ_LIMIT]>;

// A delivered reply still owns the worker's buffer. Releasing its physical
// pin must not let a slow sink pile up uncharged buffers behind the owner.
struct Credit {
    slots: ReadCredits,
    slot: usize,
}

impl Drop for Credit {
    fn drop(&mut self) {
        self.slots[self.slot].store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReadView {
    Live,
    Retained(u64),
}

#[derive(Clone, Copy)]
pub(super) struct Pin {
    ticket: u64,
    view: ReadView,
    mapping: MappingKey,
    pub(super) locator: Locator,
}

pub enum ReadAdmission {
    Ready(ReadWork),
    /// A request or its completion still holds capacity, or the file grain
    /// has an unselected overwrite. The carrier parks or retries outside the owner.
    Wait,
}

#[must_use = "run or cancel this read and return its terminal completion"]
pub struct ReadWork {
    #[cfg(any(test, target_os = "linux"))]
    member: File,
    custody: File,
    owner: Arc<AtomicBool>,
    ticket: u64,
    #[cfg(test)]
    offset: u64,
    #[cfg(target_os = "linux")]
    identity: Identity,
    #[cfg(any(test, target_os = "linux"))]
    locator: Locator,
    clip: Range<usize>,
    credit: Credit,
}

#[must_use = "the Pool owner must collect this read before releasing its pin"]
pub struct ReadCompletion {
    _custody: File,
    owner: Arc<AtomicBool>,
    ticket: u64,
    outcome: io::Result<Option<Box<[u8]>>>,
    clip: Range<usize>,
    credit: Credit,
}

pub struct ReadBuffer {
    body: Box<[u8]>,
    clip: Range<usize>,
    _credit: Credit,
}

impl ReadBuffer {
    pub fn bytes(&self) -> &[u8] { &self.body[self.clip.clone()] }
}

pub enum ReadReply {
    Bytes(ReadBuffer),
    /// The caller must resolve the mapping again; no old bytes are returned.
    Retry,
    Cancelled,
}

impl ReadWork {
    #[cfg(test)]
    pub(in crate::overwrite_arena) fn run(self) -> ReadCompletion {
        let mut body = vec![0; GRAIN_BYTES as usize].into_boxed_slice();
        let outcome = self.member.read_exact_at(&mut body, self.offset).and_then(|()| {
            if blake3::hash(&body).as_bytes() != &self.locator.digest {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "arena grain digest differs"));
            }
            Ok(Some(body))
        });
        self.complete(outcome)
    }

    pub fn cancel(self) -> ReadCompletion { self.complete(Ok(None)) }

    fn complete(self, outcome: io::Result<Option<Box<[u8]>>>) -> ReadCompletion {
        ReadCompletion { _custody: self.custody, owner: self.owner, ticket: self.ticket, outcome,
            clip: self.clip, credit: self.credit,
        }
    }
}

impl Writer {
    fn readable_locator(&self, view: ReadView, mapping: MappingKey) -> Result<Option<Locator>> {
        if view == ReadView::Live {
            if let Some(entry) = self.pending.iter().flatten().find(|entry| entry.grant.mapping == mapping) {
                if entry.visible_at().is_none() { return Ok(None); }
                let locator = entry.locator().expect("visible reservation has an exact locator");
                if self.state.live.mappings.get(&mapping) != Some(&entry.grant.predecessor)
                    || self.state.ranges.contains_key(&locator.grain) || self.free.contains(&locator.grain)
                { return Err(refusal("arena live read disagrees with its reserved birth")); }
                return Ok(Some(locator));
            }
        }
        let (files, generation) = match view {
            ReadView::Live => (&self.state.live, self.choice.generation),
            ReadView::Retained(id) => {
                let selected = self.state.retained.as_ref().filter(|view| view.id == id)
                    .ok_or_else(|| refusal("arena retained view is not selected"))?;
                (&selected.files, selected.generation)
            }
        };
        let locator = *files.mappings.get(&mapping).ok_or_else(|| refusal("arena read mapping is not selected"))?;
        if !self.state.ranges.get(&locator.grain).is_some_and(|range| range.birth == locator.birth && range.covers(generation)) {
            return Err(refusal("arena read mapping is not covered by its physical birth"));
        }
        Ok(Some(locator))
    }

    /// The carrier supplies an already resolved inode incarnation and byte
    /// range within one grain. Charge the full grain and one completion slot.
    pub fn reserve_read(&mut self, view: ReadView, mapping: MappingKey, clip: Range<usize>) -> Result<ReadAdmission> {
        self.check_selected_view()?;
        if clip.start >= clip.end || clip.end > GRAIN_BYTES as usize {
            return Err(refusal("arena read requires a nonempty clip within one grain"));
        }
        let Some(locator) = self.readable_locator(view, mapping)? else { return Ok(ReadAdmission::Wait); };
        let Some(slot) = self.reads.iter().zip(self.read_credits.iter())
            .position(|(pin, credit)| pin.is_none() && !credit.load(Ordering::Acquire))
        else { return Ok(ReadAdmission::Wait); };
        #[cfg(test)]
        let offset = self.member.geometry().data_offset(locator.grain).ok_or_else(|| refusal("arena read grain out of bounds"))?;
        let custody = self.member.retain_member_io()?;
        #[cfg(any(test, target_os = "linux"))]
        let member = self.member.member().try_clone().map_err(|error| refusal(format!("retain arena member: {error}")))?;
        let ticket = self.next_read;
        self.next_read = ticket.checked_add(1).ok_or_else(|| refusal("arena read tickets exhausted"))?;
        self.reads[slot] = Some(Pin { ticket, view, mapping, locator });
        self.read_credits[slot].store(true, Ordering::Relaxed);
        let credit = Credit { slots: Arc::clone(&self.read_credits), slot };
        Ok(ReadAdmission::Ready(ReadWork { custody, owner: Arc::clone(&self.owner), ticket, clip, credit,
            #[cfg(any(test, target_os = "linux"))] member,
            #[cfg(target_os = "linux")] identity: self.member.identity(),
            #[cfg(any(test, target_os = "linux"))] locator,
            #[cfg(test)] offset,
        }))
    }

    /// Linearize the reply against the current mapping. No bytes escape a
    /// displaced view or an outstanding write to the same grain.
    pub fn collect_read(&mut self, completion: ReadCompletion) -> Result<ReadReply> {
        if !Arc::ptr_eq(&completion.owner, &self.owner) {
            return Err(refusal("arena read completion belongs to another import owner"));
        }
        let slot = self.reads.iter_mut().find(|pin| pin.is_some_and(|p| p.ticket == completion.ticket))
            .ok_or_else(|| refusal("arena read completion does not match an issued ticket"))?;
        let pin = slot.take().expect("matched read ticket");
        if matches!(completion.outcome, Ok(None)) { return Ok(ReadReply::Cancelled); }
        self.check_selected_view()?;
        if self.readable_locator(pin.view, pin.mapping)? != Some(pin.locator) {
            return Ok(ReadReply::Retry);
        }
        completion.outcome.map(|bytes| ReadReply::Bytes(ReadBuffer {
            body: bytes.expect("noncancelled read"), clip: completion.clip, _credit: completion.credit,
        }))
            .map_err(|error| refusal(format!("read arena grain: {error}")))
    }
}

#[cfg(target_os = "linux")]
use crate::overwrite_arena::host::{self, Lane, Status, Ticket};

#[cfg(target_os = "linux")]
#[must_use = "keep custody after uncertain transfer until fenced reimport"]
pub struct PendingRead {
    uncertain: Uncertain,
    pending: host::Pending,
    read: ReadWork,
    body: File,
}

#[cfg(target_os = "linux")]
impl ReadWork {
    pub fn submit(self, directory: &std::path::Path) -> Dispatch<PendingRead, Self> {
        if self.owner.load(Ordering::Acquire) {
            return Dispatch::Unsent(self, io::Error::other("arena host outcome uncertain"));
        }
        let ticket = Ticket { identity: self.identity, serial: self.ticket, birth: self.locator.birth,
            grain: self.locator.grain, digest: self.locator.digest,
        };
        let pending = host::buffer(None).and_then(|body| {
            let member = host::read_only(&self.member)?;
            host::submit(directory, Lane::Read, ticket, &member, &self.custody, &body)
                .map(|pending| (pending, body))
        });
        match pending {
            Ok((pending, body)) => {
                let uncertain = Uncertain::new(&self.owner);
                Dispatch::Posted(PendingRead { pending, read: self, body, uncertain })
            },
            Err(error) => Dispatch::Unsent(self, error),
        }
    }
}

#[cfg(target_os = "linux")]
impl PendingRead {
    pub fn readiness(&self) -> std::os::fd::BorrowedFd<'_> { self.pending.readiness() }

    pub fn poll(slot: &mut Option<Self>) -> io::Result<Option<HostOutcome<ReadCompletion>>> {
        let Some(pending) = slot.as_ref() else { return Ok(None); };
        let Some(status) = pending.uncertain.poll(&pending.pending)? else { return Ok(None); };
        let mut arrived = slot.take().expect("polled read");
        arrived.uncertain.terminal = true;
        Ok(Some(match status {
            Status::Done => {
                let result = host::read_result(&arrived.body, &arrived.read.locator.digest);
                HostOutcome::Terminal(arrived.read.complete(result.map(Some)))
            }
            Status::Failed(error) => HostOutcome::Terminal(arrived.read.complete(Err(error))),
            Status::Busy => HostOutcome::Busy(arrived.read.cancel()),
        }))
    }
}
