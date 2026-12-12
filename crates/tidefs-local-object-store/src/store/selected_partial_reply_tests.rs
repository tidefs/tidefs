// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

use std::{fs::File, ops::Range, os::unix::fs::FileExt};

use super::{
    RawReadLease,
    authenticated_plain_units::{MAX_UNITS, PlainUnitLayout, PlainUnitWitness, UNIT},
};
use crate::{
    DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass, DeviceKind, ObjectKey,
    ObjectLocation, PlacementReceipt, Pool, PoolConfig, PoolProperties, StoreError, StoreOptions,
    pool::placement_receipt_object_key,
};

const GROUP: usize = MAX_UNITS * UNIT;
const TAG: &[u8; 8] = b"TESTREAD";
const HASHES: usize = 129;
const ROOT_LEN: usize = HASHES + 32 * MAX_UNITS;

// One test-selected unit. The live raw pin and the root receipt are distinct
// evidence: the former protects addresses, the latter authorizes this view.
struct AdmittedUnit {
    root: PlacementReceipt,
    pool_guid: [u8; 16],
    placement_epoch: u64,
    location: ObjectLocation,
    layout: PlainUnitLayout,
    lease: RawReadLease,
    envelope: blake3::Hash,
    digests: Vec<blake3::Hash>,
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
        let layout = match bytes[128] {
            0 => PlainUnitLayout::Raw,
            1 => PlainUnitLayout::ContentV6,
            _ => return None,
        };
        let count = layout.logical_len(location.payload_len)?.div_ceil(UNIT);
        if location.payload_len.to_le_bytes() != bytes[112..120]
            || location.record_offset.to_le_bytes() != bytes[56..64]
            || location.sequence.to_le_bytes() != bytes[64..72]
            || location.payload_offset.to_le_bytes() != bytes[72..80]
        {
            return None;
        }
        let generation = u64::from_le_bytes(bytes[120..128].try_into().unwrap());
        let receipt = pool.placement_receipt_for_key(IoClass::Data, key).ok()??;
        if receipt.generation != generation
            || receipt.payload_len != location.payload_len
            || bytes[HASHES + count * 32..].iter().any(|&byte| byte != 0)
        {
            return None;
        }
        Some(Self {
            root,
            pool_guid,
            placement_epoch,
            location,
            layout,
            lease,
            envelope: blake3::Hash::from_bytes(bytes[80..112].try_into().unwrap()),
            digests: (0..count)
                .map(|i| {
                    let offset = HASHES + 32 * i;
                    blake3::Hash::from_bytes(bytes[offset..offset + 32].try_into().unwrap())
                })
                .collect(),
        })
    }

    fn verify_range(
        &self,
        range: Range<usize>,
    ) -> crate::Result<super::authenticated_plain_units::VerifiedUnits> {
        self.lease.read_authenticated_plain_units(
            &PlainUnitWitness {
                layout: self.layout,
                location: self.location,
                envelope: Some(self.envelope),
                units: &self.digests,
            },
            range,
        )
    }

    // Conservative fixture rule for a current-view reply: any root change
    // refuses. No filesystem dirty-range or snapshot eligibility is modeled.
    fn finish(self, pool: &Pool, reply: impl FnOnce(Vec<u8>)) -> bool {
        let Ok(unit) = self.verify_range(UNIT..2 * UNIT) else {
            return false;
        };
        if !self.is_current(pool) {
            return false;
        }
        reply(unit.as_ref().to_vec());
        drop(self);
        true
    }

    fn is_current(&self, pool: &Pool) -> bool {
        pool.pool_guid() == self.pool_guid
            && pool.placement_epoch() == self.placement_epoch
            && pool
                .get_with_current_receipt(IoClass::Data, Pool::canonical_root_key())
                .unwrap()
                .is_some_and(|(_, root)| root == self.root)
    }
}

