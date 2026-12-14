// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Instant;
use tidefs_local_filesystem::native_checkpoint_probe::{
    Pending, SharedCheckpointSync, SharedCheckpointSyncResult,
};
use tidefs_local_filesystem::{
    vfs_engine_impl::VfsLocalFileSystem, LocalFileSystem, RecoveryPolicy, RootAuthenticationKey,
    SharedPoolDatasetOwner,
};
use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

struct Turn {
    pending: Pending,
    dirty: FileSyncDirtyBoundary,
    reply: Option<ReplyEmpty>,
}

pub(super) struct Probe {
    owner: SharedPoolDatasetOwner,
    inode: InodeId,
    submit: Option<SyncSender<SharedCheckpointSync>>,
    wake: UnixStream,
    results: Mutex<Receiver<SharedCheckpointSyncResult>>,
    turn: Option<Turn>,
    lost: bool,
}

impl Probe {
    pub(super) fn completion_fd(&self) -> Option<BorrowedFd<'_>> {
        (self.turn.is_some() && !self.lost).then(|| self.wake.as_fd())
    }

    pub(super) fn admit(&self, op: FuseAdmissionOp) -> Result<(), Errno> {
        if self.turn.is_none() {
            return Ok(());
        }
        // The trial admits existing handle reads without atime and lets CLOSE
        // release handles. It does not open a second mutation turn.
        match op {
            FuseAdmissionOp::Read
            | FuseAdmissionOp::Release
            | FuseAdmissionOp::Forget
            | FuseAdmissionOp::BatchForget => Ok(()),
            FuseAdmissionOp::Flush => Err(Errno::EIO),
            _ => Err(Errno::EBUSY),
        }
    }

    pub(super) fn armed(&self, ino: u64, datasync: bool) -> bool {
        !datasync && self.inode.get() == ino && self.submit.is_some()
    }

    pub(super) fn begin(
        &mut self,
        adapter: &FuseVfsAdapter,
        ctx: &RequestCtx,
        ino: u64,
        fh: u64,
        reply: ReplyEmpty,
    ) {
        let submit = self.submit.take().unwrap();
        let handle = match adapter.resolve_file_handle(ino, fh, 0) {
            Ok(handle) => handle,
            Err(errno) => return reply.reply_errno(errno),
        };
        let _guard = adapter.write_cache_reconciliation.lock(ino);
        let dirty = adapter.capture_file_sync_dirty(handle.inode_id);
        let staged = adapter
            .prepare_file_sync_barrier(ctx, &handle, &dirty)
            .and_then(|()| {
                self.owner
                    .borrow_mut()
                    .begin_native_checkpoint_probe()
                    .map_err(|error| {
                        eprintln!("native checkpoint preparation: {error}");
                        Errno::EIO
                    })
            });
        let (pending, job) = match staged {
            Ok(staged) => staged,
            Err(errno) => {
                let result = adapter.finish_file_sync_dirty(dirty, false, Err(errno));
                return reply_empty_ok_or_errno(reply, result);
            }
        };
        self.turn = Some(Turn {
            pending,
            dirty,
            reply: Some(reply),
        });
        if submit.try_send(job).is_err() {
            // No other job occupies this single-slot input. If its consumer
            // is gone no syscall can have started; keep the staged owner fenced.
            self.lose_source();
        }
    }

    pub(super) fn collect(&mut self, adapter: &FuseVfsAdapter) -> io::Result<()> {
        self.wake.read_exact(&mut [0])?;
        let completion = self
            .results
            .get_mut()
            .unwrap()
            .try_recv()
            .map_err(io::Error::other)?;
        let Turn {
            pending,
            dirty,
            reply,
        } = self
            .turn
            .take()
            .ok_or_else(|| io::Error::other("no staged checkpoint"))?;
        let _guard = adapter.write_cache_reconciliation.lock(dirty.inode.get());
        let result = self
            .owner
            .borrow_mut()
            .complete_native_checkpoint_probe(pending, completion)
            .map_err(|error| {
                eprintln!("native checkpoint completion: {error}");
                Errno::EIO
            });
        reply_empty_ok_or_errno(
            reply.unwrap(),
            adapter.finish_file_sync_dirty(dirty, false, result),
        );
        Ok(())
    }

    pub(super) fn lose_source(&mut self) {
        self.lost = true;
        if let Some(reply) = self.turn.as_mut().and_then(|turn| turn.reply.take()) {
            reply.reply_errno(Errno::EIO);
        }
    }

    pub(super) fn drain(&mut self) -> Result<(), i32> {
        self.lose_source();
        if self.turn.is_none() {
            return Ok(());
        }
        // Teardown, never dispatch: the test service drops its sender only
        // after dropping the job or observing the syscall's terminal result.
        let _terminal = self.results.get_mut().unwrap().recv();
        self.turn.take();
        Err(libc::EIO)
    }
}

