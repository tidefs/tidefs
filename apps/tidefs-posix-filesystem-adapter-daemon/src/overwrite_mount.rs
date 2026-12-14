// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Narrow arena backend on the native FUSE session. No Store or local data executor.
mod publisher;
use publisher::Control;
use fuser::{FileAttr, FileType, Filesystem, KernelConfig, MountOption, ReplyAttr, ReplyData,
    ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyWrite, Request, Session};
use rustix::event::{poll, PollFd, PollFlags};
use std::{collections::{BTreeMap, VecDeque}, ffi::OsStr, io, os::{fd::BorrowedFd, unix::ffi::OsStrExt},
    path::PathBuf, time::{Duration, SystemTime, UNIX_EPOCH}};
use tidefs_canonical_frame::{overwrite_arena::{view::InodeKey, Identity, GRAIN_BYTES}, DatasetId};
use tidefs_pool_import::overwrite_arena::{admit, Locator, MappingKey, writer::{Dispatch, HostOutcome,
    PairAdmission, PendingPair, PendingPlacement, PendingRead, Published, ReadAdmission, ReadReply, ReadView, WriteAdmission, WritePressure, Writer}};

pub struct Mount {
    pub member: PathBuf,
    pub mountpoint: PathBuf,
    pub locks: PathBuf,
    pub sockets: PathBuf,
    pub pool_name: String,
    pub identity: Identity,
    pub dataset: DatasetId,
    pub key: [u8; 32],
    pub live_write: bool,
    pub probe_wide_write: bool,
    pub commit_wide_write: bool,
    pub mixed_admission: bool,
    pub whole_host_post: bool,
    pub ready_mixed_probe: bool,
}

const ROOT: u64 = 1;
const MAX_HANDLES: usize = 64;
const WRITE_LIMIT: usize = 2;
const TTL: Duration = Duration::ZERO;

#[derive(Clone, Copy)]
struct Handle { key: InodeKey, flags: i32 }
struct Read { handle: u64, key: InodeKey, pending: Option<PendingRead>, reply: ReplyData }
struct Write {
    mapping: MappingKey,
    pending: Option<PendingPlacement>,
    placed: Option<Locator>,
    reply: Option<ReplyWrite>,
    early: bool,
}
enum WriteBytes {
    Grain(Box<[u8]>),
    Pair([Box<[u8]>; 2]),
}

impl WriteBytes {
    fn credits(&self) -> usize { if matches!(self, Self::Pair(_)) { 2 } else { 1 } }
}

struct BlockedWrite { mapping: MappingKey, bytes: WriteBytes, reply: ReplyWrite, early: bool }
struct PairWrite {
    start: MappingKey,
    pending: [Option<PendingPlacement>; 2],
    whole: Option<PendingPair>,
    placed: [Option<Locator>; 2],
    error: Option<i32>,
    reply: ReplyWrite,
}
struct Sync { key: InodeKey, reply: ReplyEmpty, explicit: bool }
enum Selecting { Write(usize), Pair, Retire }

struct Arena {
    writer: Option<Writer>,
    sockets: PathBuf,
    handles: BTreeMap<u64, Handle>,
    last_handle: u64,
    reads: [Option<Read>; 2],
    writes: [Option<Write>; WRITE_LIMIT],
    broken: bool,
    live_write: bool,
    probe_wide_write: bool,
    commit_wide_write: bool,
    mixed_admission: bool,
    whole_host_post: bool,
    ready_mixed_probe: bool,
    pair: Option<PairWrite>,
    control: Control,
    selecting: Option<Selecting>,
    waiting: VecDeque<BlockedWrite>,
    syncs: [Option<Sync>; 2],
}

fn now_ns() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).ok().and_then(|d| d.as_nanos().try_into().ok()).unwrap_or(i64::MAX) }
fn time(ns: i64) -> SystemTime {
    let delta = Duration::from_nanos(ns.unsigned_abs());
    if ns < 0 { UNIX_EPOCH - delta } else { UNIX_EPOCH + delta }
}

impl Arena {
    fn owner(&self) -> &Writer { self.writer.as_ref().expect("mounted owner") }
    fn owner_mut(&mut self) -> &mut Writer { self.writer.as_mut().expect("mounted owner") }

