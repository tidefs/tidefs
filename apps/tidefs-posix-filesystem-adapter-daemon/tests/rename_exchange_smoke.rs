// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

//! Mounted FUSE integration tests for RENAME_EXCHANGE through the VFS adapter.

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

#[allow(dead_code)]
mod fuse_mount_harness;
use fuse_mount_harness::MountedVfs;

const RENAME_NOREPLACE: u32 = 1;
const RENAME_EXCHANGE: u32 = 2;

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn test_lock() -> MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn rename_exchange(old_path: &Path, new_path: &Path) -> io::Result<()> {
    renameat2(old_path, new_path, RENAME_EXCHANGE)
}

fn renameat2(old_path: &Path, new_path: &Path, flags: u32) -> io::Result<()> {
    let old_c = CString::new(old_path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "old path contains nul byte"))?;
    let new_c = CString::new(new_path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "new path contains nul byte"))?;
    // SAFETY: both path buffers are NUL-terminated and alive for the
    // renameat2 syscall; AT_FDCWD and flags are copied scalar arguments.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            old_c.as_ptr(),
            libc::AT_FDCWD,
            new_c.as_ptr(),
            flags,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn assert_raw_errno(err: &io::Error, expected: i32) {
    assert_eq!(
        err.raw_os_error(),
        Some(expected),
        "unexpected error: {err}"
    );
}

#[test]
fn rename_exchange_swaps_regular_files_and_preserves_inodes() {
    let _guard = test_lock();
    let mnt = MountedVfs::new("tidefs-rename-exchange-smoke", &[], &[]);
    let left = mnt.path("/left.txt");
    let right = mnt.path("/right.txt");
    fs::write(&left, b"left contents").expect("write left file");
    fs::write(&right, b"right contents").expect("write right file");
    let left_fd = fs::File::open(&left).expect("open left before exchange");
    let right_fd = fs::File::open(&right).expect("open right before exchange");
    let left_before = left_fd.metadata().expect("left metadata before exchange");
    let right_before = right_fd.metadata().expect("right metadata before exchange");

    rename_exchange(&left, &right).expect("RENAME_EXCHANGE regular files through FUSE mount");

    let left_after = fs::metadata(&left).expect("left metadata after exchange");
    let right_after = fs::metadata(&right).expect("right metadata after exchange");
    assert_eq!(left_after.ino(), right_before.ino());
    assert_eq!(right_after.ino(), left_before.ino());
    assert_eq!(
        fs::read(&left).expect("read exchanged left"),
        b"right contents"
    );
    assert_eq!(
        fs::read(&right).expect("read exchanged right"),
        b"left contents"
    );

    let mut left_bytes = [0; b"left contents".len()];
    let mut right_bytes = [0; b"right contents".len()];
    left_fd
        .read_exact_at(&mut left_bytes, 0)
        .expect("read held left descriptor");
    right_fd
        .read_exact_at(&mut right_bytes, 0)
        .expect("read held right descriptor");
    assert_eq!(&left_bytes, b"left contents");
    assert_eq!(&right_bytes, b"right contents");
}

#[test]
fn rename_exchange_swaps_directories_across_parents() {
    let _guard = test_lock();
    let mnt = MountedVfs::new("tidefs-rename-exchange-smoke", &[], &[]);
    fs::create_dir(mnt.path("/a")).expect("create parent a");
    fs::create_dir(mnt.path("/b")).expect("create parent b");
    fs::create_dir(mnt.path("/a/left")).expect("create left dir");
    fs::create_dir(mnt.path("/b/right")).expect("create right dir");
    fs::create_dir(mnt.path("/a/left/left-child")).expect("create left child dir");
    fs::create_dir(mnt.path("/b/right/right-child")).expect("create right child dir");
    fs::write(mnt.path("/a/left/left-child/marker.txt"), b"left child")
        .expect("write left child marker");
    fs::write(mnt.path("/b/right/right-child/marker.txt"), b"right child")
        .expect("write right child marker");
    let left_before = fs::metadata(mnt.path("/a/left")).expect("left dir before exchange");
    let right_before = fs::metadata(mnt.path("/b/right")).expect("right dir before exchange");

    rename_exchange(&mnt.path("/a/left"), &mnt.path("/b/right"))
        .expect("RENAME_EXCHANGE directories through FUSE mount");

    let left_after = fs::metadata(mnt.path("/a/left")).expect("left dir after exchange");
    let right_after = fs::metadata(mnt.path("/b/right")).expect("right dir after exchange");
    assert_eq!(left_after.ino(), right_before.ino());
    assert_eq!(right_after.ino(), left_before.ino());
    assert_eq!(
        fs::read(mnt.path("/a/left/right-child/marker.txt")).expect("read exchanged right child"),
        b"right child"
    );
    assert_eq!(
        fs::read(mnt.path("/b/right/left-child/marker.txt")).expect("read exchanged left child"),
        b"left child"
    );
    assert_eq!(
        fs::metadata(mnt.path("/a/left/right-child/.."))
            .expect("metadata through right child parent")
            .ino(),
        left_after.ino()
    );
    assert_eq!(
        fs::metadata(mnt.path("/b/right/left-child/.."))
            .expect("metadata through left child parent")
            .ino(),
        right_after.ino()
    );
}

