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
use tidefs_pool_import::overwrite_arena::{admit, Locator, MappingKey, writer::{Dispatch, HostOutcome, MkdirError,
    PendingPlacement, PendingRead, Published, ReadAdmission, ReadReply, ReadView, Writer, WriteWindow, MAX_WRITES}, ROOT_INODE};

pub struct Mount {
    pub member: PathBuf,
    pub mountpoint: PathBuf,
    pub locks: PathBuf,
    pub sockets: PathBuf,
    pub pool_name: String,
    pub identity: Identity,
    pub dataset: DatasetId,
    pub key: [u8; 32],
    pub buffered: bool,
    pub overlap_successor: bool,
    pub trim: bool,
    pub write_window: WriteWindow,
}

const ROOT: u64 = ROOT_INODE.0;
const MAX_HANDLES: usize = 64;
const TTL: Duration = Duration::ZERO;

#[derive(Clone, Copy)]
struct Handle { key: InodeKey, flags: i32 }
struct Read { handle: u64, key: InodeKey, pending: Option<PendingRead>, reply: ReplyData }
struct Write {
    mapping: MappingKey,
    pending: Option<PendingPlacement>,
    placed: Option<(Locator, i64)>,
    synchronous: bool,
    reply: Option<ReplyWrite>,
}
struct BlockedWrite { mapping: MappingKey, bytes: Box<[u8]>, synchronous: bool, reply: ReplyWrite }
struct Sync { ino: Option<u64>, in_cut: bool, reply: ReplyEmpty }
enum Selecting { Writes([bool; MAX_WRITES]), Retire, Mkdir(InodeKey, ReplyEntry, [bool; MAX_WRITES]) }

