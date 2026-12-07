// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]
use std::fs;
use tidefs_local_member::{
    AttachedVolume, DatasetId, Error, LocalPool, MemberIdentity, ReadOnlyVolume, LABEL_AREA_BYTES,
};

#[test]
fn shared_exports_bind_one_verified_volume_and_never_advance_the_root() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("member");
    let id = MemberIdentity {
        pool: [1; 16],
        member: [2; 16],
    };
    let (a, b) = (DatasetId([3; 16]), DatasetId([4; 16]));
    let mut pool = LocalPool::create_new(&p, id, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
    let files = DatasetId([6; 16]);
    pool.create_filesystem(files).unwrap();
    pool.create_volume(a, 12288).unwrap();
    pool.create_volume(b, 8192).unwrap();
    pool.write_volume(a, 3999, &[0x35; 120]).unwrap();
    let stamp = pool.write_volume(b, 3999, &[0x8e; 120]).unwrap();
    assert!(matches!(
        ReadOnlyVolume::open(&p, id, a, 0),
        Err(Error::MemberBusy)
    ));
    drop(pool);
    let saved = fs::read(&p).unwrap();
    let floor = stamp.generation.get();
    assert!(matches!(
        ReadOnlyVolume::open(&p, id, a, floor + 1),
        Err(Error::RootBelowFloor)
    ));
    assert!(matches!(
        ReadOnlyVolume::open(&p, id, DatasetId([5; 16]), 0),
        Err(Error::VolumeNotFound)
    ));
    assert!(matches!(
        ReadOnlyVolume::open(&p, id, files, floor),
        Err(Error::ExpectedVolume)
    ));
    let ra = ReadOnlyVolume::open(&p, id, a, floor).unwrap();
    let rb = ReadOnlyVolume::open(&p, id, b, floor).unwrap();
    assert_eq!((ra.stamp(), rb.stamp()), (stamp, stamp));
    assert_eq!((ra.capacity(), rb.capacity()), (12288, 8192));
    assert_eq!(ra.read(3999, 120).unwrap(), [0x35; 120]);
    assert_eq!(rb.read(3999, 120).unwrap(), [0x8e; 120]);
    assert_eq!(ra.read(8192, 4096).unwrap(), [0; 4096]);
    assert!(matches!(ra.read(12288, 1), Err(Error::InvalidVolume)));
    assert!(matches!(ra.read(0, usize::MAX), Err(Error::ProfileLimit)));
    assert!(matches!(
        AttachedVolume::open(&p, id, a, floor),
        Err(Error::MemberBusy)
    ));
    drop(ra);
    assert!(matches!(
        AttachedVolume::open(&p, id, a, floor),
        Err(Error::MemberBusy)
    ));
    drop(rb);
    assert_eq!(fs::read(&p).unwrap(), saved);
    let mut writer = AttachedVolume::open(&p, id, a, floor).unwrap();
    assert!(writer.flush().unwrap().generation.get() > floor);
    assert_eq!(writer.read(3999, 120).unwrap(), [0x35; 120]);
}