    fn attr(&self, ino: u64) -> Option<(InodeKey, FileAttr)> {
        let regular = self.owner().state().live.inodes.iter().find(|(key, _)| key.0 == ino);
        let (key, kind, size, mode, uid, gid, mut times) = match regular {
            Some((&key, inode)) => (key, FileType::RegularFile, inode.size, inode.mode as u16 & 0o7777, inode.uid, inode.gid, inode.times_ns),
            None if ino == ROOT => (InodeKey(ROOT, 1), FileType::Directory, 0, 0o755, 0, 0, [0; 4]),
            None => return None,
        };
        if let Some(changed) = self.owner().live_write_time(key) {
            times[1] = changed;
            times[2] = changed;
        }
        Some((key, FileAttr { ino, size, blocks: size / 512, atime: time(times[0]), mtime: time(times[1]),
            ctime: time(times[2]), crtime: time(times[3]), kind, perm: mode, nlink: if ino == ROOT { 2 } else { 1 },
            uid, gid, rdev: 0, blksize: GRAIN_BYTES as u32, flags: 0,
        }))
    }

    fn handle(&self, ino: u64, fh: u64) -> Result<Handle, i32> {
        let handle = self.handles.get(&fh).copied().ok_or(libc::EBADF)?;
        if handle.key.0 != ino { return Err(libc::EBADF); }
        if self.broken { return Err(libc::EIO); }
        Ok(handle)
    }

    fn fail_write(&mut self, key: InodeKey, reply: Option<ReplyWrite>, errno: i32) {
        if let Some(reply) = reply { reply.error(errno); }
        for entry in &mut self.syncs {
            if entry.as_ref().is_some_and(|sync| sync.key == key) {
                entry.take().expect("matching sync").reply.error(errno);
            }
        }
    }

    fn poll_writes(&mut self) -> io::Result<()> {
        for index in 0..self.writes.len() {
            let Some(job) = self.writes[index].as_mut() else { continue; };
            let Some(outcome) = PendingPlacement::poll(&mut job.pending)? else { continue; };
            let (completion, busy) = match outcome {
                HostOutcome::Busy(done) => (done, true), HostOutcome::Terminal(done) => (done, false),
            };
            match self.owner_mut().collect(completion) {
                Ok(Some(placed)) => {
                    let write = self.writes[index].as_mut().expect("collected write");
                    write.placed = Some(placed);
                    if write.early && !self.broken {
                        let mapping = write.mapping;
                        self.owner_mut().accept_placement(mapping, placed, now_ns())
                            .map_err(|error| io::Error::other(error.to_string()))?;
                        self.writes[index].as_mut().expect("collected write").reply.take()
                            .expect("ordinary WRITE has one reply").written(GRAIN_BYTES as u32);
                    }
                }
                Ok(None) => {
                    let write = self.writes[index].take().expect("collected write");
                    self.fail_write(write.mapping.0, write.reply, if busy { libc::EAGAIN } else { libc::EIO });
                }
                Err(error) => {
                    eprintln!("arena place: {error}");
                    let write = self.writes[index].take().expect("collected write");
                    self.fail_write(write.mapping.0, write.reply, libc::EIO);
                }
            }
        }
        Ok(())
    }

