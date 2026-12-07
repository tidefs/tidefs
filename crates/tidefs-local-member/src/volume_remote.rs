// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One frame, from a pinned immutable object. A delayed reply cannot supply
//! a byte until the entire request is assembled again on a verified cut.
use super::*;
use std::{ops::ControlFlow, sync::Mutex};

struct Probe {
    cut: Arc<Cut>,
    row: PackedFrame,
    remote: Arc<crate::S3Mirror>,
}
impl AttachedVolume {
    /// Allow one bounded range GET per owner, only on loss of a matching local
    /// copy. Do not retain the owner lock or any partially assembled request.
    pub fn read_shared(owner: &Mutex<Self>, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        let lock = || owner.lock().map_err(|_| Error::WriterFenced);
        let mut v = lock()?;
        if v.remote_busy.strong_count() != 0
            || !v.packed.as_ref().is_some_and(|p| p.remote.is_some())
        {
            return v.read(offset, len);
        }
        let probe = match v.read_using(offset, len, |p, root, q, f| {
            if root == p.cut.root {
                if let (Some(row), Some(remote)) =
                    (p.rows.get(&q).filter(|r| r.frame == *f), &p.remote)
                {
                    return Err(Probe {
                        cut: p.cut.clone(),
                        row: row.clone(),
                        remote: remote.clone(),
                    });
                }
            }
            Ok(None)
        })? {
            ControlFlow::Continue(bytes) => return Ok(bytes),
            ControlFlow::Break(probe) => probe,
        };
        let permit = Arc::new(());
        v.remote_busy = Arc::downgrade(&permit);
        drop(v);
        let mut bytes = probe.remote.fetch_frame(&probe.row).ok();
        let mut v = lock()?;
        let mut used = false;
        let out = v.read_completed(offset, len, |map, root, _, frame| {
            let same_map = Arc::ptr_eq(&map.cut, &probe.cut);
            let current = root == probe.cut.root;
            let verified = *frame == probe.row.frame && bytes.is_some();
            if include!("remote_read_cut.in") {
                used = true;
                bytes.take()
            } else {
                None
            }
        })?;
        if used {
            v.remote_reads.0 = v.remote_reads.0.saturating_add(1)
        } else {
            v.remote_reads.1 = v.remote_reads.1.saturating_add(1)
        }
        Ok(out)
    }
    pub fn remote_read_counts(&self) -> (u64, u64) {
        self.remote_reads
    }
}
