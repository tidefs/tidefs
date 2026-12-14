// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One in-flight overwrite, from the shared WRITE lane to the Pool publisher.
use super::{mount_read::Reader, *};
use host::{Lane, Pending, Status, Ticket};
use std::os::fd::BorrowedFd;
use tidefs_canonical_frame::overwrite_arena::compact::{
    Allocation, Edit, Frame, Locator, Replace, CHECKPOINT_PAGES,
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Births(Locator, Option<Locator>);

impl Births {
    fn iter(self) -> impl Iterator<Item = Locator> {
        [Some(self.0), self.1].into_iter().flatten()
    }
}

pub(super) struct Writer {
    head: Choice,
    view: Retained,
    staged: Option<Births>,
    sequence: u64,
    publisher: Option<Publisher>,
}

pub struct MountedWrite {
    pending: Pending,
    placed: Births,
    mapping: usize,
    custody: File,
}

pub enum WriteResult {
    Ready(Placement),
    Busy,
    Failed,
}

pub struct Placement {
    placed: Births,
    mapping: usize,
    custody: File,
}

impl MountedWrite {
    pub fn readiness(&self) -> BorrowedFd<'_> {
        self.pending.readiness()
    }

    pub fn poll(&self) -> io::Result<Option<WriteResult>> {
        Ok(match self.pending.poll()? {
            None => None,
            Some(Status::Busy) => Some(WriteResult::Busy),
            Some(Status::Failed(_)) => Some(WriteResult::Failed),
            Some(Status::Done) => Some(WriteResult::Ready(Placement {
                placed: self.placed,
                mapping: self.mapping,
                custody: self.custody.try_clone()?,
            })),
        })
    }
}

pub struct Publication {
    publisher: Publisher,
    source: File,
    _custody: File,
    format: Format,
    geometry: Geometry,
    next: Choice,
    state: State,
    view: Retained,
    new: Births,
    pages: Pages,
}

enum Pages {
    Edit(Box<Frame>),
    Checkpoint(Box<[Frame; CHECKPOINT_PAGES]>),
}

