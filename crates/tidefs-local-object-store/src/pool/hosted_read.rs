// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use super::host_record::{Member, Observation, Pair, Placement, Record, RecordRead, Reference, View, busy, packed_pair, ranges, verify_pair};
use crate::pool::transactions::FileAssembly;
use crate::host_io::{HostIo, Image, Lane, Pending, ReadResultSpace, WideReadSpace, MAX_IMAGE};
use crate::store::{HostedPair, RawReadLease, RawReadSource};
use std::io;
use std::ops::Range;
use std::os::fd::BorrowedFd;

pub(super) struct MirrorMate {
    pub(super) raw: RawReadSource,
    guid: [u8; 16],
    accounting: Arc<crate::device::SingleReadAccounting>,
    reserved_through: u64,
    fence: Arc<RawMutationGate>,
    writable: bool,
}

impl Pool {
    pub(super) fn has_hosted_mirror_read_layout(&self) -> bool {
        let [left, right] = self.config.devices.as_slice() else { return false; };
        left.backing.is_byte_addressable_pool_member() && left.backing == right.backing
            && self.has_complete_raw_protection_mirror() && !self.mutation_requires_reopen()
            && self.persisted_label_epoch == Some(self.placement_epoch)
    }

    /// Capture the ordinary raw roster, not authority to recover a missing
    /// member or to read a replica under a different protection policy.
    pub fn hosted_member_source(&self) -> Result<Option<DetachedMemberSource>> {
        if self.expected_device_count == 1 {
            let [device] = self.devices.as_slice() else { return Ok(None); };
            if self.host_selector_busy() && !device.store().hosted_read_slots_available() { return Ok(None); }
            return Ok(self.detached_member_source()?.filter(DetachedMemberSource::supports_hosted_read));
        }
        if !self.has_hosted_mirror_read_layout() {
            return Ok(None);
        }
        let [Device::Single(left), Device::Single(right)] = self.devices.as_slice() else { return Ok(None); };
        let Some(raw) = left.store().hosted_mirror_read_source()? else { return Ok(None); };
        let Some(mate) = right.store().hosted_mirror_read_source()? else { return Ok(None); };
        Ok(Some(DetachedMemberSource {
            raw, device_guid: self.device_guids[0], placement_epoch: self.placement_epoch,
            accounting: left.read_accounting(),
            worker_budget: self.worker_budget.clone(),
            mirror: Some(MirrorMate {
                raw: mate, guid: self.device_guids[1], accounting: right.read_accounting(),
                reserved_through: self.reserved_placement_receipt_generation_through,
                fence: Arc::clone(&self.raw_store_mutation_allowed),
                writable: !self.read_only,
            }),
        }))
    }
}

// A second pair can corroborate the first on a replica OR contain a
// dependency on the same member. A dependency is never a second vote.
#[derive(Clone, Copy)]
enum Companion {
    None,
    Replica(Pair),
    Leaf(Pair),
}

/// The exact indexed births backing one immutable, verified result.
#[derive(Clone)]
pub struct HostedReadStamp {
    source: std::sync::Weak<DetachedMemberSource>,
    primary: Pair,
    companion: Companion,
}

/// Verified plain record in a sealed host image.
pub struct HostedMemberRecord {
    image: Image,
    payload: Range<usize>,
    checksum: IntegrityDigest64,
    stamp: HostedReadStamp,
    wide: Option<WideReadSpace>,
}

impl HostedMemberRecord {
    pub fn bytes(&self) -> &[u8] { &self.image[self.payload.clone()] }
    pub fn checksum(&self) -> IntegrityDigest64 { self.checksum }
    pub fn image_len(&self) -> usize { self.image.len() }
    pub fn stamp(&self) -> &HostedReadStamp { &self.stamp }

    /// A transfer hint only. bytes() still exposes just the verified
    /// parent until the owning reader binds the named dependency.
    pub fn leaf_hint(&self) -> Option<ObjectKey> {
        match self.stamp.companion {
            Companion::Leaf(pair) => Some(pair.0.key),
            _ => None,
        }
    }

    #[doc(hidden)]
    pub fn is_wide_return(&self) -> bool { self.wide.is_some() }

    /// Transfer custody from the import's returning-wide slot to already
    /// funded resident storage. The caller must retain the full byte and
    /// descriptor charges through every use and WINDOW of this record.
    #[doc(hidden)]
    pub fn release_wide_for_resident(&mut self) { self.wide = None; }

