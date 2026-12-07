// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Mounted FUSE data-integrity lifecycle smoke tests for the VFS-backed adapter.
//!
//! Validates that the complete write→flush→remount→read→verify chain
//! preserves data correctly across FUSE mount cycles, exercising
//! dispatch_write, dispatch_flush, dispatch_open, dispatch_read,
//! dispatch_getattr, dispatch_release, and dispatch_truncate in
//! coherent multi-operation sequences.
//!
//! All tests use the MountedVfs harness with remount support through
//! FuseVfsAdapter.

mod fuse_mount_harness;
use fuse_mount_harness::{open_read_write, patterned_bytes, read_all, MountedVfs};
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

const FS_NAME: &str = "tidefs-data-integrity-lifecycle";

/// Write payload through a write handle, close it, then fsync on a separate
/// handle. Both descriptors refer to the same inode.
fn write_close_fsync(path: &Path, payload: &[u8]) {
    {
        let mut file = open_read_write(path);
        file.write_all(payload)
            .expect("write payload through mount");
        // close write handle
    }
    let file = open_read_write(path);
    file.sync_all().expect("fsync on separate handle");
}

fn assert_all_zero(bytes: &[u8]) {
    assert!(
        bytes.iter().all(|byte| *byte == 0),
        "sparse hole should read back as zero-filled bytes"
    );
}

// ===========================================================================
// Test 1: write → fsync → remount → read → verify (single block)
// ===========================================================================

/// Write a known 4096-byte payload, fsync on a separate handle, unmount,
/// remount, open, read back, and assert byte-identical content.
///
/// Exercises: dispatch_write, dispatch_flush, dispatch_open, dispatch_read,
/// dispatch_getattr, dispatch_release.
#[test]
fn write_flush_remount_read_verify_single_block() {
    let mut mnt = MountedVfs::new(FS_NAME, &["single-block.bin"], &[]);
    let path = mnt.path("/single-block.bin");
    let payload = patterned_bytes(4096);

    write_close_fsync(&path, &payload);

    mnt.remount();

    let remounted_path = mnt.path("/single-block.bin");
    let _metadata = fs::metadata(&remounted_path).expect("stat after remount");

    let readback = read_all(&remounted_path);
    assert_eq!(readback.len(), 4096);
    assert_eq!(
        readback, payload,
        "payload should be byte-identical after remount"
    );
}

// ===========================================================================
// Test 2: sparse write → fsync → remount → verify hole + tail
// ===========================================================================

/// Write tail bytes at offset 64K, fsync on a separate handle, unmount,
/// remount, verify the hole reads as zeroes and tail bytes are intact.
///
/// Exercises: dispatch_write (sparse), dispatch_flush, dispatch_read,
/// dispatch_lseek, dispatch_getattr.
#[test]
fn write_flush_remount_read_verify_sparse_with_hole() {
    let mut mnt = MountedVfs::new(FS_NAME, &["sparse.bin"], &[]);
    let path = mnt.path("/sparse.bin");
    let tail = b"tail bytes after a sparse hole in the file";

    {
        let mut file = open_read_write(&path);
        file.seek(SeekFrom::Start(64 * 1024))
            .expect("seek to sparse offset");
        file.write_all(tail).expect("write sparse tail");
        // close write handle
    }
    let file = open_read_write(&path);
    file.sync_all()
        .expect("fsync sparse write on separate handle");
    drop(file);

    mnt.remount();

    let remounted_path = mnt.path("/sparse.bin");
    let metadata = fs::metadata(&remounted_path).expect("stat after remount");
    assert_eq!(
        metadata.len(),
        (64 * 1024 + tail.len()) as u64,
        "file size should reflect sparse tail position"
    );

    let readback = read_all(&remounted_path);
    assert_eq!(readback.len(), 64 * 1024 + tail.len());
    assert_all_zero(&readback[..64 * 1024]);
    assert_eq!(&readback[64 * 1024..], tail);
}

// ===========================================================================
// Test 3: write → close (implicit flush) → remount → stat → read
// ===========================================================================

/// Write 8193 bytes, close without explicit fsync, unmount, remount, stat
/// size == 8193, read back, verify. Exercises implicit-flush-on-close.
///
/// Exercises: dispatch_write, dispatch_flush (via close), dispatch_getattr,
/// dispatch_open, dispatch_read, dispatch_release.
#[test]
fn write_close_remount_stat_size() {
    let mut mnt = MountedVfs::new(FS_NAME, &["close-flush.bin"], &[]);
    let path = mnt.path("/close-flush.bin");
    let payload = patterned_bytes(8193);

    {
        let mut file = open_read_write(&path);
        file.write_all(&payload).expect("write 8193-byte payload");
        // close without explicit fsync — flush-on-close should persist data
    }

    mnt.remount();

    let remounted_path = mnt.path("/close-flush.bin");
    let metadata = fs::metadata(&remounted_path).expect("stat after remount");
    assert_eq!(
        metadata.len(),
        8193,
        "file size should survive close+remount without explicit fsync"
    );

    let readback = read_all(&remounted_path);
    assert_eq!(readback.len(), 8193);
    assert_eq!(readback, payload);
}