    fn poll_pair(&mut self) {
        let Some(mut pair) = self.pair.take() else { return; };
        match PendingPair::poll(&mut pair.whole) {
            Ok(Some(outcome)) => {
                let (completions, busy) = match outcome {
                    HostOutcome::Terminal(done) => (done, false),
                    HostOutcome::Busy(done) => (done, true),
                };
                for (i, done) in completions.into_iter().enumerate() {
                    match self.owner_mut().collect(done) {
                        Ok(Some(placed)) => pair.placed[i] = Some(placed),
                        Ok(None) if busy => { pair.error.get_or_insert(libc::EAGAIN); }
                        Ok(None) | Err(_) => pair.error = Some(libc::EIO),
                    }
                }
            }
            Ok(None) => {},
            Err(error) => {
                eprintln!("arena whole write outcome uncertain: {error}");
                self.broken = true;
                self.fail_write(pair.start.0, Some(pair.reply), libc::EIO);
                return;
            }
        }
        for (index, pending) in pair.pending.iter_mut().enumerate() {
            let outcome = match PendingPlacement::poll(pending) {
                Ok(Some(outcome)) => outcome,
                Ok(None) => continue,
                Err(error) => {
                    eprintln!("arena pair outcome uncertain: {error}");
                    self.broken = true;
                    self.fail_write(pair.start.0, Some(pair.reply), libc::EIO);
                    // Drop pending transfers with uncertainty, not as clean
                    // cancellation. The host still holds member custody.
                    return;
                }
            };
            match outcome {
                HostOutcome::Busy(done) => {
                    let error = if self.owner_mut().collect(done).is_ok() { libc::EAGAIN } else { libc::EIO };
                    pair.error.get_or_insert(error);
                }
                HostOutcome::Terminal(done) => match self.owner_mut().collect(done) {
                    Ok(Some(placed)) => pair.placed[index] = Some(placed),
                    _ => pair.error = Some(libc::EIO),
                },
            }
        }
        if pair.whole.is_none() && pair.pending.iter().all(Option::is_none) {
            if let Some(mut errno) = pair.error {
                for (i, placed) in pair.placed.into_iter().enumerate() {
                    if let Some(placed) = placed {
                        if self.owner_mut().discard((pair.start.0, pair.start.1 + i as u64), placed).is_err() {
                            self.broken = true;
                            errno = libc::EIO;
                        }
                    }
                }
                self.fail_write(pair.start.0, Some(pair.reply), errno);
                return;
            }
        }
        self.pair = Some(pair);
    }

    fn published(&mut self, done: Published) {
        let selecting = self.selecting.take().expect("matched publication");
        let result = self.owner_mut().finish_publication(done);
        if let Err(error) = &result { eprintln!("arena publication: {error}"); self.broken = true; }
        match selecting {
            Selecting::Write(index) => {
                let write = self.writes[index].take().expect("selected write");
                if result.is_ok() {
                    if let Some(reply) = write.reply { reply.written(GRAIN_BYTES as u32); }
                } else { self.fail_write(write.mapping.0, write.reply, libc::EIO); }
            }
            Selecting::Pair => {
                let pair = self.pair.take().expect("selected pair");
                if result.is_ok() { pair.reply.written((2 * GRAIN_BYTES) as u32); }
                else { self.fail_write(pair.start.0, Some(pair.reply), libc::EIO); }
            }
            Selecting::Retire => {}
        }
    }

    fn active_write_credits(&self) -> usize {
        self.writes.iter().flatten().count() + 2 * usize::from(self.pair.is_some())
    }

    fn accepts_write(&self, count: usize) -> bool {
        let waiting = self.waiting.iter().map(|write| write.bytes.credits()).sum::<usize>();
        let charged = if self.mixed_admission { waiting } else { waiting + self.active_write_credits() };
        charged + count <= WRITE_LIMIT
    }

