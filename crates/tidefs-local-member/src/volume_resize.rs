// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Catalog,
    Extend { ordinal: u64, len: usize },
}
impl Volume {
    fn resize_plan(&self, capacity: u64) -> Result<Option<Change>, Error> {
        // Recovery validated every placement against the old capacity. The
        // last mapped ordinal therefore gives the greatest protected end.
        let tail = self
            .chunks
            .last_key_value()
            .map(|(&ord, p)| (ord, u64::from(p.frame.payload_len)));
        let end = match tail {
            Some((ord, len)) => ord
                .checked_mul(CHUNK)
                .and_then(|n| n.checked_add(len))
                .ok_or(Error::InvalidVolume)?,
            None => 0,
        };
        let same = capacity == self.capacity;
        let cut = end > capacity;
        let grow = tail.is_some_and(|(_, len)| len < CHUNK && end < capacity);
        enum Action {
            Same,
            Protected,
            Extend,
            Catalog,
        }
        match include!("volume_resize.inc") {
            Action::Same => Ok(None),
            Action::Protected => Err(Error::VolumeTailAllocated),
            Action::Catalog => Ok(Some(Change::Catalog)),
            Action::Extend => {
                let (ordinal, _) = tail.ok_or(Error::InvalidVolume)?;
                Ok(Some(Change::Extend {
                    ordinal,
                    len: chunk_len(capacity, ordinal)?,
                }))
            }
        }
    }
}
impl LocalPool {
    /// Offline only. Admission, optional takeover, publication and readback all
    /// use one exclusive lock. A no-op or preflight refusal cannot repair or claim it.
    pub fn resize_volume_offline(
        path: &Path,
        identity: MemberIdentity,
        expectation: impl Into<RootExpectation>,
        id: DatasetId,
        capacity: u64,
    ) -> Result<RootStamp, Error> {
        Self::resize_volume_labeled(path, identity, expectation, id, capacity).map(|r| r.stamp)
    }
    pub fn resize_volume_labeled(
        path: &Path,
        identity: MemberIdentity,
        expectation: impl Into<RootExpectation>,
        id: DatasetId,
        capacity: u64,
    ) -> Result<crate::LabeledRoot, Error> {
        valid_capacity(capacity)?;
        let member = MemberReader::open_exclusive_synced(path, identity)?;
        let format = member.format();
        let stamp = Self::resize_locked(member, expectation.into(), id, capacity)?;
        Ok(crate::LabeledRoot { stamp, format })
    }
    fn resize_locked(
        member: MemberReader,
        expectation: RootExpectation,
        id: DatasetId,
        capacity: u64,
    ) -> Result<RootStamp, Error> {
        let (scanned, view, retired) =
            member.inspect_catalog(expectation, CatalogUse::VerifyRetirements)?;
        let volume = view.live_volume(id, &retired)?;
        let plan = volume.resize_plan(capacity);
        // Return a verified no-op receipt before constructing a pending writer.
        // No mixed catalog may be re-encoded from its live subset.
        let change = include!("resize_admission.inc");
        let frames = match change {
            Change::Catalog => 2,
            Change::Extend { ordinal, .. } => {
                3 + MapEdit::plan(volume, std::iter::empty(), &[ordinal..=ordinal]).frames() as u64
            }
        };
        let pending = PendingTakeover {
            root: view.root,
            pinned: expectation.expected_digest.is_some(),
            first_free: view.first_free,
            scanned,
            member,
            intent: None,
            usage: CatalogUse::Ordinary,
            filesystem_window: None,
        };
        let (mut owner, ()) = pending.finish(
            frames,
            || Ok(()),
            JoinedMember::new,
            JoinedMember::publish_root,
        )?;
        let published = owner.publish_offline_edit(|w| w.publish_resize(id, capacity, change))?;
        let checked = owner.recover_held().and_then(|v| {
            if v.stamp() == published && v.volume_capacity(id) == Some(capacity) {
                Ok(published)
            } else {
                Err(Error::ReadbackMismatch)
            }
        });
        checked.map_err(|cause| Error::ResizeUnconfirmed {
            published,
            cause: Box::new(cause),
        })
    }

    fn publish_resize(
        &mut self,
        id: DatasetId,
        capacity: u64,
        change: Change,
    ) -> Result<RootStamp, Error> {
        let mut edit = self.begin_edit()?;
        let Some(Dataset::Volume(v)) = edit.catalog.get_mut(&id.0) else {
            return Err(Error::ReadbackMismatch);
        };
        if v.resize_plan(capacity)? != Some(change) {
            return Err(Error::ReadbackMismatch);
        }
        if let Change::Extend { ordinal, len } = change {
            let placement = v.chunks.get(&ordinal).ok_or(Error::InvalidVolume)?;
            let mut bytes = self.member.reader().read_frame(placement)?;
            bytes.resize(len, 0);
            let g = edit.generation;
            let p = self
                .member
                .persist_frame(key(id, Kind::Data, ordinal, g), &bytes)?;
            v.chunks.insert(ordinal, p);
            MapEdit::plan(v, std::iter::empty(), &[ordinal..=ordinal]).persist(
                v,
                id,
                g,
                |k, bytes| self.member.persist_frame(k, bytes),
            )?;
        }
        v.capacity = capacity;
        self.commit(edit)
    }
}
