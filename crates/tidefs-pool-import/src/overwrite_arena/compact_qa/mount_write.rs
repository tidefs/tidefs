// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disjoint body flights with one ordered Pool publisher.
use super::{mount_read::Reader, *};
use host::{prepaid::Grant, Lane, Pending, Status, Ticket};
use std::{collections::VecDeque, os::fd::BorrowedFd, sync::Arc};
use tidefs_canonical_frame::overwrite_arena::compact::{
    Allocation, Edit, Frame, Locator, Replace, CHECKPOINT_PAGES, DELTAS,
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Births(Locator, Option<Locator>);

impl Births {
    fn iter(self) -> impl Iterator<Item = Locator> {
        [Some(self.0), self.1].into_iter().flatten()
    }
}

pub const MAX_WRITE_FLIGHTS: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Reservation {
    births: Births,
    mapping: usize,
    root_sequence: u64,
}

impl Reservation {
    fn inode(self) -> usize {
        usize::from(self.mapping == 2)
    }
}

pub(super) struct Writer {
    lifetime: Arc<()>,
    head: Choice,
    view: Retained,
    pending: VecDeque<Reservation>,
    prepaid: Option<Grant>,
    frontier: u64,
    publisher: Option<Publisher>,
    closure: Option<Closure>,
    replay_verification: bool,
    revalidate_fold: bool,
}

struct Turn {
    first: Placement,
    second: Option<Placement>,
}

impl Turn {
    fn placements(&self) -> impl Iterator<Item = &Placement> {
        std::iter::once(&self.first).chain(self.second.iter())
    }

    fn grants(&self) -> impl Iterator<Item = Reservation> + '_ {
        self.placements().map(|p| p.grant)
    }

    fn matches(&self, writer: &Writer) -> bool {
        self.placements().enumerate().all(|(i, placed)| {
            Arc::ptr_eq(&placed.lifetime, &writer.lifetime)
                && writer.pending.get(i) == Some(&placed.grant)
        })
    }

    fn root_sequence(&self) -> u64 {
        self.second.as_ref().unwrap_or(&self.first).grant.root_sequence
    }
}

pub struct MountedWrite {
    lifetime: Arc<()>,
    pending: Pending,
    grant: Reservation,
    custody: File,
    prepared: [u64; 3],
}

pub enum WriteResult {
    Ready(Placement),
    Busy,
    Failed,
}

pub struct Placement {
    lifetime: Arc<()>,
    grant: Reservation,
    _custody: File,
}

impl MountedWrite {
    /// First serial, birth, grain, and preparation boundaries for diagnostics.
    pub fn trace_fields(&self) -> [u64; 7] {
        let first = self.grant.births.0;
        [
            first.sequence,
            first.epoch,
            first.sequence,
            first.grain,
            self.prepared[0],
            self.prepared[1],
            self.prepared[2],
        ]
    }

    pub fn order(&self) -> u64 {
        self.grant.root_sequence
    }

    pub fn readiness(&self) -> BorrowedFd<'_> {
        self.pending.readiness()
    }

    pub fn poll(&self) -> io::Result<Option<WriteResult>> {
        Ok(match self.pending.poll()? {
            None => None,
            Some(Status::Busy) => Some(WriteResult::Busy),
            Some(Status::Failed(_)) => Some(WriteResult::Failed),
            Some(Status::Done) => Some(WriteResult::Ready(Placement {
                lifetime: self.lifetime.clone(),
                grant: self.grant,
                _custody: self.custody.try_clone()?,
            })),
        })
    }
}

pub struct Publication {
    publisher: Publisher,
    source: File,
    turn: Turn,
    format: Format,
    geometry: Geometry,
    predecessor: Choice,
    next: Choice,
    state: State,
    view: Retained,
    closure: Closure,
    checkpoint: bool,
    replay_verification: bool,
}

// Only the ordered publisher owns this bounded transcript while a turn is
// in flight. Its base came from the verified epoch handoff or a collected
// fold. Every delta was encoded from the already checked edit for its turn.
struct Closure {
    bank: u64,
    base: Box<[Frame; CHECKPOINT_PAGES]>,
    deltas: Vec<Box<Frame>>,
    retained: Box<Frame>,
}

