// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::{fs::File, ops::Range};

use tidefs_local_object_store::{
    DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass, DeviceKind, ObjectKey,
    Pool, PoolConfig, PoolProperties, StoreOptions,
};

const UNIT: usize = 128 * 1024;
const COUNT: usize = 8;
const GROUP: usize = COUNT * UNIT;
const ROW: usize = 96;
const TAG: &[u8; 8] = b"TESTUNIT";

// Fixture-only encoding. The selected root commits to the Pool and the
// full ordered map. The row number determines the unit's logical range.
fn read_group(
    pool: &Pool,
    range: Range<usize>,
    mut observe: impl FnMut(usize, usize),
) -> Result<Vec<u8>, &'static str> {
    if range.start > range.end || range.end > GROUP {
        return Err("outside group");
    }
    let (root, pending) = pool
        .read_canonical_root_for_open()
        .map_err(|_| "root I/O")?;
    let root = root
        .filter(|_| pending.is_none())
        .ok_or("no selected root")?;
    if root.len() != 24 + ROW * COUNT || &root[..8] != TAG || root[8..24] != pool.pool_guid() {
        return Err("wrong group root");
    }
    let rows = &root[24..];
    let mut out = Vec::with_capacity(range.len());
    if range.is_empty() {
        return Ok(out);
    }
    for ordinal in range.start / UNIT..=(range.end - 1) / UNIT {
        let row = &rows[ordinal * ROW..(ordinal + 1) * ROW];
        let key = ObjectKey::from_bytes32(row[..32].try_into().unwrap());
        let (bytes, receipt) = pool
            .get_with_current_receipt(IoClass::Data, key)
            .map_err(|_| "unit I/O")?
            .ok_or("missing unit")?;
        observe(ordinal, bytes.len());
        if receipt.object_key != key
            || receipt.payload_len != UNIT as u64
            || bytes.len() != UNIT
            || receipt.payload_digest != row[32..64]
            || receipt.generation.to_le_bytes() != row[64..72]
            || receipt.epoch.to_le_bytes() != row[72..80]
            || receipt.targets.len() != 1
            || receipt.targets[0].device_guid != row[80..96]
        {
            return Err("unit differs from selected root");
        }
        let start = ordinal * UNIT;
        let low = range.start.max(start) - start;
        let high = range.end.min(start + UNIT) - start;
        out.extend_from_slice(&bytes[low..high]);
    }
    Ok(out)
}

#[test]
fn partial_reads_follow_only_the_selected_units_on_a_raw_singleton() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("member.img");
    File::create(&image).unwrap().set_len(64 << 20).unwrap();
    let config = PoolConfig {
        name: "selected-units".into(),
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
    let data: Vec<_> = (0..GROUP)
        .map(|pos| ((pos / UNIT + pos * 13) % 251) as u8)
        .collect();
    let units: Vec<_> = data
        .chunks_exact(UNIT)
        .enumerate()
        .map(|(ordinal, bytes)| {
            (
                ObjectKey::from_name(format!("selected partial unit {ordinal}").as_bytes()),
                bytes,
            )
        })
        .collect();
    pool.prepare_canonical_root_dependencies(&units).unwrap();
    pool.sync_all().unwrap();
    let mut root = Vec::from(TAG.as_slice());
    root.extend_from_slice(&pool.pool_guid());
    for &(key, expected) in &units {
        let (bytes, receipt) = pool
            .get_with_current_receipt(IoClass::Data, key)
            .unwrap()
            .unwrap();
        assert_eq!(bytes, expected);
        assert_eq!(receipt.targets.len(), 1);
        root.extend_from_slice(key.as_bytes());
        root.extend_from_slice(&receipt.payload_digest);
        root.extend_from_slice(&receipt.generation.to_le_bytes());
        root.extend_from_slice(&receipt.epoch.to_le_bytes());
        root.extend_from_slice(&receipt.targets[0].device_guid);
    }
    let mut started = false;
    pool.put_canonical_root_with_dependencies(&[], root.len(), None, &mut started, |_| {
        root.clone()
    })
    .unwrap();
    assert!(started);
    drop(pool);

    let pool = read_only();
    let assert_read = |pool: &Pool, range: Range<usize>, expected_units: &[usize]| {
        let mut observed = Vec::new();
        let bytes = read_group(pool, range.clone(), |i, n| observed.push((i, n))).unwrap();
        assert_eq!(bytes, data[range]);
        assert_eq!(
            observed,
            expected_units
                .iter()
                .map(|&i| (i, UNIT))
                .collect::<Vec<_>>()
        );
    };
    assert_read(&pool, UNIT..2 * UNIT, &[1]);
    assert_read(&pool, 2 * UNIT - 5..2 * UNIT + 7, &[1, 2]);
    assert_read(&pool, GROUP..GROUP, &[]);
    assert_read(&pool, 0..GROUP, &[0, 1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(
        read_group(&pool, GROUP..GROUP + 1, |_, _| unreachable!()),
        Err("outside group")
    );
    drop(pool);

    // A newer, fully valid Pool object at the same key has no authority
    // under the still-selected group root. Unrelated units remain readable.
    let mut pool = open();
    let replacement = vec![0x79; UNIT];
    pool.put(IoClass::Data, units[2].0, &replacement).unwrap();
    pool.sync_all().unwrap();
    drop(pool);
    let pool = read_only();
    assert_eq!(
        pool.get_with_current_receipt(IoClass::Data, units[2].0)
            .unwrap()
            .unwrap()
            .0,
        replacement
    );
    assert_read(&pool, UNIT..2 * UNIT, &[1]);
    assert_eq!(
        read_group(&pool, 2 * UNIT - 5..2 * UNIT + 7, |_, _| {}),
        Err("unit differs from selected root"),
    );
}
