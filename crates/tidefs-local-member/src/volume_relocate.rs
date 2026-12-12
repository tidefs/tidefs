// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One external placement edit under the same lock as foreground volume I/O.
use super::*;
use crate::{authority_pack::PackWrite, MemberFormat};

pub(super) enum PackMove {
    Blocked,
    NeedsMetadata(slot_pressure::SlotScan),
    Complete,
}

impl AttachedVolume {
    pub(super) fn move_pack(
        &mut self,
        cut: RootStamp,
        mode: PackWrite,
        target: u8,
    ) -> Result<PackMove, Error> {
        match mode {
            PackWrite::Coalesce => return self.coalesce_packs(cut, target),
            PackWrite::Retire => return self.retire_pack(cut),
            _ => (),
        }
        let recycle = mode == PackWrite::Recycle;
        let p = &mut self.owner;
        p.member.require_writer()?;
        if p.member.head.map(|h| h.0) != Some(cut) {
            return Ok(PackMove::Blocked);
        }
        let id = self.id;
        let layout = p.member.member.layout;
        let bank = p.format() == crate::MemberFormat::PackBank;
        let ((catalog, snapshots), g, retained) =
            p.inspect_edit(|view| (view.catalog, view.snapshots))?;
        let edit = PoolEdit {
            catalog,
            generation: g,
            retained,
        };
        let v = mount_selection::volume(&edit.catalog, id)?;
        let snapshots = snapshots.range((id.0, [0; 16])..=(id.0, [255; 16]));
        let source = |sealed: Option<&BTreeSet<[u8; 32]>>| {
            v.chunks
                .iter()
                .filter(|(_, r)| {
                    layout.contains_frame(r.offset)
                        && sealed.is_none_or(|pages| pages.contains(&r.frame.digest))
                })
                .max_by_key(|&(&q, r)| {
                    // A predecessor will age out; a captured local row will
                    // not. This ranks candidates, never grants a free slot.
                    let pinned = recycle && snapshots.clone().any(|(_, (_, dataset))| {
                        matches!(dataset, Dataset::Volume(v) if v.chunks.get(&q) == Some(r))
                    });
                    include!("authority_source_rank.in")
                })
                .map(|(&q, &r)| (q, r))
        };
        let Some(mut candidate) = source(None) else {
            return Ok(PackMove::Blocked);
        };
        // inspect_edit collected both retained graphs at the admitted root,
        // including every volume snapshot. A missing mark never grants unlink.
        let marks = edit
            .retained
            .as_ref()
            .filter(|_| p.member.head.map(|h| h.0) == Some(cut))
            .map(|r| r.external);
        let mut existing_only = false;
        let (q, old, map, metadata_frames, destination) = loop {
            let (q, old) = candidate;
            let map = MapEdit::plan(v, std::iter::empty(), &[q..=q]);
            let metadata_frames = map.frames() as u64 + 2;
            match p.reserve(metadata_frames) {
                Ok(()) => (),
                Err(Error::NoSpace) => {
                    return Ok(match p.pack_metadata_scan(metadata_frames, edit.retained)? {
                        Some(scan) => PackMove::NeedsMetadata(scan),
                        None => PackMove::Blocked,
                    });
                }
                Err(e) => return Err(e),
            }
            let mut read = |r: &FramePlacement| {
                p.member
                    .reader()
                    .read_raw_frame(r)
                    .inspect_err(|_| p.member.fence())
            };
            let raw = read(&old)?;
            let frames = if existing_only {
                None
            } else {
                // A group copies other rows but the edit changes just this placement.
                let mut frames = vec![(old.frame, raw)];
                for (_, place) in v
                    .chunks
                    .iter()
                    .filter(|(k, r)| **k != q && layout.contains_frame(r.offset))
                    .take(usize::from(target) - 1)
                {
                    frames.push((place.frame, read(place)?));
                }
                Some(frames)
            };
            let store = p
                .member
                .member
                .authority
                .as_ref()
                .ok_or(Error::UnsupportedBacking)?;
            let destination = match frames {
                Some(frames) => store.persist(&old, &frames, mode, marks, cut)?,
                None => Some(store.confirm_existing(&old.frame)?),
            };
            let no_destination = destination.is_none();
            if !no_destination {
                break (q, old, map, metadata_frames, destination);
            }
            // No destination is not an I/O failure. Try at most one other
            // row, and only if a sealed group already contains its exact bytes.
            if !include!("authority_match_fallback.in") {
                return Ok(PackMove::Blocked);
            }
            let digests = store.sealed_digests()?;
            let Some(matching) = source(Some(&digests)) else {
                return Ok(PackMove::Blocked);
            };
            candidate = matching;
            existing_only = true;
        };
        let durable = destination.is_some();
        let same_cut = p.member.head.map(|h| h.0) == Some(cut);
        let member_row = layout.contains_frame(old.offset);
        let metadata_room = p.reserve(metadata_frames).is_ok();
        if !include!("authority_publish.in") {
            return Ok(PackMove::Blocked);
        }
        self.publish_pack_move(edit, map, [(q, old)], destination.ok_or(Error::InvalidPack)?)
    }