impl Closure {
    fn expect(file: &File, slot: u64, wanted: &Frame) -> std::result::Result<(), SelectorError> {
        let mut observed = [0; FRAME_BYTES];
        file.read_exact_at(
            &mut observed,
            Geometry::page_offset(slot).ok_or(SelectorError::UnverifiedClosure)?,
        )?;
        if observed != *wanted {
            return Err(SelectorError::UnverifiedClosure);
        }
        Ok(())
    }

    fn verify(
        &self,
        file: &File,
        next: Choice,
        retained_slot: u64,
    ) -> std::result::Result<(), SelectorError> {
        let depth = self.deltas.len();
        let tip = if depth == 0 {
            self.bank
        } else {
            self.bank + CHECKPOINT_PAGES as u64 + depth as u64 - 1
        };
        if depth > DELTAS || next.root.slot != tip {
            return Err(SelectorError::UnverifiedClosure);
        }
        // Match the cold replay's read order and coverage, without reparsing
        // the pages, rebuilding intermediate states or sorting their births.
        for (i, frame) in self.deltas.iter().enumerate().rev() {
            Self::expect(file, self.bank + CHECKPOINT_PAGES as u64 + i as u64, frame)?;
        }
        for (i, frame) in self.base.iter().enumerate() {
            Self::expect(file, self.bank + i as u64, frame)?;
        }
        Self::expect(file, retained_slot, &self.retained)
    }
}

pub struct Completed {
    publisher: Publisher,
    predecessor: Choice,
    next: Choice,
    state: State,
    closure: Closure,
    turn: Turn,
}

impl Completed {
    pub fn generation(&self) -> u64 {
        self.next.generation
    }

    pub fn width(&self) -> usize {
        1 + usize::from(self.turn.second.is_some())
    }
}

