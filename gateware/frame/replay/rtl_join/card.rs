// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Execute the storage operations issued by the clocked dual-function card.
#[path = "file_peer.rs"]
mod file_peer;
#[cfg(feature = "named-pool")]
#[path = "named.rs"]
pub(crate) mod named;
#[path = "peer.rs"]
mod peer;
use super::{guest, Simulator};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use tidefs_guest_ring::{Reply, Request};
use tidefs_guest_volume::{stable_request, volume_serial};
use tidefs_local_member::{
    AttachedNamespace, AttachedVolume, DatasetId, LocalPool, MemberIdentity, ReadOnlyVolume,
    RootExpectation, LABEL_AREA_BYTES,
};

pub(crate) fn run(
    join: Simulator<'_>,
    image: &std::ffi::OsStr,
) -> Result<(), Box<dyn std::error::Error>> {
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
    let files = tmp.path().join("files");
    let fs = DatasetId([31; 16]);
    let owner = MemberIdentity {
        pool: [11; 16],
        member: [13; 16],
    };
    let mut pool = LocalPool::create_new(&files, owner, 2 * LABEL_AREA_BYTES + 128 * 4096)?;
    pool.create_filesystem(fs)?;
    let root = pool.create_file(fs, b"file", b"initial")?;
    drop(pool);
    let mut file_peer = file_peer::Peer::default();
    let mut takeovers = 0u64;
    let mut serve = |input: &mut dyn Write,
                     output: &mut dyn BufRead|
     -> Result<(), Box<dyn std::error::Error>> {
        let generation = disk.flush()?.generation.get();
        peer.bind(1, generation, serial);
        attach(input, disk.capacity(), generation, serial)?;

        let mut export = None;
        let mut local = 0;
        for line in output.lines() {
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
                peer.bind(session.parse()?, generation, serial);
                writeln!(input, "bound {generation:x}")?;
                continue;
            }
            if let ["mount", session] = &fields[..] {
                drop(export.take());
                let mut recovered = AttachedNamespace::read_only(&files, owner, fs, 0)?;
                let current = recovered.barrier(None)?;
                drop(recovered);
                // A writable takeover publishes a root even when it reuses
                // the allocator. Check every handoff, not just the final one.
                let delta = takeovers + file_peer.committed;
                assert_eq!(
                    current.generation,
                    root.generation.checked_add(delta).unwrap()
                );
                export = Some(guest::Attachment::open(join, &files, owner, fs, current)?);
                takeovers += 1;
                file_peer.bind(session.parse()?, current.generation.get());
                writeln!(input, "mounted {:x}", current.generation.get())?;
                continue;
            }
            let [kind @ ("packet" | "file"), cut, hex] = &fields[..] else {
                println!("{line}");
                continue;
            };
            let bytes = decode(hex)?;
            let response = if *kind == "file" {
                file_peer.exchange(&bytes, cut, |packet, priority, capacity| {
                    export
                        .as_mut()
                        .ok_or("no mounted filesystem")?
                        .dispatch(packet, capacity, priority)
                })?
            } else {
                let mut member = peer::Member {
                    volume: &mut disk,
                    generation: peer.generation(),
                };
                let mut response = peer.exchange(&mut member, &bytes)?.to_vec();
                peer::alter(&mut response, cut);
                response
            };
            send(input, &response)?;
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
    };
    let mut sim = Command::new("vvp")
        .arg(image)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let result = serve(
        &mut sim.stdin.take().unwrap(),
        &mut BufReader::new(sim.stdout.take().unwrap()),
    );
    let status = sim.wait()?;
    result?;
    if !status.success() {
        return Err("card simulation failed".into());
    }
    assert_eq!(file_peer.writes, 1);
    assert_eq!(file_peer.syncs, 1);
    assert_eq!(file_peer.forgets, 1);
    assert_eq!(file_peer.repeats, 2);
    let mut view = AttachedNamespace::read_only(&files, owner, fs, 0)?;
    let node = view.lookup(b"file")?;
    let written: Vec<_> = (0..513).map(|i| (i * 13 + 19) as u8).collect();
    assert_eq!(view.read(node, 0, 1024)?, written);
    assert_eq!(
        view.barrier(None)?.generation,
        root.generation.checked_add(takeovers + 1).unwrap()
    );
    println!("PASSED file-backed FUSE write, sync, forget, retry and reopen");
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

fn attach(
    input: &mut dyn Write,
    capacity: u64,
    generation: u64,
    serial: [u8; 20],
) -> std::io::Result<()> {
    write!(input, "attach {:x} {generation:x} ", capacity / 512)?;
    for b in serial.iter().rev() {
        write!(input, "{b:02x}")?;
    }
    writeln!(input)
}

fn decode(hex: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    if !matches!(hex.len(), 320 | 1344) || !hex.is_ascii() {
        return Err("malformed packet".into());
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .rev()
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(bytes)
}

fn send(input: &mut dyn Write, response: &[u8]) -> std::io::Result<()> {
    let mut text = String::from("frame ");
    for b in response.iter().rev() {
        write!(text, "{b:02x}").unwrap();
    }
    writeln!(input, "{text}")
}
