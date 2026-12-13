// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::recovery::bounded_rebake::{PreparationLane, PreparationResult};
use crate::{
    intent_log::IntentLog, reclaim_persistence, IntentLogReplyState, LocalFileSystem,
    MountedCommitAttempt, PreparedMountedCommit, RecoveryPolicy, SharedPoolDatasetOwner,
};
use fuser::{
    AbortHandle, FileAttr, FileType, Filesystem, ReplyAttr, ReplyData, ReplyEmpty, ReplyEntry,
    ReplyOpen, ReplyWrite, Request,
};
use nix::fcntl::{flock, FlockArg};
use nix::poll::{poll, PollFd, PollFlags};
use nix::sys::{pthread::pthread_kill, signal::Signal};
use reclaim_persistence::tests::{prepare_bounded_pages, CheckedQueue, FinishedReclaimReadWave};
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixDatagram;
use std::os::unix::thread::JoinHandleExt;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tidefs_local_object_store::{
    checksum64, pool::AdmittedPoolOpen, worker_budget::WorkerBudget, StoreOptions,
};
use tidefs_pool_import::{
    pool_export, pool_import_owned_for_filesystem_mount, ImportError, PoolImportOwner,
};
use tidefs_pool_runtime::{LocalFileSyncStart, ReplacementReadCredit};

const SPAN: usize = 256 << 10;
const DIRECT: u64 = 3;
const SYNC: u64 = 2;
const WAIT: Duration = Duration::from_secs(8);
const OLD: [u8; 4096] = [0x93; 4096];
const NEW: [u8; 4096] = [0x4c; 4096];
const INTENT_OLD: &[u8] = b"before durable replay";
const INTENT_NEW: &[u8] = b"from a durable intent";

struct WorkResult(Arc<()>, FinishedReclaimReadWave);

struct Pending {
    id: Arc<()>,
    abort: AbortHandle,
    reply: ReplyEmpty,
    checkpoint: CombinedFilesystemCheckpoint,
    prepared: PreparedMountedCommit,
    attempt: MountedCommitAttempt,
    live_queue: BPlusTreeReclaimQueue,
    boundary: LocalFileSyncStart,
}

struct ReclaimMount {
    fs: SharedPoolDatasetOwner,
    read_inode: InodeId,
    sync_inode: InodeId,
    parked: Option<Pending>,
    wake: UnixDatagram,
    import: Arc<PoolImportOwner>,
    budget: WorkerBudget,
    lane: PreparationLane<WorkResult>,
    hold_collection: Option<(SyncSender<()>, Receiver<()>)>,
    settled: SyncSender<Result<crate::CommittedRootSummary>>,
    interrupted: Option<SyncSender<()>>,
}

fn attr(ino: u64) -> FileAttr {
    FileAttr {
        ino,
        size: match ino {
            DIRECT => (SPAN * 2) as u64,
            SYNC => OLD.len() as u64,
            _ => 0,
        },
        blocks: 1,
        atime: UNIX_EPOCH,
        mtime: UNIX_EPOCH,
        ctime: UNIX_EPOCH,
        crtime: UNIX_EPOCH,
        kind: if ino == 1 {
            FileType::Directory
        } else {
            FileType::RegularFile
        },
        perm: if ino == 1 { 0o755 } else { 0o644 },
        nlink: if ino == 1 { 2 } else { 1 },
        uid: 0,
        gid: 0,
        rdev: 0,
        flags: 0,
        blksize: 4096,
    }
}

// The private carrier excludes every other mutator until settlement. The
// accounting used to encode the root must not replace the live ledger yet.
fn capture(
    fs: &mut LocalFileSystem,
    prepared: &mut PreparedMountedCommit,
) -> Result<CombinedFilesystemCheckpoint> {
    let checkpoint = prepared.checkpoint.as_mut().expect("dirty checkpoint");
    assert!(checkpoint.queue_with_root && checkpoint.checkpoint_retirement);
    assert!(!prepared.protect_snapshot_append);
    std::mem::swap(
        &mut fs.filesystem.state.space_accounting,
        &mut checkpoint.accounting,
    );
    let result = publish_or_capture_filesystem_checkpoint(
        &mut fs.store,
        &fs.filesystem.state,
        TransactionIdentity::VacantRingSuccessor(checkpoint.transaction_id),
        fs.filesystem.root_authentication_key,
        &fs.filesystem.pending_snapshot_root_rewrites,
        Some(&fs.filesystem.reclaim_queue),
        Some(&mut fs.filesystem.publication_chunk_evidence),
        true,
        false,
        true,
    );
    std::mem::swap(
        &mut fs.filesystem.state.space_accounting,
        &mut checkpoint.accounting,
    );
    match result? {
        FilesystemCheckpointOutcome::Captured(checkpoint) => Ok(checkpoint),
        FilesystemCheckpointOutcome::Published(_) => unreachable!("capture must not select"),
    }
}

