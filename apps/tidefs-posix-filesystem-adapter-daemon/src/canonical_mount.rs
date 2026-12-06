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
        last_issued: u64,
        handles: BTreeMap<u64, Open>,
        lookups: BTreeMap<u64, u64>,
        uid: u32,
        gid: u32,
    }
    enum Open {
        File { ino: u64, mode: i32 },
        Directory(Vec<(Vec<u8>, NonZeroU64)>),
    }
    fn directory_page(names: &[(Vec<u8>, NonZeroU64)], offset: i64, mut r: ReplyDirectory) {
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
        let mut emitted = false;
        for (cookie, (ino, ty, name)) in include!("directory_suffix.inc") {
            if r.add(ino, cookie, ty, OsStr::from_bytes(name)) {
                // The reply builder did not append this entry. An empty success means EOF.
                return include!("directory_full.inc");
            }
            emitted = true;
        }
        r.ok()
    }

    #[test]
    fn undersized_fuse_directory_reply_is_not_eof() {
        // Unlike the application's getdents64 buffer, this is the exact
        // capacity passed to the FUSE reply builder. One dot record is 32B.
        let capture = fuser::CapturingSender::new();
        let page = |off, size| {
            directory_page(&[], off, ReplyDirectory::new(1, capture.clone(), size));
            let buf = capture.take_data();
            let errno = i32::from_ne_bytes(buf[4..8].try_into().unwrap());
            (errno, buf[16..].to_vec())
        };
        assert_eq!(page(0, 31), (-libc::EINVAL, vec![]));
        assert_eq!(page(1, 31), (-libc::EINVAL, vec![]));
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

    // The exclusive table borrow prevents another issuance between the capacity
    // check and installation. Preparation can inspect handles but cannot issue one.
    fn issue_handle<T>(
        last: &mut u64,
        handles: &mut BTreeMap<u64, Open>,
        prepare: impl FnOnce(&BTreeMap<u64, Open>) -> Result<(Open, T), i32>,
    ) -> Result<(u64, T), i32> {
        include!("open_issue.inc")
    }
    #[test]
    #[ignore = "requires TMPDIR on an admitted local filesystem"]
    fn failed_create_and_truncate_leave_the_last_wire_handle_available() {
        use tidefs_local_member::{LocalPool, LABEL_AREA_BYTES};
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let fsid = DatasetId([4; 16]);
        let mut pool =
            LocalPool::create_new(&member, id, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
        pool.create_filesystem(fsid).unwrap();
        pool.create_file(fsid, b"survivor", b"bytes").unwrap();
        let tip = pool.create_file(fsid, b"unlinked", b"old").unwrap();
        drop(pool);
        let mut view =
            AttachedNamespace::writable(&member, id, fsid, tip.generation.get()).unwrap();
        let survivor = view.lookup(b"survivor").unwrap().get();
        let detached = view.lookup(b"unlinked").unwrap().get();
        view.unlink(b"unlinked").unwrap();
        let before = fs::read(&member).unwrap();
        let mut a = Adapter {
            view,
            last_issued: u64::MAX - 1,
            handles: BTreeMap::new(),
            lookups: BTreeMap::new(),
            uid: 0,
            gid: 0,
        };
        assert_eq!(
            a.open_file(survivor, libc::O_RDONLY | libc::O_TRUNC),
            Err(libc::EOPNOTSUPP)
        );
        assert_eq!(
            a.create_file(OsStr::new("survivor"), libc::O_RDWR)
                .unwrap_err(),
            libc::EEXIST
        );
        assert_eq!(
            a.open_file(detached, libc::O_RDWR | libc::O_TRUNC),
            Err(libc::EOPNOTSUPP)
        );
        assert!(a.handles.is_empty());
        assert_eq!(a.open_file(survivor, libc::O_RDONLY), Ok(u64::MAX));
        assert_eq!(
            a.open_file(survivor, libc::O_RDWR | libc::O_TRUNC),
            Err(libc::EOVERFLOW)
        );
        assert_eq!(
            a.create_file(OsStr::new("absent"), libc::O_RDWR)
                .unwrap_err(),
            libc::EOVERFLOW
        );
        assert_eq!(a.handles.len(), 1);
        assert!(fs::read(&member).unwrap() == before);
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
        fn register(&mut self, open: Open) -> Result<u64, i32> {
            issue_handle(&mut self.last_issued, &mut self.handles, |_| Ok((open, ())))
                .map(|(fh, ())| fh)
        }
        fn create_file(&mut self, name: &OsStr, flags: i32) -> Result<(u64, FileAttr), i32> {
            let (view, lookups) = (&mut self.view, &self.lookups);
            let (fh, (ino, (size, links, allocated))) =
                issue_handle(&mut self.last_issued, &mut self.handles, |handles| {
                    let node = view
                        .create(name.as_bytes(), |n| include!("pin_external.inc"))
                        .map_err(errno)?;
                    let info = view.info(node).map_err(errno)?;
                    let ino = node.get();
                    Ok((
                        Open::File {
                            ino,
                            mode: flags & libc::O_ACCMODE,
                        },
                        (ino, info),
                    ))
                })?;
            self.remember(ino);
            Ok((
                fh,
                self.file_attr(ino, u64::from(size), links, false, allocated),
            ))
        }
        fn open_file(&mut self, ino: u64, flags: i32) -> Result<u64, i32> {
            let mode = flags & libc::O_ACCMODE;
            if !self.view.is_writable() && (mode != libc::O_RDONLY || flags & libc::O_TRUNC != 0) {
                return Err(libc::EROFS);
            }
            let truncate = flags & libc::O_TRUNC != 0;
            if mode == 3 || (truncate && mode == libc::O_RDONLY) {
                return Err(libc::EOPNOTSUPP);
            }
            if ino == ROOT {
                return Err(libc::EISDIR);
            }
            let node = self.inode(ino)?;
            let view = &mut self.view;
            issue_handle(&mut self.last_issued, &mut self.handles, |_| {
                if truncate {
                    view.truncate(node, 0).map_err(errno)?;
                }
                Ok((Open::File { ino, mode }, ()))
            })
            .map(|(fh, ())| fh)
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
            let (fh, a) = match self.create_file(name, flags) {
                Ok(v) => v,
                Err(e) => return r.error(e),
            };
            let node = a.ino;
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
            match self.open_file(ino, flags) {
                Ok(fh) => r.opened(fh, fuser::consts::FOPEN_DIRECT_IO),
                Err(e) => r.error(e),
            }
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
        fn readdir(&mut self, _: &Request<'_>, ino: u64, fh: u64, offset: i64, r: ReplyDirectory) {
            let Some(Open::Directory(names)) = self.handles.get(&fh) else {
                return r.error(libc::EBADF);
            };
            if ino != ROOT {
                return r.error(libc::EBADF);
            }
            if let Err(e) = self.view.check_directory() {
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
            last_issued: 0,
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
