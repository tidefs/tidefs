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
#[path = "file_end.rs"]
mod file_end;

#[cfg(target_os = "linux")]
#[path = "mountpoint.rs"]
mod mountpoint;

#[cfg(target_os = "linux")]
#[path = "mount_startup.rs"]
mod mount_startup;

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
    fn getattr_targets_the_handle_owner_after_replacement() {
        use tidefs_canonical_frame::FRAME_BYTES;
        use tidefs_local_member::{LocalPool, RenameMode, LABEL_AREA_BYTES};
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let dataset = DatasetId([4; 16]);
        let mut pool =
            LocalPool::create_new(&member, id, 2 * LABEL_AREA_BYTES + 48 * FRAME_BYTES as u64)
                .unwrap();
        pool.create_filesystem(dataset).unwrap();
        pool.create_file(dataset, b"name", b"old").unwrap();
        let tip = pool.create_file(dataset, b"tmp", b"replacement").unwrap();
        drop(pool);
        let mut view =
            AttachedNamespace::writable(&member, id, dataset, tip.generation.get()).unwrap();
        let old = view.lookup(b"name").unwrap().get();
        let new = view.lookup(b"tmp").unwrap().get();
        let mut a = Adapter {
            view,
            last_issued: 0,
            handles: BTreeMap::new(),
            lookups: BTreeMap::new(),
            uid: 0,
            gid: 0,
        };
        let old_fh = a.open_file(old, libc::O_RDONLY).unwrap();
        let new_fh = a.open_file(new, libc::O_RDWR).unwrap();
        let dir_fh = a.register(Open::Directory(vec![])).unwrap();
        a.view.rename(b"tmp", b"name", RenameMode::Replace).unwrap();
        for (ino, handle, size, links) in [
            (old, Some(old_fh), 3, 0),
            (new, Some(new_fh), 11, 1),
            (old, None, 3, 0),
            (new, None, 11, 1),
            (ROOT, Some(dir_fh), 0, 2),
        ] {
            let attr = a.attr_target(ino, handle).unwrap();
            assert_eq!((attr.ino, attr.size, attr.nlink), (ino, size, links));
        }
        for (ino, fh) in [
            (old, new_fh),
            (new, old_fh),
            (ROOT, old_fh),
            (new, dir_fh),
            (new, u64::MAX),
        ] {
            assert_eq!(a.attr_target(ino, Some(fh)).unwrap_err(), libc::EBADF);
        }
        // A corrupt file slot with the root's reserved number is not a directory.
        let bad_root = a
            .register(Open::File {
                ino: ROOT,
                mode: libc::O_RDONLY,
            })
            .unwrap();
        assert_eq!(
            a.attr_target(ROOT, Some(bad_root)).unwrap_err(),
            libc::EBADF
        );
        a.handles.remove(&new_fh);
        assert_eq!(a.attr_target(new, Some(new_fh)).unwrap_err(), libc::EBADF);
        assert_eq!(a.attr_target(new, None).unwrap().size, 11);
    }

    #[test]
    #[ignore = "requires TMPDIR on an admitted local filesystem"]
    fn final_release_preserves_barrier_error_and_retires_only_the_requested_file() {
        use fuser::Reply;
        use std::os::unix::fs::FileExt;
        use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
        use tidefs_local_member::{LocalPool, LABEL_AREA_BYTES};
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        let id = MemberIdentity {
            pool: [1; 16],
            member: [2; 16],
        };
        let dataset = DatasetId([4; 16]);
        let data = b"final release barrier probe";
        let mut pool =
            LocalPool::create_new(&member, id, 2 * LABEL_AREA_BYTES + 32 * FRAME_BYTES as u64)
                .unwrap();
        pool.create_filesystem(dataset).unwrap();
        let tip = pool.create_file(dataset, b"a", data).unwrap();
        drop(pool);
        let mut view =
            AttachedNamespace::writable(&member, id, dataset, tip.generation.get()).unwrap();
        let node = view.lookup(b"a").unwrap();
        let ino = node.get();
        let mut adapter = Adapter {
            view,
            last_issued: 0,
            handles: BTreeMap::new(),
            lookups: BTreeMap::new(),
            uid: 0,
            gid: 0,
        };
        let file = |a: &mut Adapter| {
            a.register(Open::File {
                ino,
                mode: libc::O_RDWR,
            })
            .unwrap()
        };
        let flagged = file(&mut adapter);
        let ordinary = file(&mut adapter);
        let directory = adapter.register(Open::Directory(vec![])).unwrap();
        let capture = fuser::CapturingSender::new();
        let reply = || ReplyEmpty::new(1, capture.clone());
        let code = || {
            let b = capture.take_data();
            assert_eq!(b.len(), 16);
            i32::from_ne_bytes(b[4..8].try_into().unwrap())
        };
        adapter.finish_file(ino, directory, file_end::Operation::Release(true), reply());
        assert_eq!(code(), -libc::EBADF);
        adapter.finish_file(ROOT, flagged, file_end::Operation::Release(true), reply());
        assert_eq!(code(), -libc::EBADF);
        // A corrupt binding cannot turn the reserved directory or null node
        // into a file barrier, even if the request repeats that node exactly.
        for reserved in [0, ROOT] {
            let bad = adapter
                .register(Open::File {
                    ino: reserved,
                    mode: libc::O_RDWR,
                })
                .unwrap();
            adapter.finish_file(reserved, bad, file_end::Operation::Release(true), reply());
            assert_eq!(code(), -libc::EBADF);
            assert!(adapter.handles.remove(&bad).is_some());
        }
        for _ in 0..2 {
            adapter.finish_file(ino, flagged, file_end::Operation::Flush, reply());
            assert_eq!(code(), 0);
        }
        let healthy = file(&mut adapter);
        adapter.finish_file(ino, healthy, file_end::Operation::Release(true), reply());
        assert_eq!(code(), 0);
        // No read or FLUSH observes this fault before the flagged RELEASE.
        let bytes = fs::read(&member).unwrap();
        let frames: Vec<_> = bytes
            .chunks_exact(FRAME_BYTES)
            .enumerate()
            .filter(|(_, c)| c[HEADER_BYTES..].starts_with(data))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(frames.len(), 1);
        let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
        raw.write_all_at(b"!", (frames[0] * FRAME_BYTES + HEADER_BYTES) as u64)
            .unwrap();
        raw.sync_all().unwrap();
        adapter.finish_file(ino, flagged, file_end::Operation::Release(true), reply());
        assert_eq!(code(), -libc::EIO);
        assert!(matches!(
            adapter.view.barrier(Some(node)),
            Err(Error::WriterFenced)
        ));
        adapter.finish_file(ino, ordinary, file_end::Operation::Flush, reply());
        assert_eq!(code(), -libc::EIO);
        adapter.finish_file(ino, flagged, file_end::Operation::Release(false), reply());
        assert_eq!(code(), -libc::EBADF);
        adapter.finish_file(ino, ordinary, file_end::Operation::Release(false), reply());
        assert_eq!(code(), 0);
        assert_eq!(adapter.handles.len(), 1);
        assert!(adapter.handles.contains_key(&directory));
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
        fn directory_slot(&self, fh: u64) -> Option<&[(Vec<u8>, NonZeroU64)]> {
            match self.handles.get(&fh) {
                Some(Open::Directory(names)) => Some(names),
                _ => None,
            }
        }
        fn attr_target(&mut self, ino: u64, fh: Option<u64>) -> Result<FileAttr, i32> {
            if !include!("attr_admission.inc") {
                return Err(libc::EBADF);
            }
            self.attr(ino)
        }
        fn file_slot(&self, ino: u64, fh: u64) -> Option<(NonZeroU64, i32)> {
            let binding = match self.handles.get(&fh) {
                Some(Open::File { ino, mode }) => Some((*ino, *mode)),
                _ => None,
            };
            file_end::select(ROOT, ino, binding)
        }
        fn file(&mut self, ino: u64, fh: u64) -> Result<(NonZeroU64, i32), i32> {
            let (node, mode) = self.file_slot(ino, fh).ok_or(libc::EBADF)?;
            self.view.check_file(node).map_err(errno)?;
            Ok((node, mode))
        }
        fn finish_file(&mut self, ino: u64, fh: u64, op: file_end::Operation, r: ReplyEmpty) {
            // Final RELEASE must still retire this slot when its barrier fails.
            let file = self.file_slot(ino, fh).map(|(node, _)| node);
            let result = file_end::finish(
                file,
                op,
                |n| self.view.barrier(Some(n)).map(|_| ()).map_err(errno),
                || {
                    self.handles.remove(&fh);
                },
            );
            match result {
                Ok(()) => r.ok(),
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
        fn getattr(&mut self, req: &Request<'_>, ino: u64, r: ReplyAttr) {
            self.getattr_with_handle(req, ino, None, r)
        }
        fn getattr_with_handle(
            &mut self,
            _: &Request<'_>,
            ino: u64,
            fh: Option<u64>,
            r: ReplyAttr,
        ) {
            match self.attr_target(ino, fh) {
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
            flush: bool,
            r: ReplyEmpty,
        ) {
            self.finish_file(ino, fh, file_end::Operation::Release(flush), r)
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
            let Some(names) = self.directory_slot(fh) else {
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
            if ino != ROOT || self.directory_slot(fh).is_none() {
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
            self.finish_file(ino, fh, file_end::Operation::Flush, r)
        }
        fn fsync(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: bool, r: ReplyEmpty) {
            self.finish_file(ino, fh, file_end::Operation::Flush, r)
        }
        fn fsyncdir(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: bool, r: ReplyEmpty) {
            if ino != ROOT || self.directory_slot(fh).is_none() {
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
        // A quiescent empty mountpoint cannot cover the backing file. Only
        // the attachment opens the named member and checks its final component.
        mountpoint::check(fs::read_dir(&mp).and_then(|mut dir| dir.next().transpose()))?;
        let op = if c.edit {
            AttachedNamespace::writable
        } else {
            AttachedNamespace::read_only
        };
        let view = op(&c.member, c.identity, c.dataset, c.minimum)
            .map_err(|e| format!("canonical mount admission: {e}"))?;
        let edit = view.is_writable();
        let generation = view
            .stamp()
            .map_err(|e| {
                format!("canonical namespace attached but starting generation unavailable: {e}")
            })?
            .generation;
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
        let (initialized, result) = fuser::mount2_with_init(
            adapter,
            &mp,
            &[
                if edit {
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
        );
        mount_startup::finish(edit, generation, initialized, result)
    }
}
