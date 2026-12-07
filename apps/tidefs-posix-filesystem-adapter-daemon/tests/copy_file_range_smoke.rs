// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Mounted FUSE integration smoke for copy_file_range through the VFS adapter.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::path::Path;

mod fuse_mount_harness;
use fuse_mount_harness::{open_engine, open_read_write, read_all, request_ctx, MountedVfs};
use tidefs_vfs_engine::VfsEngine;
const FS_NAME: &str = "tidefs-copy-file-range";

fn open_write_only(path: &Path) -> File {
    OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open mounted VFS file write-only")
}

fn write_payload(path: &Path, payload: &[u8]) {
    let mut file = open_read_write(path);
    file.write_all(payload)
        .expect("write mounted copy_file_range fixture");
    file.flush().expect("flush mounted copy_file_range fixture");
}

fn copy_file_range_fd(
    src: &File,
    src_offset: Option<u64>,
    dst: &File,
    dst_offset: Option<u64>,
    len: usize,
) -> std::io::Result<usize> {
    let mut src_offset = src_offset.map(|offset| offset as libc::loff_t);
    let mut dst_offset = dst_offset.map(|offset| offset as libc::loff_t);
    let src_offset_ptr = src_offset
        .as_mut()
        .map_or(std::ptr::null_mut(), |offset| offset as *mut libc::loff_t);
    let dst_offset_ptr = dst_offset
        .as_mut()
        .map_or(std::ptr::null_mut(), |offset| offset as *mut libc::loff_t);

    // SAFETY: The file descriptors come from live `File` handles. Optional
    // offsets point to stack locals alive for the call, or are null as allowed
    // by copy_file_range.
    let result = unsafe {
        libc::copy_file_range(
            src.as_raw_fd(),
            src_offset_ptr,
            dst.as_raw_fd(),
            dst_offset_ptr,
            len,
            0,
        )
    };
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(result as usize)
    }
}

fn assert_copy_errno(
    src: &File,
    src_offset: Option<u64>,
    dst: &File,
    dst_offset: Option<u64>,
    len: usize,
    expected_errno: i32,
) {
    let err = copy_file_range_fd(src, src_offset, dst, dst_offset, len)
        .expect_err("mounted copy_file_range should fail");
    assert_eq!(err.raw_os_error(), Some(expected_errno));
}

#[test]
fn copy_file_range_between_files_copies_requested_bytes() {
    let mount = MountedVfs::new(FS_NAME, &["source.bin", "dest.bin"], &[]);
    let source_path = mount.path("/source.bin");
    let dest_path = mount.path("/dest.bin");
    write_payload(&source_path, b"0123456789abcdef");
    write_payload(&dest_path, b"AAAAAAAABBBBBBBB");
    let source = open_read_write(&source_path);
    let dest = open_read_write(&dest_path);

    let copied = copy_file_range_fd(&source, Some(4), &dest, Some(6), 5)
        .expect("copy range between mounted files");

    assert_eq!(copied, 5);
    assert_eq!(read_all(&source_path), b"0123456789abcdef");
    assert_eq!(read_all(&dest_path), b"AAAAAA45678BBBBB");
}

#[test]
fn copy_file_range_same_file_non_overlapping_range_succeeds() {
    let mount = MountedVfs::new(FS_NAME, &["self.bin"], &[]);
    let path = mount.path("/self.bin");
    write_payload(&path, b"abcdefghijklmnop");
    let file = open_read_write(&path);

    let copied = copy_file_range_fd(&file, Some(0), &file, Some(8), 4)
        .expect("copy non-overlapping range within one mounted file");

    assert_eq!(copied, 4);
    assert_eq!(read_all(&path), b"abcdefghabcdmnop");
}

#[test]
fn copy_file_range_zero_length_returns_zero_and_preserves_destination() {
    let mount = MountedVfs::new(FS_NAME, &["source.bin", "dest.bin"], &[]);
    let source_path = mount.path("/source.bin");
    let dest_path = mount.path("/dest.bin");
    write_payload(&source_path, b"copy nothing from here");
    write_payload(&dest_path, b"destination unchanged");
    let source = open_read_write(&source_path);
    let dest = open_read_write(&dest_path);

    let copied = copy_file_range_fd(&source, Some(0), &dest, Some(5), 0)
        .expect("zero-length mounted copy_file_range");

    assert_eq!(copied, 0);
    assert_eq!(read_all(&dest_path), b"destination unchanged");
}

