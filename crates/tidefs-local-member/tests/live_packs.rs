// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, FileExt},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use tidefs_canonical_frame::{DatasetId, FRAME_BYTES, MAX_PAYLOAD};
use tidefs_local_member::{
    AttachedVolume, Error, LocalPool, MemberIdentity, PackDirectory, PackTarget, PackWorker,
    PackedVolume, LABEL_AREA_BYTES,
};
const B: u64 = FRAME_BYTES as u64;
const ID: MemberIdentity = MemberIdentity {
    pool: [7; 16],
    member: [8; 16],
};
const V: DatasetId = DatasetId([4; 16]);

#[test]
fn idle_follow_worker_refreshes_after_a_write() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("member");
    let backing = tmp.path().join("packs");
    fs::DirBuilder::new().mode(0o700).create(&backing).unwrap();
    let mut pool = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 128 * B).unwrap();
    pool.create_volume(V, 4 * B).unwrap();
    pool.write_volume(V, 0, &[0x35; MAX_PAYLOAD]).unwrap();
    drop(pool);
    let volume = Arc::new(Mutex::new(AttachedVolume::open(&path, ID, V, 0).unwrap()));
    let worker = PackWorker::start(
        &volume,
        Arc::new(PackDirectory::open(&backing).unwrap()),
        PackTarget::from_bytes(2 * B).unwrap(),
        true,
    )
    .unwrap();

    let wait_for_cut = |cut| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while volume.lock().unwrap().packed_root() != Some(cut) {
            assert!(Instant::now() < deadline, "{:?}", worker.progress());
            thread::sleep(Duration::from_millis(10));
        }
    };
    let before = volume.lock().unwrap().flush().unwrap();
    wait_for_cut(before);
    // Let the worker enter its idle poll before publishing a new root.
    thread::sleep(Duration::from_millis(300));
    let data = [0x73; MAX_PAYLOAD];
    let after = {
        let mut v = volume.lock().unwrap();
        v.write(0, &data).unwrap();
        v.flush().unwrap()
    };
    assert_ne!(before, after);
    wait_for_cut(after);
    assert_eq!(AttachedVolume::read_shared(&volume, 0, data.len()).unwrap(), data);
    assert!(worker.finish().unwrap().error.is_none());
    drop(volume);
    let mut reopened = AttachedVolume::open(&path, ID, V, 0).unwrap();
    assert_eq!(reopened.read(0, data.len()).unwrap(), data);
}

