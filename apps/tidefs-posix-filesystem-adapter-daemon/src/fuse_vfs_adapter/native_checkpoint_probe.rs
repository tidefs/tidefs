// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Instant;
use tidefs_local_filesystem::native_checkpoint_probe::{
    AdmittedSuccessor, Pending, SharedCheckpointSync, SharedCheckpointSyncResult, SUCCESSOR_BYTES,
};
use tidefs_local_filesystem::{
    vfs_engine_impl::VfsLocalFileSystem, LocalFileSystem, RecoveryPolicy, RootAuthenticationKey,
    SharedPoolDatasetOwner,
};
use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

use tidefs_local_object_store::pool::checkpoint_service_probe::{
    InFlight, ProbeBarrier, Reservation,
};

#[path = "native_checkpoint_probe/host_service.rs"]
mod host_service;

enum Provider {
    Local {
        submit: Option<SyncSender<SharedCheckpointSync>>,
        wake: UnixStream,
        results: Mutex<Receiver<SharedCheckpointSyncResult>>,
    },
    Host {
        reservation: Option<Reservation>,
        in_flight: Option<InFlight>,
        barrier: ProbeBarrier,
    },
}

impl Provider {
    fn ready(&self) -> bool {
        match self {
            Self::Local { submit, .. } => submit.is_some(),
            Self::Host { reservation, .. } => reservation.is_some(),
        }
    }

    fn submit(&mut self, job: SharedCheckpointSync) -> io::Result<()> {
        match self {
            Self::Local { submit, .. } => submit
                .take()
                .unwrap()
                .try_send(job)
                .map_err(io::Error::other),
            Self::Host {
                reservation,
                in_flight,
                barrier,
            } => {
                *in_flight = Some(reservation.take().unwrap().submit(job, *barrier)?);
                Ok(())
            }
        }
    }

    fn completion_fd(&self) -> Option<BorrowedFd<'_>> {
        match self {
            Self::Local { wake, .. } => Some(wake.as_fd()),
            Self::Host { in_flight, .. } => in_flight.as_ref().map(InFlight::completion_fd),
        }
    }

    fn collect(&mut self) -> io::Result<SharedCheckpointSyncResult> {
        match self {
            Self::Local { wake, results, .. } => {
                wake.read_exact(&mut [0])?;
                results
                    .get_mut()
                    .unwrap()
                    .try_recv()
                    .map_err(io::Error::other)
            }
            Self::Host { in_flight, .. } => {
                let result = in_flight
                    .as_mut()
                    .expect("only a submitted job can wake")
                    .collect()?;
                in_flight.take();
                Ok(result)
            }
        }
    }

    // Called only during teardown after replies have been failed. A lost
    // outcome socket cannot stop a worker from holding the exact member.
    fn drain(&mut self) {
        match self {
            Self::Local { results, .. } => {
                let _terminal = results.get_mut().unwrap().recv();
            }
            Self::Host { in_flight, .. } => {
                if let Some(job) = in_flight {
                    job.wait_terminal()
                        .expect("trusted host probe closes custody after dropping member");
                }
            }
        }
    }
}

struct Turn {
    pending: Pending,
    dirty: FileSyncDirtyBoundary,
    reply: Option<ReplyEmpty>,
    successor: Option<Successor>,
}

struct Successor {
    admitted: AdmittedSuccessor,
    handle: EngineFileHandle,
    fh: u64,
    ctx: RequestCtx,
    abort: fuser::AbortHandle,
    bytes: Box<[u8]>,
    reply: ReplyWrite,
}

pub(super) struct Probe {
    owner: SharedPoolDatasetOwner,
    inode: InodeId,
    peer: InodeId,
    admitted_signal: SyncSender<fuser::AbortHandle>,
    provider: Provider,
    turn: Option<Turn>,
    lost: bool,
}

impl Probe {
    pub(super) fn host_checkpoint(
        owner: SharedPoolDatasetOwner,
        inode: InodeId,
        peer: InodeId,
        reservation: Reservation,
        barrier: ProbeBarrier,
    ) -> Self {
        Self {
            owner, inode, peer,
            admitted_signal: std::sync::mpsc::sync_channel(1).0,
            provider: Provider::Host { reservation: Some(reservation), in_flight: None, barrier },
            turn: None, lost: false,
        }
    }

