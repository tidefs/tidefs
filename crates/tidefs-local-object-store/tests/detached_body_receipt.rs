// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{FileExt, FileTypeExt, PermissionsExt};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use rand::{RngCore, SeedableRng};
use tidefs_local_object_store::{
    host_foreground_io::Client, DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass,
    DeviceKind, ObjectKey, PendingRawBody, Pool, PoolConfig, PoolProperties, SealedRawBody,
    StoreOptions,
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
        if let Some(result) = body.poll().unwrap() {
            return result;
        }
        assert!(Instant::now() < end, "detached body did not complete");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "requires root for the real host I/O peer check; run on disposable Linux"]
fn receipt_exposes_only_stable_body_and_reopens_without_reuse() {
    let dir = tempfile::tempdir().unwrap();
    let socket_dir = dir.path().join("host");
    fs::create_dir(&socket_dir).unwrap();
    fs::set_permissions(&socket_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let mut host = Host(Command::new(env!("CARGO_BIN_EXE_tidefs-host-io"))
        .arg(&socket_dir).args(["2", "2"]).spawn().unwrap());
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
    let image = dir.path().join("member");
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
    let props = PoolProperties::default();
    let mut pool = Pool::create(config.clone(), props.clone(), &options).unwrap();
    let root = Pool::canonical_root_key();
    pool.put(IoClass::Data, root, b"predecessor").unwrap();
    pool.sync_all().unwrap();
    assert!(pool.establish_plain_raw_body_arena(4 << 20).unwrap());

    let key = ObjectKey::from_name(b"receipted stable body");
    let mut bytes = vec![0; 256 * 1024];
    rand::rngs::StdRng::seed_from_u64(91).fill_bytes(&mut bytes);
    let body = stable(pool.reserve_plain_raw_body(key, bytes.len() as u64).unwrap().unwrap().submit(&bytes).unwrap());
    assert!(pool.get_with_current_receipt(IoClass::Data, key).unwrap().is_none());
    let receipt = pool.seal_plain_raw_body(&body).unwrap();
    assert_eq!(pool.get_with_current_receipt(IoClass::Data, key).unwrap(), Some((bytes.clone(), receipt.clone())));
    assert_eq!(pool.get(IoClass::Data, root).unwrap().as_deref(), Some(b"predecessor".as_slice()));
    assert!(pool.seal_plain_raw_body(&body).is_err());
    drop(pool);

    let mut pool = Pool::open(config.clone(), props.clone(), &options).unwrap();
    assert!(pool.reserve_plain_raw_body(key, bytes.len() as u64).unwrap().is_none());
    assert_eq!(pool.get_with_current_receipt(IoClass::Data, key).unwrap(), Some((bytes.clone(), receipt)));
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
    assert_eq!(pool.get(IoClass::Data, root).unwrap().as_deref(), Some(b"predecessor".as_slice()));
}
