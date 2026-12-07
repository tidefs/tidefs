// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]
use std::{fs::OpenOptions, os::unix::fs::FileExt};
use tidefs_canonical_frame::{DatasetId, FrameError, FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
use tidefs_local_member::{
    Error, LocalPool, MemberIdentity, MemberReader, RenameMode, LABEL_AREA_BYTES,
};
const B: u64 = FRAME_BYTES as u64;
const ID: MemberIdentity = MemberIdentity {
    pool: [7; 16],
    member: [8; 16],
};
const FS: DatasetId = DatasetId([4; 16]);
const VOL: DatasetId = DatasetId([3; 16]);
fn size(slots: u64) -> u64 {
    2 * LABEL_AREA_BYTES + slots * B
}

#[test]
fn a_published_write_advances_all_matching_pins_and_no_other_inode() {
    let t = tempfile::tempdir().unwrap();
    let mut p = LocalPool::create_new(&t.path().join("member"), ID, size(100)).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"source", b"second").unwrap();
    p.create_file(FS, b"twin", b"second").unwrap();
    let first = p.open_file(FS, b"source").unwrap();
    let second = p.open_file(FS, b"source").unwrap();
    let twin = p.open_file(FS, b"twin").unwrap();
    let stamp = p.set_file_contents(FS, b"source", b"next").unwrap();
    for handle in [&first, &second] {
        assert_eq!(p.read_handle(handle).unwrap(), b"next");
        assert_eq!(p.sync_file(handle).unwrap(), stamp);
    }
    assert_eq!(p.read_handle(&twin).unwrap(), b"second");
}

#[test]
fn a_refused_overwrite_does_not_stage_even_one_frame() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(29)).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"other", b"second").unwrap();
    p.create_file(FS, b"records", b"neighbor").unwrap();
    let stamp = p.set_file_contents(FS, b"other", b"first!").unwrap();
    assert_eq!(p.view().unwrap().remaining_append_bytes(), 4 * B);
    let before = std::fs::read(&path).unwrap();
    assert!(matches!(
        p.set_file_contents(FS, b"other", b"wrong!"),
        Err(Error::NoSpace)
    ));
    assert!(
        std::fs::read(&path).unwrap() == before,
        "refused overwrite changed member bytes"
    );
    assert_eq!(p.sync_directory(FS).unwrap(), stamp);
}

#[test]
fn replacing_an_open_destination_publishes_one_name_but_preserves_the_old_handle() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(110)).unwrap();
    p.create_volume(VOL, B).unwrap();
    p.write_volume(VOL, 4, b"untouched").unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"old", b"A0").unwrap();
    p.create_file(FS, b"tmp", b"B0").unwrap();
    let old = p.open_file(FS, b"old").unwrap();
    let tmp = p.open_file(FS, b"tmp").unwrap();
    p.set_file_contents(FS, b"old", b"A1").unwrap();
    let write = p.set_file_contents(FS, b"tmp", b"B1").unwrap();
    assert_eq!(p.sync_file(&tmp).unwrap(), write);
    let renamed = p.rename_file(FS, b"tmp", b"old").unwrap();
    assert_eq!(p.sync_directory(FS).unwrap(), renamed);
    assert_eq!(p.read_handle(&old).unwrap(), b"A1");
    assert_eq!(p.read_handle(&tmp).unwrap(), b"B1");
    assert!(matches!(p.open_file(FS, b"tmp"), Err(Error::NameNotFound)));
    let newer = p.open_file(FS, b"old").unwrap();
    assert_eq!(p.read_handle(&newer).unwrap(), b"B1");
    p.set_file_contents(FS, b"old", b"B2").unwrap();
    assert_eq!(p.read_handle(&old).unwrap(), b"A1");
    assert_eq!(p.read_handle(&newer).unwrap(), b"B2");
    assert_eq!(p.read_handle(&tmp).unwrap(), b"B2");
    p.close_file(tmp).unwrap();
    drop(p);
    let mut again = LocalPool::import(&path, ID, renamed.generation.get()).unwrap();
    let current = again.open_file(FS, b"old").unwrap();
    assert_eq!(again.read_handle(&current).unwrap(), b"B2");
    assert!(matches!(again.read_handle(&old), Err(Error::StaleHandle)));
    assert!(matches!(again.sync_file(&newer), Err(Error::StaleHandle)));
    assert_eq!(
        again.view().unwrap().read_volume(VOL, 4, 9).unwrap(),
        b"untouched"
    );
    assert!(matches!(
        again.view().unwrap().read_named_file(FS, b"tmp"),
        Err(Error::NameNotFound)
    ));
}