    fn drive_writes(&mut self) -> io::Result<()> {
        if self.broken {
            if let Some(pair) = self.pair.take() { self.fail_write(pair.start.0, Some(pair.reply), libc::EIO); }
            while let Some(write) = self.waiting.pop_front() {
                self.fail_write(write.mapping.0, Some(write.reply), libc::EIO);
            }
            for index in 0..self.writes.len() {
                if self.writes[index].as_ref().is_some_and(|write| write.placed.is_some()) {
                    // The owner is fenced; the media grant stays charged
                    // until export. Only the terminal application reply leaves.
                    let write = self.writes[index].take().expect("placed write");
                    self.fail_write(write.mapping.0, write.reply, libc::EIO);
                }
            }
            return Ok(());
        }
        // A wide head takes both active credits together. No later narrow
        // write can take a credit needed by the head while it waits.
        let mut pressure = None;
        while let Some(head) = self.waiting.front() {
            let credits = head.bytes.credits();
            // The third grant is for a wide plus a narrow, not three singles.
            let mixed = self.pair.is_some() || credits == 2;
            let active_limit = WRITE_LIMIT + usize::from(self.ready_mixed_probe && mixed);
            if self.active_write_credits() + credits > active_limit { break; }
            let write = self.waiting.pop_front().expect("observed waiting WRITE");
            if let Some((reason, write)) = self.post_write(write) {
                self.waiting.push_front(write);
                pressure = Some(reason);
                break;
            }
        }
        if self.selecting.is_some() { return Ok(()); }
        if let Some(pair) = &self.pair {
            if let [Some(a), Some(b)] = pair.placed {
                let start = pair.start;
                if self.ready_mixed_probe {
                    if let Some(narrow) = self.writes.iter().flatten().find_map(|write| write.placed) {
                        self.owner().trace_idle_mixed_pair(a, narrow);
                    }
                }
                let work = self.owner_mut().begin_pair(start, [a, b], now_ns()).map_err(|e| io::Error::other(e.to_string()))?;
                self.control.submit(work)?;
                self.selecting = Some(Selecting::Pair);
                return Ok(());
            }
            if !self.ready_mixed_probe { return Ok(()); }
        }
        if let Some((index, mapping, placed)) = self.writes.iter().enumerate().find_map(|(index, job)| {
            let job = job.as_ref()?;
            Some((index, job.mapping, job.placed?))
        }) {
            let work = self.owner_mut().begin_overwrite(mapping, placed, now_ns()).map_err(|e| io::Error::other(e.to_string()))?;
            self.control.submit(work)?;
            self.selecting = Some(Selecting::Write(index));
            return Ok(());
        }
        let Some(pressure) = pressure else { return Ok(()); };
        if pressure == WritePressure::Retirement {
            if let Some(work) = self.owner_mut().begin_retirement().map_err(|error| io::Error::other(error.to_string()))? {
                self.control.submit(work)?;
                self.selecting = Some(Selecting::Retire);
                return Ok(());
            }
            // A read completion may release a pin that blocked the drain.
            if self.reads.iter().any(Option::is_some) { return Ok(()); }
        }
        if self.pair.is_some() || self.writes.iter().any(Option::is_some) { return Ok(()); }
        while let Some(write) = self.waiting.pop_front() {
            self.fail_write(write.mapping.0, Some(write.reply), libc::ENOSPC);
        }
        Ok(())
    }

    fn post_write(&mut self, write: BlockedWrite) -> Option<(WritePressure, BlockedWrite)> {
        let BlockedWrite { mapping, bytes, reply, early } = write;
        let bytes = match bytes {
            WriteBytes::Grain(bytes) => bytes,
            WriteBytes::Pair(bytes) => return self.post_pair(mapping, bytes, reply),
        };
        let slot = self.writes.iter().position(Option::is_none).expect("charged WRITE slot");
        let work = match self.owner_mut().admit_write(mapping, bytes) {
            Ok(WriteAdmission::Ready(work)) => work,
            Ok(WriteAdmission::Wait(reason, bytes)) => return Some((reason, BlockedWrite { mapping, bytes: WriteBytes::Grain(bytes), reply, early })),
            Err(_) => { self.fail_write(mapping.0, Some(reply), libc::EIO); return None; }
        };
        match work.submit(&self.sockets) {
            Dispatch::Posted(pending) => self.writes[slot] = Some(Write { mapping, pending: Some(pending), placed: None, reply: Some(reply), early }),
            Dispatch::Unsent(work, error) => {
                let _ = self.owner_mut().collect(work.cancel());
                self.fail_write(mapping.0, Some(reply), error.raw_os_error().unwrap_or(libc::EIO));
            }
        }
        None
    }