#[test]
fn copy_file_range_source_offset_beyond_eof_returns_zero() {
    let mount = MountedVfs::new(FS_NAME, &["source.bin", "dest.bin"], &[]);
    let source_path = mount.path("/source.bin");
    let dest_path = mount.path("/dest.bin");
    write_payload(&source_path, b"short source");
    write_payload(&dest_path, b"unchanged destination");
    let source = open_read_write(&source_path);
    let dest = open_read_write(&dest_path);

    let copied = copy_file_range_fd(&source, Some(4096), &dest, Some(0), 32)
        .expect("copy range starting beyond mounted source EOF");

    assert_eq!(copied, 0);
    assert_eq!(read_all(&dest_path), b"unchanged destination");
}

#[test]
fn copy_file_range_same_file_overlapping_range_returns_einval() {
    let mount = MountedVfs::new(FS_NAME, &["overlap.bin"], &[]);
    let path = mount.path("/overlap.bin");
    write_payload(&path, b"abcdefghijklmnop");
    let file = open_read_write(&path);

    assert_copy_errno(&file, Some(0), &file, Some(3), 8, libc::EINVAL);
    assert_eq!(read_all(&path), b"abcdefghijklmnop");
}

#[test]
fn copy_file_range_rejects_write_only_source_fd() {
    let mount = MountedVfs::new(FS_NAME, &["source.bin", "dest.bin"], &[]);
    let source_path = mount.path("/source.bin");
    let dest_path = mount.path("/dest.bin");
    write_payload(&source_path, b"source requires a readable fd");
    write_payload(&dest_path, b"dest");
    let source = open_write_only(&source_path);
    let dest = open_read_write(&dest_path);

    assert_copy_errno(&source, Some(0), &dest, Some(0), 4, libc::EBADF);
    assert_eq!(read_all(&dest_path), b"dest");
}

// Both names refer to the same inode but the two opens have independent positions.
fn check_alias_copy(dir: &Path) {
    use std::io::{Seek, SeekFrom};
    let path = dir.join("original");
    let alias = dir.join("alias");
    fs::write(&path, b"abcdefghijklmnop").unwrap();
    fs::hard_link(&path, &alias).unwrap();
    let mut source = File::open(&path).unwrap();
    let mut dest = open_read_write(&alias);
    source.seek(SeekFrom::Start(12)).unwrap();
    dest.seek(SeekFrom::Start(15)).unwrap();
    assert_copy_errno(&source, None, &dest, None, 8, libc::EINVAL);
    assert_eq!(
        (
            source.stream_position().unwrap(),
            dest.stream_position().unwrap()
        ),
        (12, 15)
    );
    assert_eq!(fs::read(&path).unwrap(), b"abcdefghijklmnop");
    dest.seek(SeekFrom::Start(16)).unwrap();
    assert_eq!(
        copy_file_range_fd(&source, None, &dest, None, 8).unwrap(),
        4
    );
    assert_eq!(
        (
            source.stream_position().unwrap(),
            dest.stream_position().unwrap()
        ),
        (16, 20)
    );
    assert_eq!(fs::read(&alias).unwrap(), b"abcdefghijklmnopmnop");
    assert_eq!(
        copy_file_range_fd(&source, Some(20), &dest, Some(20), 8).unwrap(),
        0
    );
    assert_eq!(fs::metadata(&path).unwrap().len(), 20);
}

#[test]
fn alias_copy_mounted() {
    let mount = MountedVfs::new(FS_NAME, &[], &[]);
    check_alias_copy(&mount.mount);
}

#[test]
fn alias_copy_native_reference() {
    let dir = tempfile::tempdir().unwrap();
    check_alias_copy(dir.path());
}

