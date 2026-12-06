// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]
use std::fs::{File, OpenOptions};
use std::num::NonZeroU64;
use std::os::unix::fs::FileExt;
use tidefs_canonical_frame::{
    DatasetId, FrameError, FrameKey, Kind, ObjectId, FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD,
};
use tidefs_local_member::{Error, FreshMember, MemberIdentity, MemberReader, LABEL_AREA_BYTES};

const BLOCK: u64 = FRAME_BYTES as u64;
const ID: MemberIdentity = MemberIdentity {
    pool: [0x19; 16],
    member: [0xbb; 16],
};
const KEY: FrameKey = FrameKey {
    kind: Kind::Data,
    object: ObjectId([3; 16]),
    version: 13,
    ordinal: 0,
    dataset: DatasetId([5; 16]),
};

#[test]
fn receipts_distinguish_equal_frames_and_abandoned_preparations() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut store = FreshMember::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 2 * BLOCK).unwrap();
    let epoch = NonZeroU64::new(0x0123_4567_89ab_cdef).unwrap();
    let mut session = store.receipt_session(epoch).unwrap();
    let abandoned = session.prepare(KEY, b"dropped").unwrap().binding();
    let first = session.prepare(KEY, b"same").unwrap();
    let a = first.binding();
    let first = first.persist().unwrap();
    let second = session.prepare(KEY, b"same").unwrap();
    let b = second.binding();
    let second = second.persist().unwrap();
    assert_eq!(a.placement.offset, abandoned.placement.offset);
    assert_ne!(a.handle, abandoned.handle);
    assert_ne!(a.placement.offset, b.placement.offset);
    assert_eq!(a.placement.frame, b.placement.frame);
    let rejects = |wrong| {
        assert!(matches!(
            first.wire_for(&wrong),
            Err(Error::ReceiptBindingMismatch)
        ));
    };
    rejects(abandoned);
    rejects(b);
    // Each substitution below preserves all 512 wire bits. Only the host
    // retains the actual location, both generations and the full reference.
    let mut wrong = a;
    wrong.placement.offset = b.placement.offset;
    rejects(wrong);
    let mut wrong = a;
    wrong.placement.identity.member[0] ^= 1;
    rejects(wrong);
    let mut wrong = a;
    wrong.placement.identity.pool[0] ^= 1;
    rejects(wrong);
    let mut wrong = a;
    wrong.placement.allocation_generation = NonZeroU64::new(2).unwrap();
    rejects(wrong);
    let mut wrong = a;
    wrong.placement_generation = NonZeroU64::new(2).unwrap();
    rejects(wrong);
    let mut wrong = a;
    wrong.placement.frame.key.ordinal += 1;
    rejects(wrong);
    let mut wrong = a;
    wrong.placement.frame.payload_len -= 1;
    rejects(wrong);
    let first = first.wire_for(&a).unwrap();
    let second = second.wire_for(&b).unwrap();
    assert_ne!(first, second);
    drop(store);
    let reader = MemberReader::open(&path, ID).unwrap();
    for (record, binding) in [(first, a), (second, b)] {
        assert_eq!(&record[..8], &epoch.get().to_le_bytes());
        assert_eq!(&record[8..16], &binding.operation.get().to_le_bytes());
        assert_eq!(&record[16..24], &binding.ticket.get().to_le_bytes());
        assert_eq!(&record[24..32], &binding.handle.get().to_le_bytes());
        assert_eq!(record[32..], binding.placement.frame.digest);
        assert_eq!(reader.read_frame(&binding.placement).unwrap(), b"same");
    }
}

