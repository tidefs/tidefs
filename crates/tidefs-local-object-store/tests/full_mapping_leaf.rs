// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::fs::File;
use tidefs_local_object_store::{
    DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass, DeviceKind, ObjectKey,
    Pool, PoolConfig, PoolProperties, StoreOptions,
};

const ROWS: usize = 32;
const HEADER: usize = 128;
const ROW: usize = 104;
const LEAF_LEN: usize = HEADER + ROWS * ROW;

// Fixture only. The rows use available ordinary placement receipts, not
// physical offsets or detached allocation births. Only the byte budget is
// shared with the proposed filesystem mapping page.
fn read_selected_leaf(pool: &Pool) -> Result<Vec<u8>, &'static str> {
    let (root, pending) = pool
        .read_canonical_root_for_open()
        .map_err(|_| "root I/O")?;
    if pending.is_some() {
        return Err("unresolved root");
    }
    let root = root.ok_or("missing root")?;
    let root: [u8; 64] = root.try_into().map_err(|_| "unexpected root")?;
    let leaf_key = ObjectKey::from_bytes32(root[..32].try_into().unwrap());
    let (leaf, _) = pool
        .get_with_current_receipt(IoClass::Data, leaf_key)
        .map_err(|_| "leaf I/O")?
        .ok_or("missing leaf")?;
    if leaf.len() != LEAF_LEN || blake3::hash(&leaf).as_bytes() != &root[32..] {
        return Err("leaf does not match the selected root");
    }
    Ok(leaf)
}

#[test]
fn full_mapping_leaf_reopens_only_under_its_exact_selected_root() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("member.img");
    File::create(&image).unwrap().set_len(64 << 20).unwrap();
    let config = PoolConfig {
        name: "mapping-leaf".into(),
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
    let root = Pool::canonical_root_key();
    let predecessor = b"predecessor";
    pool.put(IoClass::Data, root, predecessor).unwrap();
    let payloads: Vec<_> = (0..ROWS)
        .map(|ordinal| {
            (
                ObjectKey::from_name(format!("mapping leaf fixture row {ordinal}").as_bytes()),
                [(ordinal + 1) as u8; 192],
            )
        })
        .collect();
    let dependencies: Vec<_> = payloads
        .iter()
        .map(|(key, bytes)| (*key, bytes.as_slice()))
        .collect();
    pool.prepare_canonical_root_dependencies(&dependencies)
        .unwrap();
    pool.sync_all().unwrap();

    let mut leaf = [0; LEAF_LEN];
    leaf[..16].copy_from_slice(&pool.pool_guid());
    leaf[16..24].copy_from_slice(b"TESTLEAF");
    leaf[24..32].copy_from_slice(&((1_u64 << ROWS) - 1).to_le_bytes());
    for (row, (key, expected)) in leaf[HEADER..].chunks_exact_mut(ROW).zip(&payloads) {
        let (bytes, receipt) = pool
            .get_with_current_receipt(IoClass::Data, *key)
            .unwrap()
            .unwrap();
        assert_eq!(&bytes, expected);
        assert_eq!(receipt.targets.len(), 1);
        row[..32].copy_from_slice(key.as_bytes());
        row[32..64].copy_from_slice(&receipt.payload_digest);
        row[64..72].copy_from_slice(&receipt.generation.to_le_bytes());
        row[72..80].copy_from_slice(&receipt.epoch.to_le_bytes());
        row[80..88].copy_from_slice(&receipt.payload_len.to_le_bytes());
        row[88..].copy_from_slice(&receipt.targets[0].device_guid);
    }
    let key = ObjectKey::from_name(b"mapping leaf fixture page");
    let mut selection = key.as_bytes().to_vec();
    selection.extend_from_slice(blake3::hash(&leaf).as_bytes());

    // Durable dependencies do not select a root. Refuse before its write
    // using the documented size check, then check the actual recovery read.
    let mut started = false;
    let error = pool
        .put_canonical_root_with_dependencies(
            &[(key, &leaf)],
            selection.len(),
            None,
            &mut started,
            |_| Vec::new(),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        tidefs_local_object_store::StoreError::InvalidOptions {
            reason: "encoded canonical root size differs from its append plan"
        }
    ));
    assert!(!started);
    drop(pool);
    let reader = read_only();
    let (bytes, pending) = reader.read_canonical_root_for_open().unwrap();
    assert_eq!(bytes.as_deref(), Some(predecessor.as_slice()));
    assert!(pending.is_none());
    assert_eq!(
        reader
            .get_with_current_receipt(IoClass::Data, key)
            .unwrap()
            .unwrap()
            .0,
        leaf,
    );
    drop(reader);

    let mut pool = open();
    pool.put_canonical_root_with_dependencies(
        &[(key, &leaf)],
        selection.len(),
        None,
        &mut started,
        |_| selection.clone(),
    )
    .unwrap();
    assert!(started);
    pool.sync_all().unwrap();
    drop(pool);
    let reader = read_only();
    let selected = read_selected_leaf(&reader).unwrap();
    assert_eq!(selected, leaf);
    for (row, (_, expected)) in selected[HEADER..].chunks_exact(ROW).zip(&payloads) {
        let key = ObjectKey::from_bytes32(row[..32].try_into().unwrap());
        let (bytes, receipt) = reader
            .get_with_current_receipt(IoClass::Data, key)
            .unwrap()
            .unwrap();
        assert_eq!(&bytes, expected);
        assert_eq!(row[32..64], receipt.payload_digest);
        assert_eq!(row[64..72], receipt.generation.to_le_bytes());
        assert_eq!(row[72..80], receipt.epoch.to_le_bytes());
        assert_eq!(row[80..88], receipt.payload_len.to_le_bytes());
        assert_eq!(row[88..], receipt.targets[0].device_guid);
    }
    drop(reader);

    // A different, valid ordinary object cannot supply the bytes of the
    // selected parent dependency merely by having the same lookup key.
    let mut pool = open();
    leaf[HEADER] ^= 1;
    pool.put(IoClass::Data, key, &leaf).unwrap();
    pool.sync_all().unwrap();
    drop(pool);
    let reader = read_only();
    assert_eq!(
        reader
            .get_with_current_receipt(IoClass::Data, key)
            .unwrap()
            .unwrap()
            .0,
        leaf
    );
    assert_eq!(
        read_selected_leaf(&reader),
        Err("leaf does not match the selected root")
    );
}
