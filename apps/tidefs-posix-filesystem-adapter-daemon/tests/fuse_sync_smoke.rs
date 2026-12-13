// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Mounted fsync/fdatasync/fsyncdir smoke tests for the VFS-backed FUSE adapter.
//!
//! Consolidates coverage previously split across:
//! - fuse_fsync_smoke.rs (preview adapter fsync/fdatasync)
//! - fsync_fdatasync_tests.rs (VFS-backed fsync/fdatasync)
//! - fsyncdir_smoke.rs (VFS-backed fsyncdir)
//!
//! All tests use the unified MountedVfs harness through FuseVfsAdapter.

mod fuse_mount_harness;
use fuse_mount_harness::{open_read_write, read_all, MountedVfs};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;
use tidefs_cache_core::page_cache::PageCache;
use tidefs_local_filesystem::{
    human::local_filesystem::StoreOptions, LocalFileSystem, RootAuthenticationKey,
};

const FS_NAME: &str = "tidefs-fuse-sync-smoke";

fn mount_with_fresh_cache(mnt: &mut MountedVfs) -> Arc<PageCache> {
    let cache = Arc::new(PageCache::new(1024, 4096));
    mnt.mount_with_adapter(|adapter| adapter.with_writeback_page_cache(Arc::clone(&cache)));
    cache
}

fn new_cached(files: &[&str]) -> (MountedVfs, Arc<PageCache>) {
    let mut mnt = MountedVfs::seeded(FS_NAME, files, &[]);
    let cache = mount_with_fresh_cache(&mut mnt);
    (mnt, cache)
}

fn write_payload(path: &Path, payload: &[u8]) {
    let mut file = open_read_write(path);
    file.write_all(payload)
        .expect("write payload through mounted VFS file");
}

fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(path)
}

fn sync_directory(path: &Path) {
    let directory = open_directory(path).expect("open mounted VFS directory");
    directory
        .sync_all()
        .expect("fsyncdir mounted VFS directory");
}

fn write_file_create(path: &Path, payload: &[u8]) {
    let mut file = File::create(path).expect("create mounted VFS file");
    file.write_all(payload)
        .expect("write mounted VFS file payload");
}

fn assert_raw_errno(err: &io::Error, expected: i32) {
    assert_eq!(
        err.raw_os_error(),
        Some(expected),
        "unexpected error: {err}"
    );
}

// ===========================================================================
// fsync after write
// ===========================================================================

/// fsync on the same handle that performed the write survives remount.
#[test]
fn fsync_after_write_same_handle_survives_remount() {
    let mut mnt = MountedVfs::new(FS_NAME, &["fsync-same-handle.bin"], &[]);
    let path = mnt.path("/fsync-same-handle.bin");
    let payload = b"fsync on write handle survives VFS adapter remount\n";

    {
        let mut file = open_read_write(&path);
        file.write_all(payload).expect("write payload");
        file.sync_all().expect("fsync on write handle");
    }

    mnt.remount();

    assert_eq!(read_all(&mnt.path("/fsync-same-handle.bin")), payload);
}

/// fsync on a separate handle opened after write survives remount.
#[test]
fn fsync_after_write_close_survives_remount() {
    let mut mnt = MountedVfs::new(FS_NAME, &["fsync-separate-handle.bin"], &[]);
    let path = mnt.path("/fsync-separate-handle.bin");
    let payload = b"fsync on separate handle survives VFS adapter remount";

    write_payload(&path, payload);
    let file = open_read_write(&path);
    file.sync_all().expect("fsync mounted VFS file");
    drop(file);

    mnt.remount();

    assert_eq!(read_all(&mnt.path("/fsync-separate-handle.bin")), payload);
}

