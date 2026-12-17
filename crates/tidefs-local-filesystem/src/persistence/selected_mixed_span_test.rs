// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::mixed_span_trial;
use crate::{LocalFileSystem, RecoveryPolicy};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use tidefs_local_object_store::{pool::{RawDependencyBirth, ReplacementCommitCredit, ReplacementDependencyReader, ReplacementReadCredit}, StoreOptions};
use tidefs_pool_runtime::{FilesystemReplacementOutcome, FilesystemRootReplacement, ROOT_DATASET_ID};

// The bounded fixture admits an inline authenticated manifest only. A
// paged envelope needs its page walk funded before it can share this path.
fn read_inline_predecessor(
    runtime: &PoolRuntime,
    captured: &FilesystemRootReplacement,
    auth: RootAuthenticationKey,
    credit: &mut ReplacementReadCredit,
) -> Result<Option<(RootCommitRecord, AuthenticatedPredecessor)>> {
    use crate::root_authentication_wire::{AUTHENTICATED_COMMIT_BYTES, MANIFEST_INLINE_BYTES};
    let Some(source) = runtime.filesystem_replacement_source(captured) else { return Ok(None); };
    let pool = runtime.pool();
    let mut reader = pool.replacement_dependency_reader(credit);
    let root_quote = pool.quote_raw_dependency_read(source.object_key, AUTHENTICATED_COMMIT_BYTES as u64)
        .filter(|quote| quote.payload_len() == AUTHENTICATED_COMMIT_BYTES as u64)
        .ok_or(FileSystemError::CorruptState { reason: "selected filesystem root has no exact raw pair" })?;
    let cost = root_quote.credit();
    let available = reader.remaining();
    if available.reads < cost.reads || available.bytes < cost.bytes { return Ok(None); }
    let (wire, receipt) = reader.read(&root_quote)?.ok_or(FileSystemError::CorruptState {
        reason: "could not verify the selected filesystem root",
    })?;
    let root = decode_root_commit(&wire)?;
    if receipt.payload_digest != source.digest || root.generation != source.semantic_generation {
        return Err(FileSystemError::CorruptState { reason: "selected filesystem root differs from its capture" });
    }
    validate_root_authentication_record(&root, auth)?;
    if manifest_requires_pages(root.manifest_entry_count) { return Ok(None); }
    let keys = FilesystemObjectKeyspace::new(source.dataset_id);
    let manifest_key = keys.transaction_manifest(root.transaction_id);
    let quote = pool.quote_raw_dependency_read(manifest_key, MANIFEST_INLINE_BYTES as u64)
        .ok_or(FileSystemError::CorruptState { reason: "selected filesystem manifest has no bounded raw pair" })?;
    let cost = quote.credit();
    let available = reader.remaining();
    if available.reads < cost.reads || available.bytes < cost.bytes { return Ok(None); }
    let (manifest, _) = reader.read(&quote)?.ok_or(FileSystemError::CorruptState {
        reason: "could not verify the selected filesystem manifest",
    })?;
    let mut manifest = Some(manifest);
    let (prior, _) = authenticate_runtime_manifest(&root, source.dataset_id, auth, |key| {
        // Never follow a page marker under an inline-only admission.
        if key != manifest_key {
            return Err(FileSystemError::CorruptState { reason: "unexpected page in inline manifest" });
        }
        Ok(manifest.take())
    })?;
    Ok(Some((root, prior)))
}


