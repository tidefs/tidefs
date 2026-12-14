// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::recovery::bounded_rebake::{PreparationLane, PreparationResult};
use crate::{
    intent_log::IntentLog, reclaim_persistence, IntentLogReplyState, LocalFileSystem,
    MountedCommitAttempt, PreparedMountedCommit, RecoveryPolicy, SharedPoolDatasetOwner,
};
use fuser::{
    AbortHandle, FileAttr, FileType, Filesystem, KernelConfig, ReplyAttr, ReplyData, ReplyEmpty,
    ReplyEntry, ReplyOpen, ReplyWrite, Request,
};
use nix::fcntl::{flock, FlockArg};
use nix::poll::{poll, PollFd, PollFlags};
use nix::sys::{pthread::pthread_kill, signal::Signal};
use reclaim_persistence::tests::{prepare_bounded_pages, CheckedQueue, FinishedReclaimReadWave};
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd};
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
const MAPPED: u64 = 4;
const LOOKUP_ONLY: u64 = 5;
const LOOKUP_SLOTS: usize = LOOKUP_ONLY as usize + 1;
const CLEANUP_LIMIT: usize = 3;
const BEFORE_QUOTA_TAIL_EXIT: i32 = 83;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CleanupKind {
    Flush,
    Release,
    Forget,
}

enum Cleanup {
    Flush {
        ino: u64,
        fh: u64,
        reply: ReplyEmpty,
    },
    Release {
        ino: u64,
        fh: u64,
        reply: ReplyEmpty,
    },
    Forget([u64; LOOKUP_SLOTS]),
}

impl Cleanup {
    fn kind(&self) -> CleanupKind {
        match self {
            Self::Flush { .. } => CleanupKind::Flush,
            Self::Release { .. } => CleanupKind::Release,
            Self::Forget(_) => CleanupKind::Forget,
        }
    }
}

// Arm only the healthy, late-interrupt attempt, not the earlier damage
// and saturation controls that share the same kernel mount.
struct LateInterruptCut {
    armed: Receiver<()>,
    ready: SyncSender<()>,
    proceed: Receiver<()>,
}

struct ExactReadCredit {
    credit: ReplacementReadCredit,
    index_cost: ReplacementReadCredit,
    one_short: Receiver<()>,
}

struct ReadResult {
    bytes: Result<Option<Vec<u8>>>,
    custody: std::fs::File,
}

struct DeferredRead {
    lane: PreparationLane<ReadResult>,
    reply: Option<ReplyData>,
}

impl DeferredRead {
    fn collect(&mut self, live: bool) {
        let result = self
            .lane
            .try_collect()
            .expect("read wake follows terminal delivery");
        let reply = self.reply.take().expect("one pending read");
        if !live {
            return reply.error(libc::EBADF);
        }
        match result {
            PreparationResult::Finished(Ok(ReadResult { bytes, custody })) => {
                drop(custody);
                match bytes {
                    Ok(Some(bytes)) => reply.data(&bytes),
                    Ok(None) => reply.error(libc::EAGAIN),
                    Err(_) => reply.error(libc::EIO),
                }
            }
            PreparationResult::Finished(Err(_)) => reply.error(libc::EIO),
            PreparationResult::Cancelled => reply.error(libc::EINTR),
        }
    }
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
    deferred_read: Option<DeferredRead>,
    trial_selection_with_read: bool,
    tail_trace: Option<(std::path::PathBuf, bool)>,
    cut_before_quota_tail: bool,
    exact_read_credit: Option<ExactReadCredit>,
    hold_collection: Option<(SyncSender<()>, Receiver<()>)>,
    late_interrupt_cut: Option<LateInterruptCut>,
    collect_after_receive: bool,
    settled: SyncSender<Result<crate::CommittedRootSummary>>,
    interrupted: Option<SyncSender<()>>,
    next_fh: u64,
    handles: BTreeMap<u64, u64>,
    lookups: [u64; LOOKUP_SLOTS],
    cleanup: VecDeque<Cleanup>,
    cleanup_events: mpsc::Sender<(bool, CleanupKind)>,
    refused_truncate: SyncSender<u64>,
    teardown_started: SyncSender<()>,
}

