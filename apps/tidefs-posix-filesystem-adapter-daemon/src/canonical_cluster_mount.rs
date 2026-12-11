// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Canonical quorum attachment. No local member is opened and file I/O is direct.
use fuser::{
    FileAttr, Filesystem, MountOption, ReplyAttr, ReplyData, ReplyDirectory, ReplyEmpty,
    ReplyEntry, ReplyOpen, ReplyWrite, Request,
};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs, io,
    num::NonZeroU64 as Nz,
    os::unix::{ffi::OsStrExt, fs::FileTypeExt},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tidefs_cache_core::PeerReadReservation;
use tidefs_local_member::{DirectoryEntries, NamedFile};
use tidefs_pool_log::write_rpc::{
    FilesystemObservation as Observe, FilesystemQueue, FilesystemResult,
};
use tidefs_types_vfs_core::{PosixAttrs, ROOT_INODE_ID};
const ROOT: u64 = ROOT_INODE_ID.get();
const TTL: Duration = Duration::ZERO;

// Experimental holder-side trace only. Buffer records and write them after
// the FUSE session exits so a measurement cannot delay the next request.
struct DirectoryTrace {
    records: Vec<(&'static str, u64, i64, u128, u128)>,
}

impl DirectoryTrace {
    fn from_env() -> Option<Self> {
        (std::env::var_os("TIDEFS_TEST_DIRECTORY_TRACE").as_deref() == Some(OsStr::new("1")))
            .then(|| Self { records: Vec::with_capacity(512) })
    }

    fn record(&mut self, phase: &'static str, fh: u64, offset: i64,
              start: std::time::Instant, admitted: std::time::Instant) {
        if self.records.len() < self.records.capacity() {
            self.records.push((phase, fh, offset, (admitted - start).as_nanos(), admitted.elapsed().as_nanos()));
        }
    }
}

impl Drop for DirectoryTrace {
    fn drop(&mut self) {
        use std::io::Write;
        let mut out = io::BufWriter::new(io::stderr().lock());
        for (phase, fh, offset, confirm, reply) in &self.records {
            if writeln!(out, "directory-trace {phase} {fh} {offset} {confirm} {reply}").is_err() {
                break;
            }
        }
    }
}

struct Adapter<'q, 'h> {
    queue: &'q mut FilesystemQueue<'h>,
    runtime: &'q tokio::runtime::Runtime,
    owner: (u32, u32),
    handles: BTreeMap<u64, (u64, i32)>,
    directories: DirectoryCaptures,
    dir_trace: Option<DirectoryTrace>,
    last: u64,
    atomic_trunc: bool,
    // Linux DIRECT_IO can select append's offset from i_size without GETATTR.
    // Once a size change lacks its kernel reply, FSYNC can clear the quorum
    // uncertainty but cannot publish i_size. Only a new attachment may write.
    writes_need_remount: bool,
}

// These are live directory handles, not authority to answer another request.
// A shared capture is charged once, until its last handle closes.
#[derive(Default)]
struct DirectoryCaptures {
    handles: BTreeMap<u64, Arc<DirectoryEntries>>,
    reservation: Option<PeerReadReservation>,
    used: u64,
}

impl DirectoryCaptures {
    fn weight(rows: &DirectoryEntries) -> u64 {
        (std::mem::size_of::<DirectoryEntries>() + 2 * std::mem::size_of::<usize>()) as u64
            + (rows.capacity() * std::mem::size_of::<(Vec<u8>, Nz)>()) as u64
            + rows.iter().map(|(name, _)| name.capacity() as u64).sum::<u64>()
    }

    fn prepare(&self, rows: DirectoryEntries, identity: ([u8; 16], [u8; 16]))
        -> Result<(Arc<DirectoryEntries>, u64, Option<PeerReadReservation>), i32>
    {
        if let Some(prior) = self.handles.values().rev().find(|prior| prior.as_ref() == &rows) {
            return Ok((Arc::clone(prior), 0, None));
        }
        let weight = Self::weight(&rows);
        let reservation = if self.reservation.is_none() {
            let slot = PeerReadReservation::on_host(identity.0, identity.1);
            if !slot.permits_retention() {
                return Err(libc::ENOMEM);
            }
            Some(slot)
        } else {
            None
        };
        let configured = self.reservation.as_ref().or(reservation.as_ref()).is_some_and(PeerReadReservation::has_slot);
        if configured && self.used + weight > PeerReadReservation::PAYLOAD_BYTES {
            return Err(libc::ENOMEM);
        }
        Ok((Arc::new(rows), weight, reservation))
    }

