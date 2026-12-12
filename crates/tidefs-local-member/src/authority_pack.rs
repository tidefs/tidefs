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
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PackWrite {
    Compact,
    Recycle,
    Coalesce,
    Retire,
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
    fn stage_available(
        &self,
        slot: &Slot,
        count: u8,
        ordinal: u8,
        header: &[u8; FRAME_BYTES],
        frames: &[(FrameRef, [u8; FRAME_BYTES])],
    ) -> Result<bool, Error> {
        let owned = slot.staged.is_some();
        // An owned stage must still pass the exact-inode retry path.
        let (absent, exact_stage) = if owned {
            (false, false)
        } else {
            match Self::named(&self.dir, &stage_name(count, ordinal)) {
                Ok(file) => (false, crate::pack_prepare::matches_stage(&file, header, frames)?),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (true, false),
                Err(e) => return Err(e.into()),
            }
        };
        Ok(include!("authority_stage_candidate.in"))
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
    // A nomination only. Publication still needs exact name custody and readback.
    pub(super) fn sealed_digests(&self) -> Result<std::collections::BTreeSet<[u8; 32]>, Error> {
        let slots = self.slots.lock().map_err(|_| Error::WriterFenced)?;
        Ok(slots
            .iter()
            .filter_map(|s| s.published.as_ref())
            .filter(|e| !e.unlinked)
            .flat_map(|e| e.pages.iter().copied())
            .collect())
    }

    pub(super) fn confirm_existing(&self, frame: &FrameRef) -> Result<u8, Error> {
        if !self.writer {
            return Err(Error::WriterFenced);
        }
        let slots = self.slots.lock().map_err(|_| Error::WriterFenced)?;
        let i = matching_slot(&slots, frame).ok_or(Error::InvalidPack)?;
        self.confirm_entry(&slots, i, [frame])
    }

    // Only nomination: retirement still checks the current retained graph and
    // exact named inode under exclusive directory custody.
    pub(super) fn recyclable_slots(&self) -> Result<u16, Error> {
        let slots = self.slots.lock().map_err(|_| Error::WriterFenced)?;
        Ok(slots.iter().enumerate().fold(0, |mask, (i, slot)| {
            if slot.published.as_ref().is_some_and(|e| e.may_retire && !e.unlinked) {
                mask | (1 << i)
            } else {
                mask
            }
        }))
    }

    fn confirm_entry<'a>(
        &self,
        slots: &[Slot],
        i: usize,
        frames: impl IntoIterator<Item = &'a FrameRef>,
    ) -> Result<u8, Error> {
        let entry = slots[i].published.as_ref().filter(|e| !e.unlinked).ok_or(Error::InvalidPack)?;
        let name = name(slots.len() as u8, i as u8);
        if !same_inode(&entry.inode, &Self::named(&self.dir, &name)?)? {
            return Err(Error::InvalidPack);
        }
        entry.inode.sync_all()?;
        self.dir.sync_all()?;
        for frame in frames {
            Self::read_entry(entry, frame)?;
        }
        Ok(i as u8)
    }

    #[cfg(target_os = "linux")]
    fn retire(
        &self,
        slot: &mut Slot,
        name: &str,
        writer: bool,
        same_member: bool,
        unmarked: bool,
    ) -> Result<(), Error> {
        let e = slot.published.as_mut().ok_or(Error::InvalidPack)?;
        let session = writer && e.may_retire;
        let named = Self::named(&self.dir, name);
        let exact = if e.unlinked {
            // Only our successful unlink proves custody, not an absent name.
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
            rustix::fs::unlinkat(&self.dir, name, rustix::fs::AtFlags::empty())
                .map_err(io::Error::from)?;
            e.unlinked = true;
        }
        self.dir.sync_all()?;
        slot.published = None;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(super) fn retire_one(&self, marks: u16, member: MemberIdentity) -> Result<bool, Error> {
        if !self.writer || member != self.id {
            return Err(Error::WriterFenced);
        }
        let mut slots = self.slots.lock().map_err(|_| Error::WriterFenced)?;
        let count = slots.len() as u8;
        for (i, slot) in slots.iter_mut().enumerate() {
            let ordinal = i as u8;
            let clear = unmarked(Some(marks), ordinal);
            let owned = slot.published.as_ref().is_some_and(|e| e.may_retire);
            if include!("authority_retire_only.in") {
                self.retire(slot, &name(count, ordinal), self.writer, member == self.id, clear)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    // Called only under the verified writer lock. Never truncate/adopt a partial
    // or foreign object. On a later retry a complete matching orphan is usable.
    pub(super) fn persist(
        &self,
        p: &FramePlacement,
        frames: &[(FrameRef, [u8; FRAME_BYTES])],
        mode: PackWrite,
        #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] marks: Option<u16>,
        #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] cut: RootStamp,
    ) -> Result<Option<u8>, Error> {
        let r = &p.frame;
        if !self.writer {
            return Err(Error::WriterFenced);
        }
        if mode == PackWrite::Retire
            || frames.first().map(|(r, _)| r) != Some(r)
            || frames.len() > crate::pack_header::BANK_FRAMES
        {
            return Err(Error::InvalidPackTarget);
        }

        let mut slots = self.slots.lock().map_err(|_| Error::WriterFenced)?;
        let count = slots.len() as u8; // fixed by validated labels, at most 16
        if count == 1 && frames.len() != 1 {
            return Err(Error::InvalidPackTarget);
        }
        if mode == PackWrite::Coalesce {
            for (i, slot) in slots.iter().enumerate() {
                let Some(entry) = &slot.published else {
                    continue;
                };
                // A failed post-rename confirmation may have occupied the last
                // slot. The retained walk, not the failed completion, proves
                // this inode is not selected by either root or a snapshot.
                let clear = unmarked(marks, i as u8);
                let owned = entry.may_retire && !entry.unlinked;
                let exact_pages = entry.pages.iter().eq(frames.iter().map(|(r, _)| &r.digest));
                if include!("authority_coalesce_retry.in") {
                    return self.confirm_entry(&slots, i, frames.iter().map(|(r, _)| r)).map(Some);
                }
            }
        } else if let Some(i) = matching_slot(&slots, r) {
            return self.confirm_entry(&slots, i, [r]).map(Some);
        }
        #[cfg(not(target_os = "linux"))]
        return Err(Error::UnsupportedBacking);
        #[cfg(target_os = "linux")]
        {
            let recycle = mode == PackWrite::Recycle;
            let header = crate::pack_header::encode(self.id.pool, self.id.member, frames)?;
            let install = |slot: &mut Slot, ordinal: u8| -> Result<(), Error> {
                let name = name(count, ordinal);
                let unmarked = unmarked(marks, ordinal);
                if slot.published.is_some() {
                    self.retire(
                        slot, &name, recycle && self.writer, p.identity == self.id, unmarked,
                    )?;
                }
                let stage = stage_name(count, ordinal);
                let header_digest = blake3::hash(&header);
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
                        let inode = crate::pack_prepare::create_stage(&self.dir, &stage, &header, frames)?;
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
                    crate::pack_prepare::seal_stage(&self.dir, &inode, &header, frames)?;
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
                let may_retire = mode != PackWrite::Compact && owned;
                slot.published = Some(Entry {
                    inode,
                    pages,
                    may_retire,
                    unlinked: false,
                });
                Ok(())
            };
            let mut capacity = None;
            let mut obstructed = false;
            // Prefer a vacant slot, then nominate at most one occupied slot.
            // A capacity refusal before the new stage is linked does not
            // change any root or leave an uncertain stage to reconcile.
            'select: for replacing in [false, true] {
                for (i, slot) in slots.iter_mut().enumerate() {
                    let ordinal = i as u8;
                    let candidate = match &slot.published {
                        None => !replacing,
                        Some(e) => {
                            let clear = unmarked(marks, ordinal);
                            let may_retire = e.may_retire;
                            replacing && include!("authority_recycle_candidate.in")
                        }
                    };
                    if !candidate {
                        continue;
                    }
                    if !self.stage_available(slot, count, ordinal, &header, frames)? {
                        obstructed = true;
                        continue;
                    }
                    match install(slot, ordinal) {
                        Ok(()) => {
                            return if mode == PackWrite::Coalesce {
                                self.confirm_entry(&slots, i, frames.iter().map(|(r, _)| r))
                            } else {
                                self.confirm_entry(&slots, i, [r])
                            }
                            .map(Some);
                        }
                        Err(error) => {
                            let anonymous_capacity = matches!(error, Error::AnonymousPackCapacity(_));
                            if include!("authority_capacity_retry.in") {
                                capacity = Some(error);
                                continue 'select;
                            }
                            return Err(error);
                        }
                    }
                }
            }
            if let Some(error) = capacity {
                return Err(error);
            }
            if obstructed { Err(Error::InvalidPack) } else { Ok(None) }
        }
    }
}
fn matching_slot(slots: &[Slot], r: &FrameRef) -> Option<usize> {
    slots.iter().position(|s| {
        s.published.as_ref().is_some_and(|e| !e.unlinked && e.pages.contains(&r.digest))
    })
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