#[test]
#[ignore = "requires /dev/fuse in a private Linux namespace and a gated raw member"]
fn native_fsync_collects_without_another_request_after_serving_a_peer_read() {
    const WAIT: Duration = Duration::from_secs(5);
    let scratch = std::path::PathBuf::from(std::env::var_os("TIDEFS_PARK_DIR").unwrap());
    let mode = std::env::var("TIDEFS_PARK_RESULT").unwrap();
    let fail = mode == "eio";
    let lose = std::env::var_os("TIDEFS_TEST_LOSE_CHECKPOINT_SOURCE").is_some();
    assert!(mode == "ok" || (fail && !lose));
    let member = scratch.join("device.img");
    std::fs::File::create_new(&member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let devices = std::slice::from_ref(&member);
    let options = StoreOptions::default();
    let auth = RootAuthenticationKey::demo_key();
    let mut fs =
        LocalFileSystem::open_with_block_devices(&scratch, devices, options.clone(), auth).unwrap();
    fs.prepare_native_checkpoint_probe();
    let first = fs.create_file("/first", 0o640).unwrap().inode_id;
    fs.create_file("/peer", 0o640).unwrap();
    fs.write_file("/first", 0, &[0x21; 4096]).unwrap();
    fs.write_file("/peer", 0, &[0x52; 4096]).unwrap();
    fs.sync_all().unwrap();
    fs.set_auto_commit(false).unwrap();
    let engine = VfsLocalFileSystem::new(fs);
    let owner = engine.shared_pool_owner();
    let tracker = owner.borrow().clone_writeback_range_tracker().unwrap();
    let (wake, mut notify) = UnixStream::pair().unwrap();
    wake.set_nonblocking(true).unwrap();
    // Keep the notification stream open after the one result is sent. The
    // receive loop treats HUP as loss of the completion transport.
    let notification_custody = notify.try_clone().unwrap();
    let (submit, jobs) = mpsc::sync_channel::<SharedCheckpointSync>(1);
    let (terminal, results) = mpsc::sync_channel(1);
    let service = std::thread::spawn(move || {
        let job = jobs.recv_timeout(WAIT).unwrap();
        terminal.send(job.run()).unwrap();
        if !lose {
            notify.write_all(&[1]).unwrap();
        }
    });
    let mut adapter = FuseVfsAdapter::new(Box::new(engine))
        .unwrap()
        .with_writeback_cache_disabled()
        .with_writeback_range_tracker(tracker)
        .with_coherency_profile(crate::coherency_profile::CoherencyProfile::Strict)
        .with_timestamp_policy(TimestampPolicy::NoAtime);
    adapter.native_checkpoint_probe = Some(Probe {
        owner: owner.clone(),
        inode: first,
        submit: Some(submit),
        wake,
        results: Mutex::new(results),
        turn: None,
        lost: false,
    });
    let mount = scratch.join("mount");
    std::fs::create_dir(&mount).unwrap();
    let session = fuser::spawn_mount2(
        adapter,
        &mount,
        &[fuser::MountOption::FSName(
            "tidefs-native-checkpoint-probe".into(),
        )],
    )
    .unwrap();
    let first = std::fs::OpenOptions::new()
        .write(true)
        .open(mount.join("first"))
        .unwrap();
    let peer = std::fs::File::open(mount.join("peer")).unwrap();
    first.write_all_at(&[0x41; 4096], 0).unwrap();
    std::fs::File::create_new(scratch.join("arm")).unwrap();
    let (sync_result, sync_reply) = mpsc::sync_channel(1);
    let sync_file = first.try_clone().unwrap();
    let sync = std::thread::spawn(move || {
        sync_result.send(sync_file.sync_all()).unwrap();
        sync_file
    });
    let deadline = Instant::now() + WAIT;
    while !scratch.join("entered").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        scratch.join("entered").exists(),
        "worker did not reach member barrier: {:?}",
        sync_reply.try_recv()
    );
    let during = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        &scratch,
        devices,
        "tidefs",
        PoolRedundancyPolicy::default(),
        options.clone(),
        auth,
        RecoveryPolicy::ReadOnly,
    )
    .unwrap();
    assert_eq!(during.read_file("/first").unwrap(), &[0x21; 4096]);
    drop(during);
    let (peer_result, peer_reply) = mpsc::sync_channel(1);
    let peer_file = peer.try_clone().unwrap();
    let read = std::thread::spawn(move || {
        let mut bytes = [0; 4096];
        peer_result
            .send(peer_file.read_exact_at(&mut bytes, 0).map(|()| bytes))
            .unwrap();
        peer_file
    });
    let before_release = peer_reply.recv_timeout(WAIT);
    let prior_reply = sync_reply.try_recv();
    let mut lost_reply = None;
    if lose {
        notification_custody
            .shutdown(std::net::Shutdown::Write)
            .unwrap();
        lost_reply = Some(sync_reply.recv_timeout(WAIT));
        assert!(
            !service.is_finished(),
            "worker still has custody after transport EOF"
        );
        assert_eq!(
            first.write_at(&[0x76; 4096], 0).unwrap_err().raw_os_error(),
            Some(libc::EBUSY)
        );
        let mut bytes = [0; 4096];
        peer.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(bytes, [0x52; 4096]);
    }
    std::fs::write(scratch.join("release"), b"release").unwrap();
    let reply = lost_reply
        .unwrap_or_else(|| sync_reply.recv_timeout(WAIT))
        .expect("completion or transport loss must wake the native receiver");
    assert_eq!(
        before_release
            .expect("native READ must finish before the worker is released")
            .unwrap(),
        [0x52; 4096]
    );
    assert!(matches!(prior_reply, Err(mpsc::TryRecvError::Empty)));
    assert_eq!(
        reply.err().and_then(|e| e.raw_os_error()),
        (fail || lose).then_some(libc::EIO)
    );
    eprintln!("native direct READ before member sync; FSYNC collected from readiness; injected_eio={fail} completion_lost={lose}");
    service.join().unwrap();
    drop((first, peer, sync.join().unwrap(), read.join().unwrap()));
    let closed = session.join();
    assert_eq!(closed.is_err(), fail || lose);
    if lose {
        assert!(owner.borrow().mutation_requires_reopen());
    }
    drop(owner);
    let reopened = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        &scratch,
        devices,
        "tidefs",
        PoolRedundancyPolicy::default(),
        options,
        auth,
        RecoveryPolicy::ReadOnly,
    )
    .unwrap();
    assert_eq!(
        reopened.read_file("/first").unwrap(),
        &[if fail || lose { 0x21 } else { 0x41 }; 4096]
    );
    assert_eq!(reopened.read_file("/peer").unwrap(), &[0x52; 4096]);
}
