// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable compact fixture on the native FUSE session.

use super::publisher::Control;
#[path = "compact_trace.rs"]
mod trace;
use fuser::{
    FileAttr, FileType, Filesystem, KernelConfig, MountOption, ReplyAttr, ReplyData,
    ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyWrite, Request, Session,
};
use rustix::event::{poll, PollFd, PollFlags};
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsStr,
    io,
    os::fd::BorrowedFd,
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};
use tidefs_canonical_frame::{
    overwrite_arena::{Identity, GRAIN_BYTES},
    DatasetId,
};
use tidefs_pool_import::overwrite_arena::compact_qa::{
    Completed, MountedRead, MountedWrite, Placement, Publication, ReadResult, Reader, WriteResult,
    MAX_WRITE_FLIGHTS,
};
use trace::{Timing, Trace};

const ROOT: u64 = 1;
const FILES: [(u64, &str, u64); 2] = [(2, "alpha", 2 * GRAIN_BYTES), (3, "beta", GRAIN_BYTES)];
const MAX_HANDLES: usize = 64;
const MAX_SYNC_WAITERS: usize = 8;

struct Job {
    fh: u64,
    ino: u64,
    clip: std::ops::Range<usize>,
    read: MountedRead,
    reply: ReplyData,
}

struct Buffered {
    mapping: usize,
    bytes: Box<[u8]>,
}

impl Buffered {
    fn width(&self) -> usize {
        self.bytes.len() / GRAIN_BYTES as usize
    }

    fn read(&self, mapping: usize, start: u64, count: u64) -> Option<&[u8]> {
        let grain = mapping.checked_sub(self.mapping)?;
        if grain >= self.width() {
            return None;
        }
        let start = grain * GRAIN_BYTES as usize + start as usize;
        Some(&self.bytes[start..start + count as usize])
    }
}

enum WriteReply {
    Durable(ReplyWrite),
    Buffered(Buffered),
}

struct WriteJob {
    ino: u64,
    count: u32,
    reply: WriteReply,
    phase: WritePhase,
    sync: [Option<ReplyEmpty>; MAX_SYNC_WAITERS],
    timing: Timing,
}

enum WritePhase {
    Body(MountedWrite),
    Ready(Placement),
    Publishing,
}

struct Mount {
    reader: Option<Reader>,
    sockets: PathBuf,
    handles: BTreeMap<u64, (u64, i32)>,
    next: u64,
    reads: [Option<Job>; 2],
    fenced: bool,
    writes: VecDeque<WriteJob>,
    write_limit: usize,
    checkpoint_group: bool,
    buffered: bool,
    cover: bool,
    covering: Option<ReplyEmpty>,
    parked: [Option<Buffered>; 2],
    control: Option<Control<Publication, io::Result<Completed>>>,
    trace: Option<Trace>,
}

fn attr(ino: u64, writable: bool) -> Option<FileAttr> {
    let (kind, len, perm, nlink) = if ino == ROOT {
        (FileType::Directory, 0, 0o555, 2)
    } else {
        (
            FileType::RegularFile,
            FILES.iter().find(|f| f.0 == ino)?.2,
            if writable { 0o644 } else { 0o444 },
            1,
        )
    };
    Some(FileAttr {
        ino,
        size: len,
        blocks: len / 512,
        atime: UNIX_EPOCH,
        mtime: UNIX_EPOCH,
        ctime: UNIX_EPOCH,
        crtime: UNIX_EPOCH,
        kind,
        perm,
        nlink,
        uid: 0,
        gid: 0,
        rdev: 0,
        blksize: GRAIN_BYTES as u32,
        flags: 0,
    })
}

impl Mount {
    fn handle(&self, ino: u64, fh: u64) -> Option<i32> {
        self.handles
            .get(&fh)
            .and_then(|&(inode, flags)| (ino == inode).then_some(flags))
    }

