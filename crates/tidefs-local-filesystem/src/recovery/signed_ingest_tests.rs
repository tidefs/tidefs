// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::{DatasetFlags, LocalFileSystem, SyncGuarantee, persistence::stage_initial_filesystem_transaction};
use std::{fs, io::Read, os::unix::fs::{FileExt, FileTypeExt}, path::PathBuf};
use tidefs_local_object_store::{StoreOptions, pool::{AdmittedPoolMember, AdmittedPoolOpen,
    IngestInstalledPrepare, PoolProperties}, pool_label::POOL_LABEL_SIZE};
use tidefs_pool_import::{with_exported_ingest_inspection, ImportError};
use tidefs_pool_runtime::{DatasetRootRef, IngestDependencyIdentity, IngestFrozenClosure, IngestStreamTarget, ROOT_DATASET_ID};

fn assigned(pool: &Pool, key: ObjectKey) -> IngestDependencyIdentity {
    let store = pool.raw_primary_store();
    let body = store.location_of(key).unwrap();
    // The fixture uses plain singleton receipt-bearing puts.
    let receipt = store.list_keys_including_internal().into_iter()
        .filter(|key| key.as_bytes().starts_with(b"TFSPRCPT"))
        .filter_map(|key| store.location_of(key))
        .find(|row| row.sequence == body.sequence + 1).unwrap();
    IngestDependencyIdentity {
        pool: pool.pool_guid(), member: *pool.raw_member_next_records().keys().next().unwrap(),
        topology: pool.placement_epoch(), key, payload_len: body.payload_len,
        payload_birth: body.sequence, receipt_birth: receipt.sequence,
        receipt_digest: *blake3::hash(&store.get_at_location(receipt).unwrap()).as_bytes(),
    }
}

fn write_identity(bytes: &mut Vec<u8>, dep: IngestDependencyIdentity) {
    for value in [dep.payload_len, dep.payload_birth, dep.receipt_birth] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&dep.receipt_digest);
}

