// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A bounded range from a pinned immutable object. A delayed reply cannot supply
//! a byte until the entire request is assembled again on a verified cut.
use super::*;
use std::{ops::ControlFlow, sync::Mutex};

struct Probe {
    cut: Arc<Cut>,
    first: PackedFrame,
    second: Option<PackedFrame>,
    remote: Arc<crate::S3Mirror>,
}
impl AttachedVolume {
    /// Allow one bounded remote read at a time per owner, only after both
    /// local routes fail. A split read holds the permit across both ranges.
    /// Do not retain the owner lock or any partially assembled request.
    pub fn read_shared(owner: &Mutex<Self>, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        let lock = || owner.lock().map_err(|_| Error::WriterFenced);
        let mut v = lock()?;
        if v.packed.as_ref().and_then(|p| p.remote.as_ref()).is_none()
            || v.remote_busy.strong_count() != 0
        {
            return v.read(offset, len);
        }
        let probe = match v.read_using(offset, len, true, |copy, root, first, second| {
            if root == copy.cut.root {
                if let Some(remote) = &copy.remote {
                    return Err(Probe { cut: copy.cut.clone(), first: first.clone(),
                        second: second.cloned(), remote: remote.clone() });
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
        let reply = probe.remote.fetch_frames(&probe.first, probe.second.as_ref()).ok();
        let mut v = lock()?;
        let mut used = 0u64;
        let out = v.read_completed(offset, len, |map, root, row| {
            let same_map = Arc::ptr_eq(&map.cut, &probe.cut);
            let current = root == probe.cut.root;
            let matches = |expected: &PackedFrame| expected.adjacent_at(row, 0) && expected.frame == row.frame;
            let at = if matches(&probe.first) { 0 }
                else if probe.second.as_ref().is_some_and(matches) { FRAME_BYTES }
                else { return None };
            let verified = reply.is_some();
            if include!("remote_read_cut.in") {
                used += 1;
                let start = at + tidefs_canonical_frame::HEADER_BYTES;
                reply.as_ref()?.get(start..start + row.frame.payload_len as usize)
            } else {
                None
            }
        })?;
        if used != 0 {
            v.remote_reads.0 = v.remote_reads.0.saturating_add(used)
        } else {
            v.remote_reads.1 = v.remote_reads.1.saturating_add(1)
        }
        Ok(out)
    }
    pub fn remote_read_counts(&self) -> (u64, u64) {
        self.remote_reads
    }
}