    /// Rejoin only through Pool::raw_protection_identity (or the typed
    /// prior-slot observation of a disjoint parked append). A stamp is
    /// evidence of the bytes read, not a claim that they are still live.
    pub fn observed_identity(&self) -> Option<RawProtectionIdentity> {
        let source = self.stamp.source.upgrade()?;
        let make = |member, (payload, receipt)| RawReceiptIdentity {
            member, topology: source.placement_epoch, payload, receipt,
        };
        let primary = make(source.device_guid, self.stamp.primary);
        // A combined read is not identity evidence for a later write.
        match (&source.mirror, self.stamp.companion) {
            (None, Companion::None) => Some(RawProtectionIdentity::Singleton(primary)),
            (Some(mate), Companion::Replica(pair)) => Some(RawProtectionIdentity::Mirror(Box::new([primary, make(mate.guid, pair)]))),
            _ => None,
        }
    }

    /// Existing immutable bytes are the input, never another physical read.
    /// A caller may only project the verified payload, not a record trailer,
    /// placement receipt or the other copy of a mirrored frame.
    pub fn window(&self, host: &HostIo, range: Range<usize>) -> io::Result<Option<Pending>> {
        if range.is_empty() || range.end > self.payload.len() || self.payload.end > self.image.len() {
            return Err(io::Error::other("window outside verified content"));
        }
        let start = self.payload.start.checked_add(range.start)
            .ok_or_else(|| io::Error::other("verified content window overflow"))?;
        let Some(offer) = host.reserve(Lane::Read)? else { return Ok(None); };
        offer.window_with_wide(&self.image, start, range.len(), self.wide.as_ref()).map(Some)
    }
}

struct Posted {
    stamp: HostedReadStamp,
    generation: Option<u64>,
}

impl Posted {
    fn binding<'a>(&self, source: &'a DetachedMemberSource) -> Result<Record<'a>> {
        let first = Member { raw: &source.raw, accounting: &source.accounting,
            pair: self.stamp.primary, selected: None };
        let (mate, leaf) = match (&source.mirror, self.stamp.companion) {
            (None, Companion::None) => (None, None),
            (None, Companion::Leaf(pair)) => (None, Some(pair)),
            (Some(mate), Companion::Replica(pair)) => (Some(Member {
                raw: &mate.raw, accounting: &mate.accounting, pair, selected: None,
            }), None),
            _ => return Err(invalid()),
        };
        Ok(Record { view: View::File(source), first, mate, leaf, placement: source.placement(self.generation) })
    }
}

/// Both raw generations are pinned until a mirrored observation settles.
pub struct HostedMemberRead {
    source: Arc<DetachedMemberSource>,
    reader: RecordRead<RawReadLease>,
    posted: Option<Posted>,
}

impl DetachedMemberSource {
    /// The issuing Pool's existing primitive lanes, not a new import or
    /// an independent worker allowance for a detached reader.
    pub fn hosted_worker_budget(&self) -> &crate::worker_budget::WorkerBudget {
        &self.worker_budget
    }

    fn supports_hosted_read(&self) -> bool {
        self.raw.hosted_file.is_some()
            && self.mirror.as_ref().is_none_or(|mate| mate.raw.hosted_file.is_some())
    }

    pub(super) fn hosted_fence_live(&self) -> bool {
        self.mirror.as_ref().is_none_or(|mate| !mate.fence.transition_requires_reopen()
            && (!mate.writable || mate.fence.allows_mutation()))
    }

    /// Admission only. An install can close this generation to new pins
    /// without moving either record in an outstanding transfer.
    pub fn hosted_generation_current(&self) -> bool {
        self.hosted_fence_live() && self.raw.generation_current()
            && self.mirror.as_ref().is_none_or(|mate| mate.raw.generation_current())
    }

    /// No new loan is obtained here. Validate the full birth evidence of
    /// the sealed result under the current member cut, not the admission cut.
    pub fn hosted_matches(&self, stamp: &HostedReadStamp) -> Result<bool> {
        if !std::ptr::eq(stamp.source.as_ptr(), self) { return Ok(false); }
        let other = match (&self.mirror, stamp.companion) {
            (None, Companion::None) => None,
            (None, Companion::Leaf(pair)) => Some((&self.raw, pair)),
            (Some(mate), Companion::Replica(pair)) => Some((&mate.raw, pair)),
            _ => return Ok(false),
        };
        let observed = super::host_record::observe((&self.raw, stamp.primary), other)?;
        if !self.hosted_fence_live() { return Ok(false); }
        match observed {
            Observation::Current => Ok(true),
            Observation::Changed | Observation::Excluded => Ok(false),
            Observation::Pending => Err(busy()),
        }
    }

