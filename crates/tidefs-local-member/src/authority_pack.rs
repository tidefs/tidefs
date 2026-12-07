// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Pinned inode custody for the format-4 one-frame external volume profile.
use super::*;
use rustix::fs::{openat, Mode, OFlags};
use std::os::unix::fs::MetadataExt;

const NAME: &str = "tidefs-authority-1.tpack";
pub(super) struct AuthorityPack {
    dir: File,
    entry: std::sync::Mutex<Option<Entry>>,
    writer: bool,
    id: MemberIdentity,
}
struct Entry {
    inode: File,
    digest: [u8; 32],
    // Never restored from media. Compact-one and imported packs stay permanent.
    may_retire: bool,
}
impl AuthorityPack {
    pub(super) fn open(path: &Path, id: MemberIdentity, writer: bool) -> Result<Self, Error> {
        let dir = PackDirectory::lock_directory(path, writer)?;
        let mut this = Self {
            dir,
            writer,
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
                *this.entry.get_mut().map_err(|_| Error::WriterFenced)? = Some(e);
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
            may_retire: false,
            digest: h[48..80].try_into().unwrap(),
        })
    }
    pub(super) fn read(&self, r: &FrameRef) -> Result<[u8; FRAME_BYTES], Error> {
        let slot = self.entry.lock().map_err(|_| Error::WriterFenced)?;
        let Some(e) = slot.as_ref() else {
            return Err(io::Error::from_raw_os_error(libc::ENOENT).into());
        };
        Self::read_entry(e, r)
    }
    fn read_entry(e: &Entry, r: &FrameRef) -> Result<[u8; FRAME_BYTES], Error> {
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
    pub(super) fn persist(
        &self,
        p: &FramePlacement,
        bytes: &[u8; FRAME_BYTES],
        recycle: bool,
        unmarked: bool,
    ) -> Result<bool, Error> {
        let r = &p.frame;
        if !self.writer {
            return Err(Error::WriterFenced);
        }
        verify(r, bytes)?;
        let mut slot = self.entry.lock().map_err(|_| Error::WriterFenced)?;
        if let Some(e) = slot.as_ref() {
            if e.digest != r.digest {
                // Root and both locks are still held by the caller. Even a
                // clean mark does not grant custody of an inherited inode.
                let session = recycle && self.writer && e.may_retire;
                if !session || !unmarked {
                    return Ok(false);
                }
                let same_member = p.identity == self.id;
                let exact = same_inode(&e.inode, &self.named(OFlags::RDONLY)?)?;
                if !include!("authority_unlink.in") {
                    return Err(Error::InvalidPack);
                }
                rustix::fs::unlinkat(&self.dir, NAME, rustix::fs::AtFlags::empty())
                    .map_err(io::Error::from)?;
                // Do not clear the held entry if the unlink barrier failed.
                self.dir.sync_all()?;
                *slot = None;
            }
        }
        if slot.is_none() {
            #[cfg(not(target_os = "linux"))]
            return Err(Error::UnsupportedBacking);
            #[cfg(target_os = "linux")]
            {
                let (ro, created) = crate::pack_prepare::stage(&self.dir, self.id, r, bytes)?;
                let mut e = Self::inspect(ro, self.id)?;
                // Recheck the stage name against the sealed, held inode. The
                // directory must stay under exclusive operator custody.
                let named: File = openat(
                    &self.dir,
                    crate::pack_prepare::STAGE,
                    OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
                    Mode::empty(),
                )
                .map_err(io::Error::from)?
                .into();
                if !same_inode(&e.inode, &named)? {
                    return Err(Error::InvalidPack);
                }
                rustix::fs::renameat_with(
                    &self.dir,
                    crate::pack_prepare::STAGE,
                    &self.dir,
                    NAME,
                    rustix::fs::RenameFlags::NOREPLACE,
                )
                .map_err(io::Error::from)?;
                // Do not infer deletion authority from recovery of a stage.
                e.may_retire = recycle && created;
                *slot = Some(e);
            }
        }
        let entry = slot.as_ref().ok_or(Error::InvalidPack)?;
        if entry.digest != r.digest {
            return Ok(false);
        }
        if !same_inode(&entry.inode, &self.named(OFlags::RDONLY)?)? {
            return Err(Error::InvalidPack);
        }
        entry.inode.sync_all()?;
        self.dir.sync_all()?;
        Self::read_entry(entry, r)?;
        Ok(true)
    }
}
fn same_inode(a: &File, b: &File) -> io::Result<bool> {
    let a = a.metadata()?;
    let b = b.metadata()?;
    Ok(a.nlink() == 1 && b.nlink() == 1 && (a.dev(), a.ino()) == (b.dev(), b.ino()))
}
#[cfg(target_os = "linux")]
use tidefs_linux_fsverity::enforced;
#[cfg(not(target_os = "linux"))]
fn enforced(_: &File) -> io::Result<bool> {
    Ok(false)
}
