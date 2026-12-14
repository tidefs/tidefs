// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tidefs_local_filesystem::{
    vfs_engine_impl::VfsLocalFileSystem, LocalFileSystem, RootAuthenticationKey,
};
use tidefs_local_object_store::{pool::foreground_read_service_probe::serve_reads, StoreOptions};

use tidefs_local_filesystem::RecoveryPolicy;
use tidefs_local_object_store::{
    pool::checkpoint_service_probe::{serve, ProbeBarrier},
    PoolRedundancyPolicy,
};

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
    let root = PathBuf::from(std::env::var_os("TIDEFS_TEST_SHARED_READ_DIR").unwrap());
    assert!(root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("tidefs-read."));
    assert!(root.is_dir());
    root
}

#[test]
#[ignore = "exec entry point for the private shared byte service"]
fn shared_read_provider() {
    let root = sandbox();
    if std::env::var_os("TIDEFS_TEST_SHARED_READ_LOSS").is_some() {
        serve_reads(
            &root.join("reader"),
            4,
            || await_marker(&root.join("release")),
            || {
                std::fs::File::create_new(root.join("held"))?;
                await_marker(&root.join("predecessor"))
            },
        )
        .unwrap();
        return;
    }
    serve_reads(
        &root.join("reader"),
        4,
        || {
            std::fs::File::create_new(root.join("held"))?;
            await_marker(&root.join("release"))
        },
        || Ok(()),
    )
    .unwrap();
}

#[test]
#[ignore = "exec entry point for the separate member-sync service"]
fn shared_read_checkpoint_provider() {
    let root = sandbox();
    serve(&root.join("checkpoint"), 1, || {
        std::fs::File::create_new(root.join("sync-held"))?;
        await_marker(&root.join("sync-release"))
    })
    .unwrap();
}

#[test]
#[ignore = "exec entry point for a third read reservation"]
fn shared_read_capacity() {
    let root = sandbox();
    let expect_grant = std::env::var_os("TIDEFS_TEST_EXPECT_GRANT").is_some();
    assert_eq!(
        Reservation::reserve(&root.join("reader"))
            .unwrap()
            .is_some(),
        expect_grant
    );
    eprintln!("host read grant={expect_grant}");
}

