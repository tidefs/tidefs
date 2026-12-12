// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

use std::{fs::File, ops::Range, os::unix::fs::FileExt};

use super::{RawReadLease, authenticated_plain_units::{MAX_UNITS, PlainUnitWitness, UNIT}};
use crate::{
    DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass, DeviceKind, ObjectKey,
    ObjectLocation, PlacementReceipt, Pool, PoolConfig, PoolProperties, StoreOptions,
    INTEGRITY_TRAILER_V2_LEN, RECORD_FOOTER_LEN, RECORD_HEADER_LEN,
};

const GROUP: usize = MAX_UNITS * UNIT;
const TAG: &[u8; 8] = b"TESTREAD";
const HASHES: usize = 112;
const ROOT_LEN: usize = HASHES + 32 * MAX_UNITS;

// One test-selected unit. The live raw pin and the root receipt are distinct
// evidence: the former protects addresses, the latter authorizes this view.
struct AdmittedUnit {
    root: PlacementReceipt,
    pool_guid: [u8; 16],
    placement_epoch: u64,
    location: ObjectLocation,
    lease: RawReadLease,
    envelope: blake3::Hash,
    digests: [blake3::Hash; MAX_UNITS],
}

fn envelope(file: &File, location: ObjectLocation) -> std::io::Result<blake3::Hash> {
    let mut bytes = [0; RECORD_HEADER_LEN + RECORD_FOOTER_LEN + INTEGRITY_TRAILER_V2_LEN];
    let (header, tail) = bytes.split_at_mut(RECORD_HEADER_LEN);
    file.read_exact_at(header, location.record_offset)?;
    file.read_exact_at(tail, location.payload_offset + GROUP as u64)?;
    Ok(blake3::hash(&bytes))
}

impl AdmittedUnit {
    fn admit(pool: &Pool) -> Option<Self> {
        let pool_guid = pool.pool_guid();
        let placement_epoch = pool.placement_epoch();
        let (bytes, root) = pool
            .get_with_current_receipt(IoClass::Data, Pool::canonical_root_key())
            .unwrap()?;
        if bytes.len() != ROOT_LEN || &bytes[..8] != TAG || bytes[8..24] != pool_guid {
            return None;
        }
        let key = ObjectKey::from_bytes32(bytes[24..56].try_into().unwrap());
        let source = pool.raw_primary_store().raw_read_source().unwrap()?;
        let lease = source.pin_shared()?;
        let raw = source.record(key)?;
        let location = raw.location;
        if location.payload_len != GROUP as u64
            || location.record_offset.to_le_bytes() != bytes[56..64]
            || location.sequence.to_le_bytes() != bytes[64..72]
            || location.payload_offset.to_le_bytes() != bytes[72..80]
        {
            return None;
        }
        Some(Self {
            root,
            pool_guid,
            placement_epoch,
            location,
            lease,
            envelope: blake3::Hash::from_bytes(bytes[80..HASHES].try_into().unwrap()),
            digests: std::array::from_fn(|i| {
                let offset = HASHES + 32 * i;
                blake3::Hash::from_bytes(bytes[offset..offset + 32].try_into().unwrap())
            }),
        })
    }

    fn verify_range(&self, range: Range<usize>) -> crate::Result<super::authenticated_plain_units::VerifiedUnits> {
        self.lease.read_authenticated_plain_units(&PlainUnitWitness {
            location: self.location,
            envelope: self.envelope,
            units: &self.digests,
        }, range)
    }

    // Conservative fixture rule for a current-view reply: any root change
    // refuses. No filesystem dirty-range or snapshot eligibility is modeled.
    fn finish(self, pool: &Pool, reply: impl FnOnce(Vec<u8>)) -> bool {
        let Ok(unit) = self.verify_range(UNIT..2 * UNIT) else {
            return false;
        };
        if pool.pool_guid() != self.pool_guid
            || pool.placement_epoch() != self.placement_epoch
            || !pool
                .get_with_current_receipt(IoClass::Data, Pool::canonical_root_key())
                .unwrap()
                .is_some_and(|(_, root)| root == self.root)
        {
            return false;
        }
        reply(unit.as_ref().to_vec());
        drop(self);
        true
    }
}

