// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::workers_writeback::DirtyPageTracker;
use std::io::{self, Read, Write};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, SyncSender, TryRecvError};
use tidefs_local_filesystem::{vfs_engine_impl::VfsLocalFileSystem, LocalFileSystem, RootAuthenticationKey};
use tidefs_local_object_store::StoreOptions;

// One test-selected fsync. The real adapter still owns the only publication
// authority. Hold its *reply and mirror settlement*, not its media barrier.
pub(super) struct Probe {
    wake: UnixStream,
    staged: SyncSender<()>,
    delayed: Option<(FileSyncDirtyBoundary, ReplyEmpty)>,
}

impl Probe {
    pub(super) fn wake(&self) -> &UnixStream {
        &self.wake
    }

    pub(super) fn park(
        &mut self, adapter: &FuseVfsAdapter, ctx: &RequestCtx, ino: u64, fh: u64,
        datasync: bool, reply: ReplyEmpty,
    ) -> bool {
        if self.delayed.is_some() {
            reply.reply_errno(Errno::EBUSY);
            return true;
        }
        let handle = match adapter.resolve_file_handle(ino, fh, 0) {
            Ok(handle) => handle,
            Err(errno) => {
                reply.reply_errno(errno);
                return false;
            }
        };
        let _guard = adapter.write_cache_reconciliation.lock(ino);
        let boundary = adapter.capture_file_sync_dirty(handle.inode_id);
        let result = adapter.run_file_sync_barrier(ctx, &handle, datasync, &boundary);
        // The range tracker can be cleared or detached during materialization.
        // Settle it now, while we still serialize the inode. Never replay a
        // geometry-only error against the tracker on a later receive turn.
        if let Err(errno) = adapter.finish_file_sync_ranges(
            boundary.inode, &boundary.tracked_ranges, datasync, result,
        ) {
            reply.reply_errno(errno);
            return false;
        }
        self.delayed = Some((boundary, reply));
        self.staged.try_send(()).unwrap();
        true
    }

    pub(super) fn collect(mut self, adapter: &FuseVfsAdapter) -> io::Result<()> {
        self.wake.read_exact(&mut [0])?;
        let (boundary, reply) = self.delayed.take().expect("only a parked reply can be woken");
        let _guard = adapter.write_cache_reconciliation.lock(boundary.inode.get());
        finish_mirrors_unless_redirtied(adapter, &boundary);
        reply.ok();
        Ok(())
    }
}

fn finish_mirrors_unless_redirtied(adapter: &FuseVfsAdapter, boundary: &FileSyncDirtyBoundary) {
    // This probe covers a normal buffered write through the same adapter,
    // which records newer worker ranges while holding the same inode guard.
    // It is not a guard for namespace, control paths or tracker replacement.
    if boundary.worker.lock().unwrap().get_dirty_ranges_with_boundary(boundary.inode.get())
        .iter().any(|(_, version)| *version > boundary.worker_boundary)
    {
        return;
    }
    adapter.finish_file_sync_mirrors(boundary.inode, &boundary.worker, boundary.worker_boundary, &boundary.dirty_state);
}

const WAIT: Duration = Duration::from_secs(5);

