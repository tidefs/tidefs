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
// A hint cannot grant access or satisfy a read.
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
            && self.same(&copy.cut, remote, row.pack())
    }

    fn same(&self, cut: &Arc<Cut>, remote: &Arc<crate::S3Mirror>, pack: PackId) -> bool {
        self.cut.as_ptr() == Arc::as_ptr(cut)
            && self.remote.as_ptr() == Arc::as_ptr(remote)
            && self.pack == pack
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
        let order = |copy: &PackedVolume, root, row: &PackedFrame| {
            let known_missing = root == copy.cut.root && missing.iter().flatten().any(|hint| {
                copy.remote.as_ref().is_some_and(|remote| hint.matches(copy, remote, row))
            });
            if known_missing {
                PackReadOrder::MemberFirst
            } else if endpoint_unavailable {
                PackReadOrder::PackThenMember
            } else {
                PackReadOrder::PackThenMemberWithOffer
            }
        };
        let mut offer = None;
        let probe = match v.read_using(offset, len, order, |p, root, q, f, required| {
            if root == p.cut.root {
                if let (Some(row), Some(remote)) =
                    (p.matching_frame(q, f), &p.remote)
                {
                    let probe = || Probe {
                        cut: p.cut.clone(),
                        row: row.clone(),
                        remote: remote.clone(),
                    };
                    if required {
                        return Err(probe());
                    }
                    offer.get_or_insert_with(probe);
                }
            }
            Ok(None)
        })? {
            ControlFlow::Continue(bytes) => match offer {
                Some(probe) => probe,
                None => return Ok(bytes),
            },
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
                let pack = probe.row.pack();
                // Move a repeated 404 to the front without displacing its
                // neighbor. A new hint replaces only the older one.
                let slot = v.remote_missing.iter().position(|hint| {
                    hint.as_ref().is_some_and(|hint| hint.same(&probe.cut, &probe.remote, pack))
                }).unwrap_or(1);
                v.remote_missing[slot] = Some(MissingPack {
                    cut: Arc::downgrade(&probe.cut),
                    remote: Arc::downgrade(&probe.remote),
                    pack,
                    until: Instant::now() + UNAVAILABLE_PREFERENCE,
                });
                v.remote_missing.swap(0, slot);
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
