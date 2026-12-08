// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Narrow, uncached canonical quorum attachment. No local member is opened.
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
    time::Duration,
};
use tidefs_local_member::{DirectoryEntries, NamedFile};
use tidefs_pool_log::write_rpc::{
    FilesystemObservation as Observe, FilesystemQueue, FilesystemResult,
};
use tidefs_types_vfs_core::{PosixAttrs, ROOT_INODE_ID};
const ROOT: u64 = ROOT_INODE_ID.get();
const TTL: Duration = Duration::ZERO;

struct Adapter<'q, 'h> {
    queue: &'q mut FilesystemQueue<'h>,
    runtime: &'q tokio::runtime::Runtime,
    owner: (u32, u32),
    handles: BTreeMap<u64, (u64, i32)>,
    directories: BTreeMap<u64, DirectoryEntries>,
    last: u64,
    atomic_trunc: bool,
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
    fn resize_file(&mut self, node: u64, size: u64) -> Result<(), i32> {
        if node == ROOT {
            return Err(libc::EISDIR);
        }
        if size > tidefs_canonical_frame::MAX_PAYLOAD as u64 {
            return Err(libc::EFBIG);
        }
        let inode = Nz::new(node).ok_or(libc::ENOENT)?;
        if !self.queue.pending() {
            self.read_file(node, 0, 0)?;
        }
        self.runtime
            .block_on(self.queue.resize(inode, size))
            .map_err(|_| libc::EIO)
    }
    fn barrier(&mut self) -> Result<(), i32> {
        self.confirmed(Observe::Barrier).map(|_| ())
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
        if let Err(e) = self.resize_file(node, size) {
            return reply.error(e);
        }
        match self.read_file(node, 0, 0) {
            Ok((file, _)) => reply.attr(&TTL, &self.file_attr(file)),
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
            self.resize_file(node, 0)
        } else {
            self.read_file(node, 0, 0).map(|_| ())
        };
        if let Err(e) = result {
            return reply.error(e);
        }
        self.last = fh;
        self.handles.insert(fh, (node, mode));
        reply.opened(fh, fuser::consts::FOPEN_DIRECT_IO);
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
        let (Some(inode), Ok(at)) = (Nz::new(node), u64::try_from(offset)) else {
            return reply.error(libc::EINVAL);
        };
        if data.is_empty() {
            return reply.written(0);
        }
        if at
            .checked_add(data.len() as u64)
            .is_none_or(|end| end > tidefs_canonical_frame::MAX_PAYLOAD as u64)
        {
            return reply.error(libc::EFBIG);
        }
        // If a write is pending, only exact retry can enter the queue.
        if !self.queue.pending() {
            if let Err(e) = self.read_file(node, 0, 0) {
                return reply.error(e);
            }
        }
        match self.runtime.block_on(self.queue.overwrite(inode, at, data)) {
            Ok(()) => reply.written(data.len() as u32),
            Err(_) => reply.error(libc::EIO),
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
        if !self.queue.pending() {
            let source = match self.lookup_file(from) {
                Ok(Some(file)) => file,
                Ok(None) => return reply.error(libc::ENOENT),
                Err(e) => return reply.error(e),
            };
            // This initial profile has no distributed orphan pins. Do not
            // unlink a distinct target through rename until those exist.
            match self.lookup_file(to) {
                Ok(Some(file)) if file.inode == source.inode => return reply.ok(),
                Ok(Some(_)) => return reply.error(libc::EOPNOTSUPP),
                Ok(None) => (),
                Err(e) => return reply.error(e),
            }
        }
        match self
            .runtime
            .block_on(self.queue.rename(from.as_bytes(), to.as_bytes()))
        {
            Ok(()) => reply.ok(),
            Err(_) => reply.error(libc::EIO),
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
        match self.confirmed(Observe::Directory) {
            Ok(FilesystemResult::Directory(rows)) => {
                self.last = fh;
                self.directories.insert(fh, rows);
                reply.opened(fh, 0);
            }
            _ => reply.error(libc::EIO),
        }
    }
    fn readdir(&mut self, _: &Request<'_>, node: u64, fh: u64, offset: i64, reply: ReplyDirectory) {
        if node != ROOT || !self.directories.contains_key(&fh) {
            return reply.error(libc::EBADF);
        }
        // An open handle preserves ordering and cookies, not authority to
        // respond from cached names after loss of the selected quorum view.
        if let Err(e) = self.barrier() {
            return reply.error(e);
        }
        super::canonical_mount::directory_page(&self.directories[&fh], offset, reply);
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
        match self.runtime.block_on(self.queue.sync()) {
            Ok(()) => reply.ok(),
            Err(_) => reply.error(libc::EIO),
        }
    }
    fn syncfs(&mut self, _: &Request<'_>, reply: ReplyEmpty) {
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
        directories: BTreeMap::new(),
        last: 0,
        atomic_trunc: false,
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
