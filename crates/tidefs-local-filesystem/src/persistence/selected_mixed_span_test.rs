// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::mixed_span_trial;
use crate::{LocalFileSystem, RecoveryPolicy};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use tidefs_local_object_store::{pool::{RawDependencyBirth, ReplacementCommitCredit, ReplacementReadCredit}, StoreOptions};
use tidefs_pool_runtime::{FilesystemReplacementOutcome, ROOT_DATASET_ID};

#[test]
fn signed_mixed_span_selection_cold_reopens_exact_root() {
    const UNIT: usize = 4096;
    const SPAN: usize = 32 * UNIT;
    for select in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member.img");
        let devices = [path.clone()];
        File::create(&path).unwrap().set_len(64 << 20).unwrap();
        let auth = RootAuthenticationKey::demo_key();
        let open = |policy| -> Result<LocalFileSystem> {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path(), &devices, "tidefs", Default::default(), StoreOptions::default(), auth, policy,
            )?;
            fs.stop_background_scheduler();
            Ok(fs)
        };
        let mut fs = open(RecoveryPolicy::default()).unwrap();
        let mut original = vec![0; SPAN];
        for (i, page) in original.chunks_exact_mut(UNIT).enumerate() { page.fill(i as u8 + 1); }
        fs.create_file("/data", 0o640).unwrap();
        fs.write_file("/data", 0, &original).unwrap();
        fs.sync_all().unwrap();
        fs.create_snapshot("before").unwrap();
        fs.sync_all().unwrap();
        let keyspace = fs.object_keyspace();
        let inode_id = fs.stat("/data").unwrap().inode_id;
        let runtime = &mut fs.store;
        let captured = runtime.capture_filesystem_root_replacement(ROOT_DATASET_ID).unwrap();
        let old = runtime.filesystem_replacement_source(&captured).unwrap();
        let (prior, _) = load_authenticated_runtime_manifest(runtime, ROOT_DATASET_ID, auth).unwrap();
        let (mut candidate, selected_root) = crate::recovery::load_canonical_committed_state(runtime, auth).unwrap();
        let before = &candidate.inodes[&inode_id];
        let reader = MountedContentReadAuthority::for_dataset(runtime.pool(), ROOT_DATASET_ID);
        let ContentLayout::Chunked(mapping) = reader.read_layout(inode_id, before).unwrap() else { panic!("expected one dense frame"); };
        assert_eq!(mapping.chunks.len(), 1);
        let mut retained = mapping.chunks[0].clone();
        retained.small_map_birth = Some(reader.small_map_birth(inode_id, &retained, true).unwrap());
        let retained_key = keyspace.content_chunk(inode_id, retained.data_version, 0);
        let retained_offset = runtime.pool().raw_primary_store().location_of(retained_key).unwrap().payload_offset;
        candidate.generation += 1;
        let next = std::sync::Arc::make_mut(&mut candidate.inodes).get_mut(&inode_id).unwrap();
        next.data_version += 1;
        let next = next.clone();
        candidate.dirty_inodes.insert(inode_id);
        candidate.dirty_content.insert(inode_id);
        let tx = next_mounted_commit_transaction_id(candidate.generation, &selected_root.summary()).unwrap();
        let leaf_key = keyspace.content_chunk(inode_id, next.data_version, 0);
        let pointer_key = keyspace.content(inode_id, next.data_version);
        let replacement = vec![0xd6; UNIT];
        let leaf = encode_content_chunk(&next, 0, &replacement, &ContentCompressionPolicy::off()).unwrap();
        let mut expected = original.clone();
        expected[UNIT..2 * UNIT].copy_from_slice(&replacement);
        let quoted = std::cell::Cell::new(0);
        let checkpoint = |pool: &Pool, birth, wire: &[u8]| -> Result<_> {
            let (_, map) = mixed_span_trial::encode_candidate(keyspace, &next, &retained, birth);
            let (key, rows) = mixed_span_trial::planned_rows(pool, keyspace, &next, wire, &map, &leaf, birth)?;
            let (prepared, mut entries) = stage_state_with_planned_content(pool, &candidate,
                TransactionIdentity::VacantRingSuccessor(tx), auth, Some(&prior), None, false,
                &[(inode_id, &rows)])?;
            entries.push((key, map));
            let root = encode_root_commit(&prepared.signed);
            let mut price = 96;
            for len in [leaf.len(), wire.len(), root.len()].into_iter().chain(entries.iter().map(|(_, b)| b.len())) {
                price += pool.data_object_append_cost(len as u64)?;
            }
            quoted.set(price);
            Ok((prepared.signed.generation, root, entries))
        };
        let pointer = |birth: RawDependencyBirth| mixed_span_trial::encode_candidate(keyspace, &next, &retained, birth).0;
        let full = ReplacementCommitCredit {
            read: ReplacementReadCredit { reads: 1024, bytes: 8 << 20 },
            writes: 1, write_bytes: 256 << 10, data_barriers: 1,
        };
        let mapping = (pointer_key, mixed_span_trial::POINTER_LEN);
        let frontier = runtime.pool().raw_member_next_records();
        assert!(matches!(runtime.stage_filesystem_replacement_with_mapping(
            &captured, (leaf_key, &leaf), mapping, &mut { full }, |birth| {
                let mut wire = pointer(birth);
                wire[8] ^= 1;
                wire
            }, checkpoint,
        ), Err(FileSystemError::CorruptState { reason: "mixed span digest disagrees with pointer" })));
        assert!(runtime.stage_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
            &mut ReplacementCommitCredit { data_barriers: 0, ..full }, pointer, checkpoint,
        ).unwrap().is_none());
        let price = quoted.get();
        assert!(price > leaf.len() as u64);
        let mut short = ReplacementCommitCredit { write_bytes: price - 1, ..full };
        assert!(runtime.stage_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
            &mut short, pointer, checkpoint,
        ).unwrap().is_none());
        assert_eq!((short.writes, short.write_bytes, short.data_barriers), (1, price - 1, 1));
        assert_eq!(runtime.pool().raw_member_next_records(), frontier);
        let mut funding = ReplacementCommitCredit { write_bytes: price, ..full };
        let staged = runtime.stage_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
            &mut funding, pointer, checkpoint,
        ).unwrap().expect("funded signed mixed prefix");
        assert_eq!((funding.writes, funding.write_bytes, funding.data_barriers), (0, 0, 0));
        assert_eq!(runtime.dataset_root(ROOT_DATASET_ID), Some(&old));
        assert_eq!(runtime.pool().raw_primary_store().location_of(leaf_key).unwrap().payload_len, leaf.len() as u64);
        let pointer_bytes = runtime.pool().get_with_current_receipt(DeviceIoClass::Data, pointer_key)
            .unwrap().unwrap().0;
        assert_eq!(pointer_bytes.len(), mixed_span_trial::POINTER_LEN);
        assert!(decode_content_layout(&pointer_bytes).is_err());
        let map_key = ObjectKey::from_bytes32(pointer_bytes[8..].try_into().unwrap());
        let map = runtime.pool().raw_primary_store().location_of(map_key).unwrap();
        let short = runtime.pool().raw_primary_store().location_of(leaf_key).unwrap();
        assert_eq!(runtime.pool().raw_primary_store().location_of(retained_key).unwrap().payload_offset,
            retained_offset);
        let selected = if select {
            let mut commit = ReplacementCommitCredit { writes: 8, write_bytes: 64 << 10, data_barriers: 2, ..full };
            assert_eq!(runtime.publish_filesystem_root_replacement_with_credit(
                &captured, &staged, &mut { full.read }, &mut commit,
            ).unwrap(), FilesystemReplacementOutcome::Selected);
            staged.reference()
        } else { old };
        eprintln!("mixed checkpoint: body={} prefix_quote={price} select={select}", leaf.len());
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);
        let mut reopened = open(RecoveryPolicy::ReadOnly).unwrap();
        assert_eq!(reopened.store.dataset_root(ROOT_DATASET_ID), Some(&selected));
        assert_eq!(reopened.read_file("/data").unwrap(), if select { &expected } else { &original }.as_slice());
        assert_eq!(reopened.extract_snapshot_file_from_open_pool("before", "/data").unwrap(), original);
        drop(reopened);
        if select {
            assert!(matches!(open(RecoveryPolicy::default()), Err(FileSystemError::CorruptState {
                reason: "mixed span trial requires read-only root dataset",
            })));
            let member = OpenOptions::new().read(true).write(true).open(&path).unwrap();
            let frame_header = crate::encoding::chunk_wire_len(0);
            for at in [map.payload_offset + 8, short.payload_offset + frame_header,
                retained_offset + frame_header + (2 * UNIT) as u64] {
                let mut saved = [0];
                member.read_exact_at(&mut saved, at).unwrap();
                member.write_all_at(&[saved[0] ^ 1], at).unwrap();
                member.sync_data().unwrap();
                assert!(open(RecoveryPolicy::ReadOnly).is_err());
                member.write_all_at(&saved, at).unwrap();
                member.sync_data().unwrap();
            }
            let restored = open(RecoveryPolicy::ReadOnly).unwrap();
            assert_eq!(restored.store.dataset_root(ROOT_DATASET_ID), Some(&selected));
            assert_eq!(restored.read_file("/data").unwrap(), expected);
        }
    }
}
