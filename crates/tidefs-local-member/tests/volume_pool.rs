// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]
use std::{fs::OpenOptions, os::unix::fs::FileExt};
use tidefs_canonical_frame::{DatasetId, FrameError, FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
use tidefs_local_member::{Error, LocalPool, MemberIdentity, MemberReader, LABEL_AREA_BYTES};
const BLOCK: u64 = FRAME_BYTES as u64;
const ID: MemberIdentity = MemberIdentity {
    pool: [7; 16],
    member: [8; 16],
};
const VOL: DatasetId = DatasetId([3; 16]);
fn size(slots: u64) -> u64 {
    2 * LABEL_AREA_BYTES + slots * BLOCK
}

#[test]
fn empty_write_requires_the_held_volume_root_without_publishing() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(32)).unwrap();
    let tip = p.create_volume(VOL, BLOCK).unwrap();
    let healthy = std::fs::read(&path).unwrap();
    assert!(matches!(
        p.write_volume(VOL, BLOCK + 1, &[]),
        Err(Error::InvalidVolume)
    ));
    assert_eq!(p.write_volume(VOL, BLOCK, &[]).unwrap(), tip);
    assert!(std::fs::read(&path).unwrap() == healthy);

    // Lose one copy of the held descriptor in this private image. The other
    // copy is readable, but the live writer may no longer certify the pair.
    let raw = OpenOptions::new().write(true).open(&path).unwrap();
    let slot = (1 + tip.generation.get() % 2) * BLOCK;
    raw.write_all_at(&[0; FRAME_BYTES], slot).unwrap();
    let damaged = std::fs::read(&path).unwrap();
    let result = p.write_volume(VOL, BLOCK, &[]);
    assert!(matches!(result, Err(Error::AmbiguousRoots)), "{result:?}");
    assert!(std::fs::read(&path).unwrap() == damaged);
    raw.write_all_at(&healthy[slot as usize..slot as usize + FRAME_BYTES], slot)
        .unwrap();
    for input in [&[][..], b"x"] {
        assert!(matches!(
            p.write_volume(VOL, 0, input),
            Err(Error::WriterFenced)
        ));
    }
    assert!(std::fs::read(&path).unwrap() == healthy);
}

#[test]
fn sparse_volume_and_cross_frame_overwrite_survive_file_close_and_reopen() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(40)).unwrap();
    p.create_volume(VOL, 3 * BLOCK).unwrap();
    assert!(matches!(
        p.create_volume(VOL, BLOCK),
        Err(Error::VolumeExists)
    ));
    let data: Vec<u8> = (0..FRAME_BYTES).map(|i| (i % 251) as u8).collect();
    p.write_volume(VOL, 0, &data).unwrap();
    let at = MAX_PAYLOAD - 2;
    p.write_volume(VOL, at as u64, b"TideFS").unwrap();
    let tail = p.write_volume(VOL, 3 * BLOCK - 2, b"ok").unwrap();
    assert_eq!(p.write_volume(VOL, 3 * BLOCK, &[]).unwrap(), tail);
    assert!(matches!(
        p.write_volume(VOL, 3 * BLOCK - 1, b"xx"),
        Err(Error::InvalidVolume)
    ));
    drop(p);
    let m = MemberReader::open(&path, ID).unwrap();
    let v = m.recover_pool(tail.generation.get()).unwrap();
    assert_eq!(v.stamp(), tail);
    assert_eq!(v.volume_capacity(VOL), Some(3 * BLOCK));
    let mut expected = vec![0; 3 * FRAME_BYTES];
    expected[..FRAME_BYTES].copy_from_slice(&data);
    expected[at..at + 6].copy_from_slice(b"TideFS");
    expected[3 * FRAME_BYTES - 2..].copy_from_slice(b"ok");
    assert_eq!(v.read_volume(VOL, 0, expected.len()).unwrap(), expected);
    assert!(matches!(
        v.read_volume(DatasetId([2; 16]), 0, 1),
        Err(Error::VolumeNotFound)
    ));
    assert!(matches!(
        v.read_volume(VOL, u64::MAX, 1),
        Err(Error::InvalidVolume)
    ));
    assert!(matches!(
        v.read_volume(VOL, 0, usize::MAX),
        Err(Error::ProfileLimit)
    ));
}

