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
use tidefs_canonical_frame::namespace_wire::{valid_name, MAX_NAME_BYTES};
use tidefs_local_member::{DirectoryEntries, NamedFile};
use tidefs_pool_log::write_rpc::{FilesystemQueue, FilesystemResult};
use tidefs_types_vfs_core::{PosixAttrs, ROOT_INODE_ID};
const ROOT: u64 = ROOT_INODE_ID.get();
const TTL: Duration = Duration::ZERO;

fn file_inode(node: u64) -> Option<Nz> {
    Nz::new(node).filter(|n| n.get() != ROOT)
}

// Opt-in diagnostic only. Store bounded timestamps and static labels; never
// write a trace from inside a kernel callback.
#[derive(Default)]
struct NamespaceTrace(Vec<(&'static str, u64, u64)>);

impl NamespaceTrace {
    fn from_env() -> Self {
        if std::env::var_os("TIDEFS_TEST_NAMESPACE_TRACE").as_deref() == Some(OsStr::new("1")) {
            Self(Vec::with_capacity(4096))
        } else {
            Self::default()
        }
    }

    fn now() -> u64 {
        // Use the same Linux clock as the fixture and the voter pread probe.
        let mut stamp = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        let ok = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut stamp) } == 0;
        if ok { stamp.tv_sec as u64 * 1_000_000_000 + stamp.tv_nsec as u64 } else { 0 }
    }

    fn start(&self) -> Option<u64> {
        (self.0.len() < self.0.capacity()).then(Self::now)
    }

    fn finish(&mut self, phase: &'static str, start: Option<u64>) {
        if let Some(start) = start {
            self.0.push((phase, start, Self::now()));
        }
    }
}

struct Adapter<'q, 'h> {
    queue: &'q mut FilesystemQueue<'h>,
    report: &'q mut QuorumMountReport,
    trace: NamespaceTrace,
    runtime: &'q tokio::runtime::Runtime,
    owner: (u32, u32),
    handles: BTreeMap<u64, (u64, i32)>,
    // None is a live sync-only handle. It never acquires a capture.
    directories: BTreeMap<u64, Option<Arc<DirectoryEntries>>>,
    last: u64,
    atomic_trunc: bool,
}

// Reuse storage, not authority. The caller has already checked a fresh
// observation, including names, order and inode numbers. At most 64 handles
// participate, and no capture outlives its last handle.
fn share_directory(
    directories: &BTreeMap<u64, Option<Arc<DirectoryEntries>>>,
    rows: DirectoryEntries,
) -> Arc<DirectoryEntries> {
    match directories
        .values()
        .rev()
        .flatten()
        .find(|prior| prior.as_ref() == &rows)
    {
        Some(prior) => Arc::clone(prior),
        None => Arc::new(rows),
    }
}

impl Adapter<'_, '_> {
    fn lookup_file(&mut self, name: &OsStr) -> Result<Option<NamedFile>, i32> {
        if name.len() > MAX_NAME_BYTES {
            return Err(libc::ENAMETOOLONG);
        }
        let start = self.trace.start();
        let result = self.runtime.block_on(self.queue.lookup(name.as_bytes()));
        let phase = match &result {
            Ok(FilesystemResult::File(..)) => "lookup-hit",
            Ok(FilesystemResult::Absent) => "lookup-miss",
            _ => "lookup-error",
        };
        self.trace.finish(phase, start);
        match result.map_err(|_| libc::EIO)?
        {
            FilesystemResult::File(file, _) => Ok(Some(file)),
            FilesystemResult::Absent => Ok(None),
            FilesystemResult::Directory(_) | FilesystemResult::RenameOperands(_) => Err(libc::EIO),
        }
    }
    fn read_file(
        &mut self,
        node: u64,
        offset: u64,
        size: u32,
    ) -> Result<(NamedFile, Vec<u8>), i32> {
        let inode = file_inode(node).ok_or(libc::ENOENT)?;
        let size = size.min(tidefs_canonical_frame::MAX_PAYLOAD as u32);
        match self
            .runtime
            .block_on(self.queue.read_range(inode, offset, size))
            .map_err(|_| libc::EIO)?
        {
            FilesystemResult::File(file, bytes) => Ok((file, bytes)),
            FilesystemResult::Absent => Err(libc::ENOENT),
            FilesystemResult::Directory(_) | FilesystemResult::RenameOperands(_) => Err(libc::EIO),
        }
    }
    fn confirmed_inode(&mut self, node: u64, phase: &'static str) -> Result<NamedFile, i32> {
        let inode = file_inode(node).ok_or(libc::ENOENT)?;
        let start = self.trace.start();
        let result = self.runtime.block_on(self.queue.mounted_inode(inode));
        self.trace.finish(phase, start);
        result.map_err(|_| libc::EIO)?.ok_or(libc::ENOENT)
    }

