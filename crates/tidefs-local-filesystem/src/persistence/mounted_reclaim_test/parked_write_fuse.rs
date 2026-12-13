// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::admission::{LocalAdmissionPermit, LocalWriteAdmission};
use std::sync::Mutex;
use tidefs_pool_runtime::{ParkedFileWrite, ParkedFileWriteSlot};

pub(super) struct InterruptSignal(nix::sys::signal::SigAction);

impl InterruptSignal {
    pub(super) fn install() -> Self {
        use nix::sys::signal::{sigaction, SaFlags, SigAction, SigHandler, SigSet};
        extern "C" fn noop(_: libc::c_int) {}
        let action = SigAction::new(SigHandler::Handler(noop), SaFlags::empty(), SigSet::empty());
        // This ignored test runs in its own process. The C ABI handler does
        // nothing and does not request automatic syscall restart.
        Self(unsafe { sigaction(Signal::SIGUSR1, &action) }.unwrap())
    }
}

impl Drop for InterruptSignal {
    fn drop(&mut self) {
        // Restore the exact previous handler after all signalled tasks joined.
        let _ = unsafe { nix::sys::signal::sigaction(Signal::SIGUSR1, &self.0) };
    }
}

pub(super) struct AcceptedWrite {
    pub(super) permit: LocalAdmissionPermit,
    pub(super) credit: ParkedFileWrite,
    pub(super) bytes: [u8; NEW.len()],
    pub(super) reply: ReplyWrite,
    pub(super) abort: AbortHandle,
    pub(super) unique: u64,
}

pub(super) struct Intake {
    pub(super) issuer: LocalWriteAdmission,
    pub(super) slot: Option<ParkedFileWriteSlot>,
    pub(super) cost: u64,
    pub(super) gate_observed: bool,
}

pub(super) struct Carrier {
    pub(super) intake: Arc<Mutex<Option<Intake>>>,
    pub(super) sync: SyncSender<(u64, ReplyEmpty)>,
    pub(super) writes: SyncSender<AcceptedWrite>,
    pub(super) opened: [bool; 2],
}

impl Carrier {
    fn slot(ino: u64) -> Option<usize> {
        match ino {
            SYNC => Some(0),
            MAPPED => Some(1),
            _ => None,
        }
    }

    fn owns(&self, ino: u64, fh: u64) -> bool {
        ino == fh && Self::slot(ino).is_some_and(|i| self.opened[i])
    }
}

impl Filesystem for Carrier {
    fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let ino = match (parent, name.to_str()) {
            (1, Some("earlier")) => SYNC,
            (1, Some("later")) => MAPPED,
            _ => return reply.error(libc::ENOENT),
        };
        reply.entry(&Duration::ZERO, &attr(ino), 0);
    }

    fn getattr(&mut self, _: &Request<'_>, ino: u64, reply: ReplyAttr) {
        if ino != 1 && Self::slot(ino).is_none() {
            return reply.error(libc::ENOENT);
        }
        reply.attr(&Duration::ZERO, &attr(ino));
    }

    fn open(&mut self, _: &Request<'_>, ino: u64, flags: i32, reply: ReplyOpen) {
        let Some(i) = Self::slot(ino) else { return reply.error(libc::ENOENT); };
        if flags & libc::O_ACCMODE != libc::O_WRONLY
            || flags & (libc::O_APPEND | libc::O_TRUNC | libc::O_SYNC) != 0
            || self.opened[i]
        {
            return reply.error(libc::EOPNOTSUPP);
        }
        self.opened[i] = true;
        reply.opened(ino, fuser::consts::FOPEN_DIRECT_IO);
    }

    fn write(
        &mut self, req: &Request<'_>, ino: u64, fh: u64, offset: i64,
        bytes: &[u8], write_flags: u32, flags: i32, _: Option<u64>, reply: ReplyWrite,
    ) {
        if ino != MAPPED || !self.owns(ino, fh) || offset != 0 || bytes.len() != NEW.len()
            || write_flags & !fuser::write::FUSE_WRITE_LOCKOWNER != 0
            || flags & (libc::O_APPEND | libc::O_SYNC) != 0
        {
            eprintln!("declined kernel WRITE unique={} ino={ino} fh={fh} offset={offset} len={} write_flags={write_flags:#x} flags={flags:#x}", req.unique(), bytes.len());
            return reply.error(libc::EINVAL);
        }
        let mut intake = self.intake.lock().unwrap();
        let Some(intake) = intake.as_mut().filter(|intake| intake.gate_observed) else {
            return reply.error(libc::EAGAIN);
        };
        let Some(slot) = intake.slot.take() else { return reply.error(libc::EAGAIN); };
        let Ok(permit) = intake.issuer.try_admit_dirty_write(bytes.len() as u64, 1) else {
            return reply.error(libc::ENOSPC);
        };
        let Some(credit) = slot.take(intake.cost) else {
            intake.issuer.release(permit).unwrap();
            return reply.error(libc::EAGAIN);
        };
        // The receive buffer is recycled by the next request. Copy once,
        // after both bounded charges, and retain the original kernel reply.
        let bytes = bytes.try_into().expect("bounded write length");
        let abort = req.abort_handle().expect("test session tracks admitted WRITEs");
        let accepted = AcceptedWrite { permit, credit, bytes, reply, abort, unique: req.unique() };
        if let Err(error) = self.writes.try_send(accepted) {
            let (mpsc::TrySendError::Full(accepted) | mpsc::TrySendError::Disconnected(accepted)) = error;
            intake.issuer.release(accepted.permit).unwrap();
            accepted.reply.error(libc::EIO);
            return;
        }
        eprintln!("admitted kernel WRITE unique={} ino={ino} fh={fh} offset={offset}", req.unique());
    }

    fn fsync(&mut self, req: &Request<'_>, ino: u64, fh: u64, datasync: bool, reply: ReplyEmpty) {
        if datasync || !self.owns(ino, fh) {
            return reply.error(libc::EBADF);
        }
        eprintln!("received kernel FSYNC unique={} ino={ino} fh={fh}", req.unique());
        if let Err(error) = self.sync.try_send((ino, reply)) {
            let (mpsc::TrySendError::Full((_, reply)) | mpsc::TrySendError::Disconnected((_, reply))) = error;
            reply.error(libc::EAGAIN);
        }
    }

    fn flush(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: u64, reply: ReplyEmpty) {
        if self.owns(ino, fh) { reply.ok(); } else { reply.error(libc::EBADF); }
    }

    fn release(
        &mut self, _: &Request<'_>, ino: u64, fh: u64, _: i32, _: Option<u64>, _: bool,
        reply: ReplyEmpty,
    ) {
        if self.owns(ino, fh) {
            self.opened[Self::slot(ino).unwrap()] = false;
            reply.ok();
        } else {
            reply.error(libc::EBADF);
        }
    }
}
