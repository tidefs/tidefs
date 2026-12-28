// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::fs::File;
use tidefs_local_object_store::pool::{
    CanonicalRootReplacement, ReplacementCommitCredit, ReplacementReadCredit,
};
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

#[test]
fn serial_rebake_selection_refuses_stale_work_and_reopens_exact_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let external = std::env::var_os("TIDEFS_TEST_SERIAL_REBAKE_MEMBER");
    let (image, backing) = if let Some(path) = &external {
        use std::os::unix::fs::FileTypeExt;
        let path = std::path::PathBuf::from(path);
        assert!(path.metadata().unwrap().file_type().is_block_device());
        (path, DeviceBacking::BlockDevice)
    } else {
        let image = dir.path().join("member.img");
        File::create(&image).unwrap().set_len(64 << 20).unwrap();
        (image, DeviceBacking::RegularFileDev)
    };
    let config = PoolConfig {
        name: "serial-rebake".into(),
        root_path: dir.path().join("metadata"),
        devices: vec![DeviceConfig {
            path: image.clone(),
            backing,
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
    // Re-select byte-identical root bytes under a fresh receipt. Comparing
    // only the previous bytes or their digest would admit the stale move.
    let mut started = false;
    pool.put_canonical_root_with_dependencies(&[], predecessor.len(), None, &mut started, |_| {
        predecessor.clone()
    })
    .unwrap();
    assert!(started);
    let (unchanged, reselected) = selected(&pool);
    assert_eq!(unchanged, predecessor);
    assert_eq!(reselected.payload_digest, captured.payload_digest);
    assert_ne!(reselected.generation, captured.generation);
    let frontiers = pool.raw_member_next_records();
    started = false;
    assert_eq!(pool
        .replace_canonical_root_if_current::<Vec<u8>>(
            &captured,
            predecessor.len(),
            0,
            &mut started,
            |_| panic!("a stale replacement called the encoder"),
        )
        .unwrap(), CanonicalRootReplacement::StalePredecessor);
    assert!(!started);
    assert_eq!(pool.raw_member_next_records(), frontiers);
    assert_eq!(selected(&pool).1, reselected);

    // Change only the unrelated object. Equal source bytes and a valid
    // destination do not allow this attempt to publish an older root.
    let new_other_key = key(b"rebake newer sibling");
    pool.prepare_canonical_root_dependencies(&[(new_other_key, b"after")])
        .unwrap();
    let (_, new_other) = current(&pool, new_other_key);
    let intervening = root_bytes(&source, &source, &new_other);
    pool.put_canonical_root_with_dependencies(&[], intervening.len(), None, &mut started, |_| {
        intervening
    })
    .unwrap();
    assert!(started);
    started = false;
    assert_eq!(pool
        .replace_canonical_root_if_current::<Vec<u8>>(
            &reselected,
            predecessor.len(),
            0,
            &mut started,
            |_| panic!("an unrelated root update did not fence the stale attempt"),
        )
        .unwrap(), CanonicalRootReplacement::StalePredecessor);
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
    let next = root_bytes(&destination, &source, &new_other);
    let frontiers = pool.raw_member_next_records();
    let before = pool.stats();
    assert_eq!(
        pool.replace_canonical_root_if_current::<Vec<u8>>(&after_intervention, next.len(), 0, &mut started, |_| {
            panic!("a replacement without a reserved generation called the encoder")
        }).unwrap(),
        CanonicalRootReplacement::ReceiptGenerationNotReserved,
    );
    assert!(!started);
    let after = pool.stats();
    assert_eq!(after.total_read_ops, before.total_read_ops);
    assert_eq!(after.total_write_ops, before.total_write_ops);
    assert_eq!(pool.raw_member_next_records(), frontiers);
    assert_eq!(selected(&pool).1, after_intervention);

    // Both signed staging routes must also defer after a cold open. The
    // leaf-plus-layout route must not inherit the ordinary batch's refill.
    let exact = pool.raw_canonical_selection().expect("settled singleton root");
    let leaf = (key(b"cold signed leaf"), b"new leaf".as_slice());
    let parent = key(b"cold signed layout");
    let mut credit = ReplacementCommitCredit {
        read: ReplacementReadCredit { reads: 128, bytes: 1 << 20 },
        writes: 8, write_bytes: 1 << 20, data_barriers: 4,
    };
    let before = pool.stats();
    assert!(pool.stage_canonical_replacement_with_parent(exact, leaf, parent, 0, &mut credit,
        |leaf| leaf.generation.to_le_bytes().to_vec()).unwrap().is_none());
    assert!(pool.stage_canonical_replacement_dependencies(exact, &[leaf], 0, &mut credit)
        .unwrap().is_none());
    assert_eq!(pool.stats().total_write_ops, before.total_write_ops);
    assert_eq!(pool.raw_member_next_records(), frontiers);
    assert_eq!((credit.writes, credit.write_bytes, credit.data_barriers), (8, 1 << 20, 4));
    assert!(!pool.has_reserved_replacement_generation());
    assert_eq!(pool.raw_canonical_selection(), Some(exact));
    assert!(pool.get_with_current_receipt(IoClass::Data, leaf.0).unwrap().is_none());
    assert!(pool.get_with_current_receipt(IoClass::Data, parent).unwrap().is_none());

    // An ordinary write can establish a fresh window without selecting a
    // different canonical root. Use the same predecessor for the success arm.
    pool.put(IoClass::Data, key(b"foreground generation reservation"), b"ordinary data")
        .unwrap();
    assert_eq!(selected(&pool).1, after_intervention);
    let frontiers = pool.raw_member_next_records();
    assert!(matches!(
        pool.replace_canonical_root_if_current::<Vec<u8>>(
            &after_intervention,
            next.len(),
            u64::MAX,
            &mut started,
            |_| panic!("a replacement without credit called the encoder"),
        ),
        Err(StoreError::NoSpace)
    ));
    assert!(!started);
    assert_eq!(pool.raw_member_next_records(), frontiers);
    assert_eq!(selected(&pool).1, after_intervention);
    if external.is_some() {
        eprintln!("rebake-carrier: selection begin");
    }
    assert_eq!(
        pool.replace_canonical_root_if_current(&after_intervention, next.len(), 0, &mut started, |_| next)
            .unwrap(),
        CanonicalRootReplacement::Selected { pool_barrier_complete: true },
    );
    if external.is_some() {
        eprintln!("rebake-carrier: selection end");
    }
    assert!(started);
    drop(pool);

    let reader = read_only();
    assert_ne!(selected(&reader).1, after_intervention);
    assert_selected(&reader, &destination, &source, &new_other, &bytes, b"after");
}