/// fsync after overwriting an existing file survives remount.
#[test]
fn fsync_after_overwrite_survives_remount() {
    let mut mnt = MountedVfs::new(FS_NAME, &["overwrite-sync.bin"], &[]);
    let path = mnt.path("/overwrite-sync.bin");

    write_payload(&path, b"stale payload");
    write_payload(&path, b"fresh payload");
    let file = open_read_write(&path);
    file.sync_all().expect("fsync overwritten mounted VFS file");
    drop(file);

    mnt.remount();

    assert_eq!(read_all(&mnt.path("/overwrite-sync.bin")), b"fresh payload");
}

// ===========================================================================
// fdatasync
// ===========================================================================

/// fdatasync on a clean (already-persisted) file handle succeeds and survives
/// remount.
#[test]
fn fdatasync_on_clean_file_handle_succeeds() {
    let mut mnt = MountedVfs::new(FS_NAME, &["fdatasync-clean.bin"], &[]);
    let path = mnt.path("/fdatasync-clean.bin");
    let payload = b"fdatasync on clean durable data succeeds\n";

    write_payload(&path, payload);
    let file = open_read_write(&path);
    file.sync_all().expect("fsync to make file durable");
    drop(file);

    {
        let file = File::open(&path).expect("open durable mounted file for fdatasync");
        file.sync_data().expect("fdatasync clean mounted file");
    }

    mnt.remount();

    assert_eq!(read_all(&mnt.path("/fdatasync-clean.bin")), payload);
}

/// fdatasync after writing survives remount.
#[test]
fn fdatasync_after_write_survives_remount() {
    let mut mnt = MountedVfs::new(FS_NAME, &["fdatasync-write.bin"], &[]);
    let path = mnt.path("/fdatasync-write.bin");
    let payload = b"fdatasync data survives VFS adapter remount";

    write_payload(&path, payload);
    let file = open_read_write(&path);
    file.sync_data().expect("fdatasync mounted VFS file");
    drop(file);

    mnt.remount();

    assert_eq!(read_all(&mnt.path("/fdatasync-write.bin")), payload);
}

// ===========================================================================
// fsync on read-only file
// ===========================================================================

/// fsync on a read-only file descriptor succeeds (no error).
#[test]
fn sync_all_on_read_only_file_is_accepted() {
    let mnt = MountedVfs::new(FS_NAME, &["read-only-sync.bin"], &[]);
    let path = mnt.path("/read-only-sync.bin");
    let payload = b"read-only fsync uses the live FUSE file handle";

    write_payload(&path, payload);

    let file = File::open(&path).expect("open mounted VFS file read-only");
    file.sync_all().expect("fsync read-only mounted VFS file");

    assert_eq!(read_all(&path), payload);
}

// ===========================================================================
// fsync after truncate
// ===========================================================================

/// fsync after truncate + seek + partial overwrite survives remount.
#[test]
fn fsync_after_truncate_survives_remount() {
    let mut mnt = MountedVfs::new(FS_NAME, &["truncate-sync.bin"], &[]);
    let path = mnt.path("/truncate-sync.bin");

    {
        let mut file = File::create(&path).expect("create mounted file for truncate test");
        file.write_all(b"0123456789abcdef")
            .expect("write initial payload");
        file.set_len(6).expect("truncate mounted file");
        file.seek(SeekFrom::Start(0))
            .expect("seek mounted file after truncate");
        file.write_all(b"SYNC")
            .expect("overwrite beginning of truncated file");
        file.sync_all().expect("fsync truncated mounted file");
    }

    mnt.remount();

    let remounted_path = mnt.path("/truncate-sync.bin");
    assert_eq!(
        fs::metadata(&remounted_path)
            .expect("metadata after remount")
            .len(),
        6
    );
    assert_eq!(read_all(&remounted_path), b"SYNC45");
}

// ===========================================================================
// fsync on directory
// ===========================================================================

/// fsync on a directory handle succeeds and the directory survives remount.
#[test]
fn fsync_on_directory_succeeds_and_survives_remount() {
    let mut mnt = MountedVfs::new(FS_NAME, &[], &["synced-dir"]);
    let dir = mnt.path("/synced-dir");

    let dir_handle = File::open(&dir).expect("open mounted VFS directory");
    dir_handle.sync_all().expect("fsync mounted VFS directory");
    drop(dir_handle);

    mnt.remount();

    assert!(mnt.path("/synced-dir").is_dir());
}

