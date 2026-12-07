// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Pinned inode custody for the format-4 one-frame external volume profile.
use super::*;
use rustix::fs::{openat, Mode, OFlags};
use std::os::unix::fs::MetadataExt;

const NAME: &str = "tidefs-authority-1.tpack";
pub(super) struct AuthorityPack {
    dir: File,
    entry: std::sync::OnceLock<Entry>,
    writer: bool,
    #[cfg(target_os = "linux")]
    id: MemberIdentity,
}
struct Entry {
    inode: File,
    digest: [u8; 32],
}
impl AuthorityPack {
    pub(super) fn open(path: &Path, id: MemberIdentity, writer: bool) -> Result<Self, Error> {
        let dir = PackDirectory::lock_directory(path, writer)?;
        let this = Self {
            dir,
            writer,
            #[cfg(target_os = "linux")]
            id,
            entry: Default::default(),
        };
        match this.named(OFlags::RDONLY) {
            Ok(inode) => {
                let e = Self::inspect(inode, id)?;
                if writer {
                    e.inode.sync_all()?;
                    this.dir.sync_all()?;
                }
                this.entry.set(e).map_err(|_| Error::InvalidPack)?;
            }
            Err(e) if writer && e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        Ok(this)
    }
    fn named(&self, flags: OFlags) -> io::Result<File> {
        Ok(openat(
            &self.dir,
            NAME,
            flags | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::from_raw_mode(0o600),
        )?
        .into())
    }
    fn inspect(inode: File, id: MemberIdentity) -> Result<Entry, Error> {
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
        Ok(Entry {
            inode,
            digest: h[48..80].try_into().unwrap(),
        })
    }
    pub(super) fn read(&self, r: &FrameRef) -> Result<[u8; FRAME_BYTES], Error> {
        let Some(e) = self.entry.get() else {
            return Err(io::Error::from_raw_os_error(libc::ENOENT).into());
        };
        if e.digest != r.digest {
            return Err(Error::InvalidPack);
        }
        let mut bytes = [0; FRAME_BYTES];
        e.inode.read_exact_at(&mut bytes, BLOCK)?;
        verify(r, &bytes)?;
        Ok(bytes)
    }
    // Called only under the verified writer lock. Never truncate/adopt a partial
    // or foreign object. On a later retry a complete matching orphan is usable.
    pub(super) fn persist(&self, r: &FrameRef, bytes: &[u8; FRAME_BYTES]) -> Result<bool, Error> {
        if !self.writer {
            return Err(Error::WriterFenced);
        }
        verify(r, bytes)?;
        if self.entry.get().is_none() {
            #[cfg(not(target_os = "linux"))]
            return Err(Error::UnsupportedBacking);
            #[cfg(target_os = "linux")]
            {
                let mut h = [0; FRAME_BYTES];
                h[..8].copy_from_slice(b"TIDEPK01");
                h[8..16].copy_from_slice(&1u64.to_le_bytes());
                h[16..32].copy_from_slice(&self.id.pool);
                h[32..48].copy_from_slice(&self.id.member);
                h[48..80].copy_from_slice(&r.digest);
                let w = self.named(OFlags::RDWR | OFlags::CREATE | OFlags::EXCL)?;
                w.write_all_at(bytes, BLOCK)?;
                w.write_all_at(&h, 0)?;
                w.sync_all()?;
                let ro = self.named(OFlags::RDONLY)?;
                if !same_inode(&w, &ro)? {
                    return Err(Error::InvalidPack);
                }
                drop(w);
                tidefs_linux_fsverity::enable(&ro)?;
                self.entry
                    .set(Self::inspect(ro, self.id)?)
                    .map_err(|_| Error::InvalidPack)?;
            }
        }
        let entry = self.entry.get().ok_or(Error::InvalidPack)?;
        if entry.digest != r.digest {
            return Ok(false);
        }
        if !same_inode(&entry.inode, &self.named(OFlags::RDONLY)?)? {
            return Err(Error::InvalidPack);
        }
        entry.inode.sync_all()?;
        self.dir.sync_all()?;
        self.read(r)?;
        Ok(true)
    }
}
fn same_inode(a: &File, b: &File) -> io::Result<bool> {
    let a = a.metadata()?;
    let b = b.metadata()?;
    Ok(a.nlink() == 1 && (a.dev(), a.ino()) == (b.dev(), b.ino()))
}
#[cfg(target_os = "linux")]
use tidefs_linux_fsverity::enforced;
#[cfg(not(target_os = "linux"))]
fn enforced(_: &File) -> io::Result<bool> {
    Ok(false)
}