// Change only the fields of the singleton's ordinary composition covered by
// the prepare. Locate the one dataset and frontier using their wire lengths.
fn prepare_composition(inner: &[u8], base: DatasetRootRef, next: DatasetRootRef, birth: u64) -> Vec<u8> {
    let mut bytes = inner[..inner.len() - 32].to_vec();
    assert_eq!(&bytes[..10], b"TFSPOOL1\x02\x00");
    let generation = u64::from_le_bytes(bytes[10..18].try_into().unwrap());
    bytes[10..18].copy_from_slice(&(generation + 1).to_le_bytes());
    let field = |at| u32::from_le_bytes(inner[at..at + 4].try_into().unwrap()) as usize;
    assert_eq!((field(26), field(30), field(34), bytes[38]), (1, 0, 1, 0));
    let row = 39 + field(18) + field(22);
    assert_eq!(&bytes[row..row + 16], base.dataset_id.as_bytes());
    assert_eq!(&bytes[row + 25..row + 57], base.object_key.as_bytes());
    bytes[row + 17..row + 25].copy_from_slice(&next.semantic_generation.to_le_bytes());
    bytes[row + 25..row + 57].copy_from_slice(next.object_key.as_bytes());
    bytes[row + 57..row + 89].copy_from_slice(&next.digest);
    let frontier = row + 97 + 16;
    assert_eq!(frontier + 8, bytes.len());
    bytes[frontier..].copy_from_slice(&birth.to_le_bytes());
    let digest = blake3::hash(&bytes);
    bytes.extend_from_slice(digest.as_bytes());
    bytes
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TerminalCase {
    Exact, WrongKey, Reordered, Substituted, WrongInode, UnrelatedInode,
    UnrelatedNamespace, WrongAccounting, PendingIntent, PartialClosure, WrongHeadBirth, ShortCharge,
}

#[test]
fn closed_ingest_authenticates_both_signed_graphs() {
    inspect_signed_graphs(TerminalCase::Exact);
}

#[test]
fn closed_ingest_refuses_a_successor_signed_with_another_key() {
    inspect_signed_graphs(TerminalCase::WrongKey);
}

#[test]
fn closed_ingest_refuses_reordered_signed_rows() {
    inspect_signed_graphs(TerminalCase::Reordered);
}

#[test]
fn closed_ingest_refuses_substituted_signed_rows() {
    inspect_signed_graphs(TerminalCase::Substituted);
}

#[test]
fn closed_ingest_refuses_a_different_destination_inode() {
    inspect_signed_graphs(TerminalCase::WrongInode);
}

#[test]
fn closed_ingest_refuses_an_unrelated_inode_change() {
    inspect_signed_graphs(TerminalCase::UnrelatedInode);
}

#[test]
fn closed_ingest_refuses_an_unrelated_namespace_change() {
    inspect_signed_graphs(TerminalCase::UnrelatedNamespace);
}

#[test]
fn closed_ingest_refuses_wrong_signed_accounting() {
    inspect_signed_graphs(TerminalCase::WrongAccounting);
}

#[test]
fn closed_ingest_refuses_pending_intent() {
    inspect_signed_graphs(TerminalCase::PendingIntent);
}

#[test]
fn closed_ingest_refuses_a_partial_closure() {
    inspect_signed_graphs(TerminalCase::PartialClosure);
}

#[test]
fn closed_ingest_refuses_the_wrong_closed_head_birth() {
    inspect_signed_graphs(TerminalCase::WrongHeadBirth);
}

#[test]
fn closed_ingest_refuses_a_short_retained_charge() {
    inspect_signed_graphs(TerminalCase::ShortCharge);
}

fn inspect_signed_graphs(case: TerminalCase) {
    let tmp = tempfile::tempdir().unwrap();
    let path = if let Some(path) = std::env::var_os("TIDEFS_TEST_SIGNED_INGEST_MEMBER") {
        let path = PathBuf::from(path);
        assert!(path.metadata().unwrap().file_type().is_block_device());
        path
    } else {
        let path = tmp.path().join("member.img");
        fs::File::create(&path).unwrap().set_len(64 << 20).unwrap();
        path
    };
    let key = RootAuthenticationKey::demo_key();
    let wrong = RootAuthenticationKey::from_bytes32([0x42; 32]);
    let dataset = ROOT_DATASET_ID;
    let options = StoreOptions::default();
    let mut runtime = PoolRuntime::open_block_devices(tmp.path(), std::slice::from_ref(&path), "tank",
        Default::default(), &options).unwrap();
    let mut state = initial_state_for_dataset(dataset);
    let id = state.allocate_inode_id();
    let root = state.inode_authority.root_inode_id();
    let mut inode = state.inodes[&root].clone();
    inode.inode_id = id;
    inode.facets = NodeKind::File.to_facets();
    inode.mode = mode_for_kind(NodeKind::File, 0o644);
    inode.nlink = 1;
    let name = b"destination".to_vec();
    let entry = NamespaceEntry { name: name.clone(), inode_id: id, generation: inode.generation,
        facets: inode.facets, mode: inode.mode };
    Arc::make_mut(&mut state.inodes).insert(id, inode.clone());
    Arc::make_mut(&mut state.directories).get_mut(&root).unwrap().insert(name, entry.clone());
    state.record_directory_add(root, 1, 1, &entry);
    let (signed, entries) = stage_initial_filesystem_transaction(runtime.pool(), &state, 1, key).unwrap();
    let base = runtime.create_dataset_with_initial_metadata("root", dataset, DatasetType::Filesystem,
        tidefs_pool_runtime::DatasetCreateProperties::check(Vec::new()).unwrap(),
        DatasetFlags::NONE, SyncGuarantee::Local,
        signed.generation, &encode_root_commit(&signed), &entries).unwrap();
    let generation = runtime.generation();
    let mut pool = runtime.into_pool();
    let (inner, pending) = pool.read_canonical_root_for_open().unwrap();
    assert!(pending.is_none());
    let inner = inner.unwrap();
    let predecessor = assigned(&pool, base.object_key);
    let mut graph_rows = vec![predecessor];
    graph_rows.extend(entries.iter().map(|(key, _)| assigned(&pool, *key)));

    state.generation += 1;
    let grain = 512_u32;
    inode.size = 2 * u64::from(grain);
    inode.data_version = 2;
    Arc::make_mut(&mut state.inodes).insert(id, inode.clone());
    let mut counters = *state.space_accounting.counters();
    counters.logical_used_bytes = inode.size + u64::from(case == TerminalCase::WrongAccounting);
    state.space_accounting = SpaceAccounting::new(counters, SpaceDomainId::NONE);
    if case == TerminalCase::UnrelatedInode {
        Arc::make_mut(&mut state.inodes).get_mut(&root).unwrap().uid += 1;
    } else if case == TerminalCase::UnrelatedNamespace {
        let directory = Arc::make_mut(&mut state.directories).get_mut(&root).unwrap();
        let mut renamed = directory.remove(b"destination").unwrap();
        renamed.name = b"renamed".to_vec();
        directory.insert(renamed.name.clone(), renamed);
    }
    let keyspace = FilesystemObjectKeyspace::new(dataset);
    let mut operands = Vec::new();
    let mut chunks = Vec::new();
    for (index, fill) in [(0, 0x31), (1, 0x32)] {
        let object = keyspace.content_chunk(id, inode.data_version, index);
        let frame = encode_content_chunk(&inode, index, &vec![fill; grain as usize], &ContentCompressionPolicy::off()).unwrap();
        let (_, receipt) = pool.put_with_receipt(DeviceIoClass::Data, object, &frame).unwrap();
        chunks.push(ContentChunkRef { chunk_index: index, data_version: inode.data_version, len: grain,
            checksum: checksum64(&frame), placement_receipt_generation: receipt.generation });
        operands.push(assigned(&pool, object));
    }
    let layout_key = keyspace.content(id, inode.data_version);
    let layout = encode_content_manifest(&ContentManifestObject {
        inode_id: id, data_version: inode.data_version, file_size: inode.size, chunk_size: grain, chunks,
    });
    pool.put_with_receipt(DeviceIoClass::Data, layout_key, &layout).unwrap();
    graph_rows.push(assigned(&pool, layout_key));
    graph_rows.extend_from_slice(&operands);
    if case == TerminalCase::Substituted {
        let object = ObjectKey::from_name(b"equal-width alternate frozen operand");
        let frame = encode_content_chunk(&inode, 0, &vec![0xb2; grain as usize], &ContentCompressionPolicy::off()).unwrap();
        pool.put_with_receipt(DeviceIoClass::Data, object, &frame).unwrap();
        assert_eq!(frame.len() as u64, operands[0].payload_len);
        operands[0] = assigned(&pool, object);
    } else if case == TerminalCase::Reordered {
        operands.reverse();
    }
    let staged_key = if case == TerminalCase::WrongKey { wrong } else { key };
    let (staged, entries) = stage_initial_filesystem_transaction(&pool, &state, 2, staged_key).unwrap();
    let body = encode_root_commit(&staged);
    let successor = PoolRuntime::dataset_root_reference(dataset, DatasetRootKind::Filesystem, staged.generation, &body);
    for (object, bytes) in entries {
        if pool.raw_primary_store().location_of(object).is_none() {
            pool.put_with_receipt(DeviceIoClass::Data, object, &bytes).unwrap();
        }
        graph_rows.push(assigned(&pool, object));
    }
    pool.put_with_receipt(DeviceIoClass::Data, successor.object_key, &body).unwrap();
    let typed = assigned(&pool, successor.object_key);
    graph_rows.sort_unstable_by_key(|row| row.key);
    graph_rows.dedup();

    // Create two large gaps separated by retained frames, and reserve the
    // gap not used by the settled inventory's ordinary append window.
    let data = vec![0x75; 1 << 20];
    let mut retired = Vec::new();
    let mut at = 0;
    for i in 0..56_u64 {
        let object = ObjectKey::from_name(i.to_le_bytes());
        if i < 32 {
            pool.put_with_receipt(DeviceIoClass::Data, object, &data).unwrap();
            retired.push(object);
        } else {
            pool.raw_primary_store_mut().put(object, &data).unwrap();
        }
        if i == 0 {
            at = pool.raw_primary_store().location_of(object).unwrap().record_offset.next_multiple_of(4096) + (1 << 20);
        }
    }
    pool.sync_all().unwrap();
    let (_, omitted) = pool.checkpoint_one_raw_member_online_with_retirement(None, &retired,
        |_, body| body == data.as_slice()).unwrap();
    assert_eq!(omitted.len(), retired.len());
    pool.sync_all().unwrap();
    let config = pool.config().clone();
    let inspect = || {
        let file = fs::File::open(&path).unwrap();
        let mut selected_label = vec![0; POOL_LABEL_SIZE];
        file.read_exact_at(&mut selected_label, 0).unwrap();
        Pool::open_admitted(config.clone(), PoolProperties::default(), &options,
            AdmittedPoolOpen::IngestStartupInspection,
            [(path.clone(), AdmittedPoolMember { file, selected_label })].into()).unwrap()
    };
    let cold = inspect();
    let excluded = [at, 62 << 20].into_iter().find(|&at| {
        cold.verify_ingest_startup_workspace(at..at + (128 << 10)).is_ok()
    }).expect("fixture has one large excluded gap");
    drop(cold);
    let hold = excluded..excluded + 8192;
    let landing = hold.end..hold.end + 8192;
    pool.raw_primary_store_mut().install_ingest_hold_for_test(hold.clone(), Some(landing.start..excluded + (128 << 10))).unwrap();
    let inventory = pool.raw_primary_store().ingest_inventory_identity_for_test().unwrap();
    if case == TerminalCase::PendingIntent {
        pool.raw_primary_store_mut().put(keyspace.intent_log_head(), b"opaque intent head").unwrap();
    }

    let mut label = [0; 32];
    label[..8].copy_from_slice(b"TFSIFRZ2");
    label[8..24].copy_from_slice(dataset.as_bytes());
    label[24..].copy_from_slice(&1_u64.to_le_bytes());
    let terminal_key = ObjectKey::from_name(label);
    let mut terminal = b"TFSIFRZ2".to_vec();
    terminal.extend_from_slice(dataset.as_bytes());
    terminal.extend_from_slice(&1_u64.to_le_bytes());
    terminal.extend_from_slice(base.object_key.as_bytes());
    terminal.extend_from_slice(&base.digest);
    terminal.extend_from_slice(&base.semantic_generation.to_le_bytes());
    let target_inode = if case == TerminalCase::WrongInode { root } else { id };
    for value in [target_inode.get(), inode.generation.get(), inode.size] {
        terminal.extend_from_slice(&value.to_le_bytes());
    }
    terminal.extend_from_slice(&(operands.len() as u16).to_le_bytes());
    for &operand in &operands {
        terminal.extend_from_slice(&u64::from(grain).to_le_bytes());
        terminal.extend_from_slice(operand.key.as_bytes());
        write_identity(&mut terminal, operand);
    }
    pool.put_with_receipt(DeviceIoClass::Data, terminal_key, &terminal).unwrap();
    let head = assigned(&pool, terminal_key);
    let member = head.member;
    let plan = pool.ingest_receipt_plan_for_test(176 + inner.len()).unwrap();
    let frozen_birth = pool.raw_member_next_records()[&member];
    let birth = frozen_birth + 2;
    let metadata_end = landing.end + pool.raw_primary_store().ingest_inventory_bytes_for_test(4).unwrap();
    let metadata = landing.end..metadata_end;
    let window = metadata_end..metadata_end + 4096;
    let prepared_composition = prepare_composition(&inner, base, successor, birth);

    let mut frozen = b"TFSINSP3".to_vec();
    frozen.extend_from_slice(&head.pool);
    frozen.extend_from_slice(&member);
    for value in [head.topology, generation, frozen_birth, frozen_birth + 1, hold.start, hold.end, landing.start, landing.end] {
        frozen.extend_from_slice(&value.to_le_bytes());
    }
    frozen.extend_from_slice(&inventory);
    frozen.extend_from_slice(dataset.as_bytes());
    frozen.extend_from_slice(&1_u64.to_le_bytes());
    write_identity(&mut frozen, head);
    frozen.extend_from_slice(&(plan.len() as u16).to_le_bytes());
    for value in [metadata.start, metadata.end, window.start, window.end, birth, successor.semantic_generation] {
        frozen.extend_from_slice(&value.to_le_bytes());
    }
    frozen.extend_from_slice(&successor.digest);
    write_identity(&mut frozen, typed);
    frozen.extend_from_slice(&plan);
    frozen.extend_from_slice(&(graph_rows.len() as u16).to_le_bytes());
    for row in graph_rows {
        frozen.extend_from_slice(row.key.as_bytes());
        write_identity(&mut frozen, row);
    }
    frozen.extend_from_slice(&inner);
    assert_eq!(pool.put(DeviceIoClass::Data, Pool::canonical_root_key(), &frozen).unwrap().sequence, frozen_birth);
    assert_eq!(LocalFileSystem::inspect_ingest_signed_graphs(inspect(), key).unwrap(), None);
    assert_eq!(LocalFileSystem::inspect_ingest_file_coverage(inspect(), key).unwrap(), None);
    let (_, selected) = inspect().read_ingest_startup_root().unwrap();
    let mut prepared = b"TFSICMP1".to_vec();
    prepared.extend_from_slice(&selected.receipt_digest());
    prepared.extend_from_slice(dataset.as_bytes());
    let closed_birth = head.payload_birth - u64::from(case == TerminalCase::WrongHeadBirth);
    let closed_len = inode.size - u64::from(case == TerminalCase::PartialClosure);
    for value in [1, head.payload_len, closed_birth, head.receipt_birth, closed_len] {
        prepared.extend_from_slice(&value.to_le_bytes());
    }
    prepared.extend_from_slice(&head.receipt_digest);
    for range in [&hold, &landing, &metadata] {
        prepared.extend_from_slice(&range.start.to_le_bytes());
        let end = range.end - u64::from(range == &hold && case == TerminalCase::ShortCharge);
        prepared.extend_from_slice(&end.to_le_bytes());
    }
    assert_eq!(prepared.len(), 176);
    prepared.extend_from_slice(&prepared_composition);
    let wire = pool.ingest_bind_receipt_for_test(&prepared, &plan).unwrap();
    pool.raw_primary_store_mut().install_held_ingest_candidate_for_test(&IngestInstalledPrepare {
        parent_inventory: inventory, hold, landing, metadata, window, root_birth: birth,
        receipt_birth: birth + 1, root: &prepared, receipt_plan: &plan,
    }, &wire).unwrap();
    let locks = tmp.path().join("locks");
    let coverage = || {
        let result = with_exported_ingest_inspection(&path, &locks, head.pool, tmp.path(), &options, |pool| {
            assert_eq!(fs::read_dir(&locks).unwrap().count(), 1);
            LocalFileSystem::inspect_ingest_file_coverage(pool, key)
                .map_err(|error| ImportError::Assembly { msg: error.to_string() })
        });
        assert_eq!(fs::read_dir(&locks).unwrap().count(), 0);
        result
    };
    pool.export().unwrap();
    drop(pool);

    let image = || {
        let mut digest = blake3::Hasher::new();
        std::io::copy(&mut fs::File::open(&path).unwrap().take(64 << 20), &mut digest).unwrap();
        digest.finalize()
    };
    let before = image();
    if matches!(case, TerminalCase::PartialClosure | TerminalCase::WrongHeadBirth | TerminalCase::ShortCharge) {
        // The raw pair was sealed with a receipt for its own bytes. It is
        // nevertheless not the exact descendant of the frozen assignment.
        let Err(error) = PoolRuntime::open(inspect()) else { panic!("accepted a mismatched closure"); };
        assert!(error.to_string().contains("exact assigned pair"), "{error}");
        let error = coverage().unwrap_err();
        assert!(error.to_string().contains("exact assigned pair"), "{error}");
        assert_eq!(image(), before);
        return;
    }
    let opened = PoolRuntime::open(inspect()).unwrap();
    assert_eq!(opened.dataset_root(dataset), Some(&base));
    let checked = LocalFileSystem::inspect_ingest_signed_graphs(inspect(), key);
    if case == TerminalCase::WrongKey {
        // The predecessor and raw pair are valid. Only filesystem
        // verification of the successor can refuse this assignment.
        let error = checked.unwrap_err();
        assert!(error.to_string().contains("root authentication code"), "{error}");
    } else {
        assert_eq!(checked.unwrap(), Some(()));
    }
    let checked_coverage = coverage();
    let refusal = match case {
        TerminalCase::Exact => None,
        TerminalCase::WrongKey => Some("root authentication code"),
        TerminalCase::Reordered | TerminalCase::Substituted => Some("does not cover the ordered frozen stream"),
        TerminalCase::WrongInode => Some("requires an existing empty destination file"),
        TerminalCase::UnrelatedInode | TerminalCase::UnrelatedNamespace => Some("changed unrelated inode or namespace"),
        TerminalCase::WrongAccounting => Some("changed unrelated superblock state"),
        TerminalCase::PendingIntent => Some("requires absent filesystem companion state"),
        TerminalCase::PartialClosure | TerminalCase::WrongHeadBirth | TerminalCase::ShortCharge => unreachable!(),
    };
    if let Some(reason) = refusal {
        let error = checked_coverage.unwrap_err();
        assert!(error.to_string().contains(reason), "expected {reason}, got {error}");
    } else {
        let verified = checked_coverage.unwrap().expect("installed signed coverage");
        assert_eq!(verified.roots(), (base, successor));
        assert_eq!(verified.target(), IngestStreamTarget {
            inode: id.get(), inode_generation: inode.generation.get(), logical_len: inode.size,
        });
        assert_eq!(verified.closure(), IngestFrozenClosure {
            predecessor_root_birth: frozen_birth, predecessor_receipt_birth: frozen_birth + 1,
            predecessor_receipt_digest: selected.receipt_digest(), stream: 1, terminal: head,
        });
        // Independent preimage from the written fixture, not from the
        // returned evidence. The existing operand wire emits len/births/digest.
        let mut bytes = [&head.pool[..], &member[..], dataset.as_bytes()].concat();
        for value in [head.topology, frozen_birth, frozen_birth + 1, 1, id.get(), inode.generation.get(), inode.size] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&selected.receipt_digest());
        bytes.extend_from_slice(head.key.as_bytes());
        write_identity(&mut bytes, head);
        for root in [base, successor] {
            bytes.extend_from_slice(&root.semantic_generation.to_le_bytes());
            bytes.extend_from_slice(root.object_key.as_bytes());
            bytes.extend_from_slice(&root.digest);
        }
        bytes.extend_from_slice(&2_u64.to_le_bytes());
        for (index, operand) in operands.into_iter().enumerate() {
            bytes.extend_from_slice(&(index as u64 * u64::from(grain)).to_le_bytes());
            bytes.extend_from_slice(&u64::from(grain).to_le_bytes());
            bytes.extend_from_slice(operand.key.as_bytes());
            write_identity(&mut bytes, operand);
        }
        assert_eq!(verified.digest(), blake3::derive_key("tidefs:ingest:signed-coverage:v1", &bytes));
        assert_eq!(coverage().unwrap(), Some(verified));
    }
    let error = LocalFileSystem::inspect_ingest_signed_graphs(inspect(), wrong).unwrap_err();
    assert!(error.to_string().contains("root authentication code"), "{error}");
    assert_eq!(image(), before);
}
