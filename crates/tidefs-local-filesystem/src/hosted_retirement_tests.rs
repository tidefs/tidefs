// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! The mounted filesystem owner supplies snapshot and queue authority. The
//! real provider supplies the detached WRITE and its selection barriers.
use super::*;
use crate::content::decode_content_layout;
use crate::hosted_close::{HostedClosePoll, HostedClosePost};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{flock, FlockOperation};
use std::fs::File;
use std::os::fd::BorrowedFd;
use tidefs_local_object_store::ObjectLocation;
use tidefs_local_object_store::pool::RawReceiptIdentity;

fn await_fd(fd: BorrowedFd<'_>, deadline: Instant) {
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "hosted I/O deadline");
        let timeout = Timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos() as _ };
        match poll(&mut fds, Some(&timeout)) {
            Err(rustix::io::Errno::INTR) => continue,
            result => assert_eq!(result.unwrap(), 1, "no hosted completion before deadline"),
        }
        assert!(fds[0].revents().contains(PollFlags::IN));
        return;
    }
}

/// Occupy the ordinary prefix selector without changing the test file. At
/// width one, a new WRITE port owner can only be the mounted file close.
fn close_through_detached_grant(shared: &SharedPoolDatasetOwner, inode: InodeId, round: u8) {
    let host = shared.host_io().unwrap();
    let write = || host.activity().find(|&(lane, ..)| lane == "write").unwrap();
    let (_, ports, held, _) = write();
    let (_, installs) = host.write_terminals();
    assert_eq!((ports, held), (1, 0));
    assert!(!host.transactions().checkpoint_active());
    let sentinel = ObjectKey::from_name([b'f', b'e', b'n', b'c', b'e', round]);
    let mut prefix = shared.borrow_mut().store.pool_mut().post_host_file_batch(
        host, &[], sentinel, 64 << 10, |_| b"ordinary test prefix".to_vec(),
    ).unwrap().expect("funded ordinary prefix");
    assert!(shared.borrow_mut().store.pool().host_selector_busy());
    assert!(!host.transactions().checkpoint_active());
    assert_eq!(write().2, 0, "the ordinary prefix uses BARRIER, not WRITE");

    let HostedClosePost::Posted(mut close) = shared.post_hosted_close(inode).unwrap() else {
        panic!("the mounted close must accept a real provider request");
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    for _ in 0..16 {
        if close.install_readiness().is_some() { break; }
        if let Some(fd) = close.readiness() { await_fd(fd, deadline); }
        assert!(matches!(shared.collect_hosted_close(&mut close, true).unwrap(),
            HostedClosePoll::Busy | HostedClosePoll::Pending));
    }
    assert_eq!(write().2, 1, "the filesystem must own a detached WRITE while the prefix stays parked");
    await_fd(close.install_readiness().expect("detached WRITE readiness"), deadline);
    assert!(matches!(shared.collect_hosted_close(&mut close, true).unwrap(), HostedClosePoll::Busy));
    assert_eq!((write().2, host.write_terminals().1), (0, installs + 1));
    assert!(close.readiness().is_none() && host.transactions().installing());
    assert!(shared.borrow().has_buffered_file_state(inode), "the prefix still excludes the logical join");
    await_fd(prefix.readiness(), deadline);
    let joined = shared.borrow_mut().store.pool_mut().collect_host_body(&mut prefix).unwrap().unwrap();
    assert_eq!(joined.object_key, sentinel);
    drop(prefix);

    for _ in 0..8 {
        if let Some(fd) = close.readiness() { await_fd(fd, deadline); }
        match shared.collect_hosted_close(&mut close, true).unwrap() {
            HostedClosePoll::Pending => (),
            HostedClosePoll::Ready(_) => {
                assert_eq!(host.write_terminals().1, installs + 1);
                assert!(!host.transactions().installing());
                return;
            }
            _ => panic!("paid detached placement must not fall back or re-encode"),
        }
    }
    panic!("detached close did not join all its barriers");
}

#[derive(Debug, Eq, PartialEq)]
struct Pair {
    body: ObjectLocation,
    generation: u64,
    identity: RawReceiptIdentity,
}

fn file_pairs(owner: &LocalFileSystem, path: &str) -> Vec<Pair> {
    let record = owner.stat(path).unwrap();
    let space = owner.object_keyspace();
    let parent = space.scope(content_object_key_for_version(record.inode_id, record.data_version));
    let pool = owner.store.pool();
    let (parent_bytes, _) = pool.get_with_current_receipt(DeviceIoClass::Data, parent).unwrap().unwrap();
    let ContentLayout::Chunked(manifest) = decode_content_layout(&parent_bytes).unwrap() else {
        panic!("the provider file must have a chunk and a manifest");
    };
    let mut keys = vec![parent];
    keys.extend(manifest.chunks.iter().filter(|row| !row.is_hole()).map(|row| {
        space.scope(content_chunk_object_key_for_version(record.inode_id, row.data_version, row.chunk_index))
    }));
    assert_eq!(keys.len(), 2, "one bounded data chunk and its manifest");
    let mut pairs: Vec<_> = keys.into_iter().map(|key| {
        let (_, receipt) = pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap().unwrap();
        Pair {
            body: pool.raw_primary_store().location_of(key).unwrap(),
            generation: receipt.generation,
            identity: pool.raw_receipt_identity(DeviceIoClass::Data, key).unwrap(),
        }
    }).collect();
    pairs.sort_by_key(|pair| pair.body.record_offset);
    pairs
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn mounted_snapshot_release_selects_retirement_before_reusing_a_detached_grant() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let open = |policy| LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), std::slice::from_ref(&member), "tidefs", PoolRedundancyPolicy::default(),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), policy,
    ).unwrap();
    let mut fs = open(RecoveryPolicy::default());
    fs.stop_background_scheduler();
    // Match the mounted owner from the start. A standalone synchronous
    // commit may retire the snapshot candidates before the idle probe.
    fs.enable_idle_reclaim();
    fs.set_auto_commit(false).unwrap();
    assert!(!fs.filesystem.dedup_enabled);
    fs.set_write_buffer_flush_threshold_bytes(1 << 20).unwrap();
    let guard = fs.create_file("/guard", 0o644).unwrap().inode_id;
    let subject = fs.create_file("/subject", 0o644).unwrap().inode_id;
    let reuse = fs.create_file("/reuse", 0o644).unwrap().inode_id;
    fs.sync_all().unwrap();
    let shared = SharedPoolDatasetOwner::new(fs);
    let fence = File::create(dir.path().join("provider-claim")).unwrap();
    flock(&fence, FlockOperation::LockShared).unwrap();
    shared.borrow().store.pool().admit_fixture_host(fence).unwrap();
    shared.join_host_io(Some(1), true).unwrap();

    let len = (content_chunk_size() as usize).min(4096);
    let first = vec![0x31; len];
    let second = vec![0x52; len];
    let replacement = vec![0x73; len];
    // Leave an earlier, one-pair sparse manifest. Releasing it alongside
    // the file pays the append floor's strict gain and page alignment.
    shared.borrow_mut().write_file("/guard", 0, &vec![0; len]).unwrap();
    close_through_detached_grant(&shared, guard, 0);
    shared.borrow_mut().write_file("/subject", 0, &first).unwrap();
    close_through_detached_grant(&shared, subject, 1);
    let old = {
        let mut owner = shared.borrow_mut();
        owner.sync_all().unwrap();
        let pairs = file_pairs(&owner, "/subject");
        owner.create_snapshot("retained").unwrap();
        pairs
    };
    shared.borrow_mut().truncate_file("/guard", 0).unwrap();
    shared.borrow_mut().write_file("/subject", 0, &second).unwrap();
    close_through_detached_grant(&shared, subject, 2);
    let live = {
        let mut owner = shared.borrow_mut();
        owner.sync_all().unwrap();
        let live = file_pairs(&owner, "/subject");
        assert!(old.iter().all(|a| live.iter().all(|b| a.body.record_offset != b.body.record_offset)));
        assert_eq!(owner.read_file("/subject").unwrap(), second);
        assert_eq!(owner.extract_snapshot_file_from_open_pool("retained", "/subject").unwrap(), first);
        let protected = owner.collect_canonical_reclaim_protected_keys().unwrap();
        assert!(old.iter().all(|pair| protected.contains(&pair.body.key)), "mounted protection must retain the old placement");
        for pair in &old {
            assert_eq!(owner.store.pool().raw_receipt_identity(DeviceIoClass::Data, pair.body.key), Some(pair.identity));
        }
        owner.delete_snapshot("retained").unwrap();
        owner.sync_all().unwrap();
        let protected = owner.collect_canonical_reclaim_protected_keys().unwrap();
        assert!(old.iter().all(|pair| !protected.contains(&pair.body.key)));
        let queued = owner.filesystem.reclaim_queue.lock().unwrap();
        for pair in &old {
            let entry = queued.get(&ReclaimObjectKey(*pair.body.key.as_bytes())).expect("real snapshot release nominated this pair");
            assert!(entry.is_decrement());
        }
        live
    };

    // Produce the same ordinary pressure as the existing mounted reclaim
    // fixture. Scratch objects never enter a filesystem root and provide no
    // retirement authority for the old file. Stop on the production probe.
    {
        let mut owner = shared.borrow_mut();
        let pool = owner.store.pool_mut();
        let pad = vec![0xa7; 1 << 20];
        for index in 0..40_u8 {
            if pool.has_raw_checkpoint_work_for_files() { break; }
            let key = ObjectKey::from_name([b'p', b'a', b'd', index]);
            pool.put(DeviceIoClass::Data, key, &pad).unwrap();
            assert!(pool.delete_unreachable_data(key).unwrap());
        }
        pool.sync_all().unwrap();
        assert!(pool.has_raw_checkpoint_work_for_files(), "the direct omission path must be due");
        assert!(old.iter().all(|pair| pool.raw_receipt_identity(DeviceIoClass::Data, pair.body.key) == Some(pair.identity)));
    }
    let mut cursor = MountedIdleReclaimCursor::default();
    let mut omitted = false;
    for _ in 0..128 {
        let (slice, _) = shared.try_idle_reclaim_pool_slice(&mut cursor, 64, 256, Duration::from_secs(5))
            .unwrap().expect("one owner with no competing thread");
        let owner = shared.borrow_mut();
        let pool = owner.store.pool();
        if old.iter().all(|pair| pool.raw_primary_store().version_locations_of(pair.body.key).is_empty()) {
            assert!(slice.checkpoint_bytes > 0, "require the selected inventory omission, not a tombstone");
            assert!(old.iter().all(|pair| pool.raw_retirement_slots_empty(pair.body.key)));
            omitted = true;
            break;
        }
        assert!(old.iter().all(|pair| pool.raw_receipt_identity(DeviceIoClass::Data, pair.body.key) == Some(pair.identity)),
            "a serial tombstone or a partial retirement cannot demonstrate this handoff");
    }
    assert!(omitted, "mounted reclaim did not select the original pair omissions");

    // Use the donated bytes before another maintenance turn can replace the
    // runway. Advance the new ordinary stop through a real append, not warm.
    {
        let mut owner = shared.borrow_mut();
        owner.store.pool_mut().put(DeviceIoClass::Data, ObjectKey::from_name(b"new ordinary stop"), b"start").unwrap();
        owner.store.pool_mut().sync_all().unwrap();
        owner.write_file("/reuse", 0, &replacement).unwrap();
    }
    close_through_detached_grant(&shared, reuse, 3);
    let reused = {
        let mut owner = shared.borrow_mut();
        owner.sync_all().unwrap();
        let reused = file_pairs(&owner, "/reuse");
        assert_eq!(file_pairs(&owner, "/subject"), live);
        for (prior, next) in old.iter().zip(&reused) {
            assert_ne!(prior.body.key, next.body.key);
            assert_eq!(prior.body.record_offset, next.body.record_offset, "the fitting detached grant must actually reuse the old address");
            assert!(prior.body.sequence < next.body.sequence);
            assert!(prior.generation < next.generation);
        }
        assert_eq!(owner.read_file("/reuse").unwrap(), replacement);
        reused
    };
    assert!(!shared.host_io().unwrap().lost());
    // Do not run a second writable close/repack between the observed grant
    // and the independent read-only import.
    shared.borrow_mut().filesystem.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(shared);
    let cold = open(RecoveryPolicy::ReadOnly);
    assert!(cold.snapshot_summary("retained").is_err());
    assert_eq!(cold.read_file("/subject").unwrap(), second);
    assert_eq!(cold.read_file("/reuse").unwrap(), replacement);
    for pair in &old { assert!(cold.store.pool().raw_retirement_slots_empty(pair.body.key)); }
    for pair in &reused {
        assert_eq!(cold.store.pool().raw_primary_store().location_of(pair.body.key), Some(pair.body));
    }
}