fn stage(pool: &mut Pool, member: &File, key: ObjectKey, data: &[u8]) -> Vec<u8> {
    pool.prepare_canonical_root_dependencies(&[(key, data)])
        .unwrap();
    pool.sync_all().unwrap();
    let (bytes, _) = pool
        .get_with_current_receipt(IoClass::Data, key)
        .unwrap()
        .unwrap();
    assert_eq!(bytes, data);
    let location = pool.raw_primary_store().location_of(key).unwrap();
    let mut root = TAG.to_vec();
    root.extend_from_slice(&pool.pool_guid());
    root.extend_from_slice(key.as_bytes());
    root.extend_from_slice(&location.record_offset.to_le_bytes());
    root.extend_from_slice(&location.sequence.to_le_bytes());
    root.extend_from_slice(&location.payload_offset.to_le_bytes());
    root.extend_from_slice(envelope(member, location).unwrap().as_bytes());
    for unit in data.chunks(UNIT) {
        root.extend_from_slice(blake3::hash(unit).as_bytes());
    }
    assert_eq!(root.len(), ROOT_LEN);
    root
}

#[test]
fn held_plain_unit_cannot_reply_after_its_pool_root_is_superseded() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("member.img");
    File::create(&image).unwrap().set_len(64 << 20).unwrap();
    let member = File::options().read(true).write(true).open(&image).unwrap();
    let config = PoolConfig {
        name: "selected-partial-reply".into(),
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
    let mut pool = Pool::create(config.clone(), properties.clone(), &options).unwrap();
    let old_data: Vec<_> = (0..GROUP).map(|pos| ((pos / UNIT + pos * 13) % 251) as u8).collect();
    let old = stage(
        &mut pool,
        &member,
        ObjectKey::from_name(b"old partial unit"),
        &old_data,
    );
    let mut started = false;
    pool.put_canonical_root_with_dependencies(&[], ROOT_LEN, None, &mut started, |_| old)
        .unwrap();
    assert!(started);
    let control = AdmittedUnit::admit(&pool).unwrap();
    assert!(control.finish(&pool, |unit| assert_eq!(unit, old_data[UNIT..2 * UNIT])));
    let inflight = AdmittedUnit::admit(&pool).unwrap();
    let cross = UNIT - 37..UNIT + 49;
    assert_eq!(inflight.verify_range(cross.clone()).unwrap().as_ref(), &old_data[cross.clone()]);
    assert!(inflight.verify_range(GROUP..GROUP + 1).is_err());
    assert!(inflight.verify_range(0..0).is_err());
    let damage = |offset, check: &dyn Fn()| {
        let mut byte = [0];
        member.read_exact_at(&mut byte, offset).unwrap();
        member.write_all_at(&[byte[0] ^ 1], offset).unwrap();
        check();
        member.write_all_at(&byte, offset).unwrap();
    };
    for offset in [inflight.location.record_offset + 11,
                   inflight.location.payload_offset + GROUP as u64 + 20,
                   inflight.location.payload_offset + UNIT as u64 + 6000] {
        damage(offset, &|| assert!(inflight.verify_range(cross.clone()).is_err()));
    }
    let untouched = 6 * UNIT + 123;
    damage(inflight.location.payload_offset + untouched as u64, &|| {
        assert_eq!(inflight.verify_range(cross.clone()).unwrap().as_ref(), &old_data[cross.clone()]);
        assert!(inflight.verify_range(untouched..untouched + 1).is_err());
        assert!(pool.get_with_current_receipt(IoClass::Data, inflight.location.key).is_err());
    });
    let new_data = vec![0x72; GROUP];
    let new = stage(
        &mut pool,
        &member,
        ObjectKey::from_name(b"new partial unit"),
        &new_data,
    );
    assert_eq!(inflight.verify_range(UNIT..2 * UNIT).unwrap().as_ref(), &old_data[UNIT..2 * UNIT]);
    started = false;
    assert_eq!(
        pool.replace_canonical_root_if_current(&inflight.root, ROOT_LEN, 0, &mut started, |_| new)
            .unwrap(),
        crate::pool::CanonicalRootReplacement::Selected { pool_barrier_complete: true },
    );
    assert!(started);
    assert_eq!(inflight.verify_range(UNIT..2 * UNIT).unwrap().as_ref(), &old_data[UNIT..2 * UNIT]);
    assert!(!inflight.finish(&pool, |_| panic!("a stale read must not reply")));
    let fresh = AdmittedUnit::admit(&pool).unwrap();
    assert!(fresh.finish(&pool, |unit| assert_eq!(unit, new_data[UNIT..2 * UNIT])));
    drop(pool);
    let pool = Pool::open_read_only_existing(config, properties, &options).unwrap();
    let reopened = AdmittedUnit::admit(&pool).unwrap();
    assert!(reopened.finish(&pool, |unit| assert_eq!(unit, new_data[UNIT..2 * UNIT])));
}
