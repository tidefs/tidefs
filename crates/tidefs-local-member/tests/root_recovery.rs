// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]
use std::fs::{File, OpenOptions};
use std::num::NonZeroU64;
use std::os::unix::fs::FileExt;
use std::path::Path;
use tidefs_canonical_frame::{FrameError, FRAME_BYTES, HEADER_BYTES};
use tidefs_local_member::{
    Error, FreshMember, MemberIdentity, MemberReader, PoolTree, RootSet, LABEL_AREA_BYTES,
};

const ID: MemberIdentity = MemberIdentity {
    pool: [7; 16],
    member: [11; 16],
};
const SIZE: u64 = 2 * LABEL_AREA_BYTES + 16 * (FRAME_BYTES as u64);
fn create(path: &Path) -> FreshMember {
    FreshMember::create_new(path, ID, SIZE).unwrap()
}
fn roots(w: &mut FreshMember, rev: u64) -> RootSet {
    let mut store = |role: PoolTree| {
        w.persist_frame(
            role.key(ID.pool, NonZeroU64::new(rev).unwrap()),
            &[rev as u8; 7],
        )
        .unwrap()
    };
    RootSet {
        catalog: store(PoolTree::Catalog),
        allocator: store(PoolTree::Allocator),
        lifecycle: store(PoolTree::Lifecycle),
    }
}
fn read(path: &Path) -> MemberReader {
    MemberReader::open(path, ID).unwrap()
}
fn sector(path: &Path, offset: u64) -> [u8; FRAME_BYTES] {
    let mut s = [0; FRAME_BYTES];
    File::open(path)
        .unwrap()
        .read_exact_at(&mut s, offset)
        .unwrap();
    s
}
fn overwrite(path: &Path, offset: u64, bytes: &[u8]) {
    let f = OpenOptions::new().write(true).open(path).unwrap();
    f.write_all_at(bytes, offset).unwrap();
    f.sync_all().unwrap();
}

#[test]
fn discovers_the_published_set_not_the_last_staged_frames() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("member");
    let mut w = create(&p);
    let a = roots(&mut w, 1);
    assert!(matches!(
        w.reader().recover_root(0),
        Err(Error::NoPublishedRoot)
    ));
    let first = w.publish_root(a).unwrap();
    assert_eq!(first.generation.get(), 1);
    let next = w
        .persist_frame(
            PoolTree::Catalog.key(ID.pool, NonZeroU64::new(2).unwrap()),
            b"next catalog",
        )
        .unwrap();
    let bad = RootSet {
        catalog: a.allocator,
        ..a
    };
    assert!(matches!(w.publish_root(bad), Err(Error::InvalidRoot)));
    let second = w.publish_root(RootSet { catalog: next, ..a }).unwrap();
    let _unpublished = roots(&mut w, 3);
    drop(w);
    let m = read(&p);
    let chosen = m.recover_root(2).unwrap();
    assert_eq!(chosen.stamp, second);
    assert_eq!(chosen.roots.allocator, a.allocator);
    assert_eq!(
        m.read_frame(&chosen.roots.catalog).unwrap(),
        b"next catalog"
    );
    assert!(matches!(m.recover_root(3), Err(Error::RootBelowFloor)));
}

#[test]
fn reset_quarantines_candidate_but_reopen_selects_the_published_root() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("member");
    let mut w = create(&p);
    let old = roots(&mut w, 1);
    let stamp = w.publish_root(old).unwrap();
    let mut session = w.receipt_session(NonZeroU64::MIN).unwrap();
    let key = PoolTree::Catalog.key(ID.pool, NonZeroU64::new(2).unwrap());
    let next = session.prepare(key, b"unpublished catalog").unwrap();
    let b = next.binding();
    let submitted = next.submit();
    let command = submitted.command();
    let receipt = submitted.persist().unwrap();
    session
        .observe_start(&command, 4, &b.join_start(), 2)
        .unwrap();
    // Trying to finish early does not lose the outstanding binding or unlock
    // the file. The observer still has to handle the reset that follows.
    let mut session = session.try_finish().err().expect("pending operation");
    assert!(matches!(MemberReader::open(&p, ID), Err(Error::MemberBusy)));
    let mut bus = b.join_start();
    bus[32] |= 8;
    let mut foreign = command;
    foreign[16] ^= 1;
    assert!(matches!(
        session.observe_start(&foreign, 2, &bus, 4),
        Err(Error::ReceiptSessionQuarantined)
    ));
    assert!(matches!(
        session.resolve_join(&command),
        Err(Error::ReceiptSessionQuarantined)
    ));
    assert!(matches!(
        session.post_receipt(&b, &receipt),
        Err(Error::ReceiptSessionQuarantined)
    ));
    assert!(matches!(
        session.prepare(key, b"retry"),
        Err(Error::ReceiptSessionQuarantined)
    ));
    assert!(matches!(
        session.request_abort(&b),
        Err(Error::ReceiptSessionQuarantined)
    ));
    assert!(matches!(
        session.observe_control(&[0; 216]),
        Err(Error::ReceiptSessionQuarantined)
    ));
    let session = session
        .try_finish()
        .err()
        .expect("reset cannot return writer");
    assert!(session.outstanding().copied().eq([b]));
    drop(session);
    // This synchronous file carrier has no outstanding DMA. Do not recover
    // the candidate just because its bytes and digest survive a reopen.
    let reopened = read(&p);
    assert_eq!(
        reopened.read_frame(&b.placement).unwrap(),
        b"unpublished catalog"
    );
    let selected = reopened.recover_root(stamp.generation.get()).unwrap();
    assert_eq!(selected.stamp, stamp);
    assert_eq!(selected.roots, old);
}