#[test]
fn a_sparse_write_at_the_largest_aligned_capacity_preserves_the_short_tail() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let cap = u64::MAX - u64::MAX % BLOCK;
    let last = cap - 1;
    let start = cap - 2 * MAX_PAYLOAD as u64 - 113;
    let mut p = LocalPool::create_new(&path, ID, size(50)).unwrap();
    p.create_volume(VOL, cap).unwrap();
    p.write_volume(VOL, start - 4, b"left").unwrap();
    p.write_volume(VOL, last - 4, b"right").unwrap();
    let input: Vec<u8> = (0..(last - 4 - start)).map(|i| (i % 251) as u8).collect();
    let stamp = p.write_volume(VOL, start, &input).unwrap();
    drop(p);
    let r = MemberReader::open(&path, ID).unwrap();
    let v = r.recover_pool(stamp.generation.get()).unwrap();
    let expected = [b"left".as_slice(), &input, b"right"].concat();
    assert_eq!(
        v.read_volume(VOL, start - 4, expected.len()).unwrap(),
        expected
    );
}

#[test]
fn refusing_a_write_under_space_pressure_keeps_the_old_volume_and_frontier() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(10)).unwrap();
    let created = p.create_volume(VOL, BLOCK).unwrap();
    // Two data frames plus range map, catalog and allocator: five slots required, only four free.
    assert!(matches!(
        p.write_volume(VOL, 0, &[0x41; FRAME_BYTES]),
        Err(Error::NoSpace)
    ));
    {
        let v = p.view().unwrap();
        assert_eq!(v.stamp(), created);
        assert_eq!(v.remaining_append_bytes(), 4 * BLOCK);
        assert_eq!(
            v.read_volume(VOL, 0, FRAME_BYTES).unwrap(),
            vec![0; FRAME_BYTES]
        );
    }
    let last = p.write_volume(VOL, 17, b"ok").unwrap();
    drop(p);
    let m = MemberReader::open(&path, ID).unwrap();
    let v = m.recover_pool(0).unwrap();
    assert_eq!(v.stamp(), last);
    assert_eq!(v.remaining_append_bytes(), 0);
    assert_eq!(v.read_volume(VOL, 16, 4).unwrap(), b"\0ok\0");
}

