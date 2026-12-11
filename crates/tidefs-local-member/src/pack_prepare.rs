// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Physical preparation of one member-scoped immutable pack. The exclusive store owner
//! supplies the expected immutable frame. No member root, grants, or unlink.
use super::*;
use rustix::fs::{linkat, openat, AtFlags, Mode, OFlags, CWD};
use std::os::{fd::AsRawFd, unix::fs::MetadataExt};

// Order checked against every crash prefix in AuthorityPlacement.v.
enum Part {
    Body,
    Header,
    Sync,
    Link,
}

pub(super) fn create_stage(
    dir: &File,
    name: &str,
    header: &[u8; FRAME_BYTES],
    frames: &[(FrameRef, [u8; FRAME_BYTES])],
) -> Result<File, Error> {
    // No named partial file, even if the process dies during either write.
    let inode = File::from(
        openat(
            dir,
            ".",
            OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(io::Error::from)?,
    );
    let mut custody = None;
    for part in include!("pack_prepare_order.in") {
        match part {
            Part::Body => {
                for (i, (_, bytes)) in frames.iter().enumerate() {
                    inode.write_all_at(bytes, (1 + i as u64) * BLOCK)?;
                }
            }
            Part::Header => inode.write_all_at(header, 0)?,
            Part::Sync => inode.sync_all()?,
            Part::Link => {
                // Pin the create-time inode read-only before it has a name.
                // A failed reopen leaves no stage, and nothing fallible
                // stands between a successful link and returning custody.
                let source = format!("/proc/self/fd/{}", inode.as_raw_fd());
                let read_only = File::open(&source)?;
                linkat(CWD, source, dir, name, AtFlags::SYMLINK_FOLLOW)
                    .map_err(io::Error::from)?;
                custody = Some(read_only);
            }
        }
    }
    Ok(custody.expect("the pack preparation order ends in a link"))
}

pub(super) fn seal_stage(
    dir: &File,
    ro: &File,
    header: &[u8; FRAME_BYTES],
    frames: &[(FrameRef, [u8; FRAME_BYTES])],
) -> Result<(), Error> {
    let m = ro.metadata()?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != rustix::process::geteuid().as_raw()
        || m.mode() & 0o077 != 0
        || m.len() != (frames.len() as u64 + 1) * BLOCK
    {
        return Err(Error::InvalidPack);
    }
    let verify_contents = || -> Result<(), Error> {
        let mut got = [0; FRAME_BYTES];
        ro.read_exact_at(&mut got, 0)?;
        if &got != header {
            return Err(Error::InvalidPack);
        }
        for (i, (_, bytes)) in frames.iter().enumerate() {
            ro.read_exact_at(&mut got, (1 + i as u64) * BLOCK)?;
            if &got != bytes {
                return Err(Error::InvalidPack);
            }
        }
        Ok(())
    };
    if !tidefs_linux_fsverity::enforced(ro)? {
        // A crash after linking can leave a complete but unsealed stage. Never
        // write/truncate it or seal a partial, foreign, or different candidate.
        verify_contents()?;
        tidefs_linux_fsverity::enable(ro)?;
    }
    if !tidefs_linux_fsverity::enforced(ro)? {
        return Err(Error::InvalidPack);
    }
    verify_contents()?;
    ro.sync_all()?;
    dir.sync_all()?;
    Ok(())
}
