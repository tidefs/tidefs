// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Reverse cut through the mounted shared owner. The earlier WRITE comes
//! from a real attached filesystem close, not a synthetic Pool candidate.
#![cfg(not(feature = "data-policy"))]

use super::*;
use tidefs_types_vfs_core::{Errno, RequestCtx};
use tidefs_vfs_engine::{FlushEffect, VfsEngine};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{flock, FlockOperation};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::os::fd::BorrowedFd;

fn await_fd(fd: BorrowedFd<'_>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "hosted sibling completion deadline");
        let timeout = Timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos() as _ };
        match poll(&mut fds, Some(&timeout)) {
            Err(rustix::io::Errno::INTR) => continue,
            result => assert_eq!(result.unwrap(), 1, "no hosted sibling completion"),
        }
        assert!(fds[0].revents().contains(PollFlags::IN));
        return;
    }
}

fn configure(fs: &mut LocalFileSystem) {
    fs.stop_background_scheduler();
    fs.set_auto_commit(false).unwrap();
    assert!(!fs.filesystem.dedup_enabled);
    fs.set_write_buffer_flush_threshold_bytes(1 << 20).unwrap();
}

fn read_only_root(dir: &Path, member: &PathBuf) -> LocalFileSystem {
    LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir, std::slice::from_ref(member), "tidefs", PoolRedundancyPolicy::default(),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::ReadOnly,
    ).unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SiblingCase {
    Ready,
    OversizedQueue,
    DamagedQuietTail,
    CountPressure,
    CountPressureWithAutomaticChild,
    DroppedDue,
    Unattended,
    RefusedDue,
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn mounted_root_file_joins_before_original_attached_write() {
    run_sibling_cut(SiblingCase::Ready);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn oversized_sibling_cut_does_not_publish_through_guarded_fallback() {
    run_sibling_cut(SiblingCase::OversizedQueue);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn late_root_join_failure_fences_attached_write_before_it_can_collect() {
    run_sibling_cut(SiblingCase::DamagedQuietTail);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn count_limited_close_parks_after_binding_until_the_sibling_install_returns() {
    run_sibling_cut(SiblingCase::CountPressure);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn count_limited_and_automatic_sibling_closes_complete_their_own_barriers() {
    run_sibling_cut(SiblingCase::CountPressureWithAutomaticChild);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn dropped_due_close_reposts_only_the_owed_group_and_coalesces_waiters() {
    run_sibling_cut(SiblingCase::DroppedDue);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn same_open_retries_refused_flush_without_undoing_older_accepted_work() {
    run_sibling_cut(SiblingCase::RefusedDue);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn next_edit_can_drive_an_unattended_verified_group() {
    run_sibling_cut(SiblingCase::Unattended);
}

fn run_sibling_cut(case: SiblingCase) {
    let abandoned = matches!(case, SiblingCase::DroppedDue | SiblingCase::RefusedDue | SiblingCase::Unattended);
    let pressure = abandoned || matches!(case, SiblingCase::CountPressure | SiblingCase::CountPressureWithAutomaticChild);
    let automatic_child = case == SiblingCase::CountPressureWithAutomaticChild;
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), std::slice::from_ref(&member), "tidefs", PoolRedundancyPolicy::default(),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
    configure(&mut fs);
    if pressure { fs.set_commit_group_throughput_profile().unwrap(); }
    let child_id = DatasetId::from_bytes([0x42; 16]);
    fs.create_filesystem_dataset("child", child_id, Vec::new(), DatasetFlags::default_create(), SyncGuarantee::Local).unwrap();
    let b = fs.create_file("/file", 0o644).unwrap().inode_id;
    fs.sync_all().unwrap();
    let root = SharedPoolDatasetOwner::new(fs);
    let child = root.attach_filesystem("child", false).unwrap();
    let ctx = RequestCtx { uid: 0, gid: 0, pid: 1, umask: 0o022, groups: vec![0] };
    let opened = abandoned.then(|| {
        let engine = crate::vfs_engine_impl::VfsLocalFileSystem::from_shared_filesystem(root.clone());
        let handle = engine.open(b, 0o2, &ctx).unwrap(); // O_RDWR, no truncate
        (engine, handle)
    });
    let a = {
        let mut owner = child.borrow_mut();
        configure(&mut owner);
        if pressure { owner.set_commit_group_throughput_profile().unwrap(); }
        let inode = owner.create_file("/file", 0o644).unwrap().inode_id;
        owner.sync_all().unwrap();
        if automatic_child { owner.set_auto_commit(true).unwrap(); }
        inode
    };
    assert_eq!(a, b, "same local inode must not cause cross-dataset adoption");

    let fence = File::create(dir.path().join("provider-claim")).unwrap();
    flock(&fence, FlockOperation::LockShared).unwrap();
    root.join_host_io(fence, Some(1), true).unwrap();
    let host = root.host_io().unwrap();
    let activity = |name| host.activity().find(|&(lane, ..)| lane == name).unwrap();
    let len = (content_chunk_size() as usize).min(4096);
    let root_data = vec![0x34; len];
    let child_data = vec![0x72; len];
    let (a_key, a_ack) = {
        let mut owner = child.borrow_mut();
        owner.write_file("/file", 0, &child_data).unwrap();
        assert!(owner.has_buffered_file_state(a));
        let record = owner.stat("/file").unwrap();
        (owner.object_keyspace().scope(content_object_key_for_version(a, record.data_version)),
            owner.latest_local_ack_receipt())
    };
    let older = pressure.then(|| root.borrow_mut().create_dir("/older", 0o755).unwrap().inode_id);
    if let Some((engine, handle)) = &opened {
        assert_eq!(engine.write(handle, 0, &root_data, &ctx).unwrap() as usize, len);
    } else {
        root.borrow_mut().write_file("/file", 0, &root_data).unwrap();
    }
    let (b_key, b_ack, old_generation, old_b, old_a, old_a_queue) = {
        let mut owner = root.borrow_mut();
        assert!(owner.has_buffered_file_state(b));
        if let Some(older) = older {
            assert_eq!(owner.stat("/older").unwrap().inode_id, older);
            owner.set_max_uncommitted_mutations(1).unwrap();
        }
        let record = owner.stat("/file").unwrap();
        (owner.object_keyspace().scope(content_object_key_for_version(b, record.data_version)),
            owner.latest_local_ack_receipt(), owner.store.generation(),
            *owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)).unwrap(), *owner.store.dataset_root(child_id).unwrap(),
            owner.store.filesystem_reclaim_index_reference(child_id))
    };
    assert!(root.post_sibling_file_sync(b).unwrap().is_none(), "cannot drain a buffered root file");

    // B first gets the ordinary prefix. Keep its barrier uncollected so A
    // really takes the distinct detached WRITE lane under that prefix.
    let write = activity("write");
    assert_eq!((write.1, write.2), (1, 0));
    let HostedClosePost::Posted(mut b_close) = root.post_hosted_close(b).unwrap() else { panic!("B prefix did not post"); };
    assert!(root.borrow().store.pool().host_selector_busy());
    assert_eq!((activity("barrier").2, activity("write").2), (1, 0));
    let HostedClosePost::Posted(mut a_close) = child.post_hosted_close(a).unwrap() else { panic!("A detached WRITE did not post"); };
    assert_eq!(activity("write").2, 1);
    await_fd(a_close.readiness().unwrap());
    assert!(matches!(child.collect_hosted_close(&mut a_close, true).unwrap(), HostedClosePoll::Busy));
    // Reap the physical WRITE behind B. The port is free but A still
    // owns the unselected placement, outstanding debit and install turn.
    assert!(a_close.readiness().is_none() && host.installing());
    assert_eq!((activity("write").2, activity("write").3), (0, write.3 + 1));
    await_fd(b_close.readiness().unwrap());
    if pressure {
        let a_debit = child.borrow().filesystem.buffered_space[&a].claim.reserved_bytes();
        assert!(a_debit > 0);
        let count = root.borrow().uncommitted_mutation_count();
        assert!(matches!(root.collect_hosted_close(&mut b_close, true).unwrap(), HostedClosePoll::Busy));
        assert!(b_close.readiness().is_none(), "B is due, not waiting on another provider frame");
        assert!(host.commit_requested() && host.installing() && !host.checkpoint_active());
        assert!(host.try_checkpoint().is_none());
        let (frontier, birth) = {
            let owner = root.borrow();
            assert!(!owner.has_buffered_file_state(b));
            assert!(owner.inode_has_pending_sync_work(b) && owner.filesystem.staged_checkpoint.is_some());
            assert_eq!(owner.uncommitted_mutation_count(), count + 1);
            assert_eq!(owner.latest_local_ack_receipt(), b_ack);
            assert_eq!(owner.read_file("/file").unwrap(), root_data);
            assert!(owner.stat("/older").is_ok());
            assert_eq!(owner.store.generation(), old_generation);
            assert_eq!(owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)), Some(&old_b));
            assert_eq!(owner.store.dataset_root(child_id), Some(&old_a));
            let pool = owner.store.pool();
            let birth = pool.raw_protection_identity(DeviceIoClass::Data, b_key).expect("B's original joined placement");
            (pool.raw_member_next_records(), birth)
        };
        {
            let owner = child.borrow();
            assert_eq!(owner.filesystem.buffered_space[&a].claim.reserved_bytes(), a_debit);
            assert_eq!(owner.latest_local_ack_receipt(), a_ack);
            assert!(owner.has_buffered_file_state(a));
            assert!(owner.store.pool().raw_primary_store().location_of(a_key).is_none());
        }
        assert!(matches!(root.collect_hosted_close(&mut b_close, true).unwrap(), HostedClosePoll::Busy));
        assert_eq!(root.borrow().store.pool().raw_member_next_records(), frontier);
        assert_eq!(root.borrow().uncommitted_mutation_count(), count + 1);

        if let Some((engine, handle)) = opened {
            // Lose only the original waiter. B already spent its prefix;
            // the staged root and the older directory belong to the epoch.
            let epoch = root.borrow().filesystem.commit_group.current_commit_group().0;
            drop(b_close);
            assert!(!host.commit_requested() && host.installing());
            assert_eq!(root.borrow().filesystem.forced_group, Some(epoch));
            // Losing the demand drops the Host waiter count but does not
            // create a pressure flight or open the next commit group.
            assert!(!root.borrow().publishing_forced_group(epoch));
            let barriers = activity("barrier").3;
            if case == SiblingCase::RefusedDue {
                // This is a real mounted handle. No release, reopen, extra
                // WRITE or fsync between refusal and the next FLUSH.
                assert_eq!(engine.flush_with_effect(&handle, &ctx), Err(Errno::EAGAIN));
                let mut owner = root.borrow_mut();
                assert!(matches!(owner.create_dir("/refused", 0o755), Err(FileSystemError::DirtyAdmissionDeferred)));
                assert!(owner.stat("/refused").is_err());
            }
            {
                let owner = root.borrow();
                assert!(!owner.mutation_requires_reopen() && !owner.has_buffered_file_state(b));
                assert_eq!(owner.filesystem.forced_group, Some(epoch));
                assert_eq!(owner.filesystem.commit_group.current_commit_group().0, epoch);
                assert!(owner.filesystem.staged_checkpoint.is_some());
                assert_eq!(owner.uncommitted_mutation_count(), count + 1);
                assert_eq!(owner.store.pool().raw_member_next_records(), frontier);
                assert_eq!(owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)), Some(&old_b));
                assert!(owner.stat("/older").is_ok());
                assert_eq!(owner.read_file("/file").unwrap(), root_data);
            }
            assert_eq!(activity("barrier").3, barriers);
            assert_eq!(child.borrow().filesystem.buffered_space[&a].claim.reserved_bytes(), a_debit);

            // Both are new requests for the same empty-buffer inode. One
            // retained waiter must not force a second, newer publication.
            let retry = || {
                let HostedClosePost::Posted(work) = root.post_hosted_close(handle.inode_id).unwrap() else {
                    panic!("a materialized file still owes publication");
                };
                assert!(work.readiness().is_none());
                work
            };
            let first = if case == SiblingCase::DroppedDue {
                let mut first = retry();
                // One active assembly and one waiter exhaust the budget at
                // width one. The second waiter cannot bypass either owner.
                assert!(matches!(root.post_hosted_close(handle.inode_id), Ok(HostedClosePost::Busy)));
                assert!(matches!(root.collect_hosted_close(&mut first, true).unwrap(), HostedClosePoll::Busy));
                assert!(host.commit_requested() && host.installing());
                Some(first)
            } else { None };
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                assert!(Instant::now() < deadline, "A must retain its original placement");
                match child.collect_hosted_close(&mut a_close, true).unwrap() {
                    HostedClosePoll::Ready(_) => break,
                    HostedClosePoll::Busy | HostedClosePoll::Pending => std::thread::sleep(Duration::from_millis(1)),
                    _ => panic!("A may not reissue its body"),
                }
            }
            assert_eq!(child.borrow().store.dataset_root(child_id), Some(&old_a));
            assert!(child.borrow().filesystem.forced_group.is_none());
            drop(a_close);
            let mut waiters = first.map(|first| (first, retry()));
            if let Some((first, _)) = &mut waiters {
                loop {
                    assert!(Instant::now() < deadline, "the replacement must publish B");
                    match root.collect_hosted_close(first, true).unwrap() {
                        HostedClosePoll::Ready(_) => break,
                        HostedClosePoll::Busy | HostedClosePoll::Pending => std::thread::sleep(Duration::from_millis(1)),
                        _ => panic!("the empty-buffer close may not fall back or re-encode"),
                    }
                }
            } else if case == SiblingCase::Unattended {
                // The old handle is gone. Session-only cleanup is not a
                // last close with fresh authority to retry the old group.
                let barriers = activity("barrier").3;
                engine.abandon_release(&handle).unwrap();
                assert_eq!(engine.flush(&handle, &ctx), Err(Errno::EBADF));
                assert_eq!(root.borrow().filesystem.forced_group, Some(epoch));
                assert_eq!(activity("barrier").3, barriers);
                let mut driver = None;
                loop {
                    assert!(Instant::now() < deadline, "next edit must drive the unpaid group");
                    match root.drive_unattended_close(&mut driver).unwrap() {
                        HostedStep::Complete => break,
                        HostedStep::Busy | HostedStep::Pending(()) => std::thread::sleep(Duration::from_millis(1)),
                    }
                }
                assert!(driver.is_none());
                assert!(matches!(root.drive_unattended_close(&mut driver), Ok(HostedStep::Complete)));
            } else {
                // Retry the identical handle through guarded admission.
                // An empty buffer must not bypass the unpublished group.
                assert_eq!(engine.flush_with_effect(&handle, &ctx), Ok(FlushEffect::ChangedOrUnknown));
            }
            let chosen = {
                let owner = root.borrow();
                assert_eq!(owner.filesystem.forced_group, None);
                assert_eq!(owner.filesystem.commit_group.last_commit_log.as_ref().unwrap().commit_group.0, epoch);
                assert_eq!(owner.store.pool().raw_protection_identity(DeviceIoClass::Data, b_key), Some(birth));
                assert!(owner.filesystem.staged_checkpoint.is_none());
                assert_ne!(owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)), Some(&old_b));
                (owner.store.generation(), owner.store.pool().raw_member_next_records(), activity("barrier").3)
            };
            if let Some((first, mut peer)) = waiters {
                drop(first);
                assert!(matches!(root.collect_hosted_close(&mut peer, true).unwrap(), HostedClosePoll::Ready(_)));
            }
            assert!(!host.commit_requested() && !host.checkpoint_active() && !host.installing());
            if case != SiblingCase::Unattended {
                assert_eq!(engine.flush_with_effect(&handle, &ctx), Ok(FlushEffect::Unchanged));
                assert_eq!(engine.read_without_atime(&handle, 0, len as u32, &ctx).unwrap(), root_data);
                engine.release(&handle).unwrap();
            } else {
                assert_eq!(engine.abandon_release(&handle), Err(Errno::EBADF));
            }
            assert_eq!(engine.flush(&handle, &ctx), Err(Errno::EBADF));
            drop(engine);
            assert_eq!(activity("write").3, write.3 + 1);
            {
                let mut owner = root.borrow_mut();
                assert_eq!((owner.store.generation(), owner.store.pool().raw_member_next_records(), activity("barrier").3), chosen);
                owner.filesystem.recovery_policy = RecoveryPolicy::ReadOnly;
            }
            child.borrow_mut().filesystem.recovery_policy = RecoveryPolicy::ReadOnly;
            drop((child, root));
            let cold = read_only_root(dir.path(), &member);
            assert_eq!(cold.read_file("/file").unwrap(), root_data);
            assert_eq!(cold.stat("/older").unwrap().inode_id, older.unwrap());
            assert!(cold.stat("/refused").is_err());
            assert_eq!(cold.store.dataset_root(child_id), Some(&old_a));
            return;
        }

        // A's original WRITE can now collect. Under automatic commit it
        // earns a selector of its own; neither continuation may replay its
        // body or treat the other dataset's publication as its completion.
        let mut a_done = false;
        let mut b_done = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !a_done || !b_done {
            assert!(Instant::now() < deadline, "both close continuations must finish");
            if !a_done {
                a_done = match child.collect_hosted_close(&mut a_close, true).unwrap() {
                    HostedClosePoll::Busy | HostedClosePoll::Pending => false,
                    HostedClosePoll::Ready(_) => true,
                    _ => panic!("A must join without replay or guarded fallback"),
                };
                let owner = child.borrow();
                assert_eq!(owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)) != Some(&old_b), b_done);
                assert_eq!(owner.store.dataset_root(child_id) != Some(&old_a), automatic_child && a_done);
            }
            if !b_done {
                b_done = match root.collect_hosted_close(&mut b_close, true).unwrap() {
                    HostedClosePoll::Busy | HostedClosePoll::Pending => false,
                    HostedClosePoll::Ready(_) => true,
                    _ => panic!("B must select its already-materialized state"),
                };
                let owner = root.borrow();
                assert_eq!(owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)) != Some(&old_b), b_done);
                assert_eq!(owner.store.dataset_root(child_id) != Some(&old_a), automatic_child && a_done);
            }
            if !a_done || !b_done { std::thread::sleep(Duration::from_millis(1)); }
        }
        assert!(!host.lost() && !host.commit_requested() && !host.installing() && !host.checkpoint_active());
        assert_eq!((activity("write").2, activity("write").3), (0, write.3 + 1));
        let (selected_b, selected_a) = {
            let owner = root.borrow();
            assert_eq!(owner.store.pool().raw_protection_identity(DeviceIoClass::Data, b_key), Some(birth));
            assert_eq!(owner.uncommitted_mutation_count(), 0);
            assert!(owner.filesystem.staged_checkpoint.is_none());
            (*owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)).unwrap(), *owner.store.dataset_root(child_id).unwrap())
        };
        {
            let mut owner = child.borrow_mut();
            assert!(!owner.has_buffered_file_state(a));
            assert_eq!(owner.read_file("/file").unwrap(), child_data);
            assert_eq!(owner.inode_has_pending_sync_work(a), !automatic_child);
            owner.filesystem.recovery_policy = RecoveryPolicy::ReadOnly;
        }
        root.borrow_mut().filesystem.recovery_policy = RecoveryPolicy::ReadOnly;
        drop((a_close, b_close, child, root));
        let cold = read_only_root(dir.path(), &member);
        assert_eq!(cold.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)), Some(&selected_b));
        assert_eq!(cold.store.dataset_root(child_id), Some(&selected_a));
        assert_eq!(cold.read_file("/file").unwrap(), root_data);
        assert!(cold.stat("/older").is_ok());
        let attached = LocalFileSystem::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
            dir.path(), "tidefs", PoolRedundancyPolicy::default(), "child", LocalFileSystemOpenConfig {
                options: StoreOptions::default(), allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key: RootAuthenticationKey::demo_key(), encryption: None, compression: None,
                log_device_device_path: None, recovery_policy: RecoveryPolicy::ReadOnly,
                block_devices: Some(std::slice::from_ref(&member)),
            },
        ).unwrap();
        assert_eq!(attached.read_file("/file").unwrap(), if automatic_child { child_data } else { Vec::new() });
        return;
    }
    assert!(matches!(root.collect_hosted_close(&mut b_close, true).unwrap(), HostedClosePoll::Ready(_)));
    drop(b_close);
    assert!(!root.borrow().has_buffered_file_state(b));
    assert!(root.borrow().inode_has_pending_sync_work(b));
    assert!(host.try_checkpoint().is_none(), "A still excludes ordinary turns");
    assert!(child.post_sibling_file_sync(a).unwrap().is_none(), "attached dataset cannot take the reverse cut");
    let barriers = activity("barrier").3;
    if case == SiblingCase::OversizedQueue {
        // Force a real refusal in combined staging, after the sibling
        // ticket has been acquired. These temporary candidate rows are
        // only for the size bound; none should reach the member.
        let (old_queue, oversized, frontier, selection, writes) = {
            let owner = root.borrow();
            assert!(owner.store.can_protect_ordinary_root());
            let mut queue = owner.filesystem.reclaim_queue.lock().unwrap();
            let old_queue = queue.clone();
            for i in 0..4096_u64 {
                let key = ObjectKey::from_name(i.to_le_bytes());
                queue.insert(ReclaimQueueEntry::new(ReclaimObjectKey(*key.as_bytes()), -1,
                    ReclaimQueueFamily::FilesystemMetadata));
                if queue.encoded_len() > 64 * 1024 { break; }
            }
            assert!(queue.encoded_len() > 64 * 1024);
            let pool = owner.store.pool();
            (old_queue, queue.encode(), pool.raw_member_next_records(), pool.raw_canonical_selection(),
                pool.stats().total_write_ops)
        };
        let before = std::fs::read(&member).unwrap();
        assert!(root.post_sibling_file_sync(b).unwrap().is_none(), "oversized cut must decline, not publish or fence");
        assert!(!host.checkpoint_active() && !host.lost());
        assert_eq!((activity("barrier").2, activity("barrier").3), (0, barriers));
        assert_eq!((activity("write").2, activity("write").3), (0, write.3 + 1));
        assert!(std::fs::read(&member).unwrap() == before, "decline must not write even unselected frames");
        {
            let owner = root.borrow();
            let pool = owner.store.pool();
            assert!(!owner.mutation_requires_reopen());
            assert!(owner.inode_has_pending_sync_work(b) && !owner.has_buffered_file_state(b));
            assert_eq!(owner.latest_local_ack_receipt(), b_ack);
            assert_eq!(owner.store.generation(), old_generation);
            assert_eq!(owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)), Some(&old_b));
            assert_eq!(owner.store.dataset_root(child_id), Some(&old_a));
            assert_eq!(pool.raw_member_next_records(), frontier);
            assert_eq!(pool.raw_canonical_selection(), selection);
            assert_eq!(pool.stats().total_write_ops, writes);
            let mut queue = owner.filesystem.reclaim_queue.lock().unwrap();
            assert_eq!(queue.encode(), oversized, "decline must not consume or change the queue");
            *queue = old_queue;
        }
        // The same mounted cut below must now succeed without making A
        // restart or submitting the already accepted B data again.
    }
    let Some(HostedStep::Pending(mut sync)) = root.post_sibling_file_sync(b).unwrap() else { panic!("sealed B did not take sibling cut"); };
    assert!(host.checkpoint_active() && host.installing() && sync.selecting());
    assert!(host.try_checkpoint().is_none());

    // The successful read follows the posted cut, even on the inode the
    // cut is publishing. Neither a cancelled read nor an owner conflict
    // can advance atime. A successful strict read changes only live atime.
    let (sealed_time, visible_time) = {
        use tidefs_inode_attributes::timestamp::TimestampPolicy::Strictatime;
        let owner = root.borrow();
        let before = owner.stat("/file").unwrap().posix_time;
        assert!(matches!(root.try_hosted_access(b, Strictatime), Err(Errno::EBUSY)));
        drop(owner);
        drop(root.try_hosted_access(b, Strictatime).unwrap());
        assert_eq!(root.borrow().stat("/file").unwrap().posix_time, before);
        assert!(root.try_hosted_access(b, Strictatime).unwrap().finish());
        let after = root.borrow().stat("/file").unwrap().posix_time;
        assert_ne!(after.atime_ns, before.atime_ns);
        assert_eq!((after.mtime_ns, after.ctime_ns), (before.mtime_ns, before.ctime_ns));
        (before, after)
    };
    for selected in [false, true] {
        await_fd(sync.readiness().unwrap());
        {
            // Deliberately leave A as the resident engine before B joins.
            let owner = child.borrow();
            assert_eq!(owner.mounted_dataset_id(), *child_id.as_bytes());
            assert_eq!(owner.store.generation(), old_generation);
            assert_eq!(owner.store.dataset_root(child_id), Some(&old_a));
            assert_eq!(owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)), Some(&old_b));
            assert_eq!(owner.latest_local_ack_receipt(), a_ack);
            assert!(owner.store.pool().raw_primary_store().location_of(a_key).is_none());
        }
        assert_eq!(root.borrow().latest_local_ack_receipt(), b_ack);
        assert!(matches!(child.collect_hosted_close(&mut a_close, true).unwrap(), HostedClosePoll::Busy));
        assert_eq!((activity("write").2, activity("write").3), (0, write.3 + 1));
        if selected && case == SiblingCase::DamagedQuietTail {
            // SELECT_FULL has completed on the provider. Damage an actual
            // receipt-backed frame outside B's canonical dependency list.
            // The Runtime and typed-root joins can still complete; only the
            // filesystem's late no-write-tail check should fail.
            let quota = {
                let owner = root.borrow();
                let key = owner.object_keyspace().scope(quota_table_object_key());
                let at = owner.store.pool().raw_primary_store().location_of(key).expect("settled quota table");
                assert!(at.payload_len > 0);
                at.payload_offset
            };
            let file = OpenOptions::new().read(true).write(true).open(&member).unwrap();
            let mut byte = [0];
            file.read_exact_at(&mut byte, quota).unwrap();
            file.write_all_at(&[byte[0] ^ 1], quota).unwrap();
            file.sync_data().unwrap();

            assert!(sync.collect().is_err(), "late readback must not acknowledge B");
            assert_eq!(activity("barrier").3, barriers + 2);
            let selected_b = {
                let owner = root.borrow();
                assert_eq!(owner.store.generation(), old_generation + 1, "fault must be after the canonical join");
                assert_ne!(owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)), Some(&old_b));
                assert_eq!(owner.store.dataset_root(child_id), Some(&old_a));
                assert_eq!(owner.latest_local_ack_receipt(), b_ack);
                assert!(owner.mutation_requires_reopen() && owner.store.publication_requires_reopen());
                *owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)).unwrap()
            };
            {
                let mut owner = child.borrow_mut();
                assert_eq!(owner.mounted_dataset_id(), *child_id.as_bytes());
                assert!(owner.mutation_requires_reopen() && owner.store.publication_requires_reopen());
                assert_eq!(owner.latest_local_ack_receipt(), a_ack);
                assert!(owner.has_buffered_file_state(a));
                assert!(owner.write_file("/file", 0, b"no new bytes").is_err());
            }
            assert!(child.collect_hosted_close(&mut a_close, true).is_err(), "A may not spend the original WRITE after B's late fault");
            assert_eq!((activity("write").2, activity("write").3), (0, write.3 + 1));
            assert!(root.borrow().store.pool().raw_primary_store().location_of(a_key).is_none());

            // Remove only the injected byte, without using the fenced
            // owner. Cold recovery must find the real B choice and old A.
            file.write_all_at(&byte, quota).unwrap();
            file.sync_data().unwrap();
            let image = tempfile::tempdir().unwrap();
            let copy = image.path().join("member.img");
            std::fs::copy(&member, &copy).unwrap();
            let cold = read_only_root(image.path(), &copy);
            assert_eq!(cold.read_file("/file").unwrap(), root_data);
            assert_eq!(cold.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)), Some(&selected_b));
            assert_eq!(cold.store.dataset_root(child_id), Some(&old_a));
            assert!(cold.store.pool().raw_primary_store().location_of(a_key).is_none());
            return;
        }
        let step = sync.collect().unwrap();
        assert!(if selected { matches!(step, HostedStep::Complete) } else { matches!(step, HostedStep::Pending(())) });
    }
    assert_eq!(activity("barrier").3, barriers + 2, "only the original prepare and full selector were collected");
    assert_eq!((activity("write").2, activity("write").3), (0, write.3 + 1));
    let selected_b = {
        let owner = root.borrow();
        assert_eq!(owner.stat("/file").unwrap().posix_time, visible_time);
        assert!(owner.filesystem.state.dirty_inodes.contains(&b));
        assert!(owner.filesystem.dirty_set.dirty_inodes.contains(&b));
        let ack = owner.latest_local_ack_receipt().expect("B full sync acknowledgement");
        assert_ne!(Some(ack), b_ack);
        assert_eq!(ack.operation, LocalAckOperation::Fsync);
        assert_eq!(ack.target, LocalAckReceiptTarget::inode(b.get()));
        assert_eq!(owner.store.generation(), old_generation + 1);
        assert_eq!(owner.store.dataset_root(child_id), Some(&old_a));
        assert_eq!(owner.store.filesystem_reclaim_index_reference(child_id), old_a_queue);
        assert_ne!(owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)), Some(&old_b));
        *owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)).unwrap()
    };
    let selected_receipt = root.borrow().store.pool().placement_receipt_for_key(DeviceIoClass::Metadata,
        Pool::canonical_root_key()).unwrap().expect("root has a selected receipt");

    // All provider writes have returned, but A still owns unselected bytes.
    // Observe the selected image through a separate read-only import, not
    // through the current owner's dirty overlays or its in-core indexes.
    let image = tempfile::tempdir().unwrap();
    let copy = image.path().join("member.img");
    std::fs::copy(&member, &copy).unwrap();
    {
        let cold = read_only_root(image.path(), &copy);
        assert_eq!(cold.stat("/file").unwrap().posix_time, sealed_time);
        assert_eq!(cold.read_file("/file").unwrap(), root_data);
        assert_eq!(cold.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)), Some(&selected_b));
        assert_eq!(cold.store.dataset_root(child_id), Some(&old_a));
        assert!(cold.store.pool().raw_primary_store().location_of(a_key).is_none());
    }

    for _ in 0..4 {
        if let Some(fd) = a_close.readiness() { await_fd(fd); }
        match child.collect_hosted_close(&mut a_close, true).unwrap() {
            HostedClosePoll::Ready(_) => break,
            HostedClosePoll::Pending => (),
            _ => panic!("A must join its original placement, not retry"),
        }
    }
    assert_eq!((activity("write").2, activity("write").3), (0, write.3 + 1));
    {
        let mut owner = child.borrow_mut();
        assert!(!owner.has_buffered_file_state(a));
        let placed = owner.store.pool().get_with_current_receipt(DeviceIoClass::Data, a_key).unwrap().unwrap().1;
        assert!(placed.generation < selected_receipt.generation, "joining A must not renumber its older receipt");
        assert_eq!(owner.store.dataset_root(child_id), Some(&old_a), "physical A join alone is not a filesystem checkpoint");
        owner.sync_all().unwrap();
        assert_ne!(owner.store.dataset_root(child_id), Some(&old_a));
        assert_eq!(owner.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)), Some(&selected_b));
        assert_eq!(owner.read_file("/file").unwrap(), child_data);
        owner.filesystem.recovery_policy = RecoveryPolicy::ReadOnly;
    }
    root.borrow_mut().filesystem.recovery_policy = RecoveryPolicy::ReadOnly;
    drop((a_close, sync, child, root));
    let cold = read_only_root(dir.path(), &member);
    assert_eq!(cold.read_file("/file").unwrap(), root_data);
    assert_eq!(cold.store.dataset_root(DatasetId::from_bytes(ROOT_DATASET_ID)), Some(&selected_b));
    let attached = LocalFileSystem::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
        dir.path(), "tidefs", PoolRedundancyPolicy::default(), "child", LocalFileSystemOpenConfig {
            options: StoreOptions::default(), allocator_policy: LocalStorageAllocatorPolicy::default(),
            root_authentication_key: RootAuthenticationKey::demo_key(), encryption: None, compression: None,
            log_device_device_path: None, recovery_policy: RecoveryPolicy::ReadOnly,
            block_devices: Some(std::slice::from_ref(&member)),
        },
    ).unwrap();
    assert_eq!(attached.read_file("/file").unwrap(), child_data);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn pressure_selector_keeps_its_group_while_a_paid_disjoint_overwrite_enters_the_next() {
    use tidefs_local_object_store::host_io::{Completion, Lane};
    use tidefs_vfs_engine::WriteImage;

    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), std::slice::from_ref(&member), "tidefs", PoolRedundancyPolicy::default(),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
    configure(&mut fs);
    fs.set_commit_group_throughput_profile().unwrap();
    let len = (content_chunk_size() as usize).min(4096);
    let a = fs.create_file("/pressure", 0o644).unwrap().inode_id;
    let b = fs.create_file("/next", 0o644).unwrap().inode_id;
    let base = vec![0x4b; len];
    fs.write_file("/next", 0, &base).unwrap();
    fs.sync_all().unwrap();
    let root = SharedPoolDatasetOwner::new(fs);
    let fence = File::create(dir.path().join("provider-claim")).unwrap();
    flock(&fence, FlockOperation::LockShared).unwrap();
    root.join_host_io(fence, Some(1), true).unwrap();
    let host = root.host_io().unwrap();
    let ctx = RequestCtx { uid: 0, gid: 0, pid: 1, umask: 0o022, groups: vec![0] };
    let engine = crate::vfs_engine_impl::VfsLocalFileSystem::from_shared_filesystem(root.clone());
    let handle = engine.open(b, 0o2, &ctx).unwrap();
    let replacement = vec![0x6a; len];
    let mut offer = host.reserve(Lane::WriteInput).unwrap().unwrap().prepare(&replacement).unwrap();
    await_fd(offer.readiness());
    let Some(Completion::Prepared(prepared)) = offer.poll().unwrap() else { panic!("missing prepared input"); };
    drop(offer);
    let image = match host.retain_input(prepared) {
        Ok(loan) => WriteImage::new(loan),
        Err(mapping) => WriteImage::new(mapping),
    };
    let group = {
        let mut owner = root.borrow_mut();
        owner.create_dir("/older", 0o755).unwrap();
        owner.write_file("/pressure", 0, &vec![0x55; len]).unwrap();
        owner.set_max_uncommitted_mutations(1).unwrap();
        owner.filesystem.commit_group.current_commit_group().0
    };
    let HostedClosePost::Posted(mut close) = root.post_hosted_close(a).unwrap() else {
        panic!("pressure body was not posted");
    };
    // Do not collect the selector. A ready provider descriptor is not a
    // verified join, and no waiter bit can certify this exact group.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !host.checkpoint_active() {
        assert!(Instant::now() < deadline);
        if let Some(fd) = close.readiness() { await_fd(fd); }
        assert!(matches!(root.collect_hosted_close(&mut close, true).unwrap(),
            HostedClosePoll::Busy | HostedClosePoll::Pending));
    }
    assert!(!host.commit_requested());
    let mut prior = None;
    assert!(matches!(root.drive_unattended_close(&mut prior), Ok(HostedStep::Complete)));
    assert!(prior.is_none());
    assert!(!root.hosted_growth_ready(a, 0, false, len as u64).unwrap());
    assert!(!root.hosted_growth_ready(b, 0, true, len as u64).unwrap());
    assert!(root.hosted_growth_ready(b, 0, false, len as u64).unwrap());
    assert_eq!(engine.write_image(&handle, 0, &image, Some(false), &ctx).unwrap() as usize, len);
    {
        let owner = root.borrow();
        assert!(owner.publishing_forced_group(group));
        assert!(!owner.publishing_forced_group(group + 1));
        assert_eq!(owner.filesystem.forced_group, Some(group));
        assert_eq!(owner.filesystem.commit_group.current_commit_group().0, group + 1);
        assert!(owner.has_buffered_file_state(b));
    }
    while Instant::now() < deadline {
        if let Some(fd) = close.readiness() { await_fd(fd); }
        match root.collect_hosted_close(&mut close, true).unwrap() {
            HostedClosePoll::Ready(_) => break,
            HostedClosePoll::Busy | HostedClosePoll::Pending => (),
            _ => panic!("pressure close must not replay its body"),
        }
    }
    assert!(!host.checkpoint_active());
    {
        let owner = root.borrow();
        assert_eq!(owner.filesystem.forced_group, None);
        assert_eq!(owner.filesystem.commit_group.last_commit_log.as_ref().unwrap().commit_group.0, group);
        assert!(owner.has_buffered_file_state(b));
    }
    assert_eq!(engine.read_without_atime(&handle, 0, len as u32, &ctx).unwrap(), replacement);
    // A verified publication recovered by itself cannot contain B.
    engine.abandon_release(&handle).unwrap();
    root.borrow_mut().filesystem.recovery_policy = RecoveryPolicy::ReadOnly;
    drop((close, image, engine, root));
    let cold = read_only_root(dir.path(), &member);
    assert_eq!(cold.read_file("/pressure").unwrap(), vec![0x55; len]);
    assert_eq!(cold.read_file("/next").unwrap(), base);
}