#[test]
fn alias_copy_local_engine() {
    use tidefs_types_vfs_core::Errno;
    let dir = tempfile::tempdir().unwrap();
    let engine = open_engine(dir.path());
    let ctx = request_ctx();
    let root = engine.get_root_inode(&ctx).unwrap();
    let (a, src) = engine
        .create(root, b"original", 0o600, libc::O_RDWR as u32, &ctx)
        .unwrap();
    engine.write(&src, 0, b"abcdefghijklmnop", &ctx).unwrap();
    let linked = engine.link(a.inode_id, root, b"alias", &ctx).unwrap();
    let dst = engine
        .open(linked.inode_id, libc::O_RDWR as u32, &ctx)
        .unwrap();
    assert_eq!(
        engine.copy_file_range(&src, 12, &dst, 15, 8, &ctx),
        Err(Errno::EINVAL)
    );
    assert_eq!(engine.read(&src, 0, 32, &ctx).unwrap(), b"abcdefghijklmnop");
    assert_eq!(engine.copy_file_range(&src, 12, &dst, 16, 8, &ctx), Ok(4));
    assert_eq!(engine.copy_file_range(&src, 20, &dst, 20, 8, &ctx), Ok(0));
    assert_eq!(
        engine.read(&src, 0, 32, &ctx).unwrap(),
        b"abcdefghijklmnopmnop"
    );
    engine.release(&dst).unwrap();
    engine.release(&src).unwrap();
}

fn check_append_copy(dir: &Path) {
    use std::io::{Seek, SeekFrom};
    let source = dir.join("source");
    let dest = dir.join("dest");
    fs::write(&source, b"source").unwrap();
    fs::write(&dest, b"target").unwrap();
    // O_APPEND on a readable source is not a reason to reject the copy.
    let mut src = OpenOptions::new()
        .read(true)
        .append(true)
        .open(source)
        .unwrap();
    let mut dst = OpenOptions::new().append(true).open(&dest).unwrap();
    let ordinary = open_read_write(&dest);
    src.seek(SeekFrom::Start(2)).unwrap();
    dst.seek(SeekFrom::Start(1)).unwrap();
    for (input, output, len) in [
        (None, None, 2),
        (Some(0), Some(6), 2),
        (Some(6), Some(0), 2),
        (None, None, 0),
    ] {
        assert_copy_errno(&src, input, &dst, output, len, libc::EBADF);
        assert_eq!(
            (
                src.stream_position().unwrap(),
                dst.stream_position().unwrap()
            ),
            (2, 1)
        );
        assert_eq!(fs::read(&dest).unwrap(), b"target");
    }
    assert_eq!(
        copy_file_range_fd(&src, Some(0), &ordinary, Some(2), 2).unwrap(),
        2
    );
    assert_eq!(fs::read(&dest).unwrap(), b"tasoet");
}

#[test]
fn append_copy_native_reference() {
    let dir = tempfile::tempdir().unwrap();
    check_append_copy(dir.path());
}

#[test]
fn append_copy_mounted() {
    let mount = MountedVfs::new(FS_NAME, &[], &[]);
    check_append_copy(&mount.mount);
}

#[test]
fn append_copy_local_engine() {
    use tidefs_types_vfs_core::Errno;
    let dir = tempfile::tempdir().unwrap();
    let e = open_engine(dir.path());
    let ctx = request_ctx();
    let root = e.get_root_inode(&ctx).unwrap();
    let (a, src) = e
        .create(root, b"source", 0o600, libc::O_RDWR as u32, &ctx)
        .unwrap();
    let (b, dst) = e
        .create(root, b"dest", 0o600, libc::O_RDWR as u32, &ctx)
        .unwrap();
    e.write(&src, 0, b"source", &ctx).unwrap();
    e.write(&dst, 0, b"target", &ctx).unwrap();
    let flags = (libc::O_RDWR | libc::O_APPEND) as u32;
    let app = e.open(b.inode_id, flags, &ctx).unwrap();
    let input = e.open(a.inode_id, flags, &ctx).unwrap();
    for (offset, len) in [(0, 2), (6, 2), (0, 0)] {
        assert_eq!(
            e.copy_file_range(&input, offset, &app, 0, len, &ctx),
            Err(Errno::EBADF)
        );
    }
    assert_eq!(e.read(&dst, 0, 16, &ctx).unwrap(), b"target");
    assert_eq!(e.copy_file_range(&input, 0, &dst, 2, 2, &ctx), Ok(2));
    assert_eq!(e.read(&dst, 0, 16, &ctx).unwrap(), b"tasoet");
    // CREATE handles also carry O_APPEND. They must not reach the whole-file
    // copy path, even when writing an empty destination would look like append.
    let (_, created) = e.create(root, b"created", 0o600, flags, &ctx).unwrap();
    assert_eq!(
        e.copy_file_range(&input, 0, &created, 0, 6, &ctx),
        Err(Errno::EBADF)
    );
    assert!(e.read(&created, 0, 16, &ctx).unwrap().is_empty());
    for h in [created, app, input, dst, src] {
        e.release(&h).unwrap();
    }
}

