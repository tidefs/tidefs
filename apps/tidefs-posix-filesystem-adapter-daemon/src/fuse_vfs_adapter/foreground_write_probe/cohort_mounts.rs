// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::fuse_vfs_adapter::foreground_write_probe::mounts::{await_marker, sandbox, WAIT};
use std::{
    fs::{File, OpenOptions},
    os::unix::{fs::FileExt, thread::JoinHandleExt},
    sync::mpsc,
    time::Instant,
};
use tidefs_local_filesystem::{
    native_checkpoint_probe::shared_write::encode_body, vfs_engine_impl::VfsLocalFileSystem,
    LocalFileSystem, LocalFileSystemOpenConfig, LocalStorageAllocatorPolicy, RecoveryPolicy,
    RootAuthenticationKey,
};
use tidefs_local_object_store::{
    pool::foreground_write_service_probe::serve_write_sessions, PoolRedundancyPolicy, StoreOptions,
};

const NAMES: [&str; 2] = ["first", "second"];
const OLD: [u8; 2] = [0x11, 0x22];
const NEW: [u8; 2] = [0x31, 0x65];

#[test]
#[ignore = "exec entry point for the private cohort codec service"]
fn cohort_provider() {
    let root = sandbox();
    serve_write_sessions(
        &root.join("writer"),
        2,
        |bytes| {
            let index = NEW.iter().position(|&b| b == bytes[0]).unwrap();
            File::create_new(root.join(format!("hold-{index}")))?;
            await_marker(&root.join(format!("release-{index}")))
        },
        |codec, bytes| {
            let mut output = encode_body(codec, &bytes[..WRITE_BYTES / 2])?;
            output.extend_from_slice(&encode_body(codec, &bytes[WRITE_BYTES / 2..])?[2..]);
            assert_ne!(output, encode_body(codec, bytes)?);
            std::fs::write(root.join(format!("body-{:02x}", bytes[0])), &output[2..])?;
            if matches!(
                std::env::var("TIDEFS_TEST_COHORT_TAIL").as_deref(),
                Ok("group-damage" | "bad-pair-tail")
            ) {
                let head = std::env::var("TIDEFS_TEST_COHORT_FIRST")
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                if bytes[0] == NEW[1 - head] {
                    output[2] ^= 1;
                }
            }
            Ok(output)
        },
    )
    .unwrap();
}

