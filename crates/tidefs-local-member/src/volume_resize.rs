// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Plan {
    Same,
    Catalog,
    Extend { ordinal: u64, len: usize },
}
impl Volume {
    fn resize_plan(&self, capacity: u64) -> Result<Plan, Error> {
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
            Action::Same => Ok(Plan::Same),
            Action::Protected => Err(Error::VolumeTailAllocated),
            Action::Catalog => Ok(Plan::Catalog),
            Action::Extend => {
                let (ordinal, _) = tail.ok_or(Error::InvalidVolume)?;
                Ok(Plan::Extend {
                    ordinal,
                    len: chunk_len(capacity, ordinal)?,
                })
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
        valid_capacity(capacity)?;
        let (pending, plan) =
            PendingTakeover::inspect(path, identity, expectation.into(), |view| {
                match view.catalog.get(&id.0) {
                    None => Err(Error::VolumeNotFound),
                    Some(Dataset::Filesystem(_)) => Err(Error::ExpectedVolume),
                    Some(Dataset::Volume(v)) => v.resize_plan(capacity),
                }
            })?;
        let frames = match plan {
            Plan::Same => return Ok(pending.root.stamp),
            Plan::Catalog => 2,
            Plan::Extend { .. } => 4,
        };
        let (mut owner, ()) = pending.finish(
            frames,
            || Ok(()),
            JoinedMember::new,
            JoinedMember::publish_root,
        )?;
        let mut edit = owner.begin_edit()?;
        let Some(Dataset::Volume(v)) = edit.catalog.get_mut(&id.0) else {
            return Err(Error::ReadbackMismatch);
        };
        if v.resize_plan(capacity)? != plan {
            return Err(Error::ReadbackMismatch);
        }
        if let Plan::Extend { ordinal, len } = plan {
            let placement = v.chunks.get(&ordinal).ok_or(Error::InvalidVolume)?;
            let mut bytes = owner.member.reader().read_frame(placement)?;
            bytes.resize(len, 0);
            let g = edit.generation;
            let p = owner
                .member
                .persist_frame(key(id, Kind::Data, ordinal, g), &bytes)?;
            v.chunks.insert(ordinal, p);
            v.manifest = owner
                .member
                .persist_frame(key(id, Kind::Metadata, 0, g), &encode_map(&v.chunks)?)?;
        }
        v.capacity = capacity;
        let published = owner.commit(edit)?;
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
}