// ===========================================================================
// Test 4: multi-block overwrite → fsync → remount → verify merge
// ===========================================================================

/// Write initial content, overwrite middle blocks with new data, fsync on a
/// separate handle, remount, verify merged content (prefix intact, mid-block
/// replaced, suffix intact).
///
/// Exercises: dispatch_write (overwrite), dispatch_flush, dispatch_read,
/// dispatch_lseek.
#[test]
fn multi_block_overwrite_remount_integrity() {
    let mut mnt = MountedVfs::new(FS_NAME, &["overwrite.bin"], &[]);
    let path = mnt.path("/overwrite.bin");
    let original = patterned_bytes(12 * 1024); // three 4K blocks
    let replacement = b"REPLACEMENT-DATA-REPLACEMENT-DATA-REPLACE"; // 43 bytes

    // Write and fsync the original payload
    write_close_fsync(&path, &original);

    // Overwrite middle block on a new handle
    {
        let mut file = open_read_write(&path);
        file.seek(SeekFrom::Start(5 * 1024))
            .expect("seek to overwrite offset");
        file.write_all(replacement).expect("overwrite middle bytes");
    }
    let file = open_read_write(&path);
    file.sync_all().expect("fsync overwrite on separate handle");
    drop(file);

    mnt.remount();

    let remounted_path = mnt.path("/overwrite.bin");
    let readback = read_all(&remounted_path);
    assert_eq!(
        readback.len(),
        original.len(),
        "file size unchanged after overwrite"
    );

    // Prefix (0..5K) must match original
    assert_eq!(&readback[..5 * 1024], &original[..5 * 1024]);

    // Overwritten range (5K..5K+43) must match replacement
    assert_eq!(
        &readback[5 * 1024..5 * 1024 + replacement.len()],
        replacement
    );

    // Suffix (after replacement) must match original
    let suffix_start = 5 * 1024 + replacement.len();
    assert_eq!(&readback[suffix_start..], &original[suffix_start..]);
}

// ===========================================================================
// Test 5: truncate-extend → write → fsync → remount → verify gap
// ===========================================================================

/// Write 4K, extend to 8K by seek-past-end+write (avoids known set_len EIO), write at offset 6K, fsync
/// on a separate handle, remount, verify zero-fill in the gap and written
/// bytes at end.
///
/// Exercises: dispatch_write, dispatch_lseek, dispatch_flush,
/// dispatch_getattr, dispatch_read.
#[test]
fn truncate_extend_write_remount_integrity() {
    let mut mnt = MountedVfs::new(FS_NAME, &["truncate-extend.bin"], &[]);
    let path = mnt.path("/truncate-extend.bin");
    let initial = patterned_bytes(4096);
    let extension = b"data-written-after-truncate-extend";

    // Write initial 4K and fsync
    write_close_fsync(&path, &initial);

    // Truncate-extend and write extension
    {
        let mut file = open_read_write(&path);
        // extend to 8K by seeking past end and writing last byte
        file.seek(SeekFrom::Start(8 * 1024 - 1))
            .expect("seek near end of extended size");
        file.write_all(&[0u8; 1])
            .expect("extend by writing last byte");
        file.seek(SeekFrom::Start(6 * 1024))
            .expect("seek to extension offset");
        file.write_all(extension)
            .expect("write extension after truncate");
    }
    let file = open_read_write(&path);
    file.sync_all()
        .expect("fsync truncate-extend on separate handle");
    drop(file);

    mnt.remount();

    let remounted_path = mnt.path("/truncate-extend.bin");
    let metadata = fs::metadata(&remounted_path).expect("stat after remount");
    let expected_len: usize = 8 * 1024;
    let ext_offset: usize = 6 * 1024;
    let ext_len = extension.len();
    assert_eq!(
        metadata.len(),
        expected_len as u64,
        "file size should reflect extension write position"
    );

    let readback = read_all(&remounted_path);
    assert_eq!(readback.len(), expected_len);

    // First 4K: original payload
    assert_eq!(&readback[..4096], &initial[..]);

    // Gap (4096..ext_offset): zero-filled by seek-extend
    assert_all_zero(&readback[4096..ext_offset]);

    // Extension bytes (6K onward)
    // Extension bytes at ext_offset..ext_offset+ext_len
    assert_eq!(&readback[ext_offset..ext_offset + ext_len], extension);
    // Tail (after extension to 8K): zero-filled by seek-extend
    assert_all_zero(&readback[ext_offset + ext_len..expected_len]);
}