#[test]
fn signed_mixed_span_selection_cold_reopens_exact_root() {
    const UNIT: usize = 4096;
    const SPAN: usize = 32 * UNIT;
    let mut measured: Option<ReplacementCommitCredit> = None;
    for (select, occupied, split_under_claim) in [
        (false, None, true), (true, None, false), (true, None, false),
        (false, Some(true), false), (false, Some(false), false),
    ] {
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
        let unrelated = vec![0x5c; SPAN];
        fs.create_file("/other", 0o640).unwrap();
        fs.write_file("/other", 0, &unrelated).unwrap();
        fs.sync_all().unwrap();
        if select {
            // Reach the object quote with real empty files. Fabricated
            // snapshot rows would disagree with the canonical Pool catalog.
            loop {
                let state = &fs.filesystem.state;
                let quote_after_snapshot = state.inodes.len() + state.directories.len()
                    + state.extent_maps.lock().unwrap().len() + 3;
                if quote_after_snapshot == INLINE_DRAFT_OBJECTS { break; }
                assert!(quote_after_snapshot < INLINE_DRAFT_OBJECTS);
                fs.create_file(format!("/bound-{:02}", quote_after_snapshot), 0o640).unwrap();
            }
            fs.sync_all().unwrap();
        }
        fs.create_snapshot("before").unwrap();
        fs.sync_all().unwrap();
        let keyspace = fs.object_keyspace();
        let inode_id = fs.stat("/data").unwrap().inode_id;
        let other_id = fs.stat("/other").unwrap().inode_id;
        let runtime = &mut fs.store;
        let captured = runtime.capture_filesystem_root_replacement(ROOT_DATASET_ID).unwrap();
        let old = runtime.filesystem_replacement_source(&captured).unwrap();
        let initial_read = ReplacementReadCredit { reads: 1024, bytes: 8 << 20 };
        let mut envelope_read = initial_read;
        let (selected_root, prior) = read_inline_predecessor(runtime, &captured, auth, &mut envelope_read)
            .unwrap().expect("funded selected filesystem envelope");
        let envelope_cost = ReplacementReadCredit {
            reads: initial_read.reads - envelope_read.reads,
            bytes: initial_read.bytes - envelope_read.bytes,
        };
        let manifest_key = keyspace.transaction_manifest(selected_root.transaction_id);
        let frontier = runtime.pool().raw_member_next_records();
        for short in [
            ReplacementReadCredit { reads: envelope_cost.reads - 1, bytes: envelope_cost.bytes },
            ReplacementReadCredit { reads: envelope_cost.reads, bytes: envelope_cost.bytes - 1 },
        ] {
            let mut short = short;
            assert!(read_inline_predecessor(runtime, &captured, auth, &mut short).unwrap().is_none());
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
        }
        for key in [old.object_key, manifest_key] {
            let offset = runtime.pool().raw_primary_store().location_of(key).unwrap().payload_offset;
            let file = OpenOptions::new().read(true).write(true).open(&path).unwrap();
            let mut saved = [0];
            file.read_exact_at(&mut saved, offset).unwrap();
            file.write_all_at(&[saved[0] ^ 1], offset).unwrap();
            file.sync_data().unwrap();
            let result = read_inline_predecessor(runtime, &captured, auth, &mut { initial_read });
            file.write_all_at(&saved, offset).unwrap();
            file.sync_data().unwrap();
            assert!(result.is_err());
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
        }
        assert_eq!(runtime.dataset_root(ROOT_DATASET_ID), Some(&old));
        let mut candidate = fs.filesystem.state.clone();
        assert_eq!(candidate.generation, selected_root.generation);
        if select {
            assert_eq!(candidate.inodes.len() + candidate.directories.len()
                + candidate.extent_maps.lock().unwrap().len() + candidate.snapshots.len() + 2,
                INLINE_DRAFT_OBJECTS);
            candidate.inode_authority.advance_next_inode_id(INLINE_DRAFT_NEXT_INODE);
            assert_eq!(candidate.next_inode_id_raw(), INLINE_DRAFT_NEXT_INODE);
        }
        let other = candidate.inodes[&other_id].clone();
        let other_inode_key = candidate.committed_inode_keys[&other_id];
        let other_rows = prior.manifest.content_entries(&other, other_inode_key, keyspace).unwrap();
        assert_eq!(other_rows.len(), 2);
        assert_eq!(other_rows[1].role, TransactionManifestObjectRole::VersionedContentChunk);
        let before = candidate.inodes[&inode_id].clone();
        let inode_key = candidate.committed_inode_keys[&inode_id];
        let rows = prior.manifest.content_entries(&before, inode_key, keyspace).unwrap();
        let start = envelope_read;
        let ops_before = runtime.pool().stats().total_read_ops;
        let retained = mixed_span_trial::plan_dense_source(runtime.pool(), keyspace, &before, rows, &mut envelope_read)
            .unwrap().expect("funded signed dense source");
        assert_eq!(runtime.pool().stats().total_read_ops - ops_before, 4,
            "one layout pair and one receipt observation, without reading the data frame");
        let source_cost = ReplacementReadCredit {
            reads: start.reads - envelope_read.reads, bytes: start.bytes - envelope_read.bytes,
        };
        for mut short in [
            ReplacementReadCredit { reads: source_cost.reads - 1, bytes: source_cost.bytes },
            ReplacementReadCredit { reads: source_cost.reads, bytes: source_cost.bytes - 1 },
        ] {
            assert!(mixed_span_trial::plan_dense_source(runtime.pool(), keyspace, &before, rows, &mut short)
                .unwrap().is_none());
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
        }
        let mut wrong_rows = rows.to_vec();
        wrong_rows[1].checksum = checksum64(b"wrong signed frame checksum");
        assert!(mixed_span_trial::plan_dense_source(runtime.pool(), keyspace, &before, &wrong_rows, &mut { start })
            .is_err());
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
        let before_retained = std::cell::Cell::new(ReplacementReadCredit::default());
        let after_retained = std::cell::Cell::new(ReplacementReadCredit::default());
        let plan_checkpoint = |state: &FileSystemState, prior: Option<&AuthenticatedPredecessor>,
                               retained: &ContentChunkRef, pool: &Pool, birth, wire: &[u8],
                               reads: &mut ReplacementDependencyReader<'_>| -> Result<_> {
            let (_, map) = mixed_span_trial::encode_candidate(keyspace, &next, retained, birth);
            before_retained.set(reads.remaining());
            let rows = mixed_span_trial::planned_rows(pool, keyspace, &next, wire, &map, &leaf, birth, reads);
            after_retained.set(reads.remaining());
            let Some((key, rows)) = rows? else { return Ok(None); };
            let before = pool.stats().total_read_ops;
            let draft = stage_state_with_planned_content_inner(pool, state,
                TransactionIdentity::VacantRingSuccessor(tx), auth, prior, None, false,
                &[(inode_id, &rows)], true)?;
            assert_eq!(pool.stats().total_read_ops, before, "successor draft must not read old metadata in this fixture");
            let Some((prepared, mut entries)) = draft else { return Ok(None); };
            assert_eq!(prepared.signed.transaction_id, tx);
            let signed_rows = &prepared.manifest_rows.entries;
            let first = signed_rows.iter().position(|row| row.object_key == other_rows[0].object_key).unwrap();
            assert_eq!(&signed_rows[first..first + other_rows.len()], other_rows);
            assert_eq!(signed_rows[first + other_rows.len()].object_key, other_inode_key);
            assert!(entries.iter().all(|(key, _)| *key != other_inode_key
                && !other_rows.iter().any(|row| row.object_key == *key)));
            entries.push((key, map));
            let root = encode_root_commit(&prepared.signed);
            let mut price = 96;
            for len in [leaf.len(), wire.len(), root.len()].into_iter().chain(entries.iter().map(|(_, b)| b.len())) {
                price += pool.data_object_append_cost(len as u64)?;
            }
            quoted.set(price);
            Ok(Some((prepared.signed.generation, root, entries)))
        };
        let checkpoint = |pool: &Pool, birth, wire: &[u8], reads: &mut ReplacementDependencyReader<'_>| {
            plan_checkpoint(&candidate, Some(&prior), &retained, pool, birth, wire, reads)
        };
        let pointer = |birth: RawDependencyBirth| mixed_span_trial::encode_candidate(keyspace, &next, &retained, birth).0;
        let full = ReplacementCommitCredit {
            read: envelope_read,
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
        let subtract = |first: ReplacementReadCredit, last: ReplacementReadCredit| ReplacementReadCredit {
            reads: first.reads - last.reads, bytes: first.bytes - last.bytes,
        };
        let predecessor = subtract(full.read, before_retained.get());
        let retained_cost = subtract(before_retained.get(), after_retained.get());
        assert_eq!(retained_cost, runtime.pool().quote_raw_dependency_read(retained_key,
            crate::encoding::chunk_wire_len(SPAN as u64)).unwrap().credit());
        let exact = ReplacementCommitCredit {
            read: ReplacementReadCredit {
                reads: predecessor.reads + retained_cost.reads + 1,
                bytes: predecessor.bytes + retained_cost.bytes + price,
            },
            write_bytes: price,
            ..full
        };
        let no_write = |credit: &ReplacementCommitCredit| {
            assert_eq!((credit.writes, credit.write_bytes, credit.data_barriers), (1, price, 1));
        };
        for (reads, retained_read) in [
            (ReplacementReadCredit { reads: exact.read.reads - 2, bytes: exact.read.bytes }, false),
            (ReplacementReadCredit { reads: exact.read.reads, bytes: predecessor.bytes + retained_cost.bytes - 1 }, false),
            (ReplacementReadCredit { reads: exact.read.reads - 1, bytes: exact.read.bytes }, true),
            (ReplacementReadCredit { reads: exact.read.reads, bytes: exact.read.bytes - 1 }, true),
        ] {
            let mut short = ReplacementCommitCredit { read: reads, ..exact };
            assert!(runtime.stage_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
                &mut short, pointer, checkpoint,
            ).unwrap().is_none());
            assert_eq!(subtract(before_retained.get(), after_retained.get()),
                if retained_read { retained_cost } else { ReplacementReadCredit::default() });
            no_write(&short);
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
        }

        let member = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let at = retained_offset + crate::encoding::chunk_wire_len(0) + (2 * UNIT) as u64;
        let mut saved = [0];
        member.read_exact_at(&mut saved, at).unwrap();
        member.write_all_at(&[saved[0] ^ 1], at).unwrap();
        member.sync_data().unwrap();
        // Planning may observe a valid receipt for a damaged body. It
        // must not read the body or let the observation stand in for it.
        let plan_with_damage = mixed_span_trial::plan_dense_source(
            runtime.pool(), keyspace, &before, rows, &mut { source_cost },
        );
        let mut damaged = exact;
        let outcome = runtime.stage_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
            &mut damaged, pointer, checkpoint);
        member.write_all_at(&saved, at).unwrap();
        member.sync_data().unwrap();
        drop(member);
        assert_eq!(plan_with_damage.unwrap(), Some(retained.clone()));
        assert!(outcome.is_err(), "damaged retained frame did not fail verification");
        assert_eq!(subtract(before_retained.get(), after_retained.get()), retained_cost);
        no_write(&damaged);
        let mut changed_source = retained.clone();
        changed_source.small_map_birth.as_mut().unwrap().digest[0] ^= 1;
        let mut changed = exact;
        assert!(matches!(runtime.stage_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
            &mut changed, |birth| mixed_span_trial::encode_candidate(keyspace, &next, &changed_source, birth).0,
            |pool, birth, wire, reads| plan_checkpoint(&candidate, Some(&prior), &changed_source, pool, birth, wire, reads),
        ), Err(FileSystemError::CorruptState { reason: "mixed frame receipt or digest changed" })));
        no_write(&changed);
        assert_eq!(runtime.pool().raw_member_next_records(), frontier);
        assert_eq!(runtime.dataset_root(ROOT_DATASET_ID), Some(&old));
        for key in [leaf_key, pointer_key] {
            assert!(runtime.pool().raw_primary_store().location_of(key).is_none());
        }
        eprintln!("mixed read admission: filesystem envelope={envelope_cost:?} dense source={source_cost:?} Pool predecessor={predecessor:?} retained={retained_cost:?} prefix={:?}", exact.read);
        let mut short = ReplacementCommitCredit { write_bytes: price - 1, ..full };
        assert!(runtime.stage_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
            &mut short, pointer, checkpoint,
        ).unwrap().is_none());
        assert_eq!((short.writes, short.write_bytes, short.data_barriers), (1, price - 1, 1));
        assert_eq!(runtime.pool().raw_member_next_records(), frontier);
        let mut dirty_other = candidate.clone();
        dirty_other.dirty_content.insert(other_id);
        let mut changed_other = candidate.clone();
        std::sync::Arc::make_mut(&mut changed_other.inodes).get_mut(&other_id).unwrap().metadata_version += 1;
        for (state, trusted_prior) in [
            (&dirty_other, Some(&prior)),
            (&changed_other, Some(&prior)),
            (&candidate, None),
        ] {
            let mut denied = exact;
            quoted.set(0);
            assert!(runtime.stage_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
                &mut denied, pointer,
                |pool, birth, wire, reads| plan_checkpoint(state, trusted_prior, &retained, pool, birth, wire, reads),
            ).unwrap().is_none());
            no_write(&denied);
            assert_eq!(quoted.get(), 0);
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
            assert_eq!(runtime.dataset_root(ROOT_DATASET_ID), Some(&old));
            assert!(runtime.pool().raw_primary_store().location_of(leaf_key).is_none());
        }
        eprintln!("mixed signed-only draft: dirty, changed inode and missing predecessor refused without fallback");
        if select {
            let mut over = candidate.clone();
            let mut snapshot = over.snapshots[b"before".as_slice()].clone();
            snapshot.name = b"one-too-many".to_vec();
            over.snapshots.insert(snapshot.name.clone(), snapshot);
            let mut sparse_high = candidate.clone();
            sparse_high.inode_authority.advance_next_inode_id(INLINE_DRAFT_NEXT_INODE + 1);
            let mut oversized = candidate.clone();
            oversized.snapshots.get_mut(b"before".as_slice()).unwrap().hold_tag = Some("x".repeat(257));
            let mut over_map = candidate.clone();
            let mut maps = over_map.extent_maps.lock().unwrap().clone();
            let mut map = tidefs_extent_map::ExtentMap::new();
            for i in 0..33 { map.allocate(i * 8192, 4096).unwrap(); }
            assert!(maps.insert(other_id, map).is_some());
            over_map.extent_maps = std::sync::Arc::new(std::sync::Mutex::new(maps));
            let held = candidate.extent_maps.clone();
            for (label, state) in [("object count", &over), ("inode bitmap", &sparse_high),
                ("snapshot bytes", &oversized), ("extent map", &over_map), ("map lock", &candidate)] {
                let _guard = (label == "map lock").then(|| held.lock().unwrap());
                let mut denied = exact;
                quoted.set(0);
                assert!(runtime.stage_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
                    &mut denied, pointer,
                    |pool, birth, wire, reads| plan_checkpoint(state, Some(&prior), &retained, pool, birth, wire, reads),
                ).unwrap().is_none(), "oversized draft: {label}");
                no_write(&denied);
                assert_eq!(quoted.get(), 0);
                assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                assert_eq!(runtime.dataset_root(ROOT_DATASET_ID), Some(&old));
            }
            eprintln!("mixed draft preflight: one over the object/bitmap caps, oversized snapshot or map, and busy map lock refused");
        }
        if let Some(receipted) = occupied {
            let key = keyspace.transaction_manifest(tx);
            let occupied = b"unfinished successor";
            let pool = runtime.pool_mut();
            if receipted {
                pool.put(DeviceIoClass::Metadata, key, occupied).unwrap();
            } else {
                pool.raw_primary_store_mut().put(key, occupied).unwrap();
            }
            pool.sync_all().unwrap();
            let frontier = pool.raw_member_next_records();
            let location = pool.raw_primary_store().location_of(key).unwrap();
            let capture = runtime.capture_filesystem_root_replacement(ROOT_DATASET_ID).unwrap();
            assert_eq!(runtime.filesystem_replacement_source(&capture), Some(old));
            quoted.set(0);
            let mut denied = exact;
            assert!(runtime.stage_filesystem_replacement_with_mapping(&capture, (leaf_key, &leaf), mapping,
                &mut denied, pointer, checkpoint,
            ).unwrap().is_none());
            assert_eq!(quoted.get(), 0, "must not prepare a different transaction identity");
            no_write(&denied);
            let pool = runtime.pool();
            assert_eq!(pool.raw_member_next_records(), frontier);
            assert_eq!(pool.raw_primary_store().location_of(key), Some(location));
            assert!(pool.raw_primary_store().location_of(keyspace.transaction_manifest(tx + FILESYSTEM_ROOT_SLOT_COUNT)).is_none());
            assert!(pool.raw_primary_store().location_of(leaf_key).is_none());
            assert_eq!(runtime.dataset_root(ROOT_DATASET_ID), Some(&old));
            eprintln!("mixed vacancy: receipted={receipted} refused without retry or frontier change");
            fs.recovery_policy = RecoveryPolicy::ReadOnly;
            drop(fs);
            let mut reopened = open(RecoveryPolicy::ReadOnly).unwrap();
            assert_eq!(reopened.store.dataset_root(ROOT_DATASET_ID), Some(&old));
            assert_eq!(reopened.read_file("/data").unwrap(), original);
            assert_eq!(reopened.extract_snapshot_file_from_open_pool("before", "/data").unwrap(), original);
            assert_eq!(reopened.read_file("/other").unwrap(), unrelated);
            assert_eq!(reopened.extract_snapshot_file_from_open_pool("before", "/other").unwrap(), unrelated);
            continue;
        }
        let mut funding = exact;
        funding.read.reads += envelope_cost.reads + source_cost.reads;
        funding.read.bytes += envelope_cost.bytes + source_cost.bytes;
        let combined = funding.read;
        let (funded_root, funded_prior) = read_inline_predecessor(runtime, &captured, auth, &mut funding.read)
            .unwrap().expect("exact combined envelope funding");
        assert_eq!(funded_root.summary(), selected_root.summary());
        let funded_rows = funded_prior.manifest.content_entries(&before, inode_key, keyspace).unwrap();
        let funded_source = mixed_span_trial::plan_dense_source(runtime.pool(), keyspace, &before, funded_rows, &mut funding.read)
            .unwrap().expect("exact combined dense-source funding");
        assert_eq!(funded_source, retained);
        assert_eq!(funding, exact);
        let funded_pointer = |birth| mixed_span_trial::encode_candidate(keyspace, &next, &funded_source, birth).0;
        let funded_checkpoint = |pool: &Pool, birth, wire: &[u8], reads: &mut ReplacementDependencyReader<'_>| {
            plan_checkpoint(&candidate, Some(&funded_prior), &funded_source, pool, birth, wire, reads)
        };
        let offer = measured.unwrap_or(ReplacementCommitCredit {
            read: ReplacementReadCredit { reads: 128, bytes: 1 << 20 },
            writes: 5, write_bytes: 256 << 10, data_barriers: 3,
        });
        // Leave only a fractional selector allowance above a real claim.
        let stage_prefix = price - 96; // the selector overwrites the stop header
        let free = runtime.pool().raw_data_append_credit().unwrap().unwrap();
        let root_price = runtime.canonical_root_append_cost();
        let hold = free - stage_prefix - root_price / 2;
        let mut claim = runtime.payload_claim();
        claim.replace(runtime, hold, hold).unwrap();
        let mut denied = offer;
        assert!(runtime.select_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
            &mut denied, funded_pointer, funded_checkpoint).unwrap().is_none());
        assert_eq!(claim.reserved_bytes(), hold);
        assert_eq!((denied.writes, denied.write_bytes, denied.data_barriers), (offer.writes, offer.write_bytes, offer.data_barriers));
        assert_eq!(runtime.pool().raw_member_next_records(), frontier);
        let selected = if select {
            drop(claim);
            let mut denied = exact;
            assert!(runtime.select_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
                &mut denied, funded_pointer, funded_checkpoint).unwrap().is_none());
            no_write(&denied);
            if measured.is_some() {
                for short in [
                    ReplacementCommitCredit { writes: offer.writes - 1, ..offer },
                    ReplacementCommitCredit { write_bytes: offer.write_bytes - 1, ..offer },
                    ReplacementCommitCredit { data_barriers: offer.data_barriers - 1, ..offer },
                    ReplacementCommitCredit { read: ReplacementReadCredit { reads: offer.read.reads - 1, ..offer.read }, ..offer },
                    ReplacementCommitCredit { read: ReplacementReadCredit { bytes: offer.read.bytes - 1, ..offer.read }, ..offer },
                ] {
                    let mut denied = short;
                    assert!(runtime.select_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
                        &mut denied, funded_pointer, funded_checkpoint).unwrap().is_none());
                    assert_eq!((denied.writes, denied.write_bytes, denied.data_barriers), (short.writes, short.write_bytes, short.data_barriers));
                    assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                }
            }
            assert_eq!(runtime.dataset_root(ROOT_DATASET_ID), Some(&old));
            assert!(runtime.pool().raw_primary_store().location_of(leaf_key).is_none());
            let mut funded = offer;
            let selected = runtime.select_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
                &mut funded, funded_pointer, funded_checkpoint).unwrap().expect("funded selection");
            let consumed = ReplacementCommitCredit { read: subtract(offer.read, funded.read),
                writes: offer.writes - funded.writes, write_bytes: offer.write_bytes - funded.write_bytes,
                data_barriers: offer.data_barriers - funded.data_barriers };
            if let Some(exact_selection) = measured {
                assert_eq!(consumed, exact_selection);
                assert_eq!(funded, ReplacementCommitCredit::default());
            }
            measured = Some(consumed);
            eprintln!("mixed funded selection: held={hold} staging={price} canonical={root_price} consumed={consumed:?}");
            assert_eq!(runtime.dataset_root(ROOT_DATASET_ID), Some(&selected));
            selected
        } else {
            let staged = runtime.stage_filesystem_replacement_with_mapping(&captured, (leaf_key, &leaf), mapping,
                &mut funding, funded_pointer, funded_checkpoint,
            ).unwrap().expect("funded signed mixed prefix");
            assert_eq!(funding, ReplacementCommitCredit::default());
            assert!(split_under_claim);
            let after_prefix = runtime.pool().raw_member_next_records();
            assert_ne!(after_prefix, frontier);
            let mut read = runtime.quote_filesystem_replacement_read(&captured, &staged).unwrap();
            let mut commit = offer;
            assert_eq!(runtime.publish_filesystem_root_replacement_with_credit(
                &captured, &staged, &mut read, &mut commit,
            ).unwrap(), FilesystemReplacementOutcome::CommitNotAdmitted);
            assert_eq!(commit, offer);
            assert_eq!(runtime.pool().raw_member_next_records(), after_prefix);
            assert_eq!(claim.reserved_bytes(), hold);
            drop(claim);
            eprintln!("mixed funded selection: split control sealed under the same held space but could not select");
            assert_eq!(runtime.dataset_root(ROOT_DATASET_ID), Some(&old));
            eprintln!("mixed envelope and stage: quoted={combined:?}");
            old
        };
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
        eprintln!("mixed checkpoint: body={} prefix_quote={price} select={select}", leaf.len());
        if select {
            eprintln!("mixed draft preflight: exact {} metadata-object quote and next-inode {} selected",
                INLINE_DRAFT_OBJECTS, INLINE_DRAFT_NEXT_INODE);
        }
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);
        let mut reopened = open(RecoveryPolicy::ReadOnly).unwrap();
        assert_eq!(reopened.store.dataset_root(ROOT_DATASET_ID), Some(&selected));
        assert_eq!(reopened.read_file("/data").unwrap(), if select { &expected } else { &original }.as_slice());
        assert_eq!(reopened.extract_snapshot_file_from_open_pool("before", "/data").unwrap(), original);
        assert_eq!(reopened.read_file("/other").unwrap(), unrelated);
        assert_eq!(reopened.extract_snapshot_file_from_open_pool("before", "/other").unwrap(), unrelated);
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

