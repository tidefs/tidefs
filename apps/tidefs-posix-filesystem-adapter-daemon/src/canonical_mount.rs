// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A verified, locked namespace with explicit read-only or limited editing. No legacy
//! import, pathname-based data reads, writeback cache, or synthesized write receipts.
use std::path::PathBuf;
use tidefs_canonical_frame::DatasetId;
use tidefs_local_member::MemberIdentity;

pub struct CanonicalMount {
    member: PathBuf,
    mountpoint: PathBuf,
    identity: MemberIdentity,
    dataset: DatasetId,
    minimum: u64,
    edit: bool,
}
impl CanonicalMount {
    pub fn new(
        member: PathBuf,
        mountpoint: PathBuf,
        pool: &str,
        member_id: &str,
        dataset: &str,
        minimum: u64,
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
            minimum,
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

#[cfg(any(test, target_os = "linux"))]
#[path = "lookup_refs.rs"]
mod lookup_refs;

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
        os::unix::ffi::OsStrExt,
        time::{Duration, UNIX_EPOCH},
    };
    use tidefs_local_member::{AttachedNamespace, Error, FileRegion, RenameMode};
    const ROOT: u64 = 1;
    struct Adapter {
        view: AttachedNamespace,
        next: u64,
        handles: BTreeMap<u64, Open>,
        lookups: BTreeMap<u64, u64>,
        uid: u32,
        gid: u32,
    }
    enum Open {
        File { ino: u64, mode: i32 },
        Directory(Vec<(Vec<u8>, NonZeroU64)>),
    }
    fn errno(e: Error) -> i32 {
        match e {
            Error::NameNotFound => libc::ENOENT,
            Error::InvalidName => libc::EINVAL,
            Error::NoSpace | Error::ProfileLimit => libc::ENOSPC,
            Error::FileTooLarge => libc::EFBIG,
            Error::RootGenerationExhausted => libc::EOVERFLOW,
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
        fn inode(&mut self, node: u64) -> Result<NonZeroU64, i32> {
            let n = NonZeroU64::new(node)
                .filter(|n| n.get() != ROOT)
                .ok_or(libc::ENOENT)?;
            self.view.check_file(n).map_err(errno)?;
            Ok(n)
        }
        fn allocate_handle(&mut self) -> Result<u64, i32> {
            if self.handles.len() >= 128 {
                return Err(libc::EMFILE);
            }
            let n = self.next.checked_add(1).ok_or(libc::EOVERFLOW)?;
            self.next = n;
            Ok(n)
        }
        fn register(&mut self, open: Open) -> Result<u64, i32> {
            let n = self.allocate_handle()?;
            self.handles.insert(n, open);
            Ok(n)
        }
        fn remember(&mut self, ino: u64) {
            if self.view.is_writable() {
                lookup_refs::account(&mut self.lookups, ino, lookup_refs::Event::EntryReply);
            }
        }
        fn file(&mut self, ino: u64, fh: u64) -> Result<(NonZeroU64, i32), i32> {
            let mode = match self.handles.get(&fh) {
                Some(Open::File { ino: n, mode }) if ino == *n => *mode,
                _ => return Err(libc::EBADF),
            };
            Ok((self.inode(ino)?, mode))
        }
        fn barrier_file(&mut self, ino: u64, fh: u64, r: ReplyEmpty) {
            match self
                .file(ino, fh)
                .and_then(|(n, _)| self.view.barrier(Some(n)).map_err(errno))
            {
                Ok(_) => r.ok(),
                Err(e) => r.error(e),
            }
        }
        fn attr(&mut self, node: u64) -> Result<FileAttr, i32> {
            let (dir, size, links, allocated) = if node == ROOT {
                self.view.check_directory().map_err(errno)?;
                (true, 0, 2, 0)
            } else {
                let n = NonZeroU64::new(node).ok_or(libc::ENOENT)?;
                let (len, links, allocated) = self.view.info(n).map_err(errno)?;
                (false, u64::from(len), links, allocated)
            };
            Ok(self.file_attr(node, size, links, dir, allocated))
        }
        fn file_attr(
            &self,
            node: u64,
            size: u64,
            links: u32,
            dir: bool,
            allocated: u64,
        ) -> FileAttr {
            FileAttr {
                ino: node,
                size,
                blocks: allocated / 512,
                atime: UNIX_EPOCH,
                mtime: UNIX_EPOCH,
                ctime: UNIX_EPOCH,
                crtime: UNIX_EPOCH,
                kind: if dir {
                    FileType::Directory
                } else {
                    FileType::RegularFile
                },
                perm: (if dir { 0o500 } else { 0o400 })
                    | if self.view.is_writable() { 0o200 } else { 0 },
                nlink: links,
                uid: self.uid,
                gid: self.gid,
                rdev: 0,
                blksize: 4096,
                flags: 0,
            }
        }
    }
    impl Filesystem for Adapter {
        fn init(&mut self, _: &Request<'_>, config: &mut fuser::KernelConfig) -> Result<(), i32> {
            if self.view.is_writable() {
                // Bound each stable-on-reply transaction even if the kernel offers more pages.
                config
                    .set_max_write(64 * 1024)
                    .map_err(|_| libc::EOPNOTSUPP)?;
                // Admit the open and its truncate together, never as a size
                // mutation followed by a separately refusable open.
                config
                    .add_capabilities(fuser::consts::FUSE_ATOMIC_O_TRUNC)
                    .map_err(|_| libc::EOPNOTSUPP)?;
            }
            Ok(())
        }
        fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, r: ReplyEntry) {
            if parent != ROOT {
                return r.error(libc::ENOTDIR);
            }
            match self
                .view
                .lookup(name.as_bytes())
                .map_err(errno)
                .and_then(|n| self.attr(n.get()))
            {
                Ok(a) => {
                    self.remember(a.ino);
                    r.entry(&Duration::ZERO, &a, a.ino)
                }
                Err(e) => r.error(e),
            }
        }
        fn forget(&mut self, _: &Request<'_>, ino: u64, nlookup: u64) {
            lookup_refs::account(&mut self.lookups, ino, lookup_refs::Event::Forget(nlookup));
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
            if !self.view.is_writable() {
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
            {
                return r.error(libc::EOPNOTSUPP);
            }
            // Reserve the open reply before publishing the name: EMFILE must
            // not leave behind a successful create.
            let fh = match self.allocate_handle() {
                Ok(fh) => fh,
                Err(e) => return r.error(e),
            };
            let (lookups, handles) = (&self.lookups, &self.handles);
            let node = match self
                .view
                .create(name.as_bytes(), |n| include!("pin_external.inc"))
            {
                Ok(n) => n.get(),
                Err(e) => return r.error(errno(e)),
            };
            let a = match self.attr(node) {
                Ok(a) => a,
                Err(e) => return r.error(e),
            };
            self.remember(node);
            self.handles.insert(
                fh,
                Open::File {
                    ino: node,
                    mode: flags & libc::O_ACCMODE,
                },
            );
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
            if !self.view.is_writable() {
                return r.error(libc::EROFS);
            }
            let Some(size) = size else {
                return r.error(libc::EOPNOTSUPP);
            };
            if mode.is_some()
                || uid.is_some()
                || gid.is_some()
                || atime.is_some()
                || matches!(mtime, Some(fuser::TimeOrNow::SpecificTime(_)))
                || ctime.is_some()
                || crtime.is_some()
                || chgtime.is_some()
                || bkuptime.is_some()
                || flags.is_some()
            {
                return r.error(libc::EOPNOTSUPP);
            }
            if ino == ROOT {
                return r.error(libc::EISDIR);
            }
            let node = match fh {
                Some(fh) => self.file(ino, fh).and_then(|(n, mode)| {
                    if mode == libc::O_RDONLY {
                        Err(libc::EBADF)
                    } else {
                        Ok(n)
                    }
                }),
                None => self.inode(ino),
            };
            match node
                .and_then(|n| self.view.truncate(n, size).map_err(errno))
                .and_then(|_| self.attr(ino))
            {
                Ok(a) => r.attr(&Duration::ZERO, &a),
                Err(e) => r.error(e),
            }
        }
        fn open(&mut self, _: &Request<'_>, ino: u64, flags: i32, r: ReplyOpen) {
            let mode = flags & libc::O_ACCMODE;
            if !self.view.is_writable() && (mode != libc::O_RDONLY || flags & libc::O_TRUNC != 0) {
                return r.error(libc::EROFS);
            }
            let truncate = flags & libc::O_TRUNC != 0;
            if mode == 3 || (truncate && mode == libc::O_RDONLY) {
                return r.error(libc::EOPNOTSUPP);
            }
            if ino == ROOT {
                return r.error(libc::EISDIR);
            }
            let node = match self.inode(ino) {
                Ok(n) => n,
                Err(e) => return r.error(e),
            };
            let fh = match self.allocate_handle() {
                Ok(fh) => fh,
                Err(e) => return r.error(e),
            };
            if truncate {
                if let Err(e) = self.view.truncate(node, 0) {
                    return r.error(errno(e));
                }
            }
            self.handles.insert(fh, Open::File { ino, mode });
            r.opened(fh, fuser::consts::FOPEN_DIRECT_IO)
        }
        fn fallocate(
            &mut self,
            _: &Request<'_>,
            ino: u64,
            fh: u64,
            off: i64,
            len: i64,
            flags: i32,
            r: ReplyEmpty,
        ) {
            if !self.view.is_writable() {
                return r.error(libc::EROFS);
            }
            let (n, mode) = match self.file(ino, fh) {
                Ok(v) => v,
                Err(e) => return r.error(e),
            };
            if mode == libc::O_RDONLY {
                return r.error(libc::EBADF);
            }
            if flags != (libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE) {
                return r.error(libc::EOPNOTSUPP);
            }
            let (Ok(off), Some(len)) = (
                u64::try_from(off),
                u64::try_from(len).ok().and_then(NonZeroU64::new),
            ) else {
                return r.error(libc::EINVAL);
            };
            match self.view.punch_hole(n, off, len) {
                Ok(()) => r.ok(),
                Err(e) => r.error(errno(e)),
            }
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
            let region = match whence {
                libc::SEEK_DATA => FileRegion::Data,
                libc::SEEK_HOLE => FileRegion::Hole,
                _ => return r.error(libc::EINVAL),
            };
            let Ok(off) = u64::try_from(off) else {
                return r.error(libc::EINVAL);
            };
            match self
                .file(ino, fh)
                .and_then(|(n, _)| self.view.seek(n, off, region).map_err(errno))
            {
                Ok(Some(pos)) => r.offset(pos as i64),
                Ok(None) => r.error(libc::ENXIO),
                Err(e) => r.error(e),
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
            match self.view.read(n, off, len) {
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
            _: i32,
            _: Option<u64>,
            r: fuser::ReplyWrite,
        ) {
            if !self.view.is_writable() {
                return r.error(libc::EROFS);
            }
            let (n, mode) = match self.file(ino, fh) {
                Ok(v) => v,
                Err(e) => return r.error(e),
            };
            if mode == libc::O_RDONLY {
                return r.error(libc::EBADF);
            }
            if write_flags
                & !(fuser::consts::FUSE_WRITE_LOCKOWNER | fuser::consts::FUSE_WRITE_KILL_PRIV)
                != 0
            {
                return r.error(libc::EOPNOTSUPP);
            }
            let Ok(off) = u64::try_from(off) else {
                return r.error(libc::EINVAL);
            };
            // The one writable kernel selects the position for the whole append syscall.
            // Honor its supplied offset for each fragment; don't re-select EOF per WRITE.
            match self.view.write(n, off, data) {
                Ok(()) => r.written(data.len() as u32),
                Err(e) => r.error(errno(e)),
            }
        }
        fn link(&mut self, _: &Request<'_>, ino: u64, parent: u64, name: &OsStr, r: ReplyEntry) {
            if !self.view.is_writable() {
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
                .link(node, name.as_bytes())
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
            if !self.view.is_writable() {
                return r.error(libc::EROFS);
            }
            if parent != ROOT {
                return r.error(libc::ENOTDIR);
            }
            match self.view.unlink(name.as_bytes()) {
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
            if !self.view.is_writable() {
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
            match self.view.rename(from.as_bytes(), to.as_bytes(), mode) {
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
            match self
                .view
                .entries()
                .map_err(errno)
                .and_then(|v| self.register(Open::Directory(v)))
            {
                Ok(fh) => r.opened(fh, 0),
                Err(e) => r.error(e),
            }
        }
        fn readdir(
            &mut self,
            _: &Request<'_>,
            ino: u64,
            fh: u64,
            offset: i64,
            mut r: ReplyDirectory,
        ) {
            let Some(Open::Directory(names)) = self.handles.get(&fh) else {
                return r.error(libc::EBADF);
            };
            if ino != ROOT {
                return r.error(libc::EBADF);
            }
            if let Err(e) = self.view.check_directory() {
                return r.error(errno(e));
            }
            let start = match usize::try_from(offset) {
                Ok(i) => i,
                Err(_) if offset < 0 => return r.error(libc::EINVAL),
                // On narrower hosts this nonnegative offset is beyond every row.
                Err(_) => return r.ok(),
            };
            let dots = [
                (ROOT, FileType::Directory, b".".as_slice()),
                (ROOT, FileType::Directory, b"..".as_slice()),
            ];
            let rows = dots.into_iter().chain(
                names
                    .iter()
                    .map(|(name, n)| (n.get(), FileType::RegularFile, name.as_slice())),
            );
            // OPENDIR captured these names. Cookies include both dots and stay
            // relative to the original stream, even after a later rename.
            for (cookie, (ino, ty, name)) in include!("directory_suffix.inc") {
                if r.add(ino, cookie, ty, OsStr::from_bytes(name)) {
                    break;
                }
            }
            r.ok()
        }
        fn releasedir(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: i32, r: ReplyEmpty) {
            if ino != ROOT || !matches!(self.handles.get(&fh), Some(Open::Directory(_))) {
                return r.error(libc::EBADF);
            }
            self.handles.remove(&fh);
            r.ok()
        }
        fn statfs(&mut self, _: &Request<'_>, _: u64, reply: fuser::ReplyStatfs) {
            // No per-filesystem reservation/quota figures exist in this leaf profile.
            // Don't return fuser's placeholder zero capacity as measured space.
            reply.error(libc::EOPNOTSUPP);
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
            match self.view.barrier(None) {
                Ok(_) => r.ok(),
                Err(e) => r.error(errno(e)),
            }
        }
        fn syncfs(&mut self, _: &Request<'_>, r: ReplyEmpty) {
            match self.view.barrier(None) {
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
        let op = if c.edit {
            AttachedNamespace::writable
        } else {
            AttachedNamespace::read_only
        };
        let view = op(&c.member, c.identity, c.dataset, c.minimum)
            .map_err(|e| format!("canonical mount admission: {e}"))?;
        let adapter = Adapter {
            view,
            next: 0,
            handles: BTreeMap::new(),
            lookups: BTreeMap::new(),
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