    fn post_pair(&mut self, start: MappingKey, bytes: [Box<[u8]>; 2], reply: ReplyWrite)
        -> Option<(WritePressure, BlockedWrite)>
    {
        let blocked = |reason, bytes, reply| Some((reason, BlockedWrite { mapping: start, bytes: WriteBytes::Pair(bytes), reply, early: false }));
        if self.selecting.is_some() && !self.ready_mixed_probe { return blocked(WritePressure::Pending, bytes, reply); }
        let work = match self.owner_mut().admit_pair(start, bytes) {
            Ok(PairAdmission::Ready(work)) => work,
            Ok(PairAdmission::Wait(reason, bytes)) => return blocked(reason, bytes, reply),
            Err(_) => { self.fail_write(start.0, Some(reply), libc::EIO); return None; }
        };
        let mut pair = PairWrite { start, pending: [None, None], whole: None, placed: [None, None], error: None, reply };
        if self.whole_host_post {
            match PendingPair::submit(work, &self.sockets) {
                Dispatch::Posted(pending) => self.pair = Some(PairWrite { whole: Some(pending), ..pair }),
                Dispatch::Unsent(placements, error) => {
                    for placement in placements { let _ = self.owner_mut().collect(placement.cancel()); }
                    self.fail_write(start.0, Some(pair.reply), error.raw_os_error().unwrap_or(libc::EIO));
                }
            }
            return None;
        }
        for (index, placement) in work.into_iter().enumerate() {
            if pair.error.is_some() {
                let _ = self.owner_mut().collect(placement.cancel());
                continue;
            }
            match placement.submit(&self.sockets) {
                Dispatch::Posted(pending) => pair.pending[index] = Some(pending),
                Dispatch::Unsent(placement, error) => {
                    let _ = self.owner_mut().collect(placement.cancel());
                    pair.error = Some(error.raw_os_error().unwrap_or(libc::EIO));
                }
            }
        }
        self.pair = Some(pair);
        self.poll_pair();
        None
    }

    fn has_write(&self, ino: u64) -> bool {
        self.pair.as_ref().is_some_and(|pair| pair.start.0.0 == ino)
            || self.writes.iter().flatten().any(|write| write.mapping.0.0 == ino)
            || self.waiting.iter().any(|write| write.mapping.0.0 == ino)
    }

    fn settle_syncs(&mut self) {
        if self.selecting.is_some() { return; }
        for index in 0..self.syncs.len() {
            if self.syncs[index].as_ref().is_some_and(|sync| self.broken || !self.has_write(sync.key.0)) {
                let sync = self.syncs[index].take().expect("ready sync");
                if sync.explicit { self.reply_sync(sync.reply); }
                else if self.broken { sync.reply.error(libc::EIO); }
                else { sync.reply.ok(); }
            }
        }
    }

    fn reply_sync(&self, reply: ReplyEmpty) {
        if !self.broken && self.owner().verify_sync().is_ok() { reply.ok(); }
        else { reply.error(libc::EIO); }
    }

    fn barrier(&mut self, ino: u64, fh: u64, explicit: bool, reply: ReplyEmpty) {
        let handle = match self.handle(ino, fh) { Ok(handle) => handle, Err(errno) => { reply.error(errno); return; } };
        if !self.has_write(ino) {
            if !explicit { reply.ok(); return; }
            if self.selecting.is_none() { self.reply_sync(reply); return; }
        }
        // A waiter owns the only outstanding edit for the inode; no new
        // write on this inode can be admitted until these replies leave.
        let Some(slot) = self.syncs.iter_mut().find(|job| job.is_none()) else { reply.error(libc::EAGAIN); return; };
        *slot = Some(Sync { key: handle.key, reply, explicit });
    }

    fn completions(&mut self) -> io::Result<()> {
        self.poll_writes()?;
        self.poll_pair();
        for index in 0..self.reads.len() {
            let Some(job) = self.reads[index].as_mut() else { continue; };
            if let Some(outcome) = PendingRead::poll(&mut job.pending)? {
                let job = self.reads[index].take().expect("completed read");
                let done = match outcome { HostOutcome::Terminal(done) | HostOutcome::Busy(done) => done };
                let returned = self.owner_mut().collect_read(done);
                match (self.handle(job.key.0, job.handle), returned) {
                    (Ok(handle), Ok(ReadReply::Bytes(bytes))) if handle.key == job.key => job.reply.data(bytes.bytes()),
                    (Ok(_), Ok(ReadReply::Retry | ReadReply::Cancelled)) => job.reply.error(libc::EAGAIN),
                    (Err(errno), _) => job.reply.error(errno),
                    _ => job.reply.error(libc::EIO),
                }
            }
        }
        self.settle_syncs();
        self.drive_writes()?;
        Ok(())
    }