fn encode_sealed_dependency(
    pool: &Pool,
    key: ObjectKey,
    submitted: &[u8],
) -> crate::Result<Vec<u8>> {
    let invalid = || StoreError::InvalidOptions {
        reason: "no exact sealed plain-unit dependency",
    };
    if !(1..=GROUP).contains(&submitted.len())
        || pool.raw_receipt_identity(IoClass::Data, key).is_none()
    {
        return Err(invalid());
    }
    let store = pool.raw_primary_store();
    let source = store.raw_read_source()?.ok_or_else(invalid)?;
    let lease = source.pin_shared().ok_or_else(invalid)?;
    let record = source.record(key).ok_or_else(invalid)?;
    // Strict Pool authority includes the receipt and its exact bytes. This
    // first trial deliberately keeps its whole-object check at selection.
    let (observed, receipt) = pool
        .get_with_current_receipt(IoClass::Data, key)?
        .ok_or_else(invalid)?;
    if observed != submitted {
        return Err(invalid());
    }
    let witness = lease.observe_sealed_plain_units(&record, PlainUnitLayout::Raw, submitted)?;
    Ok(encode_witness(pool, receipt, witness))
}

fn encode_witness(
    pool: &Pool,
    receipt: PlacementReceipt,
    witness: super::authenticated_plain_units::SealedPlainUnits,
) -> Vec<u8> {
    let mut root = TAG.to_vec();
    root.extend_from_slice(&pool.pool_guid());
    root.extend_from_slice(receipt.object_key.as_bytes());
    root.extend_from_slice(&witness.location.record_offset.to_le_bytes());
    root.extend_from_slice(&witness.location.sequence.to_le_bytes());
    root.extend_from_slice(&witness.location.payload_offset.to_le_bytes());
    root.extend_from_slice(witness.envelope.as_bytes());
    root.extend_from_slice(&witness.location.payload_len.to_le_bytes());
    root.extend_from_slice(&receipt.generation.to_le_bytes());
    root.push(match witness.layout {
        PlainUnitLayout::Raw => 0,
        PlainUnitLayout::ContentV6 => 1,
    });
    for unit in witness.units {
        root.extend_from_slice(unit.as_bytes());
    }
    root.resize(ROOT_LEN, 0);
    root
}

fn stage(pool: &mut Pool, key: ObjectKey, data: &[u8]) -> Vec<u8> {
    let (receipt, witness) = pool
        .seal_plain_unit_dependency(key, data, PlainUnitLayout::Raw)
        .unwrap()
        .unwrap();
    let encoded = encode_witness(pool, receipt, witness);
    // Independent strict reread is a test oracle only, not the witness source.
    assert_eq!(encoded, encode_sealed_dependency(pool, key, data).unwrap());
    assert!(
        pool.raw_primary_store()
            .plain_units_from_verified_batch(key, PlainUnitLayout::Raw)
            .unwrap()
            .is_none()
    );
    assert!(
        pool.seal_plain_unit_dependency(key, data, PlainUnitLayout::Raw)
            .unwrap()
            .is_none()
    );
    encoded
}

