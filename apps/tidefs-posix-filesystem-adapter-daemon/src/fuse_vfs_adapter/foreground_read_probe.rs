// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::io;
use std::os::fd::BorrowedFd;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tidefs_local_filesystem::native_checkpoint_probe::RemoteFileRead;
use tidefs_local_filesystem::SharedPoolDatasetOwner;
use tidefs_local_object_store::pool::{
    checkpoint_service_probe::{PendingReservation, Reservation},
    foreground_read_service_probe::ReadProbe,
};

enum Admission {
    Reserved(Option<Reservation>),
    OnDemand(PathBuf),
}

struct RequestPlan {
    handle: EngineFileHandle,
    fh: u64,
    ctx: RequestCtx,
    offset: u64,
    len: usize,
    began: Instant,
    reply: ReplyData,
}

struct Waiting {
    source: PendingReservation,
    request: RequestPlan,
}

struct Running {
    read: RemoteFileRead,
    reply: Option<ReplyData>,
    sent: Instant,
}

#[derive(Default)]
struct Timings {
    started: u64,
    accepted: u64,
    completed: u64,
    refused: u64,
    admit: Duration,
    prepare: Duration,
    transfer: Duration,
    verify: Duration,
}

pub(super) struct Probe {
    owner: SharedPoolDatasetOwner,
    inode: InodeId,
    admission: Admission,
    mode: ReadProbe,
    checkpoint_inode: Option<InodeId>,
    waiting: Option<Waiting>,
    running: Option<Running>,
    timings: Option<Timings>,
}

impl Probe {
    pub(super) fn targets(&self, ino: u64, size: u32) -> bool {
        self.inode.get() == ino && size == 128 * 1024
    }

    pub(super) fn admit(&self, op: FuseAdmissionOp) -> Result<(), Errno> {
        if self.pending()
            && (op.requires_writable_mount()
                || matches!(
                    op,
                    FuseAdmissionOp::Fsyncdir | FuseAdmissionOp::Syncfs | FuseAdmissionOp::Open
                ))
        {
            return Err(Errno::EBUSY);
        }
        Ok(())
    }

    pub(super) fn pending(&self) -> bool {
        self.running.is_some() || self.waiting.is_some()
    }

