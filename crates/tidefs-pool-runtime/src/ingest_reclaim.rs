// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Observe verified reclaim without opening an ordinary Pool or Store.

use std::{ops::Range, path::Path};

pub use tidefs_local_object_store::pool::{IngestReclaimReceipt, IngestReclaimSpan};
use tidefs_local_object_store::pool::ObservedIngestReclaim;
use tidefs_pool_import::ImportError;

use super::{
    decode_typed_pool_root, pool_root_wire, semantic_root_key, take_array, take_u64, DatasetId,
    DatasetRootKind, DatasetRootRef, PoolRuntimeError, Result,
};

/// Exact retirement binding from an independently checked closed ingest
/// assignment. Candidate media must not supply the expected values.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IngestRetirement {
    pub pool: [u8; 16],
    pub member: [u8; 16],
    pub dataset: DatasetId,
    pub topology: u64,
    pub predecessor_birth: u64,
    pub predecessor_digest: [u8; 32],
    pub stream: u64,
    pub terminal_payload_birth: u64,
    pub terminal_receipt_birth: u64,
    pub terminal_receipt_digest: [u8; 32],
    pub inode: u64,
    pub inode_generation: u64,
    pub logical_len: u64,
    pub semantic_generation: u64,
    pub semantic_digest: [u8; 32],
    pub signed_coverage_digest: [u8; 32],
    pub hold: Range<u64>,
    pub landing: Range<u64>,
    pub prepared_metadata: Range<u64>,
    pub scratch: Range<u64>,
    pub reclaimed_metadata: Range<u64>,
    pub returned: Range<u64>,
    pub frontier: u64,
    pub projection: [u8; 32],
}

impl IngestRetirement {
    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut at = 0;
        fn range(bytes: &[u8], at: &mut usize) -> Result<Range<u64>> {
            Ok(take_u64(bytes, at)?..take_u64(bytes, at)?)
        }
        let decoded = Self {
            pool: take_array(bytes, &mut at)?,
            member: take_array(bytes, &mut at)?,
            dataset: DatasetId::from_bytes(take_array(bytes, &mut at)?),
            topology: take_u64(bytes, &mut at)?,
            predecessor_birth: take_u64(bytes, &mut at)?,
            predecessor_digest: take_array(bytes, &mut at)?,
            stream: take_u64(bytes, &mut at)?,
            terminal_payload_birth: take_u64(bytes, &mut at)?,
            terminal_receipt_birth: take_u64(bytes, &mut at)?,
            terminal_receipt_digest: take_array(bytes, &mut at)?,
            inode: take_u64(bytes, &mut at)?,
            inode_generation: take_u64(bytes, &mut at)?,
            logical_len: take_u64(bytes, &mut at)?,
            semantic_generation: take_u64(bytes, &mut at)?,
            semantic_digest: take_array(bytes, &mut at)?,
            signed_coverage_digest: take_array(bytes, &mut at)?,
            hold: range(bytes, &mut at)?,
            landing: range(bytes, &mut at)?,
            prepared_metadata: range(bytes, &mut at)?,
            scratch: range(bytes, &mut at)?,
            reclaimed_metadata: range(bytes, &mut at)?,
            returned: range(bytes, &mut at)?,
            frontier: take_u64(bytes, &mut at)?,
            projection: take_array(bytes, &mut at)?,
        };
        if at != bytes.len() {
            return Err(PoolRuntimeError::CorruptRoot(
                "bad ingest retirement length",
            ));
        }
        Ok(decoded)
    }
}

/// Read-only evidence. It confers no authority to open, repair, or retire bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerifiedIngestReclaim {
    pub span: IngestReclaimSpan,
    /// A fully read but invalid copy, in order: first normal, second normal, witness.
    pub invalid_receipt_copies: [bool; 3],
    pub root: DatasetRootRef,
    pub receipt_digest: [u8; 32],
}