fn attr(ino: u64) -> FileAttr {
    FileAttr {
        ino,
        size: match ino {
            DIRECT => (SPAN * 2) as u64,
            SYNC | MAPPED => OLD.len() as u64,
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
        nlink: if ino == 1 || ino == SYNC { 2 } else { 1 },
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
    let result = stage_filesystem_checkpoint(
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
        FilesystemCheckpointOutcome::Staged { checkpoint, .. } => Ok(checkpoint),
        FilesystemCheckpointOutcome::Published(_) => unreachable!("capture must not select"),
    }
}

#[test]
#[ignore = "requires a gated Linux raw member on disposable media"]
fn parked_member_keeps_the_disjoint_dirty_permit_out_of_the_closing_group() {
    parked_write_case(false, false);
}

mod parked_write_fuse;

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and a gated Linux member"]
fn fuse_write_reaches_the_successor_while_the_member_barrier_waits() {
    parked_write_case(true, false);
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and a gated Linux member"]
fn fuse_interrupt_of_admitted_write_preserves_the_earlier_sync() {
    parked_write_case(true, true);
}

fn parked_write_case(kernel: bool, cancel: bool) {
    use crate::{admission::LocalAdmissionUsage, write_buffer_space::BufferedClaim, AdmittedBufferedWrite};
    let area = std::path::PathBuf::from(std::env::var_os("TIDEFS_PARK_DIR").unwrap());
    let fail = match std::env::var("TIDEFS_PARK_RESULT").as_deref() {
        Ok("ok") => false,
        Ok("eio") => true,
        _ => panic!("choose an explicit member gate outcome"),
    };
    assert!(area.is_absolute() && area.read_dir().unwrap().next().is_none());
    assert!(!cancel || (kernel && !fail));
    if cancel {
        assert_eq!(std::env::var("TIDEFS_TEST_INTERRUPT_HANDLER").as_deref(), Ok("armed"));
    }
    let member = area.join("device.img");
    std::fs::File::create_new(&member).unwrap().set_len(64 << 20).unwrap();
    let devices = std::slice::from_ref(&member);
    let options = StoreOptions::default();
    let auth = RootAuthenticationKey::demo_key();
    let mut fs = LocalFileSystem::open_with_block_devices(&area, devices, options.clone(), auth).unwrap();
    fs.stop_background_scheduler();
    fs.enable_idle_reclaim();
    let earlier = fs.create_file("/earlier", 0o640).unwrap().inode_id;
    let later = fs.create_file("/later", 0o640).unwrap().inode_id;
    for path in ["/earlier", "/later"] { fs.write_file(path, 0, &OLD).unwrap(); }
    fs.sync_all().unwrap();
    fs.set_auto_commit(false).unwrap();
    fs.write_file("/earlier", 0, &NEW).unwrap();
    let boundary = fs.store.local_file_sync_start();
    let mut attempt = fs.begin_mounted_commit();
    let mut prepared = fs.prepare_mounted_commit(&mut attempt, false).unwrap();
    let checkpoint = capture(&mut fs, &mut prepared).unwrap();
    let pending = reclaim_persistence::pending_checkpoint(&fs.store, fs.object_keyspace(), &checkpoint.candidate).unwrap();
    let selected = fs.store.generation();
    let initial_usage = fs.filesystem.write_admission.usage();
    assert!(fs.filesystem.pending_permits.contains_key(&earlier));
    assert!(!fs.filesystem.pending_permits.contains_key(&later));
    let base = fs.committed_inode_record(later).unwrap();
    assert_eq!(base.size, NEW.len() as u64);
    let layout = fs.read_committed_content_layout(later, &base).unwrap();
    let (cost, grain) = fs.quote_buffered_write(later, 0, base.size, base.size, &base, 0, Some(&layout)).unwrap();
    let dataset_id = tidefs_pool_runtime::ROOT_DATASET_ID;
    let update = DatasetRootUpdate {
        dataset_id, kind: DatasetRootKind::Filesystem,
        semantic_generation: checkpoint.publication.root.generation,
        bytes: &checkpoint.root_bytes, unwritten_bytes: checkpoint.unwritten_bytes,
    };
    let reclaim = match &pending {
        Some(reclaim_persistence::PendingQueue::Paged { index, pages }) => {
            Some(tidefs_pool_runtime::FilesystemReclaimQueueUpdate { dataset_id, index, pages })
        }
        None => None,
        _ => panic!("combined queue must be paged"),
    };
    assert!(fs.filesystem.staged_checkpoint.is_some(), "the first buffered file has a staged debit");
    let (parked, slot) = fs.store.try_park_filesystem_checkpoint(
        &update, reclaim, &checkpoint.entries, cost, &mut fs.filesystem.staged_checkpoint,
    )
        .unwrap().expect("fund staged row and one successor together");
    assert_eq!(fs.store.generation(), selected);
    std::fs::File::create_new(area.join("arm")).unwrap();
    let mut replies = None;
    let (result, permit, taken, admitted_bytes) = if kernel {
        use self::parked_write_fuse::{Carrier, Intake};
        let mount = area.join("mount");
        std::fs::create_dir(&mount).unwrap();
        // Move the existing issuer to the receiver for this exclusive turn.
        // The closing group cannot access either issuer while the Pool waits.
        let unused = crate::admission::LocalWriteAdmission::new(fs.filesystem.write_admission.config()).unwrap();
        let issuer = std::mem::replace(&mut fs.filesystem.write_admission, unused);
        let intake = Arc::new(std::sync::Mutex::new(Some(Intake {
            issuer, slot: Some(slot), cost, gate_observed: false,
        })));
        let (sync, received_sync) = mpsc::sync_channel(1);
        let (writes, received_write) = mpsc::sync_channel(1);
        let mut session = fuser::Session::new(Carrier {
            intake: Arc::clone(&intake), sync, writes, opened: [false; 2],
        }, &mount, &[fuser::MountOption::DefaultPermissions]).unwrap();
        session.enable_test_io_interrupts();
        let session = session.spawn().unwrap();
        assert!(session.wait_until_initialized(WAIT).unwrap());
        let earlier = std::fs::OpenOptions::new().write(true).open(mount.join("earlier")).unwrap();
        let later = std::fs::OpenOptions::new().write(true).open(mount.join("later")).unwrap();
        let (earlier_done, earlier_returned) = mpsc::sync_channel(1);
        let earlier_client = thread::spawn(move || earlier_done.send(earlier.sync_all()).unwrap());
        let (ino, first_reply) = received_sync.recv_timeout(WAIT).unwrap();
        assert_eq!(ino, SYNC);
        let later_payload = [0x67; NEW.len()];
        let (write_done, write_returned) = mpsc::sync_channel(1);
        let (sync_done, sync_returned) = mpsc::sync_channel(1);
        let (sync_later, sync_later_client) = mpsc::sync_channel(1);
        let (submitted, job) = fs.store.begin_parked_filesystem_checkpoint(parked, &mut fs.filesystem.staged_checkpoint)
            .unwrap().expect("funded singleton can stage before member sync");
        let (result, accepted, later_client, waiting, observed_interrupt) = thread::scope(|scope| {
            let worker = scope.spawn(move || job.run());
            let deadline = Instant::now() + WAIT;
            while !area.join("entered").exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(area.join("entered").exists() && !worker.is_finished());
            assert_eq!(fs.store.generation(), selected);
            assert!(!fs.store.publication_requires_reopen());
            let during = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                &area, devices, "tidefs", Default::default(), options.clone(), auth, RecoveryPolicy::ReadOnly,
            ).unwrap();
            assert_eq!(during.read_file("/earlier").unwrap(), OLD);
            assert_eq!(during.read_file("/later").unwrap(), OLD);
            drop(during);
            eprintln!("member worker held; owner keeps predecessor and both file images");
            intake.lock().unwrap().as_mut().unwrap().gate_observed = true;
            let later_client = thread::spawn(move || {
                let written = later.write_at(&later_payload, 0);
                write_done.send(written).unwrap();
                if sync_later_client.recv().unwrap_or(false) {
                    sync_done.send(later.sync_all()).unwrap();
                }
            });
            let accepted = received_write.recv_timeout(WAIT);
            let observed_interrupt = cancel && accepted.as_ref().is_ok_and(|write| {
                assert!(!write.abort.is_aborted(), "no interrupt before the signal");
                pthread_kill(later_client.as_pthread_t(), Signal::SIGUSR1).unwrap();
                let deadline = Instant::now() + Duration::from_secs(2);
                while !write.abort.is_aborted() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(5));
                }
                if write.abort.is_aborted() {
                    eprintln!("observed kernel INTERRUPT for admitted WRITE unique={}", write.unique);
                    true
                } else {
                    false
                }
            });
            let waiting = (!worker.is_finished(), earlier_returned.try_recv(), write_returned.try_recv());
            std::fs::write(area.join("release"), b"release").unwrap();
            let completion = worker.join().unwrap();
            let result = fs.store.complete_parked_filesystem_checkpoint(submitted, completion).map(|()| true);
            (result, accepted, later_client, waiting, observed_interrupt)
        });
        let parked_write_fuse::AcceptedWrite { permit, credit, bytes, reply, .. } = match (accepted, waiting) {
            (Ok(write), (true, Err(mpsc::TryRecvError::Empty), Err(mpsc::TryRecvError::Empty)))
                if observed_interrupt == cancel => write,
            (accepted, waiting) => {
                // The Pool may already have selected. Never let Drop retry
                // against an abandoned filesystem-side predecessor.
                fs.arm_mutation_reopen_fence();
                first_reply.error(libc::EIO);
                if let Ok(write) = accepted { write.reply.error(libc::EIO); }
                let _ = sync_later.send(false);
                let _ = earlier_client.join();
                let _ = later_client.join();
                let _ = session.join();
                panic!("expected a held kernel WRITE (cancel={cancel}, observed={observed_interrupt}), wait state: {waiting:?}");
            }
        };
        assert_eq!(bytes, later_payload);
        let issuer = intake.lock().unwrap().take().unwrap().issuer;
        let usage = issuer.usage();
        assert_eq!(usage.dirty_bytes, initial_usage.dirty_bytes + NEW.len() as u64);
        assert_eq!(usage.dirty_ops, initial_usage.dirty_ops + 1);
        assert_eq!(usage.outstanding_permits, initial_usage.outstanding_permits + 1);
        fs.filesystem.write_admission = issuer;
        replies = Some((session, first_reply, earlier_returned, earlier_client, reply, write_returned,
            sync_later, received_sync, sync_returned, later_client));
        (result, permit, credit, bytes)
    } else { thread::scope(|scope| {
        let store = &mut fs.store;
        let staged = &mut fs.filesystem.staged_checkpoint;
        let publishing = scope.spawn(move || store.publish_parked_filesystem_checkpoint(parked, staged));
        let deadline = Instant::now() + WAIT;
        while !area.join("entered").exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let entered = area.join("entered").exists();
        let finished = publishing.is_finished();
        let permit = fs.filesystem.write_admission.try_admit_dirty_write(NEW.len() as u64, 1);
        let taken = slot.take(cost);
        let usage = fs.filesystem.write_admission.usage();
        std::fs::write(area.join("release"), b"release").unwrap();
        let result = publishing.join().unwrap();
        assert!(entered && !finished, "prepared member submission was not held: {result:?}");
        assert_eq!(usage.dirty_bytes, initial_usage.dirty_bytes + NEW.len() as u64);
        assert_eq!(usage.dirty_ops, initial_usage.dirty_ops + 1);
        assert_eq!(usage.outstanding_permits, initial_usage.outstanding_permits + 1);
        (result, permit.unwrap(), taken.expect("accept exact slot while publisher is held"), NEW)
    }) };
    assert!(!fs.filesystem.pending_permits.contains_key(&later));
    assert!(!fs.filesystem.write_buffers.contains_key(&later));
    let prepared = prepared.checkpoint.expect("sealed accounting image");
    let previous = std::mem::replace(&mut fs.filesystem.state.space_accounting, prepared.accounting);
    if fail {
        assert!(matches!(result, Err(tidefs_pool_runtime::PoolRuntimeError::PublicationOutcomeUncertain(_))));
        assert!(taken.into_payload(&fs.store).is_none());
        fs.filesystem.write_admission.release(permit).unwrap();
        assert_eq!(fs.filesystem.write_admission.usage(), initial_usage);
        let outcome = fs.complete_mounted_selection(&mut attempt, previous, result.map(|_| checkpoint.publication).map_err(Into::into));
        fs.settle_mounted_commit(attempt, outcome).unwrap_err();
        assert!(fs.mutation_requires_reopen());
        if let Some((session, first, earlier, earlier_client, reply, write, sync_later, _, _, later_client)) = replies {
            first.error(libc::EIO);
            assert_eq!(earlier.recv_timeout(WAIT).unwrap().unwrap_err().raw_os_error(), Some(libc::EIO));
            reply.error(libc::EIO);
            assert_eq!(write.recv_timeout(WAIT).unwrap().unwrap_err().raw_os_error(), Some(libc::EIO));
            sync_later.send(false).unwrap();
            earlier_client.join().unwrap();
            later_client.join().unwrap();
            session.join().unwrap();
        }
    } else {
        assert!(result.unwrap());
        *fs.filesystem.reclaim_queue.lock().unwrap() = checkpoint.candidate;
        fs.complete_mounted_selection(&mut attempt, previous, Ok(checkpoint.publication)).unwrap();
        fs.finish_mounted_commit(false, false).unwrap();
        fs.settle_mounted_commit(attempt, Ok(())).unwrap();
        fs.finish_inode_sync_barrier(Some(boundary)).unwrap();
        let later_reply = replies.map(|(session, first, earlier, earlier_client, reply, write, sync_later, sync, done, later_client)| {
            first.ok();
            earlier.recv_timeout(WAIT).unwrap().unwrap();
            earlier_client.join().unwrap();
            (session, reply, write, sync_later, sync, done, later_client)
        });
        assert_eq!(fs.filesystem.write_admission.usage().dirty_bytes, NEW.len() as u64);
        assert_eq!(fs.filesystem.write_admission.usage().dirty_ops, 1);
        assert_eq!(fs.read_file("/later").unwrap(), OLD);
        if cancel {
            drop(taken);
            fs.filesystem.write_admission.release(permit).unwrap();
            assert!(!fs.filesystem.pending_permits.contains_key(&later));
            assert!(!fs.filesystem.write_buffers.contains_key(&later));
            assert_eq!(fs.store.generation(), selected + 1);
            let (session, reply, write, sync_later, sync, _, later_client) = later_reply.unwrap();
            reply.error(libc::EINTR);
            assert_eq!(write.recv_timeout(WAIT).unwrap().unwrap_err().raw_os_error(), Some(libc::EINTR));
            sync_later.send(false).unwrap();
            later_client.join().unwrap();
            assert!(matches!(sync.try_recv(), Err(mpsc::TryRecvError::Empty)));
            session.join().unwrap();
        } else {
            let id = permit.id();
            let claim = taken.into_payload(&fs.store).expect("settled turn transfers its exact file claim");
            let mut admitted = Some(AdmittedBufferedWrite { permit, claim: BufferedClaim { claim, grain } });
            assert_eq!(fs.committed_inode_record(later).unwrap(), base);
            let ancestors = fs.quota_ancestors_for_inode(later);
            fs.write_file_by_inode_with_ancestors(later, &ancestors, "/later", 0, &admitted_bytes, None, &mut admitted).unwrap();
            assert!(admitted.is_none());
            assert_eq!(fs.filesystem.pending_permits[&later].id(), id);
            assert_eq!(fs.filesystem.write_admission.usage().outstanding_permits, 1);
            assert_eq!(fs.store.generation(), selected + 1, "the buffered successor is not yet selected");
            if let Some((session, reply, write, sync_later, sync, done, later_client)) = later_reply {
                reply.written(admitted_bytes.len() as u32);
                assert_eq!(write.recv_timeout(WAIT).unwrap().unwrap(), admitted_bytes.len());
                sync_later.send(true).unwrap();
                let (ino, reply) = sync.recv_timeout(WAIT).unwrap();
                assert_eq!(ino, MAPPED);
                fs.fsync_file("/later").unwrap();
                reply.ok();
                done.recv_timeout(WAIT).unwrap().unwrap();
                later_client.join().unwrap();
                session.join().unwrap();
            } else {
                fs.fsync_file("/later").unwrap();
            }
        }
        assert_eq!(fs.filesystem.write_admission.usage(), LocalAdmissionUsage::default());
    }
    drop(fs);
    let recovered = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        &area, devices, "tidefs", Default::default(), options, auth, RecoveryPolicy::ReadOnly,
    ).unwrap();
    assert_eq!(recovered.read_file("/earlier").unwrap(), if fail { OLD } else { NEW });
    assert_eq!(recovered.read_file("/later").unwrap(), if fail || cancel { OLD } else { admitted_bytes });
}

