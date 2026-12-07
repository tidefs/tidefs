// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Pinned inode custody for the format-4 one-frame external volume profile.
use super::*;
use rustix::fs::{openat, Mode, OFlags};
use std::os::unix::fs::MetadataExt;

pub(super) struct AuthorityPack {
    _dir: File,
    inode: File,
    digest: [u8; 32],
}
impl AuthorityPack {
    pub(super) fn open(path: &Path, id: MemberIdentity, writer: bool) -> Result<Self, Error> {
        let dir = PackDirectory::lock_directory(path, writer)?;
        let inode: File = openat(
            &dir,
            "tidefs-authority-1.tpack",
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(io::Error::from)?
        .into();
        let m = inode.metadata()?;
        if !m.is_file() || m.nlink() != 1 || m.len() != 2 * BLOCK || !enforced(&inode)? {
            return Err(Error::InvalidPack);
        }
        let mut h = [0; FRAME_BYTES];
        inode.read_exact_at(&mut h, 0)?;
        if &h[..8] != b"TIDEPK01"
            || h[8..16] != 1u64.to_le_bytes()
            || h[16..32] != id.pool
            || h[32..48] != id.member
            || h[80..].iter().any(|b| *b != 0)
        {
            return Err(Error::InvalidPack);
        }
        // A new writable root may continue to depend on this name after a crash.
        // Flush the sealed inode and its directory under retained exclusive custody.
        if writer {
            inode.sync_all()?;
            dir.sync_all()?;
        }
        Ok(Self {
            _dir: dir,
            inode,
            digest: h[48..80].try_into().unwrap(),
        })
    }
    pub(super) fn read(&self, r: &FrameRef) -> Result<[u8; FRAME_BYTES], Error> {
        if self.digest != r.digest {
            return Err(Error::InvalidPack);
        }
        let mut bytes = [0; FRAME_BYTES];
        self.inode.read_exact_at(&mut bytes, BLOCK)?;
        verify(r, &bytes)?;
        Ok(bytes)
    }
}
#[cfg(target_os = "linux")]
fn enforced(file: &File) -> io::Result<bool> {
    use rustix::fs::{statx, AtFlags, StatxAttributes, StatxFlags};
    let st = statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::BASIC_STATS)?;
    Ok(st.stx_attributes_mask.contains(StatxAttributes::VERITY)
        && st.stx_attributes.contains(StatxAttributes::VERITY))
}
#[cfg(not(target_os = "linux"))]
fn enforced(_: &File) -> io::Result<bool> {
    Ok(false)
}
