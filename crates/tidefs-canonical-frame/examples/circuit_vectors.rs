// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Emit kernel-checkable Kôika replay cases using the production Rust verifier.
use std::fmt::Write;
use tidefs_canonical_frame::{
    encode_into, verify, DatasetId, FrameError, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES,
    MAX_PAYLOAD,
};

// Coq bitvectors put lane zero in the low bits. No host-endian casts.
fn le(bytes: &[u8]) -> String {
    let mut s = String::from("0x");
    for b in bytes.iter().rev() {
        write!(s, "{b:02x}").unwrap();
    }
    s
}
fn emit(replays: &mut Vec<String>, name: &str, reference: FrameRef, bytes: &[u8], done: bool) {
    let code = match verify(&reference, bytes) {
        // A pending hash has no comparable value. Structural errors still win.
        Ok(_) | Err(FrameError::DigestMismatch) if !done => 6,
        Ok(_) => 0,
        Err(FrameError::WrongFrameSize) => 1,
        Err(FrameError::PayloadTooLarge) => 2,
        Err(FrameError::HeaderMismatch) => 3,
        Err(FrameError::NonzeroPadding) => 4,
        Err(FrameError::DigestMismatch) => 5,
    };
    let kind = match reference.key.kind {
        Kind::Data => 1,
        Kind::Metadata => 2,
    };
    // These are the fields of the independent reference, NOT parsed from bytes.
    let m = format!(
        "(Ref {kind} {} {} {} {} {} {})",
        reference.payload_len,
        le(&reference.key.object.0),
        reference.key.version,
        reference.key.ordinal,
        le(&reference.key.dataset.0),
        le(&reference.digest)
    );
    let beats = bytes.chunks(32).map(le).collect::<Vec<_>>().join("; ");
    let actual = le(blake3::hash(bytes).as_bytes());
    println!("Example {name} : replay {m} {} {actual} {done} [{beats}] = {code}%nat.\nProof. vm_compute. reflexivity. Qed.", bytes.len());
    // These run the scheduled engine, not a hash oracle wired into the design.
    let integrated = match name {
        "payload_4032" => Some("interrupted"),
        "wrong_digest_31" | "bad_dataset" | "bad_last_padding" | "bad_expected_len_4033" => {
            Some("integrated")
        }
        _ => None,
    };
    if let Some(trace) = integrated {
        println!("Definition verify_{name} := {trace} {m} [{beats}] {code} {actual}.");
        replays.push(format!("verify_{name}"));
    }
    let engine = match name {
        "payload_4032" => "reset_then_hash",
        "payload_0" | "last_payload_byte_changed" | "bad_last_padding" => "verify_result power_up",
        _ => return,
    };
    println!("Definition engine_{name} := {engine} {m} [{beats}] {actual} {code}%nat.");
    replays.push(format!("engine_{name}"));
}
fn main() {
    println!("From Koika Require Import CircuitSemantics.\nRequire Import FrameReplay HashReplay VerifyReplay.\nImport ListNotations.\nOpen Scope N_scope.");
    let mut replays = Vec::new();
    let key = FrameKey {
        kind: Kind::Data,
        object: ObjectId(*b"0123456789abcdef"),
        dataset: DatasetId(*b"fedcba9876543210"),
        version: 0x8877665544332211,
        ordinal: 0xfedcba9876543210,
    };
    let data: Vec<_> = (0..MAX_PAYLOAD).map(|i| (1 + i % 251) as u8).collect();
    let mut img = [0; FRAME_BYTES];
    for n in [0, 1, 31, 32, 33, MAX_PAYLOAD - 1, MAX_PAYLOAD] {
        let kind = if n % 2 == 0 {
            Kind::Metadata
        } else {
            Kind::Data
        };
        let r = encode_into(FrameKey { kind, ..key }, &data[..n], &mut img).unwrap();
        emit(&mut replays, &format!("payload_{n}"), r, &img, true);
    }
    let r = encode_into(key, &data[..33], &mut img).unwrap();
    for (name, offset) in [
        ("domain", 0),
        ("format", 8),
        ("kind", 10),
        ("len", 12),
        ("object", 16),
        ("version", 39),
        ("ordinal", 47),
        ("dataset", 63),
        ("first_padding", 97),
        ("last_padding", 4095),
    ] {
        let mut bad = img;
        bad[offset] ^= 0x80;
        // A matching hash cannot excuse an invalid identity or representation.
        let matching = FrameRef {
            digest: *blake3::hash(&bad).as_bytes(),
            ..r
        };
        emit(&mut replays, &format!("bad_{name}"), matching, &bad, true);
    }
    let mut corrupt = img;
    corrupt[96] ^= 0x80;
    emit(&mut replays, "last_payload_byte_changed", r, &corrupt, true);
    for i in [0, 31] {
        let mut wrong = r;
        wrong.digest[i] ^= 1;
        emit(
            &mut replays,
            &format!("wrong_digest_{i}"),
            wrong,
            &img,
            true,
        );
    }
    emit(&mut replays, "hash_not_finished", r, &img, false);
    emit(
        &mut replays,
        "hash_not_finished_wrong_digest",
        r,
        &corrupt,
        false,
    );
    emit(&mut replays, "too_short", r, &img[..4095], true);
    let mut long = img.to_vec();
    long.push(0);
    emit(&mut replays, "too_long", r, &long, true);
    for len in [4033, u32::MAX] {
        emit(
            &mut replays,
            &format!("bad_expected_len_{len}"),
            FrameRef {
                payload_len: len,
                ..r
            },
            &img,
            true,
        );
    }
    println!("From Coq Require Import Strings.String Extraction ExtrOcamlBasic ExtrOcamlString.");
    println!("Definition scheduled_replays : list (string * bool) := [");
    for (i, replay) in replays.iter().enumerate() {
        let sep = if i + 1 == replays.len() { "" } else { ";" };
        println!("  (\"{replay}\"%string, {replay}){sep}");
    }
    println!("].\nExtraction \"scheduled_replays.ml\" scheduled_replays.");
    println!("Definition frame_vectors_complete := true.");
}
