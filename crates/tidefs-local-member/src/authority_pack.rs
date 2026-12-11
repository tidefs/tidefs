// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Pinned inode custody for the bounded immutable external volume slots.
use super::*;
use rustix::fs::{openat, Mode, OFlags};
use std::os::unix::fs::MetadataExt;

fn name(count: u8, slot: u8) -> String {
    if count == 1 {
        "tidefs-authority-1.tpack".into()
    } else {
        format!("tidefs-bank-{slot}.tpack")
    }
}
#[cfg(target_os = "linux")]
fn stage_name(count: u8, slot: u8) -> String {
    if count == 1 {
        ".tidefs-authority-stage".into()
    } else {
        format!(".tidefs-bank-stage-{slot}")
    }
}
fn unmarked(marks: Option<u16>, slot: u8) -> bool {
    include!("authority_unmarked.in")
}

pub(super) struct AuthorityPack {
    dir: File,
    slots: std::sync::Mutex<Vec<Slot>>,
    writer: bool,
    id: MemberIdentity,
}
#[derive(Default)]
struct Slot {
    published: Option<Entry>,
    #[cfg(target_os = "linux")]
    staged: Option<OwnedStage>,
}
#[cfg(target_os = "linux")]
struct OwnedStage {
    inode: File,
    cut: RootStamp,
    header_digest: blake3::Hash,
    unlinked: bool,
}
struct Entry {
    inode: File,
    pages: Vec<[u8; 32]>,
    // Never restored from media. Compact-one and imported packs stay permanent.
    may_retire: bool,
    // Set only by this writer's successful unlink, until directory sync.
    unlinked: bool,
}
impl AuthorityPack {
    pub(super) fn open(
        path: &Path,
        id: MemberIdentity,
        writer: bool,
        count: u8,
    ) -> Result<Self, Error> {
        let dir = PackDirectory::lock_directory(path, writer)?;
        let mut slots = Vec::with_capacity(usize::from(count));
        for i in 0..count {
            let published = match Self::named(&dir, &name(count, i)) {
                Ok(inode) => {
                    let pages = Self::inspect_pages(&inode, id, count)?;
                    if writer {
                        inode.sync_all()?;
                    }
                    Some(Entry {
                        inode,
                        pages,
                        may_retire: false,
                        unlinked: false,
                    })
                }
                // A single pack must exist on reader admission. Banks can have empty slots;
                // a referenced missing slot still fails during the retained walk.
                Err(e) if (writer || count > 1) && e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            slots.push(Slot {
                published,
                ..Slot::default()
            });
        }
        if writer && slots.iter().any(|slot| slot.published.is_some()) {
            dir.sync_all()?;
        }
        Ok(Self {
            dir,
            writer,
            id,
            slots: std::sync::Mutex::new(slots),
        })
    }
    fn named(dir: &File, name: &str) -> io::Result<File> {
        Ok(openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )?
        .into())
    }
    #[cfg(target_os = "linux")]
    fn name_absent(&self, name: &str) -> io::Result<bool> {
        match rustix::fs::statat(&self.dir, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(false),
            Err(rustix::io::Errno::NOENT) => Ok(true),
            Err(error) => Err(error.into()),
        }
    }
    #[cfg(target_os = "linux")]
    fn discard_stage(&self, name: &str, stage: &mut OwnedStage) -> Result<(), Error> {
        if stage.unlinked {
            if !self.name_absent(name)? || stage.inode.metadata()?.nlink() != 0 {
                return Err(Error::InvalidPack);
            }
        } else {
            if !same_inode(&stage.inode, &Self::named(&self.dir, name)?)? {
                return Err(Error::InvalidPack);
            }
            rustix::fs::unlinkat(&self.dir, name, rustix::fs::AtFlags::empty())
                .map_err(io::Error::from)?;
            stage.unlinked = true;
        }
        self.dir.sync_all()?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    fn vacant_slot(
        &self,
        slots: &[Slot],
        count: u8,
        header: &[u8; FRAME_BYTES],
        bytes: u64,
    ) -> Result<Option<usize>, Error> {
        let mut obstructed = false;
        for (i, slot) in slots.iter().enumerate().filter(|(_, s)| s.published.is_none()) {
            let owned = slot.staged.is_some();
            // Owned stages must use their exact-inode retry path, even if an
            // unexpected name would make a different slot look easier.
            let (absent, exact_header) = if owned {
                (false, false)
            } else {
                match Self::named(&self.dir, &stage_name(count, i as u8)) {
                    Ok(file) => {
                        let meta = file.metadata()?;
                        let mut observed = [0; FRAME_BYTES];
                        let exact = if meta.is_file() && meta.nlink() == 1 && meta.len() == bytes {
                            file.read_exact_at(&mut observed, 0)?;
                            observed == *header
                        } else {
                            false
                        };
                        (false, exact)
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (true, false),
                    Err(e) => return Err(e.into()),
                }
            };
            if include!("authority_stage_candidate.in") {
                return Ok(Some(i));
            }
            obstructed = true;
        }
        // Do not turn a name conflict into authority to retire an otherwise
        // published pack. Only continue through genuinely vacant slots.
        if obstructed {
            return Err(Error::InvalidPack);
        }
        Ok(None)
    }
    fn inspect_pages(inode: &File, id: MemberIdentity, slots: u8) -> Result<Vec<[u8; 32]>, Error> {
        let m = inode.metadata()?;
        if !m.is_file() || m.nlink() != 1 || !enforced(inode)? {
            return Err(Error::InvalidPack);
        }
        let mut h = [0; FRAME_BYTES];
        inode.read_exact_at(&mut h, 0)?;
        let count = crate::pack_header::count(
            &h,
            m.len(),
            if slots == 1 {
                1
            } else {
                crate::pack_header::BANK_FRAMES
            },
        )
        .ok_or(Error::InvalidPack)?;
        if h[16..32] != id.pool || h[32..48] != id.member {
            return Err(Error::InvalidPack);
        }
        // A one-frame body digest is exactly its page digest. As before,
        // read_entry verifies the selected frame (and reports frame corruption)
        // rather than changing single-frame admission or its diagnostics.
        let pages = if count == 1 {
            vec![h[48..80].try_into().unwrap()]
        } else {
            let mut body = blake3::Hasher::new();
            let mut pages = Vec::with_capacity(count);
            let mut page = [0; FRAME_BYTES];
            for n in 0..count {
                inode.read_exact_at(&mut page, (n as u64 + 1) * BLOCK)?;
                body.update(&page);
                pages.push(*blake3::hash(&page).as_bytes());
            }
            if body.finalize().as_bytes() != &h[48..80] {
                return Err(Error::InvalidPack);
            }
            pages
        };
        Ok(pages)
    }
    pub(super) fn read(&self, ordinal: u64, r: &FrameRef) -> Result<[u8; FRAME_BYTES], Error> {
        let slots = self.slots.lock().map_err(|_| Error::WriterFenced)?;
        let i = usize::try_from(ordinal).map_err(|_| Error::InvalidPack)?;
        let Some(e) = &slots.get(i).ok_or(Error::InvalidPack)?.published else {
            return Err(io::Error::from_raw_os_error(libc::ENOENT).into());
        };
        if e.unlinked {
            return Err(Error::InvalidPack);
        }
        Self::read_entry(e, r)
    }
    fn read_entry(e: &Entry, r: &FrameRef) -> Result<[u8; FRAME_BYTES], Error> {
        let page = crate::pack_header::page(e.pages.iter(), &r.digest).ok_or(Error::InvalidPack)?;
        let mut bytes = [0; FRAME_BYTES];
        e.inode
            .read_exact_at(&mut bytes, (page as u64 + 1) * BLOCK)?;
        verify(r, &bytes)?;
        Ok(bytes)
    }
    // Called only under the verified writer lock. Never truncate/adopt a partial
    // or foreign object. On a later retry a complete matching orphan is usable.
    pub(super) fn persist(
        &self,
        p: &FramePlacement,
        frames: &[(FrameRef, [u8; FRAME_BYTES])],
        recycle: bool,
        marks: Option<u16>,
        #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] cut: RootStamp,
    ) -> Result<Option<u8>, Error> {
        let r = &p.frame;
        if !self.writer {
            return Err(Error::WriterFenced);
        }
        if frames.first().map(|(r, _)| r) != Some(r)
            || frames.len() > crate::pack_header::BANK_FRAMES
        {
            return Err(Error::InvalidPackTarget);
        }

        let mut slots = self.slots.lock().map_err(|_| Error::WriterFenced)?;
        let count = slots.len() as u8; // fixed by validated labels, at most 16
        if count == 1 && frames.len() != 1 {
            return Err(Error::InvalidPackTarget);
        }
        let matching = slots.iter().position(|s| {
            s.published.as_ref().is_some_and(|e| !e.unlinked && e.pages.contains(&r.digest))
        });
        #[cfg(target_os = "linux")]
        let header = matching.is_none().then(|| {
            crate::pack_header::encode(self.id.pool, self.id.member, frames)
        }).transpose()?;
        #[cfg(target_os = "linux")]
        let vacant = match header.as_ref() {
            Some(header) => self.vacant_slot(&slots, count, header, (frames.len() as u64 + 1) * BLOCK)?,
            None => None,
        };
        #[cfg(not(target_os = "linux"))]
        let vacant = slots.iter().position(|s| s.published.is_none());
        let chosen = matching.or(vacant).or_else(|| {
            slots.iter().enumerate().position(|(i, s)| {
                recycle && unmarked(marks, i as u8)
                    && s.published.as_ref().is_some_and(|e| e.may_retire)
            })
        });
        let Some(i) = chosen else { return Ok(None) };
        let ordinal = i as u8;
        let name = name(count, ordinal);
        let unmarked = unmarked(marks, ordinal);
        let slot = &mut slots[i];
        if let Some(e) = slot.published.as_mut().filter(|e| e.unlinked || !e.pages.contains(&r.digest)) {
            // Every attempt uses the current retained graph under the owner
            // lock; in-memory custody never makes a marked slot available.
            let session = recycle && self.writer && e.may_retire;
            if !session || !unmarked {
                return Ok(None);
            }
            let same_member = p.identity == self.id;
            let named = Self::named(&self.dir, &name);
            let exact = if e.unlinked {
                // Only this writer's successful unlink can enter this branch.
                // Do not unlink again or use an absent name as proof of custody.
                let absent = match named {
                    Ok(_) => false,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => true,
                    Err(e) => return Err(e.into()),
                };
                absent && e.inode.metadata()?.nlink() == 0
            } else {
                same_inode(&e.inode, &named?)?
            };
            if !include!("authority_unlink.in") {
                return Err(Error::InvalidPack);
            }
            if !e.unlinked {
                rustix::fs::unlinkat(&self.dir, name.as_str(), rustix::fs::AtFlags::empty())
                    .map_err(io::Error::from)?;
                e.unlinked = true;
            }
            self.dir.sync_all()?;
            slot.published = None;
        }
        if slot.published.is_none() {
            #[cfg(not(target_os = "linux"))]
            return Err(Error::UnsupportedBacking);
            #[cfg(target_os = "linux")]
            {
                let stage = stage_name(count, ordinal);
                let header = header.as_ref().expect("vacant or recycled slot has a proposal");
                let header_digest = blake3::hash(header);
                if let Some(owned) = slot.staged.as_mut() {
                    // A retry can request a different group without publishing
                    // a new root. Compare the create-time plan, not bytes read
                    // by name; unlink still requires the exact inode below.
                    let same_cut = owned.cut == cut;
                    let same_header = owned.header_digest == header_digest;
                    let unlinked = owned.unlinked;
                    if include!("authority_stage_obsolete.in") {
                        if p.identity != self.id || !unmarked || !self.name_absent(&name)? {
                            return Err(Error::InvalidPack);
                        }
                        self.discard_stage(&stage, owned)?;
                        slot.staged = None;
                    }
                }
                let inode = match Self::named(&self.dir, &stage) {
                    Ok(inode) => inode,
                    Err(error) if error.kind() == io::ErrorKind::NotFound && slot.staged.is_none() => {
                        let inode = crate::pack_prepare::create_stage(&self.dir, &stage, header, frames)?;
                        slot.staged = Some(OwnedStage { inode, cut, header_digest, unlinked: false });
                        Self::named(&self.dir, &stage)?
                    }
                    Err(error) => return Err(error.into()),
                };
                let owned = if let Some(stage) = &slot.staged {
                    if !same_inode(&stage.inode, &inode)? {
                        return Err(Error::InvalidPack);
                    }
                    // The exact named descriptor now holds custody for
                    // sealing. The original pin was already read-only.
                    slot.staged = None;
                    true
                } else {
                    false
                };
                let promoted = (|| -> Result<_, Error> {
                    crate::pack_prepare::seal_stage(&self.dir, &inode, header, frames)?;
                    let pages = Self::inspect_pages(&inode, self.id, count)?;
                    // The directory must stay under exclusive operator custody.
                    if !same_inode(&inode, &Self::named(&self.dir, &stage)?)? {
                        return Err(Error::InvalidPack);
                    }
                    rustix::fs::renameat_with(
                        &self.dir,
                        stage.as_str(),
                        &self.dir,
                        name.as_str(),
                        rustix::fs::RenameFlags::NOREPLACE,
                    )
                    .map_err(io::Error::from)?;
                    Ok(pages)
                })();
                let pages = match promoted {
                    Ok(pages) => pages,
                    Err(error) => {
                        if owned {
                            slot.staged = Some(OwnedStage { inode, cut, header_digest, unlinked: false });
                        }
                        return Err(error);
                    }
                };
                // An inherited stage can be promoted if verified, but not retired.
                let may_retire = recycle && owned;
                slot.published = Some(Entry {
                    inode,
                    pages,
                    may_retire,
                    unlinked: false,
                });
            }
        }
        let entry = slot.published.as_ref().ok_or(Error::InvalidPack)?;
        if !entry.pages.contains(&r.digest) {
            return Ok(None);
        }
        if !same_inode(&entry.inode, &Self::named(&self.dir, &name)?)? {
            return Err(Error::InvalidPack);
        }
        entry.inode.sync_all()?;
        self.dir.sync_all()?;
        Self::read_entry(entry, r)?;
        Ok(Some(ordinal))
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
