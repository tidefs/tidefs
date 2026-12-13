// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Mounted FUSE integration tests for release-side file and directory handle lifecycle.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, RawFd};
use std::sync::{Mutex, MutexGuard};
mod fuse_mount_harness;
use fuse_mount_harness::MountedVfs;

const FS_NAME: &str = "tidefs-flush-release-smoke";

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn serial_test_guard() -> MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn close_fd(fd: RawFd) -> io::Result<()> {
    // SAFETY: ownership of `fd` is transferred to this helper, and callers do
    // not use it after this close attempt.
    let result = unsafe { libc::close(fd) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn duplicate_fd(fd: RawFd) -> io::Result<File> {
    // SAFETY: `fd` is an open descriptor owned by the caller; `dup` returns a
    // new descriptor with independent ownership on success.
    let duplicate = unsafe { libc::dup(fd) };
    if duplicate < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: `duplicate` is the fresh descriptor returned by `dup`; this
        // transfers ownership into `File` exactly once.
        Ok(unsafe { File::from_raw_fd(duplicate) })
    }
}

fn read_file(path: &std::path::Path) -> Vec<u8> {
    fs::read(path).expect("read mounted VFS file")
}

#[test]
fn flush_release_close_reopen_preserves_written_bytes() {
    let _guard = serial_test_guard();
    let mnt = MountedVfs::new(FS_NAME, &[], &[]);
    let path = mnt.path("/close-reopen.txt");
    let payload = b"bytes written before release";

    {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create mounted VFS file");
        file.write_all(payload)
            .expect("write mounted VFS payload before close");
    }

    assert_eq!(read_file(&path), payload);
}

#[test]
fn flush_release_duplicate_fd_stays_live_until_last_close() {
    let _guard = serial_test_guard();
    let mnt = MountedVfs::new(FS_NAME, &[], &[]);
    let path = mnt.path("/duplicated-fd.txt");
    let payload = b"duplicate descriptor keeps the open file live";

    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("create mounted VFS file");
    file.write_all(payload).expect("write mounted VFS payload");
    file.seek(SeekFrom::Start(0)).expect("seek original handle");

    let mut duplicate = duplicate_fd(file.as_raw_fd()).expect("duplicate mounted VFS fd");
    drop(file);

    let mut readback = Vec::new();
    duplicate
        .read_to_end(&mut readback)
        .expect("read through duplicated fd after original close");
    assert_eq!(readback, payload);
    drop(duplicate);

    assert_eq!(read_file(&path), payload);
}

#[test]
fn flush_release_unlinked_open_file_survives_until_close() {
    let _guard = serial_test_guard();
    let mut mnt = MountedVfs::new(FS_NAME, &[], &[]);
    let path = mnt.path("/unlink-open.txt");
    let payload = vec![0x51; 128 * 1024];
    let sibling = mnt.path("/sibling");
    let mut kept = File::create(&sibling).unwrap();
    kept.write_all(b"durable sibling").unwrap();
    kept.sync_all().unwrap();
    drop(kept);

    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("create mounted VFS file");
    file.write_all(&payload)
        .expect("write mounted VFS payload before unlink");
    file.seek(SeekFrom::Start(0))
        .expect("seek before unlink read");

    fs::remove_file(&path).expect("unlink open mounted VFS file");
    assert!(
        !path.exists(),
        "path should disappear immediately after unlink"
    );

    let mut readback = Vec::new();
    file.read_to_end(&mut readback)
        .expect("read unlinked file through still-open handle");
    assert_eq!(readback, payload);

    let fd = file.into_raw_fd();
    close_fd(fd).expect("close unlinked mounted VFS file");
    assert!(
        !path.exists(),
        "path should stay absent after final release"
    );
    mnt.remount();
    assert!(!path.exists(), "unlinked inode reappeared after reopen");
    assert_eq!(read_file(&sibling), b"durable sibling");
}

#[test]
fn flush_release_closedir_after_empty_iteration_allows_rmdir() {
    let _guard = serial_test_guard();
    let mnt = MountedVfs::new(FS_NAME, &[], &[]);
    let dir = mnt.path("/iterated-dir");

    fs::create_dir(&dir).expect("create mounted VFS directory");
    let mut entries = fs::read_dir(&dir).expect("open and read mounted VFS directory");
    assert!(
        entries.next().is_none(),
        "newly-created directory should have no visible children"
    );
    drop(entries);

    fs::remove_dir(&dir).expect("rmdir after releasedir");
    assert!(
        !dir.exists(),
        "directory should be removed after releasedir"
    );
}

#[test]
fn flush_release_remount_persistence_write_close_reopen_preserves_data() {
    let _guard = serial_test_guard();
    let mut mnt = MountedVfs::new(FS_NAME, &[], &[]);
    let path = mnt.path("/remount-persist.txt");
    let payload = b"write close unmount remount read";

    // Write payload and close the file. close() triggers flush+release
    // through the FUSE adapter, which must persist dirty data to the
    // underlying block-volume store.
    {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create mounted VFS file");
        file.write_all(payload).expect("write mounted VFS payload");
        // file drops here → close() → FUSE flush → FUSE release
    }

    // Unmount and remount the same store. If flush+release correctly
    // persisted dirty data, the payload must survive the remount cycle.
    mnt.remount();

    let readback = fs::read(&path).expect("read mounted VFS file after remount");
    assert_eq!(readback, payload);
}

#[test]
fn flush_release_open_close_clean_file_returns_no_error() {
    // Open and immediately close a never-written file.  The close()
    // triggers FUSE flush + release on a clean inode; the dirty-state
    // short-circuit in dispatch_flush must return success without
    // initiating engine writeback.
    let _guard = serial_test_guard();
    let mnt = MountedVfs::new(FS_NAME, &[], &[]);
    let path = mnt.path("/clean-open-close.txt");

    {
        let _file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create mounted VFS file");
        // file drops here -> close() -> FUSE flush (clean short-circuit)
        //                     -> FUSE release
    }

    // Reopen and verify the file is empty (no spurious data from flush).
    let readback = fs::read(&path).expect("read clean file after close");
    assert!(readback.is_empty(), "clean file must be empty after close");
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires /dev/fuse and mount permission on a disposable Linux guest"]
fn buffered_sync_capacity_refusal_preserves_visible_and_reopened_bytes() {
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    use std::time::Duration;
    use tidefs_local_filesystem::{
        LocalFileSystem, LocalFileSystemOpenConfig, LocalStorageAllocatorPolicy,
        RootAuthenticationKey, content_chunk_size, vfs_engine_impl::VfsLocalFileSystem,
    };
    use tidefs_posix_filesystem_adapter_daemon::fuse_vfs_adapter::FuseVfsAdapter;

    let _guard = serial_test_guard();
    let scratch = tempfile::tempdir().unwrap();
    let store = scratch.path().join("store");
    let mount = scratch.path().join("mount");
    fs::create_dir(&store).unwrap();
    fs::create_dir(&mount).unwrap();
    let grain = u64::from(content_chunk_size());
    let key = RootAuthenticationKey::demo_key();
    let mut fs = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
        &store,
        LocalFileSystemOpenConfig {
            options: Default::default(),
            allocator_policy: LocalStorageAllocatorPolicy::new(2 * grain, 128),
            root_authentication_key: key,
            encryption: None,
            compression: None,
            log_device_device_path: None,
            recovery_policy: Default::default(),
            block_devices: None,
        },
    ).unwrap();
    fs.create_file("/payload", 0o600).unwrap();
    fs.replace_file("/payload", &[0x31; 32]).unwrap();
    fs.create_snapshot("keep").unwrap();
    fs.replace_file("/payload", &[0x42; 32]).unwrap();
    fs.fsync_all().unwrap();
    let adapter = FuseVfsAdapter::new(Box::new(VfsLocalFileSystem::new(fs))).unwrap();
    let session = fuser::spawn_mount2(adapter, &mount, &[]).unwrap();
    assert!(session.wait_until_initialized(Duration::from_secs(5)).unwrap());
    let path = mount.join("payload");
    let file = OpenOptions::new().read(true).write(true).custom_flags(libc::O_SYNC).open(&path).unwrap();
    let refused = file.write_at(&[0x51], grain).unwrap_err();
    assert_eq!(refused.raw_os_error(), Some(libc::ENOSPC));
    let mut prefix = [0; 32];
    file.read_exact_at(&mut prefix, 0).unwrap();
    assert_eq!(prefix, [0x42; 32]);
    let mut byte = [0];
    let n = file.read_at(&mut byte, grain).unwrap();
    let visible_len = file.metadata().unwrap().len();
    let sync = file.sync_all().err().and_then(|error| error.raw_os_error());
    let close = close_fd(file.into_raw_fd()).err().and_then(|error| error.raw_os_error());
    let teardown = session.join();
    eprintln!("buffered sync refusal: live_len={visible_len} tail_count={n} tail={} sync_errno={sync:?} close_errno={close:?} teardown={teardown:?}", byte[0]);

    let reopened = LocalFileSystem::open_with_root_authentication_key(&store, Default::default(), key).unwrap();
    let durable = reopened.read_file("/payload").unwrap();
    assert_eq!(durable.len(), 32);
    assert_eq!(durable, prefix);
    eprintln!("buffered sync refusal: reopened_len={}", durable.len());
    assert_eq!((visible_len, n), (32, 0), "refused synchronous bytes remained visible");
    assert_eq!((sync, close), (None, None));
    teardown.unwrap();
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires /dev/fuse and mount permission on a disposable Linux guest"]
fn mounted_snapshot_allocation_follows_the_last_retaining_name() {
    use std::os::unix::fs::symlink;
    use tidefs_local_filesystem::{
        LocalFileSystem, LocalFileSystemOpenConfig, LocalStorageAllocatorPolicy,
        RootAuthenticationKey, content_chunk_size, vfs_engine_impl::VfsLocalFileSystem,
    };

    let _guard = serial_test_guard();
    let grain = u64::from(content_chunk_size());
    let mut shared = None;
    let mut mount = MountedVfs::new_with_engine(FS_NAME, |store| {
        let mut fs = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
            store,
            LocalFileSystemOpenConfig {
                options: Default::default(),
                allocator_policy: LocalStorageAllocatorPolicy::new(2 * grain, 128),
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: Default::default(),
                block_devices: None,
            },
        ).unwrap();
        fs.create_file("/payload", 0o600).unwrap();
        fs.replace_file("/payload", &[0x31; 32]).unwrap();
        fs.create_snapshot("keep").unwrap();
        fs.create_clone("same", "keep").unwrap();
        fs.replace_file("/payload", &[0x42; 32]).unwrap();
        let engine = VfsLocalFileSystem::new(fs);
        shared = Some(engine.shared_pool_owner());
        engine
    });
    let owner = shared.unwrap();
    let link = mount.path("new-link");
    assert_eq!(symlink("payload", &link).unwrap_err().raw_os_error(), Some(libc::ENOSPC));
    owner.borrow_mut().delete_snapshot("keep").unwrap();
    assert_eq!(symlink("payload", &link).unwrap_err().raw_os_error(), Some(libc::ENOSPC));
    owner.borrow_mut().delete_clone("same").unwrap();
    symlink("payload", &link).unwrap();
    assert_eq!(read_file(&link), [0x42; 32]);
    drop(owner);
    mount.remount();
    assert_eq!(fs::read_link(&link).unwrap(), std::path::Path::new("payload"));
    assert_eq!(read_file(&link), [0x42; 32]);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "finite-limit capacity diagnostic; run on a disposable Linux FUSE guest"]
fn timed_warm_retained_snapshot_capacity_refusal() {
    use std::os::unix::fs::symlink;
    use std::time::Instant;
    use tidefs_cache_core::BudgetCategory::InodeState;
    use tidefs_local_filesystem::{
        LocalFileSystem, LocalFileSystemOpenConfig, LocalStorageAllocatorPolicy,
        RootAuthenticationKey, content_chunk_size, vfs_engine_impl::VfsLocalFileSystem,
    };

    const FILES: u64 = 128;
    const REQUESTS: usize = 1024;
    let _guard = serial_test_guard();
    let grain = u64::from(content_chunk_size());
    let old = [0x31; 32];
    let new = [0x42; 32];
    let mut budget = None;
    let mut mnt = MountedVfs::new_with_engine(FS_NAME, |store| {
        let mut fs = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
            store,
            LocalFileSystemOpenConfig {
                options: Default::default(),
                allocator_policy: LocalStorageAllocatorPolicy::new((FILES + 1) * grain, FILES + 2),
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: Default::default(),
                block_devices: None,
            },
        ).unwrap();
        for index in 0..FILES {
            let path = format!("/file-{index}");
            fs.create_file(&path, 0o600).unwrap();
            fs.replace_file(&path, &old).unwrap();
        }
        fs.create_snapshot("keep").unwrap();
        fs.replace_file("/file-0", &new).unwrap();
        fs.fsync_all().unwrap();
        let engine = VfsLocalFileSystem::new(fs);
        budget = Some(engine.shared_pool_owner().read_cache_budget());
        engine
    });
    let absent = mnt.path("over-capacity");
    let check = || assert_eq!(symlink("file-0", &absent).unwrap_err().raw_os_error(), Some(libc::ENOSPC));
    check();
    let (governor, dataset) = budget.unwrap();
    let warm_bytes = governor.partition_used(dataset, InodeState);
    let mut samples = Vec::with_capacity(REQUESTS);
    let start = Instant::now();
    for _ in 0..REQUESTS {
        let one = Instant::now();
        check();
        samples.push(one.elapsed().as_nanos());
    }
    let elapsed = start.elapsed();
    assert_eq!(governor.partition_used(dataset, InodeState), warm_bytes);
    assert_eq!(absent.symlink_metadata().unwrap_err().kind(), io::ErrorKind::NotFound);
    mnt.remount();
    assert_eq!(absent.symlink_metadata().unwrap_err().kind(), io::ErrorKind::NotFound);
    for index in 0..FILES {
        let payload = if index == 0 { new } else { old };
        assert_eq!(read_file(&mnt.path(&format!("file-{index}"))), payload);
    }
    samples.sort_unstable();
    eprintln!("retained_union requests={REQUESTS} keys={FILES} throughput={:.3} p95_ns={} retained_inode_bytes={warm_bytes}",
        REQUESTS as f64 / elapsed.as_secs_f64(), samples[(REQUESTS * 95).div_ceil(100) - 1]);
}