#[test]
fn rename_exchange_file_and_nonempty_directory_survives_remount() {
    let _guard = test_lock();
    let mut mnt = MountedVfs::new("tidefs-rename-exchange-smoke", &[], &["a", "b"]);
    let file = mnt.path("/a/plain-file");
    let dir = mnt.path("/b/plain-dir");
    fs::write(&file, b"plain file").expect("write file");
    fs::create_dir(&dir).expect("create dir");
    fs::write(dir.join("child"), b"child data").expect("write child");
    let file_ino = fs::metadata(&file).expect("file before exchange").ino();
    let dir_ino = fs::metadata(&dir).expect("dir before exchange").ino();
    let child_ino = fs::metadata(dir.join("child"))
        .expect("child before exchange")
        .ino();

    rename_exchange(&file, &dir).expect("exchange file and nonempty directory across parents");

    let assert_exchanged = || {
        let from = fs::metadata(&file).expect("directory at the file's old name");
        let to = fs::metadata(&dir).expect("file at the directory's old name");
        assert!(from.is_dir());
        assert!(to.is_file());
        assert_eq!(from.ino(), dir_ino);
        assert_eq!(to.ino(), file_ino);
        assert_eq!(fs::read(&dir).expect("read exchanged file"), b"plain file");
        let child = file.join("child");
        assert_eq!(
            fs::metadata(&child)
                .expect("read exchanged child metadata")
                .ino(),
            child_ino
        );
        assert_eq!(
            fs::read(child).expect("read exchanged child"),
            b"child data"
        );
    };
    assert_exchanged();
    for parent in [mnt.path("/a"), mnt.path("/b")] {
        fs::File::open(parent)
            .expect("open parent")
            .sync_all()
            .expect("sync parent");
    }
    mnt.remount();
    assert_exchanged();
}

#[test]
fn rename_exchange_missing_source_returns_enoent() {
    let _guard = test_lock();
    let mnt = MountedVfs::new("tidefs-rename-exchange-smoke", &[], &[]);
    let missing = mnt.path("/missing.txt");
    let present = mnt.path("/present.txt");
    fs::write(&present, b"present").expect("write present file");

    let err = rename_exchange(&missing, &present).expect_err("missing source should fail");

    assert_raw_errno(&err, libc::ENOENT);
}

#[test]
fn rename_exchange_same_name_is_noop() {
    let _guard = test_lock();
    let mnt = MountedVfs::new("tidefs-rename-exchange-smoke", &[], &[]);
    let same = mnt.path("/same.txt");
    fs::write(&same, b"same contents").expect("write file");
    let before = fs::metadata(&same).expect("metadata before same-name exchange");

    rename_exchange(&same, &same).expect("same-name RENAME_EXCHANGE should succeed");

    let after = fs::metadata(&same).expect("metadata after same-name exchange");
    assert_eq!(after.ino(), before.ino());
    assert_eq!(fs::read(&same).expect("read same file"), b"same contents");
}

#[test]
fn rename_exchange_combined_with_noreplace_returns_einval() {
    let _guard = test_lock();
    let mnt = MountedVfs::new("tidefs-rename-exchange-smoke", &[], &[]);
    let left = mnt.path("/left.txt");
    let right = mnt.path("/right.txt");
    fs::write(&left, b"left").expect("write left file");
    fs::write(&right, b"right").expect("write right file");

    let err = renameat2(&left, &right, RENAME_EXCHANGE | RENAME_NOREPLACE)
        .expect_err("combined flags should fail");

    assert_raw_errno(&err, libc::EINVAL);
}
