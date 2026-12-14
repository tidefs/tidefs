// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_canonical_frame::{
    overwrite_arena::{page::Tree, root::TreeRoot, view::{encode_namespace, InodeKey, Name, RetainedView},
        ArenaRef, Choice, SELECTOR_OFFSETS}, DatasetId,
};

const DATASET: DatasetId = DatasetId([0x77; 16]);
const KEY: [u8; 32] = [0x44; 32];

#[derive(Clone, Copy)]
enum Graph { Healthy, MissingRetirement, StaleRetained, AliasedBirth }

fn reference(slot: u64) -> ArenaRef {
    ArenaRef { slot, epoch: 1, sequence: 64 + slot, digest: [0; 32] }
}

fn store(file: &File, reference: ArenaRef, frame: &[u8; FRAME_BYTES]) {
    file.write_all_at(frame, Geometry::page_offset(reference.slot).unwrap()).unwrap();
}

fn leaf(file: &File, slot: u64, tree: Tree, rows: &[u8]) -> TreeRoot {
    let mut root = TreeRoot { reference: reference(slot), level: 0 };
    let mut frame = [0; FRAME_BYTES];
    root.reference = root.expected(DATASET, tree).encode(rows, &mut frame).unwrap();
    store(file, root.reference, &frame);
    root
}

fn row<const N: usize>(fields: &[u64]) -> [u8; N] {
    let mut row = [0; N];
    for (bytes, field) in row.chunks_exact_mut(8).zip(fields) {
        bytes.copy_from_slice(&field.to_le_bytes());
    }
    row
}

fn install(file: &File, graph: Graph) -> (Choice, Root, [u8; FRAME_BYTES]) {
    let mut frame = [0; FRAME_BYTES];
    let namespace = encode_namespace(DATASET, reference(1), &[
        Name { inode: InodeKey(2, 1), name: b"data" },
    ], &mut frame).unwrap();
    store(file, namespace, &frame);
    let mut inode_row = row::<104>(&[2, 1, 0, 0, GRAIN_BYTES, 1, 1]);
    inode_row[16..20].copy_from_slice(&0o100644u32.to_le_bytes());
    inode_row[28..32].copy_from_slice(&1u32.to_le_bytes());
    let inode = leaf(file, 2, Tree::Inode, &inode_row);
    let original = if matches!(graph, Graph::StaleRetained) { 43 } else { 41 };
    let replacement = if matches!(graph, Graph::AliasedBirth) { namespace.sequence } else { 42 };
    let geometry = Geometry::from_member_bytes(CAPACITY, POOL_LABEL_SIZE as u64).unwrap();
    let logical_at = |slot, grain, birth, fill| {
        let mut bytes = row::<88>(&[2, 1, 0, grain, 1, birth, GRAIN_BYTES]);
        let payload = vec![fill; GRAIN_BYTES as usize];
        file.write_all_at(&payload, geometry.data_offset(grain).unwrap()).unwrap();
        bytes[56..].copy_from_slice(blake3::hash(&payload).as_bytes());
        leaf(file, slot, Tree::LogicalGrain, &bytes)
    };
    let retained = RetainedView { namespace, inode, logical: logical_at(3, 0, original, 9) };
    let snapshot = retained.encode(DATASET, reference(4), 1, 1, &mut frame).unwrap();
    store(file, snapshot, &frame);
    let mut snapshot_row = row::<72>(&[1, 1, snapshot.slot, snapshot.epoch, snapshot.sequence]);
    snapshot_row[40..].copy_from_slice(&snapshot.digest);
    let retirement_row = row::<32>(&[2, 0, 1, 41]);
    let root = Root {
        dataset: DATASET, namespace, inode,
        logical: logical_at(5, 1, replacement, 0x5a),
        physical: leaf(file, 6, Tree::PhysicalGrain, &[
            row::<48>(&[0, 2, 1, 41, 1, 2]), row(&[1, 1, 1, replacement, 2, 0]),
            row(&[2]), row(&[3]),
        ].concat()),
        retirement: leaf(file, 7, Tree::Retirement, if matches!(graph, Graph::MissingRetirement) { &[] } else { &retirement_row }),
        retained: leaf(file, 8, Tree::Retained, &snapshot_row),
    };
    let mut choice = Choice { generation: 2, root: ArenaRef { sequence: 80, ..reference(9) }, predecessor: [0x33; 32] };
    choice.root = root.encode(ID, geometry, choice, &mut frame).unwrap();
    store(file, choice.root, &frame);
    choice.encode(&KEY, ID, &mut frame).unwrap();
    for offset in SELECTOR_OFFSETS { file.write_all_at(&frame, offset).unwrap(); }
    file.sync_data().unwrap();
    (choice, root, frame)
}

fn install_pair(file: &File) {
    install_pair_as(file, ID);
}