#[cfg(not(feature = "policy-observation"))]
#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn declined_same_root_cut_restores_both_overwrites_before_retry() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), std::slice::from_ref(&member), "tidefs", PoolRedundancyPolicy::default(),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
    configure(&mut fs);
    fs.set_commit_group_throughput_profile().unwrap();
    let len = (content_chunk_size() as usize).min(4096);
    let first = fs.create_file("/first", 0o644).unwrap().inode_id;
    let last = fs.create_file("/last", 0o644).unwrap().inode_id;
    fs.write_file("/first", 0, &vec![0x31; len]).unwrap();
    fs.write_file("/last", 0, &vec![0x32; len]).unwrap();
    fs.sync_all().unwrap();
    let root = SharedPoolDatasetOwner::new(fs);
    let fence = File::create(dir.path().join("provider-claim")).unwrap();
    flock(&fence, FlockOperation::LockShared).unwrap();
    root.join_host_io(fence, Some(1), true).unwrap();
    let host = root.host_io().unwrap();
    let ctx = RequestCtx { uid: 0, gid: 0, pid: 1, umask: 0o022, groups: vec![0] };
    let engine = crate::vfs_engine_impl::VfsLocalFileSystem::from_shared_filesystem(root.clone());
    let b = engine.open(first, 0o2, &ctx).unwrap();
    let a = engine.open(last, 0o2, &ctx).unwrap();
    assert_eq!(engine.write(&b, 0, &vec![0x41; len], &ctx).unwrap() as usize, len);
    assert_eq!(engine.write(&a, 0, &vec![0x42; len], &ctx).unwrap() as usize, len);
    let HostedClosePost::Posted(mut prefix) = root.post_hosted_close(first).unwrap() else { panic!("missing prefix"); };
    // Existing files need predecessor reads before the two installs.
    // Leave the prefix terminal with the caller until both have posted.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !root.borrow().store.pool().host_selector_busy() {
        assert!(Instant::now() < deadline);
        if let Some(fd) = prefix.readiness() { await_fd(fd); }
        assert!(matches!(root.collect_hosted_close(&mut prefix, true).unwrap(),
            HostedClosePoll::Busy | HostedClosePoll::Pending));
    }
    let HostedClosePost::Posted(mut later) = root.post_hosted_close(last).unwrap() else { panic!("missing install"); };
    while later.install_readiness().is_none() {
        assert!(Instant::now() < deadline);
        if let Some(fd) = later.readiness() { await_fd(fd); }
        assert!(matches!(root.collect_hosted_close(&mut later, true).unwrap(),
            HostedClosePoll::Busy | HostedClosePoll::Pending));
    }
    await_fd(later.install_readiness().unwrap());
    assert!(later.reap_install().unwrap());
    await_fd(prefix.readiness().unwrap());
    assert!(matches!(root.collect_hosted_close(&mut prefix, true).unwrap(), HostedClosePoll::Ready(_)));
    drop(prefix);
    let snapshot = || {
        let owner = root.borrow();
        let fs = &owner.filesystem;
        let delta = fs.mutation_delta.as_ref().unwrap();
        assert!(delta.old_extent_allocator.separates_pair(first.get(), last.get()));
        assert!(fs.pending_permits.contains_key(&first) && fs.pending_permits.contains_key(&last));
        assert!(owner.has_buffered_file_state(last) && !owner.has_buffered_file_state(first));
        assert!(owner.inode_has_pending_sync_work(first) && owner.inode_has_pending_sync_work(last));
        (fs.commit_group.current_commit_group(), fs.commit_group.dirty_bytes, fs.commit_group.dirty_ops,
            fs.dirty_set.dirty_op_count, fs.dirty_set.metadata_ops, fs.state.generation,
            fs.state.space_accounting.clone(), fs.buffered_space[&last].claim.reserved_bytes(),
            delta.old_inodes.clone(), fs.state.inodes[&last].clone(), owner.store.generation())
    };
    let old_queue = {
        let owner = root.borrow();
        let mut queue = owner.filesystem.reclaim_queue.lock().unwrap();
        let old = queue.clone();
        for i in 0..4096_u64 {
            let key = ObjectKey::from_name(i.to_le_bytes());
            queue.insert(ReclaimQueueEntry::new(ReclaimObjectKey(*key.as_bytes()), -1,
                ReclaimQueueFamily::FilesystemMetadata));
            if queue.encoded_len() > 64 * 1024 { break; }
        }
        assert!(queue.encoded_len() > 64 * 1024);
        old
    };
    let before = snapshot();
    let media = std::fs::read(&member).unwrap();
    assert!(root.post_before_file_close(first, first).unwrap().is_none());
    assert!(root.post_before_file_close(first, last).unwrap().is_none());
    assert!(!host.checkpoint_active() && !host.lost() && host.installing());
    assert!(std::fs::read(&member).unwrap() == media);
    assert_eq!(snapshot(), before);
    *root.borrow().filesystem.reclaim_queue.lock().unwrap() = old_queue;
    let Some(HostedStep::Pending(mut sync)) = root.post_before_file_close(first, last).unwrap()
        else { panic!("retry did not post the same prefix"); };
    assert!(matches!(root.collect_hosted_close(&mut later, true).unwrap(), HostedClosePoll::Busy));
    for selected in [false, true] {
        await_fd(sync.readiness().unwrap());
        let step = sync.collect().unwrap();
        assert!(if selected { matches!(step, HostedStep::Complete) } else { matches!(step, HostedStep::Pending(())) });
    }
    let owner = root.borrow();
    let fs = &owner.filesystem;
    assert_eq!(fs.pending_permits.keys().copied().collect::<Vec<_>>(), [last]);
    assert_eq!(fs.mutation_delta.as_ref().unwrap().old_inodes.keys().copied().collect::<Vec<_>>(), [last]);
    assert_eq!(fs.state.inodes[&last], before.9);
    assert_eq!(fs.buffered_space[&last].claim.reserved_bytes(), before.7);
    drop(owner);
    // A reuses the already completed WRITE but still needs to finish
    // its ordered publication. No fresh preparation or install is valid.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline);
        if let Some(fd) = later.readiness() { await_fd(fd); }
        match root.collect_hosted_close(&mut later, true).unwrap() {
            HostedClosePoll::Ready(_) => break,
            HostedClosePoll::Pending => (),
            _ => panic!("the original install must rejoin, not restart"),
        }
    }
    drop((later, sync));
    root.borrow_mut().sync_all().unwrap();
    engine.abandon_release(&a).unwrap();
    engine.abandon_release(&b).unwrap();
    root.borrow_mut().filesystem.recovery_policy = RecoveryPolicy::ReadOnly;
    drop((engine, root));
    let cold = read_only_root(dir.path(), &member);
    assert_eq!(cold.read_file("/first").unwrap(), vec![0x41; len]);
    assert_eq!(cold.read_file("/last").unwrap(), vec![0x42; len]);
}
