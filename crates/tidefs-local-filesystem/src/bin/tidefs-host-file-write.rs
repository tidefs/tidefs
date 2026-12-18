// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    let [directory, workers]: [std::ffi::OsString; 2] = std::env::args_os().skip(1).collect::<Vec<_>>().try_into()
        .map_err(|_| std::io::Error::other("usage: tidefs-host-file-write DIRECTORY WORKERS"))?;
    let workers = workers.to_str().and_then(|workers| workers.parse().ok())
        .ok_or_else(|| std::io::Error::other("invalid WRITE worker count"))?;
    tidefs_local_object_store::store::run_host_write_batch_with_body(std::path::Path::new(&directory), workers, tidefs_local_filesystem::encoding::prepare_host_write_body)
}

#[cfg(not(target_os = "linux"))]
fn main() { std::process::exit(1); }
