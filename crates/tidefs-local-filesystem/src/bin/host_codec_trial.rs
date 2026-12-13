// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    use std::{io, path::PathBuf};
    let bad = || io::Error::other("usage: tidefs-host-codec-trial <private-socket> <workers>");
    let mut args = std::env::args_os().skip(1);
    let path = PathBuf::from(args.next().ok_or_else(bad)?);
    let width = args.next().and_then(|v| v.to_str()?.parse().ok()).ok_or_else(bad)?;
    if args.next().is_some() {
        return Err(bad());
    }
    tidefs_local_filesystem::encoding::host_codec_trial::run(&path, width)
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("the private trial requires Linux");
    std::process::exit(1);
}
