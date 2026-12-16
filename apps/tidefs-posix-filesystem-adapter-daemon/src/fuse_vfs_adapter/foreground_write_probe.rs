// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{io, os::fd::BorrowedFd, path::PathBuf};
use tidefs_local_filesystem::{
    native_checkpoint_probe::shared_write::{
        MaterializationCut, StagedWrite, VerifiedPreparation, WriteContract,
    },
    SharedPoolDatasetOwner,
};
use tidefs_local_object_store::pool::{
    checkpoint_service_probe::PendingReservation,
    foreground_write_service_probe::{
        profile::{measure, Stage},
        WriteInFlight, WriteProbe, WriteSession, WriteSessionJob, WRITE_BYTES,
    },
};

struct Write {
    fh: u64,
    handle: EngineFileHandle,
    flags: WriteDispatchFlags,
    ctx: RequestCtx,
    data: Box<[u8]>,
    abort: fuser::AbortHandle,
    reply: ReplyWrite,
}

enum Pending {
    Grant(PendingReservation, Write),
    Codec(WriteInFlight, WriteContract, Write),
    Session(WriteSessionJob, WriteContract, Write),
}

enum Lane {
    OneShot(PathBuf),
    Persistent(Option<WriteSession>),
}

pub(super) struct Probe {
    owner: SharedPoolDatasetOwner,
    inode: InodeId,
    lane: Lane,
    next_mode: WriteProbe,
    submitted: Option<std::sync::mpsc::SyncSender<fuser::AbortHandle>>,
    cut: MaterializationCut,
    quarantined: bool,
    pending: Option<Pending>,
}

impl Probe {
    pub(super) fn targets(&self, ino: u64) -> bool {
        self.inode.get() == ino
    }

