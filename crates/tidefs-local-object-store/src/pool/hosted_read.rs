// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::host_io::{Completion, FileAssembly, HostIo, Image, Lane, Pending, ReadResultSpace, WideReadSpace, MAX_IMAGE, MAX_WIDE_READ_IMAGE};
use crate::store::{io_error, RawReadLease, RawReadSource};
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

type Pair = (ObjectLocation, ObjectLocation);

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

struct Posted {
    pending: Pending,
    stamp: HostedReadStamp,
    payload_frame_len: usize,
    generation: Option<u64>,
    mate_offer: Option<Ranges>,
    // Present only when the mate is the current transfer. Preserve the exact
    // first image across the second host turn, not an independently read copy.
    primary: Option<CheckedImage>,
    wide: Option<WideReadSpace>,
}

struct CheckedImage {
    image: Image,
    payload: Range<usize>,
    receipt: Range<usize>,
    checksum: IntegrityDigest64,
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
        let copy = placement_receipt_object_key(stamp.key);
        if self.raw.try_hosted_pair(stamp.key, copy)? != Some(stamp.primary) {
            return Ok(false);
        }
        let matched = match (&self.mirror, stamp.companion) {
            (None, Companion::None) => true,
            (None, Companion::Leaf(pair)) => {
                let key = pair.0.key;
                self.raw.try_hosted_pair(key, placement_receipt_object_key(key))? == Some(pair)
            }
            (Some(mate), Companion::Replica(pair)) => mate.raw.try_hosted_pair(stamp.key, copy)? == Some(pair),
            _ => false,
        };
        Ok(matched && self.hosted_generation_current())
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

fn transfer(host: &HostIo, lane: Lane, raw: &RawReadSource, ranges: Ranges, wide: Option<&WideReadSpace>) -> Result<Option<Pending>> {
    let file = raw.hosted_file.as_ref().ok_or_else(invalid)?;
    let path = Path::new("host READ lane");
    let Some(offer) = host.reserve(lane).map_err(|error| io_error("reserve hosted read", path, error))?
    else { return Ok(None); };
    match offer.read_framed(file, ranges, wide) {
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

fn verify_pair<'a>(lease: &RawReadLease, pair: Pair, n: usize, frames: &'a [u8])
    -> Result<(&'a [u8], &'a [u8], IntegrityDigest64)>
{
    let (body_frame, copy_frame) = frames.split_at_checked(n).ok_or_else(invalid)?;
    let (wire, _) = lease.verify_hosted_frame(pair.1, copy_frame)?;
    let (payload, checksum) = lease.verify_hosted_frame(pair.0, body_frame)?;
    Ok((payload, wire, checksum))
}

fn check_frames(lease: &RawReadLease, pair: Pair, n: usize, image: Image, with_leaf: bool) -> Result<CheckedImage> {
    let bytes = if with_leaf {
        let (_, receipt) = lease.hosted_range(pair.1).ok_or_else(invalid)?;
        image.get(..n.checked_add(receipt).ok_or_else(invalid)?).ok_or_else(invalid)?
    } else { &image[..] };
    let (payload, wire, checksum) = verify_pair(lease, pair, n, bytes)?;
    let base = image.as_ptr() as usize;
    let relative = |bytes: &[u8]| {
        let start = bytes.as_ptr() as usize - base;
        start..start + bytes.len()
    };
    let receipt = relative(wire);
    let payload = relative(payload);
    Ok(CheckedImage { image, payload, receipt, checksum })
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
        let Some(primary) = source.raw.try_hosted_pair(key, copy)? else {
            // A manifest names an exact ordinary object. A mirror registration
            // is never authority to infer a missing frame from the other member.
            if !source.hosted_generation_current() { return Ok(HostedMemberPost::Busy); }
            return if chunk || source.mirror.is_some() { Err(invalid()) } else { Ok(HostedMemberPost::Unsupported) };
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
            let pair = mate.raw.try_hosted_pair(key, copy)?.ok_or_else(invalid)?;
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
        let Some(pending) = transfer(host, lane, &source.raw, transfer_ranges, debit.as_ref())? else { return Ok(HostedMemberPost::Busy); };
        self.posted = Some(Posted { pending, stamp, payload_frame_len: primary_ranges[0].1,
            generation: expected.map(|(generation, _)| generation),
            mate_offer: mate_ranges, primary: None, wide: debit });
        Ok(HostedMemberPost::Posted)
    }

    pub fn readiness(&self) -> BorrowedFd<'_> {
        self.posted.as_ref().expect("hosted read is not posted").pending.readiness()
    }

    /// Poll only the transfer already lent to the provider. A matching
    /// terminal returns custody even on error. Never publish a record or
    /// offer a mirror mate here; leave unknown custody for Drop to fence.
    pub fn drain_returned(&mut self) -> Result<bool> {
        let posted = self.posted.as_mut().ok_or_else(invalid)?;
        let result = match posted.pending.poll() {
            Ok(Some(Completion::Read(image))) => { drop(image); Ok(true) }
            Ok(None) => Ok(false),
            Ok(Some(_)) => Err(invalid()),
            Err(error) => Err(io_error("drain hosted read", Path::new("host READ lane"), error)),
        };
        if posted.pending.terminal() { self.posted.take(); }
        result
    }

    /// Poll the exact physical transfer; a mirror can move to a new host
    /// port and return pending again. Callers must resample its readiness.
    pub fn collect(&mut self) -> Result<Option<HostedMemberRecord>> {
        let posted = self.posted.as_mut().ok_or_else(invalid)?;
        let image = match posted.pending.poll() {
            Ok(None) => return Ok(None),
            Ok(Some(Completion::Read(image))) => image,
            Ok(Some(_)) => return Err(invalid()),
            Err(error) => return Err(io_error("collect hosted read", Path::new("host READ lane"), error)),
        };
        let Posted { pending, stamp, payload_frame_len, generation, mate_offer, primary, wide } =
            self.posted.take().expect("collected hosted read");
        // Only a successful primary can issue a second leg. Keep both
        // member leases and the original port until that decision.
        if !self.source.hosted_matches(&stamp)? { return Err(busy()); }
        let checked = if let Some(primary) = primary {
            let mate = self.source.mirror.as_ref().ok_or_else(invalid)?;
            mate.accounting.observe((|| {
                let Companion::Replica(pair) = stamp.companion else { return Err(invalid()); };
                let other = check_frames(self.mate_lease.as_ref().ok_or_else(invalid)?,
                    pair, payload_frame_len, image, false)?;
                if other.image[other.receipt] != primary.image[primary.receipt.clone()]
                    || other.image[other.payload] != primary.image[primary.payload.clone()]
                {
                    return Err(invalid());
                }
                Ok(primary)
            })())?
        } else {
            let checked = self.source.accounting.observe((|| {
                let checked = check_frames(&self.lease, stamp.primary, payload_frame_len, image,
                    matches!(stamp.companion, Companion::Leaf(_)))?;
                self.verify_payload(stamp.key, generation, &checked.image[checked.payload.clone()],
                    &checked.image[checked.receipt.clone()])?;
                Ok(checked)
            })())?;
            if let Some(ranges) = mate_offer {
                let mate = self.source.mirror.as_ref().ok_or_else(invalid)?;
                let member = mate.raw.hosted_file.as_ref().ok_or_else(invalid)?;
                let pending = pending.read_framed_mate(member, ranges, wide.as_ref())
                    .map_err(|error| io_error("submit mirror mate", Path::new("host READ lane"), error))?;
                self.posted = Some(Posted { pending, stamp, payload_frame_len: ranges[0].1,
                    generation, mate_offer: None, primary: Some(checked), wide });
                return Ok(None);
            }
            checked
        };
        if !self.source.hosted_matches(&stamp)? { return Err(busy()); }
        Ok(Some(HostedMemberRecord { image: checked.image, payload: checked.payload,
            checksum: checked.checksum, stamp, wide }))
    }

    /// The caller derived the key, expected generation and length from
    /// the authenticated parent. The second pair was not otherwise usable.
    /// Preserve both stamps and the full image for every subsequent view.
    pub fn select_leaf(&self, record: &mut HostedMemberRecord, key: ObjectKey,
        (generation, len): (u64, u64),
    ) -> Result<()> {
        let Companion::Leaf(pair) = record.stamp.companion else { return Err(invalid()); };
        if key != pair.0.key || generation == 0 || len != pair.0.payload_len { return Err(invalid()); }
        if !self.source.hosted_matches(&record.stamp)? { return Err(busy()); }
        let (payload, checksum) = self.source.accounting.observe((|| {
            let frames = ranges(&self.lease, pair, MAX_IMAGE)?.ok_or_else(invalid)?;
            let (_, size) = packed_pair(pair, frames).ok_or_else(invalid)?;
            let first = record.image.len().checked_sub(size).ok_or_else(invalid)?;
            let (bytes, wire, checksum) = verify_pair(&self.lease, pair, frames[0].1, &record.image[first..])?;
            self.verify_payload(key, Some(generation), bytes, wire)?;
            let offset = bytes.as_ptr() as usize - record.image.as_ptr() as usize;
            Ok((offset..offset + bytes.len(), checksum))
        })())?;
        record.payload = payload;
        record.checksum = checksum;
        Ok(())
    }

    fn verify_payload(&self, key: ObjectKey, generation: Option<u64>, bytes: &[u8], wire: &[u8]) -> Result<()> {
        let receipt = decode_strict_receipt(wire, key)?;
        self.verify_roster(&receipt, generation)?;
        verify_detached_payload(bytes, &receipt)
    }

    fn verify_roster(&self, receipt: &PlacementReceipt, generation: Option<u64>) -> Result<()> {
        if receipt.epoch != self.source.placement_epoch
            || generation.is_some_and(|expected| expected != receipt.generation)
        {
            return Err(invalid());
        }
        let names = |slot, guid| receipt.targets.iter().any(|target| {
            target.device_index == slot && target.device_guid == guid
        });
        let matches = if let Some(mate) = &self.source.mirror {
            receipt.policy == (PoolRedundancyPolicy::Replicated { copies: 2 })
                && receipt.generation <= mate.reserved_through
                && names(0, self.source.device_guid) && names(1, mate.guid)
        } else {
            receipt.policy == (PoolRedundancyPolicy::Replicated { copies: 1 })
                && receipt.targets.first().is_some_and(|target| target.device_guid == self.source.device_guid)
        };
        if !matches { return Err(invalid()); }
        Ok(())
    }
}

impl Drop for HostedMemberRead {
    fn drop(&mut self) {
        let Some(posted) = &self.posted else { return; };
        if posted.pending.terminal() { return; }
        // Pending fences the import. Keep only the member actually lent to
        // that unresolved host operation pinned; its peer never received it.
        let lease = if posted.primary.is_some() {
            self.mate_lease.as_mut().expect("posted mate owns a pin")
        } else { &mut self.lease };
        lease.abandon_hosted_pin();
    }
}
