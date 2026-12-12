// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    use std::{io, path::PathBuf};
    let mut args = std::env::args_os().skip(1);
    let usage = || io::Error::new(io::ErrorKind::InvalidInput,
        "usage: tidefs-host-manifest-read <private-runtime-directory> <workers> [--verify]");
    let dir = PathBuf::from(args.next().ok_or_else(usage)?);
    let workers = args.next().and_then(|n| n.into_string().ok()).and_then(|n| n.parse().ok()).ok_or_else(usage)?;
    match (args.next(), args.next()) {
        (None, None) => tidefs_local_object_store::host_manifest_read::run(&dir, workers),
        (Some(mode), None) if mode == "--verify" => {
            tidefs_local_object_store::host_manifest_read::run_verifier(&dir, workers)
        }
        _ => Err(usage()),
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("tidefs-host-manifest-read requires Linux");
    std::process::exit(1);
}