fn entry(prefix: u8) -> crate::ReclaimQueueEntry {
    crate::ReclaimQueueEntry::new(
        crate::ReclaimObjectKey([prefix; 32]),
        -1,
        crate::ReclaimQueueFamily::Extent,
    )
}

impl ReclaimMount {
    fn collect(&mut self) -> io::Result<()> {
        let terminal = self
            .lane
            .try_collect()
            .ok_or_else(|| io::Error::other("wake before result"))?;
        let Pending {
            id,
            reply,
            abort,
            checkpoint,
            prepared,
            mut attempt,
            live_queue,
            boundary,
        } = self.parked.take().expect("terminal parked request");
        let mut guard = self.fs.borrow_mut();
        let fs = &mut *guard;
        let cancelled = abort.is_aborted();
        let result = (|| {
            if cancelled {
                assert!(matches!(terminal, PreparationResult::Cancelled));
                return Err(FileSystemError::Store(
                    tidefs_local_object_store::StoreError::Io {
                        operation: "collect interrupted filesystem sync",
                        path: fs.store.pool().raw_primary_store().root().to_path_buf(),
                        source: io::Error::from_raw_os_error(libc::EINTR),
                    },
                ));
            }
            let PreparationResult::Finished(result) = terminal else {
                return Err(FileSystemError::CorruptState {
                    reason: "uncancelled request lost its reclaim result",
                });
            };
            let WorkResult(work_id, wave) = result?;
            if !Arc::ptr_eq(&id, &work_id) {
                return Err(FileSystemError::CorruptState {
                    reason: "foreign reclaim result",
                });
            }
            let queue = Arc::clone(&fs.filesystem.reclaim_queue);
            let mut queue = queue.lock().unwrap();
            if queue.entries() != live_queue.entries() {
                return Err(FileSystemError::CorruptState {
                    reason: "parked queue changed",
                });
            }
            let CheckedQueue::Current(reclaim) = wave.collect(&fs.store, &checkpoint.candidate)?
            else {
                return Err(FileSystemError::CorruptState {
                    reason: "parked reclaim check is stale",
                });
            };
            let state = prepared.checkpoint.expect("dirty checkpoint");
            let previous =
                std::mem::replace(&mut fs.filesystem.state.space_accounting, state.accounting);
            let staged = fs
                .filesystem
                .staged_checkpoint
                .as_mut()
                .map(|row| row.replacing());
            let selected = checkpoint.select(&mut fs.store, &mut queue, reclaim);
            drop(staged);
            drop(queue);
            fs.complete_mounted_selection(&mut attempt, previous, selected)?;
            fs.finish_mounted_commit(
                prepared.had_intent_log_entries,
                prepared.protect_snapshot_append,
            )
        })();
        let result = fs
            .settle_mounted_commit(attempt, result)
            .and_then(|()| fs.finish_inode_sync_barrier(Some(boundary)))
            .and_then(|()| fs.selected_committed_root_summary());
        match result {
            Ok(root) => {
                assert!(fs.filesystem.dirty_set.is_clean());
                assert!(fs.filesystem.staged_checkpoint.is_none());
                self.settled.try_send(Ok(root)).unwrap();
                reply.ok();
            }
            Err(error) => {
                eprintln!("parked checkpoint: {error}");
                self.settled.try_send(Err(error)).unwrap();
                reply.error(if cancelled { libc::EINTR } else { libc::EIO });
            }
        }
        Ok(())
    }