    pub fn pin_hosted(self: &Arc<Self>) -> Option<HostedMemberRead> {
        if !self.supports_hosted_read() || !self.hosted_generation_current() { return None; }
        let lease = self.raw.pin_shared()?;
        let mate_lease = match &self.mirror {
            Some(mate) => Some(mate.raw.pin_shared()?),
            None => None,
        };
        Some(HostedMemberRead { source: Arc::clone(self), reader: RecordRead::new(lease, mate_lease), posted: None })
    }
}

fn invalid() -> StoreError {
    StoreError::InvalidOptions { reason: "hosted read does not match its exact raw placement" }
}

impl HostedMemberRead {
    pub fn post(&mut self, host: &HostIo, key: ObjectKey, expected: Option<(u64, u64)>)
        -> Result<HostedMemberPost>
    {
        self.post_bound(host, Lane::Read, key, expected, false, None, None)
    }

    /// A seal can require its old manifest and boundary chunks. Only its
    /// charged assembly selects WRITE and the paying import. The frame,
    /// receipt and mirror checks are the same as for application reads.
    pub fn post_predecessor(&mut self, assembly: &FileAssembly, key: ObjectKey,
        chunk: Option<(u64, u64)>) -> Result<HostedMemberPost>
    {
        if chunk.is_some_and(|(generation, len)| generation == 0 || len == 0) { return Err(invalid()); }
        self.post_bound(assembly.host(), Lane::Write, key, chunk, chunk.is_some(), None, None)
    }

    /// READ replies already hold a normal return slot. Opt in to the extra
    /// bounded wide debit; other hosted borrowers keep their original cap.
    pub fn post_read_result(&mut self, host: &HostIo, key: ObjectKey,
        expected: Option<(u64, u64)>, chunk: bool, result: &ReadResultSpace,
    ) -> Result<HostedMemberPost> {
        if chunk && expected.is_none_or(|(generation, len)| generation == 0 || len == 0) {
            return Err(invalid());
        }
        self.post_bound(host, Lane::Read, key, expected, chunk, Some(result), None)
    }

    /// If both exact pairs fit the existing short READ, fetch together.
    /// A miss still posts the original parent; no new protocol or port.
    pub fn post_parent(&mut self, host: &HostIo, parent: ObjectKey, parent_len: u64,
        leaf: ObjectKey, leaf_len: u64, result: &ReadResultSpace,
    ) -> Result<HostedMemberPost> {
        self.post_bound(host, Lane::Read, parent, None, false, Some(result), Some((parent_len, leaf, leaf_len)))
    }

    fn post_bound(&mut self, host: &HostIo, lane: Lane, key: ObjectKey, expected: Option<(u64, u64)>,
        chunk: bool, result: Option<&ReadResultSpace>, hint: Option<(u64, ObjectKey, u64)>)
        -> Result<HostedMemberPost>
    {
        if self.posted.is_some() { return Err(invalid()); }
        if key == Pool::canonical_root_key() || crate::is_pool_placement_scan_internal_key(key)
            || crate::is_strict_pool_authority_key(key)
        {
            return Ok(HostedMemberPost::Unsupported);
        }
        let copy = placement_receipt_object_key(key);
        let source = &self.source;
        let hint = hint.filter(|&(_, leaf, len)| {
            source.mirror.is_none() && leaf != key && leaf != Pool::canonical_root_key()
                && !crate::is_pool_placement_scan_internal_key(leaf) && !crate::is_strict_pool_authority_key(leaf)
                && (1..=MAX_IMAGE as u64).contains(&len)
        });
        let (observed, child) = source.raw.hosted_pairs((key, copy),
            hint.map(|(_, leaf, _)| (leaf, placement_receipt_object_key(leaf))))?;
        let primary = match observed {
            HostedPair::Current(pair) => pair,
            // A held cut or a pending local witness cannot qualify this
            // request yet, nor authorize a guarded read of the same view.
            HostedPair::Pending | HostedPair::Excluded => return Ok(HostedMemberPost::Busy),
            HostedPair::Absent => {
                if !source.hosted_generation_current() { return Ok(HostedMemberPost::Busy); }
                return if expected.is_some() || source.mirror.is_some() { Err(invalid()) } else { Ok(HostedMemberPost::Unsupported) };
            }
        };
        if chunk && expected.is_some_and(|(_, len)| primary.0.payload_len == 0 || primary.0.payload_len > len) {
            return Err(invalid());
        }
        if !chunk && expected.is_some_and(|(_, len)| primary.0.payload_len != len) {
            return Ok(HostedMemberPost::Unsupported);
        }
        let companion = if let Some(mate) = &source.mirror {
            match mate.raw.hosted_pair(key, copy)? {
                HostedPair::Current(pair) => Companion::Replica(pair),
                HostedPair::Pending | HostedPair::Excluded => return Ok(HostedMemberPost::Busy),
                HostedPair::Absent => return Err(invalid()),
            }
        } else if let (Some((size, _, len)), Some(HostedPair::Current(pair))) = (hint, child) {
            if primary.0.payload_len == size && pair.0.payload_len == len { Companion::Leaf(pair) }
            else { Companion::None }
        } else { Companion::None };
        let stamp = HostedReadStamp { source: Arc::downgrade(source), primary, companion };
        let mut posted = Posted { stamp, generation: expected.map(|(generation, _)| generation) };
        let mut record = posted.binding(source)?;
        let status = self.reader.post(host, lane, &mut record, result)?;
        if matches!(status, HostedMemberPost::Posted) {
            if record.leaf.is_none() && record.mate.is_none() { posted.stamp.companion = Companion::None; }
            self.posted = Some(posted);
        }
        Ok(status)
    }