#[test]
fn mixed_span_last_use_keeps_the_snapshot_dependency() {
    for release in [false, true] {
        check_last_use(release, Maintenance::None);
    }
}

#[test]
fn mixed_span_idle_drain_respects_snapshot_protection() {
    for release in [false, true] {
        check_last_use(release, Maintenance::Drain);
    }
}

#[test]
fn mixed_span_checkpoint_restores_append_window_under_fixture_pressure() {
    for release in [false, true] {
        check_last_use(release, Maintenance::DrainAndCheckpoint);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Maintenance {
    None,
    Drain,
    DrainAndCheckpoint,
}

fn check_last_use(release: bool, maintenance: Maintenance) {
    let drain = maintenance != Maintenance::None;
    const UNIT: usize = 4096;
    const SPAN: usize = 32 * UNIT;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member.img");
    let devices = [path];
    File::create(&devices[0]).unwrap().set_len(64 << 20).unwrap();
    let auth = RootAuthenticationKey::demo_key();
    let open = |policy| -> LocalFileSystem {
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            dir.path(), &devices, "tidefs", Default::default(), StoreOptions::default(), auth, policy,
        ).unwrap();
        fs.stop_background_scheduler();
        fs
    };
    let mut fs = open(RecoveryPolicy::default());
    let mut expected = vec![0; SPAN];
    for (i, page) in expected.chunks_exact_mut(UNIT).enumerate() {
        page.fill(i as u8 + 1);
    }
    let original = expected.clone();
    fs.create_file("/data", 0o640).unwrap();
    fs.write_file("/data", 0, &original).unwrap();
    fs.sync_all().unwrap();
    fs.create_snapshot("before").unwrap();
    let keys = fs.object_keyspace();
    let inode = fs.stat("/data").unwrap().inode_id;
    let before = fs.stat("/data").unwrap();
    let base = keys.content_chunk(inode, before.data_version, 0);
    let credit = ReplacementCommitCredit {
        read: ReplacementReadCredit { reads: 1024, bytes: 8 << 20 },
        writes: 1, write_bytes: 256 << 10, data_barriers: 1,
    };
    let mut leaves = Vec::new();
    let mut maps = Vec::new();
    let mut locations = vec![(base, fs.store.pool().raw_primary_store().location_of(base).unwrap())];
    let mut at_snapshot = Vec::new();
    let mut map_sizes = Vec::new();
    for (turn, unit) in [5, 1, 5].into_iter().enumerate() {
        let runtime = &mut fs.store;
        let captured = runtime.capture_filesystem_root_replacement(ROOT_DATASET_ID).unwrap();
        let mut funding = credit;
        let (root, prior) = read_inline_predecessor(runtime, &captured, auth, &mut funding.read)
            .unwrap().expect("funded predecessor of repeated edit");
        let mut candidate = fs.filesystem.state.clone();
        let old = &candidate.inodes[&inode];
        let inode_key = candidate.committed_inode_keys[&inode];
        let rows = prior.manifest.content_entries(old, inode_key, keys).unwrap();
        let span = if turn == 0 {
            let row = mixed_span_trial::plan_dense_source(runtime.pool(), keys, old, rows, &mut funding.read)
                .unwrap().expect("funded first dense source");
            mixed_span_trial::Span::dense(row)
        } else {
            mixed_span_trial::selected_for_trial(runtime.pool(), keys, old, rows, &mut funding.read).unwrap()
        };
        let prior_data = span.dependencies(keys, inode).collect::<BTreeSet<_>>();
        let before_edit = old.clone();
        candidate.generation += 1;
        let next = std::sync::Arc::make_mut(&mut candidate.inodes).get_mut(&inode).unwrap();
        next.data_version += 1;
        let next = next.clone();
        candidate.dirty_inodes.insert(inode);
        candidate.dirty_content.insert(inode);
        let tx = next_mounted_commit_transaction_id(candidate.generation, &root.summary()).unwrap();
        let leaf_key = keys.content_chunk(inode, next.data_version, 0);
        let pointer_key = keys.content(inode, next.data_version);
        let part = vec![0xb0 + turn as u8; UNIT];
        use crate::content::ContentOverlayPatch;
        let patch = ContentOverlayPatch { offset: (unit * UNIT) as u64, bytes: &part };
        let frontier = runtime.pool().raw_member_next_records();
        let predecessor = runtime.filesystem_replacement_source(&captured).unwrap();
        let before_reads = runtime.pool().stats().total_read_ops;
        for refused in [
            ContentOverlayPatch { offset: patch.offset + 1, ..patch },
            ContentOverlayPatch { bytes: &part[..UNIT - 1], ..patch },
            ContentOverlayPatch { offset: SPAN as u64, ..patch },
        ] {
            assert!(span.plan_patch(&before_edit, &next, &[refused]).is_none());
        }
        assert!(span.plan_patch(&before_edit, &next, &[patch, patch]).is_none());
        let plan = span.plan_patch(&before_edit, &next, &[patch]).expect("one aligned full-unit patch");
        let removed = plan.removed_from_live(keys);
        assert_eq!(removed, (turn == 2).then(|| leaves[0]));
        assert_eq!(runtime.pool().stats().total_read_ops, before_reads);
        assert_eq!(runtime.pool().raw_member_next_records(), frontier);
        let body = plan.leaf().unwrap();
        let edit = |birth| plan.encode(keys, birth);
        let mut prepared = None;
        let mut staged_map = None;
        funding.writes = 5;
        funding.data_barriers = 3;
        let mut checkpoint = |pool: &Pool, birth, pointer: &[u8], reads: &mut ReplacementDependencyReader<'_>| -> Result<_> {
            let (_, map) = edit(birth);
            let Some((map_key, rows)) = mixed_span_trial::planned_rows(pool, keys, &next, pointer, &map, &body, birth, reads)? else { return Ok(None); };
            let mut next_data = rows[2..].iter().map(|row| row.object_key).collect::<BTreeSet<_>>();
            assert_eq!(next_data.len(), rows.len() - 2);
            let gone = prior_data.difference(&next_data).copied().collect::<Vec<_>>();
            assert_eq!(gone, removed.into_iter().collect::<Vec<_>>());
            assert!(next_data.remove(&leaf_key));
            assert!(next_data.contains(&base));
            // The new page at unit 1 comes first, before the retained
            // short page at unit 5. Membership and order are separate.
            let expected_frames = match turn {
                0 => vec![base, leaf_key],
                1 => vec![base, leaf_key, leaves[0]],
                2 => vec![base, leaves[1], leaf_key],
                _ => unreachable!(),
            };
            assert_eq!(rows[2..].iter().map(|row| row.object_key).collect::<Vec<_>>(), expected_frames);
            let Some((draft, mut entries)) = stage_state_with_planned_content_inner(pool, &candidate,
                TransactionIdentity::VacantRingSuccessor(tx), auth, Some(&prior), None, false,
                &[(inode, &rows)], true)? else { return Ok(None); };
            let root = encode_root_commit(&draft.signed);
            let generation = draft.signed.generation;
            staged_map = Some((map_key, map.len()));
            entries.push((map_key, map));
            prepared = Some(draft);
            Ok(Some((generation, root, entries)))
        };
        if turn == 1 {
            let location = runtime.pool().raw_primary_store().location_of(base).unwrap();
            let at = location.payload_offset + crate::encoding::chunk_wire_len(0) + (2 * UNIT) as u64;
            let member = OpenOptions::new().read(true).write(true).open(&devices[0]).unwrap();
            let mut saved = [0];
            member.read_exact_at(&mut saved, at).unwrap();
            member.write_all_at(&[saved[0] ^ 1], at).unwrap();
            member.sync_data().unwrap();
            let mut damaged = funding;
            let rejected = runtime.select_filesystem_replacement_with_mapping(
                &captured, (leaf_key, &body), (pointer_key, mixed_span_trial::POINTER_LEN), &mut damaged,
                |birth| edit(birth).0, &mut checkpoint,
            );
            member.write_all_at(&saved, at).unwrap();
            member.sync_data().unwrap();
            assert!(matches!(rejected, Err(FileSystemError::Store(tidefs_local_object_store::StoreError::ChecksumMismatch { offset, .. }))
                if offset == location.payload_offset), "expected damaged retained payload, got {rejected:?}");
            assert_eq!((damaged.writes, damaged.write_bytes, damaged.data_barriers),
                (funding.writes, funding.write_bytes, funding.data_barriers));
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
            assert_eq!(runtime.dataset_root(ROOT_DATASET_ID), Some(&predecessor));
            eprintln!("mixed patch: surviving-frame damage refused before append");
        }
        let selected = runtime.select_filesystem_replacement_with_mapping(
            &captured, (leaf_key, &body), (pointer_key, mixed_span_trial::POINTER_LEN), &mut funding,
            |birth| edit(birth).0, &mut checkpoint,
        ).unwrap().expect("funded span edit and selection");
        assert_eq!(runtime.dataset_root(ROOT_DATASET_ID), Some(&selected));
        if turn == 2 {
            eprintln!("mixed patch: full-unit overwrite dropped one live frame without rereading it in planning");
        }
        let (map, size) = staged_map.unwrap();
        maps.push(map);
        map_sizes.push(size);
        let retained = runtime.pool().raw_primary_store();
        for (key, location) in &locations {
            assert_eq!(retained.location_of(*key).as_ref(), Some(location));
        }
        let leaf = retained.location_of(leaf_key).unwrap();
        assert_eq!(leaf.payload_len, (UNIT + 44) as u64);
        locations.push((leaf_key, leaf));
        let draft = prepared.unwrap();
        candidate.record_sealed_metadata_writes(keys, draft.signed.transaction_id, &draft.writes.inodes,
            &draft.writes.directories, &draft.writes.extent_maps);
        candidate.dirty_inodes.clear();
        candidate.dirty_content.clear();
        candidate.dirty_dirs.clear();
        candidate.dirty_extent_maps.clear();
        // Install only in this held test owner, after successful selection.
        // A writable reopen of the experimental map remains forbidden.
        fs.filesystem.state = candidate;
        expected[unit * UNIT..(unit + 1) * UNIT].copy_from_slice(&part);
        leaves.push(leaf_key);
        if turn == 0 {
            fs.create_snapshot("first").unwrap();
            at_snapshot = expected.clone();
        }
    }
    assert_eq!(map_sizes, [380, 508, 508]);
    if release {
        // Run the existing snapshot deletion in the same held test owner.
        // It must not retire the dense source or either live short frame.
        fs.delete_snapshot("first").unwrap();
    }
    if drain {
        assert_eq!(fs.mounted_mutation_quiescence_failure(), None);
        fs.enable_idle_reclaim();
        let before = fs.store.pool().raw_data_append_credit().unwrap().unwrap();
        let mut completed = 0;
        let mut checkpoint = 0;
        for _ in 0..16 {
            let progress = fs.idle_reclaim_slice(16, 128, std::time::Duration::from_secs(1)).unwrap();
            completed += progress.entries_drained;
            checkpoint += progress.checkpoint_bytes;
        }
        let after = fs.store.pool().raw_data_append_credit().unwrap().unwrap();
        assert_eq!(checkpoint, 0);
        if release {
            assert!(completed >= 2 && after < before);
        } else {
            assert_eq!(completed, 0);
            assert_eq!(after, before);
        }
        let pool = fs.store.pool();
        for key in [leaves[0], maps[0]] {
            assert_eq!(pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap().is_none(), release);
            assert_eq!(pool.raw_primary_store().location_of(key).is_none(), release);
        }
        eprintln!("mixed-span idle drain: release={release} completed={completed} checkpoint={checkpoint} credit={before}->{after}");
    }
    let probe = (maintenance == Maintenance::DrainAndCheckpoint)
        .then(|| spend_checkpoint_window(&mut fs, release));
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    let mut fs = open(RecoveryPolicy::ReadOnly);
    if let Some((key, body)) = probe {
        let (stored, _) = fs.store.pool().get_with_current_receipt(DeviceIoClass::Data, key).unwrap().unwrap();
        assert_eq!(stored, body);
    }
    assert_eq!(fs.read_file("/data").unwrap(), expected);
    assert_eq!(fs.extract_snapshot_file_from_open_pool("before", "/data").unwrap(), original);
    if release {
        assert!(matches!(fs.extract_snapshot_file_from_open_pool("first", "/data"),
            Err(FileSystemError::SnapshotNotFound { .. })));
    } else {
        assert_eq!(fs.extract_snapshot_file_from_open_pool("first", "/data").unwrap(), at_snapshot);
    }
    let live = fs.selected_committed_root_summary().unwrap();
    let snapshots = crate::recovery::snapshot_retained_roots(&fs.filesystem.state);
    assert_eq!(snapshots.len(), if release { 1 } else { 2 });
    let mut evidence = crate::recovery::ReclaimEntryEvidence::default();
    let mut protect = |roots: &[CommittedRootSummary]| {
        crate::recovery::collect_canonical_reclaim_keys(fs.store.pool(), keys, roots, auth, &mut evidence, 128)
            .unwrap().expect("bounded checked graph")
    };
    let live_only = protect(std::slice::from_ref(&live));
    assert!(live_only.contains(&base));
    assert!(!live_only.contains(&leaves[0]));
    assert!(live_only.contains(&leaves[1]));
    assert!(live_only.contains(&leaves[2]));
    assert!(!live_only.contains(&maps[0]));
    assert!(!live_only.contains(&maps[1]));
    assert!(live_only.contains(&maps[2]));
    let mut all = snapshots;
    all.push(live);
    let with_snapshots = protect(&all);
    assert!(with_snapshots.contains(&base));
    assert_eq!(with_snapshots.contains(&leaves[0]), !release);
    assert!(with_snapshots.contains(&leaves[1]));
    assert!(with_snapshots.contains(&leaves[2]));
    assert_eq!(with_snapshots.contains(&maps[0]), !release);
    assert!(!with_snapshots.contains(&maps[1]));
    assert!(with_snapshots.contains(&maps[2]));
    let queue = fs.filesystem.reclaim_queue.lock().unwrap();
    let nominated = |key: ObjectKey| {
        queue.get(&crate::ReclaimObjectKey(*key.as_bytes())).is_some_and(|entry|
            entry.family == crate::ReclaimQueueFamily::Extent && entry.delta < 0)
    };
    assert_eq!(nominated(leaves[0]), release && !drain);
    assert_eq!(nominated(maps[0]), release && !drain);
    for key in [base, leaves[1], leaves[2], maps[2]] {
        assert!(!nominated(key));
    }
    let retired = fs.store.pool().raw_primary_store().location_of(leaves[0]).is_none();
    assert_eq!(retired, drain && release);
    eprintln!("mixed last use: maps={map_sizes:?} snapshot_released={release} first_leaf_protected={} first_leaf_nominated={} first_leaf_absent={retired}", !release, release && !drain);
}

