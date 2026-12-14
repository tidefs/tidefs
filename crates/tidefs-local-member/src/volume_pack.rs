// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A data-only auxiliary copy, not a second catalog or a root recovery path.
use super::*;
use crate::{FrameRef, PackDirectory, PackTarget, PackedFrame, FRAME_BYTES};
use std::{
    ops::Bound::{Excluded, Unbounded},
    sync::Arc,
};

#[path = "volume_remote.rs"]
mod remote;

// Charge conservatively for a source placement, accepted receipt row,
// installed row, and another installed row while replacing the map.
// This is logical row accounting, not an allocator or process RSS limit.
pub(crate) struct MapBudget {
    rows: usize,
    #[cfg(target_os = "linux")]
    _lease: tidefs_cache_core::PeerReadReservation,
}

impl MapBudget {
    pub(crate) fn for_volume(volume: &AttachedVolume) -> Option<Arc<Self>> {
        #[cfg(target_os = "linux")]
        {
            use tidefs_cache_core::PeerReadReservation;
            let pool = volume.owner.member.reader().identity.pool;
            let lease = PeerReadReservation::on_host(pool, volume.id.0);
            let status = lease.status();
            eprintln!("auxiliary pack map RAM: {status}");
            let rows = match status {
                "reserved" => PeerReadReservation::RESIDENT_BYTES / 1024,
                "not_configured" => usize::MAX,
                _ => return None,
            };
            Some(Arc::new(Self { rows, _lease: lease }))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = volume;
            Some(Arc::new(Self { rows: usize::MAX }))
        }
    }
}

struct Cut {
    owner: NonZeroU64,
    root: RootStamp,
    id: DatasetId,
    pool: [u8; 16],
    capacity: u64,
    _map_budget: Option<Arc<MapBudget>>,
}
impl Cut {
    fn check(&self, v: &AttachedVolume) -> Result<(), Error> {
        let same = self.owner == v.owner.member.incarnation();
        let exact = self.root == v.pack_current_root()?;
        if !include!("pack_cut.in") {
            return Err(Error::StalePackCopy);
        }
        Ok(())
    }
}
pub struct VolumePackPlan {
    rows: Vec<(u64, FramePlacement)>,
    done: Vec<PackedFrame>,
    cut: Arc<Cut>,
    mirror_cursor: usize,
    destination: Arc<PackDirectory>,
    reuse_attempted: Option<usize>,
}
/// A batch owns verified bytes, not a pool descriptor. It can be sealed away
/// from the foreground owner; its receipt still cannot install itself.
pub struct PackBatch {
    cut: Arc<Cut>,
    start: usize,
    frames: Vec<(FrameRef, [u8; FRAME_BYTES])>,
    destination: Arc<PackDirectory>,
    target: PackTarget,
}
#[derive(Clone)]
pub struct PackReceipt {
    cut: Arc<Cut>,
    start: usize,
    places: Vec<PackedFrame>,
}
// A retry binds to the installed cut, not to an inode or a member descriptor.
#[derive(Clone)]
pub(crate) struct PackMirrorCut(Arc<Cut>);
impl PackMirrorCut {
    pub(crate) fn installed<'a>(&self, v: &'a AttachedVolume) -> Result<Option<&'a PackedVolume>, Error> {
        Ok(match v.packed.as_ref() {
            Some(p) if Arc::ptr_eq(&self.0, &p.cut) && self.0.root == v.pack_current_root()? => Some(p),
            _ => None,
        })
    }
}

fn whole_pack<'a>(
    first: &PackedFrame, rows: impl Iterator<Item = &'a PackedFrame>,
) -> Result<Vec<PackedFrame>, Error> {
    if first.slot() != 0 {
        return Err(Error::InvalidPack);
    }
    let width = first.pack_frames();
    let places: Vec<_> = rows.take(width).enumerate()
        .take_while(|(i, p)| first.adjacent_at(p, *i as u32))
        .map(|(_, p)| p.clone()).collect();
    if places.len() != width {
        return Err(Error::InvalidPack);
    }
    Ok(places)
}

pub(crate) struct PackReuse(PackReceipt);

