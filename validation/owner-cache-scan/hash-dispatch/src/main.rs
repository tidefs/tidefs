// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

extern crate blake3;

#[allow(dead_code)]
#[path = "../../../../crates/tidefs-local-object-store/src/record_wire.rs"]
mod record_wire;

use record_wire::{Header, RecordKind, RECORD_FORMAT_VERSION, RECORD_HEADER_LEN};
use std::{hint::black_box, time::Instant};

fn measure<T>(operation: impl Fn() -> T) -> f64 {
    // Rotate over 16 MiB rather than repeatedly hashing one hot buffer.
    const CALLS: usize = 1024;
    let mut samples = [0.0; 7];
    for sample in &mut samples {
        let start = Instant::now();
        for _ in 0..CALLS {
            black_box(operation());
        }
        *sample = start.elapsed().as_secs_f64() * 1e6 / CALLS as f64;
    }
    samples.sort_by(f64::total_cmp);
    samples[3]
}

fn main() {
    let platform = blake3::platform::Platform::detect();
    if cfg!(feature = "portable-control") {
        assert!(matches!(platform, blake3::platform::Platform::Portable));
    }
    println!("dispatch={platform:?} lanes={}", platform.simd_degree());
    let mut rng = 0xa39c_7b41_ea52_6789_u64;
    let bodies: Vec<Vec<u8>> = (0..128)
        .map(|_| {
            (0..128 * 1024)
                .map(|_| {
                    rng ^= rng << 13;
                    rng ^= rng >> 7;
                    rng ^= rng << 17;
                    rng as u8
                })
                .collect()
        })
        .collect();
    let seed = blake3::Hasher::new_derive_key(record_wire::PAYLOAD_CHECKSUM_CONTEXT);
    let trailer_seed = blake3::Hasher::new_derive_key(record_wire::DOMAIN_CONTEXT_PUT_RECORD);
    let headers: Vec<_> = bodies
        .iter()
        .enumerate()
        .map(|(i, bytes)| {
            let row = Header {
                format_version: RECORD_FORMAT_VERSION,
                raw_window_epoch: 0,
                raw_receipt_parent: None,
                raw_receipt_prepared: false,
                kind: RecordKind::Put,
                sequence: i as u64 + 1,
                key: *blake3::hash(&(i as u64).to_le_bytes()).as_bytes(),
                payload_len: bytes.len() as u64,
                payload_checksum: record_wire::checksum64(bytes),
                compression_algorithm: 0,
            };
            let mut header = [0; RECORD_HEADER_LEN];
            record_wire::encode_header(&mut header, row);
            (row, header, record_wire::encode_footer(row))
        })
        .collect();
    let mut fingerprint = blake3::Hasher::new();
    let trailer = |i: usize, bytes: &[u8]| {
        let (row, header, footer) = &headers[i];
        record_wire::integrity_digests(
            &mut trailer_seed.clone(),
            |prefix, payload| *prefix.clone().update(payload).finalize().as_bytes(),
            *row,
            header,
            bytes,
            footer,
        )
    };
    let cached = |bytes: &[u8]| {
        let hash = seed.clone().update(bytes).finalize();
        u64::from_le_bytes(hash.as_bytes()[..8].try_into().unwrap())
    };
    for (i, bytes) in bodies.iter().enumerate() {
        let compact = record_wire::checksum64(bytes);
        assert_eq!(compact, cached(bytes));
        let (body, record) = trailer(i, bytes);
        fingerprint
            .update(&compact.to_le_bytes())
            .update(&body)
            .update(&record)
            .update(blake3::hash(bytes).as_bytes());
    }
    println!("digest_fingerprint={}", fingerprint.finalize());
    let next = std::cell::Cell::new(0);
    let bench = |label, op: &dyn Fn(usize, &[u8])| {
        let elapsed = measure(|| {
            let i = next.get();
            next.set((i + 1) % bodies.len());
            op(i, black_box(&bodies[i]));
        });
        println!("{label} {elapsed:.3} us");
    };
    bench("compact", &|_, bytes| {
        black_box(record_wire::checksum64(bytes));
    });
    bench("compact_cached_seed", &|_, bytes| {
        black_box(cached(bytes));
    });
    bench("trailer", &|i, bytes| {
        black_box(trailer(i, bytes));
    });
    bench("placement", &|_, bytes| {
        black_box(blake3::hash(bytes));
    });
}