#[test]
fn cut_between_the_two_root_copies_never_recovers_half_the_rename() {
    for mode in [RenameMode::Replace, RenameMode::Exchange] {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let sz = size(64);
        let mut p = LocalPool::create_new(&path, ID, sz).unwrap();
        p.create_filesystem(FS).unwrap();
        p.create_file(FS, b"old", b"A").unwrap();
        p.create_file(FS, b"tmp", b"B0").unwrap();
        let before = p.set_file_contents(FS, b"tmp", b"B1").unwrap();
        let tmp = p.open_file(FS, b"tmp").unwrap();
        assert_eq!(p.sync_file(&tmp).unwrap(), before);
        let raw = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let rel = (1 + (before.generation.get() + 1) % 2) * B;
        let back = sz - LABEL_AREA_BYTES + rel;
        let mut earlier = [0; FRAME_BYTES];
        raw.read_exact_at(&mut earlier, rel).unwrap();
        let after = p.rename_file_with(FS, b"tmp", b"old", mode).unwrap();
        assert_eq!(after.generation.get(), before.generation.get() + 1);
        assert_eq!(p.sync_directory(FS).unwrap(), after);
        drop(p);
        let mut latest = [0; FRAME_BYTES];
        raw.read_exact_at(&mut latest, rel).unwrap();
        let mut torn = latest;
        torn[FRAME_BYTES - 32..].copy_from_slice(&earlier[FRAME_BYTES - 32..]);
        for (a, b, applied) in [
            (&earlier, &earlier, false),
            (&earlier, &torn, false),
            (&earlier, &latest, true),
            (&torn, &latest, true),
            (&latest, &latest, true),
        ] {
            raw.write_all_at(a, rel).unwrap();
            raw.write_all_at(b, back).unwrap();
            raw.sync_all().unwrap();
            for _ in 0..2 {
                let m = MemberReader::open(&path, ID).unwrap();
                let v = m.recover_pool(before.generation.get()).unwrap();
                let name = v.read_named_file(FS, b"old").unwrap();
                if applied {
                    assert_eq!(v.stamp(), after);
                    assert_eq!(name, b"B1");
                    if mode == RenameMode::Exchange {
                        assert_eq!(v.read_named_file(FS, b"tmp").unwrap(), b"A");
                    } else {
                        assert!(matches!(
                            v.read_named_file(FS, b"tmp"),
                            Err(Error::NameNotFound)
                        ));
                    }
                } else {
                    assert_eq!(v.stamp(), before);
                    assert_eq!(name, b"A");
                    assert_eq!(v.read_named_file(FS, b"tmp").unwrap(), b"B1");
                }
            }
        }
    }
}

