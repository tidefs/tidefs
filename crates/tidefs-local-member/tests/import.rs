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
fn writer_view_refuses_another_recoverable_root() {
    let t = tempfile::tempdir().unwrap();
    for case in ["one genesis copy", "different root", "later root"] {
        let path = t.path().join(case);
        let mut writer = LocalPool::create_new(&path, ID, size(32)).unwrap();
        let genesis = writer.view().unwrap().stamp();
        let expected_offline = if case == "one genesis copy" {
            raw(&path).write_all_at(&[0; FRAME_BYTES], 2 * B).unwrap();
            genesis
        } else {
            let held = writer.create_volume(V, B).unwrap();
            assert_eq!(writer.view().unwrap().stamp(), held);
            let other = t.path().join(format!("other-{case}"));
            let mut peer = LocalPool::create_new(&other, ID, size(32)).unwrap();
            let different = peer.create_volume(V, 2 * B).unwrap();
            assert_eq!(different.generation, held.generation);
            assert_ne!(different.digest, held.digest);
            let stamp = if case == "later root" {
                peer.write_volume(V, 0, b"other").unwrap()
            } else {
                different
            };
            drop(peer);
            // Install a valid but unrelated observation on this disposable inode.
            raw(&path)
                .write_all_at(&fs::read(other).unwrap(), 0)
                .unwrap();
            stamp
        };
        let before = fs::read(&path).unwrap();
        let result = writer.view().map(|view| view.stamp());
        assert!(
            matches!(result, Err(Error::AmbiguousRoots)),
            "{case}: {result:?}"
        );
        assert!(matches!(
            writer.create_volume(DatasetId([9; 16]), B),
            Err(Error::WriterFenced)
        ));
        drop(writer);
        let offline = MemberReader::open(&path, ID).unwrap();
        assert_eq!(offline.recover_pool(0).unwrap().stamp(), expected_offline);
        assert!(before == fs::read(&path).unwrap());
    }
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
    let mut owner = LocalPool::import(&path, ID, old.generation.get()).unwrap();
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
    let mut p = LocalPool::import(&path, ID, latest.generation.get()).unwrap();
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
fn dataset_creation_refuses_a_damaged_held_root_before_appending() {
    let t = tempfile::tempdir().unwrap();
    for (i, (genesis, filesystem)) in [(true, true), (true, false), (false, true), (false, false)]
        .into_iter()
        .enumerate()
    {
        let path = t.path().join(i.to_string());
        let mut writer = LocalPool::create_new(&path, ID, size(32)).unwrap();
        if !genesis {
            writer.create_volume(V, B).unwrap();
        }
        // Remove one genesis copy: it is either the held tip or the held predecessor.
        let raw = raw(&path);
        let off = size(32) - LABEL_AREA_BYTES + 2 * B;
        let original = sector(&raw, off);
        raw.write_all_at(&[0; FRAME_BYTES], off).unwrap();
        let before = fs::read(&path).unwrap();
        let id = DatasetId([4; 16]);
        let reply = if filesystem {
            writer.create_filesystem(id)
        } else {
            writer.create_volume(id, B)
        };
        assert!(
            matches!(reply, Err(Error::AmbiguousRoots)),
            "genesis={genesis} filesystem={filesystem}: {reply:?}"
        );
        assert!(before == fs::read(&path).unwrap());
        raw.write_all_at(&original, off).unwrap();
        assert!(matches!(
            writer.create_volume(id, B),
            Err(Error::WriterFenced)
        ));
    }
}

#[test]
fn dataset_creation_cannot_republish_an_unreadable_sibling() {
    use tidefs_canonical_frame::FrameError;
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut writer = LocalPool::create_new(&path, ID, size(40)).unwrap();
    writer.create_volume(V, B).unwrap();
    let payload = b"sibling volume must remain reachable";
    writer.write_volume(V, 0, payload).unwrap();
    let image = fs::read(&path).unwrap();
    let mut hits = image
        .windows(payload.len())
        .enumerate()
        .filter(|(_, s)| *s == payload);
    let (at, _) = hits.next().unwrap();
    assert!(hits.next().is_none());
    raw(&path).write_all_at(b"!", at as u64).unwrap();
    let before = fs::read(&path).unwrap();
    assert!(matches!(
        writer.create_filesystem(DatasetId([4; 16])),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
    assert!(matches!(
        writer.create_volume(DatasetId([5; 16]), B),
        Err(Error::WriterFenced)
    ));
    assert!(before == fs::read(path).unwrap());
}

#[test]
fn exact_source_refusal_precedes_repair_and_append_for_both_writers() {
    use tidefs_local_member::{AttachedNamespace, AttachedVolume};
    let tmp = tempfile::tempdir().unwrap();
    for filesystem in [false, true] {
        let path = tmp.path().join(if filesystem { "fs" } else { "vol" });
        let sz = size(40);
        let mut p = LocalPool::create_new(&path, ID, sz).unwrap();
        let stale = if filesystem {
            p.create_filesystem(V)
        } else {
            p.create_volume(V, B)
        }
        .unwrap();
        let latest = if filesystem {
            p.create_file(V, b"name", b"bytes")
        } else {
            p.write_volume(V, 0, b"bytes")
        }
        .unwrap();
        let g = latest.generation.get();
        let tail = sz - LABEL_AREA_BYTES - p.view().unwrap().remaining_append_bytes();
        drop(p);
        let f = raw(&path);
        let pos = (1 + g % 2) * B;
        let backup = sector(&f, sz - LABEL_AREA_BYTES + pos);
        assert_eq!(sector(&f, pos), backup);
        f.write_all_at(b"!", pos).unwrap(); // missing tip primary; import must repair it
        f.write_all_at(b"abandoned", tail).unwrap(); // and append an allocator
        f.sync_all().unwrap();
        let before = fs::read(&path).unwrap();
        let attach = |floor, digest| {
            if filesystem {
                let mut a = AttachedNamespace::writable_exact(&path, ID, V, floor, digest)?;
                let n = a.lookup(b"name")?;
                assert_eq!(a.read(n, 0, 5)?, b"bytes");
                a.stamp()
            } else {
                let mut a = AttachedVolume::open_exact(&path, ID, V, floor, digest)?;
                assert_eq!(a.read(0, 5)?, b"bytes");
                a.flush()
            }
        };
        assert!(matches!(
            attach(g + 1, stale.digest),
            Err(Error::RootBelowFloor)
        ));
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(matches!(
            attach(g, stale.digest),
            Err(Error::RootDigestMismatch)
        ));
        assert_eq!(fs::read(&path).unwrap(), before);
        // A matching digest grants no permission to repair for the wrong
        // dataset kind. The admitted path below proves repair was needed.
        if filesystem {
            assert!(matches!(
                AttachedVolume::open_exact(&path, ID, V, g, latest.digest),
                Err(Error::VolumeNotFound)
            ));
        } else {
            assert!(matches!(
                AttachedNamespace::writable_exact(&path, ID, V, g, latest.digest),
                Err(Error::FilesystemNotFound)
            ));
        }
        assert_eq!(fs::read(&path).unwrap(), before);
        // A lower floor does not request the older generation. Exact refers to
        // the digest selected by this scan, not to the subsequent takeover root.
        let successor = attach(g - 1, latest.digest).unwrap();
        assert_eq!(successor.generation.get(), g + 1);
        assert_eq!(sector(&f, pos), backup);
        assert_ne!(sector(&f, tail + B), [0; FRAME_BYTES]);
    }
}

#[test]
fn barriers_refuse_a_different_valid_history_at_the_same_generation() {
    use tidefs_local_member::{AttachedNamespace, AttachedVolume, RootStamp};
    let t = tempfile::tempdir().unwrap();
    // Both paths contain complete, valid histories with identical member IDs,
    // geometry, dataset, generation and file length. Only the content differs.
    for (i, target) in ["volume", "directory", "pinned file"]
        .into_iter()
        .enumerate()
    {
        let open = |path: &Path| -> Box<dyn FnMut() -> Result<RootStamp, Error>> {
            if target == "volume" {
                let mut a = AttachedVolume::open(path, ID, V, 0).unwrap();
                Box::new(move || a.flush())
            } else {
                let mut a = AttachedNamespace::writable(path, ID, V, 0).unwrap();
                let node = (target == "pinned file").then(|| a.lookup(b"file").unwrap());
                Box::new(move || a.barrier(node))
            }
        };
        let paths = [
            t.path().join(format!("{i}-held")),
            t.path().join(format!("{i}-other")),
        ];
        for (path, payload) in paths.iter().zip([b"one", b"two"]) {
            let mut pool = LocalPool::create_new(path, ID, size(56)).unwrap();
            if target == "volume" {
                pool.create_volume(V, B).unwrap();
                pool.write_volume(V, 0, payload).unwrap();
            } else {
                pool.create_filesystem(V).unwrap();
                pool.create_file(V, b"file", payload).unwrap();
            }
        }
        let mut barrier = open(&paths[0]);
        let held = barrier().unwrap();
        let alternate = open(&paths[1])().unwrap();
        assert_eq!(held.generation, alternate.generation);
        assert_ne!(held.digest, alternate.digest);
        let original = fs::read(&paths[0]).unwrap();
        let other = fs::read(&paths[1]).unwrap();
        let f = raw(&paths[0]);
        f.write_all_at(&other, 0).unwrap();
        f.sync_all().unwrap();
        assert_eq!(
            MemberReader::open(&paths[1], ID)
                .unwrap()
                .recover_pool(held.generation.get())
                .unwrap()
                .stamp(),
            alternate
        );
        assert!(matches!(barrier(), Err(Error::AmbiguousRoots)), "{target}");
        assert!(other == fs::read(&paths[0]).unwrap());
        f.write_all_at(&original, 0).unwrap();
        f.sync_all().unwrap();
        assert!(matches!(barrier(), Err(Error::WriterFenced)), "{target}");
    }
}

#[test]
fn a_barrier_needs_each_of_the_four_physical_label_sectors() {
    use tidefs_local_member::AttachedVolume;
    let t = tempfile::tempdir().unwrap();
    let len = size(48);
    // Use the format positions, not the implementation's offset helper. A scan
    // that samples one physical copy twice must not pass as a mirrored pair.
    for (i, offset) in [
        B,
        2 * B,
        len - LABEL_AREA_BYTES + B,
        len - LABEL_AREA_BYTES + 2 * B,
    ]
    .into_iter()
    .enumerate()
    {
        let path = t.path().join(i.to_string());
        let mut pool = LocalPool::create_new(&path, ID, len).unwrap();
        let source = pool.create_volume(V, B).unwrap();
        drop(pool);
        let mut writer = AttachedVolume::open(&path, ID, V, source.generation.get()).unwrap();
        let held = writer.flush().unwrap();
        let f = raw(&path);
        let good = sector(&f, offset);
        assert_ne!(good, [0; FRAME_BYTES]);
        f.write_all_at(&[0; FRAME_BYTES], offset).unwrap();
        f.sync_all().unwrap();
        let result = writer.flush();
        assert!(
            matches!(result, Err(Error::AmbiguousRoots)),
            "offset={offset}: {result:?}"
        );
        assert_eq!(sector(&f, offset), [0; FRAME_BYTES]);
        f.write_all_at(&good, offset).unwrap();
        f.sync_all().unwrap();
        assert!(matches!(writer.flush(), Err(Error::WriterFenced)));
        drop(writer);
        assert_eq!(
            MemberReader::open(&path, ID)
                .unwrap()
                .recover_pool(held.generation.get())
                .unwrap()
                .stamp(),
            held
        );
    }
}