fn entry(prefix: u8) -> crate::ReclaimQueueEntry {
    crate::ReclaimQueueEntry::new(
        crate::ReclaimObjectKey([prefix; 32]),
        -1,
        crate::ReclaimQueueFamily::Extent,
    )
}

impl ReclaimMount {
    fn read_pending(&self) -> bool {
        self.deferred_read
            .as_ref()
            .is_some_and(|read| read.reply.is_some())
    }

    fn collect(&mut self, intake_full: bool) -> io::Result<()> {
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
        let cancelled = abort.is_aborted() || intake_full;
        if cancelled {
            assert!(matches!(terminal, PreparationResult::Cancelled));
        }
        let refusal = if abort.is_aborted() {
            Some((libc::EINTR, "collect interrupted filesystem sync"))
        } else if intake_full {
            Some((libc::EAGAIN, "collect filesystem sync with receive paused"))
        } else if self.read_pending() && !self.trial_selection_with_read {
            Some((libc::EAGAIN, "collect filesystem sync with a retained read"))
        } else {
            None
        };
        let result = (|| {
            if let Some((errno, operation)) = refusal {
                return Err(FileSystemError::Store(
                    tidefs_local_object_store::StoreError::Io {
                        operation,
                        path: fs.store.pool().raw_primary_store().root().to_path_buf(),
                        source: io::Error::from_raw_os_error(errno),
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
            if self.cut_before_quota_tail {
                assert!(self.read_pending() && fs.store.pool().raw_singleton_read_pins_active());
                let (area, _) = self.tail_trace.as_ref().unwrap();
                let root = fs.selected_committed_root_summary()?;
                let marker = area.join("selected-before-tail");
                std::fs::write(marker.with_extension("tmp"), format!("{root:?}")).unwrap();
                std::fs::rename(marker.with_extension("tmp"), marker).unwrap();
                // No commit tail, final barrier, FUSE reply, or owned export.
                std::process::exit(BEFORE_QUOTA_TAIL_EXIT);
            }
            let tail_before = self.tail_trace.as_ref().map(|(area, _)| {
                assert!(self.read_pending() && fs.store.pool().raw_singleton_read_pins_active());
                std::fs::File::create(area.join("tail-begin")).unwrap();
                fs.store.pool().raw_member_next_records()
            });
            fs.finish_mounted_commit(
                prepared.had_intent_log_entries,
                prepared.protect_snapshot_append,
            )?;
            if let Some((area, changed_quota)) = &self.tail_trace {
                std::fs::File::create(area.join("barrier-begin")).unwrap();
                let unchanged = fs.store.pool().raw_member_next_records() == tail_before.unwrap();
                assert_eq!(unchanged, !changed_quota);
            }
            Ok(())
        })();
        let result = fs
            .settle_mounted_commit(attempt, result)
            .and_then(|()| {
                fs.finish_inode_sync_barrier(Some(boundary))?;
                if let Some((area, _)) = &self.tail_trace {
                    std::fs::File::create(area.join("barrier-end")).unwrap();
                }
                Ok(())
            })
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
                reply.error(refusal.map_or(libc::EIO, |(errno, _)| errno));
            }
        }
        Ok(())
    }

    fn settle_cleanup(&mut self, cleanup: Cleanup) {
        match cleanup {
            Cleanup::Flush { ino, fh, reply } => {
                assert_eq!(self.handles.get(&fh), Some(&ino));
                // The fixture only accepts writes to SYNC. Close keeps the
                // ordinary weaker flush boundary; it is not another fsync.
                if ino == SYNC && self.fs.flush_open_handle(self.sync_inode).is_err() {
                    reply.error(libc::EIO);
                } else {
                    reply.ok();
                }
            }
            Cleanup::Release { ino, fh, reply } => {
                assert_eq!(self.handles.remove(&fh), Some(ino));
                reply.ok();
            }
            Cleanup::Forget(counts) => {
                for (refs, count) in self.lookups.iter_mut().zip(counts) {
                    *refs = refs
                        .checked_sub(count)
                        .expect("forget does not exceed lookups");
                }
            }
        }
    }

    fn queue_cleanup(&mut self, cleanup: Cleanup) {
        if self.parked.is_some() {
            self.cleanup_events.send((false, cleanup.kind())).unwrap();
            assert!(
                self.cleanup.len() < CLEANUP_LIMIT,
                "receive gate reserves one frame"
            );
            self.cleanup.push_back(cleanup);
        } else {
            self.settle_cleanup(cleanup);
        }
    }

    fn drain_cleanup(&mut self) {
        while let Some(cleanup) = self.cleanup.pop_front() {
            let kind = cleanup.kind();
            self.settle_cleanup(cleanup);
            let _ = self.cleanup_events.send((true, kind));
        }
    }

    fn wait(&mut self, fuse: BorrowedFd<'_>) -> io::Result<()> {
        loop {
            if self.parked.as_ref().is_some_and(|p| p.abort.is_aborted()) {
                self.lane.cancel();
                if let Some(interrupted) = self.interrupted.take() {
                    interrupted.try_send(()).map_err(io::Error::other)?;
                }
            }
            // Stop before receiving another frame, not after its reply
            // is ours. The independent worker wake stays armed at the limit.
            let receive = self.cleanup.len() < CLEANUP_LIMIT;
            if !receive {
                // We can no longer observe a kernel interrupt. Do not select
                // from this attempt, even if its read succeeds. Collection
                // still owns the worker slot and import claim.
                self.lane.cancel();
            }
            if std::mem::take(&mut self.collect_after_receive) {
                self.collect(!receive)?;
                self.drain_cleanup();
                continue;
            }
            let mut fds = [
                PollFd::new(
                    &fuse,
                    if receive {
                        PollFlags::POLLIN
                    } else {
                        PollFlags::empty()
                    },
                ),
                PollFd::new(&self.wake, PollFlags::POLLIN),
            ];
            match poll(&mut fds, -1) {
                Ok(_) => {}
                Err(nix::errno::Errno::EINTR) => continue,
                Err(err) => return Err(io::Error::from_raw_os_error(err as i32)),
            }
            if fds[0].revents().is_some_and(|flags| {
                flags.intersects(PollFlags::POLLERR | PollFlags::POLLHUP | PollFlags::POLLNVAL)
            }) {
                // Let the session observe the disconnected channel even
                // with receive credit exhausted.
                return Ok(());
            }
            let mut request_ready = receive
                && fds[0]
                    .revents()
                    .is_some_and(|flags| flags.contains(PollFlags::POLLIN));
            if fds[1].revents().is_some_and(|flags| !flags.is_empty()) {
                let mut wake = [0];
                self.wake.recv(&mut wake)?;
                if wake == [2] {
                    return Err(io::Error::from_raw_os_error(libc::ECANCELED));
                }
                if wake == [3] {
                    self.deferred_read
                        .as_mut()
                        .expect("deferred read wake")
                        .collect(self.handles.get(&DIRECT) == Some(&DIRECT));
                    continue;
                }
                assert!(
                    self.lane.is_finished(),
                    "worker wakes only after sending its result"
                );
                if self
                    .late_interrupt_cut
                    .as_ref()
                    .is_some_and(|cut| cut.armed.try_recv().is_ok())
                {
                    let cut = self.late_interrupt_cut.take().unwrap();
                    cut.ready.try_send(()).map_err(io::Error::other)?;
                    cut.proceed.recv_timeout(WAIT).map_err(io::Error::other)?;
                    // The client signalled its exact fsync thread after we
                    // had a terminal result. Require real kernel readiness.
                    let mut input = [PollFd::new(&fuse, PollFlags::POLLIN)];
                    poll(&mut input, WAIT.as_millis().try_into().unwrap())?;
                    request_ready = input[0]
                        .revents()
                        .is_some_and(|flags| flags.contains(PollFlags::POLLIN));
                    assert!(
                        request_ready && receive,
                        "interrupt must be readable with receive credit"
                    );
                }
                if !receive || self.parked.as_ref().is_some_and(|p| p.abort.is_aborted()) {
                    if let Some((ready, proceed)) = self.hold_collection.take() {
                        ready.try_send(()).map_err(io::Error::other)?;
                        proceed.recv_timeout(WAIT).map_err(io::Error::other)?;
                    }
                }
                if request_ready && !self.parked.as_ref().is_some_and(|p| p.abort.is_aborted()) {
                    // The ready result gets at most one intervening kernel
                    // frame. On return, observe its abort bit before using
                    // evidence; ordinary input cannot defer collection again.
                    self.collect_after_receive = true;
                    return Ok(());
                }
                self.collect(!receive)?;
                self.drain_cleanup();
            }
            if request_ready {
                return Ok(());
            }
        }
    }
}

impl Filesystem for ReclaimMount {
    fn destroy(&mut self) -> std::result::Result<(), i32> {
        if let Some(mut read) = self.deferred_read.take() {
            read.lane.close();
            if let Some(reply) = read.reply.take() {
                reply.error(libc::EINTR);
            }
        }
        if let Some(pending) = self.parked.take() {
            let _ = self.teardown_started.try_send(());
            // No Pool-owner lock across the join. Keep both the attempt
            // and the import owner alive while the worker is in member I/O.
            self.lane.close();
            let mut fs = self.fs.borrow_mut();
            let refusal = FileSystemError::Unsupported {
                operation: "parked fsync",
                reason: "FUSE session is closing",
            };
            let _ = fs.settle_mounted_commit(pending.attempt, Err(refusal));
            pending.reply.error(libc::EINTR);
        }
        self.drain_cleanup();
        Ok(())
    }

    fn init(&mut self, _: &Request<'_>, config: &mut KernelConfig) -> std::result::Result<(), i32> {
        // Exercise O_TRUNC on OPEN itself, not a separate SETATTR request.
        config
            .add_capabilities(fuser::consts::FUSE_ATOMIC_O_TRUNC)
            .map_err(|_| libc::ENOTSUP)
    }

    fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let ino = match (parent, name.to_str()) {
            (1, Some("sync" | "sync-alias")) => SYNC,
            (1, Some("read")) => DIRECT,
            (1, Some("mapped")) => MAPPED,
            (1, Some("lookup-only")) => LOOKUP_ONLY,
            _ => return reply.error(libc::ENOENT),
        };
        self.lookups[ino as usize] += 1;
        reply.entry(&Duration::ZERO, &attr(ino), 0);
    }

    fn getattr(&mut self, _: &Request<'_>, ino: u64, reply: ReplyAttr) {
        reply.attr(&Duration::ZERO, &attr(ino));
    }

    fn open(&mut self, _: &Request<'_>, ino: u64, flags: i32, reply: ReplyOpen) {
        if self.parked.is_some() || self.read_pending() {
            if flags & libc::O_TRUNC != 0 {
                self.refused_truncate.try_send(ino).unwrap();
            }
            return reply.error(libc::EBUSY);
        }
        if flags & libc::O_TRUNC != 0 {
            return reply.error(libc::EOPNOTSUPP);
        }
        if ino != SYNC && flags & libc::O_ACCMODE != libc::O_RDONLY {
            return reply.error(libc::EACCES);
        }
        let fh = if ino == DIRECT {
            DIRECT // The fixture publishes exactly this one disjoint view.
        } else {
            self.next_fh += 1;
            self.next_fh
        };
        assert!(self.handles.insert(fh, ino).is_none());
        // The extra mapping is never faulted. It delays RELEASE past close.
        let open_flags = if ino == MAPPED {
            0
        } else {
            fuser::consts::FOPEN_DIRECT_IO
        };
        reply.opened(fh, open_flags);
    }

    fn flush(&mut self, _: &Request<'_>, ino: u64, fh: u64, _: u64, reply: ReplyEmpty) {
        self.queue_cleanup(Cleanup::Flush { ino, fh, reply });
    }

    fn release(
        &mut self,
        _: &Request<'_>,
        ino: u64,
        fh: u64,
        _: i32,
        _: Option<u64>,
        _: bool,
        reply: ReplyEmpty,
    ) {
        self.queue_cleanup(Cleanup::Release { ino, fh, reply });
    }

    fn forget(&mut self, _: &Request<'_>, ino: u64, nlookup: u64) {
        let mut counts = [0; LOOKUP_SLOTS];
        counts[ino as usize] = nlookup;
        self.queue_cleanup(Cleanup::Forget(counts));
    }

    fn batch_forget(&mut self, _: &Request<'_>, nodes: &[fuser::fuse_forget_one]) {
        // Every lookup in this fixture is for a fixed inode. Fold the
        // whole kernel frame into one slot without losing any references.
        let mut counts = [0u64; LOOKUP_SLOTS];
        for node in nodes {
            let count = &mut counts[node.nodeid as usize];
            *count = count
                .checked_add(node.nlookup)
                .expect("bounded lookup count");
        }
        self.queue_cleanup(Cleanup::Forget(counts));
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
        if ino != DIRECT || fh != DIRECT || self.handles.get(&fh) != Some(&ino) || offset < 0 {
            return reply.error(libc::EBADF);
        }
        if self.parked.is_some() || self.read_pending() {
            if let Some(read) = self.deferred_read.as_mut() {
                if size as usize != SPAN || read.reply.is_some() {
                    return reply.error(libc::EAGAIN);
                }
                let fs = self.fs.clone();
                let import = Arc::clone(&self.import);
                let inode = self.read_inode;
                if !read.lane.start(
                    || self.budget.try_reserve(1),
                    move |_| {
                        let custody = import.retain_member_io().map_err(|error| {
                            FileSystemError::Store(tidefs_local_object_store::StoreError::Io {
                                operation: "retain member for parked direct read",
                                path: std::path::PathBuf::new(),
                                source: io::Error::other(error.to_string()),
                            })
                        })?;
                        let bytes = fs.read_open_range(inode, fh, 1, offset as u64, size as usize);
                        Ok(ReadResult { bytes, custody })
                    },
                ) {
                    return reply.error(libc::EAGAIN);
                }
                read.reply = Some(reply);
                return;
            }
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
        if ino != SYNC
            || self.handles.get(&fh) != Some(&ino)
            || datasync
            || self.parked.is_some()
            || self.read_pending()
        {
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
        let mut credit = self.exact_read_credit.as_ref().map_or(
            ReplacementReadCredit {
                reads: 16,
                bytes: 32 << 10,
            },
            |exact| exact.credit,
        );
        let short = self
            .exact_read_credit
            .as_ref()
            .filter(|exact| exact.one_short.try_recv().is_ok());
        if short.is_some() {
            credit.bytes -= 1;
        }
        let reads_before = fs.store.pool().stats().total_read_ops;
        let wave =
            prepare_bounded_pages(&fs.store, fs.object_keyspace(), &mut credit, 2, 4096).unwrap();
        if let Some(exact) = short {
            assert!(wave.is_none());
            assert_eq!(
                fs.store.pool().stats().total_read_ops - reads_before,
                exact.index_cost.reads
            );
            assert_eq!(
                credit.bytes,
                exact.credit.bytes - 1 - exact.index_cost.bytes
            );
            let refusal = FileSystemError::Store(tidefs_local_object_store::StoreError::Io {
                operation: "admit parked reclaim reads",
                path: fs.store.pool().raw_primary_store().root().to_path_buf(),
                source: io::Error::from_raw_os_error(libc::EAGAIN),
            });
            let refusal = fs.settle_mounted_commit(attempt, Err(refusal)).unwrap_err();
            self.settled.try_send(Err(refusal)).unwrap();
            return reply.error(libc::EAGAIN);
        }
        if self.exact_read_credit.is_some() {
            assert_eq!(credit, ReplacementReadCredit::default());
        }
        let wave = wave.expect("the mounted fixture funds its full page check");
        let source = fs.store.pool().replacement_read_source().unwrap().unwrap();
        drop(guard);
        let id = Arc::new(());
        let work_id = Arc::clone(&id);
        let member_io = self.import.retain_member_io().unwrap();
        assert!(self.lane.start_with_member_io(
            || self.budget.try_reserve(1),
            Some(member_io),
            move |cancelled| {
                Ok(WorkResult(
                    work_id,
                    wave.finish(&source, || {
                        cancelled.load(std::sync::atomic::Ordering::Acquire)
                    }),
                ))
            },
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
        if self.parked.is_some() || self.read_pending() {
            return reply.error(libc::EBUSY);
        }
        if ino != SYNC
            || self.handles.get(&fh) != Some(&ino)
            || offset != 0
            || bytes.len() != NEW.len()
        {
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
    mounted_checked_reclaim_page(false, ParkedExit::Saturated);
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and hold-reclaim-page.so"]
fn mounted_checked_reclaim_page_discards_provisional_inode_cache() {
    mounted_checked_reclaim_page(true, ParkedExit::Interrupt);
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and hold-reclaim-page.so"]
fn mounted_reclaim_shutdown_drains_before_releasing_custody() {
    mounted_checked_reclaim_page(false, ParkedExit::Shutdown);
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and hold-reclaim-page.so"]
fn mounted_reclaim_observes_ready_interrupt_before_selection() {
    mounted_checked_reclaim_page(false, ParkedExit::LateInterrupt);
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and hold-reclaim-page.so"]
fn mounted_reclaim_credit_exact_fit_and_one_byte_short() {
    mounted_checked_reclaim_page(
        false,
        ParkedExit::ReadCredit {
            retained_snapshot: false,
        },
    );
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and hold-reclaim-page.so"]
fn mounted_reclaim_credit_exact_fit_with_retained_snapshot() {
    mounted_checked_reclaim_page(
        false,
        ParkedExit::ReadCredit {
            retained_snapshot: true,
        },
    );
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and hold-reclaim-page.so"]
fn mounted_reclaim_inline_read_delays_ready_sync() {
    mounted_checked_reclaim_page(false, ParkedExit::InlineRead);
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and hold-reclaim-page.so"]
fn mounted_reclaim_collects_while_deferred_read_is_held() {
    mounted_checked_reclaim_page(false, ParkedExit::DeferredRead);
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and hold-reclaim-page.so"]
fn mounted_reclaim_selects_with_a_disjoint_read_pin() {
    mounted_checked_reclaim_page(false, ParkedExit::SelectWithRead);
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and hold-reclaim-page.so"]
fn mounted_reclaim_traces_live_pin_sync_tail() {
    mounted_checked_reclaim_page(
        false,
        ParkedExit::TraceTail {
            changed_quota: false,
        },
    );
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and hold-reclaim-page.so"]
fn mounted_reclaim_traces_live_pin_sync_tail_with_changed_quota() {
    mounted_checked_reclaim_page(
        false,
        ParkedExit::TraceTail {
            changed_quota: true,
        },
    );
}

#[test]
#[ignore = "requires /dev/fuse, a private mount namespace, and hold-reclaim-page.so"]
fn mounted_reclaim_recovers_selected_file_before_quota_tail() {
    const CHILD: &str = "TIDEFS_TEST_RECLAIM_QUOTA_CUT_CHILD";
    if std::env::var_os(CHILD).is_some() {
        mounted_checked_reclaim_page(false, ParkedExit::CutBeforeQuotaTail);
        panic!("the owner did not exit at the selected checkpoint");
    }

    let area = std::path::PathBuf::from(std::env::var_os("TIDEFS_TEST_RECLAIM_HOLD").unwrap());
    assert!(area.is_absolute() && area.read_dir().unwrap().next().is_none());
    assert_ne!(
        std::fs::read_link("/proc/self/ns/mnt").unwrap(),
        std::fs::read_link("/proc/1/ns/mnt").unwrap()
    );
    let mount = area.join("mount");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "persistence::mounted_reclaim_test::mounted_reclaim_recovers_selected_file_before_quota_tail",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .spawn()
        .unwrap();
    // The test process also runs the FUSE clients. Their kernel requests
    // can keep it alive after the owner has exited. Disconnect only this
    // private mount before reaping it.
    let deadline = Instant::now() + WAIT;
    let marker = area.join("selected-before-tail");
    while !marker.is_file() && Instant::now() < deadline {
        assert!(
            child.try_wait().unwrap().is_none(),
            "owner exited before selection"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let source = std::process::Command::new("findmnt")
        .args(["-nr", "-o", "MAJ:MIN,FSTYPE", "--mountpoint"])
        .arg(&mount)
        .output()
        .unwrap();
    if source.status.success() {
        let fields = std::str::from_utf8(&source.stdout).unwrap().trim();
        let (device, kind) = fields.split_once(' ').unwrap();
        assert_eq!(kind, "fuse");
        let minor: u32 = device.strip_prefix("0:").unwrap().parse().unwrap();
        std::fs::write(format!("/sys/fs/fuse/connections/{minor}/abort"), b"1").unwrap();
    }
    if !marker.is_file() {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    let unmount = std::process::Command::new("umount")
        .arg(&mount)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(BEFORE_QUOTA_TAIL_EXIT));
    assert!(unmount.success());
    assert!(area.join("held-direct").is_file());
    assert!(!area.join("release-direct").exists());
    assert!(!area.join("tail-begin").exists());
    let selected = std::fs::read_to_string(marker).unwrap();
    let locks = area.join("locks");
    let members = [area.join("member.img")];
    let options = StoreOptions::default();
    for (policy, view) in [
        (RecoveryPolicy::ReadOnly, AdmittedPoolOpen::ReadOnly),
        (RecoveryPolicy::default(), AdmittedPoolOpen::Writable),
    ] {
        let mut import = pool_import_owned_for_filesystem_mount(
            &members,
            &locks,
            policy == RecoveryPolicy::ReadOnly,
            None,
        )
        .unwrap();
        let pool = import.open_mounted_pool(&area, &options, view).unwrap();
        let mut fs = LocalFileSystem::open_mounted_on_pool(
            pool,
            "root",
            options.clone(),
            Default::default(),
            RootAuthenticationKey::demo_key(),
            policy,
        )
        .unwrap();
        fs.stop_background_scheduler();
        assert_eq!(
            format!("{:?}", fs.selected_committed_root_summary().unwrap()),
            selected
        );
        assert_eq!(fs.read_file("/sync").unwrap(), NEW);
        assert_eq!(fs.read_file("/sync-alias").unwrap(), NEW);
        assert_eq!(
            fs.read_file("/read").unwrap(),
            (0..SPAN * 2)
                .map(|i| (i / SPAN) as u8 ^ (i % 251) as u8)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            fs.filesystem
                .state
                .quota_table
                .get(crate::ROOT_INODE_ID)
                .unwrap()
                .config,
            quota_cut_predecessor()
        );
        fs.close_selected_filesystem(false).unwrap();
        drop(fs);
        import.export().unwrap();
    }
    eprintln!("pre-tail owner exit recovered the selected overwrite with predecessor quota");
}

fn quota_cut_predecessor() -> crate::quota::QuotaConfig {
    crate::quota::QuotaConfig {
        hard_limit_bytes: 16 << 20,
        ..Default::default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParkedExit {
    Saturated,
    ReadCredit { retained_snapshot: bool },
    LateInterrupt,
    InlineRead,
    DeferredRead,
    SelectWithRead,
    TraceTail { changed_quota: bool },
    CutBeforeQuotaTail,
    Interrupt,
    Shutdown,
}

fn mounted_checked_reclaim_page(with_intent: bool, exit: ParkedExit) {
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
    let pool_uuid = initial.pool_runtime().pool().pool_guid();
    initial.close_mounted().unwrap();
    drop(initial);
    pool_export(devices, &locks, pool_uuid, false).unwrap();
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
    let mut import = pool_import_owned_for_filesystem_mount(devices, &locks, false, None).unwrap();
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
            matches!(pool_export(devices, &locks, pool_uuid, false), Err(ImportError::AlreadyImported { pool_uuid: id }) if id == pool_uuid)
        );
        assert!(
            matches!(pool_import_owned_for_filesystem_mount(devices, &locks, true, None), Err(ImportError::AlreadyImported { pool_uuid: id }) if id == pool_uuid)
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
    assert_eq!(
        fs.link_file("/sync", "/sync-alias").unwrap().inode_id,
        sync_inode
    );
    fs.create_file("/mapped", 0o640).unwrap();
    fs.write_file("/mapped", 0, &OLD).unwrap();
    fs.create_file("/lookup-only", 0o640).unwrap();
    if exit == ParkedExit::CutBeforeQuotaTail {
        fs.filesystem
            .state
            .quota_table
            .set_quota(crate::ROOT_INODE_ID, quota_cut_predecessor());
    }
    let intent = with_intent.then(|| {
        let inode = fs.create_file("/intent", 0o640).unwrap().inode_id;
        fs.write_file("/intent", 0, INTENT_OLD).unwrap();
        inode
    });
    fs.sync_all().unwrap();
    let retained = matches!(
        exit,
        ParkedExit::ReadCredit {
            retained_snapshot: true
        }
    )
    .then(|| fs.create_snapshot("retained").unwrap());
    fs.set_auto_commit(false).unwrap();
    fs.enable_idle_reclaim();
    let keyspace = fs.object_keyspace();
    let trace_tail = match exit {
        ParkedExit::TraceTail { changed_quota } => Some(changed_quota),
        ParkedExit::CutBeforeQuotaTail => Some(true),
        _ => None,
    };
    let select_with_read = exit == ParkedExit::SelectWithRead || trace_tail.is_some();
    let off_receiver = exit == ParkedExit::DeferredRead || select_with_read;
    let quota_limit = crate::quota::QuotaConfig {
        hard_limit_bytes: 8 << 20,
        ..Default::default()
    };
    if trace_tail == Some(true) {
        // Force a real legacy tail write, not a synthetic member append.
        fs.filesystem
            .state
            .quota_table
            .set_quota(crate::ROOT_INODE_ID, quota_limit);
    }
    let read_manifest = (exit == ParkedExit::InlineRead || off_receiver).then(|| {
        let inode = fs.stat("/read").unwrap();
        let key = keyspace.scope(content_object_key_for_version(
            read_inode,
            inode.data_version,
        ));
        fs.store
            .pool()
            .raw_primary_store()
            .location_of(key)
            .unwrap()
            .record_offset
    });
    let read_keys = select_with_read.then(|| {
        let inode = fs.stat("/read").unwrap();
        let key = keyspace.scope(content_object_key_for_version(
            read_inode,
            inode.data_version,
        ));
        let (bytes, _) = fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, key)
            .unwrap()
            .unwrap();
        let ContentLayout::Chunked(manifest) = decode_content_layout(&bytes).unwrap() else {
            panic!("the held read must have an exact chunked layout");
        };
        let mut keys = vec![key];
        keys.extend(
            manifest
                .chunks
                .iter()
                .filter(|row| !row.is_hole())
                .map(|row| {
                    keyspace.scope(content_chunk_object_key_for_version(
                        read_inode,
                        row.data_version,
                        row.chunk_index,
                    ))
                }),
        );
        assert!(keys.len() > 1);
        keys
    });
    let read_births = |pool: &Pool| {
        read_keys.as_ref().map(|keys| {
            keys.iter()
                .map(|key| {
                    pool.raw_receipt_identity(DeviceIoClass::Data, *key)
                        .unwrap()
                })
                .collect::<Vec<_>>()
        })
    };
    let mut queue = BPlusTreeReclaimQueue::new();
    queue.insert(entry(1));
    if exit == ParkedExit::Interrupt {
        queue.insert(entry(2));
    }
    let selected = reclaim_persistence::pending_checkpoint(&fs.store, keyspace, &queue)
        .unwrap()
        .unwrap();
    selected.persist(&mut fs.store, keyspace).unwrap();
    *fs.filesystem.reclaim_queue.lock().unwrap() = queue;
    let reclaim_persistence::PendingQueue::Paged { index, pages } = selected else {
        unreachable!()
    };
    assert_eq!(
        pages.len(),
        if exit == ParkedExit::Interrupt { 2 } else { 1 }
    );
    let page = fs
        .store
        .pool()
        .raw_primary_store()
        .location_of(pages[0].0)
        .unwrap();
    let (arm_one_short, one_short) = mpsc::sync_channel(1);
    let exact_read_credit = matches!(exit, ParkedExit::ReadCredit { .. }).then(|| {
        let (key, _) = fs
            .store
            .filesystem_reclaim_index_reference(keyspace.dataset_id())
            .unwrap();
        let quote = |key, len| {
            fs.store
                .pool()
                .quote_raw_dependency_read(key, len)
                .unwrap()
                .credit()
        };
        let index_cost = quote(key, index.len() as u64);
        let credit = pages.iter().fold(index_cost, |sum, (key, bytes)| {
            let cost = quote(*key, bytes.len() as u64);
            ReplacementReadCredit {
                reads: sum.reads + cost.reads,
                bytes: sum.bytes + cost.bytes,
            }
        });
        eprintln!(
            "exact reclaim credit: {} reads, {} bytes; retained snapshot: {}",
            credit.reads,
            credit.bytes,
            retained.is_some()
        );
        ExactReadCredit {
            credit,
            index_cost,
            one_short,
        }
    });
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
    let slots = if off_receiver { 2 } else { 1 };
    let budget = WorkerBudget::new(Some(slots));
    let mut fs = SharedPoolDatasetOwner::new(fs);
    if off_receiver {
        fs.worker_budget = budget.clone();
    }
    fs.publish_open_read(read_inode, DIRECT, 1);
    assert_eq!(
        fs.read_open_range(read_inode, DIRECT, 1, 0, SPAN)
            .unwrap()
            .unwrap(),
        data[..SPAN]
    );

    let (wake, notify) = UnixDatagram::pair().unwrap();
    let stop = notify.try_clone().unwrap();
    let deferred_read = off_receiver.then(|| {
        let notify = notify.try_clone().unwrap();
        DeferredRead {
            lane: PreparationLane::new_notifying(move || {
                let _ = notify.send(&[3]);
            })
            .unwrap(),
            reply: None,
        }
    });
    let (arm_delivery, armed_delivery) = mpsc::sync_channel(1);
    let (report_delivery, readback_delivered) = mpsc::sync_channel(1);
    let lane = PreparationLane::new_notifying(move || {
        let _ = notify.send(&[1]);
        if armed_delivery.try_recv().is_ok() {
            report_delivery.try_send(()).unwrap();
        }
    })
    .unwrap();
    let import = Arc::new(import);
    let (delivered, ready) = mpsc::sync_channel(1);
    let (collect, proceed) = mpsc::sync_channel(1);
    let (settled, selected) = mpsc::sync_channel(1);
    let (interrupted, intrusion) = mpsc::sync_channel(1);
    let (cleanup_events, events) = mpsc::channel();
    let (refused_truncate, refused) = mpsc::sync_channel(1);
    let (teardown_started, teardown) = mpsc::sync_channel(1);
    let (arm_late_interrupt, armed) = mpsc::sync_channel(1);
    let (late_ready, late_result) = mpsc::sync_channel(1);
    let (allow_receive, late_proceed) = mpsc::sync_channel(1);
    let fixture = ReclaimMount {
        fs: fs.clone(),
        read_inode,
        sync_inode,
        parked: None,
        wake,
        import: Arc::clone(&import),
        budget: budget.clone(),
        lane,
        deferred_read,
        trial_selection_with_read: select_with_read,
        tail_trace: trace_tail.map(|changed_quota| (area.clone(), changed_quota)),
        cut_before_quota_tail: exit == ParkedExit::CutBeforeQuotaTail,
        exact_read_credit,
        hold_collection: Some((delivered, proceed)),
        late_interrupt_cut: (exit == ParkedExit::LateInterrupt).then_some(LateInterruptCut {
            armed,
            ready: late_ready,
            proceed: late_proceed,
        }),
        collect_after_receive: false,
        settled,
        interrupted: Some(interrupted),
        next_fh: LOOKUP_ONLY,
        handles: BTreeMap::new(),
        lookups: [0; LOOKUP_SLOTS],
        cleanup: VecDeque::with_capacity(CLEANUP_LIMIT),
        cleanup_events,
        refused_truncate,
        teardown_started,
    };
    let mut session = fuser::Session::new(fixture, &mount, &[]).unwrap();
    let notifier = session.notifier();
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

    if matches!(exit, ParkedExit::ReadCredit { .. }) {
        let frontier = fs.borrow().store.pool().raw_member_next_records();
        arm_one_short.send(()).unwrap();
        assert_eq!(
            nix::unistd::fsync(sync.as_raw_fd()),
            Err(nix::errno::Errno::EAGAIN)
        );
        assert!(
            matches!(selected.recv_timeout(WAIT).unwrap(), Err(FileSystemError::Store(tidefs_local_object_store::StoreError::Io { source, .. })) if source.raw_os_error() == Some(libc::EAGAIN))
        );
        assert!(budget.try_reserve(usize::from(slots)).is_some());
        assert_custody(false);
        let fs = fs.borrow();
        assert_eq!(fs.store.pool().raw_canonical_selection(), Some(before));
        assert_eq!(fs.store.pool().raw_member_next_records(), frontier);
        assert_eq!(
            fs.filesystem.reclaim_queue.lock().unwrap().entries(),
            held_queue
        );
        assert!(fs.inode_has_pending_sync_work(sync_inode));
        assert!(!fs.mutation_requires_reopen());
        eprintln!(
            "one-byte-short fsync only read the index; predecessor and dirty overwrite retained"
        );
    }

    let alias = std::fs::OpenOptions::new()
        .write(true)
        .open(mount.join("sync-alias"))
        .unwrap();
    let extra_close = alias.try_clone().unwrap();
    // Python's mmap object duplicates the fd, adding a second FLUSH
    // before RELEASE. The native mapping retains only the kernel view.
    let mut mapped = std::process::Command::new("python3")
        .args([
            "-c",
            r#"
import ctypes as c
import sys
libc = c.CDLL(None, use_errno=True)
libc.mmap.argtypes = [c.c_void_p, c.c_size_t, c.c_int, c.c_int, c.c_int, c.c_long]
libc.mmap.restype = c.c_void_p
libc.munmap.argtypes = [c.c_void_p, c.c_size_t]
with open(sys.argv[1], 'rb') as f:
    page = libc.mmap(None, 4096, 1, 2, f.fileno(), 0)
    assert page != c.c_void_p(-1).value, c.get_errno()
print('mapped', flush=True)
assert sys.stdin.buffer.read(1) == b'x'
assert libc.munmap(page, 4096) == 0, c.get_errno()
"#,
        ])
        .arg(mount.join("mapped"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut mapped_ready = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(mapped.stdout.take().unwrap()),
        &mut mapped_ready,
    )
    .unwrap();
    assert_eq!(mapped_ready, "mapped\n");
    std::fs::metadata(mount.join("lookup-only")).unwrap();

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
    if exit == ParkedExit::Interrupt {
        pthread_kill(sync_task.as_pthread_t(), Signal::SIGUSR1).unwrap();
        intrusion
            .recv_timeout(WAIT)
            .expect("FUSE owner received the kernel interrupt before release");
    }
    assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(matches!(
        selected.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    // Admission remains closed until collection, even after an interrupt.
    let rejected = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(mount.join("sync-alias"));
    assert_eq!(rejected.unwrap_err().raw_os_error(), Some(libc::EBUSY));
    assert_eq!(refused.recv_timeout(WAIT).unwrap(), SYNC);
    let (close_done, closed) = mpsc::sync_channel(1);
    let close_task = thread::spawn(move || {
        close_done
            .send(nix::unistd::close(alias.into_raw_fd()))
            .unwrap();
    });
    mapped.stdin.take().unwrap().write_all(b"x").unwrap();
    // The final mapped reference can make the child wait for RELEASE.
    // Observe the request, not the child's exit, while collection is held.
    notifier.inval_entry(1, OsStr::new("lookup-only")).unwrap();
    // The notifier owns a clone of /dev/fuse. Do not let the test keep
    // the kernel connection alive after the session has stopped receiving.
    drop(notifier);
    let mut pending = Vec::new();
    while ![
        CleanupKind::Flush,
        CleanupKind::Release,
        CleanupKind::Forget,
    ]
    .iter()
    .all(|kind| pending.contains(kind))
    {
        let Ok((applied, kind)) = events.recv_timeout(WAIT) else {
            break;
        };
        assert!(!applied);
        pending.push(kind);
    }
    assert_eq!(pending.len(), CLEANUP_LIMIT, "fill the cleanup queue");
    if exit == ParkedExit::Shutdown {
        stop.send(&[2]).unwrap();
        teardown.recv_timeout(WAIT).unwrap();
        assert!(budget.try_reserve(usize::from(slots)).is_none());
        assert_custody(true);
        assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
        std::fs::write(area.join("release"), b"release").unwrap();
        let error = owner.join().unwrap().unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ECANCELED));
        assert_eq!(
            reply
                .recv_timeout(WAIT)
                .unwrap()
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EINTR)
        );
        sync_task.join().unwrap();
        for kind in pending {
            assert_eq!(events.recv_timeout(WAIT).unwrap(), (true, kind));
        }
        assert!(budget.try_reserve(usize::from(slots)).is_some());
        assert_custody(false);
        // The outstanding client descriptors can keep the mount busy
        // even after the session has stopped receiving requests.
        closed.recv_timeout(WAIT).unwrap().unwrap();
        close_task.join().unwrap();
        assert!(mapped.wait().unwrap().success());
        if std::fs::read_to_string("/proc/self/mountinfo")
            .unwrap()
            .lines()
            .any(|line| line.split_whitespace().nth(4) == mount.to_str())
        {
            assert!(std::process::Command::new("umount")
                .arg("-l")
                .arg(&mount)
                .status()
                .unwrap()
                .success());
        }
        drop((reader, sync, extra_close));
        let mut fs = fs.into_inner();
        assert_eq!(fs.store.pool().raw_canonical_selection(), Some(before));
        assert_eq!(fs.store.pool().stats().total_write_ops, writes);
        assert!(fs.inode_has_pending_sync_work(sync_inode));
        // Verify recovery of the predecessor, not a second implicit commit.
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        fs.close_selected_filesystem(false).unwrap();
        drop(fs);
        Arc::try_unwrap(import).unwrap().export().unwrap();
        assert!(!record.exists());
        let mut imported = pool_import_owned_for_filesystem_mount(devices, &locks, true, None).unwrap();
        let cold = open(&mut imported, RecoveryPolicy::ReadOnly);
        assert_eq!(cold.store.pool().raw_canonical_selection(), Some(before));
        assert_eq!(cold.read_file("/sync").unwrap(), OLD);
        assert_eq!(cold.read_file("/sync-alias").unwrap(), OLD);
        drop(cold);
        imported.export().unwrap();
        eprintln!("shutdown joined the held worker, drained three cleanup frames and exported the predecessor");
        return;
    }
    let (extra_done, extra_closed) = mpsc::sync_channel(1);
    let extra_task = thread::spawn(move || {
        extra_done
            .send(nix::unistd::close(extra_close.into_raw_fd()))
            .unwrap();
    });
    assert!(matches!(
        extra_closed.recv_timeout(Duration::from_millis(25)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(matches!(closed.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(budget.try_reserve(usize::from(slots)).is_none());
    assert_custody(true);
    let saturated = matches!(
        exit,
        ParkedExit::Saturated
            | ParkedExit::LateInterrupt
            | ParkedExit::InlineRead
            | ParkedExit::DeferredRead
            | ParkedExit::SelectWithRead
            | ParkedExit::TraceTail { .. }
            | ParkedExit::CutBeforeQuotaTail
            | ParkedExit::ReadCredit { .. }
    );
    let expected_errno = if saturated {
        pthread_kill(sync_task.as_pthread_t(), Signal::SIGUSR1).unwrap();
        assert!(matches!(
            intrusion.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        libc::EAGAIN
    } else {
        libc::EINTR
    };
    let before_release = fs.borrow().store.pool().stats().total_read_ops;
    std::fs::write(area.join("release"), b"release").unwrap();
    ready
        .recv_timeout(WAIT)
        .expect("cancelled result ready before owner collection");
    if exit == ParkedExit::Interrupt {
        // The first receipt was read before the shim held the page. Only
        // its body and closing receipt may complete after release.
        assert_eq!(
            fs.borrow().store.pool().stats().total_read_ops - before_release,
            2
        );
        eprintln!(
            "cancelled reclaim drained its held page and receipt without issuing the second page"
        );
    }
    assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(budget.try_reserve(usize::from(slots)).is_none());
    assert_custody(true);
    if saturated {
        assert!(matches!(
            intrusion.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }
    collect.try_send(()).unwrap();
    assert_eq!(
        reply
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap_err()
            .raw_os_error(),
        Some(expected_errno)
    );
    for &kind in &pending {
        assert_eq!(events.recv_timeout(WAIT).unwrap(), (true, kind));
    }
    closed.recv_timeout(WAIT).unwrap().unwrap();
    close_task.join().unwrap();
    extra_closed.recv_timeout(WAIT).unwrap().unwrap();
    extra_task.join().unwrap();
    assert!(mapped.wait().unwrap().success());
    for kind in [
        CleanupKind::Flush,
        CleanupKind::Release,
        CleanupKind::Forget,
    ] {
        assert!(
            pending.contains(&kind),
            "missing parked {kind:?}; received {pending:?}"
        );
    }
    eprintln!(
        "same-inode O_TRUNC refused; three cleanup slots drained and the extra close completed"
    );
    sync_task.join().unwrap();
    assert!(
        matches!(selected.recv_timeout(WAIT).unwrap(), Err(FileSystemError::Store(tidefs_local_object_store::StoreError::Io { source, .. })) if source.raw_os_error() == Some(expected_errno))
    );
    if saturated {
        eprintln!("receive saturation returned EAGAIN without observing the client interrupt");
    }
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
    assert!(budget.try_reserve(usize::from(slots)).is_some());
    assert_custody(false);
    eprintln!("import record stayed locked while the cancelled read was running and ready; collection released worker credit and member custody");

    if exit == ParkedExit::LateInterrupt {
        // Unlike saturation, this attempt has no pending cleanup. Let the
        // worker finish on healthy media before signalling the client.
        arm_late_interrupt.send(()).unwrap();
        let (sync_task, reply) = start_sync();
        late_result.recv_timeout(WAIT).unwrap();
        assert_custody(true);
        assert!(budget.try_reserve(usize::from(slots)).is_none());
        assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
        pthread_kill(sync_task.as_pthread_t(), Signal::SIGUSR1).unwrap();
        allow_receive.send(()).unwrap();
        intrusion.recv_timeout(WAIT).unwrap();
        assert_eq!(
            reply
                .recv_timeout(WAIT)
                .unwrap()
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EINTR)
        );
        sync_task.join().unwrap();
        assert!(selected
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("Interrupted system call"));
        assert_eq!(
            fs.borrow().store.pool().raw_canonical_selection(),
            Some(before)
        );
        assert_eq!(fs.borrow().store.pool().stats().total_write_ops, writes);
        assert!(fs.borrow().inode_has_pending_sync_work(sync_inode));
        assert_custody(false);
        eprintln!("readable FUSE interrupt beat the ready worker result without selection");
    }

    // Retry through the same file descriptor, without another write. The
    // accepted overwrite was materialized before the failed page check.
    if let Some(record_offset) = read_manifest {
        // Settlement used the generic mutable guard, which withdraws all
        // open views. Issue a new view of the same clean open binding.
        fs.publish_open_read(read_inode, DIRECT, 1);
        assert_eq!(
            fs.read_open_range(read_inode, DIRECT, 1, SPAN as u64, SPAN)
                .unwrap()
                .unwrap(),
            data[SPAN..]
        );
        std::fs::remove_file(area.join("held")).unwrap();
        std::fs::remove_file(area.join("release")).unwrap();
        std::fs::write(area.join("armed"), format!("{}\n", page.record_offset)).unwrap();
        std::fs::write(area.join("armed-direct"), format!("{record_offset}\n")).unwrap();
        arm_delivery.send(()).unwrap();
    }
    let (sync_task, reply) = start_sync();
    let mut selected_with_read = None;
    if read_manifest.is_some() {
        let deadline = Instant::now() + WAIT;
        while !area.join("held").exists() {
            assert!(
                Instant::now() < deadline,
                "retry did not reach the reclaim page"
            );
            thread::sleep(Duration::from_millis(5));
        }
        let duplicate = reader.try_clone().unwrap();
        thread::scope(|scope| {
            let (done, direct_result) = mpsc::sync_channel(1);
            let reader = &mut reader;
            let read_task = scope.spawn(move || {
                let mut bytes = vec![0; SPAN];
                done.send(reader.read_exact(&mut bytes).map(|()| bytes))
                    .unwrap();
            });
            let deadline = Instant::now() + WAIT;
            while !area.join("held-direct").exists() {
                let early = direct_result.try_recv();
                if Instant::now() >= deadline || !matches!(early, Err(mpsc::TryRecvError::Empty)) {
                    std::fs::write(area.join("release"), b"release").unwrap();
                    std::fs::write(area.join("release-direct"), b"release").unwrap();
                    panic!(
                        "inline read did not reach its manifest: {:?}",
                        early.map(|result| result.map(|bytes| bytes.len()))
                    );
                }
                thread::sleep(Duration::from_millis(5));
            }
            if off_receiver {
                assert!(budget.try_reserve(1).is_none());
                let (done, duplicate_reply) = mpsc::sync_channel(1);
                // Keep the descriptor open: closing a clone can issue a
                // FLUSH which this fixture defers behind the parked sync.
                let duplicate = &duplicate;
                let duplicate_task = scope.spawn(move || {
                    let mut bytes = vec![0; SPAN];
                    done.send(duplicate.read_exact_at(&mut bytes, SPAN as u64))
                        .unwrap();
                });
                assert_eq!(
                    duplicate_reply
                        .recv_timeout(WAIT)
                        .unwrap()
                        .unwrap_err()
                        .raw_os_error(),
                    Some(libc::EAGAIN)
                );
                duplicate_task.join().unwrap();
            }
            let (frontier, births) = {
                let owner = fs.borrow();
                let pool = owner.store.pool();
                (pool.raw_member_next_records(), read_births(pool))
            };
            // Notification follows terminal delivery, not merely I/O completion.
            std::fs::write(area.join("release"), b"release").unwrap();
            readback_delivered
                .recv_timeout(WAIT)
                .expect("reclaim result delivered during direct read");
            assert!(matches!(
                direct_result.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            if select_with_read {
                reply
                    .recv_timeout(WAIT)
                    .expect("fsync must finish before releasing the read")
                    .unwrap();
                selected_with_read = Some(selected.recv_timeout(WAIT).unwrap().unwrap());
                assert!(budget.try_reserve(1).is_some());
                let owner = fs.borrow();
                let pool = owner.store.pool();
                assert!(pool.raw_singleton_read_pins_active());
                assert_ne!(pool.raw_canonical_selection(), Some(before));
                assert_ne!(pool.raw_member_next_records(), frontier);
                assert_eq!(read_births(pool), births);
                assert!(!owner.inode_has_pending_sync_work(sync_inode));
                eprintln!("fsync selected while the disjoint read stayed pinned; manifest and chunk births unchanged");
            } else if off_receiver {
                assert_eq!(
                    reply
                        .recv_timeout(WAIT)
                        .unwrap()
                        .unwrap_err()
                        .raw_os_error(),
                    Some(libc::EAGAIN)
                );
                assert!(
                    matches!(selected.recv_timeout(WAIT).unwrap(), Err(FileSystemError::Store(tidefs_local_object_store::StoreError::Io { source, .. })) if source.raw_os_error() == Some(libc::EAGAIN))
                );
                assert!(budget.try_reserve(1).is_some());
                let owner = fs.borrow();
                assert_eq!(owner.store.pool().raw_member_next_records(), frontier);
                assert!(owner.inode_has_pending_sync_work(sync_inode));
                assert!(!owner.mutation_requires_reopen());
            } else {
                assert!(matches!(
                    selected.try_recv(),
                    Err(mpsc::TryRecvError::Empty)
                ));
                assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
            }
            assert!(budget.try_reserve(usize::from(slots)).is_none());
            assert_custody(true);
            if !select_with_read {
                assert_eq!(
                    fs.borrow().store.pool().raw_canonical_selection(),
                    Some(before)
                );
            }
            std::fs::write(area.join("release-direct"), b"release").unwrap();
            assert_eq!(
                direct_result.recv_timeout(WAIT).unwrap().unwrap(),
                data[SPAN..]
            );
            read_task.join().unwrap();
            if exit == ParkedExit::DeferredRead {
                eprintln!("collected ready sync with EAGAIN while the direct read retained its slot and import claim");
            } else if exit == ParkedExit::InlineRead {
                eprintln!(
                    "ready reclaim result waited until the inline read left the FUSE receive loop"
                );
            }
        });
    }
    let root = if let Some(root) = selected_with_read {
        sync_task.join().unwrap();
        assert!(budget.try_reserve(usize::from(slots)).is_some());
        assert_custody(false);
        root
    } else {
        let (sync_task, reply) = if exit == ParkedExit::DeferredRead {
            sync_task.join().unwrap();
            assert!(budget.try_reserve(usize::from(slots)).is_some());
            assert_custody(false);
            start_sync()
        } else {
            (sync_task, reply)
        };
        reply.recv_timeout(WAIT).unwrap().unwrap();
        let root = selected.recv_timeout(WAIT).unwrap().unwrap();
        sync_task.join().unwrap();
        root
    };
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
            None,
        )
        .unwrap();
        let mut cold = open(&mut cold_import, policy);
        assert_eq!(cold.selected_committed_root_summary().unwrap(), root);
        assert_eq!(&cold.read_file("/read").unwrap(), &data);
        assert_eq!(cold.read_file("/sync").unwrap(), NEW);
        assert_eq!(cold.read_file("/sync-alias").unwrap(), NEW);
        if trace_tail == Some(true) {
            assert_eq!(
                cold.filesystem
                    .state
                    .quota_table
                    .get(crate::ROOT_INODE_ID)
                    .unwrap()
                    .config,
                quota_limit
            );
        }
        if let Some(snapshot) = &retained {
            assert_eq!(
                cold.verify_retained_snapshot("retained")
                    .unwrap()
                    .source_root,
                snapshot.source_root
            );
            assert_eq!(
                cold.extract_snapshot_file_from_open_pool("retained", "/sync")
                    .unwrap(),
                OLD
            );
        }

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