    pub(super) fn blocks_fsync(&self, ino: u64) -> bool {
        self.pending() && self.checkpoint_inode.map(InodeId::get) != Some(ino)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit(
        &mut self,
        adapter: &FuseVfsAdapter,
        ctx: &RequestCtx,
        ino: u64,
        fh: u64,
        offset: i64,
        size: u32,
        lock_owner: Option<u64>,
        reply: ReplyData,
    ) {
        let began = Instant::now();
        if self.pending() {
            return reply.reply_errno(Errno::EAGAIN);
        }
        if let Some(timing) = &mut self.timings {
            timing.started += 1;
        }
        let validate = || {
            let (handle, fuse) = adapter.file_handles.lock().unwrap().resolve_with_flags(
                ino,
                fh,
                lock_owner.unwrap_or(0),
            )?;
            if adapter.timestamp_policy != TimestampPolicy::NoAtime
                || adapter.writeback_cache_enabled
                || fuse & fuser::consts::FOPEN_DIRECT_IO == 0
                || handle.open_flags & libc::O_DIRECT as u32 == 0
            {
                return Err(Errno::EOPNOTSUPP);
            }
            let plan = plan_fuse_read_dispatch(
                ino,
                fh,
                offset,
                size,
                handle.open_flags as i32,
                lock_owner,
            )?;
            if plan.offset % DIRECT_IO_ALIGNMENT != 0
                || u64::from(plan.size) % DIRECT_IO_ALIGNMENT != 0
            {
                return Err(Errno::EINVAL);
            }
            Ok((handle, plan))
        };
        let (handle, plan) = match validate() {
            Ok(valid) => valid,
            Err(errno) => return reply.reply_errno(errno),
        };
        let request = RequestPlan {
            handle,
            fh,
            ctx: ctx.clone(),
            offset: plan.offset,
            len: plan.size as usize,
            began,
            reply,
        };
        match &mut self.admission {
            Admission::Reserved(reserved) => {
                let Some(reservation) = reserved.take() else {
                    return request.reply.reply_errno(Errno::EAGAIN);
                };
                self.start(adapter, request, reservation);
            }
            Admission::OnDemand(path) => match PendingReservation::connect(path) {
                Ok(source) => self.waiting = Some(Waiting { source, request }),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => self.refuse(request),
                Err(error) => {
                    eprintln!("foreground read connect: {error}");
                    request.reply.reply_errno(Errno::EIO);
                }
            },
        }
    }

    fn refuse(&mut self, request: RequestPlan) {
        if let Some(timing) = &mut self.timings {
            timing.refused += 1;
        }
        request.reply.reply_errno(Errno::EAGAIN);
    }

    fn start(&mut self, adapter: &FuseVfsAdapter, request: RequestPlan, reservation: Reservation) {
        let granted = Instant::now();
        let prepare = || {
            let handle = request.handle;
            let seen = adapter.resolve_file_handle(
                handle.inode_id.get(),
                request.fh,
                handle.lock_owner,
            )?;
            if seen != handle {
                return Err(Errno::EBADF);
            }
            adapter
                .engine
                .lock()
                .unwrap()
                .getattr(handle.inode_id, Some(&handle), &request.ctx)?;
            self.owner
                .submit_native_read_probe(
                    handle.inode_id,
                    handle.fh_id.0,
                    request.offset,
                    request.len,
                    reservation,
                    self.mode,
                )
                .map_err(|error| {
                    eprintln!("foreground read plan: {error}");
                    Errno::EIO
                })?
                .ok_or(Errno::EOPNOTSUPP)
        };
        match prepare() {
            Ok(read) => {
                let sent = Instant::now();
                if let Some(timing) = &mut self.timings {
                    timing.accepted += 1;
                    timing.admit += granted - request.began;
                    timing.prepare += sent - granted;
                }
                self.running = Some(Running {
                    read,
                    reply: Some(request.reply),
                    sent,
                });
            }
            Err(errno) => request.reply.reply_errno(errno),
        }
    }

    pub(super) fn completion_fd(&self) -> Option<BorrowedFd<'_>> {
        if let Some(waiting) = &self.waiting {
            return Some(waiting.source.completion_fd());
        }
        self.running
            .as_ref()
            .and_then(|running| running.reply.as_ref().map(|_| running.read.completion_fd()))
    }

    pub(super) fn collect(&mut self, adapter: &FuseVfsAdapter) -> io::Result<()> {
        if let Some(Waiting { source, request }) = self.waiting.take() {
            match source.collect() {
                Ok(Some(reservation)) => self.start(adapter, request, reservation),
                Ok(None) => self.refuse(request),
                Err(error) => {
                    eprintln!("foreground read grant: {error}");
                    request.reply.reply_errno(Errno::EIO);
                }
            }
            return Ok(());
        }
        let running = self
            .running
            .as_mut()
            .expect("only a submitted read can wake");
        let ready = Instant::now();
        let bytes = running
            .read
            .collect()
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("unsupported redirected read result"))?;
        running.reply.take().unwrap().data(&bytes);
        if let Some(timing) = &mut self.timings {
            timing.completed += 1;
            timing.transfer += ready - running.sent;
            timing.verify += ready.elapsed();
        }
        self.running.take();
        Ok(())
    }

    pub(super) fn lose_source(&mut self) {
        if let Some(waiting) = self.waiting.take() {
            waiting.request.reply.reply_errno(Errno::EIO);
        }
        if let Some(reply) = self
            .running
            .as_mut()
            .and_then(|running| running.reply.take())
        {
            reply.reply_errno(Errno::EIO);
        }
    }

    pub(super) fn drain(&mut self) {
        self.lose_source();
        if let Some(mut running) = self.running.take() {
            running
                .read
                .wait_terminal()
                .expect("trusted read provider must drop member before custody");
        }
        if let Some(timing) = &self.timings {
            eprintln!("read stages started={} admitted={} completed={} refused={} admit_ns={} prepare_ns={} transfer_ns={} verify_ns={}",
                timing.started, timing.accepted, timing.completed, timing.refused, timing.admit.as_nanos(),
                timing.prepare.as_nanos(), timing.transfer.as_nanos(), timing.verify.as_nanos());
        }
    }
}

#[path = "foreground_read_probe/mounts.rs"]
mod mounts;
