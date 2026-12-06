// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Emit a scheduled join test from a real file write, not a constructed success record.
use std::num::NonZeroU64;
use std::{fmt::Write, fs, io, path::Path, process::Command};
use tidefs_canonical_frame::{DatasetId, FrameKey, Kind, ObjectId, FRAME_BYTES};
use tidefs_local_member::{
    Error, FreshMember, MemberIdentity, MemberReader, VerifyInput, LABEL_AREA_BYTES,
};

fn le(bytes: &[u8]) -> String {
    bytes.iter().rev().fold(String::from("0x"), |mut s, b| {
        write!(s, "{b:02x}").unwrap();
        s
    })
}
// Keep the receipt session live while Coq runs the start transactions. The
// only return data are before-controls, sampled input bytes, after-controls.
fn start_trace(
    dir: &Path,
    koika: &Path,
    module: &str,
    query: &str,
) -> io::Result<Vec<(u8, VerifyInput, u8)>> {
    fs::write(dir.join(format!("{module}.v")), format!("From Koika Require Import TypedSemantics.\nRequire Import FrameReplay StartReplay.\nOpen Scope N_scope.\nSet Printing Width 10000.\nRedirect \"starts\" Eval vm_compute in (hex_rows ({query})).\n"))?;
    let output = dir.join("starts.out");
    if output.exists() {
        fs::remove_file(&output)?;
    }
    let run = Command::new("coqc")
        .current_dir(dir)
        .args(["-q", "-R"])
        .arg(koika)
        .arg("Koika")
        .arg(format!("{module}.v"))
        .output()?;
    if !run.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&run.stderr)));
    }
    let text = fs::read_to_string(output)?;
    let (_, quoted) = text
        .split_once('"')
        .ok_or_else(|| io::Error::other("missing start trace"))?;
    let (rows, _) = quoted
        .split_once('"')
        .ok_or_else(|| io::Error::other("truncated start trace"))?;
    rows.lines()
        .map(|line| {
            if line.len() != 436 || !line.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(io::Error::other("malformed start observation"));
            }
            let mut bytes = [0; 218];
            for (i, dst) in bytes.iter_mut().enumerate() {
                *dst = u8::from_str_radix(&line[2 * i..2 * i + 2], 16).map_err(io::Error::other)?;
            }
            Ok((bytes[0], bytes[1..217].try_into().unwrap(), bytes[217]))
        })
        .collect()
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let [koika, compiled]: [std::ffi::OsString; 2] = std::env::args_os()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| io::Error::other("usage: join_vector KOIKA_COQ_DIR COMPILED_FRAME_DIR"))?;
    let koika = fs::canonicalize(koika)?;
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
    let tag = (u128::from(b.operation.get()) << 64) | u128::from(b.session.get());
    let tag2 = (u128::from(b2.operation.get()) << 64) | u128::from(b2.session.get());
    let manifest = format!(
        "(Ref 1 {} {} {} {} {} {})",
        data.len(),
        le(&key.object.0),
        key.version,
        key.ordinal,
        le(&key.dataset.0),
        le(&b.placement.frame.digest)
    );
    let args = format!(
        "{manifest} {tag:#x} {} {} {tag2:#x} {} {}",
        b.ticket, b.handle, b2.ticket, b2.handle
    );
    let dir = Path::new(&compiled);
    let trace = start_trace(
        dir,
        &koika,
        "StartVector",
        &format!("start_observations {args}"),
    )?;
    let [refused, reset, foreign, accepted, busy] = trace.as_slice() else {
        return Err(io::Error::other("expected five start observations").into());
    };
    for (row, binding, receipt, mismatch) in [
        (refused, &b, &receipt, false),
        (reset, &b, &receipt, false),
        (foreign, &b, &receipt, true),
        (busy, &b2, &other, false),
    ] {
        let observed = session.observe_start(binding, row.0, &row.1, row.2);
        assert!(matches!(
            (mismatch, observed),
            (true, Err(Error::ReceiptBindingMismatch)) | (false, Err(Error::ReceiptNotAdmitted))
        ));
        assert!(matches!(
            session.take_receipt(binding, receipt),
            Err(Error::ReceiptNotAdmitted)
        ));
    }
    session.observe_start(&b, accepted.0, &accepted.1, accepted.2)?;
    let record = session.take_receipt(&b, &receipt)?;
    let next = start_trace(
        dir,
        &koika,
        "NextVector",
        &format!(
            "next_observation {manifest} [{words}] {tag:#x} {} {} {} {tag2:#x} {} {}",
            b.ticket,
            b.handle,
            le(&record),
            b2.ticket,
            b2.handle
        ),
    )?;
    let [next] = next.as_slice() else {
        return Err(io::Error::other("no second start after Join").into());
    };
    session.observe_start(&b2, next.0, &next.1, next.2)?;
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
    println!("From Koika Require Import TypedSemantics.\nRequire Import FrameReplay JoinReplay.\nImport ListNotations.\nOpen Scope N_scope.");
    println!(
        "Definition from_file := histories {manifest} [{words}] {tag:#x} {} {} {} {tag2:#x} {} {} {} {}.",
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
