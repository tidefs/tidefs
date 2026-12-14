// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{
    fs::{File, OpenOptions},
    os::unix::fs::FileExt,
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};
use tidefs_local_filesystem::{
    native_checkpoint_probe::shared_write::encode_body, vfs_engine_impl::VfsLocalFileSystem,
    LocalFileSystem, RecoveryPolicy, RootAuthenticationKey,
};
use tidefs_local_object_store::{
    pool::{
        checkpoint_service_probe::Reservation,
        foreground_write_service_probe::{serve_write_sessions, serve_writes, Codec},
    },
    PoolRedundancyPolicy, StoreOptions,
};

pub(super) const WAIT: Duration = Duration::from_secs(8);
pub(super) fn await_marker(path: &Path) -> io::Result<()> {
    let deadline = Instant::now() + WAIT;
    while !path.exists() {
        if Instant::now() >= deadline {
            return Err(io::Error::other(format!("deadline for {}", path.display())));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

pub(super) fn sandbox() -> PathBuf {
    let root = PathBuf::from(std::env::var_os("TIDEFS_TEST_SHARED_WRITE_DIR").unwrap());
    assert!(root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("tidefs-write."));
    assert!(root.is_dir());
    root
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PreAdmission {
    Normal,
    LostReply,
    Interrupted,
}

fn preadmission() -> PreAdmission {
    match std::env::var("TIDEFS_TEST_SHARED_WRITE_PRE_ADMISSION").as_deref() {
        Ok("loss") => PreAdmission::LostReply,
        Ok("interrupt") => PreAdmission::Interrupted,
        Err(std::env::VarError::NotPresent) => PreAdmission::Normal,
        _ => panic!("unknown pre-admission write case"),
    }
}

fn persistent() -> bool {
    std::env::var_os("TIDEFS_TEST_PERSISTENT_WRITE").is_some()
}

fn lane(root: &Path, persistent: bool) -> Lane {
    let path = root.join("writer");
    if persistent {
        Lane::Persistent(Some(WriteSession::connect(&path).unwrap()))
    } else {
        Lane::OneShot(path)
    }
}

#[test]
#[ignore = "exec entry point for the private shared codec service"]
fn shared_write_provider() {
    let root = sandbox();
    let clients = match preadmission() {
        PreAdmission::Normal => 4,
        PreAdmission::Interrupted => 5,
        PreAdmission::LostReply => 6,
    };
    let hold = |bytes: &[u8]| {
        let (held, release) = match bytes[0] {
            0x31 => ("held", "release"),
            0x65 => ("right-held", "right-release"),
            0x7b => ("at-capacity", "vacate"),
            _ => panic!("unexpected held request"),
        };
        File::create_new(root.join(held))?;
        await_marker(&root.join(release))
    };
    let prepare = |codec, bytes: &[u8]| {
        // A two-frame body makes local re-encoding observable in recovery.
        let (left, right) = bytes.split_at(WRITE_BYTES / 2);
        let mut output = encode_body(codec, left)?;
        let tail = encode_body(codec, right)?;
        assert_eq!(&output[..2], &1_u16.to_le_bytes());
        assert_eq!(&output[..2], &tail[..2]);
        output.extend_from_slice(&tail[2..]);
        assert_ne!(output, encode_body(codec, bytes)?);
        assert!(output.len() < 1024);
        std::fs::write(
            root.join(format!("worker-body-{:02x}", bytes[0])),
            &output[2..],
        )?;
        eprintln!(
            "shared worker compressed {} bytes to {} bytes",
            bytes.len(),
            output.len() - 2
        );
        Ok(output)
    };
    if persistent() {
        assert_eq!(preadmission(), PreAdmission::Normal);
        serve_write_sessions(&root.join("writer"), 3, hold, prepare)
    } else {
        serve_writes(&root.join("writer"), clients, hold, prepare)
    }
    .unwrap();
}

#[test]
#[ignore = "exec entry point for the last occupied codec slot"]
fn shared_write_capacity() {
    let root = sandbox();
    if persistent() {
        let job = WriteSession::connect(&root.join("writer"))
            .unwrap()
            .submit(
                &vec![0x7b; WRITE_BYTES],
                Codec {
                    algorithm: 1,
                    level: 3,
                    min_savings: 32,
                },
                WriteProbe::Hold,
            )
            .unwrap();
        await_marker(&root.join("vacate")).unwrap();
        drop(job);
        return;
    }
    let grant = Reservation::reserve(&root.join("writer")).unwrap().unwrap();
    File::create_new(root.join("at-capacity")).unwrap();
    await_marker(&root.join("vacate")).unwrap();
    drop(grant);
}

#[test]
#[ignore = "exec entry point for one independently owned native write mount"]
fn shared_write_mount() {
    let root = sandbox();
    let role = std::env::var("TIDEFS_TEST_SHARED_WRITE_ROLE").unwrap();
    let (own, left, byte) = match role.as_str() {
        "left" => (root.join("left"), true, 0x31),
        "right" => (root.join("right"), false, 0x65),
        _ => panic!("unknown write mount role"),
    };
    let damage = !left && std::env::var_os("TIDEFS_TEST_SHARED_WRITE_DAMAGE").is_some();
    let cut = if left {
        MaterializationCut::None
    } else {
        match std::env::var("TIDEFS_TEST_SHARED_WRITE_CUT").as_deref() {
            Ok("before") => MaterializationCut::Before,
            Ok("after") => MaterializationCut::After,
            Err(std::env::VarError::NotPresent) => MaterializationCut::None,
            _ => panic!("unknown materialization cut"),
        }
    };
    let fenced = !matches!(cut, MaterializationCut::None);
    let fault = if left {
        PreAdmission::Normal
    } else {
        preadmission()
    };
    let mode = if fault == PreAdmission::LostReply {
        WriteProbe::HoldAfterReplyLoss
    } else if left || fault == PreAdmission::Interrupted {
        WriteProbe::Hold
    } else if damage {
        WriteProbe::Damage
    } else {
        WriteProbe::Run
    };
    std::fs::create_dir(&own).unwrap();
    let member = own.join("device.img");
    File::create_new(&member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let devices = std::slice::from_ref(&member);
    let options = StoreOptions::default();
    let auth = RootAuthenticationKey::demo_key();
    let mut fs =
        LocalFileSystem::open_with_block_devices(&own, devices, options.clone(), auth).unwrap();
    fs.prepare_native_checkpoint_probe();
    let inode = fs.create_file("/selected", 0o640).unwrap().inode_id;
    fs.create_file("/peer", 0o640).unwrap();
    let original = [vec![0xdb; WRITE_BYTES], vec![0xec; WRITE_BYTES]].concat();
    fs.write_file("/selected", 0, &original).unwrap();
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
    let (submitted, submitted_to_worker) = mpsc::sync_channel(1);
    adapter.foreground_write_probe = Some(Probe {
        owner,
        inode,
        lane: lane(&root, persistent()),
        next_mode: mode,
        submitted: (fault == PreAdmission::Interrupted).then_some(submitted),
        cut,
        quarantined: false,
        pending: None,
    });
    let mount = own.join("mount");
    std::fs::create_dir(&mount).unwrap();
    let mut session = fuser::Session::new(
        adapter,
        &mount,
        &[fuser::MountOption::FSName(format!(
            "tidefs-shared-write-{role}"
        ))],
    )
    .unwrap();
    session.enable_test_io_interrupts();
    let session = session.spawn().unwrap();
    assert!(session.wait_until_initialized(WAIT).unwrap());
    let writer = OpenOptions::new()
        .read(true)
        .write(true)
        .open(mount.join("selected"))
        .unwrap();
    let peer = File::open(mount.join("peer")).unwrap();
    let check_reopened = |expected, policy| {
        let reopened = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &own,
            devices,
            "tidefs",
            PoolRedundancyPolicy::default(),
            options.clone(),
            auth,
            policy,
        )
        .unwrap();
        let bytes = reopened.read_file("/selected").unwrap();
        assert_eq!(reopened.read_file("/peer").unwrap(), vec![0x59; 4096]);
        assert_eq!(&bytes[..WRITE_BYTES], &vec![expected; WRITE_BYTES]);
        assert_eq!(&bytes[WRITE_BYTES..], &original[WRITE_BYTES..]);
        if expected != 0xdb {
            let witness = std::fs::read(root.join(format!("worker-body-{expected:02x}"))).unwrap();
            let chosen = reopened.first_stored_body(inode).unwrap();
            assert_eq!(
                chosen, witness,
                "the selected member must contain the worker's encoded frame"
            );
            eprintln!(
                "selected authenticated worker body exact ({} bytes)",
                chosen.len()
            );
        }
    };
    if !left {
        File::create_new(root.join("right-ready")).unwrap();
        await_marker(&root.join("at-capacity")).unwrap();
        assert_eq!(
            writer
                .write_at(&vec![byte; WRITE_BYTES], 0)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EAGAIN)
        );
        check_reopened(0xdb, RecoveryPolicy::ReadOnly);
        File::create_new(root.join("right-refused")).unwrap();
        await_marker(&root.join("retry")).unwrap();
    }
    let (done, reply) = mpsc::sync_channel(1);
    let file = writer.try_clone().unwrap();
    let worker = std::thread::spawn(move || {
        done.send(file.write_at(&vec![byte; WRITE_BYTES], 0))
            .unwrap();
        file
    });
    if left {
        await_marker(&root.join("held")).unwrap();
        let mut bytes = [0; 4096];
        peer.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(bytes, [0x59; 4096]);
        let mut still_old = vec![0; WRITE_BYTES];
        writer.read_exact_at(&mut still_old, 0).unwrap();
        assert_eq!(still_old, original[..WRITE_BYTES]);
        check_reopened(0xdb, RecoveryPolicy::ReadOnly);
        assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
        File::create_new(root.join("left-progress")).unwrap();
    }
    if fault != PreAdmission::Normal {
        await_marker(&root.join("right-held")).unwrap();
    }
    if fault == PreAdmission::Interrupted {
        use std::os::unix::thread::JoinHandleExt;
        assert_eq!(
            std::env::var("TIDEFS_TEST_INTERRUPT_HANDLER").as_deref(),
            Ok("armed")
        );
        let abort = submitted_to_worker.recv_timeout(WAIT).unwrap();
        assert!(!abort.is_aborted());
        assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
        // SAFETY: the live client is parked in pwrite and the fixture loaded
        // a non-restarting SIGUSR1 handler before this process started.
        assert_eq!(
            unsafe { libc::pthread_kill(worker.as_pthread_t(), libc::SIGUSR1) },
            0
        );
        let deadline = Instant::now() + WAIT;
        while !abort.is_aborted() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(abort.is_aborted(), "kernel must interrupt this exact WRITE");
        assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
        File::create_new(root.join("right-interrupted")).unwrap();
        await_marker(&root.join("right-release")).unwrap();
    }
    let result = reply.recv_timeout(WAIT).unwrap();
    if fault == PreAdmission::Interrupted {
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EINTR));
        assert!(
            root.join("worker-body-65").exists(),
            "worker did return the cancelled encoding"
        );
    } else if damage || fenced || fault == PreAdmission::LostReply {
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
    } else {
        assert_eq!(result.unwrap(), WRITE_BYTES);
    }
    check_reopened(0xdb, RecoveryPolicy::ReadOnly);
    let mut expected = if damage || fenced { 0xdb } else { byte };
    let returned_fd = worker.join().unwrap();
    if fault != PreAdmission::Normal {
        // Reject the abandoned bytes on the live mount as well as on disk.
        let mut read = vec![0; WRITE_BYTES];
        writer.read_exact_at(&mut read, 0).unwrap();
        assert_eq!(read, original[..WRITE_BYTES]);
        writer.sync_all().unwrap();
        check_reopened(0xdb, RecoveryPolicy::ReadOnly);
        let retry = vec![0xa7; WRITE_BYTES];
        if fault == PreAdmission::LostReply {
            // Neither the lost reply nor a clean barrier may mint another
            // slot while both workers are still holding a job.
            assert_eq!(
                writer.write_at(&retry, 0).unwrap_err().raw_os_error(),
                Some(libc::EAGAIN)
            );
            assert!(!root.join("right-release").exists());
            File::create_new(root.join("right-loss-seen")).unwrap();
            await_marker(&root.join("retry-after-loss")).unwrap();
        }
        assert_eq!(writer.write_at(&retry, 0).unwrap(), WRITE_BYTES);
        check_reopened(0xdb, RecoveryPolicy::ReadOnly);
        expected = 0xa7;
        eprintln!("pre-admission {fault:?}: old bytes survived; same-handle retry accepted");
    }
    if fenced {
        let errno = |err: io::Error| assert_eq!(err.raw_os_error(), Some(libc::EIO));
        assert!(root.join(format!("worker-body-{byte:02x}")).exists());
        // OPEN must go through the quarantined receiver rather than
        // observing data cached by the kernel on an existing handle.
        errno(
            OpenOptions::new()
                .read(true)
                .open(mount.join("peer"))
                .unwrap_err(),
        );
        errno(writer.sync_all().unwrap_err());
        errno(writer.write_at(&vec![0xa7; WRITE_BYTES], 0).unwrap_err());
        use std::os::fd::IntoRawFd;
        let fd = returned_fd.into_raw_fd();
        // SAFETY: this is the unique ownership of the duplicate descriptor.
        assert_eq!(unsafe { libc::close(fd) }, -1);
        errno(io::Error::last_os_error());
        check_reopened(expected, RecoveryPolicy::ReadOnly);
        drop((writer, peer));
        let teardown = session.join().unwrap_err();
        assert_eq!(
            teardown.to_string(),
            format!(
                "FUSE filesystem teardown: {}",
                io::Error::from_raw_os_error(libc::EIO)
            )
        );
        check_reopened(expected, RecoveryPolicy::ReadOnly);
        check_reopened(expected, RecoveryPolicy::RepairWriteback);
        eprintln!(
            "post-admission fault fenced fsync/close/teardown; exact read-only and repair reopen"
        );
    } else {
        if damage {
            let mut read = vec![0; WRITE_BYTES];
            writer.read_exact_at(&mut read, 0).unwrap();
            assert_eq!(read, original[..WRITE_BYTES]);
        }
        writer.sync_all().unwrap();
        check_reopened(expected, RecoveryPolicy::ReadOnly);
        drop((writer, peer, returned_fd));
        session.join().unwrap();
        if fault != PreAdmission::Normal {
            check_reopened(expected, RecoveryPolicy::RepairWriteback);
        }
    }
    if !left {
        assert!(!root.join("release").exists());
        File::create_new(root.join("right-done")).unwrap();
    }
    eprintln!(
        "Pool PID {} {role} exact write recovery; damage={damage} fenced={fenced}",
        std::process::id()
    );
}

#[path = "timing.rs"]
pub(super) mod timing;
