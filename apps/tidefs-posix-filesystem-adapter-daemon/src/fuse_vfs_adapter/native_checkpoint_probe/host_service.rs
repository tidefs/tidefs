// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::path::{Path, PathBuf};
use tidefs_local_object_store::pool::checkpoint_service_probe::serve;

const WAIT: Duration = Duration::from_secs(8);

fn await_marker(path: &Path) -> io::Result<()> {
    let deadline = Instant::now() + WAIT;
    while !path.exists() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                path.display().to_string(),
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

fn sandbox() -> PathBuf {
    let root = PathBuf::from(std::env::var_os("TIDEFS_TEST_SHARED_CHECKPOINT_DIR").unwrap());
    assert!(root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("tidefs-share."));
    assert!(root.is_dir());
    root
}

#[test]
#[ignore = "exec entry point for the private shared member service"]
fn shared_checkpoint_host_provider() {
    let root = sandbox();
    serve(&root.join("provider"), 4, || {
        std::fs::File::create_new(root.join("held"))?;
        await_marker(&root.join("release"))
    })
    .unwrap();
}

#[test]
#[ignore = "exec entry point for shared provider reservation checks"]
fn shared_checkpoint_host_capacity() {
    let root = sandbox();
    let expect_grant = std::env::var_os("TIDEFS_TEST_EXPECT_GRANT").is_some();
    let reserved = Reservation::reserve(&root.join("provider")).unwrap();
    assert_eq!(reserved.is_some(), expect_grant);
    eprintln!("shared host reservation granted={expect_grant}");
}

#[test]
#[ignore = "exec entry point for an independently owned Linux mount"]
fn shared_checkpoint_host_mount() {
    let root = sandbox();
    let role = std::env::var("TIDEFS_TEST_SHARED_CHECKPOINT_ROLE").unwrap();
    let (own, held, before, after) = match role.as_str() {
        "left" => (root.join("left"), true, 0x31, 0x41),
        "right" => (root.join("right"), false, 0x35, 0x45),
        _ => panic!("unknown mount role"),
    };
    let lose = held && std::env::var_os("TIDEFS_TEST_SHARED_CHECKPOINT_LOSS").is_some();
    let barrier = match (held, lose) {
        (true, true) => ProbeBarrier::HoldAfterReplyLoss,
        (true, false) => ProbeBarrier::Hold,
        (false, _) => ProbeBarrier::Sync,
    };
    std::fs::create_dir(&own).unwrap();
    let member = own.join("device.img");
    std::fs::File::create_new(&member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let devices = std::slice::from_ref(&member);
    let auth = RootAuthenticationKey::demo_key();
    let options = StoreOptions::default();
    let mut fs =
        LocalFileSystem::open_with_block_devices(&own, devices, options.clone(), auth).unwrap();
    fs.prepare_native_checkpoint_probe();
    let inode = fs.create_file("/selected", 0o640).unwrap().inode_id;
    let peer = fs.create_file("/peer", 0o640).unwrap().inode_id;
    fs.write_file("/selected", 0, &[before; 4096]).unwrap();
    fs.write_file("/peer", 0, &[0x59; 4096]).unwrap();
    fs.sync_all().unwrap();
    fs.set_auto_commit(false).unwrap();
    let engine = VfsLocalFileSystem::new(fs);
    let owner = engine.shared_pool_owner();
    let tracker = owner.borrow().clone_writeback_range_tracker().unwrap();
    let mut adapter = FuseVfsAdapter::new(Box::new(engine))
        .unwrap()
        .with_writeback_cache_disabled()
        .with_writeback_range_tracker(tracker)
        .with_coherency_profile(crate::coherency_profile::CoherencyProfile::Strict)
        .with_timestamp_policy(TimestampPolicy::NoAtime);
    let reservation = Reservation::reserve(&root.join("provider"))
        .unwrap()
        .expect("shared worker capacity");
    let (admitted_signal, _admitted) = mpsc::sync_channel(1);
    adapter.native_checkpoint_probe = Some(Probe {
        owner: owner.clone(),
        inode,
        peer,
        admitted_signal,
        provider: Provider::Host {
            reservation: Some(reservation),
            in_flight: None,
            barrier,
        },
        turn: None,
        lost: false,
    });
    let mount = own.join("mount");
    std::fs::create_dir(&mount).unwrap();
    let session = fuser::spawn_mount2(
        adapter,
        &mount,
        &[fuser::MountOption::FSName(format!("tidefs-shared-{role}"))],
    )
    .unwrap();
    assert!(session.wait_until_initialized(WAIT).unwrap());
    let target = std::fs::OpenOptions::new()
        .write(true)
        .open(mount.join("selected"))
        .unwrap();
    let peer = std::fs::File::open(mount.join("peer")).unwrap();
    target.write_all_at(&[after; 4096], 0).unwrap();
    if !held {
        std::fs::File::create_new(root.join("right-ready")).unwrap();
        await_marker(&root.join("run-right")).unwrap();
    }
    let (completed, outcome) = mpsc::sync_channel(1);
    let sync_file = target.try_clone().unwrap();
    let sync = std::thread::spawn(move || {
        completed.send(sync_file.sync_all()).unwrap();
        sync_file
    });
    if held {
        await_marker(&root.join("held")).unwrap();
        let pending = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &own,
            devices,
            "tidefs",
            PoolRedundancyPolicy::default(),
            options.clone(),
            auth,
            RecoveryPolicy::ReadOnly,
        )
        .unwrap();
        assert_eq!(pending.read_file("/selected").unwrap(), &[before; 4096]);
        drop(pending);
        let mut bytes = [0; 4096];
        peer.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(bytes, [0x59; 4096]);
        if lose {
            assert_eq!(
                outcome
                    .recv_timeout(WAIT)
                    .unwrap()
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EIO)
            );
            // Socket EOF does not finish the member job. Its Pool still
            // refuses another write and keeps serving existing reads.
            assert_eq!(
                target
                    .write_at(&[0x76; 4096], 0)
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EBUSY)
            );
        } else {
            assert!(matches!(outcome.try_recv(), Err(mpsc::TryRecvError::Empty)));
        }
        std::fs::File::create_new(root.join("left-read")).unwrap();
        await_marker(&root.join("right-selected")).unwrap();
    } else {
        assert!(
            !root.join("release").exists(),
            "right must sync while left's worker is held"
        );
    }
    if !lose {
        outcome.recv_timeout(WAIT).unwrap().unwrap();
    }
    drop((target, peer, sync.join().unwrap()));
    if lose {
        let (done, ended) = mpsc::sync_channel(1);
        let close = std::thread::spawn(move || done.send(session.join()).unwrap());
        assert!(matches!(
            ended.recv_timeout(Duration::from_millis(150)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert!(!root.join("release").exists());
        std::fs::File::create_new(root.join("draining")).unwrap();
        let close_error = ended.recv_timeout(WAIT).unwrap().unwrap_err();
        // Unlike the FSYNC reply, Session wraps teardown errno with context.
        assert_eq!(close_error.kind(), io::ErrorKind::Other);
        assert!(close_error.to_string().contains("FUSE filesystem teardown"));
        close.join().unwrap();
        assert!(owner.borrow().mutation_requires_reopen());
    } else {
        session.join().unwrap();
    }
    drop(owner);
    let reopened = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        &own,
        devices,
        "tidefs",
        PoolRedundancyPolicy::default(),
        options,
        auth,
        RecoveryPolicy::ReadOnly,
    )
    .unwrap();
    assert_eq!(
        reopened.read_file("/selected").unwrap(),
        &[if lose { before } else { after }; 4096]
    );
    assert_eq!(reopened.read_file("/peer").unwrap(), &[0x59; 4096]);
    if !held {
        assert!(!root.join("release").exists());
        std::fs::File::create_new(root.join("right-selected")).unwrap();
    }
    eprintln!(
        "independent Pool process {}: {role} recovered exact bytes; reply_loss={lose}",
        std::process::id()
    );
}