#[test]
fn refusal_preserves_both_names_handles_and_allocator() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(24)).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"a", b"A").unwrap();
    p.create_file(FS, b"\xff", b"B").unwrap();
    let old = p.open_file(FS, b"a").unwrap();
    let g = p.sync_directory(FS).unwrap();
    assert_eq!(p.view().unwrap().remaining_append_bytes(), 4 * B);
    for bad in [&b"."[..], b"..", b"", b"a/b", b"a\0b", &[0x41; 256]] {
        assert!(matches!(
            p.rename_file(FS, b"a", bad),
            Err(Error::InvalidName)
        ));
    }
    assert!(matches!(
        p.set_file_contents(FS, b"a", &[0; MAX_PAYLOAD + 1]),
        Err(Error::ProfileLimit)
    ));
    assert_eq!(p.rename_file(FS, b"a", b"a").unwrap(), g);
    assert!(matches!(
        p.rename_file(FS, b"\xff", b"a"),
        Err(Error::NoSpace)
    ));
    assert_eq!(p.sync_directory(FS).unwrap(), g);
    assert_eq!(p.read_handle(&old).unwrap(), b"A");
    assert_eq!(p.view().unwrap().remaining_append_bytes(), 4 * B);
    // Move to an absent name requires no inode edit and fits in four slots.
    let ok = p.rename_file(FS, b"\xff", b"other").unwrap();
    drop(p);
    let m = MemberReader::open(&path, ID).unwrap();
    let v = m.recover_pool(ok.generation.get()).unwrap();
    assert_eq!(v.read_named_file(FS, b"a").unwrap(), b"A");
    assert_eq!(v.read_named_file(FS, b"other").unwrap(), b"B");
    assert_eq!(v.remaining_append_bytes(), 0);
}

