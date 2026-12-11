// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A verified, locked namespace with explicit read-only or limited editing. No legacy
//! import, pathname-based data reads, writeback cache, or synthesized write receipts.
use std::path::PathBuf;
use tidefs_canonical_frame::DatasetId;
use tidefs_local_member::{MemberIdentity, RootExpectation};

pub struct CanonicalMount {
    member: PathBuf,
    mountpoint: PathBuf,
    identity: MemberIdentity,
    dataset: DatasetId,
    expectation: RootExpectation,
    edit: bool,
    snapshot: Option<[u8; 16]>,
}
impl CanonicalMount {
    pub fn with_snapshot(mut self, snapshot: Option<[u8; 16]>) -> Result<Self, String> {
        if self.edit && snapshot.is_some() {
            return Err("a filesystem snapshot is read-only".into());
        }
        self.snapshot = snapshot;
        Ok(self)
    }
    pub fn new(
        member: PathBuf,
        mountpoint: PathBuf,
        pool: &str,
        member_id: &str,
        dataset: &str,
        expectation: impl Into<RootExpectation>,
        edit: bool,
    ) -> Result<Self, String> {
        fn id(s: &str, what: &str) -> Result<[u8; 16], String> {
            let err = || format!("{what} must be 32 hexadecimal digits");
            if s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(err());
            }
            let mut b = [0; 16];
            for (i, out) in b.iter_mut().enumerate() {
                *out = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|_| err())?;
            }
            Ok(b)
        }
        Ok(Self {
            member,
            mountpoint,
            identity: MemberIdentity {
                pool: id(pool, "pool ID")?,
                member: id(member_id, "member ID")?,
            },
            dataset: DatasetId(id(dataset, "filesystem ID")?),
            snapshot: None,
            expectation: expectation.into(),
            edit,
        })
    }
}
#[cfg(not(target_os = "linux"))]
pub(super) fn run(_: CanonicalMount) -> Result<(), String> {
    Err("canonical FUSE attachment requires Linux".into())
}
#[cfg(target_os = "linux")]
pub(super) use linux::mount as run;
#[cfg(all(target_os = "linux", feature = "cluster"))]
pub(crate) use linux::{directory_page, file_attr};

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use fuser::{
        FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyData, ReplyDirectory,
        ReplyEmpty, ReplyEntry, ReplyOpen, Request,
    };
    use std::collections::BTreeMap;
    use std::{
        ffi::OsStr,
        fs,
        num::NonZeroU64,
        os::unix::{ffi::OsStrExt, fs::FileTypeExt},
        time::{Duration, UNIX_EPOCH},
    };
    use tidefs_local_member::{AttachedNamespace, DirectoryEntries, Error, FileRegion, RenameMode};
    use tidefs_types_vfs_core::{read_root_directory, PosixAttrs, ROOT_INODE_ID};
    const ROOT: u64 = ROOT_INODE_ID.get();
    struct View(std::sync::Arc<std::sync::Mutex<AttachedNamespace>>);
    impl View {
        fn with<T>(
            &self,
            f: impl FnOnce(&mut AttachedNamespace) -> Result<T, Error>,
        ) -> Result<T, Error> {
            let mut view = self.0.lock().map_err(|_| Error::WriterFenced)?;
            f(&mut view)
        }
    }
    struct Adapter {
        // Drop the job before the writer. No worker holds the FUSE handle table.
        _worker: Option<tidefs_local_member::ReclaimWorker>,
        view: View,
        writable: bool,
        atomic_trunc: bool,
        last_issued: u64,
        lookups: BTreeMap<u64, u64>,
        handles: BTreeMap<u64, Open>,
        uid: u32,
        gid: u32,
    }
    enum Open {
        File { ino: u64, mode: i32 },
        Directory(DirectoryEntries),
    }
    // The exclusive table borrow prevents another issuance between the capacity
    // check and installation. Preparation can inspect handles but cannot issue one.
    fn issue_handle<T>(
        last: &mut u64,
        handles: &mut BTreeMap<u64, Open>,
        prepare: impl FnOnce(&BTreeMap<u64, Open>) -> Result<(Open, T), i32>,
    ) -> Result<(u64, T), i32> {
        include!("canonical_mount/open_issue.inc")
    }
    pub(crate) fn directory_page<N: AsRef<[u8]>>(
        names: &[(N, NonZeroU64)],
        offset: i64,
        mut r: ReplyDirectory,
    ) {
        let result = read_root_directory(names, usize::try_from(offset).ok(), |ino, next, name| {
            let kind = if ino == ROOT_INODE_ID {
                FileType::Directory
            } else {
                FileType::RegularFile
            };
            !r.add(ino.get(), next, kind, OsStr::from_bytes(name))
        });
        match result {
            Ok(()) => r.ok(),
            Err(_) => r.error(libc::EINVAL),
        }
    }

    #[test]
    fn undersized_fuse_directory_reply_is_not_eof() {
        // Unlike the application's getdents64 buffer, this is the exact
        // capacity passed to the FUSE reply builder. One dot record is 32B.
        let capture = fuser::CapturingSender::new();
        let page = |off, size| {
            directory_page::<&[u8]>(&[], off, ReplyDirectory::new(1, capture.clone(), size));
            let buf = capture.take_data();
            let errno = i32::from_ne_bytes(buf[4..8].try_into().unwrap());
            (errno, buf[16..].to_vec())
        };
        assert_eq!(page(0, 31), (-libc::EINVAL, vec![]));
        for (off, name) in [(0_i64, b".".as_slice()), (1, b"..".as_slice())] {
            let (errno, payload) = page(off, 32);
            assert_eq!(errno, 0);
            assert_eq!(payload.len(), 32);
            assert_eq!(
                i64::from_ne_bytes(payload[8..16].try_into().unwrap()),
                off + 1
            );
            assert_eq!(&payload[24..24 + name.len()], name);
        }
        assert_eq!(page(2, 0), (0, vec![]));
    }

    fn errno(e: Error) -> i32 {
        match e {
            Error::NameNotFound => libc::ENOENT,
            Error::InvalidName => libc::EINVAL,
            Error::NoSpace | Error::ProfileLimit => libc::ENOSPC,
            Error::FileTooLarge => libc::EFBIG,
            Error::NameExists => libc::EEXIST,
            Error::ReadOnly => libc::EROFS,
            Error::DetachedWrite => libc::EOPNOTSUPP,
            Error::StaleHandle => libc::ESTALE,
            _ => libc::EIO,
        }
    }
    // Birth generations are stable node IDs. Do not assign IDs by directory
    // position: a rename or an unrelated insertion would change a file's inode.
    impl Adapter {
        fn inode(&self, node: u64) -> Result<NonZeroU64, i32> {
            let n = NonZeroU64::new(node)
                .filter(|n| n.get() != ROOT)
                .ok_or(libc::ENOENT)?;
            self.view.with(|v| v.check_file(n)).map_err(errno)?;
            Ok(n)
        }
        fn remember(&mut self, ino: u64) {
            if self.writable {
                let refs = self.lookups.entry(ino).or_default();
                *refs = refs.saturating_add(1);
            }
        }
        fn file(&self, ino: u64, fh: u64) -> Result<(NonZeroU64, i32), i32> {
            match self.handles.get(&fh) {
                Some(Open::File { ino: n, mode }) if ino == *n => Ok((self.inode(ino)?, *mode)),
                _ => Err(libc::EBADF),
            }
        }
        fn barrier_file(&mut self, ino: u64, fh: u64, r: ReplyEmpty) {
            match self
                .file(ino, fh)
                .and_then(|(n, _)| self.view.with(|v| v.barrier(Some(n))).map_err(errno))
            {
                Ok(_) => r.ok(),
                Err(e) => r.error(e),
            }
        }
        fn attr(&mut self, node: u64) -> Result<FileAttr, i32> {
            let owner = (self.uid, self.gid);
            let writable = self.writable;
            let a = if node == ROOT {
                self.view.with(|v| v.check_root()).map_err(errno)?;
                PosixAttrs::canonical_root(owner, writable)
            } else {
                let (size, links) = self
                    .view
                    .with(|v| v.info(NonZeroU64::new(node).ok_or(Error::NameNotFound)?))
                    .map_err(errno)?;
                PosixAttrs::canonical_file(owner, writable, size, links)
            };
            Ok(file_attr(node, a))
        }
    }
    pub(crate) fn file_attr(node: u64, a: PosixAttrs) -> FileAttr {
        FileAttr {
            ino: node,
            size: a.size,
            blocks: a.blocks_512,
            atime: UNIX_EPOCH,
            mtime: UNIX_EPOCH,
            ctime: UNIX_EPOCH,
            crtime: UNIX_EPOCH,
            kind: if a.is_dir() {
                FileType::Directory
            } else {
                FileType::RegularFile
            },
            perm: a.mode_perms() as u16,
            nlink: a.nlink,
            uid: a.uid,
            gid: a.gid,
            rdev: a.rdev,
            blksize: a.blksize,
            flags: 0,
        }
    }
    impl Filesystem for Adapter {
        fn init(&mut self, _: &Request<'_>, config: &mut fuser::KernelConfig) -> Result<(), i32> {
            self.atomic_trunc = self.writable
                && config
                    .add_capabilities(fuser::consts::FUSE_ATOMIC_O_TRUNC)
                    .is_ok();
            // A standalone size change must not be confused with the kernel
            // splitting O_TRUNC from open. Admit both only with this handshake.
            Ok(())
        }
        fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, r: ReplyEntry) {
            if parent != ROOT {
                return r.error(libc::ENOTDIR);
            }
            match self.view.with(|v| v.lookup_entry(name.as_bytes())) {
                Ok(file) => {
                    let ino = file.inode.get();
                    let attrs = PosixAttrs::canonical_file(
                        (self.uid, self.gid),
                        self.writable,
                        file.size,
                        file.links,
                    );
                    self.remember(ino);
                    r.entry(&Duration::ZERO, &file_attr(ino, attrs), ino)
                }
                Err(e) => r.error(errno(e)),
            }
        }
        fn forget(&mut self, _: &Request<'_>, ino: u64, nlookup: u64) {
            if let Some(refs) = self.lookups.get_mut(&ino) {
                if *refs != u64::MAX {
                    *refs = refs.saturating_sub(nlookup);
                    if *refs == 0 {
                        self.lookups.remove(&ino);
                    }
                }
            }
        }
        fn create(
            &mut self,
            req: &Request<'_>,
            parent: u64,
            name: &OsStr,
            mode: u32,
            umask: u32,
            flags: i32,
            r: fuser::ReplyCreate,
        ) {
            if !self.writable {
                return r.error(libc::EROFS);
            }
            if parent != ROOT {
                return r.error(libc::ENOTDIR);
            }
            // No mode or ownership fields exist on this profile's inode. Never
            // create a more permissive file than the caller requested.
            if mode & libc::S_IFMT != libc::S_IFREG
                || (mode & 0o7777 & !(umask & 0o777)) != 0o600
                || req.uid() != self.uid
                || req.gid() != self.gid
                || flags & libc::O_ACCMODE == 3
                || flags & libc::O_APPEND != 0
            {
                return r.error(libc::EOPNOTSUPP);
            }
            let (view, lookups) = (&mut self.view, &self.lookups);
            let (fh, node) =
                match issue_handle(&mut self.last_issued, &mut self.handles, |handles| {
                    let ino = view
                        .with(|v| v.create(name.as_bytes(), |n| include!("pin_external.inc")))
                        .map_err(errno)?
                        .get();
                    Ok((
                        Open::File {
                            ino,
                            mode: flags & libc::O_ACCMODE,
                        },
                        ino,
                    ))
                }) {
                    Ok(v) => v,
                    Err(e) => return r.error(e),
                };
            let a = file_attr(
                node,
                PosixAttrs::canonical_file((self.uid, self.gid), self.writable, 0, 1),
            );
            self.remember(node);
            r.created(
                &Duration::ZERO,
                &a,
                node,
                fh,
                fuser::consts::FOPEN_DIRECT_IO,
            )
        }
        fn getattr(&mut self, _: &Request<'_>, ino: u64, r: ReplyAttr) {
            match self.attr(ino) {
                Ok(a) => r.attr(&Duration::ZERO, &a),
                Err(e) => r.error(e),
            }
        }
        fn setattr(
            &mut self,
            _: &Request<'_>,
            ino: u64,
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
            r: ReplyAttr,
        ) {
            if !self.writable {
                return r.error(libc::EROFS);
            }
            // This profile stores neither timestamps nor ownership/mode bits.
            // Reject mixed requests before changing any bytes.
            if !self.atomic_trunc
                || mode.is_some()
                || uid.is_some()
                || gid.is_some()
                || atime.is_some()
                || mtime.is_some()
                || ctime.is_some()
                || crtime.is_some()
                || chgtime.is_some()
                || bkuptime.is_some()
                || flags.is_some()
            {
                return r.error(libc::EOPNOTSUPP);
            }
            let Some(len) = size else {
                return r.error(libc::EOPNOTSUPP);
            };
            if ino == ROOT {
                return r.error(libc::EISDIR);
            }
            let target = match fh {
                Some(fh) => self.file(ino, fh).and_then(|(n, mode)| {
                    if mode == libc::O_RDONLY {
                        Err(libc::EBADF)
                    } else {
                        Ok(n)
                    }
                }),
                None => self.inode(ino),
            };
            match target
                .and_then(|n| self.view.with(|v| v.resize(n, len)).map_err(errno))
                .and_then(|_| self.attr(ino))
            {
                Ok(a) => r.attr(&Duration::ZERO, &a),
                Err(e) => r.error(e),
            }
        }
        fn open(&mut self, _: &Request<'_>, ino: u64, flags: i32, r: ReplyOpen) {
            let mode = flags & libc::O_ACCMODE;
            if !self.writable && (mode != libc::O_RDONLY || flags & libc::O_TRUNC != 0) {
                return r.error(libc::EROFS);
            }
            let truncate = flags & libc::O_TRUNC != 0;
            if mode == 3
                || flags & libc::O_APPEND != 0
                || (truncate && (!self.atomic_trunc || mode == libc::O_RDONLY))
            {
                return r.error(libc::EOPNOTSUPP);
            }
            if ino == ROOT {
                return r.error(libc::EISDIR);
            }
            let n = match self.inode(ino) {
                Ok(n) => n,
                Err(e) => return r.error(e),
            };
            let view = &mut self.view;
            let fh = match issue_handle(&mut self.last_issued, &mut self.handles, |_| {
                if truncate {
                    view.with(|v| v.resize(n, 0)).map_err(errno)?;
                }
                Ok((Open::File { ino, mode }, ()))
            }) {
                Ok((fh, ())) => fh,
                Err(e) => return r.error(e),
            };
            r.opened(fh, fuser::consts::FOPEN_DIRECT_IO);
        }
        fn lseek(
            &mut self,
            _: &Request<'_>,
            ino: u64,
            fh: u64,
            off: i64,
            whence: i32,
            r: fuser::ReplyLseek,
        ) {
            let (n, _) = match self.file(ino, fh) {
                Ok(file) => file,
                Err(e) => return r.error(e),
            };
            let region = match whence {
                libc::SEEK_DATA => FileRegion::Data,
                libc::SEEK_HOLE => FileRegion::Hole,
                _ => return r.error(libc::EINVAL),
            };
            let Ok(off) = u64::try_from(off) else {
                return r.error(libc::EINVAL);
            };
            match self.view.with(|v| v.seek(n, off, region)) {
                Ok(Some(pos)) => r.offset(pos as i64),
                Ok(None) => r.error(libc::ENXIO),
                Err(e) => r.error(errno(e)),
            }
        }
        fn read(
            &mut self,
            _: &Request<'_>,
            ino: u64,
            fh: u64,
            off: i64,
            len: u32,
            _: i32,
            _: Option<u64>,
            r: ReplyData,
        ) {
            let (n, mode) = match self.file(ino, fh) {
                Ok(v) => v,
                Err(e) => return r.error(e),
            };
            if mode == libc::O_WRONLY {
                return r.error(libc::EBADF);
            }
            let Ok(off) = u64::try_from(off) else {
                return r.error(libc::EINVAL);
            };
            match self.view.with(|v| v.read(n, off, len)) {
                Ok(b) => r.data(&b),
                Err(e) => r.error(errno(e)),
            }
        }
        fn write(
            &mut self,
            _: &Request<'_>,
            ino: u64,
            fh: u64,
            off: i64,
            data: &[u8],
            write_flags: u32,
            flags: i32,
            _: Option<u64>,
            r: fuser::ReplyWrite,
        ) {
            if !self.writable {
                return r.error(libc::EROFS);
            }
            let (n, mode) = match self.file(ino, fh) {
                Ok(v) => v,
                Err(e) => return r.error(e),
            };
            if mode == libc::O_RDONLY {
                return r.error(libc::EBADF);
            }
            if flags & libc::O_APPEND != 0
                || write_flags
                    & !(fuser::consts::FUSE_WRITE_LOCKOWNER | fuser::consts::FUSE_WRITE_KILL_PRIV)
                    != 0
            {
                return r.error(libc::EOPNOTSUPP);
            }
            let Ok(off) = u64::try_from(off) else {
                return r.error(libc::EINVAL);
            };
            match self.view.with(|v| v.write(n, off, data)) {
                Ok(()) => r.written(data.len() as u32),
                Err(e) => r.error(errno(e)),
            }
        }
        fn link(&mut self, _: &Request<'_>, ino: u64, parent: u64, name: &OsStr, r: ReplyEntry) {
            if !self.writable {
                return r.error(libc::EROFS);
            }
            if parent != ROOT {
                return r.error(libc::ENOTDIR);
            }
            if ino == ROOT {
                return r.error(libc::EPERM);
            }
            let Some(node) = NonZeroU64::new(ino) else {
                return r.error(libc::ENOENT);
            };
            match self
                .view
                .with(|v| v.link(node, name.as_bytes()))
                .map_err(errno)
                .and_then(|_| self.attr(ino))
            {
                Ok(a) => {
                    self.remember(a.ino);
                    r.entry(&Duration::ZERO, &a, a.ino)
                }
                Err(e) => r.error(e),
            }
        }
        fn unlink(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, r: ReplyEmpty) {
            if !self.writable {
                return r.error(libc::EROFS);
            }
            if parent != ROOT {
                return r.error(libc::ENOTDIR);
            }
            match self.view.with(|v| v.unlink(name.as_bytes())) {
                Ok(()) => r.ok(),
                Err(e) => r.error(errno(e)),
            }
        }
        fn rename(
            &mut self,
            _: &Request<'_>,
            parent: u64,
            from: &OsStr,
            newparent: u64,
            to: &OsStr,
            flags: u32,
            r: ReplyEmpty,
        ) {
            if !self.writable {
                return r.error(libc::EROFS);
            }
            if parent != ROOT || newparent != ROOT {
                return r.error(libc::ENOTDIR);
            }
            let mode = match flags {
                0 => RenameMode::Replace,
                libc::RENAME_NOREPLACE => RenameMode::NoReplace,
                libc::RENAME_EXCHANGE => RenameMode::Exchange,
                _ => return r.error(libc::EOPNOTSUPP),
            };
            match self
                .view
                .with(|v| v.rename(from.as_bytes(), to.as_bytes(), mode))
            {
                Ok(()) => r.ok(),
                Err(e) => r.error(errno(e)),
            }
        }
        fn release(
            &mut self,
            _: &Request<'_>,
            ino: u64,
            fh: u64,
            _: i32,
            _: Option<u64>,
            _: bool,
            r: ReplyEmpty,
        ) {
            if matches!(self.handles.get(&fh),Some(Open::File{ino:n,..}) if *n==ino) {
                self.handles.remove(&fh);
                r.ok()
            } else {
                r.error(libc::EBADF)
            }
        }
        fn opendir(&mut self, _: &Request<'_>, ino: u64, flags: i32, r: ReplyOpen) {
            if ino != ROOT {
                return r.error(libc::ENOTDIR);
            }
            if flags & libc::O_ACCMODE != libc::O_RDONLY {
                return r.error(libc::EISDIR);
            }
            match issue_handle(&mut self.last_issued, &mut self.handles, |_| {
                self.view
                    .with(AttachedNamespace::entries)
                    .map(|names| (Open::Directory(names), ()))
                    .map_err(errno)
            }) {
                Ok((fh, ())) => r.opened(fh, 0),
                Err(e) => r.error(e),
            }
        }
        fn readdir(&mut self, _: &Request<'_>, ino: u64, fh: u64, offset: i64, r: ReplyDirectory) {
            let Some(Open::Directory(names)) = self.handles.get(&fh) else {
                return r.error(libc::EBADF);
            };
            if ino != ROOT {
                return r.error(libc::EBADF);
            }
            if let Err(e) = self.view.with(|v| v.check_directory()) {
                return r.error(errno(e));
            }
            directory_page(names, offset, r)
        }
        fn releasedir(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: i32, r: ReplyEmpty) {
            if ino != ROOT || !matches!(self.handles.get(&fh), Some(Open::Directory(_))) {
                return r.error(libc::EBADF);
            }
            self.handles.remove(&fh);
            r.ok()
        }
        fn statfs(&mut self, _: &Request<'_>, _: u64, reply: fuser::ReplyStatfs) {
            let block = tidefs_canonical_frame::FRAME_BYTES as u32;
            match self.view.with(|v| v.space()) {
                Ok(s) => reply.statfs(
                    s.blocks,
                    s.free,
                    s.available,
                    s.files,
                    s.files_free,
                    block,
                    255,
                    block,
                ),
                Err(e) => reply.error(errno(e)),
            }
        }
        fn flush(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: u64, r: ReplyEmpty) {
            self.barrier_file(ino, fh, r)
        }
        fn fsync(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: bool, r: ReplyEmpty) {
            self.barrier_file(ino, fh, r)
        }
        fn fsyncdir(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: bool, r: ReplyEmpty) {
            if ino != ROOT || !matches!(self.handles.get(&fh), Some(Open::Directory(_))) {
                return r.error(libc::EBADF);
            }
            match self.view.with(|v| v.barrier(None)) {
                Ok(_) => r.ok(),
                Err(e) => r.error(errno(e)),
            }
        }
        fn syncfs(&mut self, _: &Request<'_>, r: ReplyEmpty) {
            match self.view.with(|v| v.barrier(None)) {
                Ok(_) => r.ok(),
                Err(e) => r.error(errno(e)),
            }
        }
    }
    pub(crate) fn mount(c: CanonicalMount) -> Result<(), String> {
        let mp = fs::canonicalize(&c.mountpoint).map_err(|e| format!("mountpoint: {e}"))?;
        let member = fs::canonicalize(&c.member).map_err(|e| format!("member: {e}"))?;
        if member.starts_with(&mp)
            || fs::read_dir(&mp)
                .map_err(|e| format!("mountpoint: {e}"))?
                .next()
                .is_some()
        {
            return Err(
                "mountpoint must be an existing empty directory outside the member path".into(),
            );
        }
        // A missing FUSE device is knowable before the edit path publishes takeover.
        // The later session still performs the real device open and mount.
        if !fs::metadata("/dev/fuse")
            .map_err(|e| format!("canonical mount: /dev/fuse: {e}"))?
            .file_type()
            .is_char_device()
        {
            return Err("canonical mount: /dev/fuse is not a character device".into());
        }
        let (ns, worker) = if let Some(snap) = c.snapshot {
            AttachedNamespace::read_view(
                &c.member,
                c.identity,
                c.dataset,
                c.expectation,
                Some(snap),
            )
            .map(|ns| (std::sync::Arc::new(std::sync::Mutex::new(ns)), None))
        } else {
            AttachedNamespace::open_scheduled(
                &c.member,
                c.identity,
                c.dataset,
                c.expectation,
                c.edit,
            )
        }
        .map_err(|e| format!("canonical mount admission: {e}"))?;
        let adapter = Adapter {
            view: View(ns),
            _worker: worker,
            writable: c.edit,
            atomic_trunc: false,
            last_issued: 0,
            lookups: BTreeMap::new(),
            handles: BTreeMap::new(),
            uid: rustix::process::geteuid().as_raw(),
            gid: rustix::process::getegid().as_raw(),
        };
        // Blocking session returns on external unmount, retaining the member lock
        // until session destruction. The operator owns the mountpoint and ancestors.
        fuser::mount2(
            adapter,
            &mp,
            &[
                if c.edit {
                    MountOption::RW
                } else {
                    MountOption::RO
                },
                MountOption::NoDev,
                MountOption::NoSuid,
                MountOption::NoExec,
                MountOption::NoAtime,
                MountOption::DefaultPermissions,
                MountOption::FSName("tidefs".into()),
            ],
        )
        .map_err(|e| format!("canonical FUSE session: {e}"))
    }
}
