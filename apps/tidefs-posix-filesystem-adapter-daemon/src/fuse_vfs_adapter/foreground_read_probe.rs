// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::io;
use std::os::fd::BorrowedFd;
use tidefs_local_filesystem::native_checkpoint_probe::RemoteFileRead;
use tidefs_local_filesystem::SharedPoolDatasetOwner;
use tidefs_local_object_store::pool::{
    checkpoint_service_probe::Reservation, foreground_read_service_probe::ReadProbe,
};

pub(super) struct Probe {
    owner: SharedPoolDatasetOwner,
    inode: InodeId,
    reservation: Option<Reservation>,
    mode: ReadProbe,
    checkpoint_inode: Option<InodeId>,
    pending: Option<(RemoteFileRead, Option<ReplyData>)>,
}

impl Probe {
    pub(super) fn targets(&self, ino: u64, size: u32) -> bool {
        if self.inode.get() == ino {
            eprintln!("foreground read kernel request size={size}");
        }
        self.inode.get() == ino && size == 128 * 1024
    }

    pub(super) fn admit(&self, op: FuseAdmissionOp) -> Result<(), Errno> {
        if self.pending.is_some()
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
        self.pending.is_some()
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
        let admitted = (|| {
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
            adapter
                .engine
                .lock()
                .unwrap()
                .getattr(handle.inode_id, Some(&handle), ctx)?;
            let reservation = self.reservation.take().ok_or(Errno::EAGAIN)?;
            self.owner
                .submit_native_read_probe(
                    handle.inode_id,
                    handle.fh_id.0,
                    plan.offset,
                    plan.size as usize,
                    reservation,
                    self.mode,
                )
                .map_err(|error| {
                    eprintln!("foreground read plan: {error}");
                    Errno::EIO
                })?
                .ok_or(Errno::EOPNOTSUPP)
        })();
        match admitted {
            Ok(read) => self.pending = Some((read, Some(reply))),
            Err(errno) => {
                eprintln!("foreground read admission: {errno:?}");
                reply.reply_errno(errno);
            }
        }
    }

    pub(super) fn completion_fd(&self) -> Option<BorrowedFd<'_>> {
        self.pending
            .as_ref()
            .and_then(|(read, reply)| reply.as_ref().map(|_| read.completion_fd()))
    }

    pub(super) fn collect(&mut self) -> io::Result<()> {
        let (read, reply) = self
            .pending
            .as_mut()
            .expect("only a submitted read can wake");
        let bytes = read
            .collect()
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("unsupported redirected read result"))?;
        reply.take().unwrap().data(&bytes);
        self.pending.take();
        Ok(())
    }

    pub(super) fn lose_source(&mut self) {
        if let Some((_, Some(reply))) = self
            .pending
            .as_mut()
            .map(|(read, reply)| (read, reply.take()))
        {
            reply.reply_errno(Errno::EIO);
        }
    }

    pub(super) fn drain(&mut self) {
        self.lose_source();
        if let Some((mut read, _)) = self.pending.take() {
            read.wait_terminal()
                .expect("trusted read provider must drop member before custody");
        }
    }
}

#[path = "foreground_read_probe/mounts.rs"]
mod mounts;
