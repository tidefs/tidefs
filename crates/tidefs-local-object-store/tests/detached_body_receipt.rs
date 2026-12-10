// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{FileExt, FileTypeExt, PermissionsExt};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use rand::{RngCore, SeedableRng};
use tidefs_local_object_store::{
    host_foreground_io::Client, DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass,
    DeviceKind, ObjectKey, PendingRawBody, Pool, PoolConfig, PoolProperties, RawBodyProgress, SealedRawBody,
    StoreOptions, StoreError,
};

struct Host(Child);

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn stable(mut body: PendingRawBody) -> SealedRawBody {
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        match body.poll().unwrap() {
            RawBodyProgress::Stable(result) => return result,
            RawBodyProgress::Postable => body.try_post().unwrap(),
            RawBodyProgress::Waiting => {}
        }
        assert!(Instant::now() < end, "detached body did not complete");
        std::thread::sleep(Duration::from_millis(1));
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    _host: Host,
    image: PathBuf,
    arm: PathBuf,
    ready: PathBuf,
    release: File,
    disk: File,
    config: PoolConfig,
    options: StoreOptions,
}

fn fixture(tag: &str, cut: Option<&str>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let socket_dir = dir.path().join("host");
    fs::create_dir(&socket_dir).unwrap();
    fs::set_permissions(&socket_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let shim = dir.path().join("hold.so");
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../validation/host-foreground-io/hold.c");
    assert!(Command::new("cc").args(["-shared", "-fPIC", "-o"]).arg(&shim)
        .arg(source).arg("-ldl").status().unwrap().success());
    let image = dir.path().join("member");
    let arm = dir.path().join("armed");
    let ready = dir.path().join("held");
    let gate = dir.path().join("release");
    assert!(Command::new("mkfifo").arg(&gate).status().unwrap().success());
    let release = OpenOptions::new().read(true).write(true).open(&gate).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_tidefs-host-io"));
    command
        .arg(&socket_dir).args(["2", "2"])
        .env("LD_PRELOAD", &shim)
        .env("TIDEFS_TEST_STALL_ARM", &arm)
        .env("TIDEFS_TEST_STALL_READY", &ready)
        .env("TIDEFS_TEST_STALL_RELEASE", &gate)
        .env("TIDEFS_TEST_STALL_MEMBER", &image)
        .env("TIDEFS_TEST_STALL_WORKER", "tidefs-write-")
        .env("TIDEFS_TEST_STALL_WRITE_TAG", tag);
    if let Some(cut) = cut {
        command.env("TIDEFS_TEST_RECEIPT_CUT", cut);
    }
    let mut host = Host(command.spawn().unwrap());
    let fence = dir.path().join("fence");
    File::create(&fence).unwrap();
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        assert!(host.0.try_wait().unwrap().is_none());
        if ["read", "write"].iter().all(|lane| fs::metadata(socket_dir.join(lane))
            .is_ok_and(|meta| meta.file_type().is_socket()))
        {
            break;
        }
        assert!(Instant::now() < end, "host listeners did not start");
        std::thread::sleep(Duration::from_millis(1));
    }
    let disk = OpenOptions::new().read(true).write(true).create_new(true).open(&image).unwrap();
    disk.set_len(64 << 20).unwrap();
    let config = PoolConfig {
        name: "detached-body-receipt".into(),
        root_path: dir.path().join("metadata"),
        devices: vec![DeviceConfig {
            path: image.clone(), backing: DeviceBacking::RegularFileDev,
            class: DeviceClass::Data, kind: DeviceKind::Block { path: image.clone() },
            encryption: None, compression: None, media_class: Default::default(),
        }],
    };
    let options = StoreOptions {
        host_foreground_io: Client::discover(&socket_dir, || File::open(&fence)).unwrap(),
        ..StoreOptions::durable()
    };
    Fixture { _dir: dir, _host: host, image, arm, ready, release, disk, config, options }
}

