// Integration tests for tidefs-fuser (the `fuser` crate).
//
// These tests verify the public API surface: Filesystem trait, FileAttr,
// FileType, MountOption, and reply types.  Session-level tests that
// require /dev/fuse are #[cfg(target_os = "linux")] gated.

use fuser::{FileAttr, FileType, Filesystem, MountOption};
use std::time::SystemTime;

// --- Minimal filesystem implementations ---

/// A filesystem that does nothing (all default ENOSYS handlers).
struct NullFS;
impl Filesystem for NullFS {}

// --- Unit-level tests (no /dev/fuse needed) ---

#[test]
fn file_type_equality() {
    let types = [
        FileType::NamedPipe,
        FileType::CharDevice,
        FileType::BlockDevice,
        FileType::Directory,
        FileType::RegularFile,
        FileType::Symlink,
        FileType::Socket,
    ];
    for (i, a) in types.iter().enumerate() {
        for (j, b) in types.iter().enumerate() {
            assert_eq!(i == j, a == b, "FileType equality mismatch");
        }
    }
}

#[test]
fn file_attr_construction() {
    let attr = FileAttr {
        ino: 42,
        size: 4096,
        blocks: 8,
        atime: SystemTime::UNIX_EPOCH,
        mtime: SystemTime::UNIX_EPOCH,
        ctime: SystemTime::UNIX_EPOCH,
        crtime: SystemTime::UNIX_EPOCH,
        kind: FileType::RegularFile,
        perm: 0o644,
        nlink: 1,
        uid: 1000,
        gid: 1000,
        rdev: 0,
        blksize: 4096,
        flags: 0,
    };
    assert_eq!(attr.ino, 42);
    assert_eq!(attr.size, 4096);
    assert_eq!(attr.kind, FileType::RegularFile);
    assert_eq!(attr.perm, 0o644);
    assert_eq!(attr.nlink, 1);
}

#[test]
fn file_attr_clone_debug() {
    let attr = FileAttr {
        ino: 1,
        size: 0,
        blocks: 0,
        atime: SystemTime::UNIX_EPOCH,
        mtime: SystemTime::UNIX_EPOCH,
        ctime: SystemTime::UNIX_EPOCH,
        crtime: SystemTime::UNIX_EPOCH,
        kind: FileType::Directory,
        perm: 0o755,
        nlink: 2,
        uid: 0,
        gid: 0,
        rdev: 0,
        blksize: 4096,
        flags: 0,
    };
    // Clone and Debug are derived
    let _clone = attr;
    let _debug = format!("{attr:?}");
    assert!(_debug.contains("ino: 1"));
}

#[test]
fn mount_option_count() {
    let opts = [
        MountOption::AllowRoot,
        MountOption::AllowOther,
        MountOption::AutoUnmount,
        MountOption::DefaultPermissions,
        MountOption::Dev,
        MountOption::NoDev,
        MountOption::Suid,
        MountOption::NoSuid,
        MountOption::Exec,
        MountOption::NoExec,
        MountOption::RO,
        MountOption::RW,
        MountOption::FSName("test".into()),
    ];
    assert_eq!(opts.len(), 13);
}

#[test]
fn filesystem_trait_no_send() {
    // A !Send filesystem should still be usable with the trait
    use std::rc::Rc;
    #[allow(dead_code)]
    struct NoSendFS(Rc<()>);
    impl Filesystem for NoSendFS {}
    let _fs = NoSendFS(Rc::new(()));
}

#[test]
fn filesystem_trait_send() {
    // A Send + 'static filesystem compiles
    let fs = NullFS;
    let _fs: &dyn Filesystem = &fs;
}

#[test]
fn mount_option_debug() {
    let opt = MountOption::AllowOther;
    let s = format!("{opt:?}");
    assert!(!s.is_empty());
}

// --- Session-level tests (require /dev/fuse) ---

