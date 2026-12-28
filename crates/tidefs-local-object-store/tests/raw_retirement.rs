// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::fs;

use tidefs_local_object_store::{
    DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass, DeviceKind, ObjectKey,
    Pool, PoolConfig, PoolProperties, PoolRedundancyPolicy, StoreOptions,
};

#[test]
fn complete_raw_erasure_retires_only_the_funded_exact_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ["a.img", "b.img", "c.img"].map(|name| dir.path().join(name));
    for path in &paths {
        fs::File::create(path).unwrap().set_len(2 << 20).unwrap();
    }
    let config = PoolConfig {
        name: "raw-erasure-retirement".into(),
        root_path: dir.path().join("metadata"),
        devices: paths.iter().map(|path| DeviceConfig {
            media_class: Default::default(),
            path: path.clone(),
            backing: DeviceBacking::RegularFileDev,
            class: DeviceClass::Data,
            kind: DeviceKind::Block { path: path.clone() },
            encryption: None,
            compression: None,
        }).collect(),
    };
    let properties = PoolProperties {
        redundancy_policy: PoolRedundancyPolicy::erasure(2, 1),
        ..PoolProperties::default()
    };
    let options = StoreOptions::default();
    let mut pool = Pool::create(config.clone(), properties.clone(), &options).unwrap();
    let a = ObjectKey::from_name(b"one funded stripe");
    let b = ObjectKey::from_name(b"one unfunded stripe");
    for (key, bytes) in [(a, &b"old-a"[..]), (b, &b"keep-b"[..])] {
        pool.put(IoClass::Data, key, bytes).unwrap();
    }
    pool.sync_all().unwrap();
    assert!(pool.has_complete_raw_retirement_erasure());
    let snapshot = || paths.each_ref().map(|path| blake3::hash(&fs::read(path).unwrap()));
    let before = snapshot();
    for cap in [None, Some(0)] {
        assert!(pool.try_delete_unreachable_raw_batch(&[a, b], |_| true, cap).unwrap().is_empty());
        assert_eq!(snapshot(), before);
    }
    // Locate the exact admitted edge using otherwise inert refusals. The
    // first success must spend five records per member for only one stripe.
    let starts = pool.raw_member_next_records();
    let upper = 16 * 1024;
    let mut boundary = None;
    for cap in 1..=upper {
        let retired = pool.try_delete_unreachable_raw_batch(&[a, b], |bytes| bytes == b"old-a", Some(cap)).unwrap();
        if !retired.is_empty() {
            assert_eq!(retired, [a]);
            boundary = Some(cap);
            break;
        }
        assert_eq!(pool.raw_member_next_records(), starts);
    }
    let boundary = boundary.expect("no funded handoff");
    assert_eq!(starts.len(), 3);
    assert!(pool.raw_member_next_records().iter().all(|(m, next)| *next == starts[m] + 5));
    drop(pool);
    let cold = Pool::open_read_only_existing(config, properties, &options).unwrap();
    assert!(cold.read_current_erasure_stripe(IoClass::Data, a).unwrap().is_none());
    assert_eq!(cold.read_current_erasure_stripe(IoClass::Data, b).unwrap().unwrap().0, b"keep-b");
    assert!(boundary >= 5);
}

#[test]
fn a_release_plan_and_its_root_cannot_borrow_held_raw_erasure_credit() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ["a.img", "b.img", "c.img"].map(|name| dir.path().join(name));
    for path in &paths {
        fs::File::create(path).unwrap().set_len(16 << 20).unwrap();
    }
    let config = PoolConfig {
        name: "raw-erasure-release-custody".into(),
        root_path: dir.path().join("metadata"),
        devices: paths.iter().map(|path| DeviceConfig {
            media_class: Default::default(),
            path: path.clone(),
            backing: DeviceBacking::RegularFileDev,
            class: DeviceClass::Data,
            kind: DeviceKind::Block { path: path.clone() },
            encryption: None,
            compression: None,
        }).collect(),
    };
    let properties = PoolProperties {
        redundancy_policy: PoolRedundancyPolicy::erasure(2, 1),
        ..PoolProperties::default()
    };
    let options = StoreOptions::default();
    let mut pool = Pool::create(config.clone(), properties.clone(), &options).unwrap();
    let plan = ObjectKey::from_name(b"immutable release plan");
    let bytes = b"release plan";
    let root = b"select release plan";
    let snapshot = || paths.each_ref().map(|path| blake3::hash(&fs::read(path).unwrap()));
    let before = snapshot();
    let mut started = false;
    // Give everything the quoted raw grant could already hold to a peer.
    let full = pool.raw_data_append_credit().unwrap().unwrap();
    let refused = pool.put_canonical_root_with_dependencies::<Vec<u8>>(
        &[(plan, bytes)], root.len(), Some(full), &mut started,
        |_| panic!("a plan cannot publish without headroom for its dependencies"),
    );
    assert!(matches!(refused, Err(tidefs_local_object_store::StoreError::NoSpace)));
    assert!(!started);
    assert_eq!(snapshot(), before);
    let held = full / 2 + 1;
    pool.put_canonical_root_with_dependencies(
        &[(plan, bytes)], root.len(), Some(held), &mut started, |_| root.to_vec(),
    ).unwrap();
    assert!(started);
    assert!(pool.raw_data_append_credit().unwrap().unwrap() >= held);
    drop(pool);
    let cold = Pool::open_read_only_existing(config, properties, &options).unwrap();
    assert_eq!(cold.read_current_erasure_stripe(IoClass::Data, plan).unwrap().unwrap().0, bytes);
    assert_eq!(cold.read_current_erasure_stripe(IoClass::Data, Pool::canonical_root_key())
        .unwrap().unwrap().0, root);
}