    pub(super) fn admit(&self, op: FuseAdmissionOp) -> Result<(), Errno> {
        if self.quarantined {
            return if matches!(
                op,
                FuseAdmissionOp::Release
                    | FuseAdmissionOp::Releasedir
                    | FuseAdmissionOp::Forget
                    | FuseAdmissionOp::BatchForget
            ) {
                Ok(())
            } else {
                Err(Errno::EIO)
            };
        }
        if self.pending.is_some()
            && (op.requires_writable_mount()
                || matches!(
                    op,
                    FuseAdmissionOp::Open
                        | FuseAdmissionOp::Fsync
                        | FuseAdmissionOp::Fsyncdir
                        | FuseAdmissionOp::Syncfs
                ))
        {
            return Err(Errno::EBUSY);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit(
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
        if self.pending.is_some() {
            return reply.reply_errno(Errno::EAGAIN);
        }
        let write =
            match Self::receive_write(adapter, req, ctx, ino, fh, offset, data, flags, reply) {
                Ok(write) => write,
                Err((errno, reply)) => return reply.reply_errno(errno),
            };
        match &mut self.lane {
            Lane::OneShot(endpoint) => match PendingReservation::connect(endpoint) {
                Ok(grant) => self.pending = Some(Pending::Grant(grant, write)),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    write.reply.reply_errno(Errno::EAGAIN)
                }
                Err(error) => {
                    eprintln!("write grant connect: {error}");
                    write.reply.reply_errno(Errno::EIO);
                }
            },
            Lane::Persistent(session) => {
                let Some(session) = session.take() else {
                    return write.reply.reply_errno(Errno::EIO);
                };
                match self.contract(adapter, &write) {
                    Ok(contract) => {
                        match session.submit(&write.data, contract.codec(), self.next_mode) {
                            Ok(job) => {
                                self.pending = Some(Pending::Session(job, contract, write));
                            }
                            Err(error) => {
                                eprintln!("persistent write submit: {error}");
                                write.reply.reply_errno(Errno::EIO);
                            }
                        }
                    }
                    Err(errno) => {
                        self.lane = Lane::Persistent(Some(session));
                        write.reply.reply_errno(errno);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn receive_write(
        adapter: &FuseVfsAdapter,
        req: &Request<'_>,
        ctx: &RequestCtx,
        ino: u64,
        fh: u64,
        offset: i64,
        data: &[u8],
        flags: WriteDispatchFlags,
        reply: ReplyWrite,
    ) -> Result<Write, (Errno, ReplyWrite)> {
        let check = || {
            if offset != 0
                || data.len() != WRITE_BYTES
                || flags.write & (FUSE_WRITE_CACHE | FUSE_WRITE_KILL_PRIV) != 0
                || adapter.timestamp_policy != TimestampPolicy::NoAtime
                || adapter.writeback_cache_enabled
                || adapter.block_volume.lock().unwrap().is_some()
            {
                return Err(Errno::EOPNOTSUPP);
            }
            let handle = adapter.resolve_file_handle(ino, fh, 0)?;
            if !open_flags_allow_write(handle.open_flags).unwrap_or(false) {
                return Err(Errno::EBADF);
            }
            if (handle.open_flags | flags.request_open) & (libc::O_APPEND | libc::O_DIRECT) as u32
                != 0
                || adapter.write_sync_datasync(handle.open_flags).is_some()
                || adapter.write_sync_datasync(flags.request_open).is_some()
            {
                return Err(Errno::EOPNOTSUPP);
            }
            let abort = req.abort_handle().ok_or(Errno::EIO)?;
            if abort.is_aborted() {
                return Err(Errno::EINTR);
            }
            Ok((handle, abort))
        };
        let (handle, abort) = match check() {
            Ok(value) => value,
            Err(errno) => return Err((errno, reply)),
        };
        Ok(Write {
            fh,
            handle,
            flags,
            ctx: ctx.clone(),
            data: data.into(),
            abort,
            reply,
        })
    }

    fn contract(&self, adapter: &FuseVfsAdapter, write: &Write) -> Result<WriteContract, Errno> {
        Self::recheck(adapter, write)?;
        self.owner
            .capture_shared_write(write.handle.inode_id)
            .map_err(|error| {
                eprintln!("write capture: {error}");
                Errno::EIO
            })
    }

    pub(super) fn completion_fd(&self) -> Option<BorrowedFd<'_>> {
        self.pending.as_ref().map(|pending| match pending {
            Pending::Grant(grant, _) => grant.completion_fd(),
            Pending::Codec(job, _, _) => job.completion_fd(),
            Pending::Session(job, _, _) => job.completion_fd(),
        })
    }

    fn recheck(adapter: &FuseVfsAdapter, write: &Write) -> Result<(), Errno> {
        if write.abort.is_aborted() {
            return Err(Errno::EINTR);
        }
        let current = adapter.resolve_file_handle(write.handle.inode_id.get(), write.fh, 0)?;
        if current != write.handle {
            return Err(Errno::EBADF);
        }
        let engine = adapter.engine.lock().unwrap();
        let attr = engine.getattr(current.inode_id, Some(&current), &write.ctx)?;
        let raw = attr.flags.to_raw_flags();
        enforce_immutable_guard(raw)?;
        enforce_append_only_write_guard(raw, false)?;
        Ok(())
    }

    pub(super) fn collect(&mut self, adapter: &FuseVfsAdapter) -> io::Result<()> {
        match self.pending.take().expect("write completion is armed") {
            Pending::Grant(grant, write) => {
                let request = (|| {
                    let reservation = match grant.collect() {
                        Ok(Some(granted)) => granted,
                        Ok(None) => return Err(Errno::EAGAIN),
                        Err(error) => {
                            eprintln!("write grant: {error}");
                            return Err(Errno::EIO);
                        }
                    };
                    let contract = self.contract(adapter, &write)?;
                    let job = WriteInFlight::submit(
                        reservation,
                        &write.data,
                        contract.codec(),
                        self.next_mode,
                    )
                    .map_err(|error| {
                        eprintln!("write submit: {error}");
                        Errno::EIO
                    })?;
                    Ok((job, contract))
                })();
                match request {
                    Ok((job, contract)) => {
                        self.next_mode = WriteProbe::Run;
                        if let Some(submitted) = self.submitted.take() {
                            let _ = submitted.try_send(write.abort.clone());
                        }
                        self.pending = Some(Pending::Codec(job, contract, write))
                    }
                    Err(errno) => write.reply.reply_errno(errno),
                }
            }
            Pending::Codec(mut job, contract, write) => match job.collect() {
                Ok(body) => self.finish(adapter, contract, write, body),
                Err(error) => {
                    eprintln!("write result: {error}");
                    write.reply.reply_errno(Errno::EIO);
                }
            },
            Pending::Session(job, contract, write) => match job.collect() {
                Ok((session, result)) => {
                    self.lane = Lane::Persistent(Some(session));
                    if let Some(body) = result {
                        self.next_mode = WriteProbe::Run;
                        self.finish(adapter, contract, write, body);
                    } else {
                        write.reply.reply_errno(Errno::EAGAIN);
                    }
                }
                Err(error) => {
                    eprintln!("persistent write result: {error}");
                    write.reply.reply_errno(Errno::EIO);
                }
            },
        }
        Ok(())
    }

    fn finish(
        &mut self,
        adapter: &FuseVfsAdapter,
        contract: WriteContract,
        write: Write,
        prepared: Vec<u8>,
    ) {
        let result = Self::apply(
            &self.owner,
            &mut self.quarantined,
            self.cut,
            None,
            adapter,
            contract,
            &write,
            prepared,
        );
        match result {
            Ok(n) => write.reply.written(n),
            Err(errno) => write.reply.reply_errno(errno),
        }
    }

    fn apply(
        owner: &SharedPoolDatasetOwner,
        quarantined: &mut bool,
        cut: MaterializationCut,
        predecessor: Option<&StagedWrite>,
        adapter: &FuseVfsAdapter,
        contract: WriteContract,
        write: &Write,
        prepared: Vec<u8>,
    ) -> Result<u32, Errno> {
        let verified = Self::verify(owner, predecessor, adapter, contract, write, prepared)?;
        Self::apply_verified(owner, quarantined, cut, adapter, write, verified)
    }

    fn verify(
        owner: &SharedPoolDatasetOwner,
        predecessor: Option<&StagedWrite>,
        adapter: &FuseVfsAdapter,
        contract: WriteContract,
        write: &Write,
        prepared: Vec<u8>,
    ) -> Result<VerifiedPreparation, Errno> {
        let verified =
            measure(Stage::Verify, || contract.verify(&write.data, prepared)).map_err(|error| {
                eprintln!("write verification: {error}");
                Errno::EIO
            })?;
        measure(Stage::Recheck, || {
            Self::recheck(adapter, write)?;
            match predecessor {
                Some(head) => owner.recheck_shared_write_successor(head, &verified),
                None => owner.recheck_shared_write(&verified),
            }
            .map_err(|error| {
                eprintln!("write contract recheck: {error}");
                Errno::EIO
            })
        })?;
        Ok(verified)
    }

    fn apply_verified(
        owner: &SharedPoolDatasetOwner,
        quarantined: &mut bool,
        cut: MaterializationCut,
        adapter: &FuseVfsAdapter,
        write: &Write,
        verified: VerifiedPreparation,
    ) -> Result<u32, Errno> {
        let written = match Self::admit_verified(adapter, write) {
            Ok(n) => n,
            Err(errno) => {
                *quarantined = owner.fence_shared_write_dispatch_error();
                return Err(errno);
            }
        };
        if let Err(error) = measure(Stage::Materialize, || {
            owner.materialize_shared_write(verified, &write.data, cut)
        }) {
            *quarantined = true;
            eprintln!("write materialization: {error}");
            return Err(Errno::EIO);
        }
        Ok(written)
    }

    fn admit_verified(adapter: &FuseVfsAdapter, write: &Write) -> Result<u32, Errno> {
        // The native WRITE still uses ordinary VFS admission,
        // quota, dirty tracking and the original payload.
        match measure(Stage::Admit, || {
            adapter.dispatch_write_with_request_flags(
                &write.ctx,
                write.handle.inode_id.get(),
                write.fh,
                0,
                &write.data,
                write.flags,
            )
        }) {
            Ok(n) if n as usize == WRITE_BYTES => Ok(n),
            result => Err(result.err().unwrap_or(Errno::EIO)),
        }
    }

    pub(super) fn lose_source(&mut self) {
        if let Some(
            Pending::Grant(_, write) | Pending::Codec(_, _, write) | Pending::Session(_, _, write),
        ) = self.pending.take()
        {
            write.reply.reply_errno(Errno::EIO);
        }
    }
}

#[path = "foreground_write_probe/mounts.rs"]
mod mounts;

#[path = "foreground_write_probe/cohort.rs"]
pub(super) mod cohort;