// ===========================================================================
// fsyncdir smoke
// ===========================================================================

/// fsyncdir on an empty directory succeeds.
#[test]
fn fsyncdir_empty_directory_succeeds() {
    let mnt = MountedVfs::new(FS_NAME, &[], &["empty-dir"]);

    sync_directory(&mnt.path("/empty-dir"));

    assert!(mnt.path("/empty-dir").is_dir());
}

/// fsyncdir on a directory with entries persists those entries across remount.
#[test]
fn fsyncdir_directory_entries_survive_remount() {
    let mut mnt = MountedVfs::new(FS_NAME, &[], &["synced-dir"]);
    let dir = mnt.path("/synced-dir");
    let child = dir.join("child.txt");
    let payload = b"directory entry survives fsyncdir remount";

    write_file_create(&child, payload);
    sync_directory(&dir);

    mnt.remount();

    assert_eq!(
        fs::read(mnt.path("/synced-dir/child.txt")).expect("read child after remount"),
        payload
    );
}

/// Parent-directory fsyncdir after mkdir persists the new directory through
/// remount.
#[test]
fn fsyncdir_after_mkdir_persists_new_directory_through_parent_sync() {
    let mut mnt = MountedVfs::new(FS_NAME, &[], &[]);
    let parent = mnt.path("/");
    let created = mnt.path("/created-dir");

    fs::create_dir(&created).expect("mkdir through mounted VFS");
    sync_directory(&parent);

    mnt.remount();

    assert!(mnt.path("/created-dir").is_dir());
}

/// Opening a regular file with O_DIRECTORY returns ENOTDIR.
#[test]
fn fsyncdir_regular_file_cannot_be_opened_as_directory() {
    let mnt = MountedVfs::new(FS_NAME, &["regular-file"], &[]);

    let err = open_directory(&mnt.path("/regular-file"))
        .expect_err("regular file should not produce a directory handle");

    assert_raw_errno(&err, libc::ENOTDIR);
}

// ===========================================================================
// PageCache writeback integration tests (issue #3538)
// ===========================================================================

/// Write data, fsync, and verify the writeback PageCache has no remaining
/// dirty pages for the inode — all were flushed.
#[test]
fn fsync_pagecache_writeback_clears_dirty_pages() {
    let (mnt, page_cache) = new_cached(&["fsync-pc.bin"]);
    let path = mnt.path("/fsync-pc.bin");
    let payload = &[0xAB_u8; 8192]; // 2 pages

    // Write 8 KiB of data through the FUSE mount.
    {
        let mut file = open_read_write(&path);
        file.write_all(payload).expect("write payload");
        // fsync triggers PageCache writeback.
        file.sync_all().expect("fsync via FUSE mount");
    }

    // After fsync, the writeback PageCache should have no dirty pages
    // for this inode (all were written back and cleared).
    // We need the inode number.  Since the file was newly created as
    // the first child of the root, it should be inode 2 or 3 depending
    // on root-inode numbering.  We iterate the dirty_pages list to
    // check virtually.
    assert!(
        page_cache.dirty_pages().is_empty(),
        "all dirty pages must be cleared after fsync"
    );

    // Read back to confirm data integrity.
    let readback = read_all(&path);
    assert_eq!(readback, payload);
}

