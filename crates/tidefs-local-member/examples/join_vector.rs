// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Emit a scheduled join test from a real file write, not a constructed success record.
use std::num::NonZeroU64;
use std::{fmt::Write, fs, io, path::Path, process::Command};
use tidefs_canonical_frame::{DatasetId, FrameKey, Kind, ObjectId, FRAME_BYTES};
use tidefs_local_member::{
    Error, FreshMember, JoinCommand, JoinStatus, MemberIdentity, MemberReader, ResolvedJoin,
    VerifyInput, VerifyOffer, WriteBinding, LABEL_AREA_BYTES,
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
fn join_tag(b: &WriteBinding) -> u128 {
    (u128::from(b.operation.get()) << 64) | u128::from(b.session.get())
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
    let submitted = prepared.submit();
    let command = submitted.command();
    let receipt = submitted.persist()?;
    // Same digest, another destination. The preceding receipt cannot name it.
    let prepared = session.prepare(key, data)?;
    let b2 = prepared.binding();
    let submitted = prepared.submit();
    let command2 = submitted.command();
    let other = submitted.persist()?;
    let third = session.prepare(key, data)?;
    let b3 = third.binding();
    let submitted = third.submit();
    let command3 = submitted.command();
    let delayed = submitted.persist()?;
    let fourth = session.prepare(key, data)?;
    let b4 = fourth.binding();
    let _waiting = fourth.submit().persist()?;
    let registered = session.resolve_join(&command)?;
    let words = registered
        .image
        .chunks_exact(32)
        .map(le)
        .collect::<Vec<_>>()
        .join("; ");
    let mut damaged = *registered.image;
    damaged[64] ^= 1;
    let damaged_hash = blake3::hash(&damaged);
    let tag = join_tag(&b);
    let tag2 = join_tag(&b2);
    let manifest = format!(
        "(Ref 1 {} {} {} {} {} {})",
        data.len(),
        le(&key.object.0),
        key.version,
        key.ordinal,
        le(&key.dataset.0),
        le(&b.placement.frame.digest)
    );
    // These expected page addresses are independent of the encoder. The Coq
    // oracle checks the raw record independently before driving the Rust pins.
    let checked = |binding: &WriteBinding,
                   address: u64,
                   command: &JoinCommand,
                   registered: ResolvedJoin<'_>| {
        format!(
            "(checked_start {manifest} {:#x} {} {} {address:#x} {} {})",
            join_tag(binding),
            binding.ticket,
            binding.handle,
            le(command),
            le(&registered.start)
        )
    };
    let a = checked(&b, 0x100_0000_0000, &command, registered);
    let dir = Path::new(&compiled);
    let starts = trace(
        dir,
        &koika,
        "StartVector",
        &format!("start_observations {a}"),
    )?;
    let [refused, foreign, accepted] = starts.as_slice() else {
        return Err(io::Error::other("expected three start observations").into());
    };
    for (row, descriptor, binding, receipt, mismatch) in [
        (refused, &command, &b, &receipt, false),
        (foreign, &command, &b, &receipt, true),
    ] {
        let observed = session.observe_start(
            descriptor,
            row.before_controls(),
            &row.sampled,
            row.after_controls(),
        );
        assert!(matches!(
            (mismatch, observed),
            (true, Err(Error::ReceiptBindingMismatch)) | (false, Err(Error::ReceiptNotAdmitted))
        ));
        assert!(matches!(
            session.post_receipt(binding, receipt),
            Err(Error::ReceiptNotAdmitted)
        ));
    }
    session.observe_start(
        &command,
        accepted.before_controls(),
        &accepted.sampled,
        accepted.after_controls(),
    )?;
    session.post_receipt(&b, &receipt)?;
    let rx = session.receipt_head()?.expect("posted receipt");
    let record = rx.record;
    let mut receipt_pins = [0; 216];
    rx.drive(&mut receipt_pins);
    let b_bus = checked(
        &b2,
        0x100_0000_1000,
        &command2,
        session.resolve_join(&command2)?,
    );
    let next = trace(
        dir,
        &koika,
        "NextVector",
        &format!(
            "List.firstn 6 (next_observation {manifest} [{words}] {tag:#x} {} {} {} {tag2:#x} {a} {b_bus} 0)",
            b.ticket,
            le(&record), le(&receipt_pins)
        ),
    )?;
    let [busy, presented, held, taken, next, aborted] = next.as_slice() else {
        return Err(io::Error::other("incomplete terminal trace").into());
    };
    assert!(matches!(
        session.observe_start(
            &command2,
            busy.before_controls(),
            &busy.sampled,
            busy.after_controls()
        ),
        Err(Error::ReceiptNotAdmitted)
    ));
    assert!(matches!(
        session.post_receipt(&b2, &other),
        Err(Error::ReceiptNotAdmitted)
    ));
    session.observe_receipt(&b, rx.position, &presented.before, &presented.sampled)?;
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
    session.observe_take(&b, &taken.before, &taken.sampled, &taken.after)?;

    assert!(matches!(
        session.observe_take(&b, &taken.before, &taken.sampled, &taken.after),
        Err(Error::ReceiptBindingMismatch)
    ));
    session.observe_start(
        &command2,
        next.before_controls(),
        &next.sampled,
        next.after_controls(),
    )?;
    session.post_receipt(&b2, &other)?;
    let other_record = session
        .receipt_head()?
        .expect("second posted receipt")
        .record;
    // This branch takes an addressed abort before the handed-off bytes arrive.
    session.request_abort(&b2)?;
    session.observe_take(&b2, &aborted.before, &aborted.sampled, &aborted.after)?;
    assert!(session.discard_stale_receipt()?);
    assert!(session.receipt_head()?.is_none());
    // The host did not poll between takes. Validate both actual wire records
    // in order, and check that neither the held nor duplicate tick added one.
    for (binding, code, digest, status) in [
        (&b, 2u32, b.placement.frame.digest, JoinStatus::StableLocal),
        (&b2, 5u32, [0; 32], JoinStatus::Aborted),
    ] {
        let completion = session
            .poll_completion()?
            .ok_or_else(|| io::Error::other("lost completion"))?;
        assert_eq!(completion.binding, *binding);
        assert_eq!(completion.status, status);
        let mut expected = Vec::new();
        for field in [binding.session, binding.operation, binding.ticket] {
            expected.extend(field.get().to_le_bytes());
        }
        expected.extend(code.to_le_bytes());
        expected.extend([0; 4]);
        expected.extend(digest);
        assert_eq!(completion.record().as_slice(), expected);
    }
    assert!(session.poll_completion()?.is_none());
    assert_eq!(b.placement.frame, b2.placement.frame);
    assert_ne!(b.placement.offset, b2.placement.offset);
    assert_ne!(record, other_record);
    assert_ne!(b.operation, b2.operation);
    assert_ne!(b.ticket, b2.ticket);
    assert_ne!(b.handle, b2.handle);
    let c = checked(
        &b3,
        0x100_0000_2000,
        &command3,
        session.resolve_join(&command3)?,
    );
    // Replay the same scheduled prefix; the third page is not resolved before
    // the second command has actually advanced the host's queue head.
    let last = trace(dir, &koika, "LastVector", &format!("List.skipn 6 (next_observation {manifest} [{words}] {tag:#x} {} {} {} {tag2:#x} {a} {b_bus} {c})", b.ticket, le(&record), le(&receipt_pins)))?;
    let [third_start, reset, late] = last.as_slice() else {
        return Err(io::Error::other("incomplete third trace").into());
    };
    session.observe_start(
        &command3,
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
        session.post_receipt(&b3, &delayed),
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
        "From Coq Require Import Extraction ExtrOcamlBasic.\nExtraction \"file_history.ml\" from_file."
    );
    println!("Definition join_vector_complete := true.");
    Ok(())
}