fn install_pair_as(file: &File, identity: Identity) {
    let mut frame = [0; FRAME_BYTES];
    let namespace = encode_namespace(DATASET, reference(1), &[
        Name { inode: InodeKey(2, 1), name: b"alpha" },
        Name { inode: InodeKey(3, 1), name: b"beta" },
    ], &mut frame).unwrap();
    store(file, namespace, &frame);
    let inode = |key| {
        let mut bytes = row::<104>(&[key, 1, 0, 0, GRAIN_BYTES, 1, 1]);
        bytes[16..20].copy_from_slice(&0o100644u32.to_le_bytes());
        bytes[28..32].copy_from_slice(&1u32.to_le_bytes());
        bytes
    };
    let geometry = Geometry::from_member_bytes(CAPACITY, POOL_LABEL_SIZE as u64).unwrap();
    let logical = |key, grain, birth, fill| {
        let mut bytes = row::<88>(&[key, 1, 0, grain, 1, birth, GRAIN_BYTES]);
        let payload = vec![fill; GRAIN_BYTES as usize];
        file.write_all_at(&payload, geometry.data_offset(grain).unwrap()).unwrap();
        bytes[56..].copy_from_slice(blake3::hash(&payload).as_bytes());
        bytes
    };
    let root = Root {
        dataset: DATASET, namespace,
        inode: leaf(file, 2, Tree::Inode, &[inode(2), inode(3)].concat()),
        logical: leaf(file, 3, Tree::LogicalGrain, &[logical(2, 0, 40, 4), logical(3, 1, 41, 5)].concat()),
        physical: leaf(file, 4, Tree::PhysicalGrain, &[
            row::<48>(&[0, 1, 1, 40, 1, 0]), row(&[1, 1, 1, 41, 1, 0]), row(&[2]), row(&[3]),
        ].concat()),
        retirement: leaf(file, 5, Tree::Retirement, &[]),
        retained: leaf(file, 6, Tree::Retained, &[]),
    };
    let mut choice = Choice { generation: 1, root: reference(7), predecessor: [0; 32] };
    choice.root = root.encode(identity, geometry, choice, &mut frame).unwrap();
    store(file, choice.root, &frame);
    choice.encode(&KEY, identity, &mut frame).unwrap();
    for offset in SELECTOR_OFFSETS { file.write_all_at(&frame, offset).unwrap(); }
    file.sync_data().unwrap();
}

#[test]
fn takeover_reuses_only_an_unprotected_page_after_converging_copies() {
    let dir = tempfile::tempdir().unwrap();
    let (path, file) = fixture(dir.path());
    let (old, root, _) = install(&file, Graph::Healthy);
    file.write_all_at(&[0; FRAME_BYTES], SELECTOR_OFFSETS[1]).unwrap();
    file.sync_data().unwrap();
    let locks = dir.path().join("locks");
    let mut ro = admit(&path, &locks, ID, true).unwrap();
    let verified = ro.inspect_metadata(&KEY).unwrap();
    assert_eq!(verified.state.pages.len(), 9);
    assert_eq!(verified.state.retired.len(), 1);
    assert_eq!(verified.selection.repair_mask, 2);
    assert!(ro.begin_writable_epoch(&KEY).is_err());
    ro.export().unwrap();
    let mut rw = admit(&path, &locks, ID, false).unwrap();
    let delegated = rw.retain_member_io().unwrap();
    assert!(matches!(rw.begin_writable_epoch(&KEY), Err(ImportError::MemberIoInFlight { pool_uuid }) if pool_uuid == ID.pool));
    assert_eq!(rw.inspect_metadata(&KEY).unwrap().selection.repair_mask, 2);
    drop(delegated);
    let next = {
        let epoch = rw.begin_writable_epoch(&KEY).unwrap();
        assert_eq!(epoch.choice.generation, old.generation + 1);
        assert_eq!(epoch.choice.root.epoch, old.root.epoch + 1);
        assert_eq!(epoch.choice.root.sequence, 0);
        assert_eq!(epoch.choice.root.slot, 0);
        assert_eq!(epoch.state.retired.len(), 1);
        assert!(!epoch.state.pages.contains_key(&old.root.slot));
        epoch.choice
    };
    rw.export().unwrap();
    let reopened = admit(&path, &locks, ID, true).unwrap();
    let verified = reopened.inspect_metadata(&KEY).unwrap();
    assert_eq!(verified.selection.winner.choice(), next);
    assert_eq!(verified.selection.repair_mask, 0);
    assert_eq!(verified.state.root, root);
    assert_eq!(verified.state.retired.len(), 1);
    reopened.export().unwrap();

    let mut later = admit(&path, &locks, ID, false).unwrap();
    let reused = {
        let epoch = later.begin_writable_epoch(&KEY).unwrap();
        assert_eq!(epoch.choice.generation, next.generation + 1);
        assert_eq!(epoch.choice.root.epoch, next.root.epoch + 1);
        assert_eq!(epoch.choice.root.slot, old.root.slot);
        assert_ne!(epoch.choice.root, old.root);
        assert!(!epoch.state.pages.contains_key(&next.root.slot));
        epoch.choice
    };
    later.export().unwrap();
    let reopened = admit(&path, &locks, ID, true).unwrap();
    let after_reuse = reopened.inspect_metadata(&KEY).unwrap();
    assert_eq!(after_reuse.selection.winner.choice(), reused);
    assert_eq!(after_reuse.state.root, root);
    assert_eq!(after_reuse.state.retired.len(), 1);
    assert_eq!(after_reuse.state.pages.len(), 9);
    reopened.export().unwrap();
}