    fn confirm_view(&mut self, phase: &'static str) -> io::Result<()> {
        let start = self.trace.start();
        let result = self.runtime.block_on(self.queue.check_mounted_view());
        self.trace.finish(phase, start);
        result
    }
    fn file_attr(&self, file: NamedFile) -> FileAttr {
        super::canonical_mount::file_attr(
            file.inode.get(),
            PosixAttrs::canonical_file(self.owner, true, file.size, file.links),
        )
    }
    // Never write to a potentially blocked log while serving the kernel.
    // Only the first error survives. Neither file operands nor arbitrary
    // peer error messages belong in the mount summary.
    fn remember_write_failure(&mut self, step: &str) {
        self.report.first_write_failure.get_or_insert_with(|| {
            let mut line = format!("first write EIO during {step}");
            if let Some((slot, kind)) = self.queue.first_failed_route() {
                use std::fmt::Write;
                let _ = write!(line, "; first failed route: voter {slot}");
                if let Some(phase) = self.queue.first_failed_edit_phase() {
                    let _ = write!(line, " during {phase}");
                }
                let _ = write!(line, " ({kind:?})");
            }
            line
        });
    }

    fn permit_mutation(&self) -> Result<(), i32> {
        if self.report.writes_need_remount {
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
        let inode = file_inode(node).ok_or(libc::ENOENT)?;
        let mut file = self
            .runtime
            .block_on(self.queue.inode_before_edit(inode))
            .map_err(|_| libc::EIO)?
            .ok_or(libc::ENOENT)?;
        // The fresh quorum read verified the inode and its contents. This
        // mount has no timestamp or mode change to commit at equal length.
        if u64::from(file.size) == size {
            return Ok((file, false));
        }
        if let Err(e) = self.runtime.block_on(self.queue.resize(file.inode, size)) {
            self.report.writes_need_remount |= self.queue.pending();
            return Err(mutation_errno(e));
        }
        file.size = size as u32;
        Ok((file, true))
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
        // Without this opt-in Linux can complete syncfs without asking the quorum.
        config.request_syncfs();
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
            // Linux checks root permissions before OPENDIR. Only the fixed
            // mount attributes are available on the way to a recovery sync.
            if !self.queue.pending() {
                if self.confirm_view("getattr-root").is_err() {
                    return reply.error(libc::EIO);
                }
            }
            Ok(super::canonical_mount::file_attr(
                ROOT,
                PosixAttrs::canonical_root(self.owner, true),
            ))
        } else {
            self.confirmed_inode(node, "getattr-file").map(|file| self.file_attr(file))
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
                self.report.writes_need_remount |=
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
        if self.handles.len() + self.directories.len() >= 4096 {
            return reply.error(libc::EMFILE);
        }
        let Some(fh) = self.last.checked_add(1) else {
            return reply.error(libc::EMFILE);
        };
        let result = if flags & libc::O_TRUNC != 0 {
            self.resize_file(node, 0).map(|(_, changed)| changed)
        } else {
            self.confirmed_inode(node, "open-file").map(|_| false)
        };
        let changed = match result {
            Ok(changed) => changed,
            Err(e) => return reply.error(e),
        };
        self.last = fh;
        if reply.try_opened(fh, fuser::consts::FOPEN_DIRECT_IO).is_ok() {
            self.handles.insert(fh, (node, mode));
        } else {
            self.report.writes_need_remount |= changed;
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
        let Some(inode) = file_inode(node) else {
            return reply.error(libc::ENOENT);
        };
        let size = match self.runtime.block_on(self.queue.inode_before_edit(inode)) {
            Ok(Some(file)) => file.size,
            Ok(None) => return reply.error(libc::ENOENT),
            Err(_) => {
                // A previous unresolved request can also block this check.
                if !self.queue.pending() {
                    self.remember_write_failure("inode check; edit not submitted");
                }
                return reply.error(libc::EIO);
            }
        };
        let grew = end > u64::from(size);
        match self.runtime.block_on(self.queue.overwrite(inode, at, data)) {
            Ok(()) => {
                self.report.writes_need_remount |=
                    reply.try_written(data.len() as u32).is_err() && grew
            }
            Err(e) => {
                let pending = self.queue.pending();
                self.report.writes_need_remount |= grew && pending;
                let errno = mutation_errno(e);
                if errno == libc::EIO {
                    self.remember_write_failure(if pending {
                        "edit; outcome pending at failure"
                    } else {
                        "edit; no pending request at failure"
                    });
                }
                reply.error(errno);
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
        if from.len() > MAX_NAME_BYTES || to.len() > MAX_NAME_BYTES {
            return reply.error(libc::ENAMETOOLONG);
        }
        if valid_name(from).is_err() || valid_name(to).is_err() {
            return reply.error(libc::EINVAL);
        }
        if !self.queue.pending() {
            // Read both bindings from one verified root. The edit still
            // checks the exact predecessor at the voter.
            let [source, target] = match self.runtime.block_on(self.queue.rename_operands(from, to))
            {
                Ok(pair) => pair,
                Err(_) => return reply.error(libc::EIO),
            };
            let Some(source) = source else {
                return reply.error(libc::ENOENT);
            };
            // No distributed orphan pins yet: replacing a distinct inode
            // would unlink it while an open file description can still exist.
            match target {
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
        if self.directories.len() >= 64 || self.handles.len() + self.directories.len() >= 4096 {
            return reply.error(libc::EMFILE);
        }
        let Some(fh) = self.last.checked_add(1) else {
            return reply.error(libc::EMFILE);
        };
        let rows = if self.queue.pending() {
            // A failed O_TRUNC can leave no descriptor to fsync. Opening
            // the root must neither retry the edit nor offer any names.
            None
        } else {
            let start = self.trace.start();
            let result = self.runtime.block_on(self.queue.capture_directory());
            self.trace.finish("opendir", start);
            match result {
                Ok(rows) => Some(rows),
                Err(_) => return reply.error(libc::EIO),
            }
        };
        self.last = fh;
        if reply.try_opened(fh, 0).is_ok() {
            let capture = rows.map(|rows| share_directory(&self.directories, rows));
            self.directories.insert(fh, capture);
        }
    }
    fn readdir(&mut self, _: &Request<'_>, node: u64, fh: u64, offset: i64, reply: ReplyDirectory) {
        if node != ROOT || !self.directories.contains_key(&fh) {
            return reply.error(libc::EBADF);
        }
        // An open handle preserves ordering and cookies, not authority to
        // respond from cached names after loss of the selected quorum view.
        if self.directories[&fh].is_none() {
            return reply.error(libc::EIO);
        }
        if self.confirm_view(if offset == 0 { "readdir-start" } else { "readdir-next" }).is_err() {
            return reply.error(libc::EIO);
        }
        let rows = self.directories[&fh].as_deref().expect("same captured handle");
        super::canonical_mount::directory_page(rows, offset, reply);
    }
    fn releasedir(&mut self, _: &Request<'_>, node: u64, fh: u64, _: i32, reply: ReplyEmpty) {
        if node != ROOT || self.directories.remove(&fh).is_none() {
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
        if node != ROOT || !self.directories.contains_key(&fh) {
            return reply.error(libc::EBADF);
        }
        self.sync_queue(reply);
    }
    fn syncfs(&mut self, _: &Request<'_>, reply: ReplyEmpty) {
        self.sync_queue(reply);
    }
}

impl Drop for Adapter<'_, '_> {
    fn drop(&mut self) {
        self.report.namespace_trace = std::mem::take(&mut self.trace.0);
    }
}

impl Adapter<'_, '_> {
    fn sync_queue(&mut self, reply: ReplyEmpty) {
        // A fenced mount cannot start another edit. A refusal here belongs
        // to that pending edit, never to a later request or a plain barrier.
        let sync = self.queue.sync(|| self.report.writes_need_remount = false);
        match self.runtime.block_on(sync) {
            Ok(()) => reply.ok(),
            Err(_) => reply.error(libc::EIO),
        }
    }
}

/// Diagnostics for the stopped session, not evidence of grant return.
#[derive(Default)]
pub struct QuorumMountReport {
    pub first_write_failure: Option<String>,
    // Linux DIRECT_IO can select append's offset from i_size without GETATTR.
    // FSYNC cannot publish a missed i_size change. Keep the fence unless
    // exact retry proves the pending edit never changed the file.
    pub writes_need_remount: bool,
    pub namespace_trace: Vec<(&'static str, u64, u64)>,
}

/// The blocking FUSE session returns only after the mount has stopped.
/// Caller retains the queue and can then perform an authenticated return.
pub fn run_quorum_mount(
    path: &Path,
    queue: &mut FilesystemQueue<'_>,
    runtime: &tokio::runtime::Runtime,
    report: &mut QuorumMountReport,
) -> io::Result<()> {
    *report = QuorumMountReport::default();
    let path = path.canonicalize()?;
    if fs::read_dir(&path)?.next().is_some()
        || !fs::metadata("/dev/fuse")?.file_type().is_char_device()
    {
        return Err(io::Error::other(
            "need an empty mount directory and a FUSE device",
        ));
    }
    runtime
        .block_on(queue.check_mounted_view())
        .map_err(|_| io::Error::from_raw_os_error(libc::EIO))?;
    let adapter = Adapter {
        queue,
        report,
        trace: NamespaceTrace::from_env(),
        runtime,
        owner: (
            rustix::process::geteuid().as_raw(),
            rustix::process::getegid().as_raw(),
        ),
        handles: BTreeMap::new(),
        directories: BTreeMap::new(),
        last: 0,
        atomic_trunc: false,
    };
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
    fn directory_storage_shares_exact_rows_and_drops_after_last_close() {
        let entries = |name: u8, inode| vec![(vec![name], Nz::new(inode).unwrap())];
        let mut handles = BTreeMap::new();
        for id in 0..64 {
            let rows = share_directory(&handles, entries(b'a', 2));
            handles.insert(id, Some(rows));
        }
        let first = handles[&0].as_ref().unwrap();
        assert!(handles
            .values()
            .flatten()
            .all(|other| Arc::ptr_eq(first, other)));
        let renamed = share_directory(&handles, entries(b'b', 2));
        let replaced = share_directory(&handles, entries(b'a', 3));
        assert!(!Arc::ptr_eq(first, &renamed));
        assert!(!Arc::ptr_eq(first, &replaced));
        let old = Arc::downgrade(first);
        handles.pop_first();
        assert!(old.upgrade().is_some());
        handles.clear();
        assert!(old.upgrade().is_none());
        assert_eq!(*renamed, entries(b'b', 2));
        assert_eq!(*replaced, entries(b'a', 3));
    }
}
