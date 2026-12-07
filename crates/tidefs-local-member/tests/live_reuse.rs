// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]
use tidefs_canonical_frame::{DatasetId, FRAME_BYTES};
use tidefs_local_member::{
    AttachedVolume, Error, LocalPool, MemberIdentity, MemberReader, LABEL_AREA_BYTES,
};
const B: u64 = FRAME_BYTES as u64;
const ID: MemberIdentity = MemberIdentity {
    pool: [7; 16],
    member: [8; 16],
};
const FS: DatasetId = DatasetId([4; 16]);
const VOL: DatasetId = DatasetId([3; 16]);
#[test]
fn full_member_reuses_bytes_without_reopening_the_attachment() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 30 * B;
    let mut p = LocalPool::create_reclaimable(&path, ID, size).unwrap();
    p.create_volume(VOL, B).unwrap();
    drop(p);
    let mut v = AttachedVolume::open(&path, ID, VOL, 0).unwrap();
    let mut cleanings = 0;
    let mut prior = 0u32;
    for i in 1..=96u32 {
        let b = i.to_le_bytes();
        if let Err(e) = v.write(0, &b) {
            assert!(matches!(e, Error::NoSpace));
            let stamp = v.flush().unwrap();
            assert_eq!(v.read(0, 4).unwrap(), prior.to_le_bytes());
            assert!(v.reclaim_live_frames(16).unwrap() >= 4);
            assert_eq!(v.flush().unwrap(), stamp);
            v.write(0, &b).unwrap();
            cleanings += 1;
        }
        assert_eq!(v.read(0, 4).unwrap(), b);
        prior = i;
    }
    assert!(cleanings > 1);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), size);
    let stamp = v.flush().unwrap();
    drop(v);
    let r = MemberReader::open(&path, ID).unwrap();
    let view = r.recover_pool(stamp.generation.get()).unwrap();
    assert_eq!(view.stamp(), stamp);
    assert_eq!(view.read_volume(VOL, 0, 4).unwrap(), 96u32.to_le_bytes());
}

#[test]
fn detached_handle_protects_its_physical_frame_after_all_naming_roots_rotate() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_reclaimable(&path, ID, 2 * LABEL_AREA_BYTES + 56 * B).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"dst", b"must survive").unwrap();
    let old = p.open_file(FS, b"dst").unwrap();
    p.create_file(FS, b"tmp", b"replacement").unwrap();
    p.rename_file(FS, b"tmp", b"dst").unwrap();
    let current = p.open_file(FS, b"dst").unwrap();
    let mut cleaned = false;
    for i in 0..64u32 {
        let bytes = i.to_le_bytes();
        match p.set_file_contents(FS, b"dst", &bytes) {
            Ok(_) => (),
            Err(Error::NoSpace) => {
                assert!(p.reclaim_live_frames(24).unwrap() >= 5);
                p.set_file_contents(FS, b"dst", &bytes).unwrap();
                cleaned = true;
            }
            Err(e) => panic!("{e:?}"),
        }
        assert_eq!(p.read_handle(&old).unwrap(), b"must survive");
        assert_eq!(p.read_handle(&current).unwrap(), bytes);
    }
    assert!(cleaned);
    p.close_file(old).unwrap();
    p.close_file(current).unwrap();
}

#[test]
fn a_cut_after_overwriting_recycled_slots_keeps_both_recoverable_histories_intact() {
    use std::{fs::OpenOptions, os::unix::fs::FileExt};
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    // Bootstrap (3), volume creation (3), then exactly six four-frame writes.
    let size = 2 * LABEL_AREA_BYTES + 30 * B;
    let mut p = LocalPool::create_reclaimable(&path, ID, size).unwrap();
    p.create_volume(VOL, B).unwrap();
    for i in 1..=6u8 {
        p.write_volume(VOL, 0, &[i]).unwrap();
    }
    let view = p.view().unwrap();
    let before = view.stamp();
    assert_eq!(view.remaining_append_bytes(), 0);
    assert!(matches!(p.write_volume(VOL, 0, b"X"), Err(Error::NoSpace)));
    assert_eq!(p.reclaim_live_frames(4).unwrap(), 4);
    let raw = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let primary = (1 + (before.generation.get() + 1) % 2) * B;
    let backup = size - LABEL_AREA_BYTES + primary;
    let mut prior = [0; FRAME_BYTES];
    raw.read_exact_at(&mut prior, primary).unwrap();
    let after = p.write_volume(VOL, 0, b"X").unwrap();
    drop(p);
    let mut next = [0; FRAME_BYTES];
    raw.read_exact_at(&mut next, primary).unwrap();
    // Reconstruct the two publication boundaries on the post-reuse image.
    // Nothing restores the old arena contents. Backup is written first.
    for (a, b, stamp, byte) in [
        (&prior, &prior, before, 6),
        (&prior, &next, after, b'X'),
        (&next, &next, after, b'X'),
    ] {
        raw.write_all_at(a, primary).unwrap();
        raw.write_all_at(b, backup).unwrap();
        raw.sync_all().unwrap();
        let r = MemberReader::open(&path, ID).unwrap();
        let view = r.recover_pool(before.generation.get()).unwrap();
        assert_eq!(view.stamp(), stamp);
        assert_eq!(view.read_volume(VOL, 0, 1).unwrap(), [byte]);
    }
}
