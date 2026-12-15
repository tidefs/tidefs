use super::*;
use crate::{FileAttr, FileType, ReplyAttr, ReplyData, ReplyEmpty, ReplyEntry, ReplyOpen};
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixDatagram;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::time::UNIX_EPOCH;

const TIMEOUT: Duration = Duration::from_secs(5);
const BYTES: &[u8] = b"independent FUSE reply";

struct MountedReplyFixture {
    pending: Option<ReplyEmpty>,
    parked: SyncSender<u64>,
    completed: Receiver<Result<(), i32>>,
    wake: UnixDatagram,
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

    fn wait_for_request(&mut self, channel: std::os::fd::BorrowedFd<'_>) -> io::Result<()> {
        // The real session receives and dispatches each kernel request.
        // Only this fixture waits for one extra fd before that receive.
        let mut fds = [
            libc::pollfd {
                fd: channel.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        loop {
            // SAFETY: poll owns a mutable slice of two live descriptors for the call.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) } < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if fds[1].revents != 0 {
                self.wake.recv(&mut [0])?;
                let result = self.completed.try_recv().map_err(|error| match error {
                    TryRecvError::Empty => io::Error::other("wake before result"),
                    TryRecvError::Disconnected => {
                        io::Error::other("completion sender disconnected")
                    }
                })?;
                let reply = self
                    .pending
                    .take()
                    .ok_or_else(|| io::Error::other("completion without reply"))?;
                match result {
                    Ok(()) => reply.ok(),
                    Err(errno) => reply.error(errno),
                }
            }
            if fds[0].revents != 0 {
                // Let the existing receive handle the normal disconnect.
                return Ok(());
            }
        }
    }
}

impl Filesystem for MountedReplyFixture {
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
        if self.pending.is_some() {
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
    let (wake, worker_wake) = UnixDatagram::pair().unwrap();
    let (parked, pending) = mpsc::sync_channel(1);
    let (worker_result, completed) = mpsc::sync_channel(1);
    let fixture = MountedReplyFixture {
        wake,
        pending: None,
        parked,
        completed,
    };
    let mut session = Session::new(fixture, mount.path(), &[]).expect("mount fixture");
    let readiness = Arc::clone(&session.dispatch.readiness);
    let owner =
        thread::spawn(move || session.run_loop(None, Some(MountedReplyFixture::wait_for_request)));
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

    assert!(Command::new("umount")
        .arg(mount.path())
        .status()
        .unwrap()
        .success());
    owner.join().unwrap().unwrap();
}