    fn insert(&mut self, fh: u64, rows: Arc<DirectoryEntries>, weight: u64,
              pending: Option<PeerReadReservation>) {
        if let Some(slot) = pending {
            self.reservation = Some(slot);
        }
        self.used += weight;
        let replaced = self.handles.insert(fh, rows);
        debug_assert!(replaced.is_none());
    }

    fn remove(&mut self, fh: u64) -> bool {
        let Some(rows) = self.handles.remove(&fh) else { return false; };
        if Arc::strong_count(&rows) == 1 {
            self.used -= Self::weight(&rows);
        }
        drop(rows);
        if self.handles.is_empty() {
            debug_assert_eq!(self.used, 0);
            self.reservation = None;
        }
        true
    }
}

impl Adapter<'_, '_> {
    fn confirmed(&mut self, req: Observe<'_>) -> Result<FilesystemResult, i32> {
        self.runtime
            .block_on(self.queue.observe(req, |result| result))
            .map_err(|_| libc::EIO)
    }
    fn lookup_file(&mut self, name: &OsStr) -> Result<Option<NamedFile>, i32> {
        match self.confirmed(Observe::Lookup(name.as_bytes()))? {
            FilesystemResult::File(file, _) => Ok(Some(file)),
            FilesystemResult::Absent => Ok(None),
            FilesystemResult::Directory(_) => Err(libc::EIO),
        }
    }
    fn read_file(
        &mut self,
        node: u64,
        offset: u64,
        size: u32,
    ) -> Result<(NamedFile, Vec<u8>), i32> {
        let inode = Nz::new(node)
            .filter(|n| n.get() != ROOT)
            .ok_or(libc::ENOENT)?;
        let size = size.min(tidefs_canonical_frame::MAX_PAYLOAD as u32);
        match self.confirmed(Observe::Inode {
            inode,
            offset,
            size,
        })? {
            FilesystemResult::File(file, bytes) => Ok((file, bytes)),
            FilesystemResult::Absent => Err(libc::ENOENT),
            FilesystemResult::Directory(_) => Err(libc::EIO),
        }
    }
    fn file_attr(&self, file: NamedFile) -> FileAttr {
        super::canonical_mount::file_attr(
            file.inode.get(),
            PosixAttrs::canonical_file(self.owner, true, file.size, file.links),
        )
    }
    fn permit_mutation(&self) -> Result<(), i32> {
        if self.writes_need_remount {
            Err(libc::EIO)
        } else {
            Ok(())
        }
    }
    fn resize_file(&mut self, node: u64, size: u64) -> Result<(NamedFile, bool), i32> {
        self.permit_mutation()?;
        if node == ROOT {
            return Err(libc::EISDIR);
        }
        if size > tidefs_canonical_frame::MAX_PAYLOAD as u64 {
            return Err(libc::EFBIG);
        }
        let (mut file, _) = self.read_file(node, 0, 0)?;
        let changed = u64::from(file.size) != size;
        if let Err(e) = self.runtime.block_on(self.queue.resize(file.inode, size)) {
            self.writes_need_remount |= changed && self.queue.pending();
            return Err(mutation_errno(e));
        }
        file.size = size as u32;
        Ok((file, changed))
    }
    fn barrier(&mut self) -> Result<(), i32> {
        self.confirmed(Observe::Barrier).map(|_| ())
    }
}

fn mutation_errno(e: std::io::Error) -> i32 {
    if e.kind() == std::io::ErrorKind::StorageFull {
        libc::ENOSPC
    } else {
        libc::EIO
    }
}

impl Filesystem for Adapter<'_, '_> {
    fn init(&mut self, _: &Request<'_>, config: &mut fuser::KernelConfig) -> Result<(), i32> {
        self.atomic_trunc = config
            .add_capabilities(fuser::consts::FUSE_ATOMIC_O_TRUNC)
            .is_ok();
        Ok(())
    }
    fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        if parent != ROOT {
            return reply.error(libc::ENOTDIR);
        }
        match self.lookup_file(name) {
            Ok(Some(file)) => reply.entry(&TTL, &self.file_attr(file), 0),
            Ok(None) => reply.error(libc::ENOENT),
            Err(e) => reply.error(e),
        }
    }
    fn getattr(&mut self, _: &Request<'_>, node: u64, reply: ReplyAttr) {
        let attr = if node == ROOT {
            self.barrier().map(|_| {
                super::canonical_mount::file_attr(
                    ROOT,
                    PosixAttrs::canonical_root(self.owner, true),
                )
            })
        } else {
            self.read_file(node, 0, 0).map(|(f, _)| self.file_attr(f))
        };
        match attr {
            Ok(a) => reply.attr(&TTL, &a),
            Err(e) => reply.error(e),
        }
    }
    fn setattr(
        &mut self,
        _: &Request<'_>,
        node: u64,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        atime: Option<fuser::TimeOrNow>,
        mtime: Option<fuser::TimeOrNow>,
        ctime: Option<std::time::SystemTime>,
        fh: Option<u64>,
        crtime: Option<std::time::SystemTime>,
        chgtime: Option<std::time::SystemTime>,
        bkuptime: Option<std::time::SystemTime>,
        flags: Option<u32>,
        reply: ReplyAttr,
    ) {
        if !self.atomic_trunc
            || [mode, uid, gid, flags].iter().any(Option::is_some)
            || [atime, mtime].iter().any(Option::is_some)
            || [ctime, crtime, chgtime, bkuptime]
                .iter()
                .any(Option::is_some)
        {
            return reply.error(libc::EOPNOTSUPP);
        }
        let Some(size) = size else {
            return reply.error(libc::EOPNOTSUPP);
        };
        if let Some(fh) = fh {
            if !matches!(self.handles.get(&fh), Some(&(ino, access)) if ino == node && access != libc::O_RDONLY)
            {
                return reply.error(libc::EBADF);
            }
        }
        match self.resize_file(node, size) {
            Ok((file, changed)) => {
                self.writes_need_remount |=
                    reply.try_attr(&TTL, &self.file_attr(file)).is_err() && changed;
            }
            Err(e) => reply.error(e),
        }
    }
    fn open(&mut self, _: &Request<'_>, node: u64, flags: i32, reply: ReplyOpen) {
        let mode = flags & libc::O_ACCMODE;
        if !matches!(mode, libc::O_RDONLY | libc::O_WRONLY | libc::O_RDWR)
            || flags & libc::O_APPEND != 0
            || (flags & libc::O_TRUNC != 0 && (!self.atomic_trunc || mode == libc::O_RDONLY))
        {
            return reply.error(libc::EOPNOTSUPP);
        }
        if node == ROOT {
            return reply.error(libc::EISDIR);
        }
        if self.handles.len() + self.directories.handles.len() >= 4096 {
            return reply.error(libc::EMFILE);
        }
        let Some(fh) = self.last.checked_add(1) else {
            return reply.error(libc::EMFILE);
        };
        let result = if flags & libc::O_TRUNC != 0 {
            self.resize_file(node, 0).map(|(_, changed)| changed)
        } else {
            self.read_file(node, 0, 0).map(|_| false)
        };
        let changed = match result {
            Ok(changed) => changed,
            Err(e) => return reply.error(e),
        };
        self.last = fh;
        if reply.try_opened(fh, fuser::consts::FOPEN_DIRECT_IO).is_ok() {
            self.handles.insert(fh, (node, mode));
        } else {
            self.writes_need_remount |= changed;
        }
    }
    fn read(
        &mut self,
        _: &Request<'_>,
        node: u64,
        fh: u64,
        offset: i64,
        size: u32,
        _: i32,
        _: Option<u64>,
        reply: ReplyData,
    ) {
        if !matches!(self.handles.get(&fh), Some(&(ino, mode)) if ino == node && mode != libc::O_WRONLY)
        {
            return reply.error(libc::EBADF);
        }
        let Ok(at) = u64::try_from(offset) else {
            return reply.error(libc::EINVAL);
        };
        match self.read_file(node, at, size) {
            Ok((_, bytes)) => reply.data(&bytes),
            Err(e) => reply.error(e),
        }
    }
    fn write(
        &mut self,
        _: &Request<'_>,
        node: u64,
        fh: u64,
        offset: i64,
        data: &[u8],
        write_flags: u32,
        flags: i32,
        _: Option<u64>,
        reply: ReplyWrite,
    ) {
        if !matches!(self.handles.get(&fh), Some(&(ino, mode)) if ino == node && mode != libc::O_RDONLY)
        {
            return reply.error(libc::EBADF);
        }
        if flags & libc::O_APPEND != 0 || write_flags & fuser::consts::FUSE_WRITE_CACHE != 0 {
            return reply.error(libc::EOPNOTSUPP);
        }
        if let Err(e) = self.permit_mutation() {
            return reply.error(e);
        }
        let Ok(at) = u64::try_from(offset) else {
            return reply.error(libc::EINVAL);
        };
        if data.is_empty() {
            return reply.written(0);
        }
        let Some(end) = at
            .checked_add(data.len() as u64)
            .filter(|&end| end <= tidefs_canonical_frame::MAX_PAYLOAD as u64)
        else {
            return reply.error(libc::EFBIG);
        };
        let (file, _) = match self.read_file(node, 0, 0) {
            Ok(found) => found,
            Err(e) => return reply.error(e),
        };
        let grew = end > u64::from(file.size);
        match self
            .runtime
            .block_on(self.queue.overwrite(file.inode, at, data))
        {
            Ok(()) => {
                self.writes_need_remount |= reply.try_written(data.len() as u32).is_err() && grew
            }
            Err(e) => {
                self.writes_need_remount |= grew && self.queue.pending();
                reply.error(mutation_errno(e));
            }
        }
    }
    fn release(
        &mut self,
        _: &Request<'_>,
        node: u64,
        fh: u64,
        _: i32,
        _: Option<u64>,
        _: bool,
        reply: ReplyEmpty,
    ) {
        if self.handles.get(&fh).map(|p| p.0) != Some(node) {
            return reply.error(libc::EBADF);
        }
        self.handles.remove(&fh);
        reply.ok();
    }
    fn rename(
        &mut self,
        _: &Request<'_>,
        parent: u64,
        from: &OsStr,
        target_parent: u64,
        to: &OsStr,
        flags: u32,
        reply: ReplyEmpty,
    ) {
        if parent != ROOT || target_parent != ROOT {
            return reply.error(libc::ENOTDIR);
        }
        if flags != 0 {
            return reply.error(libc::EOPNOTSUPP);
        }
        if let Err(e) = self.permit_mutation() {
            return reply.error(e);
        }
        let (from, to) = (from.as_bytes(), to.as_bytes());
        use tidefs_canonical_frame::namespace_wire::valid_name;
        if valid_name(from).is_err() || valid_name(to).is_err() {
            return reply.error(libc::EINVAL);
        }
        if !self.queue.pending() {
            let rows = match self.confirmed(Observe::Directory) {
                Ok(FilesystemResult::Directory(rows)) => rows,
                Ok(_) => return reply.error(libc::EIO),
                Err(e) => return reply.error(e),
            };
            // Names come from one fresh verified root, not an open directory
            // capture. No other attachment can mutate between this check and
            // the edit, which still checks the exact predecessor at the voter.
            let lookup = |name| {
                rows.binary_search_by(|(row, _)| row.as_slice().cmp(name))
                    .ok()
                    .map(|i| rows[i].1)
            };
            let Some(source) = lookup(from) else {
                return reply.error(libc::ENOENT);
            };
            // No distributed orphan pins yet: replacing a distinct inode
            // would unlink it while an open file description can still exist.
            match lookup(to) {
                Some(inode) if inode == source => return reply.ok(),
                Some(_) => return reply.error(libc::EOPNOTSUPP),
                None => (),
            }
        }
        match self.runtime.block_on(self.queue.rename(from, to)) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(mutation_errno(e)),
        }
    }
    fn opendir(&mut self, _: &Request<'_>, node: u64, flags: i32, reply: ReplyOpen) {
        if node != ROOT {
            return reply.error(libc::ENOTDIR);
        }
        if flags & libc::O_ACCMODE != libc::O_RDONLY {
            return reply.error(libc::EISDIR);
        }
        // Each capture is at most one Names frame. Keep a separate small
        // limit on retained snapshots, not just the shared handle counter.
        if self.directories.handles.len() >= 64 || self.handles.len() + self.directories.handles.len() >= 4096 {
            return reply.error(libc::EMFILE);
        }
        let Some(fh) = self.last.checked_add(1) else {
            return reply.error(libc::EMFILE);
        };
        let start = self.dir_trace.as_ref().map(|_| std::time::Instant::now());
        match self.confirmed(Observe::Directory) {
            Ok(FilesystemResult::Directory(rows)) => {
                let confirmed = start.map(|_| std::time::Instant::now());
                // A failed reply drops a tentative cell and rows without
                // inserting a handle. Existing handles are untouched.
                let (rows, weight, slot) = match self.directories.prepare(rows, self.queue.dataset_identity()) {
                    Ok(prepared) => prepared,
                    Err(error) => return reply.error(error),
                };
                self.last = fh;
                if reply.try_opened(fh, 0).is_ok() {
                    self.directories.insert(fh, rows, weight, slot);
                    if let (Some(trace), Some(start), Some(confirmed)) = (&mut self.dir_trace, start, confirmed) {
                        trace.record("open", fh, 0, start, confirmed);
                    }
                }
            }
            _ => reply.error(libc::EIO),
        }
    }
    fn readdir(&mut self, _: &Request<'_>, node: u64, fh: u64, offset: i64, reply: ReplyDirectory) {
        if node != ROOT || !self.directories.handles.contains_key(&fh) {
            return reply.error(libc::EBADF);
        }
        // An open handle preserves ordering and cookies, not authority to
        // respond from cached names after loss of the selected quorum view.
        let start = self.dir_trace.as_ref().map(|_| std::time::Instant::now());
        if let Err(e) = self.barrier() {
            return reply.error(e);
        }
        let confirmed = start.map(|_| std::time::Instant::now());
        super::canonical_mount::directory_page(&self.directories.handles[&fh], offset, reply);
        if let (Some(trace), Some(start), Some(confirmed)) = (&mut self.dir_trace, start, confirmed) {
            trace.record("read", fh, offset, start, confirmed);
        }
    }
    fn releasedir(&mut self, _: &Request<'_>, node: u64, fh: u64, _: i32, reply: ReplyEmpty) {
        if node != ROOT || !self.directories.remove(fh) {
            return reply.error(libc::EBADF);
        }
        reply.ok();
    }
    fn fsync(&mut self, _: &Request<'_>, node: u64, fh: u64, _: bool, reply: ReplyEmpty) {
        if self.handles.get(&fh).map(|p| p.0) != Some(node) {
            return reply.error(libc::EBADF);
        }
        self.sync_queue(reply);
    }
    fn fsyncdir(&mut self, _: &Request<'_>, node: u64, fh: u64, _: bool, reply: ReplyEmpty) {
        if node != ROOT || !self.directories.handles.contains_key(&fh) {
            return reply.error(libc::EBADF);
        }
        self.sync_queue(reply);
    }
    fn syncfs(&mut self, _: &Request<'_>, reply: ReplyEmpty) {
        self.sync_queue(reply);
    }
}

