// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Replay the same memory before and after the synchronous Rust ring owner.
use std::io::{BufWriter, Write};
use std::path::Path;
use tidefs_guest_ring::{with_mapping, Layout, LookupSession, Reply};
use vm_memory::{Bytes, FileOffset, MmapRegion, VolatileMemory};

const GPA: u64 = 0x1_8000_0000;
const RAM: usize = 8192;
const HEADER: usize = 768;
const STATUS: usize = 1024;
const DATA: usize = 2048;
const LAYOUT: Layout = Layout {
    slots: 8,
    desc: 0,
    avail: 256,
    used: 512,
};

fn descriptor(ram: &mut [u8], i: usize, at: usize, size: u32, flags: u16, next: u16) {
    let d = &mut ram[i * 16..][..16];
    d[..8].copy_from_slice(&(GPA + at as u64).to_le_bytes());
    d[8..12].copy_from_slice(&size.to_le_bytes());
    d[12..14].copy_from_slice(&flags.to_le_bytes());
    d[14..].copy_from_slice(&next.to_le_bytes());
}

fn vector(dir: &Path, case: &str) -> std::io::Result<()> {
    let mut ram = vec![0xa5; RAM];
    let slot = LAYOUT.avail + 4 + 2 * 7;
    ram[slot..slot + 2].copy_from_slice(&3u16.to_le_bytes());
    ram[258..260].copy_from_slice(&0u16.to_le_bytes());
    ram[514..516].copy_from_slice(&u16::MAX.to_le_bytes());
    let kind = match case {
        "out" => 1u32,
        "flush" => 4,
        _ => 0,
    };
    ram[HEADER..HEADER + 48].fill(0);
    ram[HEADER..HEADER + 4].copy_from_slice(&kind.to_le_bytes());
    ram[HEADER + 8..HEADER + 16].copy_from_slice(&7u64.to_le_bytes());
    let payload: Vec<u8> = (0..4096).map(|i| (i * 13 + 19) as u8).collect();
    let flags = if kind == 1 { 1 } else { 3 };
    descriptor(&mut ram, 3, HEADER, 16, 1, if kind == 4 { 6 } else { 1 });
    descriptor(&mut ram, 1, DATA, 2047, flags, 7);
    descriptor(&mut ram, 7, DATA + 2047, 2049, flags, 6);
    descriptor(&mut ram, 6, STATUS, 1, 2, u16::MAX);
    let rejected = match case {
        "in" | "ioerr" | "flush" => false,
        "out" => {
            ram[DATA..DATA + 4096].copy_from_slice(&payload);
            false
        }
        "forget" => {
            descriptor(&mut ram, 3, HEADER, 48, 0, 0);
            ram[HEADER] = 48;
            ram[HEADER + 4] = 2;
            ram[HEADER + 16] = 9;
            ram[HEADER + 40] = 1;
            false
        }
        "overlap" => {
            descriptor(&mut ram, 6, DATA + 2, 1, 2, 0);
            true
        }
        "metadata" => {
            descriptor(&mut ram, 6, 514, 1, 2, 0);
            true
        }
        "cycle" => {
            descriptor(&mut ram, 7, DATA + 2047, 2049, flags, 3);
            true
        }
        "unmapped" => {
            descriptor(&mut ram, 7, RAM - 2048, 2049, flags, 6);
            true
        }
        "mixed" => {
            descriptor(&mut ram, 7, DATA + 2047, 2049, 1, 6);
            true
        }
        "indirect" => {
            descriptor(&mut ram, 1, DATA, 2047, 5, 6);
            true
        }
        "overrun" => {
            ram[258] = 8;
            true
        }
        "badhead" => {
            ram[slot] = 8;
            true
        }
        "wrap" => {
            ram[16..24].copy_from_slice(&(u64::MAX - 2).to_le_bytes());
            true
        }
        _ => unreachable!(),
    };
    let file = tempfile::tempfile()?;
    file.set_len(RAM as u64)?;
    let map =
        || MmapRegion::<()>::from_file(FileOffset::new(file.try_clone().unwrap(), 0), RAM).unwrap();
    let front = map();
    front.as_volatile_slice().write_slice(&ram, 0).unwrap();
    if case == "forget" {
        let mut session = LookupSession::new(1);
        session.grant_lookup(9)?;
        session.with_forget_mapping(map(), LAYOUT, GPA, u16::MAX, |ring| {
            assert!(ring.serve_one()?);
            assert_eq!(ring.stop()?, 0);
            Ok(())
        })?;
    } else {
        with_mapping(map(), LAYOUT, GPA, u16::MAX, |mut ring| {
            let served = ring.serve_one(|r| {
                assert!(!rejected);
                assert_eq!((r.kind, r.sector), (kind, 7));
                assert_eq!(r.output_len, if kind == 0 { 4096 } else { 0 });
                if kind == 1 {
                    assert_eq!(r.input, payload);
                } else {
                    assert!(r.input.is_empty());
                }
                Ok(match case {
                    "ioerr" => Reply::IoError,
                    "in" => Reply::Ok(payload),
                    _ => Reply::Ok(Vec::new()),
                })
            });
            if rejected {
                assert!(served.is_err());
            } else {
                assert!(served.unwrap());
            }
        })?;
    }
    let mut after = vec![0u8; RAM];
    front.as_volatile_slice().read_slice(&mut after, 0).unwrap();
    if rejected {
        assert_eq!(ram, after);
    }
    let mut out = BufWriter::new(std::fs::File::create(dir.join(format!("{case}.mem")))?);
    for (a, b) in ram.iter().zip(after) {
        writeln!(out, "{a:02x}{b:02x}")?;
    }
    out.flush()
}

fn main() -> std::io::Result<()> {
    let dir = std::env::args_os().nth(1).expect("output directory");
    for case in [
        "in", "out", "flush", "ioerr", "forget", "overlap", "metadata", "cycle", "unmapped",
        "mixed", "indirect", "overrun", "badhead", "wrap",
    ] {
        vector(Path::new(&dir), case)?;
    }
    Ok(())
}
