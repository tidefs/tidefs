// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::task::Poll;
use std::time::{Duration, Instant};
use tidefs_local_filesystem::{
    content_chunk_size, vfs_engine_impl::VfsLocalFileSystem, LocalFileSystem,
    RootAuthenticationKey, DEFAULT_FILE_PERMISSIONS,
};
use tidefs_local_object_store::{host_foreground_io::Client, ObjectKey, StoreOptions};
use tidefs_posix_semantics::O_WRONLY;
use tidefs_vfs_engine::{FileBarrierAdmission, RequestCtx, VfsEngine, VfsEngineStatFs};

struct Host(Child);

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    _host: Host,
    member: PathBuf,
    metadata: PathBuf,
    options: StoreOptions,
}

fn fixture() -> Fixture {
    let binary = PathBuf::from(std::env::var_os("TIDEFS_HOST_IO_TEST_BINARY").unwrap());
    let dir = tempfile::tempdir().unwrap();
    let socket_dir = dir.path().join("host");
    fs::create_dir(&socket_dir).unwrap();
    fs::set_permissions(&socket_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let mut host = Host(Command::new(binary).arg(&socket_dir).args(["2", "2"]).spawn().unwrap());
    let end = Instant::now() + Duration::from_secs(8);
    while !["read", "write"].iter().all(|lane| {
        fs::metadata(socket_dir.join(lane)).is_ok_and(|meta| meta.file_type().is_socket())
    }) {
        assert!(host.0.try_wait().unwrap().is_none() && Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }

    let fence = dir.path().join("fence");
    File::create(&fence).unwrap();
    let options = StoreOptions {
        host_foreground_io: Client::discover(&socket_dir, || File::open(&fence)).unwrap(),
        ..StoreOptions::durable()
    };
    let member = dir.path().join("member");
    File::create(&member).unwrap().set_len(128 << 20).unwrap();
    let metadata = dir.path().join("metadata");
    Fixture { _dir: dir, _host: host, member, metadata, options }
}

#[test]
#[ignore = "requires root for host I/O peer check and TIDEFS_HOST_IO_TEST_BINARY"]
fn completed_body_with_changed_predecessor_does_not_enter_the_filesystem() {
    let Fixture { _dir, _host, member, metadata, options } = fixture();
    let mut fs = LocalFileSystem::open_with_block_devices(
        &metadata, std::slice::from_ref(&member), options.clone(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    assert!(fs.pool_runtime_mut("reserve test arena").unwrap().pool_mut()
        .establish_plain_raw_body_arena(4 << 20).unwrap());
    let file = fs.create_file("/file", DEFAULT_FILE_PERMISSIONS).unwrap();
    fs.sync_inode(file.inode_id).unwrap();
    let engine = VfsLocalFileSystem::new(fs);
    let ctx = RequestCtx { uid: 0, gid: 0, pid: std::process::id(), umask: 0, groups: vec![0] };
    let handle = engine.open(file.inode_id, O_WRONLY, &ctx).unwrap();
    let grain = content_chunk_size() as usize;
    let payload: Vec<_> = (0..grain).map(|i| (i / 59 ^ i / 1021) as u8).collect();
    let mut attempt = engine.begin_deferred_write(&handle, payload.into()).unwrap()
        .expect("file fits the staged carrier");

    let owner = engine.shared_pool_owner();
    let new_size = grain as u64 + 4096;
    owner.borrow_mut().truncate_file("/file", new_size).unwrap();
    assert_eq!(owner.borrow_mut().stat("/file").unwrap().size, new_size);
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        match attempt.poll() {
            Poll::Ready(result) => {
                assert_eq!(result, Ok(None), "completion may only request fresh dispatch");
                break;
            }
            Poll::Pending => {
                assert!(Instant::now() < end, "detached write did not finish");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    let zeros = vec![0; new_size as usize];
    assert_eq!(owner.borrow_mut().read_file("/file").unwrap(), zeros);
    engine.fsync(&handle, false, &ctx).unwrap();
    engine.release(&handle).unwrap();
    drop(attempt);
    drop(owner);
    drop(engine);
    let fs = LocalFileSystem::open_with_block_devices(
        metadata, &[member], options, RootAuthenticationKey::demo_key(),
    ).unwrap();
    assert_eq!(fs.read_file("/file").unwrap(), zeros);
}

#[test]
#[ignore = "requires root for host I/O peer check and TIDEFS_HOST_IO_TEST_BINARY"]
fn parked_file_reply_credit_outlives_the_receipt_notifier() {
    let Fixture { _dir, _host, member, metadata, options } = fixture();
    let mut fs = LocalFileSystem::open_with_block_devices(
        &metadata, std::slice::from_ref(&member), options, RootAuthenticationKey::demo_key(),
    ).unwrap();
    assert!(fs.pool_runtime_mut("reserve test arena").unwrap().pool_mut()
        .establish_plain_raw_body_arena(4 << 20).unwrap());
    let file = fs.create_file("/file", DEFAULT_FILE_PERMISSIONS).unwrap();
    fs.sync_inode(file.inode_id).unwrap();
    let engine = VfsLocalFileSystem::new(fs);
    let ctx = RequestCtx { uid: 0, gid: 0, pid: std::process::id(), umask: 0, groups: vec![0] };
    let handle = engine.open(file.inode_id, O_WRONLY, &ctx).unwrap();
    let owner = engine.shared_pool_owner();
    let prepare_body = |name: &[u8]| {
        let reservation = owner.borrow_mut().pool_runtime_mut("test body")
            .unwrap().pool_mut().reserve_plain_raw_body(ObjectKey::from_name(name), 4096)
            .unwrap().unwrap();
        let mut pending = reservation.submit(&[0x97; 4096]).unwrap();
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(body) = pending.poll().unwrap() { break body; }
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let first = prepare_body(b"first synthetic locator");
    let second = prepare_body(b"second synthetic locator");
    let mut first = owner.borrow_mut().pool_runtime_mut("first test receipt").unwrap().pool_mut()
        .prepare_plain_body_receipt(first).unwrap().submit().unwrap();
    let FileBarrierAdmission::Wait(old) = engine.admit_file_barrier(&handle).unwrap() else { panic!("first frontier isn't busy"); };
    let mut permits: Vec<_> = (0..8).map(|_| old.try_reserve_reply().unwrap()).collect();
    assert!(old.try_reserve_reply().is_none());
    let end = Instant::now() + Duration::from_secs(8);
    let result = loop {
        if let Some(result) = first.poll().unwrap() { break result; }
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    };
    let second = {
        let mut fs = owner.borrow_mut();
        let pool = fs.pool_runtime_mut("new test receipt").unwrap().pool_mut();
        pool.complete_plain_body_receipt(result).unwrap();
        pool.prepare_plain_body_receipt(second).unwrap()
    };
    let FileBarrierAdmission::Wait(new) = engine.admit_file_barrier(&handle).unwrap() else { panic!("second frontier isn't busy"); };
    assert_ne!(old.completion_fd(), new.completion_fd());
    drop(old);
    assert!(new.try_reserve_reply().is_none(), "rolled ticket minted a second reply budget");
    drop(permits.pop());
    assert!(new.try_reserve_reply().is_some(), "dropped reply did not return exactly one slot");
    let mut second = second.submit().unwrap();
    let end = Instant::now() + Duration::from_secs(8);
    let result = loop {
        if let Some(result) = second.poll().unwrap() { break result; }
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    };
    owner.borrow_mut().pool_runtime_mut("complete second test receipt").unwrap().pool_mut()
        .complete_plain_body_receipt(result).unwrap();
    assert!(matches!(engine.admit_file_barrier(&handle).unwrap(), FileBarrierAdmission::Run(_)));
}
