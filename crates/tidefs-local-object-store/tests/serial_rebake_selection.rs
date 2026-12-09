// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::fs::File;
use tidefs_local_object_store::{
    DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass, DeviceKind, ObjectKey,
    PlacementReceipt, Pool, PoolConfig, PoolProperties, StoreError, StoreOptions,
};

// A fixture root names the live object, one retained reference, and an
// unrelated object. It exercises Pool selection, not the filesystem codec.
fn root_bytes(
    live: &PlacementReceipt,
    retained: &PlacementReceipt,
    other: &PlacementReceipt,
) -> Vec<u8> {
    let mut out = Vec::new();
    for receipt in [live, retained, other] {
        out.extend_from_slice(receipt.object_key.as_bytes());
        out.extend_from_slice(&receipt.generation.to_le_bytes());
        out.extend_from_slice(&receipt.payload_digest);
    }
    out
}

fn current(pool: &Pool, key: ObjectKey) -> (Vec<u8>, PlacementReceipt) {
    pool.get_with_current_receipt(IoClass::Data, key)
        .unwrap()
        .unwrap()
}

fn selected(pool: &Pool) -> (Vec<u8>, PlacementReceipt) {
    let (bytes, pending) = pool.read_canonical_root_for_open().unwrap();
    assert!(pending.is_none());
    let (payload, receipt) = current(pool, Pool::canonical_root_key());
    assert_eq!(bytes.as_deref(), Some(payload.as_slice()));
    (payload, receipt)
}

fn assert_selected(
    pool: &Pool,
    live: &PlacementReceipt,
    retained: &PlacementReceipt,
    other: &PlacementReceipt,
    bytes: &[u8],
    other_bytes: &[u8],
) {
    assert_eq!(selected(pool).0, root_bytes(live, retained, other));
    for expected in [live, retained, other] {
        let (actual, receipt) = current(pool, expected.object_key);
        assert_eq!(&receipt, expected);
        assert_eq!(
            actual,
            if expected == other {
                other_bytes
            } else {
                bytes
            }
        );
    }
}

fn stage(
    pool: &mut Pool,
    key: ObjectKey,
    source: &PlacementReceipt,
    bytes: &[u8],
) -> PlacementReceipt {
    assert_ne!(key, source.object_key);
    assert!(pool
        .get_with_current_receipt(IoClass::Data, key)
        .unwrap()
        .is_none());
    pool.prepare_canonical_root_dependencies(&[(key, bytes)])
        .unwrap();
    let (readback, receipt) = current(pool, key);
    assert_eq!(readback, bytes);
    assert_ne!(receipt.generation, source.generation);
    assert_eq!(receipt.payload_digest, source.payload_digest);
    assert_eq!(receipt.policy, source.policy);
    assert_eq!(receipt.epoch, source.epoch);
    assert_eq!(receipt.targets, source.targets);
    receipt
}

// The first serial trial compares the exact selected predecessor under the
// same mutable borrow as publication. This guard lives only in the fixture.
fn publish_if_current(
    pool: &mut Pool,
    predecessor: &PlacementReceipt,
    next: Vec<u8>,
    started: &mut bool,
) -> tidefs_local_object_store::Result<bool> {
    if &selected(pool).1 != predecessor {
        return Ok(false);
    }
    pool.put_canonical_root_with_dependencies(&[], next.len(), None, started, |_| next)?;
    Ok(true)
}

