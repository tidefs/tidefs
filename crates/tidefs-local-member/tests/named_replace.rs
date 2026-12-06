// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]
use std::{fs::OpenOptions, os::unix::fs::FileExt};
use tidefs_canonical_frame::{DatasetId, FrameError, FRAME_BYTES, HEADER_BYTES};
use tidefs_local_member::{Error, LocalPool, MemberIdentity, MemberReader, LABEL_AREA_BYTES};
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
fn replacing_an_open_destination_publishes_one_name_but_preserves_the_old_handle() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(80)).unwrap();
    p.create_volume(VOL, B).unwrap();
    p.write_volume(VOL, 4, b"untouched").unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"old", b"same").unwrap();
    p.create_file(FS, b"tmp", b"same").unwrap();
    let old = p.open_file(FS, b"old").unwrap();
    let tmp = p.open_file(FS, b"tmp").unwrap();
    p.set_file_contents(FS, b"old", b"identical").unwrap();
    let write = p.set_file_contents(FS, b"tmp", b"identical").unwrap();
    assert_eq!(p.sync_file(&tmp).unwrap(), write);
    let renamed = p.rename_file(FS, b"tmp", b"old").unwrap();
    assert_eq!(p.sync_directory(FS).unwrap(), renamed);
    assert_eq!(p.read_handle(&old).unwrap(), b"identical");
    assert_eq!(p.read_handle(&tmp).unwrap(), b"identical");
    assert!(matches!(p.open_file(FS, b"tmp"), Err(Error::NameNotFound)));
    let newer = p.open_file(FS, b"old").unwrap();
    assert_eq!(p.read_handle(&newer).unwrap(), b"identical");
    // Two files with identical bytes; two independent handles to the winner.
    // Change its representation from a direct frame to an indirect map.
    let changed = vec![b'B'; tidefs_canonical_frame::MAX_PAYLOAD + 7];
    p.set_file_contents(FS, b"old", &changed).unwrap();
    // A refused second edit cannot install a placement in any open handle.
    assert!(matches!(
        p.set_file_contents(
            FS,
            b"old",
            &vec![b'X'; tidefs_local_member::AttachedNamespace::MAX_FILE_BYTES]
        ),
        Err(Error::NoSpace)
    ));
    assert_eq!(p.read_handle(&old).unwrap(), b"identical");
    assert_eq!(p.read_handle(&newer).unwrap(), changed);
    assert_eq!(p.read_handle(&tmp).unwrap(), changed);
    p.close_file(tmp).unwrap();
    drop(p);
    let mut again = LocalPool::import(&path, ID, renamed.generation.get()).unwrap();
    let current = again.open_file(FS, b"old").unwrap();
    assert_eq!(again.read_handle(&current).unwrap(), changed);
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
    let after = p.rename_file(FS, b"tmp", b"old").unwrap();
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
                assert!(matches!(
                    v.read_named_file(FS, b"tmp"),
                    Err(Error::NameNotFound)
                ));
            } else {
                assert_eq!(v.stamp(), before);
                assert_eq!(name, b"A");
                assert_eq!(v.read_named_file(FS, b"tmp").unwrap(), b"B1");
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
        p.set_file_contents(
            FS,
            b"a",
            &vec![0; tidefs_local_member::AttachedNamespace::MAX_FILE_BYTES + 1]
        ),
        Err(Error::FileTooLarge)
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
fn attached_alias_rename_detects_an_unreadable_retained_predecessor_without_writing() {
    use tidefs_local_member::{AttachedNamespace, RenameMode};
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(64)).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"a", b"current").unwrap();
    p.create_file(FS, b"removed", b"predecessor-only").unwrap();
    drop(p);
    let mut w = AttachedNamespace::writable(&path, ID, FS, 0).unwrap();
    let inode = w.lookup(b"a").unwrap();
    w.link(inode, b"alias").unwrap();
    w.unlink(b"removed").unwrap();
    let stamp = w.barrier(None).unwrap();
    // The bad frame is not reachable through either operand or even the current directory.
    let before = std::fs::read(&path).unwrap();
    let hits: Vec<_> = before
        .chunks_exact(FRAME_BYTES)
        .enumerate()
        .filter(|(_, r)| {
            &r[..8] == b"TIDEFRM\0" && r[HEADER_BYTES..].starts_with(b"predecessor-only")
        })
        .map(|(i, _)| (i * FRAME_BYTES + HEADER_BYTES) as u64)
        .collect();
    assert_eq!(hits.len(), 1);
    let raw = OpenOptions::new().write(true).open(&path).unwrap();
    raw.write_all_at(b"!", hits[0]).unwrap();
    raw.sync_all().unwrap();
    let damaged = std::fs::read(&path).unwrap();
    assert_eq!(w.read(inode, 0, 7).unwrap(), b"current");
    assert!(matches!(
        w.rename(b"a", b"alias", RenameMode::Replace),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
    assert!(matches!(
        w.rename(b"a", b"alias", RenameMode::Exchange),
        Err(Error::WriterFenced)
    ));
    assert!(std::fs::read(&path).unwrap() == damaged);
    raw.write_all_at(b"p", hits[0]).unwrap();
    raw.sync_all().unwrap();
    drop((raw, w));
    let rd = MemberReader::open(&path, ID).unwrap();
    let v = rd.recover_pool(stamp.generation.get()).unwrap();
    assert_eq!(v.stamp(), stamp);
    assert_eq!(v.read_named_file(FS, b"a").unwrap(), b"current");
    assert_eq!(v.read_named_file(FS, b"alias").unwrap(), b"current");
    assert!(matches!(
        v.read_named_file(FS, b"removed"),
        Err(Error::NameNotFound)
    ));
}

#[test]
fn sparse_range_reads_verify_only_touched_frames_and_never_return_a_partial_prefix() {
    use tidefs_local_member::{AttachedNamespace, ReadOnlyNamespace};
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let width = tidefs_canonical_frame::MAX_PAYLOAD;
    let mut pool = LocalPool::create_new(&path, ID, size(48)).unwrap();
    pool.create_filesystem(FS).unwrap();
    pool.create_file(FS, b"sparse", &vec![b'L'; width]).unwrap();
    drop(pool);
    let mut w = AttachedNamespace::writable(&path, ID, FS, 0).unwrap();
    let n = w.lookup(b"sparse").unwrap();
    let right = (2 * width) as u64;
    w.write(n, right, b"RIGHT").unwrap();
    let floor = w.barrier(Some(n)).unwrap().generation.get();
    drop(w);
    let r = ReadOnlyNamespace::open(&path, ID, FS, floor).unwrap();
    let start = width as u64 - 2;
    let prefix = [b"LL".as_slice(), &vec![0; width]].concat();
    let expected = [prefix.as_slice(), b"RI"].concat();
    assert_eq!(
        r.read_at(n, start, expected.len() as u32).unwrap(),
        expected
    );
    assert_eq!(r.read_at(n, right - 1, u32::MAX).unwrap(), b"\0RIGHT");
    drop(r);
    // Repeat through the writable attachment: checking its inode binding must
    // not turn a range read or sparse seek into a whole-file verification.
    let mut live = AttachedNamespace::writable(&path, ID, FS, floor).unwrap();
    // Damage only the last byte of the right-hand data frame after admission.
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut damaged = Vec::new();
    for i in 0..48 {
        let at = LABEL_AREA_BYTES + i * B;
        let mut h = [0; HEADER_BYTES];
        f.read_exact_at(&mut h, at).unwrap();
        if &h[..8] == b"TIDEFRM\0" && h[10..12] == [1, 0] && h[40..48] == 2u64.to_le_bytes() {
            f.write_all_at(b"!", at + HEADER_BYTES as u64 + 4).unwrap();
            damaged.push(at + HEADER_BYTES as u64 + 4);
        }
    }
    assert_eq!(damaged.len(), 1);
    f.sync_all().unwrap();
    assert_eq!(live.read(n, start, prefix.len() as u32).unwrap(), prefix);
    assert!(live.read(n, right, 0).unwrap().is_empty());
    assert_eq!(
        live.seek(n, width as u64, tidefs_local_member::FileRegion::Data)
            .unwrap(),
        Some(right)
    );
    assert!(matches!(
        live.read(n, start, prefix.len() as u32 + 1),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
    assert!(matches!(live.barrier(None), Err(Error::WriterFenced)));
    drop(live);
    // Restore the original read-only carrier coverage on an independently
    // admitted snapshot, disturbing the same frame after opening it.
    let at = damaged[0];
    f.write_all_at(b"T", at).unwrap();
    f.sync_all().unwrap();
    let r = ReadOnlyNamespace::open(&path, ID, FS, floor).unwrap();
    f.write_all_at(b"!", at).unwrap();
    f.sync_all().unwrap();
    assert_eq!(r.read_at(n, start, prefix.len() as u32).unwrap(), prefix);
    assert!(r.read_at(n, right, 0).unwrap().is_empty());
    assert!(matches!(
        r.read_at(n, start, prefix.len() as u32 + 1),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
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
    assert_eq!(r.entries().collect::<Vec<_>>(), [(b"\xff".as_slice(), n)]);
    assert_eq!(r.file_info(n).unwrap(), (4, 1, B));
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
        w.rename(b"b", b"a", tidefs_local_member::RenameMode::NoReplace),
        Err(Error::NameExists)
    ));
    assert_eq!(w.barrier(None).unwrap(), stamp);
    w.write(b, 3, b"!").unwrap();
    let file_floor = w.barrier(Some(b)).unwrap();
    w.rename(b"b", b"a", tidefs_local_member::RenameMode::Replace)
        .unwrap();
    let renamed = w.barrier(None).unwrap();
    assert!(renamed.generation > file_floor.generation);
    assert_eq!(w.info(a).unwrap(), (1, 0, B));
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

#[test]
fn a_one_byte_overwrite_of_a_full_indirect_file_only_needs_one_new_data_frame() {
    use tidefs_local_member::AttachedNamespace as Ns;
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut expected = vec![0x67; Ns::MAX_FILE_BYTES];
    let frames = expected.len().div_ceil(tidefs_canonical_frame::MAX_PAYLOAD) as u64;
    // Genesis + empty filesystem (8), file insertion (data + 6), and exactly
    // one partial overwrite (data + map + inode table + fs root + catalog + allocator).
    let mut p = LocalPool::create_new(&path, ID, size(8 + frames + 6 + 6)).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"full", &expected).unwrap();
    assert_eq!(p.view().unwrap().remaining_append_bytes(), 6 * B);
    drop(p);
    let mut w = Ns::writable(&path, ID, FS, 0).unwrap();
    let n = w.lookup(b"full").unwrap();
    assert!(matches!(
        w.write(n, expected.len() as u64, b"x"),
        Err(Error::FileTooLarge)
    ));
    let i = expected.len() / 2;
    w.write(n, i as u64, b"z").unwrap();
    expected[i] = b'z';
    let committed = w.barrier(Some(n)).unwrap();
    assert!(matches!(w.write(n, 1, b"x"), Err(Error::NoSpace)));
    drop(w);
    let m = MemberReader::open(&path, ID).unwrap();
    let v = m.recover_pool(committed.generation.get()).unwrap();
    assert_eq!(v.stamp(), committed);
    assert_eq!(v.remaining_append_bytes(), 0);
    assert_eq!(v.read_named_file(FS, b"full").unwrap(), expected);
}
