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
fn a_surviving_genesis_copy_is_inspectable_but_cannot_confirm_creation() {
    let t = tempfile::tempdir().unwrap();
    let bytes = size(3);
    for base in [0, bytes - LABEL_AREA_BYTES] {
        let path = t.path().join(base.to_string());
        let pool = LocalPool::create_new(&path, ID, bytes).unwrap();
        let stamp = pool.genesis_stamp().unwrap();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let slot = base + 2 * BLOCK;
        file.write_all_at(&[0; FRAME_BYTES], slot).unwrap();
        file.sync_all().unwrap();
        assert_eq!(pool.view().unwrap().stamp(), stamp);
        assert!(matches!(pool.genesis_stamp(), Err(Error::AmbiguousRoots)));
        let mut after = [1; FRAME_BYTES];
        file.read_exact_at(&mut after, slot).unwrap();
        assert_eq!(after, [0; FRAME_BYTES]);
    }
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
fn one_write_can_move_a_row_after_map_promotion() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut pool = LocalPool::create_new(&path, ID, size(100)).unwrap();
    pool.create_volume(VOL, 64 * BLOCK).unwrap();
    // A format-1 range leaf holds 55 rows. Fill it in two bounded writes.
    pool.write_volume(VOL, 0, &vec![1; 32 * MAX_PAYLOAD])
        .unwrap();
    pool.write_volume(VOL, (32 * MAX_PAYLOAD) as u64, &vec![1; 23 * MAX_PAYLOAD])
        .unwrap();
    let hole = (55 * MAX_PAYLOAD) as u64;
    pool.write_volume(VOL, hole, &[2]).unwrap();
    // Clearing chunk 54 demotes the map. Its predecessor remains indexed.
    let mut data = vec![0; MAX_PAYLOAD + 1];
    data[MAX_PAYLOAD] = 2;
    let at = (54 * MAX_PAYLOAD) as u64;
    let stamp = pool.write_volume(VOL, at, &data).unwrap();
    drop(pool);
    let reader = MemberReader::open(&path, ID).unwrap();
    let v = reader.recover_pool(stamp.generation.get()).unwrap();
    assert_eq!(v.read_volume(VOL, at - 1, 1).unwrap(), [1]);
    assert_eq!(v.read_volume(VOL, at, data.len()).unwrap(), data);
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
    // Dropping the last data entry still needs metadata for the successor.
    assert!(matches!(
        p.write_volume(VOL, 0, &[0; FRAME_BYTES]),
        Err(Error::NoSpace)
    ));
    drop(p);
    let m = MemberReader::open(&path, ID).unwrap();
    let v = m.recover_pool(0).unwrap();
    assert_eq!(v.stamp(), last);
    assert_eq!(v.remaining_append_bytes(), 0);
    assert_eq!(v.read_volume(VOL, 16, 4).unwrap(), b"\0ok\0");
}

#[test]
fn corrupt_reachable_data_is_not_a_hole_or_a_valid_pool() {
    for op in [
        DamagedAccess::Read,
        DamagedAccess::MatchingWrite,
        DamagedAccess::Discard,
    ] {
        check_corrupt_source(op);
    }
}