fn failed(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

impl Reader {
    pub fn open_writable(
        path: &Path,
        locks: &Path,
        id: Identity,
        dataset: DatasetId,
        key: &[u8; 32],
        prepaid: Option<&Path>,
    ) -> Result<Self> {
        let mut member = open_claim(path, locks, id, true)?;
        if member.dataset != dataset {
            member.finish()?;
            return Err(refusal("compact dataset differs from requested ID"));
        }
        let prepaid = match prepaid
            .map(|directory| Grant::register(directory, id.pool, &member.record))
            .transpose()
        {
            Ok(prepaid) => prepaid,
            Err(error) => {
                member.finish()?;
                return Err(refusal(format!("compact WRITE startup grant: {error}")));
            }
        };
        // If handoff fails after starting, leave the claim for fenced reopen.
        let (head, publisher, live, view, base) = member.acquire_epoch(key)?;
        let mut retained = Box::new([0; FRAME_BYTES]);
        let reference = member
            .format
            .encode_view(view, live.view, &mut retained)
            .map_err(|e| refusal(format!("compact retained encoding: {e:?}")))?;
        if reference != live.view {
            return Err(refusal(
                "compact retained encoding differs from selected reference",
            ));
        }
        let closure = Closure {
            bank: head.root.slot,
            base,
            deltas: Vec::with_capacity(DELTAS),
            retained,
        };
        Ok(Self {
            member,
            live,
            serial: 0,
            writer: Some(Writer {
                lifetime: Arc::new(()),
                head,
                view,
                pending: VecDeque::with_capacity(MAX_WRITE_FLIGHTS),
                prepaid,
                frontier: head.root.sequence,
                publisher: Some(publisher),
                closure: Some(closure),
                replay_verification: std::env::var_os("TIDEFS_COMPACT_QA_REPLAY_PUBLICATION")
                    .is_some(),
                revalidate_fold: std::env::var_os("TIDEFS_COMPACT_QA_REVALIDATE_FOLD").is_some(),
            }),
        })
    }

    /// Quote one additional parked edit on the owner's selected view. The
    /// mount serializes admissions, charges each inode only once, and allows
    /// no uncharged WRITE to consume a parked edit's space. Posted births
    /// still spend space even if their worker or publisher has not replied.
    pub fn fund_buffered(
        &self,
        mapping: usize,
        width: usize,
        parked: [usize; 2],
    ) -> io::Result<()> {
        let w = self.writer.as_ref().expect("writable compact claim");
        let grant = w.prepaid.as_ref().expect("funded WRITE startup grant");
        let posted: usize = w.pending.iter().map(|job| job.births.iter().count()).sum();
        let jobs = parked.iter().filter(|&&n| n != 0).count();
        let grains = parked.iter().sum::<usize>();
        if !grant.fits(w.pending.len() + jobs, posted + grains, width) {
            return Err(rustix::io::Errno::AGAIN.into());
        }
        if w.frontier.checked_add((grains + width + jobs + 1) as u64).is_none()
            || w.head.generation.checked_add((w.pending.len() + jobs + 1) as u64).is_none()
            || self.live.inodes[usize::from(mapping == 2)].version.checked_add(1).is_none()
        {
            return Err(rustix::io::Errno::OVERFLOW.into());
        }
        let free = self.live.allocations[..self.member.geometry.grains() as usize]
            .iter()
            .filter(|row| **row == Allocation::default())
            .count();
        if posted + grains + width > free {
            return Err(rustix::io::Errno::NOSPC.into());
        }
        Ok(())
    }

    /// None is bounded local pressure, before sending any body.
    pub fn submit_write(
        &mut self,
        sockets: &Path,
        mapping: usize,
        bytes: &[u8],
        traced: bool,
    ) -> io::Result<Option<MountedWrite>> {
        let w = self
            .writer
            .as_mut()
            .ok_or_else(|| io::Error::other("not a writable compact claim"))?;
        let grain_bytes = GRAIN_BYTES as usize;
        let width = match bytes.len() {
            len if mapping < 3 && len == grain_bytes => 1,
            len if mapping == 0 && len == 2 * grain_bytes => 2,
            _ => return Err(io::Error::other("compact write shape")),
        };
        if w.pending.len() >= MAX_WRITE_FLIGHTS
            || w.pending
                .iter()
                .any(|grant| grant.inode() == usize::from(mapping == 2))
        {
            return Ok(None);
        }
        // A pending placement remains charged through publication. This
        // conservatively covers body and result storage even before the broker
        // sees a packet. Width and pending-count limits are separate.
        let connection = if let Some(grant) = &w.prepaid {
            let grains = w.pending.iter().flat_map(|job| job.births.iter()).count();
            if !grant.fits(w.pending.len(), grains, width) {
                return Ok(None);
            }
            let Some(socket) = grant.connect(sockets)? else {
                return Ok(None);
            };
            Some(socket)
        } else {
            None
        };
        let mut free = self.live.allocations[..self.member.geometry.grains() as usize]
            .iter()
            .enumerate()
            .filter(|(grain, row)| {
                **row == Allocation::default()
                    && !w
                        .pending
                        .iter()
                        .any(|grant| grant.births.iter().any(|loc| loc.grain == *grain as u64))
            });
        let mut sequence = w.frontier;
        let mut admit = |body: &[u8]| -> io::Result<Locator> {
            let (grain, _) = free.next().ok_or_else(|| {
                io::Error::from_raw_os_error(rustix::io::Errno::NOSPC.raw_os_error())
            })?;
            sequence = sequence
                .checked_add(1)
                .ok_or_else(|| io::Error::other("compact birth exhausted"))?;
            Ok(Locator {
                grain: grain as u64,
                epoch: w.head.root.epoch,
                sequence,
                digest: *blake3::hash(body).as_bytes(),
            })
        };
        let (left, right) = bytes.split_at(grain_bytes);
        let first = admit(left)?;
        let second = (width == 2).then(|| admit(right)).transpose()?;
        // Number the root at admission, before granting the next job's births.
        let root_sequence = sequence
            .checked_add(1)
            .ok_or_else(|| io::Error::other("compact sequence exhausted"))?;
        let grant = Reservation {
            births: Births(first, second),
            mapping,
            root_sequence,
        };
        let reserved = host::write_trace_now(traced);
        let custody = self
            .member
            .guard(FlockOperation::NonBlockingLockShared)
            .map_err(failed)?;
        let ticket = |loc: Locator| Ticket {
            identity: self.member.identity,
            serial: loc.sequence,
            birth: (loc.epoch, loc.sequence),
            grain: loc.grain,
            digest: loc.digest,
        };
        let body = if second.is_some() {
            host::pair_buffer([left, right])?
        } else {
            host::buffer(Some(left))?
        };
        let send = host::write_trace_now(traced);
        let pending = if let Some(socket) = connection {
            host::submit_prepaid(
                socket, ticket(first), second.map(ticket), &self.member.file, &custody, &body,
            )?
        } else if let Some(second) = second {
            host::submit_pair(
                sockets,
                [ticket(first), ticket(second)],
                &self.member.file,
                &custody,
                &body,
            )?
        } else {
            host::submit(
                sockets,
                Lane::Write,
                ticket(first),
                &self.member.file,
                &custody,
                &body,
            )?
        };
        let posted = host::write_trace_now(traced);
        w.frontier = root_sequence;
        w.pending.push_back(grant);
        Ok(Some(MountedWrite {
            lifetime: w.lifetime.clone(),
            pending,
            grant,
            custody,
            prepared: [reserved, send, posted],
        }))
    }

    /// Only a Busy receipt, sent before the worker touches any grain, can
    /// release a posted reservation without selection or fencing.
    pub fn cancel_busy(&mut self, order: u64) -> io::Result<()> {
        let w = self.writer.as_mut().expect("writable compact claim");
        let index = w
            .pending
            .iter()
            .position(|grant| grant.root_sequence == order)
            .ok_or_else(|| io::Error::other("unknown refused compact write"))?;
        if index == 0 && w.publisher.is_none() {
            return Err(io::Error::other("publisher owns this compact write"));
        }
        w.pending.remove(index);
        Ok(())
    }

    /// The mount refuses an edit while that inode has any READ, then blocks
    /// new same-inode reads until collection. Other inodes only read live
    /// births. Thus an already-dead non-retained row is not locally pinned.
    pub fn begin_publication(
        &mut self,
        first: Placement,
        second: Option<Placement>,
    ) -> io::Result<Publication> {
        let turn = Turn { first, second };
        let w = self
            .writer
            .as_mut()
            .ok_or_else(|| io::Error::other("not a writable compact claim"))?;
        if !turn.matches(w) {
            return Err(io::Error::other("different compact placement"));
        }
        let publisher = w
            .publisher
            .as_ref()
            .ok_or_else(|| io::Error::other("publisher is busy"))?;
        let head = publisher
            .head()
            .map_err(|e| io::Error::other(format!("compact selector: {e:?}")))?;
        if head.choice() != w.head {
            return Err(io::Error::other("compact publication predecessor differs"));
        }
        let bank = w.head.root.slot / BANK_PAGES as u64 * BANK_PAGES as u64;
        let index = w.head.root.slot - bank;
        let checkpoint = turn.second.is_some() || index == BANK_PAGES as u64 - 1;
        let slot = if checkpoint {
            BANK_PAGES as u64 - bank
        } else if index == 0 {
            bank + CHECKPOINT_PAGES as u64
        } else {
            w.head.root.slot + 1
        };
        let sequence = turn.root_sequence();
        let generation = w
            .head
            .generation
            .checked_add(1)
            .ok_or_else(|| io::Error::other("compact generation exhausted"))?;
        let mut next = Choice {
            generation,
            predecessor: head.tag(),
            root: ArenaRef {
                slot,
                epoch: w.head.root.epoch,
                sequence,
                digest: [0; 32],
            },
        };
        let mut reclaim = self
            .live
            .allocations
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                a.death != 0 && !(a.introduced <= w.view.generation && w.view.generation < a.death)
            })
            .map(|(grain, a)| Locator {
                grain: grain as u64,
                epoch: a.epoch,
                sequence: a.sequence,
                digest: [0; 32],
            });
        let mut edit = |grant: Reservation| Edit {
            first: grant.mapping as u64,
            old_inode: self.live.inodes[grant.inode()],
            changed_ns: generation,
            replace: std::array::from_fn(|i| {
                [Some(grant.births.0), grant.births.1][i].map(|new| Replace {
                    old: self.live.mappings[grant.mapping + i],
                    new,
                })
            }),
            reclaim: std::array::from_fn(|i| {
                if i == 0 || grant.births.1.is_some() {
                    reclaim.next()
                } else {
                    None
                }
            }),
        };
        let format = self.member.format;
        let encode_error = |e| io::Error::other(format!("compact edit: {e:?}"));
        let source = self.member.file.try_clone()?;
        let closure = w.closure.as_mut().expect("unique compact closure");
        let first = turn.first.grant;
        let first_edit = edit(first);
        let state = if checkpoint {
            let (state, frames) = if let Some(second) = &turn.second {
                let second = second.grant;
                format
                    .fold_pair(
                        next,
                        w.head.root,
                        &self.live,
                        w.view,
                        [(first.root_sequence, first_edit), (second.root_sequence, edit(second))],
                    )
                    .map_err(encode_error)?
            } else if w.revalidate_fold {
                let state = format
                    .apply(next, w.head.root, &self.live, w.view, first_edit)
                    .map_err(encode_error)?;
                let frames = format
                    .encode_checkpoint(next, &state, w.view)
                    .map_err(encode_error)?;
                (state, frames)
            } else {
                format
                    .fold_edit(next, w.head.root, &self.live, w.view, first_edit)
                    .map_err(encode_error)?
            };
            next.root = format.reference(next.root, &frames[0]);
            closure.bank = slot;
            closure.base = Box::new(frames);
            closure.deltas.clear();
            state
        } else {
            let state = format
                .apply(next, w.head.root, &self.live, w.view, first_edit)
                .map_err(encode_error)?;
            let mut frame = Box::new([0; FRAME_BYTES]);
            next.root = format
                .encode_delta(next, w.head.root, first_edit, &mut frame)
                .map_err(encode_error)?;
            if closure.deltas.len() >= DELTAS {
                return Err(io::Error::other("compact closure is full"));
            }
            closure.deltas.push(frame);
            state
        };
        Ok(Publication {
            publisher: w.publisher.take().expect("unique compact publisher"),
            source,
            turn,
            format,
            geometry: self.member.geometry,
            predecessor: w.head,
            next,
            state,
            view: w.view,
            closure: w.closure.take().expect("unique compact closure"),
            checkpoint,
            replay_verification: w.replay_verification,
        })
    }

    pub fn collect_publication(&mut self, done: Completed) -> io::Result<()> {
        let w = self.writer.as_mut().expect("writable compact claim");
        if w.publisher.is_some()
            || w.closure.is_some()
            || w.head != done.predecessor
            || !done.turn.matches(w)
            || done.turn.root_sequence() != done.next.root.sequence
            || w.head.generation.checked_add(1) != Some(done.next.generation)
        {
            return Err(io::Error::other("unexpected compact publication result"));
        }
        let width = done.width();
        w.publisher = Some(done.publisher);
        w.closure = Some(done.closure);
        drop(w.pending.drain(..width));
        w.head = done.next;
        self.live = done.state;
        Ok(())
    }
}