#[test]
fn reopen_and_verify_frames_without_reusing_or_crossing_label_space() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 2 * BLOCK;
    let (a, b) = {
        let mut writer = FreshMember::create_new(&p, ID, size).unwrap();
        assert!(matches!(
            writer.persist_frame(KEY, &[0; MAX_PAYLOAD + 1]),
            Err(Error::Frame(FrameError::PayloadTooLarge))
        ));
        let a = writer.persist_frame(KEY, b"old content").unwrap();
        let b = writer
            .persist_frame(FrameKey { version: 14, ..KEY }, b"new content")
            .unwrap();
        assert_eq!(
            (a.offset, b.offset),
            (LABEL_AREA_BYTES, LABEL_AREA_BYTES + BLOCK)
        );
        assert!(matches!(
            writer.persist_frame(KEY, b"no room"),
            Err(Error::NoSpace)
        ));
        (a, b)
    };
    let reader = MemberReader::open(&p, ID).unwrap();
    assert_eq!(reader.read_frame(&a).unwrap(), b"old content");
    assert_eq!(reader.read_frame(&b).unwrap(), b"new content");
    // Wrong references must not be interpreted by parsing whatever is at the offset.
    let mut bad = a;
    for offset in [0, a.offset + 1, size - LABEL_AREA_BYTES, u64::MAX] {
        bad.offset = offset;
        assert!(matches!(reader.read_frame(&bad), Err(Error::InvalidOffset)));
    }
    bad.offset = b.offset;
    assert!(matches!(
        reader.read_frame(&bad),
        Err(Error::Frame(FrameError::HeaderMismatch))
    ));
    bad = a;
    bad.identity.member[0] ^= 1;
    assert!(matches!(reader.read_frame(&bad), Err(Error::WrongMember)));
    bad = a;
    bad.allocation_generation = NonZeroU64::new(2).unwrap();
    assert!(matches!(
        reader.read_frame(&bad),
        Err(Error::UnsupportedAllocationGeneration)
    ));
    drop(reader);
    let media = OpenOptions::new().write(true).open(&p).unwrap();
    media
        .write_all_at(b"X", a.offset + HEADER_BYTES as u64)
        .unwrap();
    media.sync_all().unwrap();
    drop(media);
    let reopened = MemberReader::open(&p, ID).unwrap();
    assert!(matches!(
        reopened.read_frame(&a),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
    assert_eq!(reopened.read_frame(&b).unwrap(), b"new content");
}

#[test]
fn create_is_nondestructive_and_both_labels_must_match_expected_identity() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("member");
    for size in [
        0,
        2 * LABEL_AREA_BYTES,
        2 * LABEL_AREA_BYTES + BLOCK + 1,
        1 << 63,
    ] {
        assert!(matches!(
            FreshMember::create_new(&p, ID, size),
            Err(Error::InvalidCapacity)
        ));
        assert!(!p.exists());
    }
    let size = 2 * LABEL_AREA_BYTES + BLOCK;
    drop(FreshMember::create_new(&p, ID, size).unwrap());
    assert!(
        matches!(FreshMember::create_new(&p, ID, size),Err(Error::Io(e)) if e.kind()==std::io::ErrorKind::AlreadyExists)
    );
    let alias = t.path().join("member-link");
    std::os::unix::fs::symlink(&p, &alias).unwrap();
    assert!(matches!(MemberReader::open(&alias, ID), Err(Error::Io(_))));
    let mut foreign = ID;
    foreign.pool[2] ^= 2;
    assert!(matches!(
        MemberReader::open(&p, foreign),
        Err(Error::LabelMismatch { offset: 0 })
    ));
    let backup = size - LABEL_AREA_BYTES;
    let mut labels = [[0; FRAME_BYTES]; 2];
    let read = File::open(&p).unwrap();
    read.read_exact_at(&mut labels[0], 0).unwrap();
    read.read_exact_at(&mut labels[1], backup).unwrap();
    assert_eq!(labels[0], labels[1]);
    let media = OpenOptions::new().write(true).open(&p).unwrap();
    media.write_all_at(b"!", backup).unwrap();
    media.sync_all().unwrap();
    assert!(
        matches!(MemberReader::open(&p, ID),Err(Error::LabelMismatch { offset }) if offset == backup)
    );
}
