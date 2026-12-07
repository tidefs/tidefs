// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::FileExt,
    path::Path,
    process::{Command, Stdio},
};
use tidefs_canonical_frame::{DatasetId, FRAME_BYTES};
use tidefs_local_member::{Error, LocalPool, MemberIdentity, MemberReader, LABEL_AREA_BYTES};
const B: u64 = FRAME_BYTES as u64;
const ID: MemberIdentity = MemberIdentity {
    pool: [7; 16],
    member: [8; 16],
};
const V: DatasetId = DatasetId([3; 16]);
fn size(slots: u64) -> u64 {
    2 * LABEL_AREA_BYTES + slots * B
}
fn raw(path: &Path) -> File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap()
}
fn sector(f: &File, offset: u64) -> [u8; FRAME_BYTES] {
    let mut b = [0; FRAME_BYTES];
    f.read_exact_at(&mut b, offset).unwrap();
    b
}

#[test]
fn competing_process_is_excluded_until_the_owner_dies() {
    // Re-enter this one test as the owner. Its stdout marker means import AND
    // write returned, not just that the process started. stdin EOF unblocks it
    // if the parent fails before sending SIGKILL.
    let arg = "TIDEFS_TEST_LOCAL_OWNER_MEMBER";
    if let Some(path) = std::env::var_os(arg) {
        let path = Path::new(&path);
        // Never import an externally supplied existing image as a test fixture.
        let mut initial = LocalPool::create_new(path, ID, size(32)).unwrap();
        initial.create_volume(V, B).unwrap();
        drop(initial);
        let mut p = LocalPool::import(path, ID, 2).unwrap();
        p.write_volume(V, 0, b"held by child").unwrap();
        println!("TIDEFS-OWNER-READY");
        std::io::stdout().flush().unwrap();
        let _ = std::io::stdin().read_exact(&mut [0]);
        drop(p);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let alias = dir.path().join("another-name");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "competing_process_is_excluded_until_the_owner_dies",
            "--nocapture",
        ])
        .env(arg, &path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let ready = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .any(|s| s.contains("TIDEFS-OWNER-READY"));
    assert!(ready);
    fs::hard_link(&path, &alias).unwrap();
    assert!(matches!(
        LocalPool::import(&alias, ID, 0),
        Err(Error::MemberBusy)
    ));
    assert!(matches!(
        MemberReader::open(&path, ID),
        Err(Error::MemberBusy)
    ));
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    let a = MemberReader::open(&path, ID).unwrap();
    let b = MemberReader::open(&alias, ID).unwrap();
    let child_stamp = a.recover_pool(0).unwrap().stamp();
    assert_eq!(b.recover_root(0).unwrap().stamp, child_stamp);
    drop(a);
    assert!(matches!(
        LocalPool::import(&path, ID, 0),
        Err(Error::MemberBusy)
    ));
    drop(b);
    let mut successor = LocalPool::import(&alias, ID, child_stamp.generation.get()).unwrap();
    assert_eq!(
        successor.view().unwrap().stamp().generation.get(),
        child_stamp.generation.get() + 1
    );
    assert_eq!(
        successor.view().unwrap().read_volume(V, 0, 13).unwrap(),
        b"held by child"
    );
    let final_stamp = successor.write_volume(V, 8, b"owner").unwrap();
    drop(successor);
    let m = MemberReader::open(&path, ID).unwrap();
    assert_eq!(
        m.recover_pool(final_stamp.generation.get())
            .unwrap()
            .read_volume(V, 0, 13)
            .unwrap(),
        b"held by owner"
    );
}

