// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    use std::{io, path::PathBuf};
    let mut args = std::env::args_os().skip(1);
    let usage = || io::Error::new(io::ErrorKind::InvalidInput,
        "usage: tidefs-host-io <private-runtime-directory> <read-workers> <write-workers> [frame-workers]");
    let directory = PathBuf::from(args.next().ok_or_else(usage)?);
    let width = |arg: std::ffi::OsString| arg.into_string().ok()
        .and_then(|v| v.parse::<usize>().ok()).ok_or_else(usage);
    let read = width(args.next().ok_or_else(usage)?)?;
    let write = width(args.next().ok_or_else(usage)?)?;
    let frame = args.next().map(width).transpose()?.unwrap_or(0);
    if args.next().is_some() {
        return Err(usage());
    }
    tidefs_local_object_store::host_foreground_io::run(&directory, read, write, frame)
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("tidefs-host-io requires Linux");
    std::process::exit(1);
}
