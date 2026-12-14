// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::fuse_vfs_adapter::foreground_write_probe::mounts::{sandbox, timing::Input, WAIT};
use std::{
    fs::{File, OpenOptions},
    os::unix::fs::FileExt,
    sync::{atomic::AtomicUsize, mpsc, Mutex},
    time::Instant,
};
use tidefs_local_filesystem::{
    native_checkpoint_probe::shared_write::encode_body, vfs_engine_impl::VfsLocalFileSystem,
    LocalFileSystem, LocalFileSystemOpenConfig, LocalStorageAllocatorPolicy, RecoveryPolicy,
    RootAuthenticationKey,
};
use tidefs_local_object_store::{
    pool::foreground_write_service_probe::{
        profile::{self, Sample},
        serve_profiled_write_sessions, serve_write_sessions, Codec,
    },
    PoolRedundancyPolicy, StoreOptions,
};

const WARMUP: usize = 8;
const SAMPLES: usize = 64;
const FILES: [&str; 2] = ["/first", "/second"];

#[derive(Clone)]
pub(in crate::fuse_vfs_adapter) struct TimingSync {
    calls: Arc<AtomicUsize>,
    groups: Option<Arc<Mutex<Vec<Sample>>>>,
    reclaim_layout: bool,
    pub(in crate::fuse_vfs_adapter) adjacent_reclaim: bool,
    pub(in crate::fuse_vfs_adapter) packed_reclaim: bool,
}

impl TimingSync {
    pub(in crate::fuse_vfs_adapter) fn record(&self) {
        if let Some(groups) = &self.groups {
            let mut rows = groups.lock().unwrap();
            // The first successful barrier has no earlier dispatch-thread
            // start. All following barriers have a full group sample.
            if let Some(sample) = profile::take() {
                rows.push(sample);
            }
            if self.reclaim_layout {
                profile::start_with_reclaim_layout();
            } else {
                profile::start();
            }
        }
        self.calls.fetch_add(1, Ordering::Release);
    }
}

fn profiled() -> bool {
    std::env::var_os("TIDEFS_TEST_GROUP_PROFILE").is_some()
}

fn report(which: &str, values: impl Iterator<Item = Sample>) {
    for value in values {
        eprintln!("group profile {which} {:?} {:?}", value.nanos, value.calls);
        if which == "owner" {
            eprintln!("group reclaim cost {:?}", value.reclaim_cost);
        }
        if let Some(pairs) = value.reclaim_pairs {
            use std::fmt::Write;
            let mut line = String::new();
            for pair in pairs {
                match pair {
                    Some(pair) => write!(
                        line,
                        " {}:{}:{}:{}:{}",
                        pair.payload.0,
                        pair.payload.1,
                        pair.receipt.0,
                        pair.receipt.1,
                        pair.separate_reads
                    )
                    .unwrap(),
                    None => line.push_str(" -"),
                }
            }
            eprintln!("group reclaim frames{line}");
        }
    }
}

#[test]
#[ignore = "exec entry point for matched grouped write timing"]
fn timed_group_provider() {
    let path = sandbox().join("writer");
    let hold = |_: &[u8]| Err(io::Error::other("timed worker cannot be held"));
    if profiled() {
        let (send, rows) = mpsc::sync_channel(2 * (WARMUP + SAMPLES));
        serve_profiled_write_sessions(&path, 2, hold, encode_body, &send).unwrap();
        drop(send);
        let rows: Vec<_> = rows.into_iter().collect();
        assert_eq!(rows.len(), 2 * (WARMUP + SAMPLES));
        report("worker", rows.into_iter().skip(2 * WARMUP));
    } else {
        serve_write_sessions(&path, 2, hold, encode_body).unwrap();
    }
}