    fn wait(&mut self, kernel: BorrowedFd<'_>) -> io::Result<()> {
        loop {
            let (kernel_ready, control_ready) = {
                let mut events = Vec::with_capacity(6);
                events.push(PollFd::new(&kernel, PollFlags::IN));
                events.push(PollFd::new(&self.control.ready, PollFlags::IN));
                events.extend(self.reads.iter().flatten().filter_map(|job| job.pending.as_ref())
                    .map(|job| PollFd::from_borrowed_fd(job.readiness(), PollFlags::IN)));
                events.extend(self.writes.iter().flatten().filter_map(|job| job.pending.as_ref())
                    .map(|job| PollFd::from_borrowed_fd(job.readiness(), PollFlags::IN)));
                events.extend(self.pair.iter().filter_map(|pair| pair.whole.as_ref())
                    .map(|job| PollFd::from_borrowed_fd(job.readiness(), PollFlags::IN)));
                events.extend(self.pair.iter().flat_map(|pair| pair.pending.iter().flatten())
                    .map(|job| PollFd::from_borrowed_fd(job.readiness(), PollFlags::IN)));
                match poll(&mut events, None) {
                    Ok(_) => (!events[0].revents().is_empty(), !events[1].revents().is_empty()),
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(error) => return Err(error.into()),
                }
            };
            if control_ready {
                let done = self.control.collect()?;
                self.published(done);
            }
            self.completions()?;
            if kernel_ready { return Ok(()); }
        }
    }
}

impl Filesystem for Arena {
    fn init(&mut self, _: &Request<'_>, config: &mut KernelConfig) -> Result<(), i32> {
        let grains = if self.probe_wide_write || self.commit_wide_write { 2 } else { 1 };
        config.set_max_write((grains * GRAIN_BYTES) as u32).map_err(|_| libc::EINVAL)?;
        let _ = config.add_capabilities(crate::fusewire::init_flags::FUSE_ASYNC_DIO);
        Ok(())
    }

    fn destroy(&mut self) -> Result<(), i32> {
        let Some(mut writer) = self.writer.take() else { return Ok(()); };
        let finished = self.control.stop().map(|done| done.map(|done| writer.finish_publication(done)));
        self.reads.fill_with(|| None);
        self.writes.fill_with(|| None);
        self.syncs.fill_with(|| None);
        self.waiting.clear();
        let pair_pending = self.pair.take().is_some();
        if pair_pending || ((self.live_write || self.commit_wide_write) && (self.broken || writer.has_live_placements() || !matches!(&finished, Ok(None | Some(Ok(_)))))) {
            // No clean export claim for a pending live write or an uncertain
            // publication. Dropping admission leaves ordinary recovery in charge.
            return Err(libc::EIO);
        }
        writer.export().map_err(|error| { eprintln!("arena export: {error}"); libc::EIO })?;
        match finished { Ok(None | Some(Ok(_))) => Ok(()), _ => Err(libc::EIO) }
    }

    fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let target = (parent == ROOT).then(|| self.owner().state().live.inodes.iter()
            .find_map(|(key, inode)| (inode.name == name.as_bytes()).then_some(key.0))).flatten();
        match target.and_then(|ino| self.attr(ino)) {
            Some((key, attr)) => reply.entry(&TTL, &attr, key.1),
            None => reply.error(libc::ENOENT),
        }
    }

    fn getattr(&mut self, _: &Request<'_>, ino: u64, reply: ReplyAttr) {
        match self.attr(ino) { Some((_, attr)) => reply.attr(&TTL, &attr), None => reply.error(libc::ENOENT) }
    }

    fn readdir(&mut self, _: &Request<'_>, ino: u64, _: u64, offset: i64, mut reply: ReplyDirectory) {
        if ino != ROOT { reply.error(libc::ENOTDIR); return; }
        let Ok(start) = usize::try_from(offset) else { reply.error(libc::EINVAL); return; };
        let entries = [(ROOT, FileType::Directory, b".".as_slice()), (ROOT, FileType::Directory, b"..".as_slice())]
            .into_iter().chain(self.owner().state().live.inodes.iter()
                .map(|(key, inode)| (key.0, FileType::RegularFile, inode.name.as_slice())));
        for (index, (ino, kind, name)) in entries.enumerate().skip(start) {
            if reply.add(ino, (index + 1) as i64, kind, OsStr::from_bytes(name)) { break; }
        }
        reply.ok();
    }

    fn open(&mut self, _: &Request<'_>, ino: u64, flags: i32, reply: ReplyOpen) {
        let Some((key, attr)) = self.attr(ino) else { reply.error(libc::ENOENT); return; };
        if attr.kind != FileType::RegularFile { reply.error(libc::EISDIR); return; }
        if flags & (libc::O_APPEND | libc::O_TRUNC) != 0 { reply.error(libc::EOPNOTSUPP); return; }
        if self.handles.len() >= MAX_HANDLES { reply.error(libc::EMFILE); return; }
        let Some(fh) = self.last_handle.checked_add(1) else { reply.error(libc::EOVERFLOW); return; };
        self.last_handle = fh;
        self.handles.insert(fh, Handle { key, flags });
        reply.opened(fh, fuser::open::FOPEN_DIRECT_IO);
    }

    fn release(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: i32, _: Option<u64>, _: bool, reply: ReplyEmpty) {
        if !self.handles.get(&fh).is_some_and(|handle| handle.key.0 == ino) { reply.error(libc::EBADF); return; }
        self.handles.remove(&fh);
        reply.ok();
    }

    fn read(&mut self, _: &Request<'_>, ino: u64, fh: u64, offset: i64, size: u32, _: i32, _: Option<u64>, reply: ReplyData) {
        let handle = match self.handle(ino, fh) { Ok(handle) => handle, Err(errno) => { reply.error(errno); return; } };
        if handle.flags & libc::O_ACCMODE == libc::O_WRONLY { reply.error(libc::EBADF); return; }
        let Ok(offset) = u64::try_from(offset) else { reply.error(libc::EINVAL); return; };
        let length = self.owner().state().live.inodes[&handle.key].size;
        if offset >= length || size == 0 { reply.data(&[]); return; }
        if self.waiting.iter().any(|write| write.mapping.0.0 == ino)
            || self.pair.as_ref().is_some_and(|pair| pair.start.0.0 == ino) { reply.error(libc::EAGAIN); return; }
        let grain = offset / GRAIN_BYTES;
        let start = offset % GRAIN_BYTES;
        let count = u64::from(size).min(length - offset).min(GRAIN_BYTES - start);
        let Some(slot) = self.reads.iter().position(Option::is_none) else { reply.error(libc::EAGAIN); return; };
        let admission = self.owner_mut().reserve_read(ReadView::Live, (handle.key, grain), start as usize..(start + count) as usize);
        let work = match admission {
            Ok(ReadAdmission::Ready(work)) => work,
            Ok(ReadAdmission::Wait) => { reply.error(libc::EAGAIN); return; }
            Err(_) => { reply.error(libc::EIO); return; }
        };
        match work.submit(&self.sockets) {
            Dispatch::Posted(pending) => self.reads[slot] = Some(Read { handle: fh, key: handle.key, pending: Some(pending), reply }),
            Dispatch::Unsent(work, error) => {
                let _ = self.owner_mut().collect_read(work.cancel());
                reply.error(error.raw_os_error().unwrap_or(libc::EIO));
            }
        }
    }

    fn write(&mut self, _: &Request<'_>, ino: u64, fh: u64, offset: i64, bytes: &[u8], write_flags: u32, request_flags: i32, _: Option<u64>, reply: ReplyWrite) {
        let handle = match self.handle(ino, fh) { Ok(handle) => handle, Err(errno) => { reply.error(errno); return; } };
        if handle.flags & libc::O_ACCMODE == libc::O_RDONLY { reply.error(libc::EBADF); return; }
        let length = self.owner().state().live.inodes[&handle.key].size;
        let Ok(offset) = u64::try_from(offset) else { reply.error(libc::EINVAL); return; };
        let count = bytes.len() as u64 / GRAIN_BYTES;
        if bytes.len() as u64 != count * GRAIN_BYTES || !(count == 1 || (count == 2 && self.commit_wide_write))
            || offset % GRAIN_BYTES != 0 || offset.checked_add(bytes.len() as u64).is_none_or(|end| end > length)
            || write_flags & 1 != 0 {
            reply.error(libc::EOPNOTSUPP); return;
        }
        let mapping = (handle.key, offset / GRAIN_BYTES);
        if !self.accepts_write(count as usize) || self.has_write(ino) || self.syncs.iter().flatten().any(|sync| sync.key.0 == ino) {
            if self.ready_mixed_probe {
                eprintln!("arena mixed admission: WRITE refused; queued {} active {} count {count}",
                    self.waiting.len(), self.active_write_credits());
            }
            reply.error(libc::EAGAIN); return;
        }
        let early = count == 1 && self.live_write && (handle.flags | request_flags) & libc::O_SYNC == 0;
        let bytes = if count == 1 { WriteBytes::Grain(bytes.into()) } else {
            let (left, right) = bytes.split_at(GRAIN_BYTES as usize);
            WriteBytes::Pair([left.into(), right.into()])
        };
        self.waiting.push_back(BlockedWrite { mapping, bytes, reply, early });
        if let Err(error) = self.drive_writes() {
            eprintln!("arena drive writes: {error}");
            self.broken = true;
            let _ = self.drive_writes();
        }
    }

    fn flush(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: u64, reply: ReplyEmpty) {
        if self.live_write || self.commit_wide_write { self.barrier(ino, fh, false, reply); }
        else { reply.ok(); }
    }

    fn fsync(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: bool, reply: ReplyEmpty) {
        self.barrier(ino, fh, true, reply);
    }
}

