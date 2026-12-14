// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#[cfg(target_os = "linux")]
fn main() -> Result<(), String> {
    use std::{
        io::{self, Read},
        path::Path,
    };
    use tidefs_canonical_frame::{overwrite_arena::Identity, DatasetId};
    use tidefs_pool_import::overwrite_arena::{
        compact_qa::{create_fixture, parse_id, serve_lane},
        host::Lane,
    };
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, path, pool, dev, ds, mode, size @ ..] if cmd == "seed" => {
            let (grains, delta, tree_seed_bytes) = match (mode.as_str(), size) {
                ("base", []) => (64, false, false),
                ("delta", []) => (64, true, false),
                ("compare", [grains]) => (grains.parse::<u64>().map_err(|e| e.to_string())?, false, true),
                _ => return Err("compact seed requires base, delta, or compare <grains>".into()),
            };
            let mut key = Vec::with_capacity(33);
            io::stdin().lock().take(33).read_to_end(&mut key).map_err(|e| e.to_string())?;
            let key = key.try_into().map_err(|_| "compact key must contain exactly 32 bytes")?;
            create_fixture(Path::new(path), Identity { pool: parse_id(pool)?, member: parse_id(dev)? },
                DatasetId(parse_id(ds)?), &key, grains, delta, tree_seed_bytes).map_err(|e| e.to_string())?;
        }
        [cmd, sockets, locks, cap, gate @ ..] if matches!(cmd.as_str(), "read" | "write") => {
            let gate = match gate {
                [] => None,
                [pool, dev, grain, dir] => Some((Identity { pool: parse_id(pool)?, member: parse_id(dev)? },
                    grain.parse::<u64>().map_err(|e| e.to_string())?, Path::new(dir))),
                _ => return Err("compact gate requires <pool> <dev> <grain> <dir>".into()),
            };
            let cap = cap.parse::<usize>().map_err(|e| e.to_string())?;
            let (lane, workers) = if cmd == "read" { (Lane::Read, 3) }
                else { (Lane::Write, if cap == 1 { 2 } else { 3 }) };
            serve_lane(Path::new(sockets), Path::new(locks), lane, workers, cap, gate)
                .map_err(|e| e.to_string())?;
        }
        _ => return Err("compact media requires seed <path> <ids> <base|delta|compare grains> or <read|write> <sockets> <locks> <cap> [<gate>]".into()),
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    std::process::exit(1);
}