#[test]
fn filesystem_recovery_walks_from_the_inode_to_verified_file_bytes() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(24)).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"file", b"integrity").unwrap();
    drop(p);
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut found = 0;
    for i in 0..24 {
        let offset = LABEL_AREA_BYTES + i * B;
        let mut h = [0; HEADER_BYTES];
        f.read_exact_at(&mut h, offset).unwrap();
        if &h[..8] == b"TIDEFRM\0" && h[10..12] == [1, 0] {
            f.write_all_at(b"!", offset + HEADER_BYTES as u64).unwrap();
            found += 1;
        }
    }
    assert_eq!(found, 1);
    f.sync_all().unwrap();
    drop(f);
    let m = MemberReader::open(&path, ID).unwrap();
    assert!(m.recover_root(0).is_ok());
    assert!(matches!(
        m.recover_pool(0),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
}

#[test]
fn full_member_resize_verifies_even_the_noop() {
    use tidefs_local_member::AttachedNamespace;
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(14)).unwrap();
    p.create_filesystem(FS).unwrap();
    let tip = p.create_file(FS, b"file", b"six!!!").unwrap();
    assert_eq!(p.view().unwrap().remaining_append_bytes(), 0);
    drop(p);
    let mut view = AttachedNamespace::writable_exact(&path, ID, FS, 0, tip.digest).unwrap();
    let n = view.lookup(b"file").unwrap();
    let stamp = view.barrier(Some(n)).unwrap();
    let before = std::fs::read(&path).unwrap();
    view.resize(n, 6)
        .expect("same-length resize needs no append");
    for size in [0, 7] {
        assert!(matches!(view.resize(n, size), Err(Error::NoSpace)));
    }
    assert_eq!(view.read(n, 0, 7).unwrap(), b"six!!!");
    assert_eq!(view.barrier(Some(n)).unwrap(), stamp);
    assert!(std::fs::read(&path).unwrap() == before);

    // Only this fixture's payload is changed, after attachment. The cached
    // size still agrees, but a same-size request cannot certify these bytes.
    let offset = before.windows(6).position(|s| s == b"six!!!").unwrap();
    assert_eq!(before.windows(6).filter(|s| *s == b"six!!!").count(), 1);
    let f = OpenOptions::new().write(true).open(&path).unwrap();
    f.write_all_at(b"?", offset as u64).unwrap();
    f.sync_all().unwrap();
    let damaged = std::fs::read(&path).unwrap();
    assert!(matches!(
        view.resize(n, 6),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
    assert!(matches!(view.barrier(None), Err(Error::WriterFenced)));
    assert!(std::fs::read(&path).unwrap() == damaged);
}

#[test]
fn recovered_attachment_pins_the_member_and_uses_verified_ranges() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(40)).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"\xff", b"abcd").unwrap();
    let s = p.sync_directory(FS).unwrap();
    drop(p);
    let r =
        tidefs_local_member::ReadOnlyNamespace::open(&path, ID, FS, s.generation.get()).unwrap();
    assert_eq!(r.stamp(), s);
    let n = r.lookup(b"\xff").unwrap();
    assert_eq!(r.entries().unwrap(), [(b"\xff".to_vec(), n)]);
    assert_eq!(r.file_info(n).unwrap(), (4, 1));
    assert_eq!(r.read_at(n, 2, u32::MAX).unwrap(), b"cd");
    assert!(r.read_at(n, u64::MAX, 1).unwrap().is_empty());
    assert!(matches!(
        LocalPool::import(&path, ID, 0),
        Err(Error::MemberBusy)
    ));
    // Damage this private test member *after* admission. Even a partial read
    // outside the damaged byte must reverify the complete frame, not use a cache.
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut h = [0; HEADER_BYTES];
    let mut damaged = 0;
    for i in 0..40 {
        let off = LABEL_AREA_BYTES + i * B;
        f.read_exact_at(&mut h, off).unwrap();
        if &h[..8] == b"TIDEFRM\0" && h[10..12] == [1, 0] {
            f.write_all_at(b"!", off + HEADER_BYTES as u64).unwrap();
            damaged += 1;
        }
    }
    assert_eq!(damaged, 1);
    f.sync_all().unwrap();
    assert!(matches!(
        r.read_at(n, 2, 1),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
}

#[test]
fn edit_session_binds_io_to_inodes_and_validates_before_taking_ownership() {
    use tidefs_local_member::AttachedNamespace as Ns;
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(48)).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"a", b"A").unwrap();
    let orig = p.create_file(FS, b"b", b"B").unwrap();
    drop(p);
    assert!(matches!(
        Ns::writable(&path, ID, VOL, 0),
        Err(Error::FilesystemNotFound)
    ));
    let mut ro = Ns::read_only(&path, ID, FS, 0).unwrap();
    assert_eq!(ro.barrier(None).unwrap(), orig);
    let a = ro.lookup(b"a").unwrap();
    drop(ro);
    let mut w = Ns::writable(&path, ID, FS, orig.generation.get()).unwrap();
    let b = w.lookup(b"b").unwrap();
    let stamp = w.barrier(None).unwrap();
    assert!(matches!(
        w.write(b, u64::MAX, b"!"),
        Err(Error::FileTooLarge)
    ));
    assert!(matches!(
        w.rename(b"b", b"a", RenameMode::NoReplace),
        Err(Error::NameExists)
    ));
    assert_eq!(w.barrier(None).unwrap(), stamp);
    w.write(b, 3, b"!").unwrap();
    let file_floor = w.barrier(Some(b)).unwrap();
    w.rename(b"b", b"a", RenameMode::Replace).unwrap();
    let renamed = w.barrier(None).unwrap();
    assert!(renamed.generation > file_floor.generation);
    assert_eq!(w.info(a).unwrap(), (1, 0));
    assert_eq!(w.read(a, 0, 4).unwrap(), b"A");
    assert!(matches!(w.write(a, 0, b"wrong"), Err(Error::DetachedWrite)));
    assert_eq!(w.barrier(None).unwrap(), renamed);
    assert_eq!(w.lookup(b"a").unwrap(), b);
    w.write(b, 1, b"x").unwrap();
    drop(w);
    let mut ro = Ns::read_only(&path, ID, FS, renamed.generation.get()).unwrap();
    assert!(matches!(ro.write(b, 0, b"no"), Err(Error::ReadOnly)));
    assert!(matches!(ro.info(a), Err(Error::NameNotFound)));
    assert_eq!(ro.entries().unwrap(), [(b"a".to_vec(), b)]);
    assert_eq!(ro.read(b, 0, 16).unwrap(), b"Bx\0!");
}
