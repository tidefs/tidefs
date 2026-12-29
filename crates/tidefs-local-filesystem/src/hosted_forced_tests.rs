// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::hosted_close::{HostedClosePoll, HostedClosePost};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{flock, FlockOperation};
use std::fs::File;
use std::time::Duration;

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn forced_close_selects_only_installed_files_in_either_admission_order() {
    for earlier in [false, true] { forced_cut(earlier, true); }
    // Without an idle consumer the synchronous service is mandatory.
    forced_cut(true, false);
}

fn pair(idle: bool, allocator_policy: LocalStorageAllocatorPolicy) -> (tempfile::TempDir, SharedPoolDatasetOwner, InodeId, InodeId, usize) {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = crate::hosted_sibling_tests::open_member(dir.path(), &member, allocator_policy, RecoveryPolicy::default());
    fs.stop_background_scheduler();
    fs.set_auto_commit(false).unwrap();
    fs.set_write_buffer_flush_threshold_bytes(1 << 20).unwrap();
    fs.set_commit_group_throughput_profile().unwrap();
    let a = fs.create_file("/a", 0o644).unwrap().inode_id;
    let b = fs.create_file("/b", 0o644).unwrap().inode_id;
    let len = (content_chunk_size() as usize).min(4096);
    let old = vec![0x21; len];
    fs.write_file("/a", 0, &old).unwrap();
    fs.write_file("/b", 0, &old).unwrap();
    fs.sync_all().unwrap();
    if idle { fs.enable_idle_reclaim(); }
    let root = SharedPoolDatasetOwner::new(fs);
    let claim = File::create(dir.path().join("provider-claim")).unwrap();
    flock(&claim, FlockOperation::LockShared).unwrap();
    root.borrow().store.pool().admit_fixture_host(claim).unwrap();
    root.join_host_io(Some(1), true).unwrap();
    (dir, root, a, b, len)
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn whole_overwrites_share_one_placement_without_grouping_a_real_close() {
    use tidefs_local_object_store::host_io::Lane;
    use crate::{FileRequirement, HostedStep};
    let (_dir, root, a, b, len) = pair(true, LocalStorageAllocatorPolicy::pool_backed());
    let host = root.host_io().unwrap();
    // Attaching the mounted budget discarded the uncharged rows. Even
    // bytes published by this process cannot authorize an offer yet.
    {
        let mut owner = root.borrow_mut();
        owner.write_file("/a", 0, &vec![0x31; len]).unwrap();
        owner.write_file("/b", 0, &vec![0x41; len]).unwrap();
        assert!(owner.filesystem.complete_overwrites(b));
    }
    assert!(FileRequirement::new(false).offer(&root, b).unwrap().is_none());
    assert!(!root.dependencies.materializing(root.dataset));
    root.borrow_mut().fsync_all().unwrap();
    let prior = root.borrow().filesystem.state.space_accounting.counters().physical_used_bytes;
    for (datasync, value) in [(false, 0), (true, 0x81), (false, 0x82)] {
        let sync = FileRequirement::new(datasync);
        let image = vec![value; len];
        let other = vec![value + 1; len];
        let (epoch, generation, waiter) = {
            let mut owner = root.borrow_mut();
            owner.write_file("/a", 0, &image).unwrap();
            owner.write_file("/b", 0, &other).unwrap();
            assert!(owner.filesystem.complete_overwrites(b));
            for id in [a, b] {
                let base = &owner.filesystem.buffered_write_base_records[&id];
                assert!(owner.replacement_leaf(base).is_some(), "missing checked pair for {id:?} before {value}");
            }
            (owner.filesystem.commit_group.current_commit_group().0, owner.store.generation(),
                owner.filesystem.sync_gate.prepare_syncfs())
        };
        let port = host.reserve(Lane::Barrier).unwrap().unwrap();
        assert!(sync.offer(&root, b).unwrap().is_none());
        assert!(!root.dependencies.materializing(root.dataset));
        drop(port);
        let mut work = sync.offer(&root, b).unwrap().expect("one graph containing the last row");
        assert_eq!(work.pending_body_is_grouped(), Some(true));
        assert!(root.dependencies.materializing(root.dataset));
        assert!(matches!(root.post_hosted_close(a).unwrap(), HostedClosePost::WaitForPublication));
        assert!(!waiter.is_finished());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline);
            if let Some(fd) = work.readiness() {
                let mut fds = [PollFd::new(&fd, PollFlags::IN)];
                assert_eq!(poll(&mut fds, Some(&Timespec { tv_sec: 1, tv_nsec: 0 })).unwrap(), 1);
            }
            if matches!(work.collect().unwrap(), HostedStep::Complete) { break; }
        }
        assert!(waiter.is_finished());
        waiter.wait().unwrap();
        assert!(!root.dependencies.materializing(root.dataset));
        let owner = root.borrow();
        assert_eq!(owner.store.generation(), generation + 1);
        assert_eq!(owner.filesystem.commit_group.last_commit_log.as_ref().unwrap().commit_group.0, epoch);
        assert_eq!(owner.filesystem.state.space_accounting.counters().physical_used_bytes, prior);
        assert!(owner.filesystem.write_buffers.is_empty() && owner.filesystem.buffered_space.is_empty());
        // Do not change atime (or accidentally supply the next layout).
        for id in [a, b] {
            let record = &owner.filesystem.state.inodes[&id];
            assert!(owner.replacement_leaf(record).is_some(), "zero over data is not a hole");
        }
    }
    let owner = root.borrow();
    assert_eq!(owner.read_file("/a").unwrap(), vec![0x82; len]);
    assert_eq!(owner.read_file("/b").unwrap(), vec![0x83; len]);
}

