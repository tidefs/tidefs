// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    use std::{io, path::Path};
    use tidefs_pool_import::overwrite_arena::host::{serve, Lane};
    let args: Vec<_> = std::env::args().skip(1).collect();
    let usage = || io::Error::new(io::ErrorKind::InvalidInput, "tidefs-arena-host <read|write|trim> <socket-dir> <import-lock-dir> <workers> <pool-cap>");
    let [lane, directory, locks, workers, pool_cap] = args.as_slice() else { return Err(usage()); };
    let lane = match lane.as_str() { "read" => Lane::Read, "write" => Lane::Write, "trim" => Lane::Trim, _ => return Err(usage()) };
    serve(Path::new(directory), Path::new(locks), lane, workers.parse().map_err(|_| usage())?, pool_cap.parse().map_err(|_| usage())?)
}

#[cfg(not(target_os = "linux"))]
fn main() { std::process::exit(1); }