/// Close does not retire dirty ownership. A successful fsync on a reopened
/// descriptor covers the same inode, after which a cold mount reads the bytes.
#[test]
fn close_retains_dirty_page_until_fsync_on_reopened_file() {
    use std::os::unix::fs::MetadataExt;
    let (mut mnt, page_cache) = new_cached(&[]);
    let path = mnt.path("/flush-pc.bin");
    let payload = b"close is not a durability barrier";
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    let ino = file.metadata().unwrap().ino();
    file.write_all(payload).unwrap();
    drop(file);
    assert!(
        page_cache.has_dirty_pages_for_inode(ino),
        "close lost dirty ownership"
    );
    let reopened = open_read_write(&path);
    assert_eq!(reopened.metadata().unwrap().ino(), ino);
    reopened.sync_all().unwrap();
    assert!(
        !page_cache.has_dirty_pages_for_inode(ino),
        "fsync did not retire the dirty page"
    );
    drop(reopened);

    // Remount and verify data survived.
    mnt.unmount();
    let fresh = mount_with_fresh_cache(&mut mnt);
    assert!(fresh.is_empty(), "remount must not reuse cached file pages");
    assert_eq!(read_all(&mnt.path("/flush-pc.bin")), payload);
}

/// A file sync through a hard link must not retire another inode's
/// adapter dirty page, even if the Pool publishes both files together.
#[test]
fn fsync_through_alias_leaves_peer_adapter_page_dirty() {
    use std::os::unix::fs::MetadataExt;

    let (mut mount, cache) = new_cached(&["file", "peer"]);
    let path = mount.path("/file");
    let alias = mount.path("/alias");
    fs::hard_link(&path, &alias).unwrap();
    let mut file = open_read_write(&path);
    let alias = open_read_write(&alias);
    let mut peer = open_read_write(&mount.path("/peer"));
    let ino = file.metadata().unwrap().ino();
    let peer_ino = peer.metadata().unwrap().ino();
    assert_eq!(alias.metadata().unwrap().ino(), ino);
    assert_ne!(peer_ino, ino);
    file.write_all(&[0x41; 4096]).unwrap();
    peer.write_all(&[0x42; 4096]).unwrap();
    assert!(cache.has_dirty_pages_for_inode(ino));
    assert!(cache.has_dirty_pages_for_inode(peer_ino));
    alias.sync_all().unwrap();
    assert!(!cache.has_dirty_pages_for_inode(ino));
    assert!(cache.has_dirty_pages_for_inode(peer_ino));
    peer.sync_data().unwrap();
    assert!(!cache.has_dirty_pages_for_inode(peer_ino));
    drop((file, alias, peer));
    mount.remount();
    assert_eq!(read_all(&mount.path("/alias")), [0x41; 4096]);
    assert_eq!(read_all(&mount.path("/peer")), [0x42; 4096]);
}