pub(crate) enum InstalledPrefix {
    None,
    WithNewPacks,
    OnlyInstalled,
}
impl PackReuse {
    pub(crate) fn frames(&self) -> usize {
        self.0.frames()
    }
    pub(crate) fn verify(self, store: &PackDirectory) -> Result<PackReceipt, Error> {
        store.verify_complete(&self.0.places)?;
        Ok(self.0)
    }
}
impl PackReceipt {
    pub(crate) fn frames(&self) -> usize {
        self.places.len()
    }
    pub(crate) fn mirror(
        &self,
        dir: &PackDirectory,
        remote: &crate::S3Mirror,
        check: &dyn Fn() -> Result<(), Error>,
    ) -> Result<u64, Error> {
        dir.mirror(remote, &self.places, check)
    }
}
impl PackBatch {
    pub(crate) fn len(&self) -> usize {
        self.frames.len()
    }
    pub fn seal(self) -> Result<PackReceipt, Error> {
        let places = self
            .destination
            .seal(self.cut.pool, &self.frames, self.target)?;
        Ok(PackReceipt {
            cut: self.cut,
            start: self.start,
            places,
        })
    }
}
/// The trusted in-memory map stays bound to its capture. Retaining this view
/// pins no member slot: old bytes are read only from immutable pack objects.
#[derive(Clone)]
pub struct PackedVolume {
    remote: Option<Arc<crate::S3Mirror>>,
    rows: BTreeMap<u64, PackedFrame>,
    cut: Arc<Cut>,
    store: Arc<PackDirectory>,
    complete: bool,
    removed_on_refusal: Option<RootStamp>,
}
/// Owns the exact immutable candidate whose pins passed the charge check.
pub(crate) struct ChargeCheckedPlacement(PackedVolume);

impl PackedVolume {
    pub(crate) fn check_charges(
        self, check_running: impl Fn() -> Result<(), Error>,
    ) -> Result<ChargeCheckedPlacement, Error> {
        check_running()?;
        #[cfg(target_os = "linux")]
        self.store.check_placement_charges(self.rows.values(), check_running)?;
        Ok(ChargeCheckedPlacement(self))
    }

    pub(super) fn reader(&self) -> crate::pack::PackRead<'_> {
        self.store.reader()
    }
    pub(super) fn matching_frame(&self, ord: u64, expected: &FrameRef) -> Option<&PackedFrame> {
        self.rows.get(&ord).filter(|p| &p.frame == expected)
    }

    pub(super) fn with_frame<'a, T>(
        &'a self,
        reader: &mut crate::pack::PackRead<'a>,
        ord: u64,
        p: &'a PackedFrame,
        chunks: &BTreeMap<u64, FramePlacement>,
        end: u64,
        consume: impl FnOnce(&[u8]) -> T,
    ) -> Result<T, Error> {
        let width = || {
            // Match each future row to the authenticated live map. Gaps,
            // changed frames and pack boundaries end the span.
            let last = (end - 1) / CHUNK;
            if last - ord < 2 {
                return 1;
            }
            let mut width = 1;
            let limit = last.min(ord + u64::from(crate::pack::PACK_READ_SPAN) - 1);
            for ((live_ord, live), (copy_ord, next)) in chunks
                .range(ord + 1..=limit)
                .zip(self.rows.range(ord + 1..=limit))
            {
                if *live_ord != ord + u64::from(width)
                    || live_ord != copy_ord
                    || live.frame != next.frame
                    || !p.adjacent_at(next, width)
                {
                    break;
                }
                width += 1;
            }
            width
        };
        reader.with_frame(p, width, consume)
    }
    pub(crate) fn mirror_cut(&self) -> PackMirrorCut {
        PackMirrorCut(self.cut.clone())
    }
    pub(crate) fn first_pack_start(&self) -> Option<u64> {
        self.rows.first_key_value().map(|(&first, _)| first)
    }
    pub(crate) fn next_pack_start(&self, first: u64, width: usize) -> Option<u64> {
        self.rows.range(first..).nth(width).map(|(&next, _)| next)
    }
    pub(crate) fn retry_width(&self, first: u64) -> Result<usize, Error> {
        self.rows.get(&first).filter(|p| p.slot() == 0)
            .map(PackedFrame::pack_frames).ok_or(Error::InvalidPack)
    }
    pub(crate) fn retry_receipt(&self, first: u64) -> Result<PackReceipt, Error> {
        let head = self.rows.get(&first).ok_or(Error::InvalidPack)?;
        let places = whole_pack(head, self.rows.range(first..).map(|(_, p)| p))?;
        Ok(PackReceipt { cut: self.cut.clone(), start: 0, places })
    }
    pub(crate) fn set_read_mirror(&mut self, mirror: Option<Arc<crate::S3Mirror>>) {
        self.remote = mirror;
    }
    pub fn stamp(&self) -> RootStamp {
        self.cut.root
    }
    pub fn capacity(&self) -> u64 {
        self.cut.capacity
    }
    pub fn placements(&self) -> impl ExactSizeIterator<Item = (u64, PackedFrame)> + '_ {
        self.rows.iter().map(|(q, p)| (*q, p.clone()))
    }
    pub fn read(&self, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        let mut reader = self.reader();
        read_data(self.capacity(), offset, len, |q, piece, out| {
            let Some(p) = self.rows.get(&q) else {
                return Ok(false);
            };
            reader.with_frame(p, || 1, |bytes| append_piece(out, bytes, piece))?
        })
    }
}
impl AttachedVolume {
    pub(crate) fn pack_current_root(&self) -> Result<RootStamp, Error> {
        self.owner.member.require_writer()?;
        self.owner
            .member
            .head
            .map(|(stamp, _)| stamp)
            .ok_or(Error::NoPublishedRoot)
    }
    /// Publish an auxiliary placement only inside this owner. The root and
    /// sole durable recovery path remain local. Every read rechecks its row.
    pub fn install_pack_copy(&mut self, copy: PackedVolume) -> Result<(), Error> {
        copy.cut.check(self)?;
        self.install_charge_checked_pack(copy.check_charges(|| Ok(()))?)
    }

