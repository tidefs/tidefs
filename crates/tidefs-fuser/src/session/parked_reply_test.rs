use super::*;
use crate::{FileAttr, FileType, ReplyAttr, ReplyData, ReplyEmpty, ReplyEntry, ReplyOpen};
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::time::UNIX_EPOCH;

const TIMEOUT: Duration = Duration::from_secs(5);
const BYTES: &[u8] = b"independent FUSE reply";

struct MountedReplyFixture {
    pending: Option<ReplyEmpty>,
    parked: SyncSender<u64>,
    completed: Receiver<Result<(), i32>>,
    wake: UnixStream,
    destroyed: SyncSender<()>,
    lost: SyncSender<io::ErrorKind>,
    source_lost: bool,
}

impl MountedReplyFixture {
    fn attr(ino: u64) -> FileAttr {
        let directory = ino == 1;
        FileAttr {
            ino,
            size: if directory { 0 } else { BYTES.len() as u64 },
            blocks: 1,
            atime: UNIX_EPOCH,
            mtime: UNIX_EPOCH,
            ctime: UNIX_EPOCH,
            crtime: UNIX_EPOCH,
            kind: if directory {
                FileType::Directory
            } else {
                FileType::RegularFile
            },
            perm: if directory { 0o755 } else { 0o644 },
            nlink: if directory { 2 } else { 1 },
            uid: 0,
            gid: 0,
            rdev: 0,
            flags: 0,
            blksize: 4096,
        }
    }

}

impl Filesystem for MountedReplyFixture {
    fn completion_fds(&self) -> [Option<BorrowedFd<'_>>; 2] {
        [self.pending.as_ref().map(|_| self.wake.as_fd()), None]
    }

    fn collect_completion(&mut self, slot: usize) -> io::Result<()> {
        assert_eq!(slot, 0);
        self.wake.read_exact(&mut [0])?;
        let result = self.completed.try_recv().map_err(|error| match error {
            TryRecvError::Empty => io::Error::other("wake before result"),
            TryRecvError::Disconnected => io::Error::other("completion sender disconnected"),
        })?;
        let reply = self.pending.take().ok_or_else(|| io::Error::other("completion without reply"))?;
        match result {
            Ok(()) => reply.ok(),
            Err(errno) => reply.error(errno),
        }
        Ok(())
    }

    fn completion_source_lost(&mut self, slot: usize, error: io::Error) {
        assert_eq!(slot, 0);
        assert!(!self.source_lost, "closed source must be disabled after notification");
        self.source_lost = true;
        self.pending.take().expect("lost provider had parked a sync").error(libc::EIO);
        self.lost.try_send(error.kind()).unwrap();
    }

    fn flush(&mut self, _: &Request<'_>, _: u64, _: u64, _: u64, reply: ReplyEmpty) {
        if self.source_lost {
            reply.error(libc::EIO);
        } else {
            reply.ok();
        }
    }

    fn destroy(&mut self) -> Result<(), i32> {
        if let Some(reply) = self.pending.take() {
            reply.error(libc::EIO);
        }
        self.destroyed.try_send(()).map_err(|_| libc::EIO)
    }

    fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        match (parent, name.to_str()) {
            (1, Some("sync")) => reply.entry(&Duration::ZERO, &Self::attr(2), 0),
            (1, Some("read")) => reply.entry(&Duration::ZERO, &Self::attr(3), 0),
            _ => reply.error(libc::ENOENT),
        }
    }

    fn getattr(&mut self, _: &Request<'_>, ino: u64, reply: ReplyAttr) {
        if (1..=3).contains(&ino) {
            reply.attr(&Duration::ZERO, &Self::attr(ino));
        } else {
            reply.error(libc::ENOENT);
        }
    }

    fn open(&mut self, _: &Request<'_>, ino: u64, _: i32, reply: ReplyOpen) {
        reply.opened(ino, crate::consts::FOPEN_DIRECT_IO);
    }

    fn read(
        &mut self,
        _: &Request<'_>,
        ino: u64,
        _: u64,
        offset: i64,
        size: u32,
        _: i32,
        _: Option<u64>,
        reply: ReplyData,
    ) {
        assert_eq!(ino, 3);
        let start = (offset as usize).min(BYTES.len());
        let end = start.saturating_add(size as usize).min(BYTES.len());
        reply.data(&BYTES[start..end]);
    }

    fn fsync(&mut self, req: &Request<'_>, ino: u64, _: u64, _: bool, reply: ReplyEmpty) {
        assert_eq!(ino, 2);
        if self.source_lost {
            reply.error(libc::EIO);
        } else if self.pending.is_some() {
            reply.error(libc::EBUSY);
        } else {
            self.pending = Some(reply);
            self.parked.try_send(req.unique()).unwrap();
        }
    }
}

