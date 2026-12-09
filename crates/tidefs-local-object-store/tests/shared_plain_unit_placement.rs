// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::{fs::File, ops::Range, os::unix::fs::FileExt};

use tidefs_local_object_store::{
    DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass, DeviceKind, ObjectKey,
    ObjectLocation, Pool, PoolConfig, PoolProperties, StoreOptions, INTEGRITY_TRAILER_V2_LEN,
    RECORD_FOOTER_LEN, RECORD_FORMAT_VERSION, RECORD_HEADER_LEN, RECORD_MAGIC_BYTES,
};

const UNIT: usize = 128 * 1024;
const COUNT: usize = 8;
const GROUP: usize = UNIT * COUNT;
const TAG: &[u8; 8] = b"TESTSPAN";
const ENVELOPE_HASH: usize = 80;
const HASHES: usize = ENVELOPE_HASH + 32;
const ENVELOPE_BYTES: usize = RECORD_HEADER_LEN + RECORD_FOOTER_LEN + INTEGRITY_TRAILER_V2_LEN;
const ROOT_LEN: usize = HASHES + 32 * COUNT;

// The exact spans come from the selected geometry, not the on-media header.
// This reads no payload and must not be used as evidence of a complete scrub.
fn read_envelope(
    member: &File,
    location: ObjectLocation,
) -> Result<[u8; ENVELOPE_BYTES], &'static str> {
    if location.record_offset.checked_add(RECORD_HEADER_LEN as u64) != Some(location.payload_offset)
        || location.payload_len != GROUP as u64
    {
        return Err("invalid group geometry");
    }
    let tail_offset = location
        .payload_offset
        .checked_add(location.payload_len)
        .ok_or("invalid group geometry")?;
    tail_offset
        .checked_add((ENVELOPE_BYTES - RECORD_HEADER_LEN) as u64)
        .ok_or("invalid group geometry")?;
    let mut envelope = [0; ENVELOPE_BYTES];
    let (header, tail) = envelope.split_at_mut(RECORD_HEADER_LEN);
    member
        .read_exact_at(header, location.record_offset)
        .map_err(|_| "envelope I/O")?;
    member
        .read_exact_at(tail, tail_offset)
        .map_err(|_| "envelope I/O")?;
    Ok(envelope)
}

// This fixture opens only its own quiescent image. The raw index is used to
// cross-check the selected root, not as evidence of live allocation custody.
fn read_units(
    pool: &Pool,
    member: &File,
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
    if root.len() != ROOT_LEN || &root[..8] != TAG || root[8..24] != pool.pool_guid() {
        return Err("wrong group root");
    }
    let key = ObjectKey::from_bytes32(root[24..56].try_into().unwrap());
    let location = pool
        .raw_primary_store()
        .location_of(key)
        .ok_or("missing group")?;
    if location.payload_offset.to_le_bytes() != root[56..64]
        || location.sequence.to_le_bytes() != root[64..72]
        || location.payload_len.to_le_bytes() != root[72..ENVELOPE_HASH]
        || location.payload_len != GROUP as u64
    {
        return Err("placement differs from selected root");
    }
    if range.is_empty() {
        return Ok(Vec::new());
    }
    let envelope = read_envelope(member, location)?;
    observe(ENVELOPE_BYTES, 0);
    if blake3::hash(&envelope).as_bytes() != &root[ENVELOPE_HASH..HASHES] {
        return Err("envelope differs from selected root");
    }
    let first = range.start / UNIT;
    let last = (range.end - 1) / UNIT;
    let start = first * UNIT;
    let mut buffer = vec![0; (last + 1 - first) * UNIT];
    let offset = location
        .payload_offset
        .checked_add(start as u64)
        .ok_or("unit offset overflow")?;
    member
        .read_exact_at(&mut buffer, offset)
        .map_err(|_| "unit I/O")?;
    observe(0, buffer.len());
    for (ordinal, bytes) in (first..=last).zip(buffer.chunks_exact(UNIT)) {
        let digest = HASHES + ordinal * 32;
        if blake3::hash(bytes).as_bytes() != &root[digest..digest + 32] {
            return Err("unit differs from selected root");
        }
    }
    Ok(buffer[range.start - start..range.end - start].to_vec())
}