#[test]
fn reserves_unpublished_frames_and_torn_bytes_even_after_a_second_import_cut() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let sz = size(96);
    let mut p = LocalPool::create_new(&path, ID, sz).unwrap();
    let old = p.create_volume(V, B).unwrap();
    let frontier = sz - LABEL_AREA_BYTES - p.view().unwrap().remaining_append_bytes();
    let delta = (1 + (old.generation.get() + 1) % 2) * B;
    let f = raw(&path);
    let descriptors = [sector(&f, delta), sector(&f, sz - LABEL_AREA_BYTES + delta)];
    // Save the old descriptors, then cut BOTH copies of the new root off: the
    // genuine data/map/metadata still occupy the purportedly free suffix.
    p.write_volume(V, 0, b"not committed in this image")
        .unwrap();
    drop(p);
    for (off, s) in [delta, sz - LABEL_AREA_BYTES + delta]
        .into_iter()
        .zip(&descriptors)
    {
        f.write_all_at(s, off).unwrap();
    }
    let torn = frontier + 35 * B;
    f.write_all_at(b"torn", torn + 17).unwrap();
    f.sync_all().unwrap();
    let mut original = vec![0; 36 * FRAME_BYTES];
    f.read_exact_at(&mut original, frontier).unwrap();
    assert!(original.iter().any(|b| *b != 0));
    let owner = LocalPool::import(&path, ID, old.generation.get()).unwrap();
    let view = owner.view().unwrap();
    assert_eq!(view.read_volume(V, 0, 3).unwrap(), [0; 3]);
    assert_eq!(
        view.remaining_append_bytes(),
        sz - LABEL_AREA_BYTES - (torn + 2 * B)
    );
    drop(owner);
    // Reconstruct another interruption after the recovery allocator reached
    // the file but BEFORE its root was published. Do not reuse that frame either.
    let abandoned_allocator = sector(&f, torn + B);
    assert!(abandoned_allocator.iter().any(|b| *b != 0));
    for (off, s) in [delta, sz - LABEL_AREA_BYTES + delta]
        .into_iter()
        .zip(&descriptors)
    {
        f.write_all_at(s, off).unwrap();
    }
    f.sync_all().unwrap();
    let mut again = LocalPool::import(&path, ID, old.generation.get()).unwrap();
    assert_eq!(
        again.view().unwrap().remaining_append_bytes(),
        sz - LABEL_AREA_BYTES - (torn + 3 * B)
    );
    let stamp = again.write_volume(V, 0, b"new").unwrap();
    drop(again);
    let mut after = vec![0; original.len()];
    f.read_exact_at(&mut after, frontier).unwrap();
    assert_eq!(after, original);
    assert_eq!(sector(&f, torn + B), abandoned_allocator);
    let m = MemberReader::open(&path, ID).unwrap();
    assert_eq!(
        m.recover_pool(stamp.generation.get())
            .unwrap()
            .read_volume(V, 0, 4)
            .unwrap(),
        b"new\0"
    );
}

#[test]
fn lone_new_backup_is_replicated_before_the_successor_rotates_slots() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("member");
    let sz = size(20);
    let mut p = LocalPool::create_new(&path, ID, sz).unwrap();
    p.create_volume(V, B).unwrap();
    let f = raw(&path);
    let pos = 2 * B;
    let old = sector(&f, pos);
    let latest = p.write_volume(V, 0, b"backup published").unwrap();
    drop(p);
    let new = sector(&f, pos);
    assert_ne!(old, new);
    f.write_all_at(&old, pos).unwrap();
    f.sync_all().unwrap();
    let p = LocalPool::import(&path, ID, latest.generation.get()).unwrap();
    assert_eq!(
        p.view().unwrap().read_volume(V, 0, 16).unwrap(),
        b"backup published"
    );
    assert_eq!(sector(&f, pos), new);
    assert_eq!(sector(&f, sz - LABEL_AREA_BYTES + pos), new);
}

#[test]
fn refused_import_does_not_change_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let sz = size(12);
    let mut p = LocalPool::create_new(&path, ID, sz).unwrap();
    let g = p.create_volume(V, B).unwrap();
    drop(p);
    let f = raw(&path);
    f.write_all_at(b"x", sz - LABEL_AREA_BYTES - 1).unwrap();
    f.sync_all().unwrap();
    let image = fs::read(&path).unwrap();
    assert!(matches!(
        LocalPool::import(&path, ID, g.generation.get() + 1),
        Err(Error::RootBelowFloor)
    ));
    assert!(matches!(
        LocalPool::import(&path, ID, 0),
        Err(Error::NoSpace)
    ));
    assert_eq!(fs::read(&path).unwrap(), image);
    let m = MemberReader::open(&path, ID).unwrap();
    assert_eq!(m.recover_pool(0).unwrap().stamp(), g);
}