fn raw_fixture(dir: &std::path::Path) -> (PoolConfig, File) {
    let image = dir.join("member.img");
    File::create(&image).unwrap().set_len(64 << 20).unwrap();
    let member = File::options().read(true).write(true).open(&image).unwrap();
    let config = PoolConfig {
        name: "selected-partial-reply".into(),
        root_path: dir.join("metadata"),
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
    (config, member)
}

#[test]
fn held_plain_unit_cannot_reply_after_its_pool_root_is_superseded() {
    let dir = tempfile::tempdir().unwrap();
    let (config, member) = raw_fixture(dir.path());
    let properties = PoolProperties::default();
    let options = StoreOptions::default();
    let mut pool = Pool::create(config.clone(), properties.clone(), &options).unwrap();
    let old_data: Vec<_> = (0..GROUP)
        .map(|pos| ((pos / UNIT + pos * 13) % 251) as u8)
        .collect();
    let old = stage(
        &mut pool,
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
    assert_eq!(
        inflight.verify_range(cross.clone()).unwrap().as_ref(),
        &old_data[cross.clone()]
    );
    assert!(inflight.verify_range(GROUP..GROUP + 1).is_err());
    assert!(inflight.verify_range(0..0).is_err());
    let damage = |offset, check: &dyn Fn()| {
        let mut byte = [0];
        member.read_exact_at(&mut byte, offset).unwrap();
        member.write_all_at(&[byte[0] ^ 1], offset).unwrap();
        check();
        member.write_all_at(&byte, offset).unwrap();
    };
    let (_, receipt_location) = pool
        .raw_primary_store()
        .raw_evidence_locations(
            inflight.location.key,
            placement_receipt_object_key(inflight.location.key),
        )
        .unwrap();
    damage(receipt_location.payload_offset + 7, &|| {
        assert!(AdmittedUnit::admit(&pool).is_none())
    });
    for offset in [
        inflight.location.record_offset + 11,
        inflight.location.payload_offset + GROUP as u64 + 20,
        inflight.location.payload_offset + UNIT as u64 + 6000,
    ] {
        damage(offset, &|| {
            assert!(inflight.verify_range(cross.clone()).is_err())
        });
    }
    let untouched = 6 * UNIT + 123;
    damage(inflight.location.payload_offset + untouched as u64, &|| {
        assert_eq!(
            inflight.verify_range(cross.clone()).unwrap().as_ref(),
            &old_data[cross.clone()]
        );
        assert!(inflight.verify_range(untouched..untouched + 1).is_err());
        assert!(
            pool.get_with_current_receipt(IoClass::Data, inflight.location.key)
                .is_err()
        );
    });
    let new_data = vec![0x72; 2 * UNIT + 819];
    let new_key = ObjectKey::from_name(b"new partial unit");
    let new = stage(&mut pool, new_key, &new_data);
    let mut wrong = new_data.clone();
    wrong[UNIT] ^= 1;
    assert!(encode_sealed_dependency(&pool, new_key, &wrong).is_err());
    let new_location = pool.raw_primary_store().location_of(new_key).unwrap();
    damage(
        new_location.payload_offset + new_data.len() as u64 + 20,
        &|| {
            assert!(encode_sealed_dependency(&pool, new_key, &new_data).is_err());
            assert_eq!(
                pool.get_with_current_receipt(IoClass::Data, Pool::canonical_root_key())
                    .unwrap()
                    .unwrap()
                    .1,
                inflight.root
            );
        },
    );
    let (_, new_receipt_location) = pool
        .raw_primary_store()
        .raw_evidence_locations(new_key, placement_receipt_object_key(new_key))
        .unwrap();
    damage(new_receipt_location.payload_offset + 7, &|| {
        assert!(encode_sealed_dependency(&pool, new_key, &new_data).is_err());
        assert_eq!(
            pool.get_with_current_receipt(IoClass::Data, Pool::canonical_root_key())
                .unwrap()
                .unwrap()
                .1,
            inflight.root
        );
    });
    assert_eq!(
        inflight.verify_range(UNIT..2 * UNIT).unwrap().as_ref(),
        &old_data[UNIT..2 * UNIT]
    );
    started = false;
    assert_eq!(
        pool.replace_canonical_root_if_current(&inflight.root, ROOT_LEN, 0, &mut started, |_| new)
            .unwrap(),
        crate::pool::CanonicalRootReplacement::Selected {
            pool_barrier_complete: true
        },
    );
    assert!(started);
    assert_eq!(
        inflight.verify_range(UNIT..2 * UNIT).unwrap().as_ref(),
        &old_data[UNIT..2 * UNIT]
    );
    assert!(!inflight.finish(&pool, |_| panic!("a stale read must not reply")));
    let fresh = AdmittedUnit::admit(&pool).unwrap();
    assert!(fresh.finish(&pool, |unit| assert_eq!(unit, new_data[UNIT..2 * UNIT])));
    let fault_key = ObjectKey::from_name(b"unverified plain unit");
    super::FAIL_BATCH_READBACK.with(|armed| armed.set(true));
    assert!(
        matches!(pool.seal_plain_unit_dependency(fault_key, &old_data, PlainUnitLayout::Raw),
        Err(StoreError::Io { source, .. }) if source.to_string() == "injected batch readback failure")
    );
    assert!(!super::FAIL_BATCH_READBACK.with(|armed| armed.get()));
    assert!(pool.mutation_requires_reopen());
    assert!(
        pool.raw_primary_store()
            .plain_units_from_verified_batch(fault_key, PlainUnitLayout::Raw)
            .unwrap()
            .is_none()
    );
    let fault_frontier = pool.raw_member_next_records();
    assert!(
        pool.seal_plain_unit_dependency(fault_key, &old_data, PlainUnitLayout::Raw)
            .unwrap()
            .is_none()
    );
    assert_eq!(pool.raw_member_next_records(), fault_frontier);
    drop(pool);
    let pool = Pool::open_read_only_existing(config, properties, &options).unwrap();
    let reopened = AdmittedUnit::admit(&pool).unwrap();
    assert_eq!(
        reopened
            .verify_range(2 * UNIT - 37..new_data.len())
            .unwrap()
            .as_ref(),
        &new_data[2 * UNIT - 37..]
    );
    assert!(
        reopened
            .verify_range(new_data.len() - 1..new_data.len() + 1)
            .is_err()
    );
    assert!(reopened.finish(&pool, |unit| assert_eq!(unit, new_data[UNIT..2 * UNIT])));
}

// Capture real syscalls with strace, not estimated I/O counters. Select the
// same root, retain the same raw lease and reconfirm it for either mode.
#[test]
fn selected_plain_group_member_read_amplification() {
    use std::io::Write;

    for len in [UNIT, GROUP] {
        let dir = tempfile::tempdir().unwrap();
        let (config, _member) = raw_fixture(dir.path());
        let properties = PoolProperties::default();
        let options = StoreOptions::default();
        let mut pool = Pool::create(config.clone(), properties.clone(), &options).unwrap();
        let key = ObjectKey::from_name(b"measured plain group");
        let data: Vec<_> = (0..len)
            .map(|pos| ((pos ^ (pos >> 17)) % 251) as u8)
            .collect();
        let (receipt, witness) = pool
            .seal_plain_unit_dependency(key, &data, PlainUnitLayout::Raw)
            .unwrap()
            .unwrap();
        let root = encode_witness(&pool, receipt.clone(), witness);
        let mut started = false;
        pool.put_canonical_root_with_dependencies(&[], ROOT_LEN, None, &mut started, |_| root)
            .unwrap();
        assert!(started);
        drop(pool);
        let pool = Pool::open_read_only_existing(config, properties, &options).unwrap();
        let mut ranges = vec![("inside", 8192..12288), ("whole", 0..len)];
        if len > UNIT {
            ranges.push(("cross", UNIT - 2048..UNIT + 2048));
        }
        let location = pool.raw_primary_store().location_of(key).unwrap();
        for (case, range) in ranges {
            for partial in [false, true] {
                let mode = if partial { "unit" } else { "strict" };
                let marker = format!(
                    "AMP-BEGIN {len} {case} {mode} {} {} {}\n",
                    location.record_offset,
                    location.payload_offset,
                    range.len()
                );
                std::io::stderr().write_all(marker.as_bytes()).unwrap();
                let read = AdmittedUnit::admit(&pool).unwrap();
                let reply = if partial {
                    read.verify_range(range.clone()).unwrap().as_ref().to_vec()
                } else {
                    let (whole, current_receipt) = pool
                        .get_with_current_receipt(IoClass::Data, key)
                        .unwrap()
                        .unwrap();
                    assert_eq!(current_receipt, receipt);
                    whole[range.clone()].to_vec()
                };
                assert!(read.is_current(&pool));
                assert_eq!(reply, data[range.clone()]);
                std::io::stderr().write_all(b"AMP-END\n").unwrap();
                drop(read);
            }
        }
    }
}

#[test]
fn selected_prefixed_group_authenticates_the_header_and_logical_units() {
    let dir = tempfile::tempdir().unwrap();
    let (config, member) = raw_fixture(dir.path());
    let properties = PoolProperties::default();
    let options = StoreOptions::default();
    let mut pool = Pool::create(config.clone(), properties.clone(), &options).unwrap();
    let key = ObjectKey::from_name(b"prefixed content group");
    let layout = PlainUnitLayout::ContentV6;
    let mut frame = b"VFSCHNK1".to_vec();
    frame.extend_from_slice(&6u16.to_le_bytes());
    frame.extend_from_slice(&0u16.to_le_bytes());
    for field in [7u64, 13, 3, GROUP as u64] {
        frame.extend_from_slice(&field.to_le_bytes());
    }
    let prefix = frame.len();
    assert_eq!(prefix, layout.prefix_len());
    frame.extend((0..GROUP).map(|pos| ((pos ^ (13 * (pos / UNIT))) % 251) as u8));
    assert!(
        pool.seal_plain_unit_dependency(key, &frame, PlainUnitLayout::Raw)
            .unwrap()
            .is_none()
    );
    assert!(
        pool.seal_plain_unit_dependency(key, &frame[..prefix], layout)
            .unwrap()
            .is_none()
    );
    let (receipt, witness) = pool
        .seal_plain_unit_dependency(key, &frame, layout)
        .unwrap()
        .unwrap();
    assert_eq!(
        witness.units[1],
        blake3::hash(&frame[prefix + UNIT..prefix + 2 * UNIT])
    );
    let root = encode_witness(&pool, receipt, witness);
    let mut started = false;
    pool.put_canonical_root_with_dependencies(&[], ROOT_LEN, None, &mut started, |_| root)
        .unwrap();
    assert!(started);
    drop(pool);
    let pool = Pool::open_read_only_existing(config, properties, &options).unwrap();
    let selected = AdmittedUnit::admit(&pool).unwrap();
    let range = UNIT - 37..UNIT + 49;
    let verified = selected.verify_range(range.clone()).unwrap();
    assert_eq!(verified.authenticated_prefix(), &frame[..prefix]);
    assert_eq!(
        verified.as_ref(),
        &frame[prefix + range.start..prefix + range.end]
    );
    assert!(selected.is_current(&pool));
    assert_eq!(
        selected.verify_range(GROUP - 57..GROUP).unwrap().as_ref(),
        &frame[frame.len() - 57..]
    );
    assert!(selected.verify_range(GROUP - 1..GROUP + 1).is_err());
    let prefix_byte = selected.location.payload_offset + 20;
    member.write_all_at(&[frame[20] ^ 1], prefix_byte).unwrap();
    assert!(selected.verify_range(range.clone()).is_err());
    member.write_all_at(&[frame[20]], prefix_byte).unwrap();
    // Change the byte immediately before the second logical unit. It must not
    // enter a read wholly in that second unit, despite the raw prefix shift.
    let before_unit = prefix + UNIT - 1;
    member
        .write_all_at(
            &[frame[before_unit] ^ 1],
            selected.location.payload_offset + before_unit as u64,
        )
        .unwrap();
    assert_eq!(
        selected.verify_range(UNIT..UNIT + 32).unwrap().as_ref(),
        &frame[prefix + UNIT..prefix + UNIT + 32]
    );
    assert!(selected.verify_range(range).is_err());
    assert!(pool.get_with_current_receipt(IoClass::Data, key).is_err());
}