#[cfg(target_os = "linux")]
#[test]
fn snapshot_capacity_refusal_does_not_depend_on_retained_ram() {
    use std::os::unix::fs::symlink;
    use tidefs_cache_core::BudgetCategory::InodeState;
    use tidefs_local_filesystem::{
        LocalFileSystem, LocalFileSystemOpenConfig, LocalStorageAllocatorPolicy,
        RootAuthenticationKey, content_chunk_size, vfs_engine_impl::VfsLocalFileSystem,
    };

    let _guard = serial_test_guard();
    let grain = u64::from(content_chunk_size());
    let mut budget = None;
    let mut mnt = MountedVfs::new_with_engine(FS_NAME, |store| {
        let mut fs = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
            store,
            LocalFileSystemOpenConfig {
                options: Default::default(),
                allocator_policy: LocalStorageAllocatorPolicy::new(2 * grain, 128),
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: Default::default(),
                block_devices: None,
            },
        ).unwrap();
        fs.create_file("/payload", 0o600).unwrap();
        fs.replace_file("/payload", &[0x31; 32]).unwrap();
        fs.create_snapshot("keep").unwrap();
        fs.replace_file("/payload", &[0x42; 32]).unwrap();
        let engine = VfsLocalFileSystem::new(fs);
        let (governor, dataset) = engine.shared_pool_owner().read_cache_budget();
        let grant = governor.partition_limit(dataset, InodeState);
        assert!(grant > 0);
        governor.admit_for_partition(dataset, InodeState, grant).unwrap();
        budget = Some((governor, dataset, grant));
        engine
    });
    let path = mnt.path("payload");
    let (governor, dataset, grant) = budget.unwrap();
    let absent = mnt.path("new-link");
    // Creating a symlink plans its one-grain allocation before changing
    // the namespace. The live file and its snapshot already use both grains.
    let error = symlink("payload", &absent).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::ENOSPC));
    assert_eq!(governor.partition_used(dataset, InodeState), grant);
    assert_eq!(absent.symlink_metadata().unwrap_err().kind(), io::ErrorKind::NotFound);
    let live = read_file(&path);
    assert_eq!(live.len(), 32);
    assert_eq!(live, [0x42; 32]);
    governor.release_for_partition(dataset, InodeState, grant);
    mnt.remount();
    assert_eq!(absent.symlink_metadata().unwrap_err().kind(), io::ErrorKind::NotFound);
    let reopened = read_file(&path);
    assert_eq!(reopened.len(), 32);
    assert_eq!(reopened, live);
}