fn forced_cut(earlier: bool, idle: bool) {
    let (_dir, root, a, b, len) = pair(idle, LocalStorageAllocatorPolicy::default());
    let (group, waiter) = {
        let mut owner = root.borrow_mut();
        let mut writes = [("/a", 0x31), ("/b", 0x41)];
        if earlier { writes.reverse(); }
        for (path, byte) in writes { owner.write_file(path, 0, &vec![byte; len]).unwrap(); }
        owner.set_max_uncommitted_mutations(1).unwrap();
        (owner.filesystem.commit_group.current_commit_group().0, owner.filesystem.sync_gate.prepare_syncfs())
    };
    let (version, installed, clock) = {
        let owner = root.borrow();
        let state = &owner.filesystem.state;
        (state.inodes[&b].data_version, state.inodes[&a].data_version, state.generation)
    };
    assert_eq!(version < installed, earlier);
    let HostedClosePost::Posted(mut close) = root.post_hosted_close(a).unwrap() else { panic!("expected a hosted close"); };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline);
        if let Some(fd) = close.readiness() {
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            assert_eq!(poll(&mut fds, Some(&Timespec { tv_sec: 1, tv_nsec: 0 })).unwrap(), 1);
        }
        match root.collect_hosted_close(&mut close, true).unwrap() {
            HostedClosePoll::Ready(_) => break,
            HostedClosePoll::Busy | HostedClosePoll::Pending => assert!(!waiter.is_finished()),
            _ => panic!("forced close must not replay via a guarded CLOSE"),
        }
    }
    let mut owner = root.borrow_mut();
    assert!(owner.filesystem.forced_group.is_none());
    assert_eq!(owner.filesystem.commit_group.last_commit_log.as_ref().unwrap().commit_group.0, group);
    assert!(!owner.has_buffered_file_state(a));
    if !idle {
        assert!(!owner.has_buffered_file_state(b), "a hard reclaim turn cannot be deferred");
        assert_eq!(owner.read_file("/b").unwrap(), vec![0x41; len]);
        assert!(!waiter.is_finished(), "the forced cut does not acknowledge the final member sync");
        owner.fsync_all().unwrap();
        assert!(waiter.is_finished());
        waiter.wait().unwrap();
        return;
    }
    assert!(owner.has_buffered_file_state(b), "a file without a close tick must stay open");
    let fs = &owner.filesystem;
    let delta = fs.mutation_delta.as_ref().unwrap();
    assert_eq!(delta.old_generation, installed);
    assert_eq!(delta.old_space_accounting, delta.old_dataset_capacity.committed_accounting);
    let mut live = delta.old_space_accounting.clone();
    live.track_physical_write(len as u64);
    assert_eq!(fs.state.space_accounting, live);
    assert_eq!(delta.successor_issued, Some(clock.max(installed + 1)));
    assert_eq!(fs.state.generation, clock.max(installed + 1));
    assert_eq!(fs.state.inodes[&b].data_version, version);
    assert_eq!(fs.dirty_set.dirty_inodes[&b].inherited, 1);
    assert_eq!(fs.commit_group.dirty_ops, 1);
    assert_eq!(fs.commit_group.dirty_bytes, len as u64);
    assert_eq!(owner.read_file("/b").unwrap(), vec![0x41; len]);
    assert!(!waiter.is_finished(), "the preexisting mount waiter still covers b");
    owner.fsync_all().unwrap();
    assert!(waiter.is_finished());
    waiter.wait().unwrap();
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn orphan_observation_during_directory_sync_keeps_the_selected_inode_live() {
    use tidefs_background_scheduler::{BackgroundService, ServiceBudget};
    use crate::{BackgroundOrphanReclamation, HostedStep};
    for (after_prepare, replace) in [(false, false), (true, false), (false, true), (true, true)] {
        let (_dir, root, a, b, len) = pair(true, LocalStorageAllocatorPolicy::pool_backed());
        let (mut scan, key, expected) = {
            let mut owner = root.borrow_mut();
            owner.unlink_child_by_inode(ROOT_INODE_ID, b"a", "/a", true).unwrap();
            let key = owner.object_keyspace().orphan_index();
            assert!(matches!(owner.orphan_publication().unwrap(), crate::OrphanPublication::SelectedRows));
            let fs = &owner.filesystem;
            let scan = BackgroundOrphanReclamation::new(fs.orphan_index.clone(), fs.pending_orphan_deletions.clone());
            let bytes = fs.orphan_index.lock().unwrap().encode_log();
            (scan, key, bytes)
        };
        let guard = root.host_io().unwrap().transactions().try_guarded_edit().unwrap();
        let HostedStep::Pending(mut work) = root.post_namespace_sync(Some(ROOT_INODE_ID), guard).unwrap() else {
            panic!("expected a posted directory sync");
        };
        assert!(work.selecting());
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut prepared = false;
        let mut scanned = false;
        loop {
            assert!(Instant::now() < deadline);
            if !scanned && (!after_prepare || prepared) {
                assert_eq!(scan.tick(&ServiceBudget::DEFAULT_TICK).unwrap().processed, 1);
                assert_eq!(root.borrow().reclaim_stats().pending_orphan_deletions, 1);
                if replace {
                    // A real same-size edit must not be mistaken for the
                    // read-only nomination, even after the initial check.
                    let fs = root.borrow();
                    let mut index = fs.orphan_index.lock().unwrap();
                    assert!(index.remove(a.get()) && index.insert(b.get()));
                    assert_eq!(index.encoded_log_size(), Some(expected.len()));
                }
                scanned = true;
            }
            let fd = work.readiness().unwrap();
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            assert_eq!(poll(&mut fds, Some(&Timespec { tv_sec: 5, tv_nsec: 0 })).unwrap(), 1);
            match work.collect() {
                Ok(HostedStep::Complete) => {
                    assert!(!replace, "a different marker cannot be acknowledged");
                    break;
                }
                Ok(HostedStep::Pending(_)) => prepared = true,
                Ok(HostedStep::Busy) => (),
                Err(Errno::EIO) if replace && scanned => {
                    assert!(root.hosted_import_fenced());
                    break;
                }
                Err(error) => panic!("directory sync failed after_prepare={after_prepare} scanned={scanned}: {error:?}"),
            }
        }
        assert!(scanned);
        if replace {
            assert!(root.hosted_import_fenced(), "acknowledged a different marker");
            continue;
        }
        let mut owner = root.borrow_mut();
        assert!(!owner.mutation_requires_reopen());
        assert_eq!(owner.read_file_range_by_inode(a, 0, len).unwrap(), vec![0x21; len]);
        assert!(owner.store.pool().can_project_absent_data(key).unwrap());
        assert_eq!(owner.orphan_index.lock().unwrap().encode_log(), expected);
        assert!(owner.finalize_orphan_inode(a).unwrap());
        owner.sync_all().unwrap();
        assert!(!owner.inode_id_is_allocated(a));
        assert_eq!(owner.reclaim_stats().pending_orphan_deletions, 0);
        assert!(owner.orphan_index.lock().unwrap().is_empty());
        assert!(owner.store.pool().can_project_absent_data(key).unwrap());
        assert_eq!(owner.read_file("/b").unwrap(), vec![0x21; len]);
    }
}
