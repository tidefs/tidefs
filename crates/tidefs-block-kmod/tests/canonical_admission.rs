// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]
use std::{fs, os::unix::fs::FileExt};
use tidefs_block_kmod::raw_block_file::{RawBlockFile, RawOpenError};
use tidefs_local_member::{AttachedVolume, DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};

#[test]
fn raw_backend_refuses_live_canonical_artifacts_and_the_remaining_backup_witness() {
    let d = tempfile::tempdir().unwrap();
    let m = d.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 48 * 4096;
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let vol = DatasetId([4; 16]);
    let mut p = LocalPool::create_new(&m, id, size).unwrap();
    p.create_volume(vol, 8192).unwrap();
    p.write_volume(vol, 0, b"held through raw probe").unwrap();
    drop(p);
    let mut v = AttachedVolume::open(&m, id, vol, 0).unwrap();
    let stamp = v.flush().unwrap();
    let refuse = |p: &std::path::Path| {
        assert!(matches!(
            RawBlockFile::open(p, 512),
            Err(RawOpenError::ReservedFormat)
        ))
    };
    let before = fs::read(&m).unwrap();
    refuse(&m);
    assert_eq!(fs::read(&m).unwrap(), before);
    // Recognizable signatures are a veto even without a complete pack body.
    let pack = d.path().join("pack-signature");
    let mut bytes = [0; 4096];
    for tag in [b"TIDEPK01", b"TIDEPXI1"] {
        bytes[..8].copy_from_slice(tag);
        fs::write(&pack, bytes).unwrap();
        refuse(&pack);
        assert_eq!(fs::read(&pack).unwrap(), bytes);
    }
    assert_eq!(v.read(0, 22).unwrap(), b"held through raw probe");
    assert_eq!(v.flush().unwrap(), stamp);
    drop(v);
    // Isolate each real backup witness on a disposable copy. No working
    // member or original pack is modified to perform these refusal checks.
    let shadow = d.path().join("only-backup");
    let f = fs::File::create(&shadow).unwrap();
    f.set_len(size).unwrap();
    for i in [0, 4096, 8192] {
        let off = size - LABEL_AREA_BYTES + i;
        let row = &before[off as usize..off as usize + 512];
        assert!(row.starts_with(b"TIDEMEM\0") || row.starts_with(b"TIDEROOT"));
        f.write_all_at(row, off).unwrap();
        refuse(&shadow);
        f.write_all_at(&[0; 512], off).unwrap();
    }
    assert!(RawBlockFile::open(&shadow, 512).is_ok());
}
