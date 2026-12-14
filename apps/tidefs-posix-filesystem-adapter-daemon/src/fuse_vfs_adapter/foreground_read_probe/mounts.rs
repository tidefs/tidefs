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
    serve_reads(&root.join("reader"), 4, || {
        std::fs::File::create_new(root.join("held"))?;
        await_marker(&root.join("release"))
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
    let mode = if left {
        ReadProbe::Hold
    } else if damage {
        ReadProbe::Damage
    } else {
        ReadProbe::Fetch
    };
    std::fs::create_dir(&own).unwrap();
    let member = own.join("device.img");
    std::fs::File::create_new(&member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        &own,
        &[member],
        StoreOptions::default(),
        RootAuthenticationKey::demo_key(),
    )
    .unwrap();
    fs.prepare_native_checkpoint_probe();
    let target_inode = fs.create_file("/selected", 0o640).unwrap().inode_id;
    fs.create_file("/peer", 0o640).unwrap();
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
    let mut adapter = FuseVfsAdapter::new(Box::new(engine))
        .unwrap()
        .with_writeback_cache_disabled()
        .with_coherency_profile(crate::coherency_profile::CoherencyProfile::Strict)
        .with_timestamp_policy(TimestampPolicy::NoAtime);
    let reserved = Reservation::reserve(&root.join("reader"))
        .unwrap()
        .expect("independent reader grant");
    adapter.foreground_read_probe = Some(Probe {
        owner,
        inode: target_inode,
        reservation: Some(reserved),
        mode,
        pending: None,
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
    if left {
        await_marker(&root.join("held")).unwrap();
        let mut bytes = [0; 4096];
        peer.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(bytes, [0x59; 4096]);
        assert!(matches!(outcome.try_recv(), Err(mpsc::TryRecvError::Empty)));
        std::fs::File::create_new(root.join("left-progress")).unwrap();
        await_marker(&root.join("right-done")).unwrap();
    }
    let (result, bytes) = outcome.recv_timeout(WAIT).unwrap();
    if damage {
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
        assert_eq!(bytes, vec![0xd3; 128 << 10]);
    } else {
        assert_eq!(result.unwrap(), 128 << 10);
        assert_eq!(bytes, vec![byte; 128 << 10]);
    }
    drop((peer, worker.join().unwrap()));
    session.join().unwrap();
    if !left {
        assert!(
            !root.join("release").exists(),
            "right must return while left is held"
        );
        std::fs::File::create_new(root.join("right-done")).unwrap();
    }
    eprintln!(
        "Pool PID {} {role} remote read exact; damage={damage}",
        std::process::id()
    );
}
