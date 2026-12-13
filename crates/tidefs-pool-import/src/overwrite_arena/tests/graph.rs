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
    let logical_at = |slot, grain, birth, digest| {
        let mut bytes = row::<88>(&[2, 1, 0, grain, 1, birth, GRAIN_BYTES]);
        bytes[56..].fill(digest);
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
    let geometry = Geometry::from_member_bytes(CAPACITY, POOL_LABEL_SIZE as u64).unwrap();
    let mut choice = Choice { generation: 2, root: ArenaRef { sequence: 80, ..reference(9) }, predecessor: [0x33; 32] };
    choice.root = root.encode(ID, geometry, choice, &mut frame).unwrap();
    store(file, choice.root, &frame);
    choice.encode(&KEY, ID, &mut frame).unwrap();
    for offset in SELECTOR_OFFSETS { file.write_all_at(&frame, offset).unwrap(); }
    file.sync_data().unwrap();
    (choice, root, frame)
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
        assert!(!epoch.state.pages.contains(&old.root));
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
        assert!(!epoch.state.pages.contains(&next.root));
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