    fn retire_pack(&mut self, cut: RootStamp) -> Result<PackMove, Error> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = cut;
            Err(Error::UnsupportedBacking)
        }
        #[cfg(target_os = "linux")]
        {
            let p = &mut self.owner;
            p.member.require_writer()?;
            if p.format() != MemberFormat::PackBank || p.member.head.map(|h| h.0) != Some(cut) {
                return Ok(PackMove::Blocked);
            }
            // Read the same held graph as a placement edit, without reserving
            // metadata, rotating the root or consuming a placement candidate.
            let mut retained = Retained::default();
            p.recover_held_marked(&mut retained).map(|_| ()).inspect_err(|_| p.member.fence())?;
            let store = p.member.member.authority.as_ref().ok_or(Error::UnsupportedBacking)?;
            if store.retire_one(retained.external, p.member.member.identity)? {
                Ok(PackMove::Complete)
            } else {
                Ok(PackMove::Blocked)
            }
        }
    }

    fn coalesce_packs(&mut self, cut: RootStamp, target: u8) -> Result<PackMove, Error> {
        let p = &mut self.owner;
        p.member.require_writer()?;
        if p.format() != MemberFormat::PackBank || p.member.head.map(|h| h.0) != Some(cut) {
            return Ok(PackMove::Blocked);
        }
        let id = self.id;
        let layout = p.member.member.layout;
        let ((catalog, snapshots), generation, retained) =
            p.inspect_edit(|view| (view.catalog, view.snapshots))?;
        let owned = p.member.member.authority.as_ref().ok_or(Error::UnsupportedBacking)?
            .recyclable_slots()?;
        let mut protected = 0u16;
        for dataset in catalog.iter().filter(|(k, _)| **k != id.0).map(|(_, v)| v)
            .chain(snapshots.values().map(|(_, v)| v))
        {
            if let Dataset::Volume(v) = dataset {
                for r in v.chunks.values().filter(|r| layout.external(r)) {
                    protected |= 1 << r.offset;
                }
            }
        }
        let eligible = owned & !protected;
        let v = mount_selection::volume(&catalog, id)?;
        let mut slots: [Vec<_>; 16] = std::array::from_fn(|_| Vec::new());
        let limit = usize::from(target);
        for (&q, &r) in &v.chunks {
            if layout.external(&r) && eligible & (1 << r.offset) != 0 {
                let slot = &mut slots[r.offset as usize];
                // A saturated slot is too large; don't keep an unbounded copy.
                if slot.len() <= limit {
                    slot.push((q, r));
                }
            }
        }
        let Some((a, b)) = slots.iter().enumerate().find_map(|(i, a)| {
            if a.is_empty() || a.len() >= limit {
                return None;
            }
            slots[i + 1..].iter().find(|b| !b.is_empty() && a.len() + b.len() <= limit)
                .map(|b| (a, b))
        }) else {
            return Ok(PackMove::Blocked);
        };
        let sources: Vec<_> = a.iter().chain(b).copied().collect();
        let dirty: Vec<_> = sources.iter().map(|(q, _)| *q..=*q).collect();
        let map = MapEdit::plan(v, std::iter::empty(), &dirty);
        let metadata_frames = map.frames() as u64 + 2;
        match p.reserve(metadata_frames) {
            Ok(()) => (),
            Err(Error::NoSpace) => {
                return Ok(match p.pack_metadata_scan(metadata_frames, retained)? {
                    Some(scan) => PackMove::NeedsMetadata(scan),
                    None => PackMove::Blocked,
                });
            }
            Err(error) => return Err(error),
        }
        let mut frames = Vec::with_capacity(sources.len());
        for (_, place) in &sources {
            let raw = p.member.reader().read_raw_frame(place).inspect_err(|_| p.member.fence())?;
            frames.push((place.frame, raw));
        }
        let store = p.member.member.authority.as_ref().ok_or(Error::UnsupportedBacking)?;
        let marks = retained.as_ref().map(|r| r.external);
        let destination = store.persist(&sources[0].1, &frames, PackWrite::Coalesce, marks, cut)?;
        let same_cut = p.member.head.map(|h| h.0) == Some(cut);
        let external_sources = sources.iter().all(|(_, p)| layout.external(p));
        let durable = destination.is_some_and(|d| sources.iter().all(|(_, p)| p.offset != u64::from(d)));
        let metadata_room = p.reserve(metadata_frames).is_ok();
        if !include!("authority_coalesce.in") {
            return Ok(PackMove::Blocked);
        }
        let edit = PoolEdit { catalog, generation, retained };
        self.publish_pack_move(edit, map, sources, destination.ok_or(Error::InvalidPack)?)
    }

    fn publish_pack_move(
        &mut self,
        mut edit: PoolEdit,
        map: MapEdit,
        sources: impl IntoIterator<Item = (u64, FramePlacement)>,
        destination: u8,
    ) -> Result<PackMove, Error> {
        let p = &mut self.owner;
        let Some(Dataset::Volume(v)) = edit.catalog.get_mut(&self.id.0) else {
            return Err(Error::InvalidVolume);
        };
        let g = edit.generation;
        for (q, old) in sources {
            v.chunks.insert(q, FramePlacement {
                offset: u64::from(destination),
                allocation_generation: g,
                ..old
            });
        }
        map.persist(v, self.id, g, |k, bytes| p.member.persist_frame(k, bytes))?;
        let published = p.commit(edit)?;
        // A storage failure after first publication is not rolled back; the next
        // writer must inspect both roots. Do not announce success on this cut.
        let stamp = self.flush()?;
        if stamp != published {
            self.owner.member.fence();
            return Err(Error::ReadbackMismatch);
        }
        Ok(PackMove::Complete)
    }
}