impl Adapter<'_, '_> {
    fn sync_queue(&mut self, reply: ReplyEmpty) {
        match self.runtime.block_on(self.queue.sync()) {
            Ok(()) => reply.ok(),
            Err(_) => reply.error(libc::EIO),
        }
    }
}

/// The blocking FUSE session returns only after the mount has stopped.
/// Caller retains the queue and can then perform an authenticated return.
pub fn run_quorum_mount(
    path: &Path,
    queue: &mut FilesystemQueue<'_>,
    runtime: &tokio::runtime::Runtime,
) -> io::Result<()> {
    let path = path.canonicalize()?;
    if fs::read_dir(&path)?.next().is_some()
        || !fs::metadata("/dev/fuse")?.file_type().is_char_device()
    {
        return Err(io::Error::other(
            "need an empty mount directory and a FUSE device",
        ));
    }
    let mut adapter = Adapter {
        queue,
        runtime,
        owner: (
            rustix::process::geteuid().as_raw(),
            rustix::process::getegid().as_raw(),
        ),
        handles: BTreeMap::new(),
        directories: DirectoryCaptures::default(),
        dir_trace: DirectoryTrace::from_env(),
        last: 0,
        atomic_trunc: false,
        writes_need_remount: false,
    };
    adapter.barrier().map_err(io::Error::from_raw_os_error)?;
    fuser::mount2(
        adapter,
        path,
        &[
            MountOption::RW,
            MountOption::NoDev,
            MountOption::NoSuid,
            MountOption::NoExec,
            MountOption::NoAtime,
            MountOption::DefaultPermissions,
            MountOption::FSName("tidefs-cluster".into()),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_storage_returns_weight_only_after_the_last_handle() {
        let mut captures = DirectoryCaptures::default();
        let rows = Arc::new(vec![(vec![b'a'], Nz::MIN)]);
        let weight = DirectoryCaptures::weight(&rows);
        captures.insert(1, Arc::clone(&rows), weight, None);
        captures.insert(2, rows, 0, None);
        assert!(captures.remove(1));
        assert_eq!(captures.used, weight);
        assert!(!captures.remove(1));
        assert!(captures.remove(2));
        assert_eq!(captures.used, 0);
    }
}