    pub(super) fn completion_fd(&self) -> Option<BorrowedFd<'_>> {
        (self.turn.is_some() && !self.lost)
            .then(|| self.provider.completion_fd())
            .flatten()
    }

    pub(super) fn admit(&self, op: FuseAdmissionOp) -> Result<(), Errno> {
        if self.turn.is_none() {
            return Ok(());
        }
        // Existing handle reads can run. Write qualification may take only
        // the one precharged successor, without touching live inode state.
        match op {
            FuseAdmissionOp::Write if !self.lost => Ok(()),
            FuseAdmissionOp::Read
            | FuseAdmissionOp::Release
            | FuseAdmissionOp::Forget
            | FuseAdmissionOp::BatchForget => Ok(()),
            FuseAdmissionOp::Flush => Err(Errno::EIO),
            _ => Err(Errno::EBUSY),
        }
    }

    pub(super) fn armed(&self, ino: u64, datasync: bool) -> bool {
        !datasync && self.inode.get() == ino && self.provider.ready()
    }

    pub(super) fn begin(
        &mut self,
        adapter: &FuseVfsAdapter,
        ctx: &RequestCtx,
        ino: u64,
        fh: u64,
        reply: ReplyEmpty,
    ) {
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
                    .begin_native_checkpoint_probe(self.peer)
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
            successor: None,
        });
        if let Err(error) = self.provider.submit(job) {
            eprintln!("checkpoint job submission failed: {error}");
            self.lose_source();
        }
    }

    pub(super) fn waiting(&self) -> bool {
        self.turn.is_some()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn write(
        &mut self,
        adapter: &FuseVfsAdapter,
        req: &Request<'_>,
        ctx: &RequestCtx,
        ino: u64,
        fh: u64,
        offset: i64,
        data: &[u8],
        flags: WriteDispatchFlags,
        reply: ReplyWrite,
    ) {
        let turn = self
            .turn
            .as_mut()
            .expect("only a waiting checkpoint intercepts write");
        let qualify = || {
            if self.lost
                || self.peer.get() != ino
                || turn.successor.is_some()
                || offset != 0
                || data.len() != SUCCESSOR_BYTES
                || adapter.writeback_cache_enabled
                || flags.write & (FUSE_WRITE_CACHE | FUSE_WRITE_KILL_PRIV) != 0
                || adapter.block_volume.lock().unwrap().is_some()
            {
                return Err(Errno::EBUSY);
            }
            let handle = adapter.resolve_file_handle(ino, fh, 0)?;
            if !open_flags_allow_write(handle.open_flags).unwrap_or(false) {
                return Err(Errno::EBADF);
            }
            if (handle.open_flags | flags.request_open) & (libc::O_APPEND | libc::O_DIRECT) as u32
                != 0
                || adapter.write_sync_datasync(handle.open_flags).is_some()
                || adapter.write_sync_datasync(flags.request_open).is_some()
            {
                return Err(Errno::EBUSY);
            }
            let end = FuseVfsAdapter::checked_write_end(offset, data.len())?;
            let engine = adapter.engine.lock().unwrap();
            let attr = engine.getattr(handle.inode_id, Some(&handle), ctx)?;
            let raw = attr.flags.to_raw_flags();
            enforce_immutable_guard(raw)?;
            enforce_append_only_write_guard(raw, false)?;
            if attr.posix.size != end {
                return Err(Errno::EBUSY);
            }
            let abort = req.abort_handle().ok_or(Errno::EBUSY)?;
            if abort.is_aborted() {
                return Err(Errno::EINTR);
            }
            Ok((handle, abort))
        };
        let (handle, abort) = match qualify() {
            Ok(value) => value,
            Err(errno) => return reply.reply_errno(errno),
        };
        let admitted = self
            .owner
            .borrow_mut()
            .admit_native_successor(&mut turn.pending, handle.inode_id);
        let admitted = match admitted {
            Ok(Some(value)) => value,
            Ok(None) => return reply.reply_errno(Errno::EBUSY),
            Err(error) => {
                eprintln!("native successor admission: {error}");
                return reply.reply_errno(Errno::EAGAIN);
            }
        };
        let signal = abort.clone();
        turn.successor = Some(Successor {
            admitted,
            handle,
            fh,
            ctx: ctx.clone(),
            abort,
            bytes: data.into(),
            reply,
        });
        let _ = self.admitted_signal.try_send(signal);
    }

    fn settle_successor(&mut self, adapter: &FuseVfsAdapter, write: Successor, selected: bool) {
        let Successor {
            admitted,
            handle,
            fh,
            ctx,
            abort,
            bytes,
            reply,
        } = write;
        let ino = handle.inode_id.get();
        let _guard = adapter.write_cache_reconciliation.lock(ino);
        let refused = if !selected {
            Some(Errno::EIO)
        } else if abort.is_aborted() {
            Some(Errno::EINTR)
        } else {
            match adapter.resolve_file_handle(ino, fh, 0) {
                Ok(current)
                    if current.fh_id == handle.fh_id && current.open_flags == handle.open_flags =>
                {
                    None
                }
                _ => Some(Errno::EBADF),
            }
        };
        if let Some(errno) = refused {
            self.owner.borrow_mut().cancel_native_successor(admitted);
            return reply.reply_errno(errno);
        }
        if let Err(error) = self
            .owner
            .borrow_mut()
            .install_native_successor(admitted, &bytes)
        {
            eprintln!("native successor installation: {error}");
            return reply.reply_errno(Errno::EIO);
        }
        let written = bytes.len() as u32;
        let engine = adapter.engine.lock().unwrap();
        adapter.remember_writeback_inode(ino);
        adapter.mark_dirty_after_write(&**engine, &ctx, &handle, ino, 0, written, &bytes, 0);
        reply.written(written);
    }

    pub(super) fn collect(&mut self, adapter: &FuseVfsAdapter) -> io::Result<()> {
        let completion = self.provider.collect()?;
        let Turn {
            pending,
            dirty,
            reply,
            successor,
        } = self
            .turn
            .take()
            .ok_or_else(|| io::Error::other("no staged checkpoint"))?;
        let result = {
            let _guard = adapter.write_cache_reconciliation.lock(dirty.inode.get());
            let result = self
                .owner
                .borrow_mut()
                .complete_native_checkpoint_probe(pending, completion)
                .map_err(|error| {
                    eprintln!("native checkpoint completion: {error}");
                    Errno::EIO
                });
            adapter.finish_file_sync_dirty(dirty, false, result)
        };
        let selected = result.is_ok();
        reply_empty_ok_or_errno(reply.unwrap(), result);
        if let Some(write) = successor {
            self.settle_successor(adapter, write, selected);
        }
        Ok(())
    }

    pub(super) fn lose_source(&mut self) {
        self.lost = true;
        if let Some(turn) = self.turn.as_mut() {
            if let Some(reply) = turn.reply.take() {
                reply.reply_errno(Errno::EIO);
            }
            if let Some(write) = turn.successor.take() {
                self.owner
                    .borrow_mut()
                    .cancel_native_successor(write.admitted);
                write.reply.reply_errno(Errno::EIO);
            }
        }
    }

    pub(super) fn drain(&mut self) -> Result<(), i32> {
        self.lose_source();
        if self.turn.is_none() {
            return Ok(());
        }
        self.provider.drain();
        self.turn.take();
        Err(libc::EIO)
    }
}

