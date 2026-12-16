// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{collections::VecDeque, sync::mpsc::SyncSender};

struct Slot {
    inode: InodeId,
    session: Option<WriteSession>,
    state: State,
}

enum State {
    Idle,
    Preparing(WriteSessionJob, WriteContract, Write),
    Ready(WriteContract, Write, Vec<u8>),
    AwaitSync(u64),
}

enum Event {
    Submitted(usize, fuser::AbortHandle),
    Prepared(usize),
    SealedPair,
}

/// The fixture serializes admission and fsync, not codec work. It has no
/// per-mount workers and retains at most two prepared bodies and originals.
pub(in crate::fuse_vfs_adapter) struct Cohort {
    owner: SharedPoolDatasetOwner,
    slots: [Slot; 2],
    order: VecDeque<usize>,
    quarantined: bool,
    events: SyncSender<Event>,
    grouped: bool,
    timed: bool,
    seal_pair: bool,
    predecessor: Option<StagedWrite>,
    tail_cut: MaterializationCut,
}

impl Cohort {
    pub(in crate::fuse_vfs_adapter) fn admit(&self, op: FuseAdmissionOp) -> Result<(), Errno> {
        if matches!(
            op,
            FuseAdmissionOp::Release
                | FuseAdmissionOp::Releasedir
                | FuseAdmissionOp::Forget
                | FuseAdmissionOp::BatchForget
        ) {
            return Ok(());
        }
        if self.quarantined {
            return Err(Errno::EIO);
        }
        if (op.requires_writable_mount() && !matches!(op, FuseAdmissionOp::Write))
            || matches!(op, FuseAdmissionOp::Fsyncdir | FuseAdmissionOp::Ioctl)
            || (!self.order.is_empty()
                && matches!(op, FuseAdmissionOp::Open | FuseAdmissionOp::Flush))
        {
            return Err(Errno::EBUSY);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::fuse_vfs_adapter) fn submit(
        &mut self,
        adapter: &FuseVfsAdapter,
        req: &Request<'_>,
        ctx: &RequestCtx,
        ino: u64,
        fh: u64,
        offset: i64,
        data: &[u8],
        flags: WriteDispatchFlags,
        reply: ReplyWrite,
    ) {
        let Some(index) = self.slots.iter().position(|slot| slot.inode.get() == ino) else {
            return reply.reply_errno(Errno::EBUSY);
        };
        let slot = &mut self.slots[index];
        if !matches!(slot.state, State::Idle) {
            return reply.reply_errno(Errno::EAGAIN);
        }
        let write = match measure(Stage::Ingress, || {
            Probe::receive_write(adapter, req, ctx, ino, fh, offset, data, flags, reply)
        }) {
            Ok(write) => write,
            Err((errno, reply)) => return reply.reply_errno(errno),
        };
        let contract = match measure(Stage::Capture, || {
            Probe::recheck(adapter, &write).and_then(|()| {
                self.owner
                    .capture_shared_write(slot.inode)
                    .map_err(|error| {
                        eprintln!("write cohort contract: {error}");
                        Errno::EAGAIN
                    })
            })
        }) {
            Ok(contract) => contract,
            Err(errno) => return write.reply.reply_errno(errno),
        };
        let Some(session) = slot.session.take() else {
            return write.reply.reply_errno(Errno::EIO);
        };
        let mode = if self.timed {
            WriteProbe::Run
        } else {
            WriteProbe::Hold
        };
        match session.submit(&write.data, contract.codec(), mode) {
            Ok(job) => {
                self.order.push_back(index);
                if !self.timed {
                    let _ = self
                        .events
                        .try_send(Event::Submitted(index, write.abort.clone()));
                }
                slot.state = State::Preparing(job, contract, write);
            }
            Err(error) => {
                eprintln!("write cohort send: {error}");
                write.reply.reply_errno(Errno::EIO);
            }
        }
    }

    pub(in crate::fuse_vfs_adapter) fn fds(&self) -> [Option<BorrowedFd<'_>>; 2] {
        self.slots.each_ref().map(|slot| match &slot.state {
            State::Preparing(job, _, _) => Some(job.completion_fd()),
            _ => None,
        })
    }

    pub(in crate::fuse_vfs_adapter) fn collect(&mut self, adapter: &FuseVfsAdapter, index: usize) {
        let slot = &mut self.slots[index];
        let State::Preparing(job, contract, write) =
            std::mem::replace(&mut slot.state, State::Idle)
        else {
            unreachable!("polled only live preparations");
        };
        match measure(Stage::Collect, || job.collect()) {
            Ok((session, result)) => {
                slot.session = Some(session);
                if let Some(body) = result {
                    slot.state = State::Ready(contract, write, body);
                    if !self.timed {
                        let _ = self.events.try_send(Event::Prepared(index));
                    }
                } else {
                    self.order.retain(|&id| id != index);
                    write.reply.reply_errno(Errno::EAGAIN);
                    if self.timed && self.seal_pair {
                        self.drain();
                    }
                }
            }
            Err(error) => {
                eprintln!("write cohort result: {error}");
                self.order.retain(|&id| id != index);
                write.reply.reply_errno(Errno::EIO);
                if self.timed && self.seal_pair {
                    self.drain();
                }
            }
        }
        self.advance(adapter);
    }

    pub(in crate::fuse_vfs_adapter) fn lose(&mut self, adapter: &FuseVfsAdapter, index: usize) {
        let slot = &mut self.slots[index];
        if let State::Preparing(_, _, write) = std::mem::replace(&mut slot.state, State::Idle) {
            self.order.retain(|&id| id != index);
            write.reply.reply_errno(Errno::EIO);
            if self.timed && self.seal_pair {
                self.drain();
            }
        }
        self.advance(adapter);
    }

    fn advance(&mut self, adapter: &FuseVfsAdapter) {
        if self.seal_pair {
            let pair = self.order.front().zip(self.order.get(1)).filter(|&(&a, &b)| {
                matches!(self.slots[a].state, State::Ready(..))
                    && matches!(self.slots[b].state, State::Ready(..))
            });
            if let Some((&head, &tail)) = pair {
                return self.advance_pair(adapter, [head, tail]);
            }
            // Preserve the forced-pair timing control. The untimed arm
            // never waits for a peer just to save a seal.
            if self.timed {
                return;
            }
        }

        while let Some(head) = self.next_for_admission() {
            let slot = &mut self.slots[head];
            if !matches!(slot.state, State::Ready(..)) {
                return;
            }
            let State::Ready(contract, write, body) =
                std::mem::replace(&mut slot.state, State::Idle)
            else {
                unreachable!()
            };
            let verified = Probe::verify(
                &self.owner,
                self.predecessor.as_ref(),
                adapter,
                contract,
                &write,
                body,
            );
            self.finish_single(adapter, head, write, verified);
        }
    }

    fn finish_single(
        &mut self,
        adapter: &FuseVfsAdapter,
        index: usize,
        write: Write,
        verified: Result<VerifiedPreparation, Errno>,
    ) {
        let result = verified.and_then(|verified| {
            Probe::apply_verified(
                &self.owner,
                &mut self.quarantined,
                if self.predecessor.is_some() {
                    self.tail_cut
                } else {
                    MaterializationCut::None
                },
                adapter,
                &write,
                verified,
            )
        });
        match result {
            Ok(n) => {
                let slot = &mut self.slots[index];
                slot.state = State::AwaitSync(write.fh);
                if self.grouped && !self.seal_pair && self.predecessor.is_none() {
                    match measure(Stage::Predecessor, || self.owner.staged_shared_write(slot.inode)) {
                        Ok(proof) => self.predecessor = Some(proof),
                        Err(error) => {
                            eprintln!("write cohort staged predecessor: {error}");
                            self.fence();
                            write.reply.reply_errno(Errno::EIO);
                            return;
                        }
                    }
                }
                write.reply.written(n);
            }
            Err(errno) => {
                self.order.retain(|&id| id != index);
                write.reply.reply_errno(errno);
                if self.quarantined {
                    self.drain();
                }
            }
        }
    }

    fn advance_pair(&mut self, adapter: &FuseVfsAdapter, [head, tail]: [usize; 2]) {
        let [(first_contract, first, first_body), (second_contract, second, second_body)] =
            [head, tail].map(|id| {
                let State::Ready(contract, write, body) =
                    std::mem::replace(&mut self.slots[id].state, State::Idle)
                else {
                    unreachable!()
                };
                (contract, write, body)
            });
        let (first_verified, second_verified) = match (
            Probe::verify(&self.owner, None, adapter, first_contract, &first, first_body),
            Probe::verify(&self.owner, None, adapter, second_contract, &second, second_body),
        ) {
            (Ok(first), Ok(second)) => (first, second),
            (a, b) if self.timed => {
                self.order.clear();
                first.reply.reply_errno(a.err().unwrap_or(Errno::EAGAIN));
                second.reply.reply_errno(b.err().unwrap_or(Errno::EAGAIN));
                return;
            }
            (a, b) => {
                // At least one request failed before either reached dirty
                // admission. Return that error without discarding its peer.
                self.finish_single(adapter, head, first, a);
                self.finish_single(adapter, tail, second, b);
                return;
            }
        };
        let admitted = self.owner.with_shared_overwrite_admission(|| {
            let a = Probe::admit_verified(adapter, &first)?;
            let b = Probe::admit_verified(adapter, &second)?;
            Ok((a, b))
        });
        let result = admitted.and_then(|counts| {
            measure(Stage::Materialize, || {
                self.owner.seal_shared_overwrite_pair(
                    [
                        (first_verified, &first.data),
                        (second_verified, &second.data),
                    ],
                    self.tail_cut,
                )
            })
            .map_err(|error| {
                eprintln!("overwrite pair materialization: {error}");
                Errno::EIO
            })?;
            Ok(counts)
        });
        match result {
            Ok((a, b)) => {
                self.slots[head].state = State::AwaitSync(first.fh);
                self.slots[tail].state = State::AwaitSync(second.fh);
                if !self.timed {
                    let _ = self.events.try_send(Event::SealedPair);
                }
                first.reply.written(a);
                second.reply.written(b);
            }
            Err(errno) => {
                self.fence();
                first.reply.reply_errno(errno);
                second.reply.reply_errno(errno);
            }
        }
    }

    fn next_for_admission(&self) -> Option<usize> {
        // Both timed clients submit against the same starting root even
        // when a short codec job returns before the second FUSE request.
        if self.timed && self.order.len() < self.slots.len() {
            return None;
        }

        if self.seal_pair {
            return self.order.front().copied();
        }
        self.order.iter().copied().find(|&index| {
            !(self.grouped && matches!(self.slots[index].state, State::AwaitSync(_)))
        })
    }

    fn fence(&mut self) {
        self.owner.fence_shared_write_dispatch_error();
        self.quarantined = true;
        self.drain();
    }

    pub(in crate::fuse_vfs_adapter) fn sync(
        &mut self,
        adapter: &FuseVfsAdapter,
        ctx: &RequestCtx,
        ino: u64,
        fh: u64,
        datasync: bool,
        reply: ReplyEmpty,
    ) {
        let Some(&head) = self.order.front() else {
            return reply_empty_ok_or_errno(
                reply,
                if datasync {
                    adapter.dispatch_fdatasync(ctx, ino, fh)
                } else {
                    adapter.dispatch_fsync(ctx, ino, fh)
                },
            );
        };
        let matches_handle = |index: usize| {
            let slot = &self.slots[index];
            slot.inode.get() == ino
                && matches!(slot.state, State::AwaitSync(expected) if expected == fh)
        };
        if datasync
            || !(if self.grouped {
                self.order.iter().copied().any(matches_handle)
            } else {
                matches_handle(head)
            })
        {
            return reply.reply_errno(Errno::EBUSY);
        }
        let sync = if self.grouped {
            adapter
                .resolve_file_handle(ino, fh, 0)
                .and_then(|_| adapter.dispatch_syncfs(ctx))
        } else {
            adapter.dispatch_fsync(ctx, ino, fh)
        };
        match sync {
            Ok(()) => {
                self.predecessor = None;
                self.order.retain(|&index| {
                    let slot = &mut self.slots[index];
                    if matches!(slot.state, State::AwaitSync(_)) {
                        slot.state = State::Idle;
                        false
                    } else {
                        true
                    }
                });
                reply.ok();
                self.advance(adapter);
            }
            Err(errno) => {
                self.fence();
                reply.reply_errno(errno);
            }
        }
    }

    pub(in crate::fuse_vfs_adapter) fn sync_timed_group(
        &mut self,
        adapter: &FuseVfsAdapter,
        ctx: &RequestCtx,
    ) -> Result<(), Errno> {
        if !self.timed
            || self.order.len() != 2
            || !self
                .slots
                .iter()
                .all(|slot| matches!(slot.state, State::AwaitSync(_)))
        {
            return Err(Errno::EBUSY);
        }
        if let Err(errno) = adapter.dispatch_syncfs(ctx) {
            self.fence();
            return Err(errno);
        }
        self.drain();
        Ok(())
    }

    pub(in crate::fuse_vfs_adapter) fn closing(&mut self, fh: u64) {
        if self
            .slots
            .iter()
            .any(|slot| matches!(slot.state, State::AwaitSync(expected) if expected == fh))
        {
            self.fence();
        }
    }

    pub(in crate::fuse_vfs_adapter) fn drain(&mut self) {
        self.order.clear();
        self.predecessor = None;
        for slot in &mut self.slots {
            match std::mem::replace(&mut slot.state, State::Idle) {
                State::Preparing(_, _, write) | State::Ready(_, write, _) => {
                    write.reply.reply_errno(Errno::EIO)
                }
                _ => {}
            }
        }
    }
}

#[path = "cohort_mounts.rs"]
mod mounted;

pub(in crate::fuse_vfs_adapter) use timing::TimingSync;

#[path = "cohort_timing.rs"]
mod timing;