#[test]
#[ignore = "exec entry point for an independently owned native reader mount"]
fn shared_read_mount() {
    let root = sandbox();
    let role = std::env::var("TIDEFS_TEST_SHARED_READ_ROLE").unwrap();
    let (own, left, byte) = match role.as_str() {
        "left" => (root.join("left"), true, 0x31),
        "right" => (root.join("right"), false, 0x65),
        _ => panic!("unknown read mount role"),
    };
    let damage = std::env::var_os("TIDEFS_TEST_SHARED_READ_DAMAGE").is_some() && !left;
    let lose = left && std::env::var_os("TIDEFS_TEST_SHARED_READ_LOSS").is_some();
    let mode = if lose {
        ReadProbe::HoldAfterReplyLoss
    } else if left {
        ReadProbe::Hold
    } else if damage {
        ReadProbe::Damage
    } else {
        ReadProbe::Fetch
    };
    let overlap = std::env::var_os("TIDEFS_TEST_SHARED_READ_AND_SYNC").is_some();
    std::fs::create_dir(&own).unwrap();
    let member = own.join("device.img");
    std::fs::File::create_new(&member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let devices = std::slice::from_ref(&member);
    let options = StoreOptions::default();
    let auth = RootAuthenticationKey::demo_key();
    let mut fs =
        LocalFileSystem::open_with_block_devices(&own, devices, options.clone(), auth).unwrap();
    fs.prepare_native_checkpoint_probe();
    let target_inode = fs.create_file("/selected", 0o640).unwrap().inode_id;
    let peer_inode = fs.create_file("/peer", 0o640).unwrap().inode_id;
    let writer_inode = if overlap && left {
        let inode = fs.create_file("/writer", 0o640).unwrap().inode_id;
        fs.write_file("/writer", 0, &[0x23; 4096]).unwrap();
        Some(inode)
    } else {
        None
    };
    fs.write_file(
        "/selected",
        0,
        &[
            vec![0xdb; 128 << 10],
            vec![byte; 128 << 10],
            vec![0xec; 128 << 10],
        ]
        .concat(),
    )
    .unwrap();
    fs.write_file("/peer", 0, &[0x59; 4096]).unwrap();
    fs.sync_all().unwrap();
    fs.set_auto_commit(false).unwrap();
    let mut engine = VfsLocalFileSystem::new(fs);
    engine
        .set_timestamp_policy(tidefs_inode_attributes::timestamp::TimestampPolicy::Noatime)
        .unwrap();
    let owner = engine.shared_pool_owner();
    let tracker = owner.borrow().clone_writeback_range_tracker().unwrap();
    let mut adapter = FuseVfsAdapter::new(Box::new(engine))
        .unwrap()
        .with_writeback_cache_disabled()
        .with_writeback_range_tracker(tracker)
        .with_coherency_profile(crate::coherency_profile::CoherencyProfile::Strict)
        .with_timestamp_policy(TimestampPolicy::NoAtime);
    let reserved = Reservation::reserve(&root.join("reader"))
        .unwrap()
        .expect("independent reader grant");
    if let Some(inode) = writer_inode {
        let reservation = Reservation::reserve(&root.join("checkpoint"))
            .unwrap()
            .expect("separate sync grant");
        adapter.native_checkpoint_probe = Some(native_checkpoint_probe::Probe::host_checkpoint(
            owner.clone(),
            inode,
            peer_inode,
            reservation,
            ProbeBarrier::Hold,
        ));
    }
    adapter.foreground_read_probe = Some(Probe {
        owner,
        inode: target_inode,
        admission: Admission::Reserved(Some(reserved)),
        mode,
        checkpoint_inode: writer_inode,
        waiting: None,
        running: None,
        timings: None,
    });
    let mount = own.join("mount");
    std::fs::create_dir(&mount).unwrap();
    let session = fuser::spawn_mount2(
        adapter,
        &mount,
        &[fuser::MountOption::FSName(format!(
            "tidefs-shared-read-{role}"
        ))],
    )
    .unwrap();
    assert!(session.wait_until_initialized(WAIT).unwrap());
    let target = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECT)
        .open(mount.join("selected"))
        .unwrap();
    let peer = std::fs::File::open(mount.join("peer")).unwrap();
    let writer = writer_inode.map(|_| {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(mount.join("writer"))
            .unwrap();
        file.write_all_at(&[0x97; 4096], 0).unwrap();
        file
    });
    let check_reopened = |expected| {
        let reopened = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &own,
            devices,
            "tidefs",
            PoolRedundancyPolicy::default(),
            options.clone(),
            auth,
            RecoveryPolicy::ReadOnly,
        )
        .unwrap();
        assert_eq!(reopened.read_file("/writer").unwrap(), &[expected; 4096]);
        assert_eq!(
            reopened.read_file("/selected").unwrap()[128 << 10..256 << 10],
            vec![byte; 128 << 10]
        );
    };
    if !left {
        std::fs::File::create_new(root.join("right-ready")).unwrap();
        await_marker(&root.join("run-right")).unwrap();
    }
    let (completed, outcome) = mpsc::sync_channel(1);
    let worker = std::thread::spawn(move || {
        // FUSE checks sector-aligned offset and length, not buffer address.
        let mut bytes = vec![0xd3; 128 << 10];
        let result = target.read_at(&mut bytes, 128 << 10);
        eprintln!("foreground client returned {:?}", result);
        completed.send((result, bytes)).unwrap();
        target
    });
    let mut observation = None;
    if left {
        await_marker(&root.join("held")).unwrap();
        let mut bytes = [0; 4096];
        peer.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(bytes, [0x59; 4096]);
        if !lose {
            assert!(matches!(outcome.try_recv(), Err(mpsc::TryRecvError::Empty)));
        }
        std::fs::File::create_new(root.join("left-progress")).unwrap();
        if let Some(file) = &writer {
            await_marker(&root.join("run-sync")).unwrap();
            let (done, reply) = mpsc::sync_channel(1);
            let file = file.try_clone().unwrap();
            let sync = std::thread::spawn(move || {
                done.send(file.sync_all()).unwrap();
                file // avoid FLUSH or RELEASE waking the receiver
            });
            await_marker(&root.join("sync-held")).unwrap();
            check_reopened(0x23);
            assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
            std::fs::File::create_new(root.join("predecessor")).unwrap();
            if lose {
                observation = Some(outcome.recv_timeout(WAIT).unwrap());
                assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
                std::fs::File::create_new(root.join("read-lost")).unwrap();
            }
            reply.recv_timeout(WAIT).unwrap().unwrap();
            if !lose {
                assert!(matches!(outcome.try_recv(), Err(mpsc::TryRecvError::Empty)));
            }
            check_reopened(0x97);
            std::fs::File::create_new(root.join("sync-selected")).unwrap();
            await_marker(&root.join("right-done")).unwrap();
            drop(sync.join().unwrap());
        } else {
            await_marker(&root.join("right-done")).unwrap();
        }
    }
    let (result, bytes) = observation.unwrap_or_else(|| outcome.recv_timeout(WAIT).unwrap());
    if damage || lose {
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
        assert_eq!(bytes, vec![0xd3; 128 << 10]);
    } else {
        assert_eq!(result.unwrap(), 128 << 10);
        assert_eq!(bytes, vec![byte; 128 << 10]);
    }
    drop((peer, writer, worker.join().unwrap()));
    if lose {
        let (done, ended) = mpsc::sync_channel(1);
        let teardown = std::thread::spawn(move || done.send(session.join()).unwrap());
        assert!(matches!(
            ended.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        std::fs::File::create_new(root.join("read-draining")).unwrap();
        ended.recv_timeout(WAIT).unwrap().unwrap();
        teardown.join().unwrap();
    } else {
        session.join().unwrap();
    }
    if left && overlap {
        check_reopened(0x97);
    }
    if !left {
        assert!(
            !root.join("release").exists(),
            "right must return while left is held"
        );
        std::fs::File::create_new(root.join("right-done")).unwrap();
    }
    eprintln!(
        "Pool PID {} {role} remote read exact; damage={damage} loss={lose}",
        std::process::id()
    );
}

const READ_BYTES: usize = 128 << 10;
const WARM: usize = 32;
const SAMPLES: usize = 512;
const SLOTS: usize = 8;

#[test]
#[ignore = "exec entry point for the repeated-read benchmark service"]
fn repeated_read_provider() {
    let root = sandbox();
    let clients = if root.join("capacity").exists() {
        2 + 1 + 8
    } else {
        WARM + SAMPLES
    };
    serve_reads(
        &root.join("reader"),
        clients,
        || {
            Err(io::Error::other(
                "repeated reads must not use a worker hold mode",
            ))
        },
        || Err(io::Error::other("unexpected early source loss")),
    )
    .unwrap();
}

#[test]
#[ignore = "exec entry point holding the read service at capacity"]
fn repeated_read_reserve_both_slots() {
    let root = sandbox();
    let grants = (0..2)
        .map(|_| Reservation::reserve(&root.join("reader")).unwrap().unwrap())
        .collect::<Vec<_>>();
    std::fs::File::create_new(root.join("at-capacity")).unwrap();
    await_marker(&root.join("free-slots")).unwrap();
    drop(grants);
}

#[test]
#[ignore = "exec entry point for matched mounted read latency samples"]
fn repeated_read_mount() {
    let root = sandbox();
    let mode = std::env::var("TIDEFS_TEST_REPEATED_READ_MODE").unwrap();
    let remote = match mode.as_str() {
        "local" => false,
        "service" | "capacity" => true,
        _ => panic!("unknown read mode"),
    };
    let member = root.join("device.img");
    std::fs::File::create_new(&member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        &root,
        &[member],
        StoreOptions::default(),
        RootAuthenticationKey::demo_key(),
    )
    .unwrap();
    fs.prepare_native_checkpoint_probe();
    let inode = fs.create_file("/read", 0o640).unwrap().inode_id;
    let mut expected = Vec::with_capacity(SLOTS * READ_BYTES);
    for i in 0..SLOTS {
        expected.resize((i + 1) * READ_BYTES, 0x31 + i as u8);
    }
    fs.write_file("/read", 0, &expected).unwrap();
    fs.sync_all().unwrap();
    fs.set_auto_commit(false).unwrap();
    let mut engine = VfsLocalFileSystem::new(fs);
    engine
        .set_timestamp_policy(tidefs_inode_attributes::timestamp::TimestampPolicy::Noatime)
        .unwrap();
    let owner = engine.shared_pool_owner();
    let mut adapter = FuseVfsAdapter::new(Box::new(engine))
        .unwrap()
        .with_writeback_cache_disabled()
        .with_coherency_profile(crate::coherency_profile::CoherencyProfile::Strict)
        .with_timestamp_policy(TimestampPolicy::NoAtime);
    if remote {
        adapter.foreground_read_probe = Some(Probe {
            owner,
            inode,
            admission: Admission::OnDemand(root.join("reader")),
            mode: ReadProbe::Fetch,
            checkpoint_inode: None,
            waiting: None,
            running: None,
            timings: Some(Timings::default()),
        });
    }
    let mount = root.join("mount");
    std::fs::create_dir(&mount).unwrap();
    let session = fuser::spawn_mount2(
        adapter,
        &mount,
        &[fuser::MountOption::FSName(format!(
            "tidefs-repeated-read-{mode}"
        ))],
    )
    .unwrap();
    assert!(session.wait_until_initialized(WAIT).unwrap());
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECT)
        .open(mount.join("read"))
        .unwrap();
    let mut actual = vec![0xd3; READ_BYTES];
    if mode == "capacity" {
        await_marker(&root.join("at-capacity")).unwrap();
        assert_eq!(
            file.read_at(&mut actual, 0).unwrap_err().raw_os_error(),
            Some(libc::EAGAIN)
        );
        assert!(actual.iter().all(|&b| b == 0xd3));
        // Gate on a separate check that the service has accepted another
        // connection (the runner frees both held reservation processes).
        std::fs::File::create_new(root.join("read-refused")).unwrap();
        await_marker(&root.join("retry")).unwrap();
    }
    let mut samples = Vec::with_capacity(SAMPLES);
    let (warm, count) = if mode == "capacity" {
        (0, 8)
    } else {
        (WARM, SAMPLES)
    };
    for i in 0..warm + count {
        let offset = (i % SLOTS) * READ_BYTES;
        let began = Instant::now();
        let n = file.read_at(&mut actual, offset as u64).unwrap();
        let elapsed = began.elapsed();
        assert_eq!(n, READ_BYTES);
        assert_eq!(actual, expected[offset..offset + READ_BYTES]);
        if i >= warm {
            samples.push(elapsed.as_nanos());
        }
    }
    drop(file);
    session.join().unwrap();
    let sum: u128 = samples.iter().sum();
    samples.sort_unstable();
    let percentile = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
    eprintln!("read sample mode={mode} n={} bytes={READ_BYTES} p50_ns={} p95_ns={} p99_ns={} total_ns={sum}",
        samples.len(), percentile(50), percentile(95), percentile(99));
}
