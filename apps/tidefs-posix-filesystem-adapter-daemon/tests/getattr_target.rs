// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]
use fuser::{FileAttr, FileType, Filesystem, ReplyAttr, ReplyEntry, ReplyOpen, Request};
use std::{
    ffi::OsStr,
    fs,
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};
const FILE: u64 = 2;
const HANDLE: u64 = 0xfedc_ba98_7654_3210;
struct Probe(Arc<Mutex<Vec<Option<u64>>>>);
fn attr(ino: u64, req: &Request<'_>) -> FileAttr {
    FileAttr {
        ino,
        size: 0,
        blocks: 0,
        atime: UNIX_EPOCH,
        mtime: UNIX_EPOCH,
        ctime: UNIX_EPOCH,
        crtime: UNIX_EPOCH,
        kind: if ino == FILE {
            FileType::RegularFile
        } else {
            FileType::Directory
        },
        perm: 0o700,
        nlink: 1,
        uid: req.uid(),
        gid: req.gid(),
        rdev: 0,
        blksize: 4096,
        flags: 0,
    }
}
impl Filesystem for Probe {
    fn lookup(&mut self, req: &Request<'_>, parent: u64, name: &OsStr, r: ReplyEntry) {
        if parent != 1 || name != "file" {
            return r.error(libc::ENOENT);
        }
        r.entry(&Duration::ZERO, &attr(FILE, req), 1)
    }
    fn getattr_with_handle(&mut self, req: &Request<'_>, ino: u64, fh: Option<u64>, r: ReplyAttr) {
        if ino == FILE {
            self.0.lock().unwrap().push(fh);
        } else if ino != 1 {
            return r.error(libc::ENOENT);
        }
        r.attr(&Duration::ZERO, &attr(ino, req))
    }
    fn open(&mut self, _: &Request<'_>, ino: u64, _: i32, r: ReplyOpen) {
        assert_eq!(ino, FILE);
        r.opened(HANDLE, 0)
    }
}
#[test]
#[ignore = "requires Linux /dev/fuse and fusermount"]
fn descriptor_metadata_uses_the_inode_or_its_issued_handle() {
    let t = tempfile::tempdir().unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let session = fuser::spawn_mount2(Probe(calls.clone()), t.path(), &[]).unwrap();
    assert!(session
        .wait_until_initialized(Duration::from_secs(5))
        .unwrap());
    let path = t.path().join("file");
    let fd = fs::File::open(&path).unwrap();
    calls.lock().unwrap().clear();
    for syscall in ["metadata", "fstat"] {
        calls.lock().unwrap().clear();
        if syscall == "metadata" {
            fd.metadata().unwrap();
        } else {
            rustix::fs::fstat(&fd).unwrap();
        }
        let observed = calls.lock().unwrap();
        eprintln!("{syscall}: received GETATTR handles {observed:?}");
        assert!(!observed.is_empty());
        assert!(observed
            .iter()
            .all(|fh| fh.is_none() || *fh == Some(HANDLE)));
    }
    calls.lock().unwrap().clear();
    fs::metadata(&path).unwrap();
    // LOOKUP revalidation can provide attributes without a GETATTR. If a
    // GETATTR was delivered by pathname it may not borrow an open handle.
    assert!(calls.lock().unwrap().iter().all(Option::is_none));
    drop(fd);
    session.join();
}