#[test]
fn graph_failure_does_not_repair_or_advance_the_selector() {
    for (graph, reason) in [
        (Graph::MissingRetirement, "missing its live or retirement record"),
        (Graph::StaleRetained, "exact physical birth"),
        (Graph::AliasedBirth, "share an allocation birth"),
        (Graph::Healthy, "selected arena tree page failed verification"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (path, file) = fixture(dir.path());
        let (old, root, selector) = install(&file, graph);
        if matches!(graph, Graph::Healthy) {
            file.write_all_at(&[0], Geometry::page_offset(root.inode.reference.slot).unwrap()).unwrap();
        }
        file.write_all_at(&[0; FRAME_BYTES], SELECTOR_OFFSETS[1]).unwrap();
        file.sync_data().unwrap();
        let locks = dir.path().join("locks");
        let mut member = admit(&path, &locks, ID, false).unwrap();
        assert_eq!(member.inspect_selected_root(&KEY).unwrap().0.winner.choice(), old);
        assert!(matches!(member.begin_writable_epoch(&KEY), Err(error) if error.to_string().contains(reason)));
        assert!(matches!(member.begin_writable_epoch(&KEY), Err(error) if error.to_string().contains("reopen under a new import claim")));
        for (index, offset) in SELECTOR_OFFSETS.into_iter().enumerate() {
            let mut observed = [0; FRAME_BYTES];
            file.read_exact_at(&mut observed, offset).unwrap();
            assert_eq!(observed, if index == 1 { [0; FRAME_BYTES] } else { selector });
        }
        member.export().unwrap();
    }
}

#[test]
fn placement_spends_an_exact_grain_but_does_not_change_the_selected_view() {
    use super::writer::Writer;
    let dir = tempfile::tempdir().unwrap();
    let (path, file) = fixture(dir.path());
    install(&file, Graph::Healthy);
    let locks = dir.path().join("locks");
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    assert!(member.is_none());
    let mapping = (InodeKey(2, 1), 0);
    let selected = writer.state().live.mappings[&mapping];
    assert_eq!(selected.grain, 1);
    let body = || vec![0x63; GRAIN_BYTES as usize].into_boxed_slice();

    let cancelled = writer.reserve(mapping, body()).unwrap().unwrap();
    assert!(writer.reserve(mapping, body()).unwrap().is_none());
    assert!(writer.collect(cancelled.cancel()).unwrap().is_none());
    let completed = writer.reserve(mapping, body()).unwrap().unwrap().run();
    let placed = writer.collect(completed).unwrap().unwrap();
    assert_eq!(placed.grain, 2);
    assert_eq!(placed.birth, (2, 2));
    assert_eq!(placed.digest, *blake3::hash(&body()).as_bytes());
    let geometry = Geometry::from_member_bytes(CAPACITY, POOL_LABEL_SIZE as u64).unwrap();
    let mut observed = vec![0; GRAIN_BYTES as usize];
    file.read_exact_at(&mut observed, geometry.data_offset(placed.grain).unwrap()).unwrap();
    assert_eq!(&*body(), observed);
    assert_eq!(writer.state().live.mappings[&mapping], selected);
    assert!(writer.state().retired.contains(&0));
    assert!(writer.discard(mapping, Locator { birth: (2, 1), ..placed }).is_err());
    writer.discard(mapping, placed).unwrap();
    let later = writer.reserve(mapping, body()).unwrap().unwrap().run();
    let later = writer.collect(later).unwrap().unwrap();
    assert_eq!(placed.grain, later.grain);
    assert_ne!(placed.birth, later.birth);
    writer.discard(mapping, later).unwrap();
    writer.export().unwrap();

    let reopened = admit(&path, &locks, ID, true).unwrap();
    let state = reopened.inspect_metadata(&KEY).unwrap().state;
    assert_eq!(state.live.mappings[&mapping], selected);
    assert!(!state.ranges.contains_key(&placed.grain));
    assert_eq!(state.retained.unwrap().files.mappings[&mapping].grain, 0);
    reopened.export().unwrap();
}

#[test]
fn selected_overwrites_reuse_grains_without_consuming_the_retained_birth() {
    use super::writer::Writer;
    let dir = tempfile::tempdir().unwrap();
    let (path, file) = fixture(dir.path());
    let (_, root, _) = install(&file, Graph::Healthy);
    let locks = dir.path().join("locks");
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    let key = (InodeKey(2, 1), 0);
    let snapshot = writer.state().retained.as_ref().unwrap().files.mappings[&key];
    let mut selected = writer.state().live.mappings[&key];
    assert!(writer.select_retirement().unwrap().is_none());
    let mut seen = std::collections::BTreeMap::new();
    let mut reused = 0;
    for i in 1..=12_u8 {
        let work = writer.reserve(key, vec![i; GRAIN_BYTES as usize].into_boxed_slice()).unwrap().unwrap();
        let placed = writer.collect(work.run()).unwrap().unwrap();
        assert_ne!(placed.grain, snapshot.grain);
        assert_ne!(placed.grain, selected.grain);
        if let Some(birth) = seen.insert(placed.grain, placed.birth) {
            assert!(placed.birth > birth);
            reused += 1;
        }
        writer.select_overwrite(key, placed, i64::from(i)).unwrap();
        assert_eq!(writer.state().live.mappings[&key], placed);
        assert_eq!(writer.state().ranges[&placed.grain].death, 0);
        assert!(writer.state().retired.contains(&selected.grain));
        assert_eq!(writer.select_retirement().unwrap(), Some(selected.grain));
        assert!(!writer.state().ranges.contains_key(&selected.grain));
        assert_eq!(writer.state().retired.len(), 1);
        assert_eq!(writer.state().pages.len(), 10);
        assert_eq!(writer.state().pages[&root.inode.reference.slot], root.inode.reference);
        selected = placed;
    }
    assert!(reused >= 9);
    writer.export().unwrap();
    let reopened = admit(&path, &locks, ID, true).unwrap();
    let verified = reopened.inspect_metadata(&KEY).unwrap();
    assert_eq!(verified.state.live.mappings[&key], selected);
    assert_eq!(verified.state.retained.unwrap().files.mappings[&key], snapshot);
    assert_eq!(verified.state.retired.into_iter().collect::<Vec<_>>(), [snapshot.grain]);
    let mut body = vec![0; GRAIN_BYTES as usize];
    file.read_exact_at(&mut body, reopened.geometry().data_offset(selected.grain).unwrap()).unwrap();
    assert!(body.iter().all(|&b| b == 12));
    assert_eq!(*blake3::hash(&body).as_bytes(), selected.digest);
    file.read_exact_at(&mut body, reopened.geometry().data_offset(snapshot.grain).unwrap()).unwrap();
    assert!(body.iter().all(|&b| b == 9));
    assert_eq!(*blake3::hash(&body).as_bytes(), snapshot.digest);
    reopened.export().unwrap();
}

#[test]
fn persisted_subset_requires_prepare_before_normal_selection() {
    use super::writer::Writer;
    let dir = tempfile::tempdir().unwrap();
    let (path, file) = fixture(dir.path());
    install(&file, Graph::Healthy);
    let locks = dir.path().join("locks");
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    let key = (InodeKey(2, 1), 0);
    let old = writer.state().live.mappings[&key];
    let read = |offset| {
        let mut bytes = [0; FRAME_BYTES];
        file.read_exact_at(&mut bytes, offset).unwrap();
        bytes
    };
    let predecessor = read(SELECTOR_OFFSETS[0]);
    let work = writer.reserve(key, vec![61; GRAIN_BYTES as usize].into_boxed_slice()).unwrap().unwrap();
    let placed = writer.collect(work.run()).unwrap().unwrap();
    writer.select_overwrite(key, placed, 1).unwrap();
    let successor = read(SELECTOR_OFFSETS[0]);
    let choice = Choice::decode(&KEY, ID, &successor).unwrap().unwrap().choice();
    let root_at = Geometry::page_offset(choice.root.slot).unwrap();
    let root = read(root_at);
    let logical_at = Geometry::page_offset(writer.state().root.logical.reference.slot).unwrap();
    let logical = read(logical_at);
    let geometry = Geometry::from_member_bytes(CAPACITY, POOL_LABEL_SIZE as u64).unwrap();
    let body_at = geometry.data_offset(placed.grain).unwrap();
    let body = vec![61; GRAIN_BYTES as usize];
    let missing_body = vec![0; body.len()];
    let mut observed_body = vec![0; body.len()];
    writer.export().unwrap();

    // Materialize the exact bytes that survived. A torn selector has a
    // successor prefix and predecessor tag; it supplies no valid choice.
    let mut torn = predecessor;
    torn[..FRAME_BYTES / 2].copy_from_slice(&successor[..FRAME_BYTES / 2]);
    assert!(Choice::decode(&KEY, ID, &torn).unwrap().is_none());
    let variants = [&predecessor, &successor, &torn];
    let zero = [0; FRAME_BYTES];
    let mut outcomes = [0; 5];
    for first in 0..3 {
        for second in 0..3 {
            for witness in 0..3 {
                let expected = match (first, second, witness) {
                    (1, _, _) | (_, 1, _) | (2, 2, 1) => Some(placed),
                    (2, 2, 2) => None,
                    _ => Some(old),
                };
                for survives in 0u8..8 {
                    let [root_ok, logical_ok, body_ok] = [1, 2, 4].map(|bit| survives & bit != 0);
                    let cut = (first, second, witness, survives);
                    for (offset, variant) in SELECTOR_OFFSETS.into_iter().zip([first, second, witness]) {
                        file.write_all_at(variants[variant], offset).unwrap();
                    }
                    file.write_all_at(if root_ok { &root } else { &zero }, root_at).unwrap();
                    file.write_all_at(if logical_ok { &logical } else { &zero }, logical_at).unwrap();
                    file.write_all_at(if body_ok { &body } else { &missing_body }, body_at).unwrap();
                    file.sync_data().unwrap();
                    let reopened = admit(&path, &locks, ID, true).unwrap();
                    let observed = reopened.inspect_metadata(&KEY);
                    match expected {
                        None => {
                            let error = observed.err().expect("no authentic selector must refuse");
                            assert!(error.to_string().contains("NoAuthenticatedChoice"), "{cut:?}: {error}");
                            outcomes[0] += 1;
                        }
                        Some(winner) if winner == placed && !(root_ok && logical_ok) => {
                            let error = observed.err().expect("partial selected metadata must refuse");
                            assert!(error.to_string().contains(if root_ok { "arena metadata" } else { "arena root" }),
                                    "{cut:?}: {error}");
                            outcomes[1] += 1;
                        }
                        Some(winner) => {
                            let state = observed.unwrap().state;
                            assert_eq!(state.live.mappings[&key], winner, "{cut:?}");
                            let retained = state.retained.unwrap().files.mappings[&key];
                            assert_eq!(retained.grain, 0, "{cut:?}");
                            file.read_exact_at(&mut observed_body, geometry.data_offset(retained.grain).unwrap()).unwrap();
                            assert_eq!(blake3::hash(&observed_body).as_bytes(), &retained.digest, "{cut:?}");
                            file.read_exact_at(&mut observed_body, geometry.data_offset(winner.grain).unwrap()).unwrap();
                            // Cold import verifies metadata; the data read verifies this digest.
                            let exact = blake3::hash(&observed_body).as_bytes() == &winner.digest;
                            assert_eq!(exact, winner == old || body_ok, "{cut:?}");
                            if winner == old {
                                outcomes[2] += 1;
                            } else if exact {
                                assert_eq!(observed_body, body, "{cut:?}");
                                outcomes[3] += 1;
                            } else {
                                outcomes[4] += 1;
                            }
                        }
                    }
                    reopened.export().unwrap();
                }
            }
        }
    }
    assert_eq!(outcomes, [8, 96, 80, 16, 16]);
}

#[test]
fn late_body_damage_refuses_selection_and_fences_further_placement() {
    use super::writer::Writer;
    let dir = tempfile::tempdir().unwrap();
    let (path, file) = fixture(dir.path());
    install(&file, Graph::Healthy);
    let locks = dir.path().join("locks");
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    let key = (InodeKey(2, 1), 0);
    let old = writer.state().live.mappings[&key];
    let body = || vec![0x49; GRAIN_BYTES as usize].into_boxed_slice();
    let work = writer.reserve(key, body()).unwrap().unwrap();
    let placed = writer.collect(work.run()).unwrap().unwrap();
    let geometry = Geometry::from_member_bytes(CAPACITY, POOL_LABEL_SIZE as u64).unwrap();
    file.write_all_at(&[0x50], geometry.data_offset(placed.grain).unwrap()).unwrap();
    assert!(matches!(writer.select_overwrite(key, placed, 1), Err(error) if error.to_string().contains("UnverifiedClosure")));
    assert!(matches!(writer.reserve(key, body()), Err(error) if error.to_string().contains("Fenced")));
    writer.export().unwrap();
    let reopened = admit(&path, &locks, ID, true).unwrap();
    let verified = reopened.inspect_metadata(&KEY).unwrap();
    assert_eq!(verified.state.live.mappings[&key], old);
    assert!(!verified.state.ranges.contains_key(&placed.grain));
    assert_eq!(verified.selection.repair_mask, 4);
    reopened.export().unwrap();
}

#[test]
fn selected_retirement_damage_refuses_sync_before_staging_metadata() {
    use super::writer::Writer;
    let dir = tempfile::tempdir().unwrap();
    let (path, file) = fixture(dir.path());
    install(&file, Graph::Healthy);
    let locks = dir.path().join("locks");
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    let key = (InodeKey(2, 1), 0);
    let root = writer.state().root;
    let old = writer.state().live.mappings[&key];
    let work = writer.reserve(key, vec![0x40; GRAIN_BYTES as usize].into_boxed_slice()).unwrap().unwrap();
    let placed = writer.collect(work.run()).unwrap().unwrap();
    let offset = Geometry::page_offset(root.retirement.reference.slot).unwrap();
    let mut first = [0];
    file.read_exact_at(&mut first, offset).unwrap();
    file.write_all_at(&[first[0] ^ 1], offset).unwrap();
    let read_choices = || SELECTOR_OFFSETS.map(|offset| {
        let mut selector = [0; FRAME_BYTES];
        file.read_exact_at(&mut selector, offset).unwrap();
        selector
    });
    let copies = read_choices();
    assert!(matches!(writer.select_overwrite(key, placed, 1), Err(error) if error.to_string().contains("verify selected arena retirement")));
    assert_eq!(read_choices(), copies);
    assert_eq!(writer.state().live.mappings[&key], old);
    file.write_all_at(&first, offset).unwrap();
    writer.select_overwrite(key, placed, 1).unwrap();
    writer.export().unwrap();
    let reopened = admit(&path, &locks, ID, true).unwrap();
    assert_eq!(reopened.inspect_metadata(&KEY).unwrap().state.live.mappings[&key], placed);
    reopened.export().unwrap();
}

#[test]
fn later_grain_can_select_first_while_an_independent_placement_is_held() {
    use super::writer::Writer;
    let dir = tempfile::tempdir().unwrap();
    let (path, file) = fixture(dir.path());
    install_pair(&file);
    let locks = dir.path().join("locks");
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    let a = (InodeKey(2, 1), 0);
    let b = (InodeKey(3, 1), 0);
    let earlier_a = writer.state().live.mappings[&a];
    let body = |fill| vec![fill; GRAIN_BYTES as usize].into_boxed_slice();
    let held_a = writer.reserve(a, body(51)).unwrap().unwrap();
    let work_b = writer.reserve(b, body(52)).unwrap().unwrap();
    let placed_b = writer.collect(work_b.run()).unwrap().unwrap();
    assert!(writer.select_overwrite(a, placed_b, 1).is_err());
    writer.select_overwrite(b, placed_b, 1).unwrap();
    assert_eq!(writer.state().live.mappings[&a], earlier_a);
    assert_eq!(writer.state().live.mappings[&b], placed_b);
    let placed_a = writer.collect(held_a.run()).unwrap().unwrap();
    assert_ne!(placed_a.grain, placed_b.grain);
    assert!(placed_a.birth < placed_b.birth);
    writer.select_overwrite(a, placed_a, 2).unwrap();
    writer.export().unwrap();
    let reopened = admit(&path, &locks, ID, true).unwrap();
    let state = reopened.inspect_metadata(&KEY).unwrap().state;
    assert_eq!(state.live.mappings[&a], placed_a);
    assert_eq!(state.live.mappings[&b], placed_b);
    let mut actual = vec![0; GRAIN_BYTES as usize];
    for (locator, fill) in [(placed_a, 51), (placed_b, 52)] {
        file.read_exact_at(&mut actual, reopened.geometry().data_offset(locator.grain).unwrap()).unwrap();
        assert_eq!(actual.as_slice(), body(fill).as_ref());
        assert_eq!(blake3::hash(&actual).as_bytes(), &locator.digest);
    }
    reopened.export().unwrap();
}

#[test]
fn combined_publication_respects_pins_and_releases_only_after_collection() {
    use super::writer::{ReadAdmission, ReadReply, ReadView, Writer};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    crate::overwrite_arena::seed::create_disposable(&path, "arena-qa-fold", ID, DATASET, &KEY, 5).unwrap();
    let locks = dir.path().join("locks");
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    let a = (InodeKey(2, 1), 0);
    let b = (InodeKey(3, 1), 0);
    let body = |fill| vec![fill; GRAIN_BYTES as usize].into_boxed_slice();
    let place = |w: &mut Writer, key, fill| {
        let work = w.reserve(key, body(fill)).unwrap().unwrap();
        w.collect(work.run()).unwrap().unwrap()
    };
    let first = place(&mut writer, a, 61);
    writer.select_overwrite(a, first, 1).unwrap();
    let ReadAdmission::Ready(pin) = writer.reserve_read(ReadView::Live, a, 0..1).unwrap() else { panic!("hold live pin") };
    let second = place(&mut writer, a, 62);
    writer.select_overwrite(a, second, 2).unwrap();
    let beta = place(&mut writer, b, 63);
    // Even an acknowledged later mapping cannot release the old read pin.
    let done = writer.begin_overwrite(b, beta, 3).unwrap().run();
    assert_eq!(writer.finish_publication(done).unwrap(), None);
    assert!(!writer.has_free_grain());
    assert!(matches!(writer.collect_read(pin.run()).unwrap(), ReadReply::Retry));
    assert_eq!(writer.select_retirement().unwrap(), Some(first.grain));

    let next = place(&mut writer, a, 64);
    assert_eq!(next.grain, first.grain);
    assert!(next.birth > first.birth);
    writer.export().unwrap();

    let path = dir.path().join("fold-member");
    crate::overwrite_arena::seed::create_disposable(&path, "arena-qa-fold", ID, DATASET, &KEY, 6).unwrap();
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    let first = place(&mut writer, a, 71);
    writer.select_overwrite(a, first, 1).unwrap();
    let second = place(&mut writer, a, 72);
    writer.select_overwrite(a, second, 2).unwrap();
    let third = place(&mut writer, b, 73);
    let fourth = place(&mut writer, a, 74);
    let done = writer.begin_overwrite(b, third, 3).unwrap().run();
    assert!(!writer.has_free_grain());
    assert_eq!(writer.state().ranges[&first.grain].birth, first.birth);
    assert_eq!(writer.finish_publication(done).unwrap(), Some(first.grain));
    assert!(writer.has_free_grain());
    assert!(!writer.state().ranges.contains_key(&first.grain));
    assert_eq!(writer.state().live.mappings[&b], third);
    writer.select_overwrite(a, fourth, 4).unwrap();
    writer.export().unwrap();
    let reopened = admit(&path, &locks, ID, true).unwrap();
    let state = reopened.inspect_metadata(&KEY).unwrap().state;
    assert_eq!(state.live.mappings[&b], third);
    assert_eq!(state.live.mappings[&a], fourth);
    assert_eq!(state.retained.unwrap().files.mappings[&a].grain, 0);
    assert!(!state.ranges.contains_key(&first.grain));
    reopened.export().unwrap();
}

#[test]
fn large_grid_reuses_retired_births_before_exhausting_rows() {
    use super::writer::{ReadAdmission, ReadReply, ReadView, Writer};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    crate::overwrite_arena::seed::create_disposable(&path, "arena-qa-row-pressure", ID, DATASET, &KEY, 256).unwrap();
    let locks = dir.path().join("locks");
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    let key = (InodeKey(2, 1), 0);
    let body = |byte| vec![byte; GRAIN_BYTES as usize].into_boxed_slice();
    let mut seen = std::collections::BTreeMap::new();
    let mut folds = 0;
    for i in 1..=144_u8 {
        let work = writer.reserve(key, body(i)).unwrap().expect("retirement rows must turn over");
        let placed = writer.collect(work.run()).unwrap().unwrap();
        let previous = seen.insert(placed.grain, placed.birth);
        if let Some(previous) = previous { assert!(placed.birth > previous); }
        let result = writer.begin_overwrite(key, placed, i64::from(i)).unwrap().run();
        if let Some(freed) = writer.finish_publication(result).unwrap() {
            assert_ne!(freed, placed.grain);
            assert!(freed > 1, "seed grain must stay retained");
            folds += 1;
        }
        assert!(writer.state().retired.len() <= 126);
    }
    assert_eq!(folds, 18);
    assert_eq!(seen.len(), 127, "the writer must reuse earlier destinations");
    writer.export().unwrap();
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    for (view, expected) in [(ReadView::Live, 144), (ReadView::Retained(1), b'A')] {
        let ReadAdmission::Ready(work) = writer.reserve_read(view, key, 0..1).unwrap() else { panic!("recover exact view") };
        let ReadReply::Bytes(reply) = writer.collect_read(work.run()).unwrap() else { panic!("exact read reply") };
        assert_eq!(reply.bytes(), &[expected]);
    }
    writer.export().unwrap();
}

#[test]
fn one_wide_request_funds_two_exact_births_and_advances_one_inode_version() {
    use super::writer::{PairAdmission, ReadAdmission, ReadReply, ReadView, Writer, WritePressure};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    crate::overwrite_arena::seed::create_disposable_layout(&path, "arena-qa-pair", ID, DATASET, &KEY, 8, true).unwrap();
    let locks = dir.path().join("locks");
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    let inode = InodeKey(2, 1);
    let a = (inode, 0);
    let b = (inode, 1);
    let bytes = |x| vec![x; GRAIN_BYTES as usize].into_boxed_slice();
    let pair = |writer: &mut Writer, x| {
        let PairAdmission::Ready([a, b]) = writer.admit_pair(a, [bytes(x), bytes(x + 1)]).unwrap()
        else { panic!("two funded placements") };
        let a = writer.collect(a.run()).unwrap().unwrap();
        let b = writer.collect(b.run()).unwrap().unwrap();
        assert_ne!(a.grain, b.grain);
        assert_eq!(a.birth.0, b.birth.0);
        assert_eq!(a.birth.1 + 1, b.birth.1);
        [a, b]
    };
    assert!(writer.admit_pair(b, [bytes(10), bytes(11)]).is_err());
    let work = writer.reserve(a, bytes(11)).unwrap().unwrap();
    assert!(matches!(writer.admit_pair(a, [bytes(12), bytes(13)]).unwrap(), PairAdmission::Wait(WritePressure::Pending, _)));
    writer.collect(work.cancel()).unwrap();
    let first = pair(&mut writer, 31);
    assert!(writer.begin_overwrite(a, first[0], 1).is_err());
    assert!(writer.accept_placement(a, first[0], 1).is_err());
    assert!(writer.begin_pair(a, [first[1], first[0]], 1).is_err());
    let publish = writer.begin_pair(a, first, 1).unwrap();
    let done = publish.run();
    assert_eq!(writer.state().live.inodes[&inode].data_version, 1);
    writer.finish_publication(done).unwrap();
    assert_eq!(writer.state().live.inodes[&inode].data_version, 2);
    let ReadAdmission::Ready(pin) = writer.reserve_read(ReadView::Live, a, 0..1).unwrap() else { panic!("old live pin") };
    let second = pair(&mut writer, 41);
    let done = writer.begin_pair(a, second, 2).unwrap().run();
    writer.finish_publication(done).unwrap();
    assert!(matches!(writer.admit_pair(a, [bytes(51), bytes(52)]).unwrap(), PairAdmission::Wait(WritePressure::Retirement, _)));
    // Only the other half of the first pair is eligible: the original seed
    // is retained and the first half still has an outstanding read pin.
    let drain = writer.begin_retirement().unwrap().expect("drain the unpinned birth").run();
    assert_eq!(writer.finish_publication(drain).unwrap(), Some(first[1].grain));
    let third = pair(&mut writer, 51);
    assert_eq!(third[0].grain, first[1].grain);
    assert!(third[0].birth > first[1].birth);
    let done = writer.begin_pair(a, third, 3).unwrap().run();
    writer.finish_publication(done).unwrap();
    assert_eq!(writer.state().ranges[&first[0].grain].birth, first[0].birth);
    assert_eq!(writer.state().live.inodes[&inode].data_version, 4);
    assert!(matches!(writer.collect_read(pin.run()).unwrap(), ReadReply::Retry));
    writer.export().unwrap();
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    assert_eq!(writer.state().live.inodes[&inode].data_version, 4);
    for (view, mapping, byte) in [(ReadView::Live, a, 51), (ReadView::Live, b, 52),
        (ReadView::Retained(1), a, b'A'), (ReadView::Retained(1), b, b'C')]
    {
        let ReadAdmission::Ready(read) = writer.reserve_read(view, mapping, 0..1).unwrap() else { panic!("exact reopened grain") };
        let ReadReply::Bytes(reply) = writer.collect_read(read.run()).unwrap() else { panic!("exact reopened reply") };
        assert_eq!(reply.bytes(), &[byte]);
    }
    writer.export().unwrap();
}

#[test]
fn lost_publication_completion_fences_live_admission_even_after_media_selection() {
    use super::writer::{ReadView, Writer};
    let dir = tempfile::tempdir().unwrap();
    let (path, file) = fixture(dir.path());
    install_pair(&file);
    let locks = dir.path().join("locks");
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    let a = (InodeKey(2, 1), 0);
    let b = (InodeKey(3, 1), 0);
    let body = || vec![51; GRAIN_BYTES as usize].into_boxed_slice();
    let work = writer.reserve(a, body()).unwrap().unwrap();
    let placed = writer.collect(work.run()).unwrap().unwrap();
    let publication = writer.begin_overwrite(a, placed, 1).unwrap();
    assert!(writer.verify_sync().is_err());
    assert!(writer.discard(a, placed).is_err());
    drop(publication.run());
    assert!(writer.reserve(b, body()).is_err());
    assert!(writer.reserve_read(ReadView::Live, b, 0..1).is_err());
    writer.export().unwrap();
    let reopened = admit(&path, &locks, ID, true).unwrap();
    assert_eq!(reopened.inspect_metadata(&KEY).unwrap().state.live.mappings[&a], placed);
    reopened.export().unwrap();
}

#[test]
fn a_held_read_blocks_reuse_until_collection_and_cannot_reply_from_the_old_live_view() {
    use super::writer::{ReadAdmission, ReadReply, ReadView, Writer};
    let dir = tempfile::tempdir().unwrap();
    let (path, file) = fixture(dir.path());
    install(&file, Graph::Healthy);
    let locks = dir.path().join("locks");
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    let key = (InodeKey(2, 1), 0);
    let old = writer.state().live.mappings[&key];
    let ReadAdmission::Ready(held) = writer.reserve_read(ReadView::Live, key, 3..17).unwrap() else { panic!("initial live read refused") };
    let ReadAdmission::Ready(snapshot) = writer.reserve_read(ReadView::Retained(1), key, 7..17).unwrap() else { panic!("snapshot read refused") };
    assert!(matches!(writer.reserve_read(ReadView::Live, key, 0..1).unwrap(), ReadAdmission::Wait));
    let body = || vec![0x54; GRAIN_BYTES as usize].into_boxed_slice();
    let write = writer.reserve(key, body()).unwrap().unwrap();
    let placed = writer.collect(write.run()).unwrap().unwrap();
    assert!(matches!(writer.reserve_read(ReadView::Live, key, 0..1).unwrap(), ReadAdmission::Wait));
    writer.select_overwrite(key, placed, 1).unwrap();
    let terminal = held.run();
    // Transfer is done but the pending completion still owns the range.
    assert_eq!(writer.select_retirement().unwrap(), None);
    assert!(matches!(writer.collect_read(terminal).unwrap(), ReadReply::Retry));
    assert_eq!(writer.select_retirement().unwrap(), Some(old.grain));
    let ReadReply::Bytes(snapshot) = writer.collect_read(snapshot.run()).unwrap() else { panic!("immutable snapshot must still reply") };
    assert_eq!(snapshot.bytes(), &[9; 10]);
    let ReadAdmission::Ready(retry) = writer.reserve_read(ReadView::Live, key, 3..17).unwrap() else { panic!("new live read refused") };
    let ReadReply::Bytes(retry) = writer.collect_read(retry.run()).unwrap() else { panic!("current live grain did not reply") };
    assert_eq!(retry.bytes(), &[0x54; 14]);
    // Two delivered replies occupy the byte budget, not the physical pins.
    assert!(matches!(writer.reserve_read(ReadView::Live, key, 0..1).unwrap(), ReadAdmission::Wait));
    drop(snapshot);
    let ReadAdmission::Ready(next) = writer.reserve_read(ReadView::Live, key, 0..1).unwrap() else { panic!("released reply did not return byte credit") };
    assert!(matches!(writer.collect_read(next.cancel()).unwrap(), ReadReply::Cancelled));
    let write = writer.reserve(key, body()).unwrap().unwrap();
    let reused = writer.collect(write.run()).unwrap().unwrap();
    assert_eq!(reused.grain, old.grain);
    assert_ne!(reused.birth, old.birth);
    writer.discard(key, reused).unwrap();
    writer.export().unwrap();
}

#[test]
fn accepted_placement_cannot_be_discarded_and_keeps_its_pin_across_selection() {
    use super::writer::{ReadAdmission, ReadReply, ReadView, Writer};
    let dir = tempfile::tempdir().unwrap();
    let (path, file) = fixture(dir.path());
    install(&file, Graph::Healthy);
    let locks = dir.path().join("locks");
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    let key = (InodeKey(2, 1), 0);
    let old = writer.state().live.mappings[&key];
    let ReadAdmission::Ready(predecessor) = writer.reserve_read(ReadView::Live, key, 0..1).unwrap() else { panic!("hold predecessor") };
    let bytes = || vec![0x63; GRAIN_BYTES as usize].into_boxed_slice();
    let work = writer.reserve(key, bytes()).unwrap().unwrap();
    let placement = writer.collect(work.run()).unwrap().unwrap();
    writer.accept_placement(key, placement, 101).unwrap();
    assert!(writer.accept_placement(key, placement, 102).is_err());
    assert_eq!(writer.live_write_time(key.0), Some(101));
    assert_eq!(writer.state().live.mappings[&key], old);
    assert!(writer.discard(key, placement).is_err());
    assert!(writer.reserve(key, bytes()).unwrap().is_none());
    let ReadAdmission::Ready(replacement) = writer.reserve_read(ReadView::Live, key, 0..1).unwrap() else { panic!("read live replacement") };
    writer.select_overwrite(key, placement, 103).unwrap();
    assert_eq!(writer.state().live.inodes[&key.0].times_ns[1], 101);
    assert_eq!(writer.live_write_time(key.0), None);
    assert!(writer.select_retirement().unwrap().is_none());
    assert!(matches!(writer.collect_read(predecessor.run()).unwrap(), ReadReply::Retry));
    assert_eq!(writer.select_retirement().unwrap(), Some(old.grain));
    let ReadReply::Bytes(reply) = writer.collect_read(replacement.run()).unwrap() else { panic!("same locator remains current") };
    assert_eq!(reply.bytes(), &[0x63]);
    drop(reply);
    let ReadAdmission::Ready(snapshot) = writer.reserve_read(ReadView::Retained(1), key, 0..1).unwrap() else { panic!("read retained birth") };
    let ReadReply::Bytes(reply) = writer.collect_read(snapshot.run()).unwrap() else { panic!("retained birth remains current") };
    assert_eq!(reply.bytes(), &[9]);
    writer.export().unwrap();
}

#[test]
fn cancellation_keeps_custody_and_corruption_cannot_return_a_clipped_slice() {
    use super::writer::{ReadAdmission, ReadReply, ReadView, Writer};
    let dir = tempfile::tempdir().unwrap();
    let (path, file) = fixture(dir.path());
    install(&file, Graph::Healthy);
    let locks = dir.path().join("locks");
    let mut member = Some(admit(&path, &locks, ID, false).unwrap());
    let mut writer = Writer::start(&mut member, &KEY).unwrap();
    let key = (InodeKey(2, 1), 0);
    assert!(writer.reserve_read(ReadView::Live, key, 0..(GRAIN_BYTES as usize + 1)).is_err());
    let ReadAdmission::Ready(cancelled) = writer.reserve_read(ReadView::Live, key, 0..1).unwrap() else { panic!("read refused") };
    let terminal = cancelled.cancel();
    let record = File::open(locks.join(hex_uuid(&ID.pool))).unwrap();
    let probe = || rustix::fs::flock(&record, rustix::fs::FlockOperation::NonBlockingLockExclusive);
    assert_eq!(probe(), Err(rustix::io::Errno::WOULDBLOCK));
    assert!(matches!(writer.collect_read(terminal).unwrap(), ReadReply::Cancelled));
    let ReadAdmission::Ready(damaged) = writer.reserve_read(ReadView::Live, key, 0..1).unwrap() else { panic!("read refused") };
    let geometry = Geometry::from_member_bytes(CAPACITY, POOL_LABEL_SIZE as u64).unwrap();
    let grain = writer.state().live.mappings[&key].grain;
    file.write_all_at(&[0x09], geometry.data_offset(grain).unwrap() + GRAIN_BYTES - 1).unwrap();
    assert!(matches!(writer.collect_read(damaged.run()), Err(error) if error.to_string().contains("arena grain digest differs")));
    writer.export().unwrap();
}

#[cfg(target_os = "linux")]
mod host;