#[test]
#[ignore = "requires a private Linux mount namespace with /dev/fuse"]
fn mounted_owner_collects_a_lone_parked_sync() {
    let mount = tempfile::tempdir().unwrap();
    let (wake, mut worker_wake) = UnixStream::pair().unwrap();
    let (destroyed, teardown) = mpsc::sync_channel(1);
    let (lost, loss) = mpsc::sync_channel(1);
    let (parked, pending) = mpsc::sync_channel(1);
    let (worker_result, completed) = mpsc::sync_channel(1);
    let fixture = MountedReplyFixture {
        wake,
        pending: None,
        parked,
        completed,
        destroyed,
        lost,
        source_lost: false,
    };
    fixture.wake.set_nonblocking(true).unwrap();
    let owner = crate::spawn_mount2(fixture, mount.path(), &[]).expect("mount fixture");
    assert!(owner.wait_until_initialized(TIMEOUT).unwrap());

    let sync_path = mount.path().join("sync");
    let read_path = mount.path().join("read");
    let sync = std::fs::OpenOptions::new()
        .write(true)
        .open(sync_path)
        .unwrap();
    let mut read = File::open(read_path).unwrap();
    let start_sync = || {
        let sync = sync.try_clone().unwrap();
        let (done, result) = mpsc::sync_channel(1);
        let waiter = thread::spawn(move || done.send(sync.sync_all()).unwrap());
        let unique = pending.recv_timeout(TIMEOUT).expect("kernel fsync parked");
        (waiter, result, unique)
    };

    let (waiter, result, unique) = start_sync();
    worker_result.send(Ok(())).unwrap();
    assert!(matches!(
        result.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    io::Write::write_all(&mut worker_wake, &[1]).unwrap();
    result
        .recv_timeout(TIMEOUT)
        .expect("lone fsync completed without another request")
        .unwrap();
    waiter.join().unwrap();
    eprintln!(
        "lone_sync unique={unique} stayed_pending_without_wake=true completed_after_wake=true"
    );

    let (waiter, result, second) = start_sync();
    assert_ne!(unique, second);
    let mut bytes = vec![0; BYTES.len()];
    read.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, BYTES);
    assert!(matches!(result.try_recv(), Err(TryRecvError::Empty)));
    worker_result.send(Err(libc::EIO)).unwrap();
    io::Write::write_all(&mut worker_wake, &[1]).unwrap();
    assert_eq!(
        result
            .recv_timeout(TIMEOUT)
            .unwrap()
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EIO)
    );
    waiter.join().unwrap();
    eprintln!("independent_read exact=true parked_sync_error=EIO unique={second}");

    let (waiter, result, unique) = start_sync();
    drop(worker_wake);
    let errno = |result: io::Result<()>| result.unwrap_err().raw_os_error();
    // A readable EOF can reach the source's collector before poll reports
    // a bare hangup. Both paths must fence the same reply and keep FLUSH live.
    assert!(matches!(
        loss.recv_timeout(TIMEOUT).unwrap(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof
    ));
    assert_eq!(errno(result.recv_timeout(TIMEOUT).unwrap()), Some(libc::EIO));
    // Joining also closes the duplicate fd while receive is still live.
    waiter.join().unwrap();
    assert_eq!(errno(sync.sync_all()), Some(libc::EIO));
    // Observe the actual FLUSH status from close(2), which File::drop ignores.
    use std::os::fd::IntoRawFd;
    let fd = sync.into_raw_fd();
    // SAFETY: this transfers sole custody of the descriptor to close.
    assert_eq!(unsafe { libc::close(fd) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EIO));
    drop(read);
    assert!(matches!(teardown.try_recv(), Err(TryRecvError::Empty)));
    owner.join().unwrap();
    teardown.recv_timeout(TIMEOUT).expect("unmount ran teardown");
    assert!(matches!(teardown.try_recv(), Err(TryRecvError::Disconnected)));
    eprintln!("closed_completion_source unique={unique} fsync_error=EIO close_error=EIO filesystem_destroyed_once=true");
}
