// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tidefs_local_object_store::{
    pool::{HOST_PLAIN_GROUP as GROUP, HOST_PLAIN_UNIT as UNIT},
    DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass, DeviceKind, HostReadClient,
    ObjectKey, Pool, PoolConfig, PoolProperties, StoreOptions, INTEGRITY_TRAILER_V2_LEN,
    RECORD_FOOTER_LEN, RECORD_HEADER_LEN,
};

struct Worker(Child);
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_worker(service: &Path, image: &Path, trace: &Path, shim: &Path) -> Worker {
    let worker_bin = std::env::current_exe().unwrap().with_file_name("tidefs-host-selector");
    let mut worker = Worker(Command::new(worker_bin).arg("--read").arg(service).arg("1")
        .env("LD_PRELOAD", shim).env("TIDEFS_TEST_SELECTOR_MEMBER", image)
        .env("TIDEFS_TEST_HOST_READ_LOG", trace)
        .env_remove("TIDEFS_TEST_HOST_UNIT_OWNER_LOG")
        .env_remove("TIDEFS_TEST_HOST_UNIT_OWNER_TARGET")
        .stdin(Stdio::null()).spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !service.join("read").exists() {
        assert!(Instant::now() < deadline && worker.0.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(5));
    }
    worker
}

#[test]
#[ignore = "requires root, disposable QA scratch and the verified member-I/O trace shim"]
fn selected_host_unit_keeps_one_body_and_detects_damage() {
    let scratch = std::env::var_os("TIDEFS_TEST_UNIT_SCRATCH").expect("disposable QA scratch");
    let shim = std::env::var_os("TIDEFS_TEST_UNIT_TRACE_SHIM").expect("I/O trace shim");
    assert_eq!(rustix::process::geteuid().as_raw(), 0);
    let dir = tempfile::Builder::new().prefix("tfunit").tempdir_in(&scratch).unwrap();
    let image = dir.path().join("member");
    File::create(&image).unwrap().set_len(64 << 20).unwrap();
    let trace = dir.path().join("preads");
    let owner_trace = Path::new(&scratch).join("owner.preads");
    std::fs::write(Path::new(&scratch).join("owner.target"), image.as_os_str().as_encoded_bytes()).unwrap();
    let service = dir.path().join("io");
    std::fs::create_dir(&service).unwrap();
    std::fs::set_permissions(&service, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let _worker = start_worker(&service, &image, &trace, Path::new(&shim));
    // This fixture owns the regular-file member in a fresh private directory.
    // A live Pool import must supply its real import-claim open description.
    let claim = File::create(dir.path().join("claim")).unwrap();
    let client = HostReadClient::new(service, claim).unwrap();
    let config = PoolConfig {
        name: "host-selected-plain-unit".into(),
        root_path: dir.path().join("metadata"),
        devices: vec![DeviceConfig {
            path: image.clone(), backing: DeviceBacking::RegularFileDev, class: DeviceClass::Data,
            kind: DeviceKind::Block { path: image.clone() }, encryption: None, compression: None,
            media_class: Default::default(),
        }],
    };
    let properties = PoolProperties::default();
    let options = StoreOptions::default();
    let open = || Pool::open(config.clone(), properties.clone(), &options).unwrap();
    let read_only = || Pool::open_read_only_existing(config.clone(), properties.clone(), &options).unwrap();
    let mut pool = Pool::create(config.clone(), properties.clone(), &options).unwrap();
    let root_key = Pool::canonical_root_key();
    let predecessor = b"previous root";
    pool.put(IoClass::Data, root_key, predecessor).unwrap();
    pool.sync_all().unwrap();
    let key = ObjectKey::from_name(b"one body with smaller verification units");
    let data: Vec<_> = (0..GROUP).map(|pos| ((pos / UNIT + pos * 13) % 251) as u8).collect();
    let candidate = pool.prepare_host_plain_group(key, &data).unwrap();
    assert!(pool.read_host_plain_unit(&client, 1).is_err());
    assert!(!trace.exists());
    assert_eq!(read_only().read_canonical_root_for_open().unwrap().0.as_deref(), Some(predecessor.as_slice()));
    let pos = pool.raw_primary_store().location_of(key).unwrap();
    pool.select_host_plain_group(candidate).unwrap();
    let read_trace = |trace: &Path| {
        std::fs::read_to_string(&trace).unwrap_or_default().lines().map(|line| {
            let fields: Vec<u64> = line.split_whitespace().map(|n| n.parse().unwrap()).collect();
            assert_eq!(fields[1], fields[2]);
            (fields[0], fields[1] as usize)
        }).collect::<Vec<_>>()
    };
    let rows = || read_trace(&trace);
    let mapping_reads = || read_trace(&owner_trace);
    let check_cached = |pool: &mut Pool, ordinal: usize, miss: bool, pos: tidefs_local_object_store::ObjectLocation, expected: &[u8]| {
        let worker_start = rows().len();
        let owner_start = mapping_reads().len();
        let offset = ordinal * UNIT;
        assert_eq!(pool.read_host_plain_unit_cached(&client, ordinal).unwrap(), expected[offset..offset + UNIT]);
        assert_eq!(rows()[worker_start..], [(pos.record_offset, RECORD_HEADER_LEN), (pos.payload_offset + offset as u64, UNIT)]);
        let owner = mapping_reads();
        let owner = &owner[owner_start..];
        if miss {
            assert_eq!(owner.len(), 6, "three selector reads, one receipt and two mapping ranges: {owner:?}");
            eprintln!("mapping miss: {} owner ranges / {} bytes; worker 2 ranges / {} bytes",
                owner.len(), owner.iter().map(|&(_, count)| count).sum::<usize>(), RECORD_HEADER_LEN + UNIT);
        } else {
            assert!(owner.is_empty(), "verified hit reread mapping: {owner:?}");
        }
    };
    let verify = |pool: &mut Pool, ordinal: usize| {
        let old = rows().len();
        let expected = ordinal * UNIT;
        assert_eq!(pool.read_host_plain_unit(&client, ordinal).unwrap(), data[expected..expected + UNIT]);
        assert_eq!(rows()[old..], [
            (pos.record_offset, RECORD_HEADER_LEN),
            (pos.payload_offset + GROUP as u64, RECORD_FOOTER_LEN + INTEGRITY_TRAILER_V2_LEN),
            (pos.payload_offset + expected as u64, UNIT),
        ]);
    };
    verify(&mut pool, 1);
    check_cached(&mut pool, 1, true, pos, &data);
    check_cached(&mut pool, 2, false, pos, &data);
    let indexed_root = pool.raw_primary_store().location_of(root_key).unwrap();
    drop(pool);
    let mut pool = read_only();
    verify(&mut pool, 0);
    verify(&mut pool, GROUP / UNIT - 1);
    check_cached(&mut pool, 0, true, pos, &data);
    check_cached(&mut pool, GROUP / UNIT - 1, false, pos, &data);
    let old = rows().len();
    assert!(pool.read_host_plain_unit(&client, GROUP / UNIT).is_err());
    assert_eq!(rows().len(), old);
    let injector = OpenOptions::new().read(true).write(true).open(&image).unwrap();
    let damage = |offset, trial: &mut dyn FnMut()| {
        let mut original = [0];
        injector.read_exact_at(&mut original, offset).unwrap();
        injector.write_all_at(&[original[0] ^ 1], offset).unwrap();
        trial();
        injector.write_all_at(&original, offset).unwrap();
    };
    damage(pos.payload_offset + (2 * UNIT + 37) as u64, &mut || {
        verify(&mut pool, 1);
        check_cached(&mut pool, 1, false, pos, &data);
        assert!(pool.read_host_plain_unit_cached(&client, 2).is_err());
        assert!(pool.read_host_plain_unit(&client, 2).is_err());
        assert!(pool.get_with_current_receipt(IoClass::Data, key).is_err());
    });
    for offset in [pos.record_offset, pos.payload_offset + GROUP as u64,
        pos.payload_offset + (GROUP + RECORD_FOOTER_LEN) as u64]
    {
        damage(offset, &mut || assert!(pool.read_host_plain_unit(&client, 1).is_err()));
    }
    verify(&mut pool, 2);
    check_cached(&mut pool, 2, true, pos, &data);
    damage(pos.record_offset, &mut || assert!(pool.read_host_plain_unit_cached(&client, 2).is_err()));
    check_cached(&mut pool, 2, true, pos, &data);
    for offset in [pos.payload_offset + GROUP as u64, pos.payload_offset + (GROUP + RECORD_FOOTER_LEN) as u64] {
        damage(offset, &mut || {
            check_cached(&mut pool, 1, false, pos, &data);
            assert!(pool.read_host_plain_unit(&client, 1).is_err());
            assert!(pool.get_with_current_receipt(IoClass::Data, key).is_err());
        });
    }
    // Damage to a mapped root is outside the cached grant. A fresh lookup
    // must read it from media and cannot establish the same grant.
    damage(indexed_root.payload_offset + 8, &mut || {
        check_cached(&mut pool, 1, false, pos, &data);
        let before = rows().len();
        if let Ok(mut cold) = Pool::open_read_only_existing(config.clone(), properties.clone(), &options) {
            assert!(cold.read_host_plain_unit_cached(&client, 1).is_err());
        }
        assert_eq!(before, rows().len());
    });
    drop(pool);

    let mut pool = open();
    check_cached(&mut pool, 1, true, pos, &data);
    let (_, old_receipt) = pool.get_with_current_receipt(IoClass::Data, key).unwrap().unwrap();
    pool.put(IoClass::Data, key, &data).unwrap();
    pool.sync_all().unwrap();
    let (_, new_receipt) = pool.get_with_current_receipt(IoClass::Data, key).unwrap().unwrap();
    assert!(new_receipt.generation > old_receipt.generation);
    let old = rows().len();
    assert!(pool.read_host_plain_unit_cached(&client, 1).is_err());
    drop(pool);
    assert!(read_only().read_host_plain_unit_cached(&client, 1).is_err());
    assert_eq!(rows().len(), old);

    let mut pool = open();
    let bad_birth_key = ObjectKey::from_name(b"candidate superseded by identical bytes");
    let bad_birth = pool.prepare_host_plain_group(bad_birth_key, &data).unwrap();
    let root_before = pool.read_canonical_root_for_open().unwrap().0;
    pool.put(IoClass::Data, bad_birth_key, &data).unwrap();
    pool.sync_all().unwrap();
    let still_current = pool.raw_canonical_selection().unwrap();
    assert!(matches!(pool.select_host_plain_group(bad_birth),
        Err(tidefs_local_object_store::StoreError::InvalidOptions { reason: "plain group lost the exact parent or placement" })));
    assert_eq!(pool.raw_canonical_selection(), Some(still_current));
    assert_eq!(pool.read_canonical_root_for_open().unwrap().0, root_before);

    let loser = pool.prepare_host_plain_group(ObjectKey::from_name(b"stale parent group"), &data).unwrap();
    let successor: Vec<_> = data.iter().map(|byte| !byte).collect();
    let winner_key = ObjectKey::from_name(b"next winning group");
    let winner = pool.prepare_host_plain_group(winner_key, &successor).unwrap();
    let winner_pos = pool.raw_primary_store().location_of(winner_key).unwrap();
    pool.select_host_plain_group(winner).unwrap();
    let selected_winner = pool.raw_canonical_selection().unwrap();
    assert!(matches!(pool.select_host_plain_group(loser),
        Err(tidefs_local_object_store::StoreError::InvalidOptions { reason: "plain group lost the exact parent or placement" })));
    assert_eq!(pool.raw_canonical_selection(), Some(selected_winner));
    check_cached(&mut pool, 1, true, winner_pos, &successor);
    check_cached(&mut pool, 5, false, winner_pos, &successor);

    // The readonly handoff selects a retaining inventory without changing the
    // index. It must not be used as evidence for physical relocation.
    let old_selection = pool.raw_canonical_selection().unwrap();
    assert!(pool.checkpoint_raw_for_readonly_handoff().unwrap() > 0);
    assert_eq!(pool.raw_canonical_selection(), Some(old_selection));
    check_cached(&mut pool, 5, false, winner_pos, &successor);
    drop(pool);
    check_cached(&mut read_only(), 1, true, winner_pos, &successor);
    eprintln!("verified hit: no member mapping reads; header and unit only; private mapping per owner");
    eprintln!("both prepared-parent and prepared-placement changes refused before selection");
    eprintln!("live and reopened exact units, off-unit isolation, envelope and stale birth refusal; verified range bytes={}",
        RECORD_HEADER_LEN + RECORD_FOOTER_LEN + INTEGRITY_TRAILER_V2_LEN + UNIT);
}