// Add and retire only test-owned Data objects. This makes turnover
// measurable without claiming that the 4 KiB frame alone supplied the space.
fn spend_checkpoint_window(fs: &mut LocalFileSystem, release: bool) -> (ObjectKey, Vec<u8>) {
    const FLOOR: u64 = 512 << 10;
    const FILL: usize = 3 << 20;
    let mut discarded = Vec::new();
    let mut ranges = Vec::new();
    let filler = vec![0x4a; FILL];
    let pool = fs.store.pool_mut();
    let credit = |pool: &Pool| pool.raw_data_append_credit().unwrap().unwrap();
    let overhead = pool.data_object_append_cost(0).unwrap();
    for i in 0..24_u64 {
        let available = credit(pool);
        if available <= FLOOR + overhead { break; }
        let len = (available - FLOOR - overhead).min(FILL as u64) as usize;
        let key = ObjectKey::from_name([b"mixed-span-drain-pressure/".as_slice(), &i.to_le_bytes()].concat());
        pool.put_with_receipt(DeviceIoClass::Data, key, &filler[..len]).unwrap();
        let location = pool.raw_primary_store().location_of(key).unwrap();
        ranges.push(location.payload_offset..location.payload_offset + location.payload_len);
        discarded.push(key);
    }
    assert!(credit(pool) <= FLOOR + overhead);
    pool.sync_all().unwrap();
    assert!(!discarded.is_empty());
    // These keys are private to the pressure fixture and were never linked
    // from a filesystem, retained snapshot, or another dataset.
    for batch in discarded.chunks(8) {
        assert_eq!(pool.try_delete_unreachable_raw_batch(batch, |_| true).unwrap(), batch);
    }
    pool.sync_all().unwrap();
    assert!(pool.has_raw_online_checkpoint_work());
    let before = credit(pool);
    let key = ObjectKey::from_name(b"mixed-span-drain-fresh-probe");
    let body = vec![0xe7; 1 << 20];
    let price = pool.data_object_append_cost(body.len() as u64).unwrap();
    assert!(before < price);
    let frontier = pool.raw_member_next_records();
    assert!(matches!(pool.put_prepublication_data_batch(&[(key, body.clone())]), Err(StoreError::NoSpace)));
    assert_eq!(pool.raw_member_next_records(), frontier);
    assert!(pool.raw_primary_store().location_of(key).is_none());

    let mut checkpoint = 0;
    for _ in 0..16 {
        let slice = fs.idle_reclaim_slice(16, 128, std::time::Duration::from_secs(1)).unwrap();
        checkpoint += slice.checkpoint_bytes;
        if credit(fs.store.pool()) >= price { break; }
    }
    let pool = fs.store.pool_mut();
    let after = credit(pool);
    eprintln!("mixed-span pressure: release={release} fixture_objects={} checkpoint={checkpoint} credit={before}->{after} probe_cost={price}", discarded.len());
    assert!(checkpoint > 0);
    assert!(after >= price);
    pool.put_prepublication_data_batch(&[(key, body.clone())]).unwrap();
    let location = pool.raw_primary_store().location_of(key).unwrap();
    let end = location.payload_offset + location.payload_len;
    assert!(ranges.iter().any(|old| location.payload_offset < old.end && old.start < end),
        "no overlap with discarded fixture payloads at {location:?}");
    pool.sync_all().unwrap();
    (key, body)
}

#[path = "mixed_span_owner_cut_test.rs"]
mod owner_cut;