/// Verify an exported singleton under its retained diagnostic import claim.
/// The expectation, full root digest, and zero-digest receipt plan must come
/// from the verified predecessor, assignment and signed coverage, not from
/// the candidate being inspected. The caller must exclude non-importing raw
/// writers. Without `expected_receipt`, all three receipt copies must
/// agree. A split requires an independently known choice and at least one
/// matching copy. No Store is opened; the returned window stays unread.
pub fn inspect_exported_ingest_reclaim(
    path: &Path,
    lock_dir: &Path,
    expected: &IngestRetirement,
    expected_root: [u8; 32],
    receipt_plan: &[u8],
    expected_receipt: Option<IngestReclaimReceipt>,
) -> std::result::Result<VerifiedIngestReclaim, ImportError> {
    tidefs_pool_import::with_exported_ingest_reclaim(
        path, lock_dir, expected.pool, expected_receipt, |observed| {
            verify(&observed, expected, expected_root, receipt_plan).map_err(|error| {
                ImportError::Assembly { msg: error.to_string() }
            })
        },
    )
}

fn verify(
    observed: &ObservedIngestReclaim,
    expected: &IngestRetirement,
    expected_root: [u8; 32],
    receipt_plan: &[u8],
) -> Result<VerifiedIngestReclaim> {
    let wire = pool_root_wire::Root::decode_reclaimed(&observed.root)
        .map_err(PoolRuntimeError::CorruptRoot)?;
    let binding = IngestRetirement::decode(wire.ingest_retirement.ok_or(
        PoolRuntimeError::CorruptRoot("reclaimed Pool root lacks its ingest retirement record"),
    )?)?;
    if binding != *expected {
        return Err(PoolRuntimeError::CorruptRoot(
            "ingest retirement differs from the verified assignment",
        ));
    }
    if binding.projection != observed.projection || binding.frontier != observed.frontier {
        return Err(PoolRuntimeError::CorruptRoot(
            "ingest retirement differs from the sealed inventory projection",
        ));
    }
    let ranges = [
        &binding.hold,
        &binding.landing,
        &binding.prepared_metadata,
        &binding.scratch,
        &binding.returned,
    ];
    let valid_range = |range: &Range<u64>| {
        range.start < range.end
            && range.end <= observed.data_end
            && range.start % 4096 == 0
            && range.end % 4096 == 0
    };
    if binding.pool != observed.pool
        || binding.member != observed.member
        || binding.topology != observed.topology
        || binding.predecessor_birth != observed.predecessor_birth
        || binding.landing != observed.landing
        || binding.reclaimed_metadata != observed.metadata
        || binding.returned != observed.window
        || !valid_range(&binding.reclaimed_metadata)
        || binding.reclaimed_metadata.start != binding.scratch.start
        || binding.reclaimed_metadata.end > binding.scratch.end
        || ranges.iter().enumerate().any(|(i, a)| {
            !valid_range(a)
                || ranges[..i]
                    .iter()
                    .any(|b| a.start < b.end && b.start < a.end)
        })
    {
        return Err(PoolRuntimeError::CorruptRoot(
            "ingest retirement differs from the reclaimed member geometry",
        ));
    }
    if let IngestReclaimSpan::PredecessorMate { descriptor_offset } = observed.span {
        if descriptor_offset != binding.prepared_metadata.start {
            return Err(PoolRuntimeError::CorruptRoot(
                "ingest reclaim span mate does not name the assigned prepared metadata",
            ));
        }
    }
    if binding.stream == 0
        || binding.inode == 0
        || binding.inode_generation == 0
        || binding.logical_len == 0
        || binding.semantic_generation == 0
        || binding.predecessor_digest == [0; 32]
        || binding.terminal_receipt_digest == [0; 32]
        || binding.signed_coverage_digest == [0; 32]
        || binding.terminal_payload_birth == 0
        || binding.terminal_payload_birth >= binding.terminal_receipt_birth
        || binding.terminal_receipt_birth >= binding.predecessor_birth
        || binding.predecessor_birth >= observed.root_birth
        || observed.receipt_birth >= binding.frontier
        || observed.receipt_plan != receipt_plan
        || blake3::hash(&observed.root).as_bytes() != &expected_root
    {
        return Err(PoolRuntimeError::CorruptRoot(
            "ingest retirement does not bind the exact closing root and receipt",
        ));
    }
    let root = decode_typed_pool_root(wire)?;
    let invalid = || {
        PoolRuntimeError::CorruptRoot(
            "ingest retirement does not name the selected filesystem root",
        )
    };
    let selected = *root
        .dataset_roots
        .get(&binding.dataset)
        .ok_or_else(invalid)?;
    let key = semantic_root_key(
        binding.dataset,
        DatasetRootKind::Filesystem,
        binding.semantic_generation,
        binding.semantic_digest,
    );
    if root.generation == 0
        || root.member_next_records.len() != 1
        || root
            .member_next_records
            .get(&binding.member)
            .is_none_or(|next| *next > binding.frontier)
        || selected.kind != DatasetRootKind::Filesystem
        || selected.object_key != key
        || selected.semantic_generation != binding.semantic_generation
        || selected.digest != binding.semantic_digest
    {
        return Err(invalid());
    }
    Ok(VerifiedIngestReclaim {
        span: observed.span,
        invalid_receipt_copies: observed.invalid_receipt_copies,
        root: selected,
        receipt_digest: observed.receipt_digest,
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{
        encode_pool_root, DatasetFlags, DatasetType, PoolRuntime, StoreOptions, SyncGuarantee,
        ROOT_DATASET_ID,
    };
    use std::{
        fs,
        io::Read,
        os::unix::fs::{FileExt, FileTypeExt},
    };
    use tidefs_local_object_store::pool_label;
    use tidefs_pool_import::create::{PoolCreateConfig, PoolCreator, RedundancyPolicy};

    fn bound_root(ordinary: &[u8], b: &IngestRetirement) -> Vec<u8> {
        let mut bytes = ordinary[..ordinary.len() - 32].to_vec();
        let flags = &mut bytes[8 + 2 + 8 + 4 * 5];
        assert_eq!(*flags, 0);
        *flags = pool_root_wire::INGEST_RETIREMENT;
        let start = bytes.len();
        bytes.extend_from_slice(&b.pool);
        bytes.extend_from_slice(&b.member);
        bytes.extend_from_slice(b.dataset.as_bytes());
        let number = |bytes: &mut Vec<u8>, n: u64| bytes.extend_from_slice(&n.to_le_bytes());
        number(&mut bytes, b.topology);
        number(&mut bytes, b.predecessor_birth);
        bytes.extend_from_slice(&b.predecessor_digest);
        number(&mut bytes, b.stream);
        number(&mut bytes, b.terminal_payload_birth);
        number(&mut bytes, b.terminal_receipt_birth);
        bytes.extend_from_slice(&b.terminal_receipt_digest);
        for n in [
            b.inode,
            b.inode_generation,
            b.logical_len,
            b.semantic_generation,
        ] {
            number(&mut bytes, n);
        }
        bytes.extend_from_slice(&b.semantic_digest);
        bytes.extend_from_slice(&b.signed_coverage_digest);
        for r in [
            &b.hold,
            &b.landing,
            &b.prepared_metadata,
            &b.scratch,
            &b.reclaimed_metadata,
            &b.returned,
        ] {
            number(&mut bytes, r.start);
            number(&mut bytes, r.end);
        }
        number(&mut bytes, b.frontier);
        bytes.extend_from_slice(&b.projection);
        assert_eq!(bytes.len() - start, pool_root_wire::INGEST_RETIREMENT_BYTES);
        bytes.extend_from_slice(blake3::hash(&bytes).as_bytes());
        bytes
    }

    #[test]
    fn settled_reclaim_checks_the_typed_binding_without_writes() {
        let scratch = tempfile::tempdir().unwrap();
        let disk = scratch.path().join("member.img");
        let disk = match std::env::var_os("TIDEFS_TEST_TYPED_RECLAIM_MEMBER") {
            Some(path) => {
                let path = std::path::PathBuf::from(path);
                assert!(path.metadata().unwrap().file_type().is_block_device());
                path
            }
            None => {
                fs::File::create(&disk).unwrap().set_len(64 << 20).unwrap();
                disk
            }
        };
        let locks = scratch.path().join("locks");
        fs::create_dir(&locks).unwrap();
        // Keep the creator's full-media label and layout for the native boot.
        // The standalone Runtime writer otherwise synthesizes its own label
        // geometry, which native rejects before checking the span marker.
        let created = PoolCreator::create_pool(
            std::slice::from_ref(&disk),
            &PoolCreateConfig {
                pool_name: "nativeqa".into(),
                pool_guid: None,
                redundancy: RedundancyPolicy::replicated(1),
                encryption_key: None,
                clustered: false,
            },
        )
        .unwrap();
        let mut label_bytes = vec![0; pool_label::POOL_LABEL_SIZE];
        fs::File::open(&disk)
            .unwrap()
            .read_exact_at(&mut label_bytes, 0)
            .unwrap();
        let layout = pool_label::decode_device_layout_v1_bytes(&label_bytes)
            .unwrap()
            .unwrap();
        let mut label = pool_label::decode_label(&label_bytes).unwrap();
        let mut owner = PoolRuntime::open_block_devices(
            scratch.path(),
            std::slice::from_ref(&disk),
            "nativeqa",
            Default::default(),
            &StoreOptions::default(),
        )
        .unwrap();
        let dataset = ROOT_DATASET_ID;
        let selected = owner
            .create_dataset_with_root(
                "root",
                dataset,
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"base filesystem root",
            )
            .unwrap();
        let ordinary = encode_pool_root(&owner.root);
        let root_len = ordinary.len() + pool_root_wire::INGEST_RETIREMENT_BYTES;
        let pool = &mut owner.pool;
        let plan = pool.ingest_receipt_plan_for_test(root_len).unwrap();
        let plain_plan = pool.ingest_receipt_plan_for_test(ordinary.len()).unwrap();
        pool.sync_all().unwrap();
        let pool_guid = pool.pool_guid();
        assert_eq!(pool_guid, created.pool_guid);
        let member = *pool.raw_member_next_records().keys().next().unwrap();
        let topology = pool.placement_epoch();
        assert_eq!(label.device_guid, member);
        label.topology_generation = topology;
        let label =
            pool_label::seal_label_with_extensions(label, Some(&layout), Some(&[member])).unwrap();
        pool_label::encode_label_with_extensions(
            &label,
            Some(&layout),
            Some(&[member]),
            &mut label_bytes,
        )
        .unwrap();
        let fixture = fs::OpenOptions::new().write(true).open(&disk).unwrap();
        assert_eq!(label.device_capacity_bytes, 64 << 20);
        for at in [
            0,
            label.device_capacity_bytes - pool_label::POOL_LABEL_SIZE as u64,
        ] {
            fixture.write_all_at(&label_bytes, at).unwrap();
        }
        fixture.sync_all().unwrap();
        drop(fixture);
        let mut expected = None;
        let mut good = None;
        let image = || {
            let mut reader = fs::File::open(&disk).unwrap().take(64 << 20);
            let mut h = blake3::Hasher::new();
            let mut bytes = [0; 65536];
            let mut total = 0;
            loop {
                let n = reader.read(&mut bytes).unwrap();
                if n == 0 {
                    break;
                }
                h.update(&bytes[..n]);
                total += n;
            }
            assert_eq!(total, 64 << 20);
            h.finalize()
        };
        // Rewrite the same synthetic assignment only from the fixture's
        // retained writer. Never let an inspection use that handle.
        for arm in 0..6 {
            let mut candidate = None;
            // Rebuild a self-consistent root/receipt pair in the same
            // assigned slots, without changing the projected inventory.
            let (len, plan) = if arm == 4 {
                (ordinary.len(), &plain_plan)
            } else {
                (root_len, &plan)
            };
            let store = pool.raw_primary_store();
            let staged = store
                .install_settled_ingest_reclaim_for_test(
                    pool_guid,
                    member,
                    len,
                    plan.len(),
                    |[landing, hold, prepared, returned, scratch_at, metadata_end, frontier],
                     projection,
                     (parent, digest)| {
                        let binding = IngestRetirement {
                            pool: pool_guid,
                            member,
                            dataset,
                            topology,
                            predecessor_birth: parent,
                            predecessor_digest: digest,
                            stream: 7,
                            terminal_payload_birth: parent - 2,
                            terminal_receipt_birth: parent - 1,
                            terminal_receipt_digest: [5; 32],
                            inode: 2,
                            inode_generation: 1,
                            logical_len: 4096,
                            semantic_generation: selected.semantic_generation,
                            semantic_digest: selected.digest,
                            signed_coverage_digest: [9; 32],
                            hold: hold..prepared,
                            landing: landing..hold,
                            prepared_metadata: prepared..returned,
                            scratch: scratch_at..scratch_at + 4 * 4096,
                            reclaimed_metadata: scratch_at..metadata_end,
                            returned: returned..scratch_at,
                            frontier,
                            projection,
                        };
                        if arm == 0 {
                            good = Some(bound_root(&ordinary, &binding));
                            expected = Some(binding.clone());
                        }
                        let mut binding = binding;
                        if arm == 1 {
                            binding.stream += 1;
                        }
                        if arm == 2 {
                            binding.projection[0] ^= 1;
                        }
                        let root = match arm {
                            3 => {
                                let mut bytes = vec![0; pool_root_wire::INGEST_RETIREMENT_BYTES];
                                bytes[..8].copy_from_slice(b"TFSICMP1");
                                bytes.extend_from_slice(&ordinary);
                                bytes
                            }
                            4 => ordinary.clone(),
                            _ => bound_root(&ordinary, &binding),
                        };
                        let mut receipt = pool.ingest_bind_receipt_for_test(&root, plan).unwrap();
                        if arm == 5 {
                            // V3 stores the placement generation after the
                            // magic, object key and topology epoch. The replay
                            // seal is independent of that generation.
                            receipt[48..56].copy_from_slice(&u64::MAX.to_le_bytes());
                        }
                        candidate = Some((binding, root.clone()));
                        (root, receipt)
                    },
                )
                .unwrap();
            let (candidate_binding, received_root) = candidate.unwrap();
            let before = image();
            if arm < 3 {
                assert!(matches!(
                    pool_root_wire::Root::decode(&received_root),
                    Err("selected Pool root requires verified ingest retirement")
                ));
            }
            if arm == 5 {
                let mut unreserved_plan = plan.clone();
                unreserved_plan[48..56].copy_from_slice(&u64::MAX.to_le_bytes());
                let result = inspect_exported_ingest_reclaim(
                    &disk, &locks, &candidate_binding, *blake3::hash(&received_root).as_bytes(),
                    &unreserved_plan, Some(staged.receipt),
                );
                assert!(result.unwrap_err().to_string().contains("exceeds the retained ceiling"));
                assert_eq!(before, image());
                continue;
            }
            let observed = tidefs_pool_import::with_exported_ingest_reclaim(
                &disk,
                &locks,
                pool_guid,
                None,
                |observed| {
                    Ok((
                        observed.root,
                        observed.receipt_digest,
                        observed.receipt_plan,
                    ))
                },
            )
            .unwrap();
            assert_eq!(observed.0, received_root);
            assert_eq!(observed.2, *plan);
            let good_digest = *blake3::hash(good.as_ref().unwrap()).as_bytes();
            let inspect = |binding, digest| {
                inspect_exported_ingest_reclaim(&disk, &locks, binding, digest, plan, None)
            };
            match arm {
                0 => assert_eq!(
                    inspect(expected.as_ref().unwrap(), good_digest).unwrap(),
                    VerifiedIngestReclaim {
                        span: IngestReclaimSpan::Settled,
                        invalid_receipt_copies: [false; 3],
                        root: selected,
                        receipt_digest: observed.1
                    }
                ),
                1 => assert!(inspect(expected.as_ref().unwrap(), good_digest)
                    .unwrap_err()
                    .to_string()
                    .contains("differs from the verified assignment")),
                2 => assert!(
                    inspect(&candidate_binding, *blake3::hash(&received_root).as_bytes())
                        .unwrap_err()
                        .to_string()
                        .contains("differs from the sealed inventory projection")
                ),
                3 => assert!(inspect(expected.as_ref().unwrap(), good_digest)
                    .unwrap_err()
                    .to_string()
                    .contains("bad Pool-root header")),
                4 => assert!(inspect(expected.as_ref().unwrap(), good_digest)
                    .unwrap_err()
                    .to_string()
                    .contains("lacks its ingest retirement record")),
                _ => unreachable!(),
            }
            if arm == 0 {
                // The native consumer test boots a byte-for-byte copy of this
                // successfully observed image, not a second fixture encoder.
                if let Some(path) = std::env::var_os("TIDEFS_TEST_TYPED_RECLAIM_IMAGE") {
                    let mut image = fs::OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(path)
                        .unwrap();
                    let copied = std::io::copy(
                        &mut fs::File::open(&disk).unwrap().take(64 << 20),
                        &mut image,
                    )
                    .unwrap();
                    assert_eq!(copied, 64 << 20);
                    image.sync_all().unwrap();
                }
                let fixture = fs::OpenOptions::new().read(true).write(true).open(&disk).unwrap();
                let predecessor = staged.span_predecessor;
                let mut settled = predecessor;
                for (offset, bytes) in &mut settled {
                    fixture.read_exact_at(bytes, *offset).unwrap();
                }
                for (position, &(offset, older)) in predecessor.iter().enumerate() {
                    for (bytes, state) in [
                        (older, IngestReclaimSpan::PredecessorMate {
                            descriptor_offset: expected.as_ref().unwrap().prepared_metadata.start,
                        }),
                        (older.map(|_| 0), IngestReclaimSpan::InvalidMate),
                    ] {
                        fixture.write_all_at(&bytes, offset).unwrap();
                        fixture.sync_all().unwrap();
                        let split_image = image();
                        let verified = inspect(expected.as_ref().unwrap(), good_digest).unwrap();
                        assert_eq!(verified, VerifiedIngestReclaim {
                            span: state, invalid_receipt_copies: [false; 3],
                            root: selected, receipt_digest: observed.1,
                        });
                        assert!(inspect(expected.as_ref().unwrap(), [0; 32]).unwrap_err()
                            .to_string().contains("does not bind the exact closing root and receipt"));
                        assert_eq!(image(), split_image);
                        fixture.write_all_at(&settled[position].1, offset).unwrap();
                    }
                }
                for (at, bytes) in predecessor {
                    fixture.write_all_at(&bytes, at).unwrap();
                }
                fixture.sync_all().unwrap();
                let held = image();
                assert!(inspect(expected.as_ref().unwrap(), good_digest).unwrap_err()
                    .to_string().contains("ingest reclaim requires a marked checkpoint"));
                assert_eq!(image(), held);
                for (at, bytes) in settled {
                    fixture.write_all_at(&bytes, at).unwrap();
                }
                fixture.sync_all().unwrap();
                let inspect_choice = |choice| {
                    inspect_exported_ingest_reclaim(
                        &disk, &locks, expected.as_ref().unwrap(), good_digest, plan, Some(choice),
                    )
                };
                let mut receipts = staged.receipt_predecessor;
                for (offset, bytes) in &mut receipts {
                    fixture.read_exact_at(bytes, *offset).unwrap();
                }
                assert_eq!(inspect_choice(staged.receipt).unwrap().invalid_receipt_copies, [false; 3]);
                for choice in [
                    IngestReclaimReceipt { generation: staged.receipt.generation + 1, ..staged.receipt },
                    IngestReclaimReceipt { birth: staged.receipt.birth + 1, ..staged.receipt },
                    IngestReclaimReceipt { digest: [0; 32], ..staged.receipt },
                ] {
                    assert!(inspect_choice(choice).unwrap_err().to_string()
                        .contains("differ from the independently expected choice"));
                }
                // Every subset of absent slots, including witness-only and
                // both normals without witness. No copy is reconstructed.
                for missing in 1_u8..8 {
                    let invalid = std::array::from_fn(|i| missing & (1 << i) != 0);
                    for ((at, bytes), invalid) in receipts.into_iter().zip(invalid) {
                        fixture.write_all_at(&if invalid { bytes.map(|_| 0) } else { bytes }, at).unwrap();
                    }
                    fixture.sync_all().unwrap();
                    let split_image = image();
                    assert!(inspect(expected.as_ref().unwrap(), good_digest).unwrap_err()
                        .to_string().contains("requires a settled nonempty receipt choice"));
                    if missing == 7 {
                        assert!(inspect_choice(staged.receipt).unwrap_err().to_string()
                            .contains("differ from the independently expected choice"));
                    } else {
                        assert_eq!(inspect_choice(staged.receipt).unwrap(), VerifiedIngestReclaim {
                            span: IngestReclaimSpan::Settled, invalid_receipt_copies: invalid,
                            root: selected, receipt_digest: observed.1,
                        });
                    }
                    assert_eq!(image(), split_image);
                }
                for (at, bytes) in receipts { fixture.write_all_at(&bytes, at).unwrap(); }
                for ((at, r0), (_, r1)) in staged.receipt_predecessor.into_iter().zip(receipts) {
                    fixture.write_all_at(&r0, at).unwrap();
                    fixture.sync_all().unwrap();
                    let contradictory = image();
                    assert!(inspect_choice(staged.receipt).unwrap_err().to_string()
                        .contains("differ from the independently expected choice"));
                    assert_eq!(image(), contradictory);
                    fixture.write_all_at(&r1, at).unwrap();
                }
                fixture.sync_all().unwrap();
                // The exact receipt planner envelope is part of the proof,
                // not any otherwise valid receipt for the same payload.
                let mut other_plan = plan.clone();
                other_plan[0] ^= 1;
                assert!(inspect_exported_ingest_reclaim(
                    &disk,
                    &locks,
                    expected.as_ref().unwrap(),
                    good_digest,
                    &other_plan,
                    None,
                )
                .unwrap_err()
                .to_string()
                .contains("does not bind the exact closing root and receipt"));
                let read = PoolRuntime::open_block_devices_read_only(
                    scratch.path(),
                    std::slice::from_ref(&disk),
                    "nativeqa",
                    Default::default(),
                    &StoreOptions::default(),
                );
                assert!(
                    matches!(read, Err(e) if e.to_string().contains("selected ingest reclaim requires guarded startup"))
                );
                let write = PoolRuntime::open_block_devices(
                    scratch.path(),
                    std::slice::from_ref(&disk),
                    "nativeqa",
                    Default::default(),
                    &StoreOptions::default(),
                );
                assert!(
                    matches!(write, Err(e) if e.to_string().contains("selected ingest reclaim requires guarded startup"))
                );
            }
            assert_eq!(
                before,
                image(),
                "observation or ordinary refusal changed the member"
            );
        }
    }
}