    fn sync(&mut self, ino: u64, fh: u64, reply: ReplyEmpty) {
        if self.fenced {
            reply.error(libc::EIO);
            return;
        }
        if self.handle(ino, fh).is_none() {
            reply.error(libc::EBADF);
            return;
        }
        if let Some(write) = self.writes.iter_mut().find(|job| job.ino == ino) {
            if let Some(slot) = write.sync.iter_mut().find(|slot| slot.is_none()) {
                *slot = Some(reply);
            } else {
                reply.error(libc::EAGAIN);
            }
        } else if self.parked[(ino - 2) as usize].is_some() {
            match self.post_parked(ino) {
                Ok(true) => self.writes.back_mut().expect("posted edit").sync[0] = Some(reply),
                Ok(false) => reply.error(libc::EAGAIN),
                Err(error) => {
                    eprintln!("compact funded WRITE drain: {error}");
                    self.fence();
                    reply.error(libc::EIO);
                }
            }
        } else {
            reply.ok();
        }
    }

    fn cover(&mut self, reply: ReplyEmpty) {
        if !self.cover {
            reply.error(libc::EOPNOTSUPP);
        } else if self.fenced {
            reply.error(libc::EIO);
        } else if !self.writes.is_empty() || self.covering.is_some() {
            // No room for a different cut while another edit owns the
            // publisher. Do not silently include or replace its bytes.
            reply.error(libc::EAGAIN);
        } else {
            for (ino, _, _) in FILES {
                if self.parked[(ino - 2) as usize].is_none() {
                    continue;
                }
                match self.post_parked(ino) {
                    Ok(true) => {}
                    Ok(false) => {
                        // Some work may already have posted. The caller can
                        // retry; this request does not report it durable.
                        reply.error(libc::EAGAIN);
                        return;
                    }
                    Err(error) => {
                        eprintln!("compact covering drain: {error}");
                        self.fence();
                        reply.error(libc::EIO);
                        return;
                    }
                }
            }
            if self.writes.is_empty() {
                reply.ok();
            } else {
                self.covering = Some(reply);
            }
        }
    }

    fn post_parked(&mut self, ino: u64) -> io::Result<bool> {
        let slot = &mut self.parked[(ino - 2) as usize];
        let parked = slot.as_ref().expect("funded edit");
        let reader = self.reader.as_mut().expect("compact owner");
        let Some(body) = reader.submit_write(&self.sockets, parked.mapping, &parked.bytes, false)? else {
            return Ok(false);
        };
        let buffered = slot.take().expect("funded edit");
        self.writes.push_back(WriteJob {
            ino,
            count: buffered.bytes.len() as u32,
            reply: WriteReply::Buffered(buffered),
            phase: WritePhase::Body(body),
            sync: std::array::from_fn(|_| None),
            timing: Timing::default(),
        });
        Ok(true)
    }


    fn settle_write(job: WriteJob, error: Option<i32>) {
        if let WriteReply::Durable(reply) = job.reply {
            if let Some(errno) = error {
                reply.error(errno);
            } else {
                reply.written(job.count);
            }
        }
        Self::settle_syncs(job.sync, error);
    }

    fn settle_syncs(syncs: [Option<ReplyEmpty>; MAX_SYNC_WAITERS], error: Option<i32>) {
        for sync in syncs.into_iter().flatten() {
            if let Some(errno) = error {
                sync.error(errno);
            } else {
                sync.ok();
            }
        }
    }

    fn fence(&mut self) {
        self.fenced = true;
        if let Some(reply) = self.covering.take() {
            reply.error(libc::EIO);
        }
        for job in self.writes.drain(..) {
            Self::settle_write(job, Some(libc::EIO));
        }
    }

