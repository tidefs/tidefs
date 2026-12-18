// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let directory = args.next().ok_or_else(|| std::io::Error::other("missing READ service directory"))?;
    let workers = args.next().and_then(|value| value.to_str()?.parse().ok())
        .ok_or_else(|| std::io::Error::other("missing READ worker count"))?;
    if args.next().is_some() {
        return Err(std::io::Error::other("use tidefs-host-file-read <directory> <workers>"));
    }
    tidefs_local_object_store::store::run_host_read(std::path::Path::new(&directory), workers)
}

#[cfg(not(target_os = "linux"))]
fn main() {}