fn spawn_write(
    file: &File,
    byte: u8,
) -> (
    std::thread::JoinHandle<File>,
    mpsc::Receiver<io::Result<usize>>,
) {
    let (done, reply) = mpsc::sync_channel(1);
    let fd = file.try_clone().unwrap();
    let client = std::thread::spawn(move || {
        done.send(fd.write_at(&vec![byte; WRITE_BYTES], 0)).unwrap();
        fd
    });
    (client, reply)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tail {
    Ready,
    Cancelled,
    ServiceDeath,
    Group,
    GroupDamage,
    GroupCut,
    LoneSeal,
    HeldSeal,
    PairSeal,
    BadPairTail,
}

#[test]
#[ignore = "exec entry point for two ordinary writes on one native mount"]
fn cohort_mount() {
    let root = sandbox();
    let order = match std::env::var("TIDEFS_TEST_COHORT_FIRST").as_deref() {
        Ok("0") => [0, 1],
        Ok("1") => [1, 0],
        _ => panic!("unknown first slot"),
    };
    let [first, second] = order;
    let tail = match std::env::var("TIDEFS_TEST_COHORT_TAIL").as_deref() {
        Ok("ready") => Tail::Ready,
        Ok("cancelled") => Tail::Cancelled,
        Ok("death") => Tail::ServiceDeath,
        Ok("group") => Tail::Group,
        Ok("group-damage") => Tail::GroupDamage,
        Ok("group-cut") => Tail::GroupCut,
        Ok("lone-seal") => Tail::LoneSeal,
        Ok("held-seal") => Tail::HeldSeal,
        Ok("pair-seal") => Tail::PairSeal,
        Ok("bad-pair-tail") => Tail::BadPairTail,
        _ => panic!("unknown cohort tail case"),
    };
    let seal_pair = matches!(
        tail,
        Tail::LoneSeal | Tail::HeldSeal | Tail::PairSeal | Tail::BadPairTail
    );
    let grouped = seal_pair || matches!(tail, Tail::Group | Tail::GroupDamage | Tail::GroupCut);
    let member = root.join("member.img");
    File::create_new(&member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let devices = std::slice::from_ref(&member);
    let auth = RootAuthenticationKey::demo_key();
    let options = StoreOptions::default();
    let open = |recovery_policy| {
        LocalFileSystem::open_named_pool_with_allocator_policy_and_root_authentication_key(
            &root,
            "tidefs",
            PoolRedundancyPolicy::default(),
            LocalFileSystemOpenConfig {
                options: options.clone(),
                allocator_policy: if seal_pair {
                    LocalStorageAllocatorPolicy::pool_backed()
                } else {
                    LocalStorageAllocatorPolicy::default()
                },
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
    let inodes = std::array::from_fn::<_, 2, _>(|i| {
        let name = format!("/{}", NAMES[i]);
        let inode = fs.create_file(&name, 0o640).unwrap().inode_id;
        fs.write_file(
            name,
            0,
            &[vec![OLD[i]; WRITE_BYTES], vec![0xec; WRITE_BYTES]].concat(),
        )
        .unwrap();
        inode
    });
    fs.create_file("/peer", 0o640).unwrap();
    fs.write_file("/peer", 0, &[0x59; 4096]).unwrap();
    fs.sync_all().unwrap();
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
    let (events, rx) = mpsc::sync_channel(8);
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
        grouped,
        timed: false,
        seal_pair,
        predecessor: None,
        tail_cut: if tail == Tail::GroupCut {
            MaterializationCut::After
        } else {
            MaterializationCut::None
        },
    });
    let mount = root.join("mount");
    std::fs::create_dir(&mount).unwrap();
    let mut session = fuser::Session::new(
        adapter,
        &mount,
        &[fuser::MountOption::FSName("tidefs-write-cohort".into())],
    )
    .unwrap();
    session.enable_test_io_interrupts();
    let session = session.spawn().unwrap();
    assert!(session.wait_until_initialized(WAIT).unwrap());
    let files = NAMES.map(|name| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(mount.join(name))
            .unwrap()
    });
    let peer = File::open(mount.join("peer")).unwrap();
    let check = |expected: [u8; 2], policy| {
        let imported = open(policy);
        for (i, name) in NAMES.into_iter().enumerate() {
            let bytes = imported.read_file(format!("/{name}")).unwrap();
            assert_eq!(
                bytes,
                [vec![expected[i]; WRITE_BYTES], vec![0xec; WRITE_BYTES]].concat()
            );
            if expected[i] == NEW[i] {
                assert_eq!(
                    imported.first_stored_body(inodes[i]).unwrap(),
                    std::fs::read(root.join(format!("body-{:02x}", NEW[i]))).unwrap()
                );
            }
        }
        assert_eq!(imported.read_file("/peer").unwrap(), vec![0x59; 4096]);
        imported.shared_write_selected_root().unwrap()
    };
    let initial = check(OLD, RecoveryPolicy::ReadOnly);
    let (first_writer, first_reply) = spawn_write(&files[first], NEW[first]);
    assert!(matches!(rx.recv_timeout(WAIT).unwrap(), Event::Submitted(index, _) if index == first));
    await_marker(&root.join(format!("hold-{first}"))).unwrap();
    if tail == Tail::LoneSeal {
        File::create_new(root.join(format!("release-{first}"))).unwrap();
        assert!(matches!(rx.recv_timeout(WAIT).unwrap(), Event::Prepared(index) if index == first));
        assert_eq!(
            first_reply
                .recv_timeout(WAIT)
                .expect("a prepared lone WRITE must not wait for a peer")
                .unwrap(),
            WRITE_BYTES
        );
        assert!(!root.join(format!("hold-{second}")).exists());
        assert_eq!(check(OLD, RecoveryPolicy::ReadOnly), initial);
        files[first].sync_all().unwrap();
        let mut expected = OLD;
        expected[first] = NEW[first];
        let selected = check(expected, RecoveryPolicy::ReadOnly);
        assert_ne!(selected, initial);
        drop((files, peer, first_writer.join().unwrap()));
        session.join().unwrap();
        assert_eq!(check(expected, RecoveryPolicy::RepairWriteback), selected);
        return;
    }
    let (second_writer, second_reply) = spawn_write(&files[second], NEW[second]);
    let Event::Submitted(index, abort) = rx.recv_timeout(WAIT).unwrap() else {
        panic!("second request must be submitted")
    };
    assert_eq!(index, second);
    await_marker(&root.join(format!("hold-{second}"))).unwrap();
    let mut bytes = [0; 4096];
    peer.read_exact_at(&mut bytes, 0).unwrap();
    assert_eq!(bytes, [0x59; 4096]);
    check(OLD, RecoveryPolicy::ReadOnly);
    if tail == Tail::HeldSeal {
        File::create_new(root.join(format!("release-{first}"))).unwrap();
        assert!(matches!(rx.recv_timeout(WAIT).unwrap(), Event::Prepared(index) if index == first));
        assert_eq!(first_reply.recv_timeout(WAIT).unwrap().unwrap(), WRITE_BYTES);
        assert_eq!(check(OLD, RecoveryPolicy::ReadOnly), initial);
        files[first].sync_all().unwrap();
        let mut expected = OLD;
        expected[first] = NEW[first];
        let selected = check(expected, RecoveryPolicy::ReadOnly);
        assert_ne!(selected, initial);
        assert!(matches!(second_reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(!root.join(format!("body-{:02x}", NEW[second])).exists());

        File::create_new(root.join(format!("release-{second}"))).unwrap();
        assert!(matches!(rx.recv_timeout(WAIT).unwrap(), Event::Prepared(index) if index == second));
        assert_eq!(second_reply.recv_timeout(WAIT).unwrap().unwrap(), WRITE_BYTES);
        assert_eq!(check(expected, RecoveryPolicy::ReadOnly), selected);
        files[second].sync_all().unwrap();
        let next = check(NEW, RecoveryPolicy::ReadOnly);
        assert_ne!(next, selected);
        drop((files, peer, first_writer.join().unwrap(), second_writer.join().unwrap()));
        session.join().unwrap();
        assert_eq!(check(NEW, RecoveryPolicy::RepairWriteback), next);
        return;
    }
    if tail != Tail::ServiceDeath {
        File::create_new(root.join(format!("release-{second}"))).unwrap();
        assert!(
            matches!(rx.recv_timeout(WAIT).unwrap(), Event::Prepared(index) if index == second)
        );
        assert!(matches!(
            second_reply.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }
    assert_eq!(
        peer.sync_all().unwrap_err().raw_os_error(),
        Some(libc::EBUSY)
    );
    if tail == Tail::Cancelled {
        assert_eq!(
            std::env::var("TIDEFS_TEST_INTERRUPT_HANDLER").as_deref(),
            Ok("armed")
        );
        // SAFETY: the live client is blocked in its exact tracked WRITE.
        assert_eq!(
            unsafe { libc::pthread_kill(second_writer.as_pthread_t(), libc::SIGUSR1) },
            0
        );
        let deadline = Instant::now() + WAIT;
        while !abort.is_aborted() && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(abort.is_aborted());
    }
    assert!(matches!(
        first_reply.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert!(!root.join(format!("release-{first}")).exists());
    check(OLD, RecoveryPolicy::ReadOnly);
    File::create_new(root.join(format!("release-{first}"))).unwrap();
    assert!(matches!(rx.recv_timeout(WAIT).unwrap(), Event::Prepared(index) if index == first));
    assert_eq!(
        first_reply.recv_timeout(WAIT).unwrap().unwrap(),
        WRITE_BYTES
    );
    if grouped {
        let result = second_reply.recv_timeout(WAIT).unwrap();
        let mut expected = OLD;
        if matches!(tail, Tail::Group | Tail::PairSeal) {
            if tail == Tail::PairSeal {
                assert!(matches!(rx.recv_timeout(WAIT).unwrap(), Event::SealedPair));
            }
            assert_eq!(result.unwrap(), WRITE_BYTES);
            for i in [first, second] {
                let mut live = vec![0; WRITE_BYTES];
                files[i].read_exact_at(&mut live, 0).unwrap();
                assert_eq!(live, vec![NEW[i]; WRITE_BYTES]);
                assert_eq!(
                    files[i]
                        .write_at(&vec![0xa7; WRITE_BYTES], 0)
                        .unwrap_err()
                        .raw_os_error(),
                    Some(libc::EAGAIN)
                );
            }
            expected = NEW;
        } else {
            assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
            if matches!(tail, Tail::GroupDamage | Tail::BadPairTail) {
                expected[first] = NEW[first];
            }
        }
        assert_eq!(check(OLD, RecoveryPolicy::ReadOnly), initial);
        let synced = files[first].sync_all();
        if tail == Tail::GroupCut {
            assert_eq!(synced.unwrap_err().raw_os_error(), Some(libc::EIO));
            assert_eq!(check(expected, RecoveryPolicy::ReadOnly), initial);
        } else {
            synced.unwrap();
            let selected = check(expected, RecoveryPolicy::ReadOnly);
            assert_ne!(selected, initial);
        }
        drop((
            files,
            peer,
            first_writer.join().unwrap(),
            second_writer.join().unwrap(),
        ));
        let teardown = session.join();
        if tail == Tail::GroupCut {
            assert!(teardown.is_err());
        } else {
            teardown.unwrap();
        }
        check(expected, RecoveryPolicy::RepairWriteback);
        eprintln!("cohort recovery exact: first slot {first}, tail={tail:?}");
        return;
    }
    assert!(matches!(
        second_reply.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    check(OLD, RecoveryPolicy::ReadOnly);
    // Linux serializes buffered pwrite calls to the same inode. Check
    // exact-range refusal after the first syscall replies but before fsync.
    assert_eq!(
        files[first]
            .write_at(&vec![0xa7; WRITE_BYTES], 0)
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EAGAIN)
    );
    files[first].sync_all().unwrap();
    let mut expected = OLD;
    expected[first] = NEW[first];
    check(expected, RecoveryPolicy::ReadOnly);
    if tail == Tail::ServiceDeath {
        // The parent runner owns the codec process. Ask it to kill that
        // exact child only after the actual fsync and independent import.
        assert!(!root.join(format!("release-{second}")).exists());
        assert!(!root.join(format!("body-{:02x}", NEW[second])).exists());
        assert!(matches!(
            second_reply.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        File::create_new(root.join("acknowledged-prefix")).unwrap();
        await_marker(&root.join("provider-killed")).unwrap();
    }
    let second_result = second_reply.recv_timeout(WAIT).unwrap();
    match tail {
        Tail::Ready => {
            assert_eq!(second_result.unwrap(), WRITE_BYTES);
            files[second].sync_all().unwrap();
            expected[second] = NEW[second];
        }
        Tail::Cancelled => {
            assert_eq!(second_result.unwrap_err().raw_os_error(), Some(libc::EINTR));
        }
        Tail::ServiceDeath => {
            assert_eq!(second_result.unwrap_err().raw_os_error(), Some(libc::EIO));
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
            // Neither the failed channel nor the earlier idle channel may
            // route a backed-off write through the local path.
            for i in [first, second] {
                assert_eq!(
                    files[i]
                        .write_at(&vec![0xa7; WRITE_BYTES], 0)
                        .unwrap_err()
                        .raw_os_error(),
                    Some(libc::EIO)
                );
                let mut live = vec![0; WRITE_BYTES];
                files[i].read_exact_at(&mut live, 0).unwrap();
                assert_eq!(live, vec![expected[i]; WRITE_BYTES]);
                files[i].sync_all().unwrap();
            }
            // File sync still works: unadmitted transport loss must not
            // quarantine the otherwise clean mounted owner.
            peer.read_exact_at(&mut bytes, 0).unwrap();
            assert_eq!(bytes, [0x59; 4096]);
        }
        Tail::Group | Tail::GroupDamage | Tail::GroupCut | Tail::LoneSeal | Tail::HeldSeal
        | Tail::PairSeal | Tail::BadPairTail => {
            unreachable!("handled above")
        }
    }
    check(expected, RecoveryPolicy::ReadOnly);
    drop((
        files,
        peer,
        first_writer.join().unwrap(),
        second_writer.join().unwrap(),
    ));
    session.join().unwrap();
    check(expected, RecoveryPolicy::RepairWriteback);
    eprintln!("cohort recovery exact: first slot {first}, tail={tail:?}");
}