#[test]
#[ignore = "requires /dev/fuse in a private Linux namespace and a gated raw member"]
#[allow(unsafe_code)]
fn native_fsync_collects_with_a_disjoint_write_held_for_the_next_checkpoint() {
    use std::os::unix::thread::JoinHandleExt;
    const WAIT: Duration = Duration::from_secs(5);
    let scratch = std::path::PathBuf::from(std::env::var_os("TIDEFS_PARK_DIR").unwrap());
    let mode = std::env::var("TIDEFS_PARK_RESULT").unwrap();
    let fail = mode == "eio";
    let lose = std::env::var_os("TIDEFS_TEST_LOSE_CHECKPOINT_SOURCE").is_some();
    let interrupt = std::env::var_os("TIDEFS_TEST_INTERRUPT_SUCCESSOR").is_some();
    assert!(mode == "ok" || (fail && !lose && !interrupt));
    assert!(!(lose && interrupt));
    if interrupt {
        assert_eq!(
            std::env::var("TIDEFS_TEST_INTERRUPT_HANDLER").as_deref(),
            Ok("armed")
        );
    }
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
    let collide = std::env::var_os("TIDEFS_TEST_COLLIDE_SUCCESSOR_STRIPE").is_some();
    if collide {
        fs.advance_native_probe_inode_floor(
            first.get() + WRITE_CACHE_RECONCILIATION_STRIPES as u64,
        );
    }
    let peer_ino = fs.create_file("/peer", 0o640).unwrap().inode_id;
    if collide {
        assert_eq!(
            peer_ino.get() - first.get(),
            WRITE_CACHE_RECONCILIATION_STRIPES as u64
        );
    }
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
    let (admitted_signal, admitted) = mpsc::sync_channel(1);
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
        peer: peer_ino,
        admitted_signal,
        provider: Provider::Local {
            submit: Some(submit),
            wake,
            results: Mutex::new(results),
        },
        turn: None,
        lost: false,
    });
    let mount = scratch.join("mount");
    std::fs::create_dir(&mount).unwrap();
    let mut session = fuser::Session::new(
        adapter,
        &mount,
        &[fuser::MountOption::FSName(
            "tidefs-native-checkpoint-probe".into(),
        )],
    )
    .unwrap();
    session.enable_test_io_interrupts();
    let session = session.spawn().unwrap();
    assert!(session.wait_until_initialized(WAIT).unwrap());
    let first = std::fs::OpenOptions::new()
        .write(true)
        .open(mount.join("first"))
        .unwrap();
    let peer = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(mount.join("peer"))
        .unwrap();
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
    assert_eq!(during.read_file("/peer").unwrap(), &[0x52; 4096]);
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
    let (write_result, write_reply) = mpsc::sync_channel(1);
    let write_file = peer.try_clone().unwrap();
    let writer = std::thread::spawn(move || {
        write_result
            .send(write_file.write_at(&[0x76; 4096], 0))
            .unwrap();
        write_file
    });
    let abort = admitted
        .recv_timeout(WAIT)
        .expect("ordinary WRITE must reach the reserved slot");
    assert!(!abort.is_aborted());
    assert!(matches!(
        write_reply.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    let prior_reply = sync_reply.try_recv();
    if interrupt {
        // SAFETY: the live writer is parked on its own request and the
        // verified QA shim installed a non-restarting SIGUSR1 handler.
        assert_eq!(
            unsafe { libc::pthread_kill(writer.as_pthread_t(), libc::SIGUSR1) },
            0
        );
        let deadline = Instant::now() + WAIT;
        while !abort.is_aborted() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            abort.is_aborted(),
            "kernel must interrupt the admitted WRITE"
        );
        assert!(matches!(
            write_reply.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }
    let mut lost_reply = None;
    let mut lost_write = None;
    if lose {
        notification_custody
            .shutdown(std::net::Shutdown::Write)
            .unwrap();
        lost_reply = Some(sync_reply.recv_timeout(WAIT));
        lost_write = Some(write_reply.recv_timeout(WAIT));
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
    let written = lost_write
        .unwrap_or_else(|| write_reply.recv_timeout(WAIT))
        .expect("successor reply must be settled");
    let admitted_write = !fail && !lose && !interrupt;
    if admitted_write {
        assert_eq!(written.unwrap(), 4096);
        let before_peer_sync = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &scratch,
            devices,
            "tidefs",
            PoolRedundancyPolicy::default(),
            options.clone(),
            auth,
            RecoveryPolicy::ReadOnly,
        )
        .unwrap();
        assert_eq!(before_peer_sync.read_file("/first").unwrap(), &[0x41; 4096]);
        assert_eq!(before_peer_sync.read_file("/peer").unwrap(), &[0x52; 4096]);
        drop(before_peer_sync);
        assert_eq!(owner.borrow().read_file("/peer").unwrap(), &[0x76; 4096]);
        peer.sync_all().unwrap();
    } else {
        assert_eq!(
            written.unwrap_err().raw_os_error(),
            Some(if interrupt { libc::EINTR } else { libc::EIO })
        );
    }
    eprintln!("native READ and one successor WRITE admitted during member wait; injected_eio={fail} completion_lost={lose} kernel_interrupt={interrupt} stripe_collision={collide}");
    service.join().unwrap();
    drop((
        first,
        peer,
        sync.join().unwrap(),
        read.join().unwrap(),
        writer.join().unwrap(),
    ));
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
    assert_eq!(
        reopened.read_file("/peer").unwrap(),
        &[if admitted_write { 0x76 } else { 0x52 }; 4096]
    );
}
