// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    use std::{io, path::PathBuf};
    let error = || io::Error::new(io::ErrorKind::InvalidInput,
        "usage: tidefs-host-write-ingress <private-runtime-directory> <workers>");
    let mut args = std::env::args_os().skip(1);
    let directory = PathBuf::from(args.next().ok_or_else(error)?);
    let workers = args.next().and_then(|n| n.into_string().ok()).and_then(|n| n.parse().ok()).ok_or_else(error)?;
    if args.next().is_some() { return Err(error()); }
    tidefs_local_object_store::host_write_ingress::run(&directory, workers)
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("tidefs-host-write-ingress requires Linux");
    std::process::exit(1);
}
