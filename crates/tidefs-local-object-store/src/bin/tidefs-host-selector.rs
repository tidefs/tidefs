// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidInput,
        "usage: tidefs-host-selector [--read] <private-root-directory> <workers>");
    let first = args.next().ok_or_else(invalid)?;
    let read = first == "--read";
    let directory = if read { args.next().ok_or_else(invalid)? } else { first };
    let workers = args.next().and_then(|n| n.into_string().ok())
        .and_then(|n| n.parse().ok()).ok_or_else(invalid)?;
    if args.next().is_some() {
        return Err(invalid());
    }
    let run = if read { tidefs_local_object_store::run_host_read } else { tidefs_local_object_store::run_host_selector };
    run(std::path::Path::new(&directory), workers)
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("tidefs-host-selector requires Linux");
    std::process::exit(1);
}