#[test]
#[cfg(target_os = "linux")]
fn null_fs_session_creation() {
    let tmpdir = tempfile::tempdir().expect("tempdir");
    let session = fuser::Session::new(NullFS, tmpdir.path(), &[]);
    if let Ok(mut se) = session {
        se.unmount();
    }
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires /dev/fuse in a disposable private mount namespace"]
fn mounted_read_progresses_while_fsync_waits_for_completion() {
    use fuser::{ReplyAttr, ReplyData, ReplyEmpty, ReplyEntry, ReplyOpen, Request};
    use std::ffi::OsStr;
    use std::io::{Read, Write};
    use std::os::fd::{AsFd, BorrowedFd};
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc::{self, Sender};
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(5);
    const ROOT: u64 = fuser::FUSE_ROOT_ID;

    struct Gate {
        completion: UnixStream,
        has_request: Sender<()>,
        reply: Option<ReplyEmpty>,
    }

    fn attr(ino: u64) -> FileAttr {
        FileAttr {
            ino,
            size: u64::from(ino != ROOT),
            blocks: 1,
            atime: SystemTime::UNIX_EPOCH,
            mtime: SystemTime::UNIX_EPOCH,
            ctime: SystemTime::UNIX_EPOCH,
            crtime: SystemTime::UNIX_EPOCH,
            kind: if ino == ROOT { FileType::Directory } else { FileType::RegularFile },
            perm: if ino == ROOT { 0o755 } else { 0o644 },
            nlink: 1,
            uid: 0,
            gid: 0,
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }

    impl Filesystem for Gate {
        fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
            let ino = match (parent, name.to_str()) {
                (ROOT, Some("sync")) => 2,
                (ROOT, Some("read")) => 3,
                _ => return reply.error(libc::ENOENT),
            };
            reply.entry(&Duration::ZERO, &attr(ino), 1);
        }

        fn getattr(&mut self, _: &Request<'_>, ino: u64, reply: ReplyAttr) {
            reply.attr(&Duration::ZERO, &attr(ino));
        }

        fn open(&mut self, _: &Request<'_>, ino: u64, _: i32, reply: ReplyOpen) {
            reply.opened(ino, fuser::consts::FOPEN_DIRECT_IO);
        }

        fn read(&mut self, _: &Request<'_>, ino: u64, _: u64, offset: i64, size: u32,
                _: i32, _: Option<u64>, reply: ReplyData) {
            assert_eq!(ino, 3);
            reply.data(if offset == 0 && size != 0 { b"b" } else { b"" });
        }

        fn fsync(&mut self, _: &Request<'_>, ino: u64, _: u64, _: bool, reply: ReplyEmpty) {
            assert_eq!(ino, 2);
            assert!(self.reply.is_none());
            self.reply = Some(reply);
            self.has_request.send(()).unwrap();
        }

        fn pending_completion(&self) -> Option<BorrowedFd<'_>> {
            self.reply.as_ref().map(|_| self.completion.as_fd())
        }

        fn complete_pending(&mut self) {
            let mut decision = [0];
            let reply = self.reply.take().unwrap();
            match self.completion.read(&mut decision) {
                Ok(1) if decision == [1] => reply.ok(),
                Ok(_) => reply.error(libc::EIO),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => self.reply = Some(reply),
                Err(error) => panic!("completion read: {}", error),
            }
        }

        fn destroy(&mut self) -> Result<(), i32> {
            if let Some(reply) = self.reply.take() {
                reply.error(libc::EINTR);
            }
            Ok(())
        }
    }

    assert_ne!(std::fs::read_link("/proc/self/ns/mnt").unwrap(),
               std::fs::read_link("/proc/1/ns/mnt").unwrap());
    let tmp = tempfile::tempdir().unwrap();
    let containing_dev = tmp.path().metadata().unwrap().dev();
    let (completion, mut provider) = UnixStream::pair().unwrap();
    completion.set_nonblocking(true).unwrap();
    let (has_request, admitted) = mpsc::channel();
    let session = fuser::spawn_mount2(
        Gate { completion, has_request, reply: None }, tmp.path(), &[MountOption::DefaultPermissions],
    ).unwrap();
    assert!(session.wait_until_initialized(WAIT).unwrap());
    let dev = tmp.path().metadata().unwrap().dev();
    assert_ne!(dev, containing_dev);
    assert_eq!(libc::major(dev), 0);
    let mut abort = std::fs::OpenOptions::new().write(true)
        .open(format!("/sys/fs/fuse/connections/{}/abort", libc::minor(dev))).unwrap();
    let sync_file = std::fs::OpenOptions::new().write(true).open(tmp.path().join("sync")).unwrap();
    let mut read_file = std::fs::File::open(tmp.path().join("read")).unwrap();
    let (synced, sync_done) = mpsc::channel();
    let syncer = std::thread::spawn(move || {
        // Both replies belong to this mount; a ready error must never turn
        // into success just because the previous reply was successful.
        for _ in 0..2 {
            synced.send(sync_file.sync_all()).unwrap();
        }
    });
    let (read, read_done) = mpsc::channel();
    let (start_read, read_requested) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        if read_requested.recv().is_err() {
            return;
        }
        let mut bytes = [0];
        read.send(read_file.read_exact(&mut bytes).map(|()| bytes)).unwrap();
    });
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        admitted.recv_timeout(WAIT).expect("fsync ignored by the mount");
        start_read.send(()).unwrap();
        assert_eq!(read_done.recv_timeout(WAIT).unwrap().unwrap(), *b"b");
        assert!(matches!(sync_done.try_recv(), Err(mpsc::TryRecvError::Empty)));
        provider.write_all(&[1]).unwrap();
        sync_done.recv_timeout(WAIT).expect("completion did not wake the session").unwrap();
        admitted.recv_timeout(WAIT).unwrap();
        provider.write_all(&[0]).unwrap();
        assert_eq!(sync_done.recv_timeout(WAIT).unwrap().unwrap_err().raw_os_error(), Some(libc::EIO));
    }));
    drop(start_read);
    if result.is_err() {
        // A missing receiver leaves an uninterruptible FUSE syscall. Abort
        // only our already-open connection before joining the test clients.
        abort.write_all(b"1").unwrap();
    }
    let reader = reader.join();
    let syncer = syncer.join();
    let session = session.join();
    if let Err(failure) = result {
        std::panic::resume_unwind(failure);
    }
    reader.unwrap();
    syncer.unwrap();
    session.unwrap();
}