    fn wait(&mut self, fuse: BorrowedFd<'_>) -> io::Result<()> {
        loop {
            if self.parked.as_ref().is_some_and(|p| p.abort.is_aborted()) {
                self.lane.cancel();
                if let Some(interrupted) = self.interrupted.take() {
                    interrupted.try_send(()).map_err(io::Error::other)?;
                }
            }
            let mut fds = [
                PollFd::new(&fuse, PollFlags::POLLIN),
                PollFd::new(&self.wake, PollFlags::POLLIN),
            ];
            match poll(&mut fds, -1) {
                Ok(_) => {}
                Err(nix::errno::Errno::EINTR) => continue,
                Err(err) => return Err(io::Error::from_raw_os_error(err as i32)),
            }
            let request_ready = fds[0].revents().is_some_and(|flags| !flags.is_empty());
            if fds[1].revents().is_some_and(|flags| !flags.is_empty()) {
                self.wake.recv(&mut [0])?;
                assert!(
                    self.lane.is_finished(),
                    "worker wakes only after sending its result"
                );
                if self.parked.as_ref().is_some_and(|p| p.abort.is_aborted()) {
                    if let Some((ready, proceed)) = self.hold_collection.take() {
                        ready.try_send(()).map_err(io::Error::other)?;
                        proceed.recv_timeout(WAIT).map_err(io::Error::other)?;
                    }
                }
                self.collect()?;
            }
            if request_ready {
                return Ok(());
            }
        }
    }
}