/// A refused Pool publication must not retire the mounted adapter's dirty
/// page. This is the synchronous reference behavior for a parked fsync.
#[test]
fn fsync_root_sync_refusal_retains_mounted_dirty_page() {
    use std::os::unix::fs::MetadataExt;
    use tidefs_local_filesystem::vfs_engine_impl::VfsLocalFileSystem;
    use tidefs_posix_filesystem_adapter_daemon::fuse_vfs_adapter::FuseVfsAdapter;

    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let fs = LocalFileSystem::open_with_block_devices(
        dir.path(),
        &[member],
        StoreOptions::default(),
        RootAuthenticationKey::demo_key(),
    )
    .unwrap();
    let engine = VfsLocalFileSystem::new(fs);
    let owner = engine.shared_pool_owner();
    let tracker = owner.borrow().clone_writeback_range_tracker().unwrap();
    let cache = Arc::new(PageCache::new(8, 4096));
    let adapter = FuseVfsAdapter::new(Box::new(engine))
        .unwrap()
        .with_writeback_page_cache(Arc::clone(&cache))
        .with_writeback_range_tracker(Arc::clone(&tracker));
    let mount = dir.path().join("mount");
    fs::create_dir(&mount).unwrap();
    let session = fuser::spawn_mount2(adapter, &mount, &fuse_mount_harness::mount_options(FS_NAME))
        .expect("mount actual FUSE adapter");

    let original = mount.join("original");
    let alias = mount.join("alias");
    let mut file = File::create(&original).unwrap();
    file.write_all(&[0x41; 4096]).unwrap();
    fs::hard_link(&original, &alias).unwrap();
    file.sync_all().unwrap();
    let ino = file.metadata().unwrap().ino();
    assert_eq!(fs::metadata(&alias).unwrap().ino(), ino);
    assert!(!cache.has_dirty_pages_for_inode(ino));
    owner.borrow_mut().set_auto_commit(false).unwrap();
    let mut alias = open_read_write(&alias);
    alias.write_all(&[0x42; 4096]).unwrap();
    assert!(cache.has_dirty_pages_for_inode(ino));

    let inode = tidefs_types_vfs_core::InodeId::new(ino);
    assert!(tracker.lock().unwrap().is_dirty(inode));
    let predecessor = {
        let mut fs = owner.borrow_mut();
        let predecessor = fs.committed_root_pointer();
        fs.pool_runtime_mut("arm test root-sync refusal")
            .unwrap()
            .fail_next_root_sync_for_test(io::Error::from_raw_os_error(libc::EIO));
        predecessor
    };
    // Sync through the other live handle, not the descriptor that wrote.
    assert_raw_errno(&file.sync_all().unwrap_err(), libc::EIO);
    {
        let fs = owner.borrow();
        assert!(fs.mutation_requires_reopen());
        assert_eq!(fs.committed_root_pointer(), predecessor);
    }
    assert!(cache.has_dirty_pages_for_inode(ino));
    {
        use tidefs_local_filesystem::dirty_page_tracker::DirtyLifecycleState;
        let ranges = tracker.lock().unwrap();
        assert!(ranges.overlaps_lifecycle(inode, 0, 4096, DirtyLifecycleState::ErrorPoisoned));
    }
    assert_raw_errno(&alias.sync_all().unwrap_err(), libc::EIO);
    assert!(cache.has_dirty_pages_for_inode(ino));

    drop((alias, file));
    let teardown = session.join().unwrap_err();
    assert_eq!(teardown.kind(), io::ErrorKind::Other);
    assert_eq!(
        teardown.to_string(),
        format!("FUSE filesystem teardown: {}", io::Error::from_raw_os_error(libc::EIO))
    );
    assert!(cache.has_dirty_pages_for_inode(ino));
}

/// Write data, fsync, then check that the writeback PageCache has
/// evictable clean pages (not dirty, not pinned) for the written ranges.
#[test]
fn fsync_pagecache_pages_are_clean_not_pinned_after_writeback() {
    let (mnt, page_cache) = new_cached(&["clean-pages.bin"]);
    let path = mnt.path("/clean-pages.bin");

    // Write 12 KiB (3 pages).
    {
        let mut file = open_read_write(&path);
        file.write_all(&[0xCC_u8; 12288]).expect("write 3 pages");
        file.sync_all().expect("fsync");
    }

    // All dirty pages must be clean now.
    assert!(
        page_cache.dirty_pages().is_empty(),
        "all dirty pages must be cleared after fsync"
    );

    // The pages should still be resident (clean, evictable) in the cache
    // since mark_dirty inserted them and complete_writeback made them clean.
    // We can't directly count by inode without knowing the inode number,
    // but we can verify the cache is non-empty.
    assert!(
        page_cache.len() >= 3,
        "at least 3 pages should remain resident after fsync"
    );

    // Read back and verify data.
    assert_eq!(read_all(&path), &[0xCC_u8; 12288]);
}

/// Write through FUSE, fsync, verify data persists across remount,
/// and confirm the writeback PageCache dirty-set is empty after fsync.
#[test]
fn fsync_pagecache_writeback_remount_persistence() {
    let (mut mnt, page_cache) = new_cached(&["persist-pc.bin"]);
    let path = mnt.path("/persist-pc.bin");
    let payload = b"fsync pagecache writeback survives remount cycle";

    {
        let mut file = open_read_write(&path);
        file.write_all(payload).expect("write payload");
        file.sync_all().expect("fsync");
    }

    assert!(page_cache.dirty_pages().is_empty());

    mnt.unmount();
    let fresh = mount_with_fresh_cache(&mut mnt);
    assert!(fresh.is_empty(), "remount must not reuse cached file pages");
    assert_eq!(read_all(&mnt.path("/persist-pc.bin")), payload);
}