pub struct Completed {
    publisher: Publisher,
    next: Choice,
    state: State,
    new: Births,
    _custody: File,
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
    ) -> Result<Self> {
        let mut member = open_claim(path, locks, id, true)?;
        if member.dataset != dataset {
            member.finish()?;
            return Err(refusal("compact dataset differs from requested ID"));
        }
        // If handoff fails after starting, leave the claim for fenced reopen.
        let (head, publisher, live, view) = member.acquire_epoch(key)?;
        Ok(Self {
            member,
            live,
            serial: 0,
            writer: Some(Writer {
                head,
                view,
                staged: None,
                sequence: head.root.sequence,
                publisher: Some(publisher),
            }),
        })
    }

    /// None is bounded local pressure, before sending any body.
    pub fn submit_write(
        &mut self,
        sockets: &Path,
        mapping: usize,
        bytes: &[u8],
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
        if w.staged.is_some() || w.publisher.is_none() {
            return Ok(None);
        }
        let mut free = self.live.allocations[..self.member.geometry.grains() as usize]
            .iter()
            .enumerate()
            .filter(|(_, row)| **row == Allocation::default());
        let mut sequence = w.sequence;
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
        let placed = Births(first, second);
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
        w.sequence = sequence;
        let pending = if let Some(second) = second {
            let body = host::pair_buffer([left, right])?;
            host::submit_pair(
                sockets,
                [ticket(first), ticket(second)],
                &self.member.file,
                &custody,
                &body,
            )?
        } else {
            let body = host::buffer(Some(left))?;
            host::submit(
                sockets,
                Lane::Write,
                ticket(first),
                &self.member.file,
                &custody,
                &body,
            )?
        };
        w.staged = Some(placed);
        Ok(Some(MountedWrite {
            pending,
            placed,
            mapping,
            custody,
        }))
    }

    pub fn cancel_busy(&mut self) {
        self.writer
            .as_mut()
            .expect("writable compact claim")
            .staged
            .take();
    }

    /// The mount refuses an edit while that inode has any READ, then blocks
    /// new same-inode reads until collection. Other inodes only read live
    /// births. Thus an already-dead non-retained row is not locally pinned.
    pub fn begin_publication(&mut self, placed: Placement) -> io::Result<Publication> {
        let w = self
            .writer
            .as_mut()
            .ok_or_else(|| io::Error::other("not a writable compact claim"))?;
        if w.staged != Some(placed.placed) {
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
        let checkpoint = index == BANK_PAGES as u64 - 1;
        let slot = if checkpoint {
            BANK_PAGES as u64 - bank
        } else if index == 0 {
            bank + CHECKPOINT_PAGES as u64
        } else {
            w.head.root.slot + 1
        };
        let sequence = w
            .sequence
            .checked_add(1)
            .ok_or_else(|| io::Error::other("compact sequence exhausted"))?;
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
        let edit = Edit {
            first: placed.mapping as u64,
            old_inode: self.live.inodes[usize::from(placed.mapping == 2)],
            changed_ns: generation,
            replace: std::array::from_fn(|i| {
                [Some(placed.placed.0), placed.placed.1][i].map(|new| Replace {
                    old: self.live.mappings[placed.mapping + i],
                    new,
                })
            }),
            reclaim: std::array::from_fn(|i| {
                if i == 0 || placed.placed.1.is_some() {
                    reclaim.next()
                } else {
                    None
                }
            }),
        };
        let format = self.member.format;
        let encode_error = |e| io::Error::other(format!("compact edit: {e:?}"));
        let state = format
            .apply(next, w.head.root, &self.live, w.view, edit)
            .map_err(encode_error)?;
        let pages = if checkpoint {
            let frames = Box::new(
                format
                    .encode_checkpoint(next, &state, w.view)
                    .map_err(encode_error)?,
            );
            next.root = format.reference(next.root, &frames[0]);
            Pages::Checkpoint(frames)
        } else {
            let mut frame = Box::new([0; FRAME_BYTES]);
            next.root = format
                .encode_delta(next, w.head.root, edit, &mut frame)
                .map_err(encode_error)?;
            Pages::Edit(frame)
        };
        let source = self.member.file.try_clone()?;
        w.sequence = sequence;
        Ok(Publication {
            publisher: w.publisher.take().expect("unique compact publisher"),
            source,
            _custody: placed.custody,
            format,
            geometry: self.member.geometry,
            next,
            state,
            view: w.view,
            new: placed.placed,
            pages,
        })
    }

    pub fn collect_publication(&mut self, done: Completed) -> io::Result<()> {
        let w = self.writer.as_mut().expect("writable compact claim");
        if w.publisher.is_some()
            || w.staged != Some(done.new)
            || w.sequence != done.next.root.sequence
            || w.head.generation.checked_add(1) != Some(done.next.generation)
        {
            return Err(io::Error::other("unexpected compact publication result"));
        }
        w.publisher = Some(done.publisher);
        w.staged = None;
        w.head = done.next;
        self.live = done.state;
        Ok(())
    }
}

impl Publication {
    pub fn run(mut self) -> io::Result<Completed> {
        let frames: &[Frame] = match &self.pages {
            Pages::Edit(frame) => std::slice::from_ref(frame),
            Pages::Checkpoint(frames) => frames.as_ref(),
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
                // Replay only the bounded metadata prefix, not old file bodies.
                if Member::verify_metadata(&self.source, self.format, candidate)?
                    != (self.state.clone(), self.view)
                {
                    return Err(SelectorError::UnverifiedClosure);
                }
                let mut body = vec![0; GRAIN_BYTES as usize];
                for locator in self.new.iter() {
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
            next: self.next,
            state: self.state,
            new: self.new,
            _custody: self._custody,
        })
    }
}