fn wait_held(ready: &std::path::Path) -> (u64, usize) {
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        if let Ok(marker) = fs::read_to_string(ready) {
            if let Some((offset, len)) = marker.trim().split_once(' ') {
                return (offset.parse().unwrap(), len.parse().unwrap());
            }
        }
        assert!(Instant::now() < end, "provider did not reach the tagged write");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "requires root for the real host I/O peer check; run on disposable Linux"]
fn receipt_exposes_only_stable_body_and_reopens_without_reuse() {
    let tag = "qa-hold-first-detached-body";
    let Fixture { _dir, _host, image, arm, ready, mut release, disk, config, options } = fixture(tag, None);
    let props = PoolProperties::default();
    let mut pool = Pool::create(config.clone(), props.clone(), &options).unwrap();
    let root = Pool::canonical_root_key();
    pool.put(IoClass::Data, root, b"predecessor").unwrap();
    pool.sync_all().unwrap();
    assert!(pool.establish_plain_raw_body_arena(4 << 20).unwrap());

    let a = ObjectKey::from_name(b"unselected first body");
    let mut first = vec![0; 256 * 1024];
    first[..tag.len()].copy_from_slice(tag.as_bytes());
    let reserve_a = pool.reserve_plain_raw_body(a, first.len() as u64).unwrap().unwrap();
    File::create(arm).unwrap();
    let mut pending = reserve_a.prepare(&first).unwrap();
    assert!(matches!(pending.poll().unwrap(), RawBodyProgress::Postable));
    pending.try_post().unwrap();
    wait_held(&ready);

    let key = ObjectKey::from_name(b"receipted stable body");
    let mut bytes = vec![0; 256 * 1024];
    rand::rngs::StdRng::seed_from_u64(91).fill_bytes(&mut bytes);
    let body = stable(pool.reserve_plain_raw_body(key, bytes.len() as u64).unwrap().unwrap().prepare(&bytes).unwrap());
    assert!(pool.get_with_current_receipt(IoClass::Data, key).unwrap().is_none());
    let overflow = ObjectKey::from_name(b"would bypass the two body slots");
    assert!(pool.reserve_plain_raw_body(overflow, 4096).unwrap().is_none());
    let receipt = pool.seal_plain_raw_body(body).unwrap();
    assert_eq!(pool.get_with_current_receipt(IoClass::Data, key).unwrap(), Some((bytes.clone(), receipt.clone())));
    assert_eq!(pool.get(IoClass::Data, root).unwrap().as_deref(), Some(b"predecessor".as_slice()));
    drop(pool.reserve_plain_raw_body(overflow, 4096).unwrap().unwrap());
    let mut selected = [0; 64];
    selected[..32].copy_from_slice(key.as_bytes());
    selected[32..].copy_from_slice(blake3::hash(&bytes).as_bytes());
    pool.put(IoClass::Data, root, &selected).unwrap();
    assert!(matches!(pending.poll().unwrap(), RawBodyProgress::Waiting));
    let before_release = Pool::open_read_only_existing(config.clone(), props.clone(), &options).unwrap();
    assert_eq!(before_release.get(IoClass::Data, root).unwrap().as_deref(), Some(selected.as_slice()));
    assert_eq!(before_release.get_with_current_receipt(IoClass::Data, key).unwrap().unwrap().0, bytes);
    assert!(before_release.get_with_current_receipt(IoClass::Data, a).unwrap().is_none());
    drop(before_release);
    release.write_all(b"g").unwrap();
    let former_owner_body = stable(pending);
    drop(pool);

    let mut pool = Pool::open(config.clone(), props.clone(), &options).unwrap();
    assert!(pool.reserve_plain_raw_body(key, bytes.len() as u64).unwrap().is_none());
    assert!(matches!(pool.seal_plain_raw_body(former_owner_body), Err(tidefs_local_object_store::StoreError::InvalidOptions {
        reason: "detached body no longer has a fresh raw placement",
    })));
    assert_eq!(pool.get_with_current_receipt(IoClass::Data, key).unwrap(), Some((bytes.clone(), receipt)));
    assert!(pool.get_with_current_receipt(IoClass::Data, a).unwrap().is_none());
    drop(pool);

    let image_bytes = fs::read(&image).unwrap();
    let marker = &bytes[4096..4160];
    let mut positions = image_bytes.windows(marker.len()).enumerate()
        .filter_map(|(offset, window)| (window == marker).then_some(offset));
    let offset = positions.next().expect("body actually reached the member");
    assert!(positions.next().is_none(), "payload marker was duplicated in raw replay");
    disk.write_all_at(&[marker[0] ^ 1], offset as u64).unwrap();
    disk.sync_data().unwrap();
    let pool = Pool::open_read_only_existing(config, props, &options).unwrap();
    assert!(pool.get_with_current_receipt(IoClass::Data, key).is_err());
    assert_eq!(pool.get(IoClass::Data, root).unwrap().as_deref(), Some(selected.as_slice()));
}

