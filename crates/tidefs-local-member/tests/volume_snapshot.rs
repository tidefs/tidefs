// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]
use std::{fs::OpenOptions, os::unix::fs::FileExt};
use tidefs_canonical_frame::FRAME_BYTES;
use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, MemberReader, LABEL_AREA_BYTES};

#[test]
fn interrupted_rollback_selects_entire_volume_and_keeps_snapshot_pinned() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let vol = DatasetId([5; 16]);
    let snap = [6; 16];
    let block = FRAME_BYTES as u64;
    let size = 2 * LABEL_AREA_BYTES + 80 * block;
    let mut p = LocalPool::create_new(&path, id, size).unwrap();
    p.create_volume(vol, 4 * block).unwrap();
    p.write_volume(vol, block - 4, b"captured").unwrap();
    drop(p);
    LocalPool::snapshot_volume_offline(&path, id, 0, vol, snap).unwrap();
    let mut p = LocalPool::import(&path, id, 0).unwrap();
    let floor = p.write_volume(vol, block - 4, b"modified").unwrap();
    drop(p);
    // Rollback publishes takeover then its new catalog. Final publication
    // rotates into the old floor's parity. Reconstruct cuts from real sectors.
    let rel = (1 + floor.generation.get() % 2) * block;
    let backup = size - LABEL_AREA_BYTES + rel;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let read = |pos| {
        let mut b = [0; FRAME_BYTES];
        file.read_exact_at(&mut b, pos).unwrap();
        b
    };
    let old = read(rel);
    assert_eq!(old, read(backup));
    let tip =
        LocalPool::rollback_volume_offline(&path, id, floor.generation.get(), vol, snap).unwrap();
    assert_eq!(tip.generation.get(), floor.generation.get() + 2);
    let new = read(rel);
    assert_eq!(new, read(backup));
    let mut torn = new;
    torn[FRAME_BYTES - 32..].copy_from_slice(&old[FRAME_BYTES - 32..]);
    for (primary, other, g, bytes) in [
        (&old, &old, tip.generation.get() - 1, b"modified"),
        (&old, &torn, tip.generation.get() - 1, b"modified"),
        (&old, &new, tip.generation.get(), b"captured"),
        (&torn, &new, tip.generation.get(), b"captured"),
    ] {
        file.write_all_at(primary, rel).unwrap();
        file.write_all_at(other, backup).unwrap();
        file.sync_all().unwrap();
        let r = MemberReader::open(&path, id).unwrap();
        let view = r.recover_pool(floor.generation.get()).unwrap();
        assert_eq!(view.stamp().generation.get(), g);
        assert_eq!(&view.read_volume(vol, block - 4, 8).unwrap(), bytes);
        assert_eq!(
            view.read_volume_snapshot(vol, snap, block - 4, 8).unwrap(),
            b"captured"
        );
    }
}
