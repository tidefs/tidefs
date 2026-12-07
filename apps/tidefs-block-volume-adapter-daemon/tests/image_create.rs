// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::{
    fs, io,
    os::unix::fs::{symlink, MetadataExt},
    path::Path,
    process::{Command, Stdio},
    sync::Barrier,
    thread,
    time::{Duration, Instant},
};
use tidefs_block_volume_adapter_core::{
    BlockVolumeFileImage as Image, BlockVolumeFileImageError, BlockVolumeGeometryRecord,
    BlockVolumeId,
};
fn geometry(blocks: usize) -> BlockVolumeGeometryRecord {
    BlockVolumeGeometryRecord::new(BlockVolumeId::new(1), 4096, blocks, 1)
}
fn occupied(path: &Path) {
    assert!(
        matches!(Image::create_zeroed(path,geometry(2)), Err(BlockVolumeFileImageError::Io(e)) if e.kind()==io::ErrorKind::AlreadyExists)
    );
}
#[test]
fn create_preserves_namespace_and_contents() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("disk");
    let alias = dir.path().join("alias");
    fs::write(&target, b"keep these bytes").unwrap();
    let inode = fs::metadata(&target).unwrap().ino();
    occupied(&target);
    symlink(&target, &alias).unwrap();
    occupied(&alias);
    assert_eq!(fs::read(&target).unwrap(), b"keep these bytes");
    assert_eq!(fs::metadata(&target).unwrap().ino(), inode);
    fs::remove_file(&target).unwrap();
    occupied(&alias);
    assert!(!target.exists());
    assert!(fs::symlink_metadata(&alias).unwrap().is_symlink());
}
#[test]
fn only_one_creator_publishes_a_complete_image() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("new");
    let start = Barrier::new(2);
    let create = |blocks| {
        start.wait();
        match Image::create_zeroed(&p, geometry(blocks)) {
            Ok(_) => Some(blocks),
            Err(BlockVolumeFileImageError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists => {
                None
            }
            other => panic!("unexpected: {other:?}"),
        }
    };
    let winner = thread::scope(|s| {
        let a = s.spawn(|| create(1));
        let b = create(2);
        let a = a.join().unwrap();
        assert_ne!(a.is_some(), b.is_some());
        a.or(b).unwrap()
    });
    assert_eq!(fs::read(&p).unwrap(), vec![0; 4096 * winner]);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
#[cfg(target_pointer_width = "64")]
#[test]
fn failed_sizing_publishes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("new");
    assert!(Image::create_zeroed(&p, geometry(1usize << 51)).is_err());
    assert!(!p.exists());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}
#[test]
fn serve_create_refuses_existing_data_before_starting_a_disk() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("disk");
    let bytes = vec![0x6a; 8192];
    fs::write(&p, &bytes).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"))
        .current_dir(dir.path())
        .args([
            "ublk-serve",
            "--backing-file",
            "disk",
            "--create",
            "--block-size",
            "4096",
            "--block-count",
            "2",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= end {
            child.kill().unwrap();
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    let actual = fs::read(p).unwrap();
    assert!(actual == bytes, "--create changed an existing image");
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("already exists"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