pub(super) fn run(config: Mount) -> Result<(), String> {
    if !config.pool_name.starts_with("arena-qa-") || !config.mountpoint.is_absolute() || !config.mountpoint.is_dir()
        || !std::fs::symlink_metadata(&config.member).is_ok_and(|m| m.is_file())
    { return Err("arena mount requires a disposable regular member and existing absolute mountpoint".into()); }
    let control = Control::start().map_err(|e| e.to_string())?;
    let mut admitted = Some(admit(&config.member, &config.locks, config.identity, false).map_err(|e| e.to_string())?);
    let claim = admitted.as_ref().expect("admitted claim");
    let verified = claim.inspect_metadata(&config.key).map_err(|e| e.to_string());
    if !matches!(&verified, Ok(observed) if observed.state.root.dataset == config.dataset)
        || claim.pool_name() != config.pool_name
    {
        admitted.take().expect("admitted claim").export().map_err(|e| e.to_string())?;
        return Err(verified.err().unwrap_or_else(|| "arena mount identity differs from selected Pool and dataset".into()));
    }
    let mut writer = match Writer::start(&mut admitted, &config.key) {
        Ok(writer) => writer,
        Err(error) => {
            admitted.take().expect("remaining claim").export().map_err(|e| format!("{error}; arena export: {e}"))?;
            return Err(error.to_string());
        }
    };
    let ready_mixed_probe = config.ready_mixed_probe && config.commit_wide_write && config.mixed_admission
        && config.whole_host_post && !config.live_write;
    if ready_mixed_probe { writer.enable_ready_mixed_probe(); }
    let arena = Arena { writer: Some(writer), sockets: config.sockets, handles: BTreeMap::new(), last_handle: 0,
        reads: [None, None], writes: [None, None], broken: false, live_write: config.live_write,
        probe_wide_write: config.probe_wide_write, commit_wide_write: config.commit_wide_write,
        mixed_admission: config.commit_wide_write && config.mixed_admission,
        whole_host_post: config.whole_host_post, ready_mixed_probe, pair: None, control,
        selecting: None, waiting: VecDeque::with_capacity(WRITE_LIMIT), syncs: [None, None] };
    let options = [MountOption::RW, MountOption::FSName(config.pool_name), MountOption::DefaultPermissions,
        MountOption::NoDev, MountOption::NoSuid, MountOption::NoExec];
    let mut session = Session::new(arena, &config.mountpoint, &options).map_err(|e| e.to_string())?;
    session.run_with_io(Arena::wait).map_err(|e| e.to_string())
}

impl Drop for Arena {
    fn drop(&mut self) { let _ = self.destroy(); }
}