    pub fn readiness(&self) -> Option<BorrowedFd<'_>> { self.reader.readiness() }

    pub fn drain_returned(&mut self) -> Result<bool> {
        if !self.reader.drain()? { return Ok(false); }
        self.posted.take();
        Ok(true)
    }

    pub fn collect(&mut self) -> Result<Option<HostedMemberRecord>> {
        self.collect_paid(&mut None)
    }

    /// Keep a contended witness parked. A changed file view instead
    /// requires the filesystem to reconsider the original request.
    pub fn collect_paid(&mut self, slot: &mut Option<ReadResultSpace>) -> Result<Option<HostedMemberRecord>> {
        let posted = self.posted.as_ref().ok_or_else(invalid)?;
        let Some(record) = self.reader.collect(&posted.binding(&self.source)?, slot)?
            else { return Ok(None); };
        let stamp = self.posted.take().ok_or_else(invalid)?.stamp;
        record.charge.release(slot);
        Ok(Some(HostedMemberRecord { image: record.checked.image, payload: record.checked.payload,
            checksum: record.checked.checksum, stamp, wide: record.wide }))
    }

    /// The caller derived the key, expected generation and length from
    /// the authenticated parent. The second pair was not otherwise usable.
    /// Preserve both stamps and the full image for every subsequent view.
    pub fn select_leaf(&self, record: &mut HostedMemberRecord, key: ObjectKey,
        (generation, len): (u64, u64),
    ) -> Result<()> {
        if !self.source.hosted_matches(&record.stamp)? { return Err(busy()); }
        self.select_returned_leaf(record, key, (generation, len))
    }

    /// Check the sealed companion's bytes against its authenticated parent.
    /// A caller with a later adoption cut must check the unchanged stamp
    /// there; this pure operation does not sample the current index again.
    pub fn select_returned_leaf(&self, record: &mut HostedMemberRecord, key: ObjectKey,
        (generation, len): (u64, u64),
    ) -> Result<()> {
        if !std::ptr::eq(record.stamp.source.as_ptr(), self.source.as_ref()) { return Err(invalid()); }
        let Companion::Leaf(pair) = record.stamp.companion else { return Err(invalid()); };
        if key != pair.0.key || generation == 0 || len != pair.0.payload_len { return Err(invalid()); }
        let (payload, checksum) = self.source.accounting.observe((|| {
            let frames = ranges(self.reader.lease(), pair, MAX_IMAGE)?.ok_or_else(invalid)?;
            let (_, size) = packed_pair(pair, frames).ok_or_else(invalid)?;
            let first = record.image.len().checked_sub(size).ok_or_else(invalid)?;
            let (bytes, wire, checksum) = verify_pair(&self.reader.lease().frame_bounds(), pair, frames[0].1, &record.image[first..], None)?;
            self.source.placement(Some(generation)).check(key, bytes, wire)?;
            let offset = bytes.as_ptr() as usize - record.image.as_ptr() as usize;
            Ok((offset..offset + bytes.len(), checksum))
        })())?;
        record.payload = payload;
        record.checksum = checksum;
        Ok(())
    }

}

impl DetachedMemberSource {
    fn placement(&self, generation: Option<u64>) -> Placement {
        Placement {
            epoch: self.placement_epoch,
            member: self.device_guid,
            mirror: self.mirror.as_ref().map(|mate| (mate.guid, mate.reserved_through)),
            reference: Reference::File(generation),
        }
    }
}