#[test]
#[ignore = "requires root for the real host I/O peer check; run on disposable Linux"]
fn held_receipt_does_not_stop_disjoint_bodies_or_predecessor_reads() {
    let Fixture { _dir, _host, config, options, arm, ready, mut release, disk, .. } = fixture("TFSPRC3", None);
    let props = PoolProperties::default();
    let mut pool = Pool::create(config.clone(), props.clone(), &options).unwrap();
    let root = Pool::canonical_root_key();
    let predecessor = b"old Pool selection remains readable";
    pool.put(IoClass::Data, root, predecessor).unwrap();
    pool.sync_all().unwrap();
    assert!(pool.establish_plain_raw_body_arena(4 << 20).unwrap());
    let key_a = ObjectKey::from_name(b"pending receipt");
    let key_b = ObjectKey::from_name(b"independent body");
    let bytes_a = vec![0x6a; 64 << 10];
    let bytes_b = vec![0x91; 64 << 10];
    let body_a = stable(pool.reserve_plain_raw_body(key_a, bytes_a.len() as u64)
        .unwrap().unwrap().prepare(&bytes_a).unwrap());
    let ticket = pool.prepare_plain_body_receipt(body_a).unwrap();
    assert!(pool.detached_receipt_append_in_flight());
    File::create(arm).unwrap();
    let mut posting = ticket.submit().unwrap();
    let (offset, length) = wait_held(&ready);
    let mut unchanged = vec![0; length];
    disk.read_exact_at(&mut unchanged, offset).unwrap();

    assert_eq!(pool.get(IoClass::Data, root).unwrap().as_deref(), Some(predecessor.as_slice()));
    assert!(pool.get_with_current_receipt(IoClass::Data, key_a).unwrap().is_none());
    assert!(matches!(pool.put(IoClass::Data, root, b"not allowed"), Err(StoreError::InvalidOptions {
        reason: "detached receipt append owns the raw frontier",
    })));
    assert!(pool.sync_all().is_err());
    let body_b = stable(pool.reserve_plain_raw_body(key_b, bytes_b.len() as u64)
        .unwrap().unwrap().prepare(&bytes_b).unwrap());
    assert!(pool.get_with_current_receipt(IoClass::Data, key_b).unwrap().is_none());
    assert!(posting.poll().unwrap().is_none());
    let mut observed = vec![0; length];
    disk.read_exact_at(&mut observed, offset).unwrap();
    assert_eq!(observed, unchanged, "the held frontier was overwritten");

    release.write_all(b"g").unwrap();
    let end = Instant::now() + Duration::from_secs(8);
    let completed = loop {
        if let Some(completed) = posting.poll().unwrap() { break completed; }
        assert!(Instant::now() < end, "detached receipt did not finish");
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(pool.get_with_current_receipt(IoClass::Data, key_a).unwrap().is_none());
    let receipt_a = pool.complete_plain_body_receipt(completed).unwrap();
    assert_eq!(pool.get_with_current_receipt(IoClass::Data, key_a).unwrap(), Some((bytes_a.clone(), receipt_a.receipt().clone())));
    let unposted = pool.prepare_plain_body_receipt(body_b).unwrap();
    drop(unposted);
    assert!(pool.mutation_requires_reopen());
    assert!(pool.put(IoClass::Data, root, b"no retry after losing the ticket").is_err());
    drop(pool);
    let pool = Pool::open_read_only_existing(config, props, &options).unwrap();
    assert_eq!(pool.get(IoClass::Data, root).unwrap().as_deref(), Some(predecessor.as_slice()));
    assert_eq!(pool.get_with_current_receipt(IoClass::Data, key_a).unwrap().unwrap().0, bytes_a);
    assert!(pool.get_with_current_receipt(IoClass::Data, key_b).unwrap().is_none());
}

#[test]
#[ignore = "requires root for the real host I/O peer check; run on disposable Linux"]
fn durable_locator_without_receipt_does_not_authorize_pool_reads() {
    let Fixture { _dir, mut _host, config, options, arm, ready, disk, .. } = fixture("TFSPRC3", Some("prefix"));
    let props = PoolProperties::default();
    let mut pool = Pool::create(config.clone(), props.clone(), &options).unwrap();
    let root = Pool::canonical_root_key();
    let predecessor = b"selected predecessor";
    pool.put(IoClass::Data, root, predecessor).unwrap();
    pool.sync_all().unwrap();
    assert!(pool.establish_plain_raw_body_arena(4 << 20).unwrap());
    let key = ObjectKey::from_name(b"torn receipt subject");
    let bytes = vec![0xc6; 64 << 10];
    let body = stable(pool.reserve_plain_raw_body(key, bytes.len() as u64)
        .unwrap().unwrap().prepare(&bytes).unwrap());
    let ticket = pool.prepare_plain_body_receipt(body).unwrap();
    File::create(arm).unwrap();
    let mut pending = ticket.submit().unwrap();
    let (offset, length) = wait_held(&ready);
    assert!(pending.poll().unwrap().is_none());
    _host.0.kill().unwrap();
    _host.0.wait().unwrap();
    assert!(pending.poll().is_err());
    drop(pending);
    drop(pool);

    let mut prefix = vec![0; length];
    disk.read_exact_at(&mut prefix, offset).unwrap();
    assert_eq!(&prefix[..8], b"VLOSREC1");
    let mut successor = [1; 8];
    disk.read_exact_at(&mut successor, offset + length as u64).unwrap();
    assert_eq!(successor, [0; 8]);
    // Reopen without delegating reads to the deliberately killed provider.
    let no_host = StoreOptions { verify_read_checksums: true, ..StoreOptions::durable() };
    let pool = Pool::open_read_only_existing(config.clone(), props.clone(), &no_host).unwrap();
    let store = pool.raw_primary_store();
    let locator = store.location_of(key).expect("must replay the complete locator");
    assert_eq!(locator.record_offset, offset);
    assert_eq!(store.get_at_location(locator).unwrap(), bytes);
    assert_eq!(pool.get(IoClass::Data, key).unwrap(), None);
    assert_eq!(pool.get_requiring_placement_receipt(IoClass::Data, key).unwrap(), None);
    assert!(matches!(pool.get_with_current_receipt(IoClass::Data, key), Err(StoreError::InvalidOptions {
        reason: "strict read refuses a receiptless raw payload",
    })));
    assert_eq!(pool.get(IoClass::Data, root).unwrap().as_deref(), Some(predecessor.as_slice()));
    drop(pool);

    // If a strict absence check accidentally follows the locator, it will
    // see this failure instead of reporting the missing authority.
    let body_offset = u64::from_le_bytes(prefix[144..152].try_into().unwrap());
    disk.write_all_at(&[0x5a], body_offset + 96).unwrap();
    disk.sync_data().unwrap();
    let pool = Pool::open_read_only_existing(config, props, &no_host).unwrap();
    assert_eq!(pool.get(IoClass::Data, key).unwrap(), None);
    assert!(matches!(pool.get_with_current_receipt(IoClass::Data, key), Err(StoreError::InvalidOptions {
        reason: "strict read refuses a receiptless raw payload",
    })));
    assert_eq!(pool.get(IoClass::Data, root).unwrap().as_deref(), Some(predecessor.as_slice()));
}