    pub(crate) fn install_charge_checked_pack(
        &mut self, checked: ChargeCheckedPlacement,
    ) -> Result<(), Error> {
        let ChargeCheckedPlacement(copy) = checked;
        copy.cut.check(self)?;
        if !copy.complete && self.packed.is_some() {
            return Err(Error::StalePackCopy);
        }
        #[cfg(target_os = "linux")]
        copy.store.check_directory_quota()?;
        self.packed = Some(copy);
        Ok(())
    }
    pub(crate) fn take_pack_copy(&mut self, store: &Arc<PackDirectory>) -> Option<PackedVolume> {
        if self.packed.as_ref().is_some_and(|p| Arc::ptr_eq(store, &p.store)) {
            self.packed.take()
        } else {
            None
        }
    }
    pub(crate) fn take_stale_pack_after_capacity_refusal(
        &mut self,
        store: &Arc<PackDirectory>,
    ) -> Result<Option<PackedVolume>, Error> {
        let current = self.pack_current_root()?;
        if self.packed.as_ref().is_some_and(|p| {
            p.cut.root == current || p.removed_on_refusal == Some(current)
        }) {
            return Ok(None);
        }
        Ok(self.take_pack_copy(store))
    }
    pub fn packed_root(&self) -> Option<RootStamp> {
        self.packed.as_ref().filter(|copy| copy.complete).map(PackedVolume::stamp)
    }
    pub fn mapped_pack_frames(&self) -> usize {
        self.packed.as_ref().map_or(0, |p| p.rows.len())
    }
    pub fn pack_read_counts(&self) -> (u64, u64) {
        self.pack_reads
    }
    /// Capture the reachable effective data rows, never the entire sparse
    /// address space. The volume and private-map leaf profiles bound row count.
    pub fn plan_pack_copy(&self, destination: Arc<PackDirectory>) -> Result<VolumePackPlan, Error> {
        self.plan_pack_copy_with_budget(destination, None)?.ok_or(Error::ProfileLimit)
    }

