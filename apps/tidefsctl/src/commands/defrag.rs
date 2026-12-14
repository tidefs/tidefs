// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! `tidefs defrag` -- trigger online extent map defragmentation via
//! the `TIDEFS_IOC_DEFRAG` ioctl.

use rustix::fs::{open, Mode, OFlags};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;

/// Handle `tidefs defrag <path> [--recursive]`.
pub fn handle_defrag(path: &Path, recursive: bool) {
    let _guard = super::authz::require_local_only("defrag");

    match run_defrag(path, recursive) {
        Ok((before, after, reduction, inodes)) => {
            println!("extents_before: {before}");
            println!("extents_after: {after}");
            println!("fragmentation_reduction: {:.2}%", reduction as f64 / 100.0);
            println!("inodes_defragmented: {inodes}");
        }
        Err(e) => {
            eprintln!("tidefs defrag: {e}");
            std::process::exit(1);
        }
    }
}

fn check_target_kind(meta: &fs::Metadata, recursive: bool) -> io::Result<()> {
    match (recursive, meta.is_dir(), meta.is_file()) {
        (true, true, _) | (false, _, true) => Ok(()),
        (true, false, _) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "recursive defrag requires a directory",
        )),
        (false, _, false) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "defrag requires a regular file",
        )),
    }
}

#[cfg(target_os = "linux")]
fn open_target(path: &Path, recursive: bool) -> io::Result<fs::File> {
    // O_PATH holds the inode without activating special files. Reopen that
    // reference, not the original pathname, after validating the type.
    let target = fs::File::from(open(
        path,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    check_target_kind(&target.metadata()?, recursive)?;
    fs::File::open(format!("/proc/self/fd/{}", target.as_raw_fd()))
}

#[cfg(not(target_os = "linux"))]
fn open_target(path: &Path, recursive: bool) -> io::Result<fs::File> {
    check_target_kind(&fs::symlink_metadata(path)?, recursive)?;
    Ok(fs::File::from(open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?))
}

fn run_defrag(path: &Path, recursive: bool) -> io::Result<(u64, u64, u32, u64)> {
    let file = open_target(path, recursive)?;
    let meta = file.metadata()?;
    check_target_kind(&meta, recursive)?;
    tidefs_posix_filesystem_adapter_daemon::tidefs_defrag_ioctl(
        file.as_raw_fd(),
        meta.ino(),
        recursive,
    )
}