    fn poll_writes(&mut self, publication_ready: bool) -> io::Result<()> {
        let mut i = 0;
        while i < self.writes.len() {
            let WritePhase::Body(body) = &self.writes[i].phase else {
                i += 1;
                continue;
            };
            match body.poll()? {
                None => {}
                Some(WriteResult::Ready(placement)) => {
                    let job = &mut self.writes[i];
                    job.timing.ready = trace::now_if(self.trace.is_some());
                    job.phase = WritePhase::Ready(placement);
                }
                Some(WriteResult::Busy) => {
                    if matches!(self.writes[i].reply, WriteReply::Buffered(_)) {
                        // This already acknowledged edit held prepaid credit.
                        // Do not burn further sequence numbers retrying it.
                        return Err(io::Error::other("prepaid buffered WRITE refused"));
                    }
                    self.reader
                        .as_mut()
                        .expect("compact owner")
                        .cancel_busy(body.order())?;
                    Self::settle_write(
                        self.writes.remove(i).expect("settled flight"),
                        Some(libc::EAGAIN),
                    );
                    continue;
                }
                Some(WriteResult::Failed) => return Err(io::Error::other("compact body failed")),
            }
            i += 1;
        }
        if publication_ready {
            let result = self
                .control
                .as_mut()
                .expect("compact publisher")
                .collect()?;
            if self.fenced {
                return Ok(());
            }
            let done = result?;
            let width = done.width();
            if self.writes.len() < width
                || !self
                    .writes
                    .iter()
                    .take(width)
                    .all(|job| matches!(job.phase, WritePhase::Publishing))
            {
                return Err(io::Error::other(
                    "compact completion has no matching publishing prefix",
                ));
            }
            let generation = done.generation();
            self.reader
                .as_mut()
                .expect("compact owner")
                .collect_publication(done)?;
            for job in self.writes.drain(..width) {
                let row = self
                    .trace
                    .as_ref()
                    .map(|_| job.timing.row(generation, job.ino, job.count));
                Self::settle_write(job, None);
                if let (Some(row), Some(trace)) = (row, &mut self.trace) {
                    trace.record(row);
                }
            }
        }
        if self.writes.is_empty() {
            if let Some(reply) = self.covering.take() {
                reply.ok();
            }
        }
        // Unlike per-file sync, this request already covers both jobs. A
        // completed head need not become durable before the covered tail.
        let group = self.checkpoint_group;
        if group && self.covering.is_some()
            && self.writes.iter().any(|job| matches!(job.phase, WritePhase::Body(_)))
        {
            return Ok(());
        }
        if self
            .writes
            .front()
            .is_some_and(|job| matches!(job.phase, WritePhase::Ready(_)))
        {
            let (first, second) = {
                let mut ready = |index: usize| {
                    let job = self.writes.get_mut(index)?;
                    if !matches!(job.phase, WritePhase::Ready(_)) {
                        return None;
                    }
                    let WritePhase::Ready(placement) =
                        std::mem::replace(&mut job.phase, WritePhase::Publishing)
                    else {
                        unreachable!()
                    };
                    job.timing.eligible = trace::now_if(self.trace.is_some());
                    Some(placement)
                };
                let first = ready(0).expect("ready compact head");
                let second = if self.checkpoint_group { ready(1) } else { None };
                (first, second)
            };
            let width = 1 + usize::from(second.is_some());
            let work = self
                .reader
                .as_mut()
                .expect("compact owner")
                .begin_publication(first, second)?;
            for job in self.writes.iter_mut().take(width) {
                job.timing.dispatch = trace::now_if(self.trace.is_some());
            }
            self.control
                .as_ref()
                .expect("compact publisher")
                .submit(work)?;
        }
        Ok(())
    }