#[test]
#[ignore = "exec entry point for matched grouped write timing"]
fn timed_group_mount() {
    let root = sandbox();
    let warmup = std::env::var("TIDEFS_TEST_RECLAIM_WARMUP")
        .map_or(WARMUP, |value| value.parse::<usize>().unwrap());
    assert!((WARMUP..=200).contains(&warmup));
    let arm = std::env::var("TIDEFS_TEST_WRITE_TIMING_ARM").unwrap();
    assert!(matches!(arm.as_str(), "ordinary" | "shared" | "batched"));
    let fault = match std::env::var("TIDEFS_TEST_PAIR_CUT").as_deref() {
        Err(_) => MaterializationCut::None,
        Ok("barrier") => MaterializationCut::MemberBarrier,
        Ok("readback") => MaterializationCut::MemberReadback,
        Ok("install") => MaterializationCut::FirstInstalled,
        _ => panic!("unknown overwrite pair cut"),
    };
    let damage = std::env::var("TIDEFS_TEST_RECLAIM_DAMAGE").ok();
    if let Some(frame) = damage.as_deref() {
        assert!(matches!(frame, "page" | "receipt"));
        assert_eq!(arm, "ordinary");
        assert!(!profiled());
    }
    let faulted = !matches!(fault, MaterializationCut::None);
    if faulted {
        assert_eq!(arm, "batched");
        assert!(!profiled());
    }
    let input = Input::current();
    let member = root.join("member.img");
    File::create_new(&member)
        .unwrap()
        .set_len(512 << 20)
        .unwrap();
    let devices = std::slice::from_ref(&member);
    let options = StoreOptions::default();
    let auth = RootAuthenticationKey::demo_key();
    let open = |recovery_policy| {
        LocalFileSystem::open_named_pool_with_allocator_policy_and_root_authentication_key(
            &root,
            "tidefs",
            PoolRedundancyPolicy::default(),
            LocalFileSystemOpenConfig {
                options: options.clone(),
                allocator_policy: LocalStorageAllocatorPolicy::pool_backed(),
                root_authentication_key: auth,
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy,
                block_devices: Some(devices),
            },
        )
        .unwrap()
    };
    let mut fs = open(RecoveryPolicy::default());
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
    let stages = profiled().then(|| Arc::new(Mutex::new(Vec::with_capacity(warmup + SAMPLES))));
    adapter.grouped_timing_syncs = Some(TimingSync {
        calls: Arc::clone(&syncs),
        groups: stages.clone(),
        reclaim_layout: std::env::var_os("TIDEFS_TEST_RECLAIM_LAYOUT").is_some(),
        adjacent_reclaim: std::env::var_os("TIDEFS_TEST_RECLAIM_ADJACENT").is_some(),
        packed_reclaim: std::env::var_os("TIDEFS_TEST_RECLAIM_PACKED").is_some(),
    });
    let (events, _observer) = mpsc::sync_channel(0);
    if arm != "ordinary" {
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
            seal_pair: arm == "batched",
            predecessor: None,
            tail_cut: fault,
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
        let imported = open(policy);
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
    if faulted {
        std::thread::scope(|scope| {
            let input = &input;
            let clients = writers
                .each_ref()
                .into_iter()
                .enumerate()
                .map(|(i, file)| {
                    scope.spawn(move || {
                        let mut data = vec![0; WRITE_BYTES];
                        input.write_sample(&mut data, i);
                        file.write_at(&data, 0).unwrap_err().raw_os_error()
                    })
                })
                .collect::<Vec<_>>();
            for client in clients {
                assert_eq!(client.join().unwrap(), Some(libc::EIO));
            }
        });
        assert_eq!(
            writers[0].sync_all().unwrap_err().raw_os_error(),
            Some(libc::EIO)
        );
        assert_eq!(syncs.load(Ordering::Acquire), 0);
        assert_eq!(check(None, RecoveryPolicy::ReadOnly), initial_root);
        drop(writers);
        assert!(session.join().is_err());
        assert_eq!(check(None, RecoveryPolicy::RepairWriteback), initial_root);
        eprintln!("overwrite pair recovery exact: old root and both old files");
        return;
    }
    if let Some(frame) = damage {
        let write_pair = |group: usize| {
            for (i, writer) in writers.iter().enumerate() {
                let mut payload = vec![0; WRITE_BYTES];
                input.write_sample(&mut payload, group * 2 + i);
                assert_eq!(writer.write_at(&payload, 0).unwrap(), WRITE_BYTES);
            }
        };
        write_pair(0);
        writers[0].sync_all().unwrap();
        assert_eq!(syncs.load(Ordering::Acquire), 1);
        let selected = check(Some(0), RecoveryPolicy::ReadOnly);
        assert_ne!(selected, initial_root);
        let imported = open(RecoveryPolicy::ReadOnly);
        let id = tidefs_pool_runtime::ROOT_DATASET_ID;
        assert_eq!(*id.as_bytes(), imported.mounted_dataset_id());
        let runtime = imported.pool_runtime();
        let index = runtime.filesystem_reclaim_index(id).unwrap().unwrap();
        let (count, digest) = tidefs_pool_runtime::filesystem_reclaim_index::rows(&index)
            .unwrap()
            .next()
            .unwrap();
        let key = tidefs_pool_runtime::filesystem_reclaim_index::page_key(id, digest);
        // Read the loaded logical size rather than relying on a duplicated row width.
        let (page, _) = runtime
            .pool()
            .get_with_current_receipt(tidefs_local_object_store::device::IoClass::Data, key)
            .unwrap()
            .unwrap();
        assert!(!page.is_empty() && page.len() % count == 0);
        let pair = runtime
            .pool()
            .profile_reclaim_pair(key, page.len() as u64)
            .unwrap();
        assert_eq!(pair.payload.0 + pair.payload.1, pair.receipt.0);
        assert!((3..=4).contains(&pair.separate_reads));
        let offset = if frame == "page" {
            pair.payload.0
        } else {
            pair.receipt.0
        };
        drop(imported);
        write_pair(1);
        let disk = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&member)
            .unwrap();
        let mut original = [0];
        disk.read_exact_at(&mut original, offset).unwrap();
        disk.write_all_at(&[original[0] ^ 1], offset).unwrap();
        disk.sync_data().unwrap();
        let failure = writers[0].sync_all();
        // No subsequent selecting attempt may run with healthy media under
        // this owner. Restore the deliberate fixture damage after shutdown.
        drop(writers);
        let shutdown = session.join();
        disk.write_all_at(&original, offset).unwrap();
        disk.sync_data().unwrap();
        assert_eq!(failure.unwrap_err().raw_os_error(), Some(libc::EIO));
        assert_eq!(syncs.load(Ordering::Acquire), 1);
        assert_eq!(check(Some(0), RecoveryPolicy::ReadOnly), selected);
        assert_eq!(check(Some(0), RecoveryPolicy::RepairWriteback), selected);
        eprintln!("reclaim damage recovery exact: {frame}; shutdown={shutdown:?}");
        return;
    }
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
        for group in 0..warmup + SAMPLES {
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
            if group >= warmup {
                rows.push((
                    ns,
                    (writes_done - start).as_nanos(),
                    (done - seal).as_nanos(),
                    (done - start).as_nanos(),
                ));
            }
        }
    });
    let last = warmup + SAMPLES - 1;
    let selected = check(Some(last), RecoveryPolicy::ReadOnly);
    drop(writers);
    session.join().unwrap();
    assert_eq!(check(Some(last), RecoveryPolicy::RepairWriteback), selected);
    eprintln!(
        "group timing {arm} {} {WRITE_BYTES} {}",
        input.name(),
        warmup + SAMPLES
    );
    if let Some(stages) = stages {
        let stages = std::mem::take(&mut *stages.lock().unwrap());
        assert_eq!(stages.len(), warmup + SAMPLES - 1);
        report("owner", stages.into_iter().skip(warmup - 1));
    }
    for ([first, second], writes, sync, cycle) in rows {
        eprintln!("group sample {first} {second} {writes} {sync} {cycle}");
    }
}