    pub(crate) fn plan_pack_copy_with_budget(
        &self, destination: Arc<PackDirectory>, budget: Option<Arc<MapBudget>>,
    ) -> Result<Option<VolumePackPlan>, Error> {
        // Only the confirmed head of this still-unfenced writer can supply
        // a cut. A copy does not sync, walk or publish the member on a tick.
        let root = self.pack_current_root()?;
        let v = mount_selection::volume(&self.owner.catalog, self.id)?;
        if let Some(budget) = &budget {
            if v.chunks.len() > budget.rows {
                eprintln!("auxiliary pack map RAM: {} rows exceed {}", v.chunks.len(), budget.rows);
                return Ok(None);
            }
        }
        let rows = v.chunks.iter().map(|(q, p)| (*q, *p)).collect();
        let cut = Arc::new(Cut {
            owner: self.owner.member.incarnation(),
            root,
            id: self.id,
            pool: self.owner.member.reader().identity.pool,
            capacity: self.capacity,
            _map_budget: budget,
        });
        Ok(Some(VolumePackPlan {
            cut,
            rows,
            done: vec![],
            mirror_cursor: 0,
            destination,
            reuse_attempted: None,
        }))
    }
}
impl VolumePackPlan {
    pub(crate) fn stamp(&self) -> RootStamp {
        self.cut.root
    }

