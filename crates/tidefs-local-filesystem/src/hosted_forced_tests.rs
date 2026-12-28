// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::hosted_close::{HostedClosePoll, HostedClosePost};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{flock, FlockOperation};
use std::fs::File;
use std::time::Duration;

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn forced_close_selects_materialized_prefix_without_releasing_suffix_waiter() {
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
    let root = SharedPoolDatasetOwner::new(fs);
    let claim = File::create(dir.path().join("provider-claim")).unwrap();
    flock(&claim, FlockOperation::LockShared).unwrap();
    root.borrow().store.pool().admit_fixture_host(claim).unwrap();
    root.join_host_io(Some(1), true).unwrap();
    let (group, waiter) = {
        let mut owner = root.borrow_mut();
        owner.write_file("/a", 0, &vec![0x31; len]).unwrap();
        owner.write_file("/b", 0, &vec![0x41; len]).unwrap();
        owner.set_max_uncommitted_mutations(1).unwrap();
        (owner.filesystem.commit_group.current_commit_group().0, owner.filesystem.sync_gate.prepare_syncfs())
    };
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
    assert!(owner.has_buffered_file_state(b), "the accepted later file must not join this cut");
    assert_eq!(owner.read_file("/b").unwrap(), vec![0x41; len]);
    assert!(!waiter.is_finished(), "the preexisting mount waiter still covers b");
    assert!(owner.filesystem.mutation_delta.as_ref().is_some_and(|delta| delta.hosted_successor),
        "the deferred buffer keeps its rebased rollback");
    owner.fsync_all().unwrap();
    assert!(waiter.is_finished());
    waiter.wait().unwrap();
}
