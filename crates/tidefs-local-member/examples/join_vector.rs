// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Emit a scheduled join test from a real file write, not a constructed success record.
use std::num::NonZeroU64;
use std::{fmt::Write, fs, io, path::Path, process::Command};
use tidefs_canonical_frame::{DatasetId, FrameKey, Kind, ObjectId, FRAME_BYTES};
use tidefs_local_member::{
    Error, FreshMember, JoinStatus, MemberIdentity, MemberReader, VerifyInput, VerifyOffer,
    LABEL_AREA_BYTES,
};

fn le(bytes: &[u8]) -> String {
    bytes.iter().rev().fold(String::from("0x"), |mut s, b| {
        write!(s, "{b:02x}").unwrap();
        s
    })
}
// Observed internal VerifyIO transaction: successive offers and the reply
// between them. The simulator does not supply a verdict to the host parser.
struct Tick {
    before: VerifyOffer,
    sampled: VerifyInput,
    after: VerifyOffer,
}
impl Tick {
    fn before_controls(&self) -> u8 {
        self.before[48] >> 3 & 15
    }
    fn after_controls(&self) -> u8 {
        self.after[48] >> 3 & 15
    }
}
fn trace(dir: &Path, koika: &Path, module: &str, query: &str) -> io::Result<Vec<Tick>> {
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
            if line.len() != 660 || !line.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(io::Error::other("malformed start observation"));
            }
            let mut bytes = [0; 330];
            for (i, dst) in bytes.iter_mut().enumerate() {
                *dst = u8::from_str_radix(&line[2 * i..2 * i + 2], 16).map_err(io::Error::other)?;
            }
            Ok(Tick {
                before: bytes[..57].try_into().unwrap(),
                sampled: bytes[57..273].try_into().unwrap(),
                after: bytes[273..].try_into().unwrap(),
            })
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
    let store = FreshMember::create_new(&path, id, 2 * LABEL_AREA_BYTES + 4 * FRAME_BYTES as u64)?;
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
    let third = session.prepare(key, data)?;
    let b3 = third.binding();
    let delayed = third.submit().persist()?;
    let fourth = session.prepare(key, data)?;
    let b4 = fourth.binding();
    let _waiting = fourth.submit().persist()?;
    let tag3 = (u128::from(b3.operation.get()) << 64) | u128::from(b3.session.get());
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
    let starts = trace(
        dir,
        &koika,
        "StartVector",
        &format!("start_observations {args}"),
    )?;
    let [refused, foreign, accepted, busy] = starts.as_slice() else {
        return Err(io::Error::other("expected four start observations").into());
    };
    for (row, binding, receipt, mismatch) in [
        (refused, &b, &receipt, false),
        (foreign, &b, &receipt, true),
        (busy, &b2, &other, false),
    ] {
        let observed = session.observe_start(
            binding,
            row.before_controls(),
            &row.sampled,
            row.after_controls(),
        );
        assert!(matches!(
            (mismatch, observed),
            (true, Err(Error::ReceiptBindingMismatch)) | (false, Err(Error::ReceiptNotAdmitted))
        ));
        assert!(matches!(
            session.take_receipt(binding, receipt),
            Err(Error::ReceiptNotAdmitted)
        ));
    }
    session.observe_start(
        &b,
        accepted.before_controls(),
        &accepted.sampled,
        accepted.after_controls(),
    )?;
    let record = session.take_receipt(&b, &receipt)?;
    let next = trace(
        dir,
        &koika,
        "NextVector",
        &format!(
            "next_observation {manifest} [{words}] {tag:#x} {} {} {} {tag2:#x} {} {} {tag3:#x} {} {}",
            b.ticket,
            b.handle,
            le(&record),
            b2.ticket,
            b2.handle, b3.ticket, b3.handle
        ),
    )?;
    let [held, taken, next, aborted, third_start, reset, late] = next.as_slice() else {
        return Err(io::Error::other("incomplete terminal trace").into());
    };
    assert!(matches!(
        session.observe_take(&b, &held.before, &held.sampled, &held.after),
        Err(Error::InvalidJoinTransfer)
    ));
    assert!(matches!(
        session.observe_take(&b2, &taken.before, &taken.sampled, &taken.after),
        Err(Error::ReceiptBindingMismatch)
    ));
    // An abort request cannot undo the prior handoff. Stable wins this race.
    session.request_abort(&b)?;
    let completed = session.observe_take(&b, &taken.before, &taken.sampled, &taken.after)?;
    assert_eq!(completed.status, JoinStatus::StableLocal);
    assert_eq!(completed.digest, b.placement.frame.digest);
    assert!(matches!(
        session.observe_take(&b, &taken.before, &taken.sampled, &taken.after),
        Err(Error::ReceiptBindingMismatch)
    ));
    session.observe_start(
        &b2,
        next.before_controls(),
        &next.sampled,
        next.after_controls(),
    )?;
    let other_record = session.take_receipt(&b2, &other)?;
    // This branch takes an addressed abort before the handed-off bytes arrive.
    session.request_abort(&b2)?;
    let stopped = session.observe_take(&b2, &aborted.before, &aborted.sampled, &aborted.after)?;
    assert_eq!(stopped.status, JoinStatus::Aborted);
    assert_eq!(stopped.digest, [0; 32]);
    assert_eq!(b.placement.frame, b2.placement.frame);
    assert_ne!(b.placement.offset, b2.placement.offset);
    assert_ne!(record, other_record);
    assert_ne!(b.operation, b2.operation);
    assert_ne!(b.ticket, b2.ticket);
    assert_ne!(b.handle, b2.handle);
    session.observe_start(
        &b3,
        third_start.before_controls(),
        &third_start.sampled,
        third_start.after_controls(),
    )?;
    assert!(matches!(
        session.observe_take(&b3, &reset.before, &reset.sampled, &reset.after),
        Err(Error::ReceiptSessionQuarantined)
    ));
    // The local file already contains the third image. Neither its receipt
    // nor a subsequently delivered terminal event can settle the old Join.
    assert!(matches!(
        session.take_receipt(&b3, &delayed),
        Err(Error::ReceiptSessionQuarantined)
    ));
    assert!(matches!(
        session.observe_take(&b3, &late.before, &late.sampled, &late.after),
        Err(Error::ReceiptSessionQuarantined)
    ));
    let unresolved = session
        .try_finish()
        .err()
        .ok_or_else(|| io::Error::other("restarted after reset"))?;
    let pending = unresolved.outstanding().collect::<Vec<_>>();
    assert_eq!(pending.len(), 2);
    assert!(pending.contains(&&b3) && pending.contains(&&b4));
    drop(unresolved);
    let reopened = MemberReader::open(&path, id)?;
    assert_eq!(&reopened.read_frame(&b.placement)?[..], data);
    assert_eq!(&reopened.read_frame(&b2.placement)?[..], data);
    assert_eq!(&reopened.read_frame(&b3.placement)?[..], data);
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
