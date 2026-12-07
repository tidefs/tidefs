// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Physical preparation of one canonical v4 pack. The exclusive store owner
//! supplies the expected immutable frame. No member root, grants, or unlink.
use super::*;
use rustix::fs::{linkat, openat, AtFlags, Mode, OFlags, CWD};
use std::os::{fd::AsRawFd, unix::fs::MetadataExt};

pub(super) const STAGE: &str = ".tidefs-authority-stage";

// Order checked against every crash prefix in AuthorityPlacement.v.
enum Part {
    Body,
    Header,
    Sync,
    Link,
}

pub(super) fn stage(
    dir: &File,
    id: MemberIdentity,
    expected: &FrameRef,
    bytes: &[u8; FRAME_BYTES],
) -> Result<(File, bool), Error> {
    verify(expected, bytes)?;
    let mut header = [0; FRAME_BYTES];
    header[..8].copy_from_slice(b"TIDEPK01");
    header[8..16].copy_from_slice(&1u64.to_le_bytes());
    header[16..32].copy_from_slice(&id.pool);
    header[32..48].copy_from_slice(&id.member);
    header[48..80].copy_from_slice(&expected.digest);
    let open = || {
        openat(
            dir,
            STAGE,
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
                    Part::Body => w.write_all_at(bytes, BLOCK)?,
                    Part::Header => w.write_all_at(&header, 0)?,
                    Part::Sync => w.sync_all()?,
                    // The pinned proc fd bridge works without CAP_DAC_READ_SEARCH.
                    // linkat does not replace a name even if another inode exists.
                    Part::Link => linkat(
                        CWD,
                        format!("/proc/self/fd/{}", w.as_raw_fd()),
                        dir,
                        STAGE,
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
        || m.len() != 2 * BLOCK
    {
        return Err(Error::InvalidPack);
    }
    let verify_contents = || -> Result<(), Error> {
        let mut got = [0; FRAME_BYTES];
        ro.read_exact_at(&mut got, 0)?;
        if got != header {
            return Err(Error::InvalidPack);
        }
        ro.read_exact_at(&mut got, BLOCK)?;
        if &got != bytes {
            return Err(Error::InvalidPack);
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