fn copy(
    v: &mut AttachedVolume,
    dir: Arc<PackDirectory>,
    target: u64,
    old: Option<&PackedVolume>,
) -> PackedVolume {
    let mut job = v.plan_pack_copy(dir).unwrap();
    let target = PackTarget::from_bytes(target).unwrap();
    while let Some(batch) = job.stage(v, target, 8, old).unwrap() {
        let sealed = batch.seal().unwrap();
        job.accept(v, sealed).unwrap();
    }
    job.finish(v).unwrap()
}
#[test]
fn a_live_volume_coalesces_verified_data_and_an_older_reader_keeps_its_layout() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let backing = t.path().join("packs");
    fs::DirBuilder::new().mode(0o700).create(&backing).unwrap();
    let dir = Arc::new(PackDirectory::open(&backing).unwrap());
    use tidefs_local_member::PackRetirement as Retirement;
    assert!(matches!(
        PackDirectory::open(&backing),
        Err(Error::MemberBusy)
    ));
    let sentinel = backing.join(format!("{}.tpack", "0".repeat(64)));
    fs::write(&sentinel, b"not ours").unwrap();
    let mut p = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 128 * B).unwrap();
    p.create_volume(V, 8 * B).unwrap();
    drop(p);
    let mut v = AttachedVolume::open(&path, ID, V, 0).unwrap();
    let data: Vec<_> = (0..4 * MAX_PAYLOAD).map(|i| (1 + i % 251) as u8).collect();
    v.write(0, &data).unwrap();
    let small = copy(&mut v, dir.clone(), 2 * B, None);
    assert_eq!(small.placements().count(), 4);
    for (_, r) in small.placements() {
        assert_eq!(r.slot(), 0);
        assert_eq!(
            fs::metadata(backing.join(r.pack().name())).unwrap().len(),
            2 * B
        )
    }
    v.install_pack_copy(small.clone()).unwrap();
    assert_eq!(v.read(0, data.len()).unwrap(), data);
    assert_eq!(v.pack_read_counts(), (4, 0));
    let mut stale = v.plan_pack_copy(dir.clone()).unwrap();
    let target = PackTarget::from_bytes(4 * B).unwrap();
    let staged = stale
        .stage(&mut v, target, 2, Some(&small))
        .unwrap()
        .unwrap();
    v.write(0, b"edit").unwrap();
    let sealed = staged.seal().unwrap();
    assert!(matches!(
        stale.accept(&v, sealed),
        Err(Error::StalePackCopy)
    ));
    assert!(matches!(
        v.install_pack_copy(small.clone()),
        Err(Error::StalePackCopy)
    ));
    let mut updated = data.clone();
    updated[..4].copy_from_slice(b"edit");
    assert_eq!(v.read(0, data.len()).unwrap(), updated);
    assert_eq!(v.pack_read_counts(), (7, 0));
    let new = copy(&mut v, dir.clone(), 4 * B, Some(&small));
    let places: Vec<_> = new.placements().map(|(_, r)| r).collect();
    assert_eq!(places[0].pack(), places[2].pack());
    assert_ne!(places[2].pack(), places[3].pack());
    assert_eq!(places[2].slot(), 2);
    assert_eq!(
        fs::metadata(backing.join(places[0].pack().name()))
            .unwrap()
            .len(),
        4 * B
    );
    v.install_pack_copy(new.clone()).unwrap();
    assert_eq!(new.read(0, data.len()).unwrap(), updated);
    assert_eq!(small.read(0, data.len()).unwrap(), data);
    assert_eq!(v.read(0, data.len()).unwrap(), updated);
    assert_eq!(v.pack_read_counts(), (11, 0));
    assert_eq!(v.read(5 * B, 4).unwrap(), [0; 4]);
    // The failed stale receipt was sealed, but never installed. Only that
    // object can be retired while the original read view is still pinned.
    assert_eq!(
        dir.retire_one().unwrap(),
        Retirement::Unlinked { bytes: 3 * B }
    );
    assert_eq!(dir.retire_one().unwrap(), Retirement::Idle);
    let pinned = small.placements().next().unwrap().1;
    let oldpaths: Vec<_> = small
        .placements()
        .map(|(_, r)| backing.join(r.pack().name()))
        .collect();
    assert_eq!(small.read(0, data.len()).unwrap(), data);
    assert!(oldpaths.iter().all(|p| p.exists()));
    // Keep an individual frame receipt past replacement and view release. A
    // same-name replacement and an extra hard link must both be left alone.
    drop(small);
    fs::rename(&oldpaths[1], t.path().join("moved-owned")).unwrap();
    fs::write(&oldpaths[1], b"replacement").unwrap();
    fs::hard_link(&oldpaths[2], t.path().join("extra-link")).unwrap();
    let mut refused = 0;
    let mut removed = 0;
    loop {
        match dir.retire_one().unwrap() {
            Retirement::Refused => refused += 1,
            Retirement::Unlinked { bytes } => {
                assert_eq!(bytes, 2 * B);
                removed += 1
            }
            Retirement::Idle => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!((refused, removed), (2, 1));
    assert_eq!(fs::read(&oldpaths[1]).unwrap(), b"replacement");
    assert!(oldpaths[2].exists());
    assert!(!oldpaths[3].exists());
    assert_eq!(dir.read(&pinned).unwrap(), data[..MAX_PAYLOAD]);
    drop(pinned);
    assert_eq!(
        dir.retire_one().unwrap(),
        Retirement::Unlinked { bytes: 2 * B }
    );
    assert!(!oldpaths[0].exists());
    assert_eq!(fs::read(sentinel).unwrap(), b"not ours");
    assert_eq!(v.read(0, 4).unwrap(), b"edit");
    let obj = backing.join(places[0].pack().name());
    fs::OpenOptions::new()
        .write(true)
        .open(&obj)
        .unwrap()
        .write_all_at(&[0x5a], B + 64)
        .unwrap();
    assert!(new.read(0, 4).is_err());
    assert_eq!(v.read(0, 4).unwrap(), b"edit");
    assert_eq!(v.pack_read_counts(), (12, 1));
    fs::remove_file(obj).unwrap();
    assert_eq!(v.read(0, 4).unwrap(), b"edit");
    assert_eq!(v.pack_read_counts(), (12, 2));
    v.write(0, b"next").unwrap();
    v.flush().unwrap();
    drop(v);
    assert_eq!(dir.retire_one().unwrap(), Retirement::Idle);
}
