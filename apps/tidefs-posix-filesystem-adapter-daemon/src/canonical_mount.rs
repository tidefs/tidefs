// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only projection of a verified, locked canonical namespace. No legacy
//! import, pathname-based data reads, writeback cache, or synthesized write receipts.
use std::path::PathBuf;
use tidefs_canonical_frame::DatasetId;
use tidefs_local_member::MemberIdentity;

pub struct CanonicalReadMount {
    member: PathBuf,
    mountpoint: PathBuf,
    identity: MemberIdentity,
    dataset: DatasetId,
    minimum: u64,
}
impl CanonicalReadMount {
    pub fn new(
        member: PathBuf,
        mountpoint: PathBuf,
        pool: &str,
        member_id: &str,
        dataset: &str,
        minimum: u64,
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
        })
    }
}
#[cfg(not(target_os = "linux"))]
pub(super) fn run(_: CanonicalReadMount) -> Result<(), String> {
    Err("canonical FUSE attachment requires Linux".into())
}
#[cfg(target_os = "linux")]
pub(super) use linux::mount as run;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use fuser::{
        FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyData, ReplyDirectory,
        ReplyEmpty, ReplyEntry, ReplyOpen, Request,
    };
    use std::{
        ffi::OsStr,
        fs,
        num::NonZeroU64,
        os::unix::ffi::OsStrExt,
        time::{Duration, UNIX_EPOCH},
    };
    use tidefs_local_member::{Error, ReadOnlyNamespace};
    const ROOT: u64 = 1;
    struct Adapter {
        view: ReadOnlyNamespace,
        uid: u32,
        gid: u32,
    }
    fn errno(e: Error) -> i32 {
        match e {
            Error::NameNotFound => libc::ENOENT,
            Error::InvalidName => libc::EINVAL,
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
            self.view.file_info(n).map_err(errno)?;
            Ok(n)
        }
        fn attr(&self, node: u64) -> Result<FileAttr, i32> {
            let (dir, size, links) = if node == ROOT {
                (true, 0, 2)
            } else {
                let (len, links) = self.view.file_info(self.inode(node)?).map_err(errno)?;
                (false, u64::from(len), links)
            };
            Ok(FileAttr {
                ino: node,
                size,
                blocks: size.div_ceil(512),
                atime: UNIX_EPOCH,
                mtime: UNIX_EPOCH,
                ctime: UNIX_EPOCH,
                crtime: UNIX_EPOCH,
                kind: if dir {
                    FileType::Directory
                } else {
                    FileType::RegularFile
                },
                perm: if dir { 0o500 } else { 0o400 },
                nlink: links,
                uid: self.uid,
                gid: self.gid,
                rdev: 0,
                blksize: 4096,
                flags: 0,
            })
        }
    }
    impl Filesystem for Adapter {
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
                Ok(a) => r.entry(&Duration::ZERO, &a, self.view.stamp().generation.get()),
                Err(e) => r.error(e),
            }
        }
        fn getattr(&mut self, _: &Request<'_>, ino: u64, r: ReplyAttr) {
            match self.attr(ino) {
                Ok(a) => r.attr(&Duration::ZERO, &a),
                Err(e) => r.error(e),
            }
        }
        fn open(&mut self, _: &Request<'_>, ino: u64, flags: i32, r: ReplyOpen) {
            if flags & libc::O_ACCMODE != libc::O_RDONLY || flags & libc::O_TRUNC != 0 {
                return r.error(libc::EROFS);
            }
            if ino == ROOT {
                return r.error(libc::EISDIR);
            }
            match self.inode(ino) {
                Ok(_) => r.opened(ino, fuser::consts::FOPEN_DIRECT_IO),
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
            if fh != ino {
                return r.error(libc::EBADF);
            }
            let Ok(off) = u64::try_from(off) else {
                return r.error(libc::EINVAL);
            };
            match self
                .inode(ino)
                .and_then(|n| self.view.read_at(n, off, len).map_err(errno))
            {
                Ok(b) => r.data(&b),
                Err(e) => r.error(e),
            }
        }
        fn opendir(&mut self, _: &Request<'_>, ino: u64, flags: i32, r: ReplyOpen) {
            if ino != ROOT {
                return r.error(libc::ENOTDIR);
            }
            if flags & libc::O_ACCMODE != libc::O_RDONLY {
                return r.error(libc::EROFS);
            }
            r.opened(ROOT, 0)
        }
        fn readdir(
            &mut self,
            _: &Request<'_>,
            ino: u64,
            fh: u64,
            offset: i64,
            mut r: ReplyDirectory,
        ) {
            if ino != ROOT || fh != ROOT {
                return r.error(libc::EBADF);
            }
            let Ok(start) = usize::try_from(offset) else {
                return r.error(libc::EINVAL);
            };
            let dots = [
                (ROOT, FileType::Directory, b".".as_slice()),
                (ROOT, FileType::Directory, b"..".as_slice()),
            ];
            let rows = dots.into_iter().chain(
                self.view
                    .entries()
                    .map(|(name, n)| (n.get(), FileType::RegularFile, name)),
            );
            for (i, (ino, ty, name)) in rows.enumerate().skip(start) {
                if r.add(ino, i as i64 + 1, ty, OsStr::from_bytes(name)) {
                    break;
                }
            }
            r.ok()
        }
        fn statfs(&mut self, _: &Request<'_>, _: u64, reply: fuser::ReplyStatfs) {
            // No per-filesystem reservation/quota figures exist in this leaf profile.
            // Don't return fuser's placeholder zero capacity as measured space.
            reply.error(libc::EOPNOTSUPP);
        }
        fn flush(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: u64, r: ReplyEmpty) {
            if ino != fh || self.inode(ino).is_err() {
                r.error(libc::EBADF)
            } else {
                r.ok()
            }
        }
        fn fsync(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: bool, r: ReplyEmpty) {
            if ino != fh || self.inode(ino).is_err() {
                r.error(libc::EBADF)
            } else {
                r.ok()
            }
        }
        fn fsyncdir(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: bool, r: ReplyEmpty) {
            if ino != ROOT || fh != ROOT {
                r.error(libc::EBADF)
            } else {
                r.ok()
            }
        }
    }
    pub(crate) fn mount(c: CanonicalReadMount) -> Result<(), String> {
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
        let view = ReadOnlyNamespace::open(&c.member, c.identity, c.dataset, c.minimum)
            .map_err(|e| format!("canonical read admission: {e}"))?;
        if view.entries().any(|(_, ino)| ino.get() == ROOT) {
            return Err("file identity collides with reserved root inode".into());
        }
        let adapter = Adapter {
            view,
            uid: rustix::process::geteuid().as_raw(),
            gid: rustix::process::getegid().as_raw(),
        };
        // Blocking session returns on external unmount, retaining the read lock
        // until session destruction. The operator owns the mountpoint and ancestors.
        fuser::mount2(
            adapter,
            &mp,
            &[
                MountOption::RO,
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
