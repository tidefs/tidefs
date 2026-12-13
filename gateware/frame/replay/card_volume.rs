// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Execute the storage operations issued by the clocked virtio-blk device.
#[path = "card_volume/peer.rs"]
mod peer;
use std::fmt::Write as _;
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
    let pattern: Vec<_> = (0..1024)
        .map(|i| (i * 13 + 1 + (i / 512) * 37) as u8)
        .collect();
    let serial = volume_serial(id.pool, vol);
    let mut peer = peer::Peer::default();
    let mut sim = Command::new("vvp")
        .arg(std::env::args_os().nth(1).ok_or("expected VVP image")?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mut input = sim.stdin.take().unwrap();
        let generation = disk.flush()?.generation.get();
        peer.bind(1, generation);
        write!(input, "attach {:x} {generation:x} ", disk.capacity() / 512)?;
        for b in serial.iter().rev() {
            write!(input, "{b:02x}")?;
        }
        writeln!(input)?;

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
            if let ["bind", session] = &fields[..] {
                let generation = disk.flush()?.generation.get();
                peer.bind(session.parse()?, generation);
                writeln!(input, "bound {generation:x}")?;
                continue;
            }
            let ["packet", cut, hex] = &fields[..] else {
                println!("{line}");
                continue;
            };
            if !matches!(hex.len(), 320 | 1344) || !hex.is_ascii() {
                return Err("malformed packet".into());
            }
            let bytes = (0..hex.len())
                .step_by(2)
                .rev()
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
                .collect::<Result<Vec<_>, _>>()?;
            let mut response = peer.exchange(&mut disk, serial, &bytes)?.to_vec();
            peer::alter(&mut response, cut);
            let mut text = String::from("frame ");
            for b in response.iter().rev() {
                write!(text, "{b:02x}")?;
            }
            writeln!(input, "{text}")?;
        }
        let expected = [
            (2, 0, 0),
            (1, 15, 512),
            (2, 0, 0),
            (0, 15, 512),
            (0, 15, 512),
            (0, 15, 512),
            (1, 15, 512),
            (2, 0, 0), // the MAC drains this flush across function reset
            (2, 0, 0), // the replacement session rejects its delayed reply
            (1, 14, 512),
            (1, 10, 1024),
            (0, 10, 1024),
            // No write at sector 8: the link dropped before the final sector.
            (0, 10, 1024), // snapshot read once despite the disconnect
            (1, 12, 512),  // committed, both replies lost
        ];
        if local != 7 || peer.executed != expected || peer.duplicates != 9 {
            return Err(format!(
                "member calls {:?}, {} repeats, {local} local",
                peer.executed, peer.duplicates
            )
            .into());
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
    expected[10 * 512..12 * 512].copy_from_slice(&pattern);
    for sector in [12, 14, 15] {
        expected[sector * 512..(sector + 1) * 512].copy_from_slice(&pattern[..512]);
    }
    assert_eq!(reopened.read(0, 8192)?, expected);
    println!("PASSED file-backed block write, flush, read and reopen");
    Ok(())
}