// ===========================================================================
// Object-store persistence verification (issue #3732)
// ===========================================================================

/// Write through FUSE, fsync, unmount, then open the same LocalFileSystem
/// store directly (bypassing FUSE) and verify the data is present in the
/// backing store after clean unmount. Shutdown also syncs, so this read
/// alone does not isolate the effect of fsync from the shutdown barrier.
#[test]
fn fsync_flushes_writeback_to_object_store_verified_direct() {
    let (mut mnt, page_cache) = new_cached(&["store-verify.bin"]);
    let path = mnt.path("/store-verify.bin");
    let payload: Vec<u8> = (0..2048u16).map(|i| (i % 251) as u8).collect();

    // Write through FUSE mount, then fsync.
    {
        let mut file = open_read_write(&path);
        file.write_all(&payload).expect("write payload via FUSE");
        file.sync_all().expect("fsync via FUSE");
    }

    // PageCache dirty set must be empty after fsync.
    assert!(
        page_cache.dirty_pages().is_empty(),
        "no dirty pages should remain after fsync"
    );

    // Unmount to flush all adapter state.
    mnt.unmount();

    // Open the store directly via LocalFileSystem (bypass FUSE entirely).
    {
        let store_path = mnt.store.clone();
        let direct_fs = LocalFileSystem::open_with_root_authentication_key(
            &store_path,
            StoreOptions::default(),
            RootAuthenticationKey::demo_key(),
        )
        .expect("open LocalFileSystem directly on object store");

        // Read the file directly through LocalFileSystem, not through FUSE.
        let direct_read = direct_fs
            .read_file("/store-verify.bin")
            .expect("read file directly from LocalFileSystem");
        assert_eq!(
            direct_read, payload,
            "data read directly from object store must match written payload"
        );

        // Verify the store has committed objects via filesystem stats.
        let stats = direct_fs.stats();
        assert!(
            stats.object_store.live_objects > 0,
            "object store must contain at least one live object after fsync"
        );
    }
}

// ===========================================================================
// fdatasync object-store persistence verification (issue #3732)
// ===========================================================================

/// Write through FUSE, fdatasync, unmount, then open the local store
/// directly and verify data is present.  Same pattern as the fsync
/// variant but uses fdatasync (sync_data) instead of sync_all.
#[test]
fn fdatasync_flushes_writeback_to_object_store_verified_direct() {
    let (mut mnt, page_cache) = new_cached(&["fdatasync-store.bin"]);
    let path = mnt.path("/fdatasync-store.bin");
    let payload: Vec<u8> = (0..4096u16)
        .map(|i| (i.wrapping_mul(17) % 251) as u8)
        .collect();

    // Write through FUSE mount, then fdatasync (data-only sync).
    {
        let mut file = open_read_write(&path);
        file.write_all(&payload).expect("write payload via FUSE");
        file.sync_data().expect("fdatasync via FUSE");
    }

    // PageCache dirty set must be empty after fdatasync.
    assert!(
        page_cache.dirty_pages().is_empty(),
        "no dirty pages should remain after fdatasync"
    );

    // Unmount to flush all adapter state.
    mnt.unmount();

    // Open the store directly via LocalFileSystem (bypass FUSE entirely).
    {
        let store_path = mnt.store.clone();
        let direct_fs = LocalFileSystem::open_with_root_authentication_key(
            &store_path,
            StoreOptions::default(),
            RootAuthenticationKey::demo_key(),
        )
        .expect("open LocalFileSystem directly on object store");

        let direct_read = direct_fs
            .read_file("/fdatasync-store.bin")
            .expect("read file directly from LocalFileSystem");
        assert_eq!(
            direct_read, payload,
            "data read directly from object store must match fdatasync'd payload"
        );

        let stats = direct_fs.stats();
        assert!(
            stats.object_store.live_objects > 0,
            "object store must contain at least one live object after fdatasync"
        );
    }
}