enum DamagedAccess {
    Read,
    MatchingWrite,
    Discard,
}
fn check_corrupt_source(op: DamagedAccess) {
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
    let damaged = std::fs::read(&path).unwrap();
    // Byte zero is damaged; bytes 5..14 still match the request. Equality
    // within that window must not authorize carrying the whole frame.
    let access = match op {
        DamagedAccess::Read => exported.read(1, 1).map(drop),
        DamagedAccess::MatchingWrite => exported.write(5, b"allocated").map(drop),
        DamagedAccess::Discard => exported.discard(0, MAX_PAYLOAD).map(drop),
    };
    assert!(matches!(
        access,
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
    assert!(damaged == std::fs::read(&path).unwrap());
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
fn batched_verification_checks_snapshot_only_frames_before_an_intent() {
    const SNAP: [u8; 16] = [9; 16];
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut pool = LocalPool::create_replayable(&path, ID, size(128)).unwrap();
    pool.create_volume(VOL, 32768).unwrap();
    let old = [0x71; 8192];
    let stamp = pool.write_volume(VOL, 0, &old).unwrap();
    drop(pool);
    let snap =
        LocalPool::snapshot_volume_offline(&path, ID, stamp.generation.get(), VOL, SNAP).unwrap();
    let mut v =
        tidefs_local_member::AttachedVolume::open(&path, ID, VOL, snap.generation.get()).unwrap();
    let current = [0x93; 8192];
    v.complete_block_write(0, &current).unwrap();
    let last = v.flush().unwrap();

    // Prime the exact checked structure for this generation. Damage must
    // still be observed on the next write with the same roots and frontier.
    let pending = [0x62; FRAME_BYTES];
    v.complete_block_write(24576, &pending).unwrap();
    assert_eq!(v.read(24576, FRAME_BYTES).unwrap(), pending);

    let f = OpenOptions::new().write(true).open(&path).unwrap();
    let mut image = std::fs::read(&path).unwrap();
    let offset = image[LABEL_AREA_BYTES as usize..image.len() - LABEL_AREA_BYTES as usize]
        .chunks_exact(FRAME_BYTES)
        .position(|frame| {
            frame.starts_with(b"TIDEFRM\0") && frame[HEADER_BYTES..].iter().all(|&b| b == old[0])
        })
        .unwrap()
        * FRAME_BYTES
        + LABEL_AREA_BYTES as usize
        + HEADER_BYTES;
    f.write_all_at(b"!", offset as u64).unwrap();
    f.sync_all().unwrap();
    image[offset] = b'!';
    // The exported range has no edge to the now damaged snapshot-only data.
    assert_eq!(v.read(0, current.len()).unwrap(), current);
    assert!(matches!(
        v.complete_block_write(16384, &[0x35; FRAME_BYTES]),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
    assert_eq!(std::fs::read(&path).unwrap(), image);
    assert!(matches!(v.flush(), Err(Error::WriterFenced)));
    f.write_all_at(&old[..1], offset as u64).unwrap();
    f.sync_all().unwrap();
    drop(v);
    let mut again =
        tidefs_local_member::AttachedVolume::open(&path, ID, VOL, last.generation.get()).unwrap();
    assert_eq!(again.read(24576, FRAME_BYTES).unwrap(), pending);
    let last = again.flush().unwrap();
    drop(again);
    let reader = MemberReader::open(&path, ID).unwrap();
    let view = reader.recover_pool(last.generation.get()).unwrap();
    assert_eq!(view.stamp(), last);
    assert_eq!(
        view.read_volume_snapshot(VOL, SNAP, 0, old.len()).unwrap(),
        old
    );
    assert_eq!(view.read_volume(VOL, 0, current.len()).unwrap(), current);
}

#[test]
fn interrupted_two_chunk_write_reopens_as_whole_old_or_whole_new_bytes() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let size = size(30);
    let mut p = LocalPool::create_new(&path, ID, size).unwrap();
    p.create_volume(VOL, BLOCK).unwrap();
    let old = [0x23; FRAME_BYTES];
    // The successor drops the first map entry and replaces the second.
    let mut new = [0; FRAME_BYTES];
    new[MAX_PAYLOAD..].fill(0x7d);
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
    for (a, b, stamp, expected) in [
        (&prior, &prior, before, &old),
        (&prior, &current, after, &new),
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
    // Branch from the captured cut; don't pre-repair the image used for the
    // independent takeover below. Only the torn predecessor copy may change.
    let repaired_path = dir.path().join("repaired-member");
    std::fs::write(&repaired_path, &image).unwrap();
    assert_eq!(
        LocalPool::repair_root_copies(&repaired_path, ID, tip.digest).unwrap(),
        (tip, 1)
    );
    let mut repaired_image = image.clone();
    let backup_even = size - LABEL_AREA_BYTES as usize + FRAME_BYTES;
    repaired_image.copy_within(FRAME_BYTES..2 * FRAME_BYTES, backup_even);
    assert!(std::fs::read(&repaired_path).unwrap() == repaired_image);
    let repaired_reader = MemberReader::open(&repaired_path, ID).unwrap();
    let repaired = repaired_reader.recover_pool(5).unwrap();
    assert_eq!(repaired.stamp(), tip);
    assert_eq!(repaired.read_volume(vol, 12288, 8192).unwrap(), expected);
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

#[test]
fn promotion_reserves_every_new_map_frame_before_staging() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut pool = LocalPool::create_new(&path, ID, size(71)).unwrap();
    let chunk = MAX_PAYLOAD;
    pool.create_volume(VOL, 56 * BLOCK).unwrap();
    // Fill the 55-entry leaf. The 56th logical chunk is a hole.
    pool.write_volume(VOL, 0, &vec![0x31; chunk * 30]).unwrap();
    let full = pool
        .write_volume(VOL, (chunk * 30) as u64, &vec![0x72; chunk * 25])
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    assert!(matches!(
        pool.write_volume(VOL, (chunk * 55) as u64, b"x"),
        Err(Error::NoSpace)
    ));
    assert!(std::fs::read(&path).unwrap() == before);
    let mut patch = vec![0; chunk + 1];
    patch[chunk] = 0xb3;
    let swapped = pool.write_volume(VOL, (chunk * 54) as u64, &patch).unwrap();
    assert_eq!(swapped.generation.get(), full.generation.get() + 1);
    drop(pool);
    let reader = MemberReader::open(&path, ID).unwrap();
    let view = reader.recover_pool(swapped.generation.get()).unwrap();
    let mut expected = vec![0x72; chunk];
    expected.extend_from_slice(&patch);
    expected.resize(chunk * 3, 0);
    assert_eq!(
        view.read_volume(VOL, (chunk * 53) as u64, chunk * 3)
            .unwrap(),
        expected
    );
}

#[test]
fn identical_range_carries_verified_frames_but_still_publishes_metadata() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut pool = LocalPool::create_new(&path, ID, size(14)).unwrap();
    pool.create_volume(VOL, BLOCK).unwrap();
    let image = vec![0x57; FRAME_BYTES];
    let first = pool.write_volume(VOL, 0, &image).unwrap();
    let start = MAX_PAYLOAD - 2;
    let same = &image[start..start + 5];
    // Both chunks stay mapped. Only map, catalog and allocator fit.
    let ack = pool.write_volume(VOL, start as u64, same).unwrap();
    assert_eq!(ack.generation.get(), first.generation.get() + 1);
    assert_eq!(pool.view().unwrap().remaining_append_bytes(), 0);
    let before = std::fs::read(&path).unwrap();
    assert!(matches!(
        pool.write_volume(VOL, start as u64, same),
        Err(Error::NoSpace)
    ));
    assert!(before == std::fs::read(&path).unwrap());
    drop(pool);
    let reader = MemberReader::open(&path, ID).unwrap();
    let view = reader.recover_pool(ack.generation.get()).unwrap();
    assert_eq!(view.stamp(), ack);
    assert_eq!(view.read_volume(VOL, 0, FRAME_BYTES).unwrap(), image);
}

#[test]
fn offline_growth_checks_the_mapped_tail_budget_before_writer_takeover() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    // Leave three slots. Growing with a partially filled last data frame
    // needs four; growing a hole would need only two catalog/allocator slots.
    let mut pool = LocalPool::create_new(&path, ID, size(13)).unwrap();
    pool.create_volume(VOL, BLOCK).unwrap();
    let stamp = pool.write_volume(VOL, BLOCK - 1, b"!").unwrap();
    assert_eq!(pool.view().unwrap().remaining_append_bytes(), 3 * BLOCK);
    drop(pool);
    let before = std::fs::read(&path).unwrap();
    assert!(matches!(
        LocalPool::resize_volume_offline(&path, ID, stamp.generation.get(), VOL, 2 * BLOCK),
        Err(Error::NoSpace)
    ));
    assert!(std::fs::read(&path).unwrap() == before);
}

#[test]
fn shrink_protects_zero_mappings_until_discard_releases_them() {
    use tidefs_local_member::AttachedVolume;
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, size(40)).unwrap();
    p.create_volume(VOL, 2 * BLOCK).unwrap();
    p.write_volume(VOL, 2 * BLOCK - 1, b"x").unwrap();
    drop(p);
    let mut owner = AttachedVolume::open(&path, ID, VOL, 0).unwrap();
    let mapped = owner.write_zeroes(BLOCK, BLOCK as usize).unwrap();
    drop(owner);
    let image = std::fs::read(&path).unwrap();
    assert!(matches!(
        LocalPool::resize_volume_offline(&path, ID, mapped.generation.get(), VOL, BLOCK),
        Err(Error::VolumeTailAllocated)
    ));
    assert!(image == std::fs::read(&path).unwrap());
    let mut owner = AttachedVolume::open(&path, ID, VOL, mapped.generation.get()).unwrap();
    let empty = owner.discard(BLOCK, BLOCK as usize).unwrap();
    drop(owner);
    let shrunk =
        LocalPool::resize_volume_offline(&path, ID, empty.generation.get(), VOL, BLOCK).unwrap();
    let reader = MemberReader::open(&path, ID).unwrap();
    let view = reader.recover_pool(shrunk.generation.get()).unwrap();
    assert_eq!(view.volume_capacity(VOL), Some(BLOCK));
    assert_eq!(
        view.read_volume(VOL, 0, BLOCK as usize).unwrap(),
        vec![0; BLOCK as usize]
    );
}

#[test]
fn attached_barriers_require_the_predecessor_mirror_without_repairing_it() {
    use tidefs_local_member::{AttachedNamespace, AttachedVolume};
    let t = tempfile::tempdir().unwrap();
    for (i, (filesystem, backup)) in [(false, false), (false, true), (true, false), (true, true)]
        .into_iter()
        .enumerate()
    {
        let path = t.path().join(i.to_string());
        let bytes = size(48);
        let mut p = LocalPool::create_new(&path, ID, bytes).unwrap();
        if filesystem {
            p.create_filesystem(VOL).unwrap();
        } else {
            p.create_volume(VOL, BLOCK).unwrap();
        }
        drop(p);
        let mut barrier: Box<dyn FnMut() -> Result<tidefs_local_member::RootStamp, Error>> =
            if filesystem {
                let mut ns = AttachedNamespace::writable(&path, ID, VOL, 0).unwrap();
                Box::new(move || ns.barrier(None))
            } else {
                let mut vol = AttachedVolume::open(&path, ID, VOL, 0).unwrap();
                Box::new(move || vol.flush())
            };
        let held = barrier().unwrap();
        let prior = held.generation.get() - 1;
        let at = (1 + prior % 2) * BLOCK + if backup { bytes - LABEL_AREA_BYTES } else { 0 };
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let mut original = [0; FRAME_BYTES];
        f.read_exact_at(&mut original, at).unwrap();
        f.write_all_at(&[0; FRAME_BYTES], at).unwrap();
        f.sync_all().unwrap();
        let damaged = std::fs::read(&path).unwrap();
        // A copy of these exact bytes is recoverable without the writer lock:
        // ordinary recovery requires one witness, not a fully mirrored chain.
        let copy = t.path().join(format!("offline-{i}"));
        std::fs::write(&copy, &damaged).unwrap();
        assert_eq!(
            MemberReader::open(&copy, ID)
                .unwrap()
                .recover_pool(held.generation.get())
                .unwrap()
                .stamp(),
            held
        );
        let reply = barrier();
        assert!(
            matches!(reply, Err(Error::AmbiguousRoots)),
            "filesystem={filesystem}, backup={backup}: {reply:?}"
        );
        assert!(std::fs::read(&path).unwrap() == damaged);
        f.write_all_at(&original, at).unwrap();
        f.sync_all().unwrap();
        assert!(matches!(barrier(), Err(Error::WriterFenced)));
        drop(barrier);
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

#[test]
fn a_sparse_indexed_snapshot_holds_every_page_through_a_live_edit() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut pool = LocalPool::create_reclaimable(&path, ID, size(196)).unwrap();
    let capacity = 8 * 1024 * 1024;
    pool.create_volume(VOL, capacity).unwrap();
    let chunk = MAX_PAYLOAD as u64;
    pool.write_volume(VOL, 0, &vec![0x31; MAX_PAYLOAD * 32])
        .unwrap();
    pool.write_volume(VOL, chunk * 32, &vec![0x72; MAX_PAYLOAD * 24])
        .unwrap();
    let far = capacity - BLOCK;
    let tip = pool.write_volume(VOL, far, &[0x59; 4096]).unwrap();
    drop(pool);
    let snap = [0x73; 16];
    let captured =
        LocalPool::snapshot_volume_offline(&path, ID, tip.generation.get(), VOL, snap).unwrap();
    let mut live =
        tidefs_local_member::AttachedVolume::open(&path, ID, VOL, captured.generation.get())
            .unwrap();
    live.write(chunk * 32 - 4, &[0x12; 8]).unwrap();
    let root = live.flush().unwrap();
    drop(live);
    let reader = MemberReader::open(&path, ID).unwrap();
    let view = reader.recover_pool(root.generation.get()).unwrap();
    assert_eq!(
        view.read_volume_snapshot(VOL, snap, chunk * 32 - 4, 8)
            .unwrap(),
        [0x31, 0x31, 0x31, 0x31, 0x72, 0x72, 0x72, 0x72]
    );
    assert_eq!(view.read_volume(VOL, chunk * 32 - 4, 8).unwrap(), [0x12; 8]);
    assert_eq!(
        view.read_volume_snapshot(VOL, snap, far, 4096).unwrap(),
        [0x59; 4096]
    );
    assert_eq!(
        view.read_volume_snapshot(VOL, snap, far - BLOCK, 4096)
            .unwrap(),
        [0; 4096]
    );
}

#[test]
fn a_cut_during_promotion_keeps_the_old_leaf_or_the_complete_index() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let size = size(100);
    let mut pool = LocalPool::create_new(&path, ID, size).unwrap();
    pool.create_volume(VOL, 64 * BLOCK).unwrap();
    let chunk = MAX_PAYLOAD as u64;
    pool.write_volume(VOL, 0, &vec![0x31; MAX_PAYLOAD * 32])
        .unwrap();
    let before = pool
        .write_volume(VOL, chunk * 32, &vec![0x72; MAX_PAYLOAD * 23])
        .unwrap();
    let primary = (1 + (before.generation.get() + 1) % 2) * BLOCK;
    let backup = size - LABEL_AREA_BYTES + primary;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut prior = [0; FRAME_BYTES];
    file.read_exact_at(&mut prior, primary).unwrap();
    let at = chunk * 55;
    let after = pool.write_volume(VOL, at, b"indexed").unwrap();
    drop(pool);
    let mut current = [0; FRAME_BYTES];
    file.read_exact_at(&mut current, primary).unwrap();
    let mut torn = prior;
    torn[..96].copy_from_slice(&current[..96]);
    for (a, b, stamp, expected) in [
        (&prior, &torn, before, b"\0\0\0\0\0\0\0"),
        (&prior, &current, after, b"indexed"),
        (&current, &current, after, b"indexed"),
    ] {
        file.write_all_at(a, primary).unwrap();
        file.write_all_at(b, backup).unwrap();
        file.sync_all().unwrap();
        let reader = MemberReader::open(&path, ID).unwrap();
        let view = reader.recover_pool(before.generation.get()).unwrap();
        assert_eq!(view.stamp(), stamp);
        assert_eq!(view.read_volume(VOL, at, expected.len()).unwrap(), expected);
        assert_eq!(
            view.read_volume(VOL, chunk * 32 - 1, 2).unwrap(),
            [0x31, 0x72]
        );
    }
}

#[test]
fn intent_barrier_refuses_a_lost_copy_but_cold_takeover_replays_the_other() {
    use tidefs_local_member::AttachedVolume;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("member");
    let mut pool = LocalPool::create_replayable(&path, ID, size(64)).unwrap();
    let base = pool.create_volume(VOL, 32768).unwrap();
    drop(pool);
    let mut volume = AttachedVolume::open(&path, ID, VOL, base.generation.get()).unwrap();
    let stable = [0x73; FRAME_BYTES];
    volume.complete_block_write(0, &stable).unwrap();
    assert_eq!(volume.read(0, stable.len()).unwrap(), stable);

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut label = vec![0; LABEL_AREA_BYTES as usize];
    file.read_exact_at(&mut label, 0).unwrap();
    let offset = label
        .chunks_exact(FRAME_BYTES)
        .position(|slot| slot.starts_with(b"TIDEVINT"))
        .expect("acknowledged block write used the intent lane") as u64
        * BLOCK;
    file.write_all_at(&[0; FRAME_BYTES], offset).unwrap();
    file.sync_all().unwrap();
    assert!(matches!(volume.flush(), Err(Error::ReadbackMismatch)));
    assert!(matches!(
        volume.complete_block_write(0, &stable),
        Err(Error::WriterFenced)
    ));
    drop(volume);
    let mut recovered = AttachedVolume::open(&path, ID, VOL, base.generation.get()).unwrap();
    assert_eq!(recovered.read(0, stable.len()).unwrap(), stable);
    recovered
        .complete_block_write(BLOCK, &[0x51; FRAME_BYTES])
        .unwrap();
    let committed = recovered.flush().unwrap();
    drop(recovered);
    let reader = MemberReader::open(&path, ID).unwrap();
    assert_eq!(
        reader
            .recover_pool(committed.generation.get())
            .unwrap()
            .read_volume(VOL, 0, stable.len())
            .unwrap(),
        stable
    );
}

#[test]
fn a_wide_write_zero_or_discard_can_consume_pending_writes_in_one_successor() {
    use tidefs_local_member::AttachedVolume;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("member");
    let mut pool = LocalPool::create_replayable(&path, ID, size(128)).unwrap();
    let created = pool.create_volume(VOL, 128 << 10).unwrap();
    drop(pool);
    let mut volume = AttachedVolume::open(&path, ID, VOL, created.generation.get()).unwrap();
    let base = volume.flush().unwrap();
    let mut expected = vec![0; 128 << 10];
    for (index, fill) in [0x81u8, 0x72, 0x63].into_iter().enumerate() {
        let at = index * 32768;
        let pending = [fill; FRAME_BYTES];
        volume.complete_block_write(at as u64, &pending).unwrap();
        volume
            .complete_block_write((at + 4096) as u64, &pending)
            .unwrap();
        expected[at..at + 8192].fill(fill);
        assert_eq!(
            volume.read(at as u64, 8192).unwrap(),
            &expected[at..at + 8192]
        );
        match index {
            0 => {
                volume
                    .complete_block_write((at + 4096) as u64, &[0x35; 8192])
                    .unwrap();
                expected[at + 4096..at + 12288].fill(0x35);
            }
            1 => {
                volume.write_zeroes((at + 4096) as u64, 8192).unwrap();
                expected[at + 4096..at + 12288].fill(0);
            }
            _ => {
                volume.discard((at + 4096) as u64, 8192).unwrap();
                expected[at + 4096..at + 12288].fill(0);
            }
        }
        assert_eq!(
            volume.flush().unwrap().generation.get(),
            base.generation.get() + index as u64 + 1
        );
        assert_eq!(volume.read(0, expected.len()).unwrap(), expected);
    }
    drop(volume);
    let reader = MemberReader::open(&path, ID).unwrap();
    let recovered = reader.recover_pool(base.generation.get() + 3).unwrap();
    assert_eq!(
        recovered.read_volume(VOL, 0, expected.len()).unwrap(),
        expected
    );
}
