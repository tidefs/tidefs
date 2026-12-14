// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::fuse_vfs_adapter::foreground_write_probe::mounts::{sandbox, timing::Input, WAIT};
use std::{
    fs::{File, OpenOptions},
    os::unix::fs::FileExt,
    sync::{atomic::AtomicUsize, mpsc},
    time::Instant,
};
use tidefs_local_filesystem::{
    native_checkpoint_probe::shared_write::encode_body, vfs_engine_impl::VfsLocalFileSystem,
    LocalFileSystem, RecoveryPolicy, RootAuthenticationKey,
};
use tidefs_local_object_store::{
    pool::foreground_write_service_probe::{serve_write_sessions, Codec},
    PoolRedundancyPolicy, StoreOptions,
};

const WARMUP: usize = 8;
const SAMPLES: usize = 64;
const FILES: [&str; 2] = ["/first", "/second"];

#[test]
#[ignore = "exec entry point for matched grouped write timing"]
fn timed_group_provider() {
    serve_write_sessions(
        &sandbox().join("writer"),
        2,
        |_| Err(io::Error::other("timed worker cannot be held")),
        encode_body,
    )
    .unwrap();
}

#[test]
#[ignore = "exec entry point for matched grouped write timing"]
fn timed_group_mount() {
    let root = sandbox();
    let arm = std::env::var("TIDEFS_TEST_WRITE_TIMING_ARM").unwrap();
    assert!(matches!(arm.as_str(), "ordinary" | "shared"));
    let input = Input::current();
    let member = root.join("member.img");
    File::create_new(&member)
        .unwrap()
        .set_len(512 << 20)
        .unwrap();
    let devices = std::slice::from_ref(&member);
    let options = StoreOptions::default();
    let auth = RootAuthenticationKey::demo_key();
    let mut fs =
        LocalFileSystem::open_with_block_devices(&root, devices, options.clone(), auth).unwrap();
    fs.prepare_native_checkpoint_probe();
    let tail = vec![0xec; WRITE_BYTES];
    let inodes = FILES.map(|name| {
        let inode = fs.create_file(name, 0o640).unwrap().inode_id;
        fs.write_file(name, 0, &[vec![0xdb; WRITE_BYTES], tail.clone()].concat())
            .unwrap();
        inode
    });
    fs.sync_all().unwrap();
    let initial_root = fs.shared_write_selected_root().unwrap();
    fs.set_auto_commit(false).unwrap();
    let mut engine = VfsLocalFileSystem::new(fs);
    engine
        .set_timestamp_policy(tidefs_inode_attributes::timestamp::TimestampPolicy::Noatime)
        .unwrap();
    let mut owner = engine.shared_pool_owner();
    owner.enable_shared_write_zstd().unwrap();
    let tracker = owner.borrow().clone_writeback_range_tracker().unwrap();
    let mut adapter = FuseVfsAdapter::new(Box::new(engine))
        .unwrap()
        .with_writeback_cache_disabled()
        .with_writeback_range_tracker(tracker)
        .with_coherency_profile(crate::coherency_profile::CoherencyProfile::Strict)
        .with_timestamp_policy(TimestampPolicy::NoAtime);
    let syncs = Arc::new(AtomicUsize::new(0));
    adapter.grouped_timing_syncs = Some(Arc::clone(&syncs));
    let (events, _observer) = mpsc::sync_channel(0);
    if arm == "shared" {
        adapter.foreground_write_cohort = Some(Cohort {
            owner,
            slots: inodes.map(|inode| Slot {
                inode,
                session: Some(WriteSession::connect(&root.join("writer")).unwrap()),
                state: State::Idle,
            }),
            order: VecDeque::with_capacity(2),
            quarantined: false,
            events,
            grouped: true,
            timed: true,
            predecessor: None,
            tail_cut: MaterializationCut::None,
        });
    }
    let mount = root.join("mount");
    std::fs::create_dir(&mount).unwrap();
    let mut session = fuser::Session::new(
        adapter,
        &mount,
        &[fuser::MountOption::FSName(format!(
            "tidefs-group-timing-{arm}"
        ))],
    )
    .unwrap();
    session.enable_test_io_interrupts();
    let session = session.spawn().unwrap();
    assert!(session.wait_until_initialized(WAIT).unwrap());
    let writers = FILES.map(|name| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(mount.join(&name[1..]))
            .unwrap()
    });
    let check = |expected: Option<usize>, policy| {
        let imported = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &root,
            devices,
            "tidefs",
            PoolRedundancyPolicy::default(),
            options.clone(),
            auth,
            policy,
        )
        .unwrap();
        for (i, name) in FILES.into_iter().enumerate() {
            let mut plain = vec![0xdb; WRITE_BYTES];
            if let Some(group) = expected {
                input.write_sample(&mut plain, group * 2 + i);
                let frame = encode_body(
                    Codec {
                        algorithm: 1,
                        level: 3,
                        min_savings: 32,
                    },
                    &plain,
                )
                .unwrap();
                assert_eq!(
                    frame.len() - 2,
                    if input.name() == "dense" {
                        WRITE_BYTES
                    } else {
                        22
                    }
                );
                assert_eq!(imported.first_stored_body(inodes[i]).unwrap(), &frame[2..]);
            }
            plain.extend_from_slice(&tail);
            assert_eq!(imported.read_file(name).unwrap(), plain);
        }
        imported.shared_write_selected_root().unwrap()
    };
    let mut rows = Vec::with_capacity(SAMPLES);
    std::thread::scope(|scope| {
        let channels = writers.each_ref().map(|file| {
            let (send, work) = mpsc::sync_channel::<Vec<u8>>(1);
            let (done, receive) = mpsc::sync_channel(1);
            scope.spawn(move || {
                for data in work {
                    let start = Instant::now();
                    let result = file.write_at(&data, 0);
                    if done.send((result, start.elapsed())).is_err() {
                        break;
                    }
                }
            });
            (send, receive)
        });
        for group in 0..WARMUP + SAMPLES {
            let data = std::array::from_fn::<_, 2, _>(|i| {
                let mut payload = vec![0; WRITE_BYTES];
                input.write_sample(&mut payload, group * 2 + i);
                payload
            });
            let start = Instant::now();
            for ((send, _), payload) in channels.iter().zip(data) {
                send.send(payload).unwrap();
            }
            let ns = channels.each_ref().map(|(_, receive)| {
                let (result, elapsed) = receive.recv_timeout(WAIT).unwrap();
                assert_eq!(result.unwrap(), WRITE_BYTES);
                elapsed.as_nanos()
            });
            let writes_done = Instant::now();
            // Witness that the syscall is a real mounted barrier, not a
            // kernel no-op or a publication coincident with pwrite.
            if group == 0 {
                assert_eq!(check(None, RecoveryPolicy::ReadOnly), initial_root);
            }
            let seal = Instant::now();
            // The test adapter dispatches this handle's FSYNC through
            // the same mount-wide barrier in both arms.
            writers[0].sync_all().unwrap();
            let done = Instant::now();
            assert_eq!(syncs.load(Ordering::Acquire), group + 1);
            if group == 0 {
                assert_ne!(check(Some(0), RecoveryPolicy::ReadOnly), initial_root);
            }
            if group >= WARMUP {
                rows.push((
                    ns,
                    (writes_done - start).as_nanos(),
                    (done - seal).as_nanos(),
                    (done - start).as_nanos(),
                ));
            }
        }
    });
    let last = WARMUP + SAMPLES - 1;
    let selected = check(Some(last), RecoveryPolicy::ReadOnly);
    drop(writers);
    session.join().unwrap();
    assert_eq!(check(Some(last), RecoveryPolicy::RepairWriteback), selected);
    eprintln!(
        "group timing {arm} {} {WRITE_BYTES} {}",
        input.name(),
        WARMUP + SAMPLES
    );
    for ([first, second], writes, sync, cycle) in rows {
        eprintln!("group sample {first} {second} {writes} {sync} {cycle}");
    }
}