    fn wait(&mut self, kernel: BorrowedFd<'_>) -> io::Result<()> {
        loop {
            let (kernel_ready, publication_ready) = {
                let mut events = Vec::with_capacity(2 + MAX_WRITE_FLIGHTS + self.reads.len());
                events.push(PollFd::new(&kernel, PollFlags::IN));
                if let Some(control) = &self.control {
                    events.push(PollFd::new(&control.ready, PollFlags::IN));
                }
                events.extend(self.writes.iter().filter_map(|job| match &job.phase {
                    WritePhase::Body(body) => {
                        Some(PollFd::from_borrowed_fd(body.readiness(), PollFlags::IN))
                    }
                    _ => None,
                }));
                events.extend(
                    self.reads
                        .iter()
                        .flatten()
                        .map(|job| PollFd::from_borrowed_fd(job.read.readiness(), PollFlags::IN)),
                );
                match poll(&mut events, None) {
                    Ok(_) => (
                        !events[0].revents().is_empty(),
                        self.control.is_some() && !events[1].revents().is_empty(),
                    ),
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(error) => return Err(error.into()),
                }
            };
            for slot in &mut self.reads {
                let Some(job) = slot.as_ref() else {
                    continue;
                };
                let result = match job.read.poll() {
                    Ok(None) => continue,
                    Ok(Some(result)) => result,
                    Err(_) => {
                        self.fenced = true;
                        ReadResult::Failed
                    }
                };
                let job = slot.take().expect("matched compact completion");
                if self.fenced {
                    job.reply.error(libc::EIO);
                } else if !self
                    .handles
                    .get(&job.fh)
                    .is_some_and(|handle| handle.0 == job.ino)
                {
                    job.reply.error(libc::EBADF);
                } else {
                    match result {
                        ReadResult::Bytes(bytes) => job.reply.data(&bytes[job.clip]),
                        ReadResult::Busy => job.reply.error(libc::EAGAIN),
                        ReadResult::Failed => job.reply.error(libc::EIO),
                    }
                }
            }
            if self.fenced {
                self.fence();
            }
            if let Err(error) = self.poll_writes(publication_ready) {
                eprintln!("compact WRITE completion: {error}");
                self.fence();
            }
            if kernel_ready {
                return Ok(());
            }
        }
    }
}

impl Filesystem for Mount {
    fn init(&mut self, _: &Request<'_>, config: &mut KernelConfig) -> Result<(), i32> {
        config
            .set_max_write((if self.control.is_some() { 2 } else { 1 } * GRAIN_BYTES) as u32)
            .map_err(|_| libc::EINVAL)?;
        let _ = config.add_capabilities(crate::fusewire::init_flags::FUSE_ASYNC_DIO);
        if self.cover {
            let _ = config.request_syncfs();
        }
        Ok(())
    }

    fn destroy(&mut self) -> Result<(), i32> {
        let Some(reader) = self.reader.take() else {
            return Ok(());
        };
        let in_flight = self.covering.is_some()
            || self.parked.iter().any(Option::is_some)
            || !self.writes.is_empty()
            || self.reads.iter().any(Option::is_some);
        if let Some(control) = self.control.as_mut() {
            control.stop().map_err(|_| libc::EIO)?;
        }
        self.writes.clear();
        self.reads.fill_with(|| None);
        if let Some(trace) = self.trace.take() {
            trace.finish();
        }
        if in_flight || self.fenced {
            return Err(libc::EIO);
        }
        reader.finish().map_err(|error| {
            eprintln!("compact import release: {error}");
            libc::EIO
        })
    }

    fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let found = FILES
            .iter()
            .find(|f| parent == ROOT && name == f.1)
            .and_then(|f| attr(f.0, self.control.is_some()));
        match found {
            Some(found) => reply.entry(&Duration::ZERO, &found, 1),
            None => reply.error(libc::ENOENT),
        }
    }

    fn getattr(&mut self, _: &Request<'_>, ino: u64, reply: ReplyAttr) {
        match attr(ino, self.control.is_some()) {
            Some(found) => reply.attr(&Duration::ZERO, &found),
            None => reply.error(libc::ENOENT),
        }
    }

    fn readdir(
        &mut self,
        _: &Request<'_>,
        ino: u64,
        _: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        if ino != ROOT {
            reply.error(libc::ENOTDIR);
            return;
        }
        let Ok(start) = usize::try_from(offset) else {
            reply.error(libc::EINVAL);
            return;
        };
        let rows = [
            (ROOT, FileType::Directory, "."),
            (ROOT, FileType::Directory, ".."),
        ]
        .into_iter()
        .chain(
            FILES
                .into_iter()
                .map(|(ino, name, _)| (ino, FileType::RegularFile, name)),
        );
        for (i, (ino, kind, name)) in rows.enumerate().skip(start) {
            if reply.add(ino, (i + 1) as i64, kind, name) {
                break;
            }
        }
        reply.ok();
    }

    fn open(&mut self, _: &Request<'_>, ino: u64, flags: i32, reply: ReplyOpen) {
        if self.control.is_none() && flags & libc::O_ACCMODE != libc::O_RDONLY {
            reply.error(libc::EROFS);
            return;
        }
        if flags & (libc::O_TRUNC | libc::O_APPEND) != 0 {
            reply.error(libc::EOPNOTSUPP);
            return;
        }
        if !FILES.iter().any(|f| f.0 == ino) {
            reply.error(libc::ENOENT);
            return;
        }
        if self.handles.len() >= MAX_HANDLES {
            reply.error(libc::EMFILE);
            return;
        }
        let Some(next) = self.next.checked_add(1) else {
            reply.error(libc::EOVERFLOW);
            return;
        };
        self.next = next;
        self.handles.insert(next, (ino, flags));
        reply.opened(next, fuser::open::FOPEN_DIRECT_IO);
    }

    fn release(
        &mut self,
        _: &Request<'_>,
        ino: u64,
        fh: u64,
        _: i32,
        _: Option<u64>,
        _: bool,
        reply: ReplyEmpty,
    ) {
        if self.handle(ino, fh).is_none() {
            reply.error(libc::EBADF);
            return;
        }
        self.handles.remove(&fh);
        reply.ok();
    }

    fn read(
        &mut self,
        _: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        size: u32,
        _: i32,
        _: Option<u64>,
        reply: ReplyData,
    ) {
        if self.fenced {
            reply.error(libc::EIO);
            return;
        }
        if self.handle(ino, fh).is_none() {
            reply.error(libc::EBADF);
            return;
        }
        if self
            .handle(ino, fh)
            .is_some_and(|flags| flags & libc::O_ACCMODE == libc::O_WRONLY)
        {
            reply.error(libc::EBADF);
            return;
        }
        let Ok(offset) = u64::try_from(offset) else {
            reply.error(libc::EINVAL);
            return;
        };
        let len = FILES[(ino - 2) as usize].2;
        if size == 0 || offset >= len {
            reply.data(&[]);
            return;
        }
        let start = offset % GRAIN_BYTES;
        let count = u64::from(size).min(len - offset).min(GRAIN_BYTES - start);
        let mapping = if ino == 2 {
            (offset / GRAIN_BYTES) as usize
        } else {
            2
        };
        let posted = self.writes.iter().find(|job| job.ino == ino);
        let live = self.parked[(ino - 2) as usize].as_ref().or_else(|| match &posted?.reply {
            WriteReply::Buffered(buffered) => Some(buffered),
            WriteReply::Durable(_) => None,
        });
        if let Some(bytes) = live.and_then(|dirty| dirty.read(mapping, start, count)) {
            reply.data(bytes);
            return;
        }
        if posted.is_some() {
            reply.error(libc::EAGAIN);
            return;
        }
        let Some(slot) = self.reads.iter_mut().find(|slot| slot.is_none()) else {
            reply.error(libc::EAGAIN);
            return;
        };
        match self
            .reader
            .as_mut()
            .expect("active compact mount")
            .submit(&self.sockets, mapping)
        {
            Ok(read) => {
                *slot = Some(Job {
                    fh,
                    ino,
                    clip: start as usize..(start + count) as usize,
                    read,
                    reply,
                })
            }
            Err(_) => reply.error(libc::EIO),
        }
    }

    fn write(
        &mut self,
        _: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        data: &[u8],
        write_flags: u32,
        request_flags: i32,
        _: Option<u64>,
        reply: ReplyWrite,
    ) {
        if self.fenced {
            reply.error(libc::EIO);
            return;
        }
        if self.control.is_none() {
            reply.error(libc::EROFS);
            return;
        }
        let Some(open_flags) = self.handle(ino, fh) else {
            reply.error(libc::EBADF);
            return;
        };
        if open_flags & libc::O_ACCMODE == libc::O_RDONLY {
            reply.error(libc::EBADF);
            return;
        }
        let Ok(offset) = u64::try_from(offset) else {
            reply.error(libc::EINVAL);
            return;
        };
        let len = FILES[(ino - 2) as usize].2;
        let count = data.len() as u64;
        if !(count == GRAIN_BYTES || count == 2 * GRAIN_BYTES)
            || offset % GRAIN_BYTES != 0
            || offset.checked_add(count).is_none_or(|end| end > len)
            || write_flags & 1 != 0
        {
            reply.error(libc::EOPNOTSUPP);
            return;
        }
        if self.covering.is_some()
            || self.writes.len() >= self.write_limit
            || self.writes.iter().any(|job| job.ino == ino)
            || self.reads.iter().flatten().any(|job| job.ino == ino)
        {
            reply.error(libc::EAGAIN);
            return;
        }
        let mapping = if ino == 2 {
            (offset / GRAIN_BYTES) as usize
        } else {
            2
        };
        let synchronous = (open_flags | request_flags)
            & (libc::O_DIRECT | libc::O_SYNC | libc::O_DSYNC | libc::O_APPEND) != 0;
        if self.buffered && !synchronous {
            let index = (ino - 2) as usize;
            if let Some(parked) = &mut self.parked[index] {
                if parked.mapping != mapping || parked.bytes.len() != data.len() {
                    reply.error(libc::EAGAIN);
                    return;
                }
                parked.bytes.copy_from_slice(data);
            } else {
                let parked = std::array::from_fn(|i| self.parked[i].as_ref().map_or(0, Buffered::width));
                let reader = self.reader.as_ref().expect("compact owner");
                if let Err(error) = reader.fund_buffered(mapping, data.len() / GRAIN_BYTES as usize, parked) {
                    reply.error(error.raw_os_error().unwrap_or(libc::EIO));
                    return;
                }
                self.parked[index] = Some(Buffered { mapping, bytes: data.into() });
            }
            reply.written(count as u32);
            return;
        }
        if self.parked.iter().any(Option::is_some) {
            // An uncharged direct/synchronous edit must not consume a
            // parked edit's funded turn. Leave both views unchanged.
            reply.error(libc::EAGAIN);
            return;
        }
        let timing = Timing {
            submit: trace::now_if(self.trace.is_some()),
            ..Timing::default()
        };
        match self
            .reader
            .as_mut()
            .expect("active compact mount")
            .submit_write(&self.sockets, mapping, data, self.trace.is_some())
        {
            Ok(Some(body)) => self.writes.push_back(WriteJob {
                ino,
                count: count as u32,
                reply: WriteReply::Durable(reply),
                timing: if self.trace.is_some() {
                    Timing {
                        host: body.trace_fields(),
                        ..timing
                    }
                } else {
                    timing
                },
                phase: WritePhase::Body(body),
                sync: std::array::from_fn(|_| None),
            }),
            Ok(None) => reply.error(libc::EAGAIN),
            Err(error) if error.raw_os_error() == Some(libc::ENOSPC) => reply.error(libc::ENOSPC),
            Err(error) => {
                eprintln!("compact WRITE submission: {error}");
                self.fence();
                reply.error(libc::EIO);
            }
        }
    }

    fn syncfs(&mut self, _: &Request<'_>, reply: ReplyEmpty) {
        self.cover(reply);
    }

    fn fsyncdir(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: bool, reply: ReplyEmpty) {
        // The compact root is the only directory; default opendir is stateless with fh 0.
        if ino != ROOT || fh != 0 {
            reply.error(libc::EBADF);
        } else if !self.cover {
            // Preserve the trait's behavior when the experiment is disabled.
            reply.error(libc::ENOSYS);
        } else {
            self.cover(reply);
        }
    }

    fn fsync(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: bool, reply: ReplyEmpty) {
        self.sync(ino, fh, reply);
    }
    fn flush(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: u64, reply: ReplyEmpty) {
        self.sync(ino, fh, reply);
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        let _ = self.destroy();
    }
}