struct Arena {
    writer: Option<Writer>,
    sockets: PathBuf,
    handles: BTreeMap<u64, Handle>,
    last_handle: u64,
    reads: [Option<Read>; 2],
    writes: [Option<Write>; MAX_WRITES],
    broken: bool,
    buffered: bool,
    write_window: WriteWindow,
    sealing: bool,
    overlap_successor: bool,
    trim: bool,
    successor: Option<usize>,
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
        let live = &self.owner().state().live;
        let mkdir = self.owner().visible_mkdir();
        let entry = if ino == ROOT {
            mkdir.map(|(_, _, parent)| parent).or(live.root_inode.as_ref()).map(|inode| (ROOT_INODE, inode))
        } else if let Some((key, child, _)) = mkdir.filter(|(key, _, _)| key.0 == ino) {
            Some((key, child))
        } else {
            live.inodes.range(InodeKey(ino, 0)..=InodeKey(ino, u64::MAX))
                .next().map(|(&key, inode)| (key, inode))
        };
        let (key, kind, size, mode, uid, gid, nlink, mut times) = match entry {
            Some((key, inode)) => (key, Self::kind(inode.mode), inode.size, inode.mode as u16 & 0o7777,
                inode.uid, inode.gid, inode.nlink, inode.times_ns),
            None if ino == ROOT => (ROOT_INODE, FileType::Directory, 0, 0o755, 0, 0, 2, [0; 4]),
            None => return None,
        };
        if let Some((_, changed)) = self.writes.iter().flatten()
            .find(|w| w.reply.is_none() && w.mapping.0 == key).and_then(|w| w.placed) {
            times[1] = changed;
            times[2] = changed;
        }
        Some((key, FileAttr { ino, size, blocks: size / 512, atime: time(times[0]), mtime: time(times[1]),
            ctime: time(times[2]), crtime: time(times[3]), kind, perm: mode, nlink,
            uid, gid, rdev: 0, blksize: GRAIN_BYTES as u32, flags: 0,
        }))
    }

    fn kind(mode: u32) -> FileType {
        if mode & 0o170000 == 0o040000 { FileType::Directory } else { FileType::RegularFile }
    }

    fn handle(&self, ino: u64, fh: u64) -> Result<Handle, i32> {
        let handle = self.handles.get(&fh).copied().ok_or(libc::EBADF)?;
        if handle.key.0 != ino { return Err(libc::EBADF); }
        if self.broken { return Err(libc::EIO); }
        Ok(handle)
    }

    fn fail_write(&mut self, ino: u64, reply: ReplyWrite, errno: i32, successor: bool) {
        reply.error(errno);
        for entry in &mut self.syncs {
            if entry.as_ref().is_some_and(|sync| (!successor || !sync.in_cut) && sync.ino.is_none_or(|target| target == ino)) {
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
                    self.writes[index].as_mut().expect("collected write").placed = Some((placed, now_ns()));
                    if self.successor != Some(index) { self.expose_write(index); }
                }
                Ok(None) => {
                    let write = self.writes[index].take().expect("collected write");
                    self.fail_write(write.mapping.0.0, write.reply.expect("issued write"), if busy { libc::EAGAIN } else { libc::EIO }, self.successor == Some(index));
                }
                Err(error) => {
                    eprintln!("arena place: {error}");
                    let write = self.writes[index].take().expect("collected write");
                    self.fail_write(write.mapping.0.0, write.reply.expect("issued write"), libc::EIO, self.successor == Some(index));
                }
            }
        }
        Ok(())
    }

    fn expose_write(&mut self, index: usize) {
        let write = self.writes[index].as_ref().expect("collected write");
        let Some((placed, _)) = write.placed else { return; };
        if self.broken || write.synchronous { return; }
        let mapping = write.mapping;
        if let Err(error) = self.owner_mut().expose_placed(mapping, placed) {
            eprintln!("arena expose placement: {error}");
            self.broken = true;
        } else if self.buffered {
            self.writes[index].as_mut().expect("placed write").reply.take()
                .expect("ordinary placement reply").written(GRAIN_BYTES as u32);
        }
    }

    fn published(&mut self, done: Published, allow_trim: bool) {
        let selecting = self.selecting.take().expect("matched publication");
        let result = self.owner_mut().finish_publication(done);
        if let Err(error) = &result { eprintln!("arena publication: {error}"); self.broken = true; }
        match selecting {
            Selecting::Writes(writes) => {
                for (index, included) in writes.into_iter().enumerate() {
                    if included { self.reply_selected_write(index, result.is_ok()); }
                }
            }
            Selecting::Retire => {}
            Selecting::Mkdir(expected, reply, writes) => {
                for (index, selected) in writes.into_iter().enumerate() {
                    if selected { self.reply_selected_write(index, result.is_ok()); }
                }
                match self.attr(expected.0) {
                    Some((key, attr)) if result.is_ok() && key == expected => reply.entry(&TTL, &attr, key.1),
                    _ => { self.broken = true; reply.error(libc::EIO); }
                }
            }
        }
        for index in 0..self.syncs.len() {
            if self.syncs[index].as_ref().is_some_and(|sync| sync.in_cut) {
                let sync = self.syncs[index].take().expect("collected cut sync");
                if !self.broken && self.owner().verify_sync().is_ok() { sync.reply.ok(); }
                else { self.broken = true; sync.reply.error(libc::EIO); }
            }
        }
        if let Some(index) = self.successor.take() {
            self.sealing = self.syncs.iter().any(Option::is_some);
            if self.writes[index].is_some() { self.expose_write(index); }
        }
        if allow_trim && self.trim && !self.broken && self.waiting.is_empty() {
            if let Ok(Some(freed)) = result {
                let owner = self.writer.as_mut().expect("mounted owner");
                if let Err(error) = owner.try_trim(&self.sockets, freed) { eprintln!("arena trim post: {error}"); }
            }
        }
    }

    fn reply_selected_write(&mut self, index: usize, published: bool) {
        let write = self.writes[index].take().expect("selected write");
        if let Some(reply) = write.reply {
            if published { reply.written(GRAIN_BYTES as u32); }
            else { self.fail_write(write.mapping.0.0, reply, libc::EIO, false); }
        }
    }

    fn placed_cut(&self) -> [Option<(MappingKey, Locator, i64)>; MAX_WRITES] {
        std::array::from_fn(|i| {
            let write = self.writes[i].as_ref()?;
            let (placed, changed) = write.placed?;
            Some((write.mapping, placed, changed))
        })
    }

    fn drive_writes(&mut self) -> io::Result<()> {
        if self.broken {
            while let Some(write) = self.waiting.pop_front() {
                self.fail_write(write.mapping.0.0, write.reply, libc::EIO, false);
            }
            for index in 0..self.writes.len() {
                if self.writes[index].as_ref().is_some_and(|write| write.placed.is_some()) {
                    // The owner is fenced; the media grant stays charged
                    // until export. Only the terminal application reply leaves.
                    let write = self.writes[index].take().expect("placed write");
                    if let Some(reply) = write.reply { self.fail_write(write.mapping.0.0, reply, libc::EIO, false); }
                }
            }
            self.settle_syncs();
            return Ok(());
        }
        if self.buffered && self.selecting.is_some() { return Ok(()); }
        // Waiting and posted requests share the same finite byte budget.
        // Credit is spent only after the owner collects the exact retirement.
        while self.owner().has_free_grain() {
            let Some(write) = self.waiting.pop_front() else { break; };
            self.post_write(write, false);
        }
        if self.selecting.is_some() { return Ok(()); }
        let mut ready = self.placed_cut();
        if self.buffered {
            let sync_write = self.writes.iter().flatten().any(|write| write.synchronous);
            self.sealing |= sync_write || !self.waiting.is_empty();
            // The closed cut waits for issued placements. Do not recruit
            // arrivals while sealing; only pre-admitted waiters may drain.
            if !self.sealing || self.writes.iter().flatten().any(|write| write.pending.is_some()) {
                return Ok(());
            }
        } else if ready[0].is_some() {
            ready[1] = None;
        }
        if self.owner().visible_mkdir().is_some() || ready.iter().any(Option::is_some) {
            let work = self.owner_mut().begin_overwrites(&ready).map_err(|e| io::Error::other(e.to_string()))?;
            self.control.submit(work)?;
            self.selecting = Some(Selecting::Writes(ready.map(|write| write.is_some())));
            // Buffered syncs are Pool-scoped. Only a cut with no waiting
            // dependency and no namespace edit can admit a later body.
            if self.overlap_successor && self.waiting.is_empty() && self.owner().visible_mkdir().is_none() {
                for sync in self.syncs.iter_mut().flatten() { sync.in_cut = true; }
            }
            return Ok(());
        }
        if self.waiting.is_empty() { return Ok(()); }
        match self.owner_mut().begin_retirement().map_err(|error| io::Error::other(error.to_string()))? {
            Some(work) => {
                self.control.submit(work)?;
                self.selecting = Some(Selecting::Retire);
            }
            None if self.writes.iter().any(Option::is_some) || self.reads.iter().any(Option::is_some) => {},
            None => {
                while let Some(write) = self.waiting.pop_front() {
                    self.fail_write(write.mapping.0.0, write.reply, libc::ENOSPC, false);
                }
            }
        }
        Ok(())
    }

    fn post_write(&mut self, write: BlockedWrite, successor: bool) {
        let BlockedWrite { mapping, bytes, synchronous, reply } = write;
        let slot = self.writes.iter().position(Option::is_none).expect("charged WRITE slot");
        if successor { self.successor = Some(slot); }
        let work = match self.owner_mut().reserve(mapping, bytes) {
            Ok(Some(work)) => work,
            Ok(None) => { self.fail_write(mapping.0.0, reply, libc::EAGAIN, successor); return; }
            Err(_) => { self.fail_write(mapping.0.0, reply, libc::EIO, successor); return; }
        };
        match work.submit(&self.sockets) {
            Dispatch::Posted(pending) => self.writes[slot] = Some(Write { mapping, pending: Some(pending), placed: None, synchronous, reply: Some(reply) }),
            Dispatch::Unsent(work, error) => {
                let _ = self.owner_mut().collect(work.cancel());
                self.fail_write(mapping.0.0, reply, error.raw_os_error().unwrap_or(libc::EIO), successor);
            }
        }
    }

    fn has_write(&self, ino: u64) -> bool {
        self.writes.iter().flatten().any(|write| write.mapping.0.0 == ino)
            || self.waiting.iter().any(|write| write.mapping.0.0 == ino)
    }

    fn settle_syncs(&mut self) {
        if self.selecting.is_some() { return; }
        let idle = self.writes.iter().all(Option::is_none) && self.waiting.is_empty()
            && self.owner().visible_mkdir().is_none();
        if idle || self.broken { self.sealing = false; }
        for index in 0..self.syncs.len() {
            if self.syncs[index].as_ref().is_some_and(|sync| self.broken ||
                sync.ino.map_or(idle, |ino| !self.has_write(ino))) {
                let sync = self.syncs[index].take().expect("ready sync");
                self.reply_sync(sync.reply);
            }
        }
    }

    fn refuse_mkdir(&mut self, error: MkdirError, reply: ReplyEntry) {
        reply.error(match error {
            MkdirError::Invalid => libc::EINVAL,
            MkdirError::Exists => libc::EEXIST,
            MkdirError::Busy => libc::EAGAIN,
            MkdirError::NoSpace => libc::ENOSPC,
            MkdirError::Unsupported => libc::EOPNOTSUPP,
            MkdirError::Io(e) => { self.broken = true; eprintln!("arena mkdir: {e}"); libc::EIO }
        });
        // A failed attempt can still leave ready placements to drive.
        self.drive_or_fence();
    }

    fn drive_or_fence(&mut self) {
        if let Err(error) = self.drive_writes() {
            eprintln!("arena drive writes: {error}");
            self.broken = true;
            let _ = self.drive_writes();
        }
    }

    fn buffered_barrier(&mut self, reply: ReplyEmpty) {
        if self.broken { reply.error(libc::EIO); return; }
        let Some(slot) = self.syncs.iter_mut().find(|job| job.is_none()) else { reply.error(libc::EAGAIN); return; };
        *slot = Some(Sync { ino: None, in_cut: false, reply });
        self.settle_syncs();
        if self.syncs.iter().any(Option::is_some) {
            self.sealing = true;
            self.drive_or_fence();
        }
    }

    fn reply_sync(&self, reply: ReplyEmpty) {
        if !self.broken && self.owner().verify_sync().is_ok() { reply.ok(); }
        else { reply.error(libc::EIO); }
    }

    fn completions(&mut self) -> io::Result<()> {
        self.poll_writes()?;
        if let Err(error) = self.owner_mut().poll_trim() { eprintln!("arena trim completion: {error}"); }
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
                let mut events = Vec::with_capacity(5 + self.write_window.limit());
                events.push(PollFd::new(&kernel, PollFlags::IN));
                events.push(PollFd::new(&self.control.ready, PollFlags::IN));
                events.extend(self.reads.iter().flatten().filter_map(|job| job.pending.as_ref())
                    .map(|job| PollFd::from_borrowed_fd(job.readiness(), PollFlags::IN)));
                events.extend(self.writes.iter().flatten().filter_map(|job| job.pending.as_ref())
                    .map(|job| PollFd::from_borrowed_fd(job.readiness(), PollFlags::IN)));
                if let Some(fd) = self.owner().trim_ready_fd() {
                    events.push(PollFd::from_borrowed_fd(fd, PollFlags::IN));
                }
                match poll(&mut events, None) {
                    Ok(_) => (!events[0].revents().is_empty(), !events[1].revents().is_empty()),
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(error) => return Err(error.into()),
                }
            };
            if control_ready {
                let done = self.control.collect()?;
                self.published(done, true);
            }
            self.completions()?;
            if kernel_ready { return Ok(()); }
        }
    }
}

