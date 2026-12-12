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
        let mut edit = p.begin_edit()?;
        let g = edit.generation;
        let Some(Dataset::Volume(v)) = edit.catalog.get_mut(&self.id.0) else {
            return Err(Error::InvalidVolume);
        };
        let layout = p.member.member.layout;
        let Some((&q, &old)) = v
            .chunks
            .iter()
            .filter(|(_, r)| layout.contains_frame(r.offset))
            .max_by_key(|(_, r)| r.offset)
        else {
            return Ok(PackMove::Blocked);
        };
        // Pack creation and retirement both need the complete metadata successor.
        let map = MapEdit::plan(v, std::iter::empty(), &[q..=q]);
        let metadata_frames = map.frames() as u64 + 2;
        if let Err(e) = p.reserve(metadata_frames) {
            return if matches!(e, Error::NoSpace) {
                Ok(match p.pack_metadata_scan(metadata_frames, edit.retained)? {
                    Some(scan) => PackMove::NeedsMetadata(scan),
                    None => PackMove::Blocked,
                })
            } else {
                Err(e)
            };
        }
        let bytes = p
            .member
            .reader()
            .read_raw_frame(&old)
            .inspect_err(|_| p.member.fence())?;
        // A group is a bounded physical copy of current rows, not a bulk edit.
        // Only q changes placement; no other source receives a reuse grant.
        let mut frames = vec![(old.frame, bytes)];
        for (_, place) in v
            .chunks
            .iter()
            .filter(|(k, r)| **k != q && layout.contains_frame(r.offset))
            .take(usize::from(target) - 1)
        {
            let raw = p
                .member
                .reader()
                .read_raw_frame(place)
                .inspect_err(|_| p.member.fence())?;
            frames.push((place.frame, raw));
        }
        let store = p
            .member
            .member
            .authority
            .as_ref()
            .ok_or(Error::UnsupportedBacking)?;
        // begin_edit collected both retained graphs at the admitted root,
        // including every volume snapshot. A missing mark never grants unlink.
        let marks = edit
            .retained
            .as_ref()
            .filter(|_| p.member.head.map(|h| h.0) == Some(cut))
            .map(|r| r.external);
        let destination = store.persist(&old, &frames, recycle, marks, cut)?;
        let durable = destination.is_some();
        let same_cut = p.member.head.map(|h| h.0) == Some(cut);
        let member_row = layout.contains_frame(old.offset);
        let metadata_room = p.reserve(metadata_frames).is_ok();
        if !include!("authority_publish.in") {
            return Ok(PackMove::Blocked);
        }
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