pub fn run(
    member: &Path,
    target: &Path,
    locks: &Path,
    sockets: &Path,
    name: &str,
    id: Identity,
    dataset: DatasetId,
    key: &[u8; 32],
    writable: bool,
    overlap: bool,
    prepaid: bool,
) -> Result<(), String> {
    if !name.starts_with("compact-qa-")
        || !target.is_absolute()
        || !target.is_dir()
        || !std::fs::symlink_metadata(member).is_ok_and(|m| m.is_file())
    {
        return Err(
            "compact mount requires a disposable regular member and existing absolute mountpoint"
                .into(),
        );
    }
    let checkpoint_group = overlap && std::env::var_os("TIDEFS_COMPACT_QA_CHECKPOINT_GROUP").is_some();
    if checkpoint_group && std::env::var_os("TIDEFS_COMPACT_OWNER_TRACE").is_some() {
        return Err("single-write timing cannot measure a checkpoint group".into());
    }
    let buffered = writable && std::env::var_os("TIDEFS_COMPACT_QA_FUNDED_BUFFER").is_some();
    if buffered && (!overlap || !prepaid || std::env::var_os("TIDEFS_COMPACT_OWNER_TRACE").is_some()) {
        return Err("compact buffering requires the untraced prepaid mount".into());
    }
    let cover = std::env::var_os("TIDEFS_COMPACT_QA_COVER").is_some();
    if cover && !buffered {
        return Err("compact mount-wide sync requires funded buffering".into());
    }
    let trace = writable
        .then(|| std::env::var_os("TIDEFS_COMPACT_OWNER_TRACE"))
        .flatten()
        .map(Trace::open)
        .transpose()
        .map_err(|error| error.to_string())?;
    let control = writable
        .then(|| Control::start(Publication::run))
        .transpose()
        .map_err(|e| e.to_string())?;
    let reader = if writable {
        Reader::open_writable(member, locks, id, dataset, key, prepaid.then_some(sockets))
    } else {
        Reader::open(member, locks, id, dataset, key)
    }
    .map_err(|error| error.to_string())?;
    let mount = Mount {
        reader: Some(reader),
        sockets: sockets.into(),
        handles: BTreeMap::new(),
        next: 0,
        reads: [None, None],
        fenced: false,
        writes: VecDeque::with_capacity(MAX_WRITE_FLIGHTS),
        write_limit: if overlap { MAX_WRITE_FLIGHTS } else { 1 },
        checkpoint_group,
        buffered,
        cover,
        covering: None,
        parked: [None, None],
        control,
        trace,
    };
    let options = [
        if writable {
            MountOption::RW
        } else {
            MountOption::RO
        },
        MountOption::FSName(name.into()),
        MountOption::DefaultPermissions,
        MountOption::NoDev,
        MountOption::NoSuid,
        MountOption::NoExec,
    ];
    let mut session = Session::new(mount, target, &options).map_err(|error| error.to_string())?;
    session
        .run_with_io(Mount::wait)
        .map_err(|error| error.to_string())
}
