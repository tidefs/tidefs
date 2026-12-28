// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use super::host_record::{CheckedImage, Checking, Expectation, Pair, Placement, Reference, Verification, Verified,
    terminal_read_error, verify_pair};
use crate::pool::transactions::FileAssembly;
use crate::host_io::{Completion, HostIo, Image, Lane, Pending, ReadResultSpace, WideReadSpace, MAX_IMAGE, MAX_WIDE_READ_IMAGE};
use crate::store::{io_error, HostedPair, RawReadLease, RawReadSource};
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

/// Selection outcome before any member I/O was issued.
pub enum HostedMemberPost {
    Posted,
    Busy,
    Unsupported,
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
    key: ObjectKey,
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
    /// adjacent receipt or the other copy of a mirrored frame.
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

type Ranges = [(u64, usize); 2];

enum Return {
    Reading(Pending),
    Checking(Checking),
    Rejoin(Verified),
}

struct Posted {
    stage: Return,
    stamp: HostedReadStamp,
    payload_frame_len: usize,
    generation: Option<u64>,
    mate_offer: Option<Ranges>,
    // Present only when the mate is the current transfer. Preserve the exact
    // first image across the second host turn, not an independently read copy.
    primary: Option<CheckedImage>,
    wide: Option<WideReadSpace>,
}

/// Both raw generations are pinned until a mirrored observation settles.
pub struct HostedMemberRead {
    source: Arc<DetachedMemberSource>,
    lease: RawReadLease,
    mate_lease: Option<RawReadLease>,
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

    pub fn hosted_generation_current(&self) -> bool {
        self.raw.generation_current() && self.mirror.as_ref().is_none_or(|mate| {
            !mate.fence.transition_requires_reopen()
                && (!mate.writable || mate.fence.allows_mutation())
                && mate.raw.generation_current()
        })
    }

    /// Validate both indexed copies for a cached sealed image. Such an image
    /// cannot touch member storage and does not have to retain a physical pin.
    pub fn hosted_matches(&self, stamp: &HostedReadStamp) -> Result<bool> {
        if !std::ptr::eq(stamp.source.as_ptr(), self) || !self.hosted_generation_current() {
            return Ok(false);
        }
        let matches_pair = |source: &RawReadSource, key, pair| {
            match source.hosted_pair(key, placement_receipt_object_key(key))? {
                HostedPair::Current(observed) => Ok(Some(observed == pair)),
                HostedPair::Absent | HostedPair::Excluded => Ok(Some(false)),
                HostedPair::Pending => Ok::<_, StoreError>(None),
            }
        };
        let primary = matches_pair(&self.raw, stamp.key, stamp.primary)?;
        if primary == Some(false) { return Ok(false); }
        let other = match (&self.mirror, stamp.companion) {
            (None, Companion::None) => Some(true),
            (None, Companion::Leaf(pair)) => matches_pair(&self.raw, pair.0.key, pair)?,
            (Some(mate), Companion::Replica(pair)) => matches_pair(&mate.raw, stamp.key, pair)?,
            _ => Some(false),
        };
        if other == Some(false) || !self.hosted_generation_current() { return Ok(false); }
        if primary.is_none() || other.is_none() { return Err(busy()); }
        Ok(true)
    }

    pub fn pin_hosted(self: &Arc<Self>) -> Option<HostedMemberRead> {
        if !self.supports_hosted_read() || !self.hosted_generation_current() { return None; }
        let lease = self.raw.pin_shared()?;
        let mate_lease = match &self.mirror {
            Some(mate) => Some(mate.raw.pin_shared()?),
            None => None,
        };
        Some(HostedMemberRead { source: Arc::clone(self), lease, mate_lease, posted: None })
    }
}

fn invalid() -> StoreError {
    StoreError::InvalidOptions { reason: "hosted read does not match its exact raw placement" }
}

fn busy() -> StoreError {
    io_error("recheck or resume hosted read", Path::new("host READ lane"), io::ErrorKind::WouldBlock.into())
}

fn hosted_file<'a>(raw: &'a RawReadSource, host: &HostIo) -> Result<&'a std::fs::File> {
    raw.hosted_file.as_ref().ok_or_else(invalid)?.loan(host)
}