#[test]
fn bank_width_requires_two_valid_agreeing_labels_before_import() {
    use tidefs_local_member::MemberFormat;
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("bank");
    let len = size(16);
    for count in [0, 1, 17, 255] {
        assert!(matches!(
            LocalPool::create_pack_bank(&path, ID, len, count),
            Err(Error::InvalidCapacity)
        ));
        assert!(!path.exists());
    }
    drop(LocalPool::create_pack_bank(&path, ID, len, 16).unwrap());
    assert_eq!(
        MemberReader::scan_labels(&path).unwrap().1,
        MemberFormat::PackBank
    );
    let f = raw(&path);
    let backup = len - LABEL_AREA_BYTES;
    let original = sector(&f, 0);
    assert_eq!(original[10], 16);
    assert_eq!(sector(&f, backup), original);
    let label = |fmt: u16, n: u8| {
        let mut bytes = original;
        bytes[8..10].copy_from_slice(&fmt.to_le_bytes());
        bytes[10] = n;
        let h = blake3::hash(&bytes[..FRAME_BYTES - 32]);
        bytes[FRAME_BYTES - 32..].copy_from_slice(h.as_bytes());
        bytes
    };
    for (a, b) in [
        (label(5, 2), original),
        (label(5, 1), label(5, 1)),
        (label(5, 17), label(5, 17)),
        (label(4, 2), label(4, 2)),
    ] {
        f.write_all_at(&a, 0).unwrap();
        f.write_all_at(&b, backup).unwrap();
        assert!(matches!(
            MemberReader::scan_labels(&path),
            Err(Error::LabelMismatch { .. })
        ));
    }
}

#[test]
fn member_modes_share_one_label_encoding_and_refuse_unknown_configuration() {
    use tidefs_local_member::MemberFormat::*;
    let scratch = tempfile::tempdir().unwrap();
    let len = size(24);
    for (n, mode, slots, reuse, redo) in [
        (0, AppendOnly, 0, 0, 0),
        (1, Reclaimable, 0, 1, 0),
        (2, ExternalVolume, 1, 1, 0),
        (3, PackBank, 2, 1, 0),
        (4, PackBank, 16, 1, 0),
        (5, Replayable, 0, 1, 1),
    ] {
        let path = scratch.path().join(n.to_string());
        let pool = match mode {
            AppendOnly => LocalPool::create_new(&path, ID, len),
            Reclaimable => LocalPool::create_reclaimable(&path, ID, len),
            Replayable => LocalPool::create_replayable(&path, ID, len),
            ExternalVolume => LocalPool::create_external_volume_member(&path, ID, len),
            PackBank => LocalPool::create_pack_bank(&path, ID, len, slots),
        }
        .unwrap();
        drop(pool);
        assert_eq!(MemberReader::scan_labels(&path).unwrap(), (ID, mode));
        let f = raw(&path);
        let backup = len - LABEL_AREA_BYTES;
        let label = sector(&f, 0);
        assert_eq!(sector(&f, backup), label);
        assert_eq!(&label[8..16], &[1, 0, slots, reuse, redo, 0, 0, 0]);
        // Even two matching, correctly hashed labels cannot authorize a
        // superseded version, pack slots without reuse, or unknown flags.
        for field in [
            [2, 0, 0, 0, 0, 0, 0, 0],
            [4, 0, 0, 0, 0, 0, 0, 0],
            [5, 0, 2, 0, 0, 0, 0, 0],
            [1, 0, 1, 0, 0, 0, 0, 0],
            [1, 0, 17, 1, 0, 0, 0, 0],
            [1, 0, 2, 3, 0, 0, 0, 0],
            [1, 0, 2, 1, 1, 0, 0, 0],
            [1, 0, 0, 1, 2, 0, 0, 0],
        ] {
            let mut bad = label;
            bad[8..16].copy_from_slice(&field);
            let at = FRAME_BYTES - 32;
            let h = blake3::hash(&bad[..at]);
            bad[at..].copy_from_slice(h.as_bytes());
            for offset in [0, backup] {
                f.write_all_at(&bad, offset).unwrap();
            }
            assert!(matches!(
                MemberReader::scan_labels(&path),
                Err(Error::LabelMismatch { .. })
            ));
        }
    }
}

#[path = "import/clean_native.rs"]
mod clean_native;