#[test]
fn corrupt_reachable_data_is_not_a_hole_or_a_valid_pool() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(32)).unwrap();
    p.create_volume(VOL, BLOCK).unwrap();
    p.write_volume(VOL, 0, b"only allocated data here").unwrap();
    drop(p);
    let mut exported = tidefs_local_member::AttachedVolume::open(&path, ID, VOL, 0).unwrap();
    let last = exported.flush().unwrap();
    // Locate the actual data frame independently from allocator order.
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut header = [0; HEADER_BYTES];
    let mut damaged = 0;
    for i in 0..32 {
        let pos = LABEL_AREA_BYTES + i * BLOCK;
        f.read_exact_at(&mut header, pos).unwrap();
        if &header[..8] == b"TIDEFRM\0" && header[10..12] == [1, 0] {
            f.write_all_at(b"!", pos + HEADER_BYTES as u64).unwrap();
            damaged += 1;
        }
    }
    assert_eq!(damaged, 1);
    f.sync_all().unwrap();
    drop(f);
    assert!(matches!(
        exported.read(1, 1),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
    assert!(matches!(exported.flush(), Err(Error::WriterFenced)));
    assert!(matches!(
        exported.write(17, b"no"),
        Err(Error::WriterFenced)
    ));
    drop(exported);
    let m = MemberReader::open(&path, ID).unwrap();
    assert_eq!(m.recover_root(0).unwrap().stamp, last);
    assert!(matches!(
        m.recover_pool(0),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
}

#[test]
fn interrupted_two_chunk_write_reopens_as_whole_old_or_whole_new_bytes() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let size = size(30);
    let mut p = LocalPool::create_new(&path, ID, size).unwrap();
    p.create_volume(VOL, BLOCK).unwrap();
    let old = [0x23; FRAME_BYTES];
    let new = [0x7d; FRAME_BYTES];
    let before = p.write_volume(VOL, 0, &old).unwrap();
    // Next publication will overwrite the parity slot opposite the present tip.
    let primary = (1 + (before.generation.get() + 1) % 2) * BLOCK;
    let backup = size - LABEL_AREA_BYTES + primary;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut prior = [0; FRAME_BYTES];
    file.read_exact_at(&mut prior, primary).unwrap();
    let after = p.write_volume(VOL, 0, &new).unwrap();
    drop(p);
    let mut current = [0; FRAME_BYTES];
    file.read_exact_at(&mut current, primary).unwrap();
    // The complete new subtree is already staged in every case below. Only
    // the root copies differ. This is a regular-file protocol cut, not a power cut.
    let blank = [0; FRAME_BYTES];
    let mut torn = prior;
    torn[..88].copy_from_slice(&current[..88]);
    assert_ne!(torn, prior);
    assert_ne!(torn, current);
    for (a, b, stamp, expected) in [
        (&prior, &prior, before, &old),
        (&prior, &blank, before, &old),
        (&prior, &torn, before, &old),
        (&prior, &current, after, &new),
        (&blank, &current, after, &new),
        (&torn, &current, after, &new),
        (&current, &current, after, &new),
    ] {
        file.write_all_at(a, primary).unwrap();
        file.write_all_at(b, backup).unwrap();
        file.sync_all().unwrap();
        let m = MemberReader::open(&path, ID).unwrap();
        let view = m.recover_pool(before.generation.get()).unwrap();
        assert_eq!(view.stamp(), stamp);
        assert_eq!(
            view.read_volume(VOL, 0, FRAME_BYTES).unwrap().as_slice(),
            expected
        );
    }
}

#[test]
fn captured_ublk_flush_and_torn_takeover_reopen_without_a_kernel_export() {
    use tidefs_local_member::{AttachedVolume, RootCopy};
    let compressed = include_bytes!("fixtures/ublk-torn-takeover.img.zst");
    let size = size(64) as usize;
    let image = zstd::bulk::decompress(compressed, size).unwrap();
    assert_eq!(image.len(), size);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    std::fs::write(&path, &image).unwrap();
    let vol = DatasetId([4; 16]);
    let reader = MemberReader::open(&path, ID).unwrap();
    let v = reader.recover_pool(5).unwrap();
    let tip = v.stamp();
    assert_eq!(tip.generation.get(), 5);
    assert_eq!(
        blake3::Hash::from_bytes(tip.digest).to_hex().as_str(),
        "70af72b196c2388706739c585afc2a2753da4421a1aee88bd73f764371d46ff0"
    );
    let pairs = v.root_pairs();
    assert_eq!(pairs[0].backup, RootCopy::Damaged);
    assert_eq!(pairs[1].primary, RootCopy::Valid(tip.generation));
    assert_eq!(pairs[1].backup, pairs[1].primary);
    let expected = (0..8192).map(|i| (i % 239) as u8).collect::<Vec<_>>();
    assert_eq!(v.read_volume(vol, 12288, 8192).unwrap(), expected);
    assert!(matches!(reader.recover_pool(6), Err(Error::RootBelowFloor)));
    drop(v);
    drop(reader);
    let mut next = AttachedVolume::open(&path, ID, vol, 5).unwrap();
    assert_eq!(next.flush().unwrap().generation.get(), 6);
    assert_eq!(next.read(12288, 8192).unwrap(), expected);
    drop(next);
    let reader = MemberReader::open(&path, ID).unwrap();
    let v = reader.recover_pool(6).unwrap();
    assert_eq!(
        v.root_pairs()[0].primary,
        RootCopy::Valid(v.stamp().generation)
    );
    assert_eq!(v.root_pairs()[0].backup, v.root_pairs()[0].primary);
}