#[test]
fn a_bad_latest_frame_or_loss_of_both_latest_checksums_never_falls_back() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("member");
    let mut w = create(&p);
    let a = roots(&mut w, 1);
    w.publish_root(a).unwrap();
    let b = roots(&mut w, 2);
    w.publish_root(b).unwrap();
    drop(w);
    overwrite(&p, b.catalog.offset + HEADER_BYTES as u64, b"X");
    assert!(matches!(
        read(&p).recover_root(0),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
    for base in [0, SIZE - LABEL_AREA_BYTES] {
        overwrite(&p, base + FRAME_BYTES as u64, b"X");
    }
    assert!(matches!(
        read(&p).recover_root(0),
        Err(Error::UnwitnessedRootPair {
            odd: false,
            observed: tidefs_local_member::RootPair {
                primary: tidefs_local_member::RootCopy::Damaged,
                backup: tidefs_local_member::RootCopy::Damaged
            }
        })
    ));
}

#[test]
fn interrupted_third_publish_selects_an_intact_tip_and_recovery_is_read_only() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("member");
    let mut w = create(&p);
    let a = roots(&mut w, 1);
    w.publish_root(a).unwrap();
    let b = roots(&mut w, 2);
    let g2 = w.publish_root(b).unwrap();
    let odd = 2 * FRAME_BYTES as u64;
    let backup = SIZE - LABEL_AREA_BYTES + odd;
    let old = sector(&p, odd);
    let c = roots(&mut w, 3);
    let g3 = w.publish_root(c).unwrap();
    drop(w);
    let new = sector(&p, odd);
    // Reconstruct protocol cuts from actual emitted sectors, not a second encoder.
    let mut torn = new;
    torn[FRAME_BYTES - 32..].copy_from_slice(&old[FRAME_BYTES - 32..]);
    for (primary, other, want) in [
        (&old, &old, g2),
        (&old, &torn, g2),
        (&old, &new, g3),
        (&torn, &new, g3),
        (&new, &new, g3),
    ] {
        overwrite(&p, odd, primary);
        overwrite(&p, backup, other);
        for _ in 0..2 {
            assert_eq!(read(&p).recover_root(0).unwrap().stamp, want);
        }
        assert_eq!(&sector(&p, odd), primary);
        assert_eq!(&sector(&p, backup), other);
    }
}

#[test]
fn rejects_conflicting_tips_and_broken_predecessors_with_valid_checksums() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("member");
    let mut w = create(&p);
    let a = roots(&mut w, 1);
    w.publish_root(a).unwrap();
    let b = roots(&mut w, 2);
    w.publish_root(b).unwrap();
    drop(w);
    let even = FRAME_BYTES as u64;
    let backup = SIZE - LABEL_AREA_BYTES + even;
    let mut bad = sector(&p, even);
    bad[72] ^= 1;
    let end = FRAME_BYTES - 32;
    let hash = blake3::hash(&bad[..end]);
    bad[end..].copy_from_slice(hash.as_bytes());
    overwrite(&p, backup, &bad);
    assert!(matches!(
        read(&p).recover_root(0),
        Err(Error::AmbiguousRoots)
    ));
    overwrite(&p, even, &bad);
    assert!(matches!(
        read(&p).recover_root(0),
        Err(Error::BrokenRootLink { previous, current })
            if previous.get() == 1 && current.get() == 2
    ));
}