#[test]
fn serial_rebake_selection_refuses_stale_work_and_reopens_exact_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("member.img");
    File::create(&image).unwrap().set_len(64 << 20).unwrap();
    let config = PoolConfig {
        name: "serial-rebake".into(),
        root_path: dir.path().join("metadata"),
        devices: vec![DeviceConfig {
            path: image.clone(),
            backing: DeviceBacking::RegularFileDev,
            class: DeviceClass::Data,
            kind: DeviceKind::Block { path: image },
            encryption: None,
            compression: None,
            media_class: Default::default(),
        }],
    };
    let properties = PoolProperties::default();
    let options = StoreOptions::default();
    let open = || Pool::open(config.clone(), properties.clone(), &options).unwrap();
    let read_only =
        || Pool::open_read_only_existing(config.clone(), properties.clone(), &options).unwrap();
    let mut pool = Pool::create(config.clone(), properties.clone(), &options).unwrap();
    let key = |name: &[u8]| ObjectKey::from_name(name);
    let source_key = key(b"rebake source");
    let other_key = key(b"rebake sibling");
    let root_key = Pool::canonical_root_key();
    let bytes = (0..4096).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    pool.prepare_canonical_root_dependencies(&[(source_key, &bytes), (other_key, b"before")])
        .unwrap();
    let (source_bytes, source) = current(&pool, source_key);
    assert_eq!(source_bytes, bytes);
    let (_, other) = current(&pool, other_key);
    let predecessor = root_bytes(&source, &source, &other);
    pool.put(IoClass::Data, root_key, &predecessor).unwrap();
    pool.sync_all().unwrap();
    let captured = selected(&pool).1;

    let staged = stage(
        &mut pool,
        key(b"rebake stale attempt"),
        &source,
        &source_bytes,
    );
    // Change only the unrelated object. Equal source bytes and a valid
    // destination do not allow this attempt to publish an older root.
    let new_other_key = key(b"rebake newer sibling");
    pool.prepare_canonical_root_dependencies(&[(new_other_key, b"after")])
        .unwrap();
    let (_, new_other) = current(&pool, new_other_key);
    let intervening = root_bytes(&source, &source, &new_other);
    let mut started = false;
    pool.put_canonical_root_with_dependencies(&[], intervening.len(), None, &mut started, |_| {
        intervening
    })
    .unwrap();
    assert!(started);
    started = false;
    assert!(!publish_if_current(
        &mut pool,
        &captured,
        root_bytes(&staged, &source, &other),
        &mut started
    )
    .unwrap());
    assert!(!started);
    let (_, after_intervention) = selected(&pool);
    assert_ne!(after_intervention, captured);

    // Exercise a Pool-level refusal after the fresh dependency is sealed
    // but before the root write starts. The staged receipt is not a root.
    let dest_key = key(b"rebake fresh attempt");
    let error = pool
        .put_canonical_root_with_dependencies(
            &[(dest_key, &source_bytes)],
            predecessor.len(),
            None,
            &mut started,
            |_| Vec::new(),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        StoreError::InvalidOptions {
            reason: "encoded canonical root size differs from its append plan"
        }
    ));
    assert!(!started);
    let (staged_bytes, destination) = current(&pool, dest_key);
    assert_eq!(staged_bytes, bytes);
    assert_eq!(destination.policy, source.policy);
    assert_eq!(destination.epoch, source.epoch);
    assert_eq!(destination.targets, source.targets);
    assert_eq!(destination.payload_digest, source.payload_digest);
    assert_ne!(destination.generation, source.generation);
    assert_ne!(destination.generation, staged.generation);
    drop(pool);

    let reader = read_only();
    assert_eq!(selected(&reader).1, after_intervention);
    assert_eq!(current(&reader, staged.object_key), (bytes.clone(), staged));
    assert_eq!(
        current(&reader, dest_key),
        (bytes.clone(), destination.clone())
    );
    assert_selected(&reader, &source, &source, &new_other, &bytes, b"after");
    drop(reader);

    // The restarted owner re-reads both exact receipts before selecting.
    let mut pool = open();
    assert_selected(&pool, &source, &source, &new_other, &bytes, b"after");
    assert_eq!(
        current(&pool, dest_key),
        (bytes.clone(), destination.clone())
    );
    assert!(publish_if_current(
        &mut pool,
        &after_intervention,
        root_bytes(&destination, &source, &new_other),
        &mut started
    )
    .unwrap());
    assert!(started);
    pool.sync_all().unwrap();
    drop(pool);

    let reader = read_only();
    assert_ne!(selected(&reader).1, after_intervention);
    assert_selected(&reader, &destination, &source, &new_other, &bytes, b"after");
}