#[test]
fn one_selected_raw_placement_verifies_only_touched_plain_units() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("member.img");
    File::create(&image).unwrap().set_len(64 << 20).unwrap();
    let config = PoolConfig {
        name: "shared-plain-unit-placement".into(),
        root_path: dir.path().join("metadata"),
        devices: vec![DeviceConfig {
            path: image.clone(),
            backing: DeviceBacking::RegularFileDev,
            class: DeviceClass::Data,
            kind: DeviceKind::Block {
                path: image.clone(),
            },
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
    let key = ObjectKey::from_name(b"one selected plain group");
    let data: Vec<_> = (0..GROUP)
        .map(|pos| ((pos / UNIT + pos * 13) % 251) as u8)
        .collect();
    let predecessor = b"previous root";
    pool.put(IoClass::Data, Pool::canonical_root_key(), predecessor)
        .unwrap();
    pool.prepare_canonical_root_dependencies(&[(key, &data)])
        .unwrap();
    pool.sync_all().unwrap();
    let member = File::open(&image).unwrap();
    let location = pool.raw_primary_store().location_of(key).unwrap();
    let envelope = read_envelope(&member, location).unwrap();
    assert_eq!(envelope[..8], RECORD_MAGIC_BYTES);
    assert_eq!(envelope[8..10], RECORD_FORMAT_VERSION.to_le_bytes());
    assert_eq!(envelope[14], 0, "fixture requires plain raw storage");
    let (readback, receipt_at_selection) = pool
        .get_with_current_receipt(IoClass::Data, key)
        .unwrap()
        .unwrap();
    assert_eq!(readback, data);
    assert_eq!(receipt_at_selection.targets.len(), 1);
    assert_eq!(read_envelope(&member, location).unwrap(), envelope);
    let mut root = Vec::from(TAG.as_slice());
    root.extend_from_slice(&pool.pool_guid());
    root.extend_from_slice(key.as_bytes());
    root.extend_from_slice(&location.payload_offset.to_le_bytes());
    root.extend_from_slice(&location.sequence.to_le_bytes());
    root.extend_from_slice(&location.payload_len.to_le_bytes());
    root.extend_from_slice(blake3::hash(&envelope).as_bytes());
    for unit in data.chunks_exact(UNIT) {
        root.extend_from_slice(blake3::hash(unit).as_bytes());
    }
    assert_eq!(root.len(), ROOT_LEN);

    drop(pool);
    let pool = read_only();
    assert_eq!(
        pool.read_canonical_root_for_open().unwrap().0.as_deref(),
        Some(predecessor.as_slice())
    );
    assert_eq!(
        read_units(&pool, &member, 0..UNIT, |_, _| unreachable!()),
        Err("wrong group root")
    );
    drop(pool);

    let mut pool = open();
    let mut started = false;
    pool.put_canonical_root_with_dependencies(&[], ROOT_LEN, None, &mut started, |_| root.clone())
        .unwrap();
    assert!(started);
    drop(pool);
    let pool = read_only();
    let (whole, receipt) = pool
        .get_with_current_receipt(IoClass::Data, key)
        .unwrap()
        .unwrap();
    assert_eq!(whole, data);
    assert_eq!(receipt.targets.len(), 1);
    assert_eq!(receipt.payload_len, GROUP as u64);
    let exact = |pool: &Pool, range: Range<usize>, payload_budget| {
        let mut observed = (0, 0);
        let envelope_budget = if range.is_empty() { 0 } else { ENVELOPE_BYTES };
        let bytes = read_units(pool, &member, range.clone(), |envelope, payload| {
            observed.0 += envelope;
            observed.1 += payload;
        })
        .unwrap();
        assert_eq!(bytes, data[range]);
        assert_eq!(observed, (envelope_budget, payload_budget));
    };
    exact(&pool, UNIT..2 * UNIT, UNIT);
    exact(&pool, 2 * UNIT - 5..2 * UNIT + 7, 2 * UNIT);
    exact(&pool, GROUP..GROUP, 0);
    exact(&pool, 0..GROUP, GROUP);

    // Deliberate fixture-only damage, with no writes concurrent with a read.
    // Change a byte outside the requested slice but inside its verified unit.
    let injector = File::options().write(true).open(&image).unwrap();
    let footer_offset = location.payload_offset + location.payload_len;
    for offset in [
        location.record_offset,
        footer_offset,
        footer_offset + RECORD_FOOTER_LEN as u64,
    ] {
        let mut original = [0];
        member.read_exact_at(&mut original, offset).unwrap();
        injector.write_all_at(&[original[0] ^ 1], offset).unwrap();
        assert_eq!(
            read_units(&pool, &member, UNIT..2 * UNIT, |envelope, payload| {
                assert_eq!((envelope, payload), (ENVELOPE_BYTES, 0));
            }),
            Err("envelope differs from selected root"),
        );
        injector.write_all_at(&original, offset).unwrap();
    }
    let damaged = 2 * UNIT + 19;
    let offset = location.payload_offset + damaged as u64;
    injector.write_all_at(&[data[damaged] ^ 1], offset).unwrap();
    exact(&pool, UNIT..2 * UNIT, UNIT);
    assert_eq!(
        read_units(&pool, &member, 2 * UNIT - 5..2 * UNIT + 7, |_, _| {}),
        Err("unit differs from selected root")
    );
    // A successful partial read does not certify untouched units. The
    // existing strict Pool verifier still refuses the damaged full object.
    assert!(matches!(
        pool.get_with_current_receipt(IoClass::Data, key),
        Err(_)
    ));
    injector.write_all_at(&[data[damaged]], offset).unwrap();
    drop(injector);
    drop(pool);

    // Identical bytes under a new placement still cannot satisfy the old root.
    let mut pool = open();
    pool.put(IoClass::Data, key, &data).unwrap();
    pool.sync_all().unwrap();
    drop(pool);
    let pool = read_only();
    let (whole, newer) = pool
        .get_with_current_receipt(IoClass::Data, key)
        .unwrap()
        .unwrap();
    assert_eq!(whole, data);
    assert!(newer.generation > receipt_at_selection.generation);
    assert_eq!(
        read_units(&pool, &member, UNIT..2 * UNIT, |_, _| unreachable!()),
        Err("placement differs from selected root")
    );
}