impl Publication {
    pub fn run(mut self) -> io::Result<Completed> {
        let frames: &[Frame] = if self.checkpoint {
            self.closure.base.as_ref()
        } else {
            std::slice::from_ref(self.closure.deltas.last().expect("staged delta"))
        };
        for (i, frame) in frames.iter().enumerate() {
            self.source.write_all_at(
                frame,
                Geometry::page_offset(self.next.root.slot + i as u64)
                    .expect("compact publication slots"),
            )?;
        }
        self.publisher
            .publish(self.next, |candidate| {
                if self.replay_verification {
                    if Member::verify_metadata(&self.source, self.format, candidate)?
                        != (self.state.clone(), self.view)
                    {
                        return Err(SelectorError::UnverifiedClosure);
                    }
                } else {
                    self.closure
                        .verify(&self.source, candidate, self.state.view.slot)?;
                }
                let mut body = vec![0; GRAIN_BYTES as usize];
                for locator in self.turn.grants().flat_map(|grant| grant.births.iter()) {
                    self.source.read_exact_at(
                        &mut body,
                        self.geometry
                            .data_offset(locator.grain)
                            .ok_or(SelectorError::UnverifiedClosure)?,
                    )?;
                    if blake3::hash(&body).as_bytes() != &locator.digest {
                        return Err(SelectorError::UnverifiedClosure);
                    }
                }
                Ok(())
            })
            .map_err(|e| io::Error::other(format!("compact publication: {e:?}")))?;
        Ok(Completed {
            publisher: self.publisher,
            predecessor: self.predecessor,
            next: self.next,
            state: self.state,
            closure: self.closure,
            turn: self.turn,
        })
    }
}
