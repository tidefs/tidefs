// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Warm in-memory verification cost for one canonical volume, without a carrier.
use std::hint::black_box;
use std::io::{self, Read};
use std::num::NonZeroU64;
use std::time::Instant;
use tidefs_canonical_frame::{
    encode_into, verify, volume_wire, DatasetId, Kind, FRAME_BYTES, MAX_PAYLOAD,
};

const SIZE: usize = 512 * 1024;
const SAMPLES: usize = 8192;

fn thread_ns() -> u64 {
    std::fs::read_to_string("/proc/thread-self/schedstat")
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

fn main() -> io::Result<()> {
    let mut data = Vec::new();
    io::stdin().take((SIZE + 1) as u64).read_to_end(&mut data)?;
    assert_eq!(data.len(), SIZE);
    let frames: Vec<_> = data
        .chunks(MAX_PAYLOAD)
        .enumerate()
        .map(|(i, part)| {
            let key = volume_wire::key(DatasetId([4; 16]), Kind::Data, i as u64, NonZeroU64::MIN);
            let mut raw = [0; FRAME_BYTES];
            let expected = encode_into(key, part, &mut raw).unwrap();
            assert_eq!(verify(&expected, &raw).unwrap(), part);
            (expected, raw)
        })
        .collect();
    let originals: Vec<_> = frames.iter().map(|(_, raw)| *raw).collect();
    let mut changed = originals[0];
    changed[64] ^= 1;
    assert!(verify(&frames[0].0, &changed).is_err());
    assert!(changed != originals[0]);
    assert!(verify(&frames[0].0, &originals[1]).is_err());

    // Generate the same bounded range set in each arm. These are frame
    // intervals for synthetic direct requests, not timed device requests.
    for (size, offsets) in [(4096, 128), (131072, 4)] {
        let ranges: Vec<_> = (0..offsets)
            .map(|i| (i * size / MAX_PAYLOAD)..=((i * size + size - 1) / MAX_PAYLOAD))
            .collect();
        let nframes = (0..SAMPLES)
            .map(|i| ranges[i % offsets].clone().count())
            .sum::<usize>();
        for trial in 0..6 {
            for compare in [trial % 2 == 0, trial % 2 == 1] {
                let cpu = thread_ns();
                let start = Instant::now();
                for i in 0..SAMPLES {
                    for j in black_box(ranges[i % offsets].clone()) {
                        let (expected, raw) = &frames[j];
                        if compare {
                            assert!(black_box(raw) == black_box(&originals[j]));
                        } else {
                            black_box(verify(black_box(expected), black_box(raw)).unwrap());
                        }
                    }
                }
                let elapsed = start.elapsed().as_nanos();
                let cpu = thread_ns() - cpu;
                assert!(cpu > 0);
                println!(
                    "{{\"trial\":{},\"size\":{size},\"compare\":{compare},\"frames\":{nframes},\"requests\":{SAMPLES},\"wall_ns\":{elapsed},\"cpu_ns\":{cpu}}}",
                    trial + 1,
                );
            }
        }
    }
    Ok(())
}