fn transfer(host: &HostIo, lane: Lane, file: &std::fs::File, ranges: Ranges,
    wide: Option<&WideReadSpace>, mate: Option<Ranges>) -> Result<Option<Pending>>
{
    let path = Path::new("host READ lane");
    let Some(offer) = host.reserve(lane).map_err(|error| io_error("reserve hosted read", path, error))?
    else { return Ok(None); };
    match offer.read_framed(file, ranges, wide, mate) {
        Ok(pending) => Ok(Some(pending)),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(io_error("submit hosted read", path, error)),
    }
}

fn ranges(lease: &RawReadLease, (payload, copy): Pair, limit: usize) -> Result<Option<Ranges>> {
    if copy.payload_len > 4096 { return Ok(None); }
    let body = lease.hosted_range(payload).ok_or_else(invalid)?;
    let authority = lease.hosted_range(copy).ok_or_else(invalid)?;
    Ok((body.1.saturating_add(authority.1) <= limit).then_some([body, authority]))
}

fn wide(ranges: Ranges) -> bool {
    ranges[0].1.saturating_add(ranges[1].1) > MAX_IMAGE
}

/// The two physical spans must cover exactly four complete frames. In
/// particular never bridge a gap containing bytes from another object.
fn packed_pair(pair: Pair, frames: Ranges) -> Option<(u64, usize)> {
    let [body, receipt] = frames;
    if body.0.checked_add(body.1 as u64)? != receipt.0
        || pair.0.sequence.checked_add(1)? != pair.1.sequence
    {
        return None;
    }
    Some((body.0, body.1.checked_add(receipt.1)?))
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

    fn adjacent(&self, parent: Pair, frames: Ranges, key: ObjectKey, len: u64)
        -> Result<Option<(Pair, Ranges)>>
    {
        if key == parent.0.key || key == Pool::canonical_root_key() || crate::is_pool_placement_scan_internal_key(key)
            || crate::is_strict_pool_authority_key(key) || len == 0 || len > MAX_IMAGE as u64
        { return Ok(None); }
        let Some(head) = packed_pair(parent, frames) else { return Ok(None); };
        let Some(pair) = self.source.raw.try_hosted_pair(key, placement_receipt_object_key(key))? else { return Ok(None); };
        if pair.0.payload_len != len || pair.1.sequence.checked_add(1) != Some(parent.0.sequence) {
            return Ok(None);
        }
        let Some(ranges) = ranges(&self.lease, pair, MAX_IMAGE)? else { return Ok(None); };
        let Some(leaf) = packed_pair(pair, ranges) else { return Ok(None); };
        if leaf.0.checked_add(leaf.1 as u64) != Some(head.0) || leaf.1.saturating_add(head.1) > MAX_IMAGE {
            return Ok(None);
        }
        Ok(Some((pair, [head, leaf])))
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
        let primary = match source.raw.hosted_pair(key, copy)? {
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
        let limit = if result.is_some() { MAX_WIDE_READ_IMAGE } else { MAX_IMAGE };
        let Some(primary_ranges) = ranges(&self.lease, primary, limit)? else { return Ok(HostedMemberPost::Unsupported); };
        let (mate, mate_ranges) = if let Some(mate) = &source.mirror {
            let pair = match mate.raw.hosted_pair(key, copy)? {
                HostedPair::Current(pair) => pair,
                HostedPair::Pending | HostedPair::Excluded => return Ok(HostedMemberPost::Busy),
                HostedPair::Absent => return Err(invalid()),
            };
            // Qualify both exact import loans before submitting the first
            // leg. The retained mate rechecks its loan at the actual send.
            hosted_file(&mate.raw, host)?;
            if pair.0.payload_len != primary.0.payload_len { return Err(invalid()); }
            let lease = self.mate_lease.as_ref().ok_or_else(invalid)?;
            let Some(ranges) = ranges(lease, pair, limit)? else { return Ok(HostedMemberPost::Unsupported); };
            (Some(pair), Some(ranges))
        } else {
            (None, None)
        };
        let mut companion = mate.map_or(Companion::None, Companion::Replica);
        let mut transfer_ranges = primary_ranges;
        if let Some((_, leaf, len)) = hint.filter(|(size, _, _)| mate.is_none() && primary.0.payload_len == *size) {
            if let Some((pair, joined)) = self.adjacent(primary, primary_ranges, leaf, len)? {
                companion = Companion::Leaf(pair);
                transfer_ranges = joined;
            }
        }
        let stamp = HostedReadStamp { source: Arc::downgrade(source), key, primary, companion };
        if !source.hosted_matches(&stamp)? { return Ok(HostedMemberPost::Busy); }
        let debit = if wide(primary_ranges) || mate_ranges.is_some_and(wide) {
            let Some(debit) = result.and_then(|result| host.reserve_wide_read(result)) else { return Ok(HostedMemberPost::Busy); };
            Some(debit)
        } else { None };
        let file = hosted_file(&source.raw, host)?;
        let Some(pending) = transfer(host, lane, file, transfer_ranges, debit.as_ref(), mate_ranges)? else { return Ok(HostedMemberPost::Busy); };
        self.posted = Some(Posted { stage: Return::Reading(pending), stamp, payload_frame_len: primary_ranges[0].1,
            generation: expected.map(|(generation, _)| generation),
            mate_offer: mate_ranges, primary: None, wide: debit });
        Ok(HostedMemberPost::Posted)
    }

    pub fn readiness(&self) -> Option<BorrowedFd<'_>> {
        match &self.posted.as_ref()?.stage {
            Return::Reading(io) => Some(io.readiness()),
            Return::Checking(task) => Some(task.readiness()),
            Return::Rejoin(_) => None,
        }
    }

    /// Only the actual member loan can need a physical fence. A verifier
    /// still owns the original charged image but has no member access.
    pub fn drain_returned(&mut self) -> Result<bool> {
        let posted = self.posted.as_mut().ok_or_else(invalid)?;
        let Return::Reading(pending) = &mut posted.stage else {
            self.posted.take();
            return Ok(true);
        };
        let result = match pending.poll() {
            Ok(Some(Completion::Read(image))) => { drop(image); Ok(true) }
            Ok(None) => Ok(false),
            Ok(Some(_)) => Err(invalid()),
            Err(error) => Err(io_error("drain hosted read", Path::new("host READ lane"), error)),
        };
        if pending.terminal() { self.posted.take(); }
        result
    }

    /// Drive one member or verification completion. Re-sample readiness
    /// after every pending return. Only the owner can issue a mirror leg.
    pub fn collect(&mut self) -> Result<Option<HostedMemberRecord>> {
        self.collect_paid(&mut None)
    }

    /// Transfer the existing result debit into the verifier and recover
    /// it with the same checked image. Transient index contention parks
    /// the result without issuing another read or checking it twice.
    pub fn collect_paid(&mut self, slot: &mut Option<ReadResultSpace>) -> Result<Option<HostedMemberRecord>> {
        let posted = self.posted.as_mut().ok_or_else(invalid)?;
        let replica = matches!(posted.stamp.companion, Companion::Replica(_)) && posted.mate_offer.is_none();
        let accounting = if replica {
            &self.source.mirror.as_ref().ok_or_else(invalid)?.accounting
        } else { &self.source.accounting };
        match &mut posted.stage {
            Return::Reading(pending) => {
                let image = match pending.poll() {
                    Ok(None) => return Ok(None),
                    Ok(Some(Completion::Read(image))) => image,
                    Ok(Some(_)) => return Err(invalid()),
                    Err(error) => return Err(io_error("collect hosted read", Path::new("host READ lane"), terminal_read_error(error))),
                };
                let mut posted = self.posted.take().expect("collected hosted read");
                let Return::Reading(pending) = posted.stage else { unreachable!() };
                let (lease, pair, expected) = if let Some(primary) = posted.primary.take() {
                    let Companion::Replica(pair) = posted.stamp.companion else { return Err(invalid()); };
                    (self.mate_lease.as_ref().ok_or_else(invalid)?, pair, Expectation::Replica(primary))
                } else {
                    (&self.lease, posted.stamp.primary, Expectation::Parent {
                        placement: self.placement(posted.generation),
                        with_leaf: matches!(posted.stamp.companion, Companion::Leaf(_)),
                    })
                };
                let charge = pending.returned(posted.mate_offer.is_some(), slot)
                    .map_err(|error| io_error("fund terminal file read", Path::new("host READ lane"), error))?;
                let verified = Verification::start(lease, pair, (image, posted.payload_frame_len, charge), None, expected);
                posted.stage = match verified {
                    Ok(Verification::Pending(task)) => {
                        posted.stage = Return::Checking(task);
                        self.posted = Some(posted);
                        return Ok(None);
                    }
                    Ok(Verification::Ready(result)) => Return::Rejoin(accounting.observe(Ok(result))?),
                    Err(error) => return accounting.observe(Err(error)),
                };
                self.posted = Some(posted);
            }
            Return::Checking(task) => {
                let result = match task.poll() {
                    Ok(None) => return Ok(None),
                    result => result.and_then(|value| value.ok_or_else(invalid)),
                };
                posted.stage = Return::Rejoin(accounting.observe(result)?);
            }
            Return::Rejoin(_) => {}
        }
        let posted = self.posted.as_ref().ok_or_else(invalid)?;
        match self.source.hosted_matches(&posted.stamp) {
            Err(StoreError::Io { source, .. }) if source.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(error),
            Ok(false) => return Err(busy()),
            Ok(true) => {}
        }
        let Posted { stage, stamp, generation, mate_offer, wide, .. } = self.posted.take().ok_or_else(invalid)?;
        let Return::Rejoin((checked, charge)) = stage else { return Err(invalid()); };
        if charge.issuing_host().lost() { return Err(invalid()); }
        if let Some(ranges) = mate_offer {
            let mate = self.source.mirror.as_ref().ok_or_else(invalid)?;
            let member = hosted_file(&mate.raw, charge.issuing_host())?;
            let pending = charge.into_mate().ok_or_else(invalid)?.read_framed_mate(member, ranges, wide.as_ref())
                .map_err(|error| io_error("submit mirror mate", Path::new("host READ lane"), error))?;
            self.posted = Some(Posted { stage: Return::Reading(pending), stamp, payload_frame_len: ranges[0].1,
                generation, mate_offer: None, primary: Some(checked), wide });
            return Ok(None);
        }
        charge.release(slot);
        Ok(Some(HostedMemberRecord { image: checked.image, payload: checked.payload,
            checksum: checked.checksum, stamp, wide }))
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
            let frames = ranges(&self.lease, pair, MAX_IMAGE)?.ok_or_else(invalid)?;
            let (_, size) = packed_pair(pair, frames).ok_or_else(invalid)?;
            let first = record.image.len().checked_sub(size).ok_or_else(invalid)?;
            let (bytes, wire, checksum) = verify_pair(&self.lease.frame_bounds(), pair, frames[0].1, &record.image[first..], None)?;
            self.placement(Some(generation)).check(key, bytes, wire)?;
            let offset = bytes.as_ptr() as usize - record.image.as_ptr() as usize;
            Ok((offset..offset + bytes.len(), checksum))
        })())?;
        record.payload = payload;
        record.checksum = checksum;
        Ok(())
    }

    fn placement(&self, generation: Option<u64>) -> Placement {
        Placement {
            epoch: self.source.placement_epoch,
            member: self.source.device_guid,
            mirror: self.source.mirror.as_ref().map(|mate| (mate.guid, mate.reserved_through)),
            reference: Reference::File(generation),
        }
    }
}

impl Drop for HostedMemberRead {
    fn drop(&mut self) {
        let Some(posted) = &self.posted else { return; };
        let Return::Reading(pending) = &posted.stage else { return; };
        if pending.terminal() { return; }
        // Pending fences the import. Keep only the member actually lent to
        // that unresolved host operation pinned; its peer never received it.
        let lease = if posted.primary.is_some() {
            self.mate_lease.as_mut().expect("posted mate owns a pin")
        } else { &mut self.lease };
        lease.abandon_hosted_pin();
    }
}
