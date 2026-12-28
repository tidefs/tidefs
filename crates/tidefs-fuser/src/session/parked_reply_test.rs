use super::*;
use crate::{CompletionReady, FileAttr, FileType, ReplyAttr, ReplyData, ReplyEmpty, ReplyEntry, ReplyOpen};
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::os::fd::AsFd;
use std::os::unix::net::UnixDatagram;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::time::{Instant, UNIX_EPOCH};

const TIMEOUT: Duration = Duration::from_secs(5);
const BYTES: &[u8] = b"independent FUSE reply";

struct MountedReplyFixture {
    pending: Option<ReplyEmpty>,
    parked: SyncSender<u64>,
    completed: Receiver<Result<(), i32>>,
    wake: UnixDatagram,
    deadline: Option<Instant>,
    sync_timeout: Option<Duration>,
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
    fn completion_sources(&self) -> CompletionSources<'_> {
        let mut sources = CompletionSources {
            deadline: self.deadline,
            ..Default::default()
        };
        if self.pending.is_some() && self.sync_timeout.is_none() {
            sources.write[0] = Some(self.wake.as_fd());
        }
        sources
    }

    fn complete_ready(&mut self, ready: CompletionReady) -> io::Result<()> {
        if ready.expired {
            assert_eq!(ready, CompletionReady { disconnected: false, read: 0, write: 0, expired: true });
            assert!(self.deadline.take().is_some_and(|deadline| Instant::now() >= deadline));
            self.pending.take().expect("deadline without a parked reply").error(libc::ETIMEDOUT);
            return Ok(());
        }
        assert_eq!(ready, CompletionReady { disconnected: false, read: 0, write: 1, expired: false });
        self.wake.recv(&mut [0])?;
        let result = self.completed.try_recv().map_err(io::Error::other)?;
        let reply = self.pending.take().expect("completion without a parked reply");
        match result {
            Ok(()) => reply.ok(),
            Err(errno) => reply.error(errno),
        }
        Ok(())
    }

    fn destroy(&mut self) -> Result<(), i32> {
        if let Some(reply) = self.pending.take() {
            reply.error(libc::ECANCELED);
        }
        Ok(())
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
        let flags = crate::consts::FOPEN_DIRECT_IO;
        #[cfg(feature = "abi-7-31")]
        let flags = flags | crate::consts::FOPEN_NOFLUSH;
        reply.opened(ino, flags);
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
        if self.pending.is_some() {
            reply.error(libc::EBUSY);
        } else {
            self.pending = Some(reply);
            self.deadline = self.sync_timeout.map(|timeout| Instant::now() + timeout);
            self.parked.try_send(req.unique()).unwrap();
        }
    }
}

#[test]
#[ignore = "requires a private Linux mount namespace with /dev/fuse"]
fn mounted_owner_collects_a_lone_parked_sync() {
    let mount = tempfile::tempdir().unwrap();
    let (wake, worker_wake) = UnixDatagram::pair().unwrap();
    wake.set_nonblocking(true).unwrap();
    let (parked, pending) = mpsc::sync_channel(1);
    let (worker_result, completed) = mpsc::sync_channel(1);
    let fixture = MountedReplyFixture {
        wake,
        pending: None,
        parked,
        completed,
        deadline: None,
        sync_timeout: None,
    };
    let mut session = Session::new(fixture, mount.path(), &[]).expect("mount fixture");
    let readiness = Arc::clone(&session.dispatch.readiness);
    let mounted = Arc::clone(&session.mount);
    let owner = thread::spawn(move || session.run());
    assert!(readiness.wait_until_initialized(TIMEOUT).unwrap());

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
    worker_wake.send(&[1]).unwrap();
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
    worker_wake.send(&[1]).unwrap();
    assert_eq!(
        result
            .recv_timeout(TIMEOUT)
            .unwrap()
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EIO)
    );
    waiter.join().unwrap();
    drop((read, sync));
    eprintln!("independent_read exact=true parked_sync_error=EIO unique={second}");

    drop(mounted.lock().unwrap().take());
    owner.join().unwrap().unwrap();
}

#[test]
#[ignore = "requires a private Linux mount namespace with /dev/fuse"]
fn mounted_stop_cancels_the_parked_sync_without_waiting_for_its_worker() {
    let mount = tempfile::tempdir().unwrap();
    let (wake, _worker_wake) = UnixDatagram::pair().unwrap();
    wake.set_nonblocking(true).unwrap();
    let (stop, signal_stop) = UnixDatagram::pair().unwrap();
    let (parked, pending) = mpsc::sync_channel(1);
    let (_worker_result, completed) = mpsc::sync_channel(1);
    let fixture = MountedReplyFixture { wake, pending: None, parked, completed, deadline: None, sync_timeout: None };
    let mut session = Session::new(fixture, mount.path(), &[]).expect("mount fixture");
    let readiness = Arc::clone(&session.dispatch.readiness);
    let mounted = Arc::clone(&session.mount);
    let owner = thread::spawn(move || session.run_inner(Some(stop.as_fd())));
    assert!(readiness.wait_until_initialized(TIMEOUT).unwrap());

    let sync = std::fs::OpenOptions::new().write(true).open(mount.path().join("sync")).unwrap();
    let (done, result) = mpsc::sync_channel(1);
    let waiter = thread::spawn(move || {
        done.send(sync.sync_all()).unwrap();
        sync
    });
    pending.recv_timeout(TIMEOUT).expect("kernel fsync parked");
    signal_stop.send(&[1]).unwrap();
    assert_eq!(result.recv_timeout(TIMEOUT).unwrap().unwrap_err().raw_os_error(), Some(libc::ECANCELED));
    // The mount owns a second device descriptor. On older ABIs a
    // close can still send FLUSH after the last receiver has exited.
    // Observe cancellation before disconnecting, then release the file.
    let sync = waiter.join().unwrap();
    owner.join().unwrap().unwrap();
    drop(mounted.lock().unwrap().take());
    drop(sync);
}

#[test]
#[ignore = "requires a private Linux mount namespace with /dev/fuse"]
fn mounted_deadline_wakes_a_lone_parked_sync() {
    let mount = tempfile::tempdir().unwrap();
    let (wake, _silent_worker) = UnixDatagram::pair().unwrap();
    let (parked, pending) = mpsc::sync_channel(1);
    let (_worker_result, completed) = mpsc::sync_channel(1);
    let fixture = MountedReplyFixture {
        wake,
        pending: None,
        parked,
        completed,
        deadline: None,
        sync_timeout: Some(Duration::from_millis(100)),
    };
    let mut session = Session::new(fixture, mount.path(), &[]).expect("mount fixture");
    let readiness = Arc::clone(&session.dispatch.readiness);
    let mounted = Arc::clone(&session.mount);
    let owner = thread::spawn(move || session.run());
    assert!(readiness.wait_until_initialized(TIMEOUT).unwrap());

    let file = std::fs::OpenOptions::new().write(true).open(mount.path().join("sync")).unwrap();
    let (done, result) = mpsc::sync_channel(1);
    let waiter = thread::spawn(move || done.send(file.sync_all()).unwrap());
    pending.recv_timeout(TIMEOUT).expect("kernel fsync parked");
    // No completion descriptor, worker signal, or second FUSE request.
    let outcome = result.recv_timeout(TIMEOUT);
    drop(mounted.lock().unwrap().take());
    owner.join().unwrap().unwrap();
    waiter.join().unwrap();
    assert_eq!(outcome.unwrap().unwrap_err().raw_os_error(), Some(libc::ETIMEDOUT));
}
