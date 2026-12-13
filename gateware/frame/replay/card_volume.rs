// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Execute the storage operations issued by the clocked virtio-blk device.
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use tidefs_guest_ring::{Reply, Request};
use tidefs_guest_volume::{stable_request, volume_serial};
use tidefs_local_member::{
    AttachedVolume, DatasetId, LocalPool, MemberIdentity, ReadOnlyVolume, RootExpectation,
    LABEL_AREA_BYTES,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("member");
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let vol = DatasetId([4; 16]);
    let mut pool = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 128 * 4096)?;
    let tip = pool.create_volume(vol, 8192)?;
    drop(pool);
    let mut disk = AttachedVolume::open(
        &path,
        id,
        vol,
        RootExpectation {
            minimum_generation: tip.generation.get(),
            expected_digest: Some(tip.digest),
        },
    )?;
    let pattern: Vec<_> = (0..512).map(|i| (i * 13 + 1) as u8).collect();
    let serial = volume_serial(id.pool, vol);
    let mut sim = Command::new("vvp")
        .arg(std::env::args_os().nth(1).ok_or("expected VVP image")?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mut input = sim.stdin.take().unwrap();
        write!(input, "attach {:x} ", disk.capacity() / 512)?;
        for b in serial.iter().rev() {
            write!(input, "{b:02x}")?;
        }
        writeln!(input)?;
        let mut seen = Vec::new();
        let mut local = 0;
        for line in BufReader::new(sim.stdout.take().unwrap()).lines() {
            let line = line?;
            let fields: Vec<_> = line.split_whitespace().collect();
            // The card handles these locally. Compare the observed status
            // and used payload length with the real guest-volume planner.
            if let ["local", kind, sector, input_len, output_len, flush, status, returned] =
                &fields[..]
            {
                let request = Request {
                    kind: kind.parse()?,
                    sector: sector.parse()?,
                    input: vec![0; input_len.parse()?],
                    output_len: output_len.parse()?,
                };
                let expected = match stable_request(
                    request,
                    disk.capacity(),
                    serial,
                    *flush == "1",
                    &mut disk,
                ) {
                    Reply::Ok(data) => (0, data.len()),
                    Reply::IoError => (1, 0),
                    Reply::Unsupported => (2, 0),
                };
                if expected != (status.parse::<u8>()?, returned.parse::<usize>()?) {
                    return Err("guest-volume decision mismatch".into());
                }
                local += 1;
                continue;
            }
            if !line.starts_with("volume ") {
                println!("{line}");
                continue;
            }
            let ["volume", op, sector, n, flush, hex] = &fields[..] else {
                return Err("malformed volume operation".into());
            };
            if hex.len() != 1024 || !hex.is_ascii() {
                return Err("malformed volume payload".into());
            }
            let op = op.parse::<u8>()?;
            let sector = sector.parse::<u64>()?;
            let n = n.parse::<usize>()?;
            let flush = *flush == "1";
            let (kind, bytes, output_len) = match (op, sector, n, flush) {
                (0, 15, 512, true) => (0, Vec::new(), n),
                (1, 15, 512, true) | (1, 14, 512, false) => {
                    let mut data = vec![0; n];
                    for (i, b) in data.iter_mut().rev().enumerate() {
                        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)?;
                    }
                    if data != pattern {
                        return Err("write DMA changed data".into());
                    }
                    (1, data, 0)
                }
                (2, 0, 0, true) => (4, Vec::new(), 0),
                _ => return Err("unexpected volume operation".into()),
            };
            seen.push((op, sector));
            let request = Request {
                kind,
                sector,
                input: bytes,
                output_len,
            };
            let Reply::Ok(mut data) =
                stable_request(request, disk.capacity(), serial, flush, &mut disk)
            else {
                return Err("member operation failed".into());
            };
            if data.len() != output_len {
                return Err("short member read".into());
            }
            data.resize(512, 0);
            let mut reply = String::from("done ");
            for b in data.iter().rev() {
                use std::fmt::Write;
                write!(reply, "{b:02x}")?;
            }
            writeln!(input, "{reply}")?;
        }
        if local != 7 || seen != [(2, 0), (1, 15), (2, 0), (0, 15), (0, 15), (2, 0), (1, 14)] {
            return Err("missing member transaction".into());
        }
        Ok(())
    })();
    let status = sim.wait()?;
    result?;
    if !status.success() {
        return Err("card simulation failed".into());
    }
    drop(disk);
    let reopened = ReadOnlyVolume::open(&path, id, vol, tip.generation.get())?;
    let mut expected = vec![0; 8192];
    expected[7168..7680].copy_from_slice(&pattern);
    expected[7680..].copy_from_slice(&pattern);
    assert_eq!(reopened.read(0, 8192)?, expected);
    println!("PASSED file-backed block write, flush, read and reopen");
    Ok(())
}