impl Filesystem for ReclaimMount {
    fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        match (parent, name.to_str()) {
            (1, Some("sync")) => reply.entry(&Duration::ZERO, &attr(SYNC), 0),
            (1, Some("read")) => reply.entry(&Duration::ZERO, &attr(DIRECT), 0),
            _ => reply.error(libc::ENOENT),
        }
    }

    fn getattr(&mut self, _: &Request<'_>, ino: u64, reply: ReplyAttr) {
        reply.attr(&Duration::ZERO, &attr(ino));
    }

    fn open(&mut self, _: &Request<'_>, ino: u64, flags: i32, reply: ReplyOpen) {
        if self.parked.is_some() {
            reply.error(libc::EBUSY);
        } else if ino == DIRECT && flags & libc::O_ACCMODE != libc::O_RDONLY {
            reply.error(libc::EACCES);
        } else {
            reply.opened(ino, fuser::consts::FOPEN_DIRECT_IO);
        }
    }

    fn read(
        &mut self,
        _: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        size: u32,
        _: i32,
        _: Option<u64>,
        reply: ReplyData,
    ) {
        if ino != DIRECT || fh != DIRECT || offset < 0 {
            return reply.error(libc::EBADF);
        }
        // No fallback into the owner, and no atime recording.
        match self
            .fs
            .read_open_range(self.read_inode, fh, 1, offset as u64, size as usize)
        {
            Ok(Some(bytes)) => reply.data(&bytes),
            Ok(None) => reply.error(libc::EAGAIN),
            Err(_) => reply.error(libc::EIO),
        }
    }

    fn fsync(&mut self, req: &Request<'_>, ino: u64, fh: u64, datasync: bool, reply: ReplyEmpty) {
        if ino != SYNC || fh != SYNC || datasync || self.parked.is_some() {
            return reply.error(libc::EBUSY);
        }
        // This fixture owns the only mutation entry point and has one dirty
        // inode. Generic mutable deref would withdraw even the disjoint view.
        let mut guard = self.fs.borrow();
        let fs = &mut *guard.owner;
        fs.flush_write_buffer(self.sync_inode).unwrap();
        assert!(!fs.filesystem.write_buffers.contains_key(&self.sync_inode));
        assert!(fs.inode_has_pending_sync_work(self.sync_inode));
        let boundary = fs.store.local_file_sync_start();
        let mut attempt = fs.begin_mounted_commit();
        let mut prepared = fs.prepare_mounted_commit(&mut attempt, false).unwrap();
        let checkpoint = capture(fs, &mut prepared).unwrap();
        let live_queue = fs.filesystem.reclaim_queue.lock().unwrap().clone();
        let mut credit = ReplacementReadCredit {
            reads: 16,
            bytes: 32 << 10,
        };
        let wave = prepare_bounded_pages(&fs.store, fs.object_keyspace(), &mut credit, 2, 4096)
            .unwrap()
            .unwrap();
        let source = fs.store.pool().replacement_read_source().unwrap().unwrap();
        drop(guard);
        let id = Arc::new(());
        let work_id = Arc::clone(&id);
        let member_io = self.import.retain_member_io().unwrap();
        assert!(self.lane.start_with_member_io(
            || self.budget.try_reserve(1),
            Some(member_io),
            move |_| Ok(WorkResult(work_id, wave.finish(&source))),
        ));
        self.parked = Some(Pending {
            id,
            abort: req
                .abort_handle()
                .expect("private session registers fsync interrupts"),
            reply,
            checkpoint,
            prepared,
            attempt,
            live_queue,
            boundary,
        });
    }

    fn write(
        &mut self,
        _: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        bytes: &[u8],
        _: u32,
        _: i32,
        _: Option<u64>,
        reply: ReplyWrite,
    ) {
        if self.parked.is_some() {
            return reply.error(libc::EBUSY);
        }
        if ino != SYNC || fh != SYNC || offset != 0 || bytes.len() != NEW.len() {
            return reply.error(libc::EINVAL);
        }
        self.fs
            .write_open_handle(
                self.sync_inode,
                &mut 0,
                false,
                bytes,
                tidefs_inode_attributes::timestamp::TimestampPolicy::Noatime,
            )
            .unwrap();
        reply.written(bytes.len() as u32);
    }
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and hold-reclaim-page.so"]
fn mounted_checked_reclaim_page_allows_an_exact_open_view() {
    mounted_checked_reclaim_page(false);
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and hold-reclaim-page.so"]
fn mounted_checked_reclaim_page_discards_provisional_inode_cache() {
    mounted_checked_reclaim_page(true);
}

fn mounted_checked_reclaim_page(with_intent: bool) {
    let area = std::path::PathBuf::from(std::env::var_os("TIDEFS_TEST_RECLAIM_HOLD").unwrap());
    assert!(area.is_absolute() && area.read_dir().unwrap().next().is_none());
    let member = area.join("member.img");
    std::fs::File::create(&member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let mount = area.join("mount");
    std::fs::create_dir(&mount).unwrap();
    let devices = std::slice::from_ref(&member);
    let locks = area.join("locks");
    let options = StoreOptions::default();
    let auth = RootAuthenticationKey::demo_key();
    let mut initial =
        LocalFileSystem::open_with_block_devices(&area, devices, options.clone(), auth).unwrap();
    initial.close_mounted().unwrap();
    drop(initial);
    pool_export(devices, &locks, false).unwrap();
    let open = |import: &mut PoolImportOwner, policy| {
        let view = if policy == RecoveryPolicy::ReadOnly {
            AdmittedPoolOpen::ReadOnly
        } else {
            AdmittedPoolOpen::Writable
        };
        let pool = import.open_mounted_pool(&area, &options, view).unwrap();
        let mut fs = LocalFileSystem::open_mounted_on_pool(
            pool,
            "root",
            options.clone(),
            Default::default(),
            auth,
            policy,
        )
        .unwrap();
        fs.stop_background_scheduler();
        fs
    };
    let mut import = pool_import_owned_for_filesystem_mount(devices, &locks, false).unwrap();
    let mut fs = open(&mut import, RecoveryPolicy::default());
    let pool_uuid = import.imported().config.pool_uuid;
    let record = locks.join(
        pool_uuid
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
    );
    let claim = std::fs::read(&record).unwrap();
    // This is the same exclusive flock that owner export takes. Calling
    // consuming export here would throw away the owner on EBUSY.
    let assert_custody = |held: bool| {
        let probe = std::fs::File::open(&record).unwrap();
        let result = flock(probe.as_raw_fd(), FlockArg::LockExclusiveNonblock);
        assert_eq!(
            result,
            if held {
                Err(nix::errno::Errno::EWOULDBLOCK)
            } else {
                Ok(())
            }
        );
        assert_eq!(std::fs::read(&record).unwrap(), claim);
        drop(probe);
        assert!(
            matches!(pool_export(devices, &locks, false), Err(ImportError::AlreadyImported { pool_uuid: id }) if id == pool_uuid)
        );
        assert!(
            matches!(pool_import_owned_for_filesystem_mount(devices, &locks, true), Err(ImportError::AlreadyImported { pool_uuid: id }) if id == pool_uuid)
        );
    };
    assert_custody(false);
    let data: Vec<u8> = (0..SPAN * 2)
        .map(|i| (i / SPAN) as u8 ^ (i % 251) as u8)
        .collect();
    let read_inode = fs.create_file("/read", 0o640).unwrap().inode_id;
    fs.write_file("/read", 0, &data).unwrap();
    let sync_inode = fs.create_file("/sync", 0o640).unwrap().inode_id;
    fs.write_file("/sync", 0, &OLD).unwrap();
    let intent = with_intent.then(|| {
        let inode = fs.create_file("/intent", 0o640).unwrap().inode_id;
        fs.write_file("/intent", 0, INTENT_OLD).unwrap();
        inode
    });
    fs.sync_all().unwrap();
    fs.set_auto_commit(false).unwrap();
    fs.enable_idle_reclaim();
    let keyspace = fs.object_keyspace();
    let mut queue = BPlusTreeReclaimQueue::new();
    queue.insert(entry(1));
    let selected = reclaim_persistence::pending_checkpoint(&fs.store, keyspace, &queue)
        .unwrap()
        .unwrap();
    selected.persist(&mut fs.store, keyspace).unwrap();
    *fs.filesystem.reclaim_queue.lock().unwrap() = queue;
    let reclaim_persistence::PendingQueue::Paged { pages, .. } = selected else {
        unreachable!()
    };
    let page = fs
        .store
        .pool()
        .raw_primary_store()
        .location_of(pages[0].0)
        .unwrap();
    let before = fs.store.pool().raw_canonical_selection().unwrap();
    let intent = intent.map(|inode| {
        let version = fs.filesystem.state.inodes[&inode].data_version;
        assert_eq!(fs.read_file("/intent").unwrap(), INTENT_OLD);
        assert_eq!(
            fs.sync_write_intent(
                inode,
                0,
                INTENT_NEW.len() as u64,
                checksum64(INTENT_NEW),
                INTENT_NEW
            )
            .unwrap(),
            IntentLogReplyState::IntentDurable
        );
        assert_eq!(fs.store.pool().raw_canonical_selection(), Some(before));
        (inode, version)
    });
    let cache_provisional = |fs: &LocalFileSystem| {
        if let Some((inode, version)) = intent {
            assert!(fs.filesystem.state.inodes[&inode].data_version > version);
            // Deliberately cache the installed candidate inside the owner.
            // The fixture does not admit a public read of this inode.
            fs.filesystem.inode_cache.borrow_mut().invalidate(inode);
            assert_eq!(fs.read_file("/intent").unwrap(), INTENT_NEW);
        }
    };
    let check_restored = |fs: &LocalFileSystem| {
        if let Some((inode, version)) = intent {
            assert_eq!(fs.filesystem.state.inodes[&inode].data_version, version);
            assert_eq!(fs.read_file("/intent").unwrap(), INTENT_OLD);
            assert_eq!(
                IntentLog::load(fs.store.pool().raw_primary_store())
                    .unwrap()
                    .len(),
                1
            );
        }
    };
    let fs = SharedPoolDatasetOwner::new(fs);
    fs.publish_open_read(read_inode, DIRECT, 1);
    assert_eq!(
        fs.read_open_range(read_inode, DIRECT, 1, 0, SPAN)
            .unwrap()
            .unwrap(),
        data[..SPAN]
    );

    let (wake, notify) = UnixDatagram::pair().unwrap();
    let lane = PreparationLane::new_notifying(move || {
        let _ = notify.send(&[1]);
    })
    .unwrap();
    let import = Arc::new(import);
    let budget = WorkerBudget::new(Some(1));
    let (delivered, ready) = mpsc::sync_channel(1);
    let (collect, proceed) = mpsc::sync_channel(1);
    let (settled, selected) = mpsc::sync_channel(1);
    let (interrupted, intrusion) = mpsc::sync_channel(1);
    let fixture = ReclaimMount {
        fs: fs.clone(),
        read_inode,
        sync_inode,
        parked: None,
        wake,
        import: Arc::clone(&import),
        budget: budget.clone(),
        lane,
        hold_collection: Some((delivered, proceed)),
        settled,
        interrupted: Some(interrupted),
    };
    let mut session = fuser::Session::new(fixture, &mount, &[]).unwrap();
    let owner = thread::spawn(move || session.run_with_test_receive_gate(ReclaimMount::wait));
    let mut sync = std::fs::OpenOptions::new()
        .write(true)
        .open(mount.join("sync"))
        .unwrap();
    let mut reader = std::fs::File::open(mount.join("read")).unwrap();
    sync.write_all(&NEW).unwrap();
    {
        let fs = fs.borrow();
        assert!(fs.filesystem.write_buffers.contains_key(&sync_inode));
        assert_eq!(fs.store.pool().raw_canonical_selection(), Some(before));
    }
    let start_sync = || {
        let file = sync.try_clone().unwrap();
        let (done, reply) = mpsc::sync_channel(1);
        let task = thread::spawn(move || {
            // Report the first syscall's errno, even if a wrapper would retry EINTR.
            let result = nix::unistd::fsync(file.as_raw_fd())
                .map_err(|error| io::Error::from_raw_os_error(error as i32));
            done.send(result).unwrap();
        });
        (task, reply)
    };
    std::fs::write(area.join("armed"), format!("{}\n", page.record_offset)).unwrap();
    let (sync_task, reply) = start_sync();
    let deadline = Instant::now() + WAIT;
    while !area.join("held").exists() {
        assert!(
            Instant::now() < deadline,
            "worker did not issue the quoted page read"
        );
        assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
        thread::sleep(Duration::from_millis(5));
    }
    assert!(matches!(
        selected.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    let (writes, held_queue) = {
        let fs = fs.borrow();
        assert_eq!(fs.store.pool().raw_canonical_selection(), Some(before));
        assert!(!fs.filesystem.write_buffers.contains_key(&sync_inode));
        assert!(!fs.filesystem.dirty_set.is_clean());
        assert!(fs.filesystem.staged_checkpoint.is_some());
        cache_provisional(&fs);
        let queue = fs.filesystem.reclaim_queue.lock().unwrap().entries();
        (fs.store.pool().stats().total_write_ops, queue)
    };
    let mut bytes = vec![0; SPAN];
    reader.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, data[..SPAN]);
    {
        let fs = fs.borrow();
        assert_eq!(fs.store.pool().raw_canonical_selection(), Some(before));
        assert_eq!(fs.store.pool().stats().total_write_ops, writes);
        assert!(!fs.filesystem.dirty_set.is_clean());
    }
    assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(matches!(
        selected.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    eprintln!("held selected page at {}; same-mount direct read returned {SPAN} exact bytes before selection", page.record_offset);

    // The test shim holds the worker just before pread(2), so the checksum
    // check observes the changed bytes rather than a synthetic device error.
    let disk = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&member)
        .unwrap();
    let mut original = [0];
    disk.read_exact_at(&mut original, page.payload_offset)
        .unwrap();
    disk.write_all_at(&[original[0] ^ 1], page.payload_offset)
        .unwrap();
    std::fs::write(area.join("release"), b"release").unwrap();
    let failed = reply.recv_timeout(WAIT);
    disk.write_all_at(&original, page.payload_offset).unwrap();
    disk.sync_data().unwrap();
    assert_eq!(failed.unwrap().unwrap_err().raw_os_error(), Some(libc::EIO));
    sync_task.join().unwrap();
    let error = selected.recv_timeout(WAIT).unwrap().unwrap_err();
    assert!(
        error.to_string().contains("checksum"),
        "unexpected fault: {error}"
    );
    {
        let fs = fs.borrow();
        assert_eq!(fs.store.pool().raw_canonical_selection(), Some(before));
        assert_eq!(fs.store.pool().stats().total_write_ops, writes);
        assert_eq!(
            fs.filesystem.reclaim_queue.lock().unwrap().entries(),
            held_queue
        );
        assert!(fs.filesystem.staged_checkpoint.is_some());
        assert!(!fs.mutation_requires_reopen());
        assert!(fs.inode_has_pending_sync_work(sync_inode));
        check_restored(&fs);
    }
    eprintln!("reclaim checksum refused with EIO; predecessor and dirty overwrite retained");

    std::fs::remove_file(area.join("held")).unwrap();
    std::fs::remove_file(area.join("release")).unwrap();
    std::fs::write(area.join("armed"), format!("{}\n", page.record_offset)).unwrap();
    let (sync_task, reply) = start_sync();
    let deadline = Instant::now() + WAIT;
    while !area.join("held").exists() {
        assert!(
            Instant::now() < deadline,
            "interrupted attempt did not reach the page read"
        );
        assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
        thread::sleep(Duration::from_millis(5));
    }
    let writes = {
        let fs = fs.borrow();
        cache_provisional(&fs);
        fs.store.pool().stats().total_write_ops
    };
    pthread_kill(sync_task.as_pthread_t(), Signal::SIGUSR1).unwrap();
    intrusion
        .recv_timeout(WAIT)
        .expect("FUSE owner received the kernel interrupt before release");
    assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(matches!(
        selected.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    // Admission remains closed even after the interrupt, until collection.
    let rejected = std::fs::OpenOptions::new()
        .write(true)
        .open(mount.join("sync"));
    assert_eq!(rejected.unwrap_err().raw_os_error(), Some(libc::EBUSY));
    assert!(budget.try_reserve(1).is_none());
    assert_custody(true);
    std::fs::write(area.join("release"), b"release").unwrap();
    ready
        .recv_timeout(WAIT)
        .expect("cancelled result ready before owner collection");
    assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(budget.try_reserve(1).is_none());
    assert_custody(true);
    collect.try_send(()).unwrap();
    assert_eq!(
        reply
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EINTR)
    );
    sync_task.join().unwrap();
    assert!(
        matches!(selected.recv_timeout(WAIT).unwrap(), Err(FileSystemError::Store(tidefs_local_object_store::StoreError::Io { source, .. })) if source.raw_os_error() == Some(libc::EINTR))
    );
    {
        let fs = fs.borrow();
        assert_eq!(fs.store.pool().raw_canonical_selection(), Some(before));
        assert_eq!(fs.store.pool().stats().total_write_ops, writes);
        assert_eq!(
            fs.filesystem.reclaim_queue.lock().unwrap().entries(),
            held_queue
        );
        assert!(fs.filesystem.staged_checkpoint.is_some());
        assert!(fs.inode_has_pending_sync_work(sync_inode));
        assert!(!fs.mutation_requires_reopen());
        check_restored(&fs);
    }
    assert!(budget.try_reserve(1).is_some());
    assert_custody(false);
    eprintln!("import record stayed locked while the cancelled read was running and ready; collection released worker credit and member custody");

    // Retry through the same file descriptor, without another write. The
    // accepted overwrite was materialized before the failed page check.
    let (sync_task, reply) = start_sync();
    reply.recv_timeout(WAIT).unwrap().unwrap();
    let root = selected.recv_timeout(WAIT).unwrap().unwrap();
    sync_task.join().unwrap();
    drop((reader, sync));
    assert!(std::process::Command::new("umount")
        .arg(&mount)
        .status()
        .unwrap()
        .success());
    owner.join().unwrap().unwrap();
    let expected_queue = fs
        .borrow()
        .filesystem
        .reclaim_queue
        .lock()
        .unwrap()
        .entries();
    assert!(expected_queue.len() > 1, "successor adds obsolete metadata");
    assert!(expected_queue.iter().any(|(_, queued)| *queued == entry(1)));
    let mut fs = fs.into_inner();
    fs.close_selected_filesystem(false).unwrap();
    drop(fs);
    Arc::try_unwrap(import).unwrap().export().unwrap();
    assert!(!record.exists());
    for policy in [RecoveryPolicy::ReadOnly, RecoveryPolicy::default()] {
        let mut cold_import = pool_import_owned_for_filesystem_mount(
            devices,
            &locks,
            policy == RecoveryPolicy::ReadOnly,
        )
        .unwrap();
        let mut cold = open(&mut cold_import, policy);
        assert_eq!(cold.selected_committed_root_summary().unwrap(), root);
        assert_eq!(&cold.read_file("/read").unwrap(), &data);
        assert_eq!(cold.read_file("/sync").unwrap(), NEW);
        if with_intent {
            assert_eq!(cold.read_file("/intent").unwrap(), INTENT_NEW);
            assert!(cold.filesystem.intent_log.is_empty());
        }
        assert_eq!(
            reclaim_persistence::load(&cold.store, keyspace)
                .unwrap()
                .entries(),
            expected_queue
        );
        cold.close_selected_filesystem(false).unwrap();
        drop(cold);
        cold_import.export().unwrap();
        assert!(!record.exists());
    }
}