    fn reuse_source<'a>(&self, v: &'a AttachedVolume) -> Option<&'a PackedVolume> {
        v.packed.as_ref().filter(|old| {
            Arc::ptr_eq(&old.store, &self.destination)
                && old.cut.owner == self.cut.owner
                && old.cut.pool == self.cut.pool
                && old.cut.id == self.cut.id
        })
    }

    /// Keep matching rows after an insertion before or between them. A
    /// refusal while rebuilding an installed row (including a damaged pack)
    /// is not growth. The caller has checked this plan's current cut.
    pub(crate) fn refusal_only_adds_rows(&self, v: &AttachedVolume, count: usize) -> bool {
        let Some(old) = self.reuse_source(v) else {
            return false;
        };
        let start = self.done.len();
        let failed = &self.rows[start..start + count];
        let (Some((first, _)), Some((last, _))) = (failed.first(), failed.last()) else {
            return false;
        };
        if old.rows.is_empty() || old.rows.range(first..=last).next().is_some() {
            return false;
        }
        let mut current = self.rows.iter();
        old.rows.iter().all(|(ordinal, prior)| {
            current.find(|(q, _)| q >= ordinal)
                .is_some_and(|(q, place)| q == ordinal && place.frame == prior.frame)
        })
    }

    /// Keep a verified installed prefix when a new range cannot be cached.
    /// Each row must have been accepted against this plan's exact cut and
    /// refer to the same pinned pack slot, not just the same frame hash.
    pub(crate) fn installed_prefix(&self, v: &AttachedVolume) -> Result<InstalledPrefix, Error> {
        if self.cut.root != v.pack_current_root()? {
            return Ok(InstalledPrefix::None);
        }
        let Some(old) = self.reuse_source(v) else {
            return Ok(InstalledPrefix::None);
        };
        let count = old.rows.len();
        let matches = count != 0 && count <= self.done.len() && count < self.rows.len()
            && old.rows.iter().zip(self.rows.iter().zip(&self.done)).all(
                |((old_ord, old_place), ((ord, _), accepted))| {
                    old_ord == ord && old_place.adjacent_at(accepted, 0)
                },
            );
        Ok(if !matches {
            InstalledPrefix::None
        } else if count == self.done.len() {
            InstalledPrefix::OnlyInstalled
        } else {
            InstalledPrefix::WithNewPacks
        })
    }

    /// Withdraw one obsolete pack after a capacity refusal on this exact
    /// batch. The remaining rows still name the old cut, and readers must
    /// match them against the live map. Only retirement can free space.
    pub(crate) fn withdraw_failed_pack(
        &self,
        v: &mut AttachedVolume,
        count: usize,
    ) -> Result<Option<Vec<PackedFrame>>, Error> {
        let current = v.pack_current_root()?;
        if current != self.cut.root || v.packed_root() == Some(current) {
            return Ok(None);
        }
        let Some(old) = self.reuse_source(v) else {
            return Ok(None);
        };
        let start = self.done.len();
        let failed = &self.rows[start..start + count];
        let changed = failed.iter().find_map(|(q, p)| {
            old.rows.get_key_value(q).filter(|(_, row)| row.frame != p.frame)
        });
        let (ords, wholly_removed) = match changed {
            Some((&ord, row)) => (Self::pack_ordinals(old, ord, row), false),
            None => (self.neighboring_removed_pack(old, failed), true),
        };
        let Some(ords) = ords else {
            return Ok(None);
        };
        let old = v.packed.as_mut().expect("held pack map");
        if wholly_removed {
            // Unlink need not release allocation. A second refusal at this
            // cut cannot turn the selective removal into blanket eviction.
            old.removed_on_refusal = Some(current);
        }
        Ok(Some(ords.into_iter()
            .map(|q| old.rows.remove(&q).expect("checked pack row"))
            .collect()))
    }

    fn neighboring_removed_pack(&self, old: &PackedVolume, failed: &[(u64, FramePlacement)]) -> Option<Vec<u64>> {
        // A removed row cannot occur in the new batch. Check at most one
        // old pack on each side rather than scanning the map under the owner
        // lock. Only a wholly absent pack qualifies on this path.
        let first = failed.first()?.0;
        let last = failed.last()?.0;
        [old.rows.range(..first).next_back(), old.rows.range((Excluded(last), Unbounded)).next()]
            .into_iter().flatten().find_map(|(&ord, row)| {
                Self::pack_ordinals(old, ord, row).filter(|ords| {
                    ords.iter().all(|q| self.rows.binary_search_by_key(q, |entry| entry.0).is_err())
                })
            })
    }

    fn pack_ordinals(old: &PackedVolume, ord: u64, row: &PackedFrame) -> Option<Vec<u64>> {
        let (&first_ord, first) = old.rows.range(..=ord).rev().nth(row.slot() as usize)?;
        if first.slot() != 0 || !first.adjacent_at(row, row.slot()) {
            return None;
        }
        // A pack's rows are consecutive in this map even across holes.
        // Validate the entire run before removing any of its references.
        let width = first.pack_frames();
        let ords: Vec<_> = old.rows
            .range(first_ord..)
            .take(width)
            .enumerate()
            .take_while(|(i, (_, r))| first.adjacent_at(r, *i as u32))
            .map(|(_, (&q, _))| q)
            .collect();
        (ords.len() == width).then_some(ords)
    }

    // A row match only identifies a candidate, not an accepted receipt.
    fn reusable_width(&self, old: &PackedVolume, start: usize, limit: usize) -> Option<usize> {
        let (q, p) = self.rows.get(start)?;
        let first = old.rows.get(q).filter(|r| r.slot() == 0 && r.frame == p.frame)?;
        let count = first.pack_frames();
        if count == 0 || count > limit.min(self.rows.len() - start) {
            return None;
        }
        self.rows[start..start + count].iter().enumerate().all(|(i, (q, p))| {
            old.rows.get(q).is_some_and(|r| r.frame == p.frame && first.adjacent_at(r, i as u32))
        }).then_some(count)
    }

    pub(crate) fn local_stage_limit(&self, v: &AttachedVolume, target: PackTarget, limit: usize) -> usize {
        let start = self.done.len();
        let bound = limit.min(target.frames());
        let count = bound.min(self.rows.len() - start);
        let Some(old) = self.reuse_source(v) else {
            return count;
        };
        // Never skip the current row, even if its own reuse check failed.
        // Leave the later candidate to be verified when it becomes current.
        (1..count).find(|&at| self.reusable_width(old, start + at, bound).is_some()).unwrap_or(count)
    }

    // Capture only pinned receipts from the same owner and store. The worker
    // checks the complete on-disk object outside the owner lock before accept.
    pub(crate) fn offer_reuse(
        &mut self,
        v: &AttachedVolume,
        target: PackTarget,
        limit: usize,
    ) -> Result<Option<PackReuse>, Error> {
        self.cut.check(v)?;
        let Some(old) = self.reuse_source(v) else {
            return Ok(None);
        };
        let start = self.done.len();
        if self.reuse_attempted == Some(start) {
            return Ok(None);
        }
        let Some(count) = self.reusable_width(old, start, target.frames().min(limit)) else {
            return Ok(None);
        };
        let places = self.rows[start..start + count].iter().map(|(q, _)| old.rows[q].clone()).collect();
        self.reuse_attempted = Some(start);
        Ok(Some(PackReuse(PackReceipt {
            cut: self.cut.clone(),
            start,
            places,
        })))
    }

    /// At most one target pack, or fewer frames when the caller's budget is
    /// smaller. A zero budget makes no progress. The previous map is an input
    /// for repacking only: a row must still match the live manifest exactly.
    pub fn stage(
        &self,
        v: &mut AttachedVolume,
        target: PackTarget,
        limit: usize,
        previous: Option<&PackedVolume>,
    ) -> Result<Option<PackBatch>, Error> {
        self.cut.check(v)?;
        let start = self.done.len();
        let count = (self.rows.len() - start).min(target.frames()).min(limit);
        if count == 0 {
            return Ok(None);
        }
        let mut frames = Vec::with_capacity(count);
        for (q, p) in &self.rows[start..start + count] {
            let old = previous
                .filter(|c| c.cut.pool == self.cut.pool && c.cut.id == self.cut.id)
                .and_then(|c| {
                    c.rows
                        .get(q)
                        .filter(|old| old.frame == p.frame)
                        .map(|old| (c, old))
                });
            let raw = if let Some((c, old)) = old {
                c.store.read_raw(old)?
            } else {
                v.owner
                    .member
                    .reader()
                    .read_raw_frame(p)
                    .inspect_err(|_| v.owner.member.fence())?
            };
            frames.push((p.frame, raw));
        }
        Ok(Some(PackBatch {
            cut: self.cut.clone(),
            start,
            frames,
            destination: self.destination.clone(),
            target,
        }))
    }
    pub fn accept(&mut self, v: &AttachedVolume, receipt: PackReceipt) -> Result<(), Error> {
        self.cut.check(v)?;
        if !Arc::ptr_eq(&self.cut, &receipt.cut) || receipt.start != self.done.len() {
            return Err(Error::StalePackCopy);
        }
        // Linked and verified bytes are not permission to change placement.
        #[cfg(target_os = "linux")]
        self.destination.check_receipt_quota(&receipt.places)?;
        self.done.extend(receipt.places);
        Ok(())
    }
    /// Only a complete local view may issue an initial mirror upload. Return
    /// one whole pack pinned by this plan, never the entire queue of packs.
    pub(crate) fn next_mirror(&self, v: &AttachedVolume) -> Result<Option<PackReceipt>, Error> {
        self.cut.check(v)?;
        if self.done.len() != self.rows.len() {
            return Err(Error::InvalidPack);
        }
        let remaining = &self.done[self.mirror_cursor..];
        let Some(first) = remaining.first() else {
            return Ok(None);
        };
        let places = whole_pack(first, remaining.iter())?;
        Ok(Some(PackReceipt {
            cut: self.cut.clone(),
            start: self.mirror_cursor,
            places,
        }))
    }

    pub(crate) fn accept_mirror_attempt(
        &mut self, v: &AttachedVolume, receipt: &PackReceipt,
    ) -> Result<(), Error> {
        self.cut.check(v)?;
        if !Arc::ptr_eq(&self.cut, &receipt.cut) || receipt.start != self.mirror_cursor {
            return Err(Error::StalePackCopy);
        }
        self.mirror_cursor += receipt.frames();
        Ok(())
    }

    /// Only a cold owner can publish this partial copy. Every row has
    /// already passed `accept`; the refused batch is not part of `done`.
    pub(crate) fn first_prefix(&self, v: &AttachedVolume) -> Result<Option<PackedVolume>, Error> {
        self.cut.check(v)?;
        if v.packed.is_some() || self.done.is_empty() || self.done.len() >= self.rows.len() {
            return Ok(None);
        }
        Ok(Some(PackedVolume {
            remote: None,
            cut: self.cut.clone(),
            rows: self.rows.iter().map(|(q, _)| *q).zip(self.done.iter().cloned()).collect(),
            store: self.destination.clone(),
            complete: false,
            removed_on_refusal: None,
        }))
    }

    pub fn finish(self, v: &AttachedVolume) -> Result<PackedVolume, Error> {
        self.cut.check(v)?;
        if self.done.len() != self.rows.len() {
            return Err(Error::InvalidPack);
        }
        Ok(PackedVolume {
            remote: None,
            cut: self.cut,
            rows: self
                .rows
                .into_iter()
                .map(|(q, _)| q)
                .zip(self.done)
                .collect(),
            store: self.destination,
            complete: true,
            removed_on_refusal: None,
        })
    }
}