impl Filesystem for Arena {
    fn init(&mut self, _: &Request<'_>, config: &mut KernelConfig) -> Result<(), i32> {
        config.set_max_write(GRAIN_BYTES as u32).map_err(|_| libc::EINVAL)?;
        let _ = config.add_capabilities(crate::fusewire::init_flags::FUSE_ASYNC_DIO);
        if self.buffered && !config.request_syncfs() {
            eprintln!("arena buffered writes require negotiated FUSE SYNCFS");
            return Err(libc::EOPNOTSUPP);
        }
        Ok(())
    }

    fn destroy(&mut self) -> Result<(), i32> {
        if self.writer.is_none() { return Ok(()); }
        match self.control.stop() {
            Ok(Some(done)) => self.published(done, false),
            Ok(None) if self.selecting.is_none() => {},
            _ => self.broken = true,
        }
        // The FUSE loop is over. No client can create a new dependency.
        // Settle all acknowledged grants using the same owner and publisher,
        // without waiting for unrelated unacknowledged host requests.
        if self.buffered && !self.broken {
            let ready = self.placed_cut();
            if self.owner().visible_mkdir().is_some() || ready.iter().any(Option::is_some) {
                let writer = self.owner_mut();
                if let Err(error) = writer.begin_overwrites(&ready).and_then(|work| writer.finish_publication(work.run())) {
                    eprintln!("arena export selection: {error}");
                    self.broken = true;
                }
            }
        }
        if self.buffered && (self.writes.iter().flatten().any(|job| job.pending.is_some()) || !self.waiting.is_empty()) {
            self.broken = true;
        }
        self.reads.fill_with(|| None);
        self.writes.fill_with(|| None);
        self.syncs.fill_with(|| None);
        self.waiting.clear();
        self.writer.take().expect("checked writer").export().map_err(|error| { eprintln!("arena export: {error}"); libc::EIO })?;
        if self.broken { Err(libc::EIO) } else { Ok(()) }
    }

    fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        if self.buffered && self.broken { reply.error(libc::EIO); return; }
        let target = (parent == ROOT).then(|| {
            self.owner().visible_mkdir().and_then(|(key, child, _)|
                (child.name == name.as_bytes()).then_some(key.0))
                .or_else(|| self.owner().state().live.inodes.iter()
                    .find_map(|(key, inode)| (inode.name == name.as_bytes()).then_some(key.0)))
        }).flatten();
        match target.and_then(|ino| self.attr(ino)) {
            Some((key, attr)) => reply.entry(&TTL, &attr, key.1),
            None => reply.error(libc::ENOENT),
        }
    }

    fn getattr(&mut self, _: &Request<'_>, ino: u64, reply: ReplyAttr) {
        if self.buffered && self.broken { reply.error(libc::EIO); return; }
        match self.attr(ino) { Some((_, attr)) => reply.attr(&TTL, &attr), None => reply.error(libc::ENOENT) }
    }

    fn mkdir(&mut self, req: &Request<'_>, parent: u64, name: &OsStr, mode: u32, umask: u32, reply: ReplyEntry) {
        if self.broken { reply.error(libc::EIO); return; }
        if parent != ROOT { reply.error(libc::EOPNOTSUPP); return; }
        if self.selecting.is_some() || !self.waiting.is_empty() {
            reply.error(libc::EAGAIN);
            return;
        }
        let mode = mode & !umask;
        let uid = req.uid();
        let gid = req.gid();
        let now = now_ns();
        if self.buffered {
            if self.sealing { reply.error(libc::EAGAIN); return; }
            match self.owner_mut().reserve_mkdir(name.as_bytes(), mode, uid, gid, now) {
                Ok(key) => {
                    let (_, attr) = self.attr(key.0).expect("reserved directory is visible");
                    reply.entry(&TTL, &attr, key.1);
                }
                Err(error) => {
                    if matches!(error, MkdirError::Busy) { self.sealing = true; }
                    self.refuse_mkdir(error, reply);
                }
            }
            return;
        }
        // A placement may have arrived after the poll turn and before
        // this request. Collect it without delaying an isolated mkdir.
        if let Err(error) = self.poll_writes() {
            eprintln!("arena collect before mkdir: {error}");
            self.broken = true;
            reply.error(libc::EIO);
            return;
        }
        let ready = self.placed_cut();
        // DefaultPermissions enforces root write/search permission. This
        // carrier has no setgid parent or ACL inheritance.
        let (key, work) = match self.owner_mut().begin_mkdir(name.as_bytes(), mode, uid, gid, now, &ready) {
            Ok(issued) => issued,
            Err(error) => { self.refuse_mkdir(error, reply); return; }
        };
        if let Err(error) = self.control.submit(work) {
            eprintln!("arena mkdir dispatch: {error}");
            self.broken = true;
            reply.error(libc::EIO);
            return;
        }
        self.selecting = Some(Selecting::Mkdir(key, reply, ready.map(|write| write.is_some())));
    }

    fn readdir(&mut self, _: &Request<'_>, ino: u64, _: u64, offset: i64, mut reply: ReplyDirectory) {
        if self.buffered && self.broken { reply.error(libc::EIO); return; }
        let Some((_, attr)) = self.attr(ino) else { reply.error(libc::ENOENT); return; };
        if attr.kind != FileType::Directory { reply.error(libc::ENOTDIR); return; }
        let Ok(start) = usize::try_from(offset) else { reply.error(libc::EINVAL); return; };
        let children = (ino == ROOT).then_some(()).into_iter().flat_map(|_| {
            self.owner().state().live.inodes.iter()
                .map(|(key, inode)| (key.0, Self::kind(inode.mode), inode.name.as_slice()))
                .chain(self.owner().visible_mkdir().map(|(key, child, _)|
                    (key.0, FileType::Directory, child.name.as_slice())))
        });
        let entries = [(ino, FileType::Directory, b".".as_slice()), (ROOT, FileType::Directory, b"..".as_slice())]
            .into_iter().chain(children);
        for (index, (ino, kind, name)) in entries.enumerate().skip(start) {
            if reply.add(ino, (index + 1) as i64, kind, OsStr::from_bytes(name)) { break; }
        }
        reply.ok();
    }

    fn fsyncdir(&mut self, _: &Request<'_>, ino: u64, _: u64, _: bool, reply: ReplyEmpty) {
        if !self.attr(ino).is_some_and(|(_, attr)| attr.kind == FileType::Directory) {
            reply.error(libc::ENOTDIR);
            return;
        }
        if self.buffered { self.buffered_barrier(reply); }
        else if self.broken { reply.error(libc::EIO); }
        else if self.selecting.is_some() { reply.error(libc::EAGAIN); }
        else { self.reply_sync(reply); }
    }

    fn syncfs(&mut self, _: &Request<'_>, reply: ReplyEmpty) {
        if self.buffered { self.buffered_barrier(reply); }
        else if self.broken { reply.error(libc::EIO); }
        else if self.selecting.is_some() || !self.waiting.is_empty() || self.writes.iter().any(Option::is_some) {
            reply.error(libc::EAGAIN);
        } else { self.reply_sync(reply); }
    }

    fn open(&mut self, _: &Request<'_>, ino: u64, flags: i32, reply: ReplyOpen) {
        if self.buffered && self.broken { reply.error(libc::EIO); return; }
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
        if self.waiting.iter().any(|write| write.mapping.0.0 == ino) { reply.error(libc::EAGAIN); return; }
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

    fn write(&mut self, _: &Request<'_>, ino: u64, fh: u64, offset: i64, bytes: &[u8], write_flags: u32, flags: i32, _: Option<u64>, reply: ReplyWrite) {
        if matches!(&self.selecting, Some(Selecting::Mkdir(..))) { reply.error(libc::EAGAIN); return; }
        let handle = match self.handle(ino, fh) { Ok(handle) => handle, Err(errno) => { reply.error(errno); return; } };
        if handle.flags & libc::O_ACCMODE == libc::O_RDONLY { reply.error(libc::EBADF); return; }
        let length = self.owner().state().live.inodes[&handle.key].size;
        let Ok(offset) = u64::try_from(offset) else { reply.error(libc::EINVAL); return; };
        if bytes.len() as u64 != GRAIN_BYTES || offset % GRAIN_BYTES != 0 || offset >= length || write_flags & 1 != 0 {
            reply.error(libc::EOPNOTSUPP); return;
        }
        let mapping = (handle.key, offset / GRAIN_BYTES);
        let charged = self.waiting.len() + self.writes.iter().flatten().count();
        let synchronous = (handle.flags | flags) & libc::O_SYNC != 0;
        if self.buffered && (self.sealing || self.selecting.is_some()) {
            // The old cut already owns its exact page and row quote. A
            // disjoint successor charges the same allocator and WRITE slot;
            // it cannot contribute a dependency to that cut or its syncs.
            if self.overlap_successor && matches!(self.selecting, Some(Selecting::Writes(_)))
                && !synchronous && self.successor.is_none() && self.waiting.is_empty()
                && self.owner().visible_mkdir().is_none() && self.owner().has_free_grain()
                && charged < self.write_window.limit() && !self.has_write(ino)
                && self.syncs.iter().flatten().any(|sync| sync.in_cut)
                && self.syncs.iter().flatten().all(|sync| sync.in_cut)
            {
                self.post_write(BlockedWrite { mapping, bytes: bytes.into(), synchronous, reply }, true);
            } else {
                reply.error(libc::EAGAIN);
            }
            return;
        }
        if charged >= self.write_window.limit() || self.has_write(ino) || self.syncs.iter().flatten().any(|sync| sync.ino == Some(ino)) {
            if self.buffered {
                self.sealing = true;
                self.drive_or_fence();
            }
            reply.error(libc::EAGAIN); return;
        }
        self.waiting.push_back(BlockedWrite { mapping, bytes: bytes.into(), synchronous, reply });
        self.drive_or_fence();
    }

    fn flush(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: u64, reply: ReplyEmpty) {
        match self.handle(ino, fh) {
            Ok(_) => reply.ok(),
            Err(errno) => reply.error(errno),
        }
    }

    fn fsync(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: bool, reply: ReplyEmpty) {
        if let Err(errno) = self.handle(ino, fh) { reply.error(errno); return; }
        if self.buffered { self.buffered_barrier(reply); return; }
        if self.selecting.is_none() && !self.has_write(ino) { self.reply_sync(reply); return; }
        let Some(slot) = self.syncs.iter_mut().find(|job| job.is_none()) else { reply.error(libc::EAGAIN); return; };
        *slot = Some(Sync { ino: Some(ino), in_cut: false, reply });
    }
}

