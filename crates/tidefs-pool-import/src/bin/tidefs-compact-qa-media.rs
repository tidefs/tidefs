// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#[cfg(target_os = "linux")]
fn start_writeback(member: &std::fs::File, offset: u64, len: u64) {
    use std::os::fd::AsRawFd;

    let (Ok(offset), Ok(len)) = (i64::try_from(offset), i64::try_from(len)) else {
        return;
    };
    // SAFETY: the File owns the open descriptor across this call. The
    // kernel receives only scalar values, with no borrowed user buffers.
    // This scheduling hint is not a durability or placement result.
    let _ = unsafe {
        libc::sync_file_range(member.as_raw_fd(), offset, len, libc::SYNC_FILE_RANGE_WRITE)
    };
}

#[cfg(target_os = "linux")]
fn main() -> Result<(), String> {
    use std::{
        io::{self, Read},
        path::Path,
    };
    use tidefs_canonical_frame::{overwrite_arena::Identity, DatasetId};
    use tidefs_pool_import::overwrite_arena::{
        compact_qa::{
            census, create_fixture, create_inline_fixture, fold_inline_fixture, parse_id,
            recover_inline_fixture, serve_lane, submit_inline_fixture,
        },
        host::{Lane, ProtectedWrite},
    };
    fn read_key() -> Result<[u8; 32], String> {
        let mut bytes = Vec::with_capacity(33);
        io::stdin()
            .lock()
            .take(33)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        bytes
            .try_into()
            .map_err(|_| "compact key must contain exactly 32 bytes".into())
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, path, pool, dev, ds, mode, size @ ..] if cmd == "seed" => {
            let (grains, delta, tree_seed_bytes) = match (mode.as_str(), size) {
                ("base", []) => (64, false, false),
                ("delta", []) => (64, true, false),
                ("compare", [grains]) => (grains.parse::<u64>().map_err(|e| e.to_string())?, false, true),
                _ => return Err("compact seed requires base, delta, or compare <grains>".into()),
            };
            let key = read_key()?;
            create_fixture(Path::new(path), Identity { pool: parse_id(pool)?, member: parse_id(dev)? },
                DatasetId(parse_id(ds)?), &key, grains, delta, tree_seed_bytes).map_err(|e| e.to_string())?;
        }
        [cmd, path, pool, dev, ds] if cmd == "census" => {
            let id = Identity { pool: parse_id(pool)?, member: parse_id(dev)? };
            let dataset = DatasetId(parse_id(ds)?);
            let [generation, grains, live, free, retired, pinned, alpha, beta] =
                census(Path::new(path), id, dataset, &read_key()?).map_err(|e| e.to_string())?;
            println!("{generation} {grains} {live} {free} {retired} {pinned} {alpha} {beta}");
        }
        [cmd, path, locks, pool, dev, ds] if matches!(cmd.as_str(), "inline-seed" | "inline-cold" | "inline-fold") => {
            let id = Identity { pool: parse_id(pool)?, member: parse_id(dev)? };
            let dataset = DatasetId(parse_id(ds)?);
            let key = read_key()?;
            if cmd == "inline-seed" {
                create_inline_fixture(Path::new(path), Path::new(locks), id, dataset, &key).map_err(|e| e.to_string())?;
            } else if cmd == "inline-fold" {
                fold_inline_fixture(Path::new(path), Path::new(locks), id, dataset, &key)
                    .map_err(|e| e.to_string())?;
                println!("inline folded: 2");
            } else {
                let count = recover_inline_fixture(Path::new(path), Path::new(locks), id, dataset, &key, io::stdout().lock())
                    .map_err(|e| e.to_string())?;
                eprintln!("inline records: {count}");
            }
        }
        [cmd, path, locks, pool, dev, ds, position, mapping, byte] if cmd == "inline-submit" => {
            let id = Identity { pool: parse_id(pool)?, member: parse_id(dev)? };
            let dataset = DatasetId(parse_id(ds)?);
            let position = position.parse::<usize>().map_err(|e| e.to_string())?;
            let mapping = mapping.parse::<usize>().map_err(|e| e.to_string())?;
            let byte = byte.parse::<u8>().map_err(|e| e.to_string())?;
            submit_inline_fixture(Path::new(path), Path::new(locks), id, dataset, &read_key()?, (position, mapping, byte))
                .map_err(|e| e.to_string())?;
            println!("inline stored: {position}");
        }
        [cmd, sockets, locks, cap, options @ ..] if matches!(cmd.as_str(), "read" | "write" | "write-protected" | "write-prepaid") => {
            let (cap, protected, gate) = if matches!(cmd.as_str(), "write-protected" | "write-prepaid") {
                let [leader, peer, gate @ ..] = options else {
                    return Err("protected compact WRITE requires host grains, leader Pool and peer Pool".into());
                };
                let host_grains = cap.parse::<usize>().map_err(|e| e.to_string())?;
                let profile = ProtectedWrite::new(parse_id(leader)?, parse_id(peer)?, host_grains)
                    .map_err(|e| e.to_string())?;
                let profile = if cmd == "write-prepaid" { profile.require_startup_grant() } else { profile };
                (2, Some(profile), gate)
            } else {
                (cap.parse::<usize>().map_err(|e| e.to_string())?, None, options)
            };
            if gate.len() % 4 != 0 || gate.len() > 16 {
                return Err("compact media accepts up to four <pool> <dev> <grain> <dir> gates".into());
            }
            let mut gates = Vec::new();
            for args in gate.chunks_exact(4) {
                let [pool, dev, grain, dir] = args else { unreachable!() };
                let id = Identity { pool: parse_id(pool)?, member: parse_id(dev)? };
                let grain = grain.parse::<u64>().map_err(|e| e.to_string())?;
                let path = Path::new(dir);
                if gates.iter().any(|&(other, slot, saved)| (id == other && grain == slot) || path == saved) {
                    return Err("compact gates require distinct addresses and directories".into());
                }
                gates.push((id, grain, path));
            }
            let (lane, workers) = if cmd == "read" { (Lane::Read, 3) }
                else { (Lane::Write, if cap == 1 { 2 } else { 3 }) };
            let writeback = (lane == Lane::Write && std::env::var_os("TIDEFS_COMPACT_QA_WRITEBACK").is_some())
                .then_some(start_writeback as fn(&std::fs::File, u64, u64));
            serve_lane(Path::new(sockets), Path::new(locks), lane, workers, cap, &gates, writeback, protected)
                .map_err(|e| e.to_string())?;
        }
        _ => return Err("compact media requires seed <path> <ids> <base|delta|compare grains> or census <path> <ids> or <inline-seed|inline-cold|inline-fold> <path> <locks> <ids> or inline-submit <path> <locks> <ids> <position> <mapping> <byte> or <read|write> <sockets> <locks> <cap> [<gate> ...] or <write-protected|write-prepaid> <sockets> <locks> <host-grains> <leader-pool> <peer-pool> [<gate> ...]".into()),
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    std::process::exit(1);
}
