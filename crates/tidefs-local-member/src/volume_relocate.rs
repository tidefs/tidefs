// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One external placement edit under the same lock as foreground volume I/O.
use super::*;

pub(super) enum PackMove {
    Blocked,
    NeedsMetadata(slot_pressure::SlotScan),
    Complete,
}

impl AttachedVolume {
    pub(super) fn compact_one(
        &mut self,
        cut: RootStamp,
        recycle: bool,
        target: u8,
    ) -> Result<PackMove, Error> {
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
        let mut edit = PoolEdit {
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
                Some(frames) => store.persist(&old, &frames, recycle, marks, cut)?,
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
        let Some(Dataset::Volume(v)) = edit.catalog.get_mut(&id.0) else {
            return Err(Error::InvalidVolume);
        };
        v.chunks.insert(
            q,
            FramePlacement {
                offset: u64::from(destination.ok_or(Error::InvalidPack)?),
                allocation_generation: g,
                ..old
            },
        );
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
