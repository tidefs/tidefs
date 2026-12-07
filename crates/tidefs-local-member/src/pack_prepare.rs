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

pub(super) fn stage(
    dir: &File,
    name: &str,
    id: MemberIdentity,
    frames: &[(FrameRef, [u8; FRAME_BYTES])],
) -> Result<(File, bool), Error> {
    if frames.is_empty() || frames.len() > crate::pack_header::BANK_FRAMES {
        return Err(Error::InvalidPackTarget);
    }
    let count = frames.len() as u64;
    let header = crate::pack_header::encode(id.pool, id.member, frames)?;
    let open = || {
        openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map(File::from)
    };
    let (ro, created) = match open() {
        Ok(f) => (f, false),
        Err(rustix::io::Errno::NOENT) => {
            // No named partial file, even if the process dies during either write.
            let w = File::from(
                openat(
                    dir,
                    ".",
                    OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
                    Mode::from_raw_mode(0o600),
                )
                .map_err(io::Error::from)?,
            );
            for part in include!("pack_prepare_order.in") {
                match part {
                    Part::Body => {
                        for (i, (_, bytes)) in frames.iter().enumerate() {
                            w.write_all_at(bytes, (1 + i as u64) * BLOCK)?;
                        }
                    }
                    Part::Header => w.write_all_at(&header, 0)?,
                    Part::Sync => w.sync_all()?,
                    // The pinned proc fd bridge works without CAP_DAC_READ_SEARCH.
                    // linkat does not replace a name even if another inode exists.
                    Part::Link => linkat(
                        CWD,
                        format!("/proc/self/fd/{}", w.as_raw_fd()),
                        dir,
                        name,
                        AtFlags::SYMLINK_FOLLOW,
                    )
                    .map_err(io::Error::from)?,
                }
            }
            let ro = open().map_err(io::Error::from)?;
            let a = w.metadata()?;
            let b = ro.metadata()?;
            if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
                return Err(Error::InvalidPack);
            }
            (ro, true)
        }
        Err(e) => return Err(io::Error::from(e).into()),
    };
    let m = ro.metadata()?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != rustix::process::geteuid().as_raw()
        || m.mode() & 0o077 != 0
        || m.len() != (count + 1) * BLOCK
    {
        return Err(Error::InvalidPack);
    }
    let verify_contents = || -> Result<(), Error> {
        let mut got = [0; FRAME_BYTES];
        ro.read_exact_at(&mut got, 0)?;
        if got != header {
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
    if !tidefs_linux_fsverity::enforced(&ro)? {
        // A crash after linking can leave a complete but unsealed stage. Never
        // write/truncate it or seal a partial, foreign, or different candidate.
        verify_contents()?;
        tidefs_linux_fsverity::enable(&ro)?;
    }
    if !tidefs_linux_fsverity::enforced(&ro)? {
        return Err(Error::InvalidPack);
    }
    verify_contents()?;
    ro.sync_all()?;
    dir.sync_all()?;
    Ok((ro, created))
}