pub(super) fn run(config: Mount) -> Result<(), String> {
    if !config.pool_name.starts_with("arena-qa-") || !config.mountpoint.is_absolute() || !config.mountpoint.is_dir()
        || !std::fs::symlink_metadata(&config.member).is_ok_and(|m| m.is_file())
    { return Err("arena mount requires a disposable regular member and existing absolute mountpoint".into()); }
    if matches!(config.write_window, WriteWindow::Four) && !config.buffered {
        return Err("four arena write grants require buffered writes".into());
    }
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
    let writer = match Writer::start_with_window(&mut admitted, &config.key, config.write_window) {
        Ok(writer) => writer,
        Err(error) => {
            admitted.take().expect("remaining claim").export().map_err(|e| format!("{error}; arena export: {e}"))?;
            return Err(error.to_string());
        }
    };
    let arena = Arena { writer: Some(writer), sockets: config.sockets, handles: BTreeMap::new(), last_handle: 0,
        reads: [None, None], writes: std::array::from_fn(|_| None), broken: false, buffered: config.buffered,
        write_window: config.write_window, sealing: false, control,
        overlap_successor: config.overlap_successor, trim: config.trim, successor: None,
        selecting: None, waiting: VecDeque::with_capacity(config.write_window.limit()), syncs: [None, None] };
    let options = [MountOption::RW, MountOption::FSName(config.pool_name), MountOption::DefaultPermissions,
        MountOption::NoDev, MountOption::NoSuid, MountOption::NoExec];
    let mut session = Session::new(arena, &config.mountpoint, &options).map_err(|e| e.to_string())?;
    session.run_with_io(Arena::wait).map_err(|e| e.to_string())
}

impl Drop for Arena {
    fn drop(&mut self) { let _ = self.destroy(); }
}