const MIB: usize = 1024 * 1024;

// The 14 MiB store fits the source and one 4 MiB destination batch, but not two.
fn limited_copy_engine(
    store: &Path,
) -> tidefs_local_filesystem::vfs_engine_impl::VfsLocalFileSystem {
    use tidefs_local_filesystem::{
        vfs_engine_impl::VfsLocalFileSystem, LocalFileSystem, LocalFileSystemOpenConfig,
        LocalStorageAllocatorPolicy, RootAuthenticationKey,
    };
    let fs = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
        store,
        LocalFileSystemOpenConfig {
            options: Default::default(),
            allocator_policy: LocalStorageAllocatorPolicy::new(14 * MIB as u64, 1_000_000),
            root_authentication_key: RootAuthenticationKey::demo_key(),
            encryption: None,
            compression: None,
            log_device_device_path: None,
            recovery_policy: Default::default(),
            block_devices: None,
        },
    )
    .unwrap();
    VfsLocalFileSystem::new(fs)
}

fn copy_payload() -> Vec<u8> {
    (0..8 * MIB + 1).map(|i| (i % 251) as u8).collect()
}

#[test]
fn copy_file_range_capacity_refusal_reports_written_prefix() {
    use tidefs_types_vfs_core::Errno;
    let tmp = tempfile::tempdir().unwrap();
    let engine = limited_copy_engine(tmp.path());
    let ctx = request_ctx();
    let root = engine.get_root_inode(&ctx).unwrap();
    let (_, src) = engine
        .create(root, b"src", 0o600, libc::O_RDWR as u32, &ctx)
        .unwrap();
    let (_, dst) = engine
        .create(root, b"dst", 0o600, libc::O_RDWR as u32, &ctx)
        .unwrap();
    let payload = copy_payload();
    engine.write(&src, 0, &payload, &ctx).unwrap();
    engine.fsync(&src, false, &ctx).unwrap();
    let result = engine.copy_file_range(&src, 1, &dst, 0, (8 * MIB) as u64, &ctx);
    let size = engine
        .getattr(dst.inode_id, Some(&dst), &ctx)
        .unwrap()
        .posix
        .size;
    assert_eq!(size, (4 * MIB) as u64, "one complete batch should fit");
    assert_eq!(
        engine.read(&dst, 0, size as u32, &ctx).unwrap(),
        payload[1..=size as usize]
    );
    assert_eq!(
        result,
        Ok(size as u32),
        "the first batch is already visible"
    );
    assert_eq!(
        engine.copy_file_range(&src, 1 + size, &dst, size, (8 * MIB) as u64 - size, &ctx),
        Err(Errno::ENOSPC)
    );
    assert_eq!(
        engine
            .getattr(dst.inode_id, Some(&dst), &ctx)
            .unwrap()
            .posix
            .size,
        size
    );
    engine.release(&dst).unwrap();
    engine.release(&src).unwrap();
}

#[test]
fn copy_file_range_mounted_short_count_advances_both_positions() {
    use std::io::{Seek, SeekFrom};
    let payload = copy_payload();
    let mount = MountedVfs::new_with_engine(FS_NAME, |store| {
        let engine = limited_copy_engine(store);
        let ctx = request_ctx();
        let root = engine.get_root_inode(&ctx).unwrap();
        let (_, src) = engine
            .create(root, b"src", 0o600, libc::O_RDWR as u32, &ctx)
            .unwrap();
        engine.write(&src, 0, &payload, &ctx).unwrap();
        engine.fsync(&src, false, &ctx).unwrap();
        engine.release(&src).unwrap();
        engine
    });
    let mut src = File::open(mount.path("src")).unwrap();
    let path = mount.path("dst");
    let mut dst = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .unwrap();
    src.seek(SeekFrom::Start(1)).unwrap();
    let count = copy_file_range_fd(&src, None, &dst, None, 8 * MIB).unwrap();
    assert_eq!(count, 4 * MIB);
    let positions = (1 + count as u64, count as u64);
    assert_eq!(
        (
            src.stream_position().unwrap(),
            dst.stream_position().unwrap()
        ),
        positions
    );
    assert_copy_errno(&src, None, &dst, None, 8 * MIB - count, libc::ENOSPC);
    assert_eq!(
        (
            src.stream_position().unwrap(),
            dst.stream_position().unwrap()
        ),
        positions
    );
    assert_eq!(fs::read(path).unwrap(), payload[1..=count]);
}
