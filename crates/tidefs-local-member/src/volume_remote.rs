// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One frame, from a pinned immutable object. A delayed reply cannot supply
//! a byte until the entire request is assembled again on a verified cut.
use super::*;
use crate::{pack::PackId, pack_s3::RangeReply};
use std::{
    ops::ControlFlow,
    sync::{Mutex, Weak},
    time::{Duration, Instant},
};

const UNAVAILABLE_PREFERENCE: Duration = Duration::from_secs(5);

struct Probe {
    cut: Arc<Cut>,
    row: PackedFrame,
    remote: Arc<crate::S3Mirror>,
}
// Keep one hint, not an inventory. It cannot grant access or satisfy a read.
#[derive(Clone)]
pub(in super::super) struct MissingPack {
    cut: Weak<Cut>,
    remote: Weak<crate::S3Mirror>,
    pack: PackId,
    until: Instant,
}
impl MissingPack {
    fn matches(&self, copy: &PackedVolume, remote: &Arc<crate::S3Mirror>, row: &PackedFrame) -> bool {
        Instant::now() < self.until
            && self.cut.as_ptr() == Arc::as_ptr(&copy.cut)
            && self.remote.as_ptr() == Arc::as_ptr(remote)
            && self.pack == row.pack()
    }
}

impl AttachedVolume {
    /// Allow one bounded range GET per owner, only on loss of a matching local
    /// copy. Do not retain the owner lock or any partially assembled request.
    pub fn read_shared(owner: &Mutex<Self>, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        let lock = || owner.lock().map_err(|_| Error::WriterFenced);
        let mut v = lock()?;
        let Some(remote) = v.packed.as_ref().and_then(|p| p.remote.as_ref()) else {
            return v.read(offset, len);
        };
        if v.remote_busy.strong_count() != 0 {
            return v.read(offset, len);
        }
        let endpoint_unavailable = v.remote_unavailable.as_ref().is_some_and(|(endpoint, deadline)| {
            Instant::now() < *deadline && endpoint.as_ptr() == Arc::as_ptr(remote)
        });
        let missing = v.remote_missing.clone();
        let prefer_member = |copy: &PackedVolume, row: &PackedFrame| {
            endpoint_unavailable || missing.as_ref().is_some_and(|hint| {
                copy.remote.as_ref().is_some_and(|remote| hint.matches(copy, remote, row))
            })
        };
        let probe = match v.read_using(offset, len, prefer_member, |p, root, q, f| {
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
        let reply = probe.remote.fetch_frame(&probe.row);
        let mut v = lock()?;
        let mut bytes = match reply {
            Ok(RangeReply::Frame(bytes)) => Some(bytes),
            Ok(RangeReply::Unavailable) => {
                v.remote_unavailable = Some((
                    Arc::downgrade(&probe.remote),
                    Instant::now() + UNAVAILABLE_PREFERENCE,
                ));
                None
            }
            Ok(RangeReply::Missing) => {
                v.remote_missing = Some(MissingPack {
                    cut: Arc::downgrade(&probe.cut),
                    remote: Arc::downgrade(&probe.remote),
                    pack: probe.row.pack(),
                    until: Instant::now() + UNAVAILABLE_PREFERENCE,
                });
                None
            }
            Err(_) => None,
        };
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