#[test]
#[ignore = "requires /dev/fuse in a private Linux namespace"]
fn mounted_adapter_holds_file_sync_after_member_barrier() {
    use std::os::unix::fs::MetadataExt;
    let scratch = tempfile::tempdir().unwrap();
    let member = scratch.path().join("member.img");
    std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let fs = LocalFileSystem::open_with_block_devices(
        scratch.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    let engine = VfsLocalFileSystem::new(fs);
    let owner = engine.shared_pool_owner();
    let tracker = owner.borrow().clone_writeback_range_tracker().unwrap();
    let cache = Arc::new(PageCache::new(16, 4096));
    let mut adapter = FuseVfsAdapter::new(Box::new(engine)).unwrap()
        .with_writeback_page_cache(Arc::clone(&cache))
        .with_writeback_range_tracker(tracker);
    let (wake, mut notify) = UnixStream::pair().unwrap();
    wake.set_nonblocking(true).unwrap();
    let (staged, reached) = mpsc::sync_channel(1);
    let worker: Arc<Mutex<DirtyPageTracker>> = adapter.write_dispatch.lock().unwrap().dirty_page_tracker_arc();
    adapter.parked_sync_probe = Some(Probe { wake, staged, delayed: None });
    let mount = scratch.path().join("mount");
    std::fs::create_dir(&mount).unwrap();
    let session = fuser::spawn_mount2(adapter, &mount, &[fuser::MountOption::FSName("tidefs-sync-probe".into())]).unwrap();
    let file = std::fs::File::create(mount.join("original")).unwrap();
    std::fs::hard_link(mount.join("original"), mount.join("alias")).unwrap();
    let alias = std::fs::OpenOptions::new().read(true).write(true).open(mount.join("alias")).unwrap();
    let peer = std::fs::File::create(mount.join("peer")).unwrap();
    let ino = file.metadata().unwrap().ino();
    assert_eq!(alias.metadata().unwrap().ino(), ino);
    owner.borrow_mut().set_auto_commit(false).unwrap();
    file.write_all_at(&[0x41; 4096], 0).unwrap();
    let (sync_result, sync_reply) = mpsc::sync_channel(1);
    let sync_file = file.try_clone().unwrap();
    let sync = std::thread::spawn(move || sync_result.send(sync_file.sync_all()).unwrap());
    reached.recv_timeout(WAIT).expect("ordinary fsync completed its storage barrier");
    assert!(matches!(sync_reply.try_recv(), Err(TryRecvError::Empty)));
    assert_eq!(owner.borrow().read_file("/original").unwrap(), &[0x41; 4096]);
    let (peer_result, peer_reply) = mpsc::sync_channel(1);
    let peer_write = peer.try_clone().unwrap();
    let peer_thread = std::thread::spawn(move || peer_result.send(peer_write.write_all_at(&[0x43; 4096], 0)).unwrap());
    let peer_before_reply = peer_reply.recv_timeout(WAIT);
    let (alias_result, alias_reply) = mpsc::sync_channel(1);
    let alias_write = alias.try_clone().unwrap();
    let alias_thread = std::thread::spawn(move || alias_result.send(alias_write.write_all_at(&[0x42; 4096], 0)).unwrap());
    let alias_before_reply = alias_reply.recv_timeout(Duration::from_millis(300));
    notify.write_all(&[1]).unwrap(); // release even if the kernel serialized a write
    sync_reply.recv_timeout(WAIT).unwrap().unwrap();
    sync.join().unwrap();
    peer_before_reply.expect("different inode progressed while reply was parked").unwrap();
    peer_thread.join().unwrap();
    let alias_progressed = match alias_before_reply {
        Ok(result) => { result.unwrap(); true }
        Err(mpsc::RecvTimeoutError::Timeout) => { alias_reply.recv_timeout(WAIT).unwrap().unwrap(); false }
        Err(error) => panic!("alias write lost: {error}"),
    };
    alias_thread.join().unwrap();
    assert!(cache.has_dirty_pages_for_inode(ino));
    assert!(worker.lock().unwrap().has_dirty_ranges(ino));
    eprintln!("peer_write_before_sync_reply=true alias_write_before_sync_reply={alias_progressed}");
    alias.sync_all().unwrap();
    assert!(!cache.has_dirty_pages_for_inode(ino));
    peer.sync_all().unwrap();
    assert_eq!(owner.borrow().read_file("/alias").unwrap(), &[0x42; 4096]);
    assert_eq!(owner.borrow().read_file("/peer").unwrap(), &[0x43; 4096]);
    drop((file, alias, peer));
    session.join().unwrap();
}
