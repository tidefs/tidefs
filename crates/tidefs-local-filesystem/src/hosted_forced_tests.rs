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

fn forced_cut(earlier: bool, idle: bool) {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), std::slice::from_ref(&member), "tidefs", PoolRedundancyPolicy::default(),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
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
