// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Emit a scheduled join test from a real file write, not a constructed success record.
use std::fmt::Write;
use std::num::NonZeroU64;
use tidefs_canonical_frame::{DatasetId, FrameKey, Kind, ObjectId, FRAME_BYTES};
use tidefs_local_member::{FreshMember, MemberIdentity, MemberReader, LABEL_AREA_BYTES};

fn le(bytes: &[u8]) -> String {
    bytes.iter().rev().fold(String::from("0x"), |mut s, b| {
        write!(s, "{b:02x}").unwrap();
        s
    })
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("member");
    let id = MemberIdentity {
        pool: [1; 16],
        member: [2; 16],
    };
    let key = FrameKey {
        kind: Kind::Data,
        object: ObjectId([3; 16]),
        dataset: DatasetId([4; 16]),
        version: 5,
        ordinal: 7,
    };
    let data = b"local fence, not a published root";
    let mut store =
        FreshMember::create_new(&path, id, 2 * LABEL_AREA_BYTES + 2 * FRAME_BYTES as u64)?;
    let mut session = store.receipt_session(NonZeroU64::new(0xabcd000123451234).unwrap())?;
    let discarded = session.prepare(key, b"never submitted")?.binding();
    let prepared = session.prepare(key, data)?;
    let b = prepared.binding();
    assert_eq!(b.placement.offset, discarded.placement.offset);
    assert_ne!(b.handle, discarded.handle);
    let words = prepared
        .image()
        .chunks_exact(32)
        .map(le)
        .collect::<Vec<_>>()
        .join("; ");
    let mut damaged = *prepared.image();
    damaged[64] ^= 1;
    let damaged_hash = blake3::hash(&damaged);
    let receipt = prepared.submit().persist()?;
    // Same digest, another destination. The preceding receipt cannot name it.
    let prepared = session.prepare(key, data)?;
    let b2 = prepared.binding();
    let other = prepared.submit().persist()?;
    // The test driver supplies admission observations, not the file adapter.
    session.acknowledge_admission(&b)?;
    session.acknowledge_admission(&b2)?;
    let record = session.take_receipt(&b, &receipt)?;
    let other_record = session.take_receipt(&b2, &other)?;
    assert_eq!(b.placement.frame, b2.placement.frame);
    assert_ne!(b.placement.offset, b2.placement.offset);
    assert_ne!(record, other_record);
    assert_ne!(b.operation, b2.operation);
    assert_ne!(b.ticket, b2.ticket);
    assert_ne!(b.handle, b2.handle);
    drop(store);
    let reopened = MemberReader::open(&path, id)?;
    assert_eq!(&reopened.read_frame(&b.placement)?[..], data);
    assert_eq!(&reopened.read_frame(&b2.placement)?[..], data);
    let tag2 = (u128::from(b2.operation.get()) << 64) | u128::from(b2.session.get());
    let tag = (u128::from(b.operation.get()) << 64) | u128::from(b.session.get());
    println!("From Koika Require Import TypedSemantics.\nRequire Import FrameReplay JoinReplay.\nImport ListNotations.\nOpen Scope N_scope.");
    println!(
        "Definition from_file := histories (Ref 1 {} {} {} {} {} {}) [{words}] {tag:#x} {} {} {} {tag2:#x} {} {} {} {}.",
        data.len(),
        le(&key.object.0),
        key.version,
        key.ordinal,
        le(&key.dataset.0),
        le(&b.placement.frame.digest),
        b.ticket,
        b.handle,
        le(&record),
        b2.ticket,
        b2.handle,
        le(&other_record),
        le(damaged_hash.as_bytes())
    );
    println!(
        "Goal True. let ok := eval vm_compute in from_file in constr_eq ok true; exact I. Qed."
    );
    println!("Definition join_vector_complete := true.");
    Ok(())
}
