// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::dispatch_helpers::ReplyError;

use super::{open_flags_allow_write, AbortHandle, EngineFileHandle, Errno, FuseVfsAdapter,
    ReplyWrite, Request, RequestCtx, WriteDispatchFlags};
use std::{io, os::fd::BorrowedFd, path::Path, time::Instant};
use tidefs_local_object_store::host_write_ingress::{Lease, Pending, MAX_BODY};

pub(super) struct HostedIngress {
    lease: Lease,
    pending: Option<HostedWrite>,
    poisoned: bool,
}

struct HostedWrite {
    ticket: Pending,
    unique: u64,
    inode: u64,
    fh: u64,
    handle: EngineFileHandle,
    offset: i64,
    ctx: RequestCtx,
    flags: WriteDispatchFlags,
    bytes: Box<[u8]>,
    abort: AbortHandle,
    reply: Option<ReplyWrite>,
    started: Instant,
}

impl HostedIngress {
    pub(super) fn completion_fd(&self) -> Option<BorrowedFd<'_>> {
        Some(self.pending.as_ref()?.ticket.fd())
    }

    pub(super) fn interrupt(&mut self, unique: u64) -> bool {
        if let Some(row) = self.pending.as_mut().filter(|row| row.unique == unique) {
            if let Some(reply) = row.reply.take() {
                reply.reply_errno(Errno::EINTR);
            }
            // The packet and slot are still owned by the outstanding operation.
            return true;
        }
        false
    }

    pub(super) fn stop(&mut self) {
        if let Some(row) = self.pending.take() {
            self.poisoned = true;
            if let Some(reply) = row.reply { reply.reply_errno(Errno::EIO); }
        }
    }
}

impl FuseVfsAdapter {
    pub(crate) fn enable_hosted_write_ingress(&mut self, directory: &Path, slot: usize) -> io::Result<()> {
        let lease = Lease::open(directory, slot)?;
        self.hosted_ingress = Some(HostedIngress { lease, pending: None, poisoned: false });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn post_hosted_write(
        &mut self, req: &Request<'_>, inode: u64, fh: u64, offset: i64, data: &[u8],
        ctx: RequestCtx, flags: WriteDispatchFlags, reply: ReplyWrite, started: Instant,
    ) {
        let admitted = (|| {
            self.check_not_read_only()?;
            let handle = self.resolve_file_handle(inode, fh, 0)?;
            if !open_flags_allow_write(handle.open_flags).unwrap_or(false) {
                return Err(Errno::EBADF);
            }
            // Refuse unqualified shapes rather than bypassing an enabled lane.
            if data.is_empty() || data.len() > MAX_BODY || offset < 0 || (flags.write & super::FUSE_WRITE_CACHE) != 0
                || ((handle.open_flags | flags.request_open)
                    & (libc::O_APPEND | libc::O_SYNC | libc::O_DSYNC | libc::O_DIRECT) as u32) != 0
            {
                return Err(Errno::from_raw(libc::EOPNOTSUPP as u16));
            }
            let abort = req.abort_handle().ok_or(Errno::EIO)?;
            let lane = self.hosted_ingress.as_mut().expect("enabled WRITE ingress");
            if lane.poisoned { return Err(Errno::EIO); }
            if lane.pending.is_some() { return Err(Errno::EAGAIN); }
            let ticket = lane.lease.post(req.unique(), data).map_err(|error| {
                // No retry on an uncertain post. Keep the reservation until teardown.
                lane.poisoned = true;
                if error.kind() == io::ErrorKind::WouldBlock { Errno::EAGAIN } else { Errno::EIO }
            })?;
            Ok((ticket, handle, abort))
        })();
        match admitted {
            Ok((ticket, handle, abort)) => {
                self.hosted_ingress.as_mut().unwrap().pending = Some(HostedWrite {
                    ticket, unique: req.unique(), inode, fh, handle, offset, ctx, flags,
                    bytes: data.into(), abort, reply: Some(reply), started,
                });
            }
            Err(error) => reply.reply_errno(error),
        }
    }

    pub(super) fn collect_hosted_write(&mut self) {
        let lane = self.hosted_ingress.as_mut().expect("WRITE completion source");
        let row = lane.pending.take().expect("pending WRITE");
        let result = match row.ticket.collect(row.unique, &row.bytes) {
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {
                lane.pending = Some(row);
                return;
            }
            Err(_) => {
                lane.poisoned = true;
                Err(Errno::EIO)
            }
            Ok(()) if row.reply.is_none() => return,
            Ok(()) if row.abort.is_aborted() => Err(Errno::EINTR),
            Ok(()) if self.resolve_file_handle(row.inode, row.fh, 0) != Ok(row.handle) => Err(Errno::EBADF),
            Ok(()) => self.dispatch_write_with_request_flags(&row.ctx, row.inode, row.fh,
                row.offset, &row.bytes, row.flags),
        };
        crate::observability::HIST_WRITE.record(row.started.elapsed());
        if let Some(reply) = row.reply {
            match result {
                Ok(written) => reply.written(written),
                Err(error) => reply.reply_errno(error),
            }
        }
    }
}
