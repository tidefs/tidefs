// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Physical proof shared by the posted filesystem and volume readers. A
//! checked frame is not itself evidence that a semantic view is current.
use super::*;
use crate::host_io::{Completion, HostIo, Image, Lane, Pending, ReadResultSpace, ReturnedRead,
    WideReadSpace, MAX_IMAGE, MAX_WIDE_READ_IMAGE};
use crate::device::SingleReadAccounting;
use crate::store::{FrameBounds, HostedPair, LeasedRawRecord, RawReadLease, RawReadSource, io_error};
use crate::worker_budget::{ComputeOutcome, Computation};
use std::borrow::BorrowMut;
use std::io;
use std::ops::Range;
use std::os::fd::BorrowedFd;
use std::time::Instant;

pub(super) type Pair = (ObjectLocation, ObjectLocation);
pub(super) type Selected<'a> = (&'a LeasedRawRecord, &'a LeasedRawRecord);

fn invalid() -> StoreError {
    StoreError::InvalidOptions { reason: "hosted read differs from its member or selected placement" }
}

/// A matching worker status is not a request to repeat lane admission.
/// Keep deadline causes and other I/O details intact.
fn terminal_read_error(error: std::io::Error) -> std::io::Error {
    if error.kind() == std::io::ErrorKind::WouldBlock { std::io::Error::other(error) } else { error }
}

/// The two callers know different facts about what their parent selected.
/// Both require the exact roster, receipt generation bounds and payload.
#[derive(Clone, Copy)]
pub(super) enum Reference {
    File(Option<u64>),
    Volume([u8; 32]),
}

#[derive(Clone, Copy)]
pub(super) struct Placement {
    pub(super) epoch: u64,
    pub(super) member: [u8; 16],
    pub(super) mirror: Option<([u8; 16], u64)>,
    pub(super) reference: Reference,
}

impl Placement {
    pub(super) fn check(&self, key: ObjectKey, bytes: &[u8], wire: &[u8]) -> Result<()> {
        let receipt = decode_strict_receipt(wire, key)?;
        let selected = match &self.reference {
            Reference::File(generation) => generation.is_none_or(|g| g == receipt.generation),
            Reference::Volume(expected) => *expected == receipt.payload_digest,
        };
        // Strict decoding checks copy count, distinct members, canonical
        // shard roles and the stored digest of each replicated target.
        let names = |slot, guid| receipt.targets.iter().any(|target| {
            target.device_index == slot && target.device_guid == guid
        });
        let matched = match self.mirror {
            Some((other, ceiling)) => {
                receipt.policy == (PoolRedundancyPolicy::Replicated { copies: 2 })
                    && receipt.generation <= ceiling && names(0, self.member) && names(1, other)
            }
            None => receipt.policy == (PoolRedundancyPolicy::Replicated { copies: 1 })
                && receipt.targets.first().is_some_and(|target| target.device_guid == self.member),
        };
        if receipt.epoch != self.epoch || !matched || !selected { return Err(invalid()); }
        verify_detached_payload(bytes, &receipt)
    }
}

/// The wire never leaves its charged image. A selected object checksum
/// belongs to the exact leased record, not another observation of its key.
pub(super) fn verify_pair<'a>(
    lease: &FrameBounds, pair: Pair, n: usize, frames: &'a [u8], selected: Option<Selected<'_>>,
) -> Result<(&'a [u8], &'a [u8], IntegrityDigest64)> {
    if pair.1.key != placement_receipt_object_key(pair.0.key) || pair.0.sequence >= pair.1.sequence {
        return Err(invalid());
    }
    let (body_frame, copy_frame) = frames.split_at_checked(n).ok_or_else(invalid)?;
    let (wire, _) = lease.verify_hosted_frame(pair.1, copy_frame, selected.map(|s| s.1))?;
    let (payload, checksum) = lease.verify_hosted_frame(pair.0, body_frame, selected.map(|s| s.0))?;
    Ok((payload, wire, checksum))
}

pub(super) struct CheckedImage {
    pub(super) image: Image,
    pub(super) payload: Range<usize>,
    receipt: Range<usize>,
    pub(super) checksum: IntegrityDigest64,
}

impl CheckedImage {
    pub(super) fn frames(
        lease: &FrameBounds, pair: Pair, n: usize, image: Image, with_leaf: bool,
        selected: Option<Selected<'_>>,
    ) -> Result<Self> {
        let bytes = if with_leaf {
            let (_, receipt) = lease.hosted_range(pair.1).ok_or_else(invalid)?;
            image.get(..n.checked_add(receipt).ok_or_else(invalid)?).ok_or_else(invalid)?
        } else { &image[..] };
        let (payload, wire, checksum) = verify_pair(lease, pair, n, bytes, selected)?;
        let base = image.as_ptr() as usize;
        let relative = |bytes: &[u8]| {
            let start = bytes.as_ptr() as usize - base;
            start..start + bytes.len()
        };
        let receipt = relative(wire);
        let payload = relative(payload);
        Ok(Self { image, payload, receipt, checksum })
    }

    pub(super) fn bytes(&self) -> &[u8] { &self.image[self.payload.clone()] }
    fn wire(&self) -> &[u8] { &self.image[self.receipt.clone()] }

    pub(super) fn verify(&self, key: ObjectKey, placement: Placement) -> Result<()> {
        placement.check(key, self.bytes(), self.wire())
    }

    pub(super) fn corroborate(&self, mate: &Self) -> Result<()> {
        if self.wire() != mate.wire() || self.bytes() != mate.bytes() { return Err(invalid()); }
        Ok(())
    }
}

/// A second member only corroborates the exact primary already verified
/// against its parent. A neighbouring leaf is never a mirror vote.
enum Expectation {
    Parent { placement: Placement, with_leaf: bool },
    Replica(CheckedImage),
}

type Verified = (CheckedImage, ReturnedRead);

/// The posting has reached a terminal read reply. Store the charged
/// return with the image, including while its receiver is cancelled.
struct Checking(Computation<Result<Verified>>);

impl Checking {
    pub(super) fn readiness(&self) -> BorrowedFd<'_> { self.0.readiness() }

    fn poll(&mut self) -> Result<Option<Verified>> {
        self.0.poll().map_err(|error| io_error("collect frame verification", Path::new("host verification"), error))?
            .transpose()
    }
}

enum Verification {
    Ready(Verified),
    Pending(Checking),
}

impl Verification {
    fn start(lease: &RawReadLease, pair: Pair, input: (Image, usize, ReturnedRead),
        selected: Option<Selected<'_>>, expect: Expectation) -> Result<Self>
    {
        let (image, boundary, mut charge) = input;
        let budget = charge.issuing_host().execution_budget().clone();
        let bounds = lease.frame_bounds();
        let selected = selected.map(|(body, receipt)| (*body, *receipt));
        let bytes = image.len();
        let seat = charge.take_verification();
        let work = move || {
            let with_leaf = matches!(&expect, Expectation::Parent { with_leaf: true, .. });
            let checked = CheckedImage::frames(&bounds, pair, boundary, image, with_leaf,
                selected.as_ref().map(|(body, receipt)| (body, receipt)))?;
            let verified = match expect {
                Expectation::Parent { placement, .. } => {
                    checked.verify(pair.0.key, placement)?;
                    checked
                }
                Expectation::Replica(primary) => {
                    primary.corroborate(&checked)?;
                    primary
                }
            };
            Ok((verified, charge))
        };
        // A terminal image is never sent back to ingress for admission.
        match budget.verify_return(seat, bytes, work)
            .map_err(|error| io_error("join frame verification", Path::new("host verification"), error))? {
            ComputeOutcome::Pending(job) => Ok(Self::Pending(Checking(job))),
            ComputeOutcome::Inline(result) => result.map(Self::Ready),
        }
    }
}

/// A temporarily unavailable index is not evidence that the underlying
/// pair changed. Check *both* locations against the same source, and an
/// optional second dependency even when the first is contended.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Observation { Current, Pending, Changed, Excluded }

pub(super) fn observe(first: (&RawReadSource, Pair), other: Option<(&RawReadSource, Pair)>) -> Result<Observation> {
    use Observation::*;
    fn compare(observed: HostedPair, expected: Pair) -> Observation {
        match observed {
            HostedPair::Current(pair) if pair == expected => Current,
            HostedPair::Pending => Pending,
            HostedPair::Excluded => Excluded,
            HostedPair::Absent | HostedPair::Current(_) => Changed,
        }
    }
    if !first.0.generation_current() || other.is_some_and(|(raw, _)| !raw.generation_current()) {
        return Ok(Changed);
    }
    let keys = |pair: Pair| (pair.0.key, placement_receipt_object_key(pair.0.key));
    let together = other.filter(|(raw, _)| std::ptr::eq(first.0, *raw));
    let (observed, next) = first.0.hosted_pairs(keys(first.1), together.map(|(_, pair)| keys(pair)))?;
    let a = compare(observed, first.1);
    if matches!(a, Changed | Excluded) { return Ok(a); }
    let Some((raw, pair)) = other else { return Ok(a); };
    let b = if together.is_some() {
        if a == Pending { return Ok(Pending); }
        compare(next.ok_or_else(invalid)?, pair)
    } else {
        let (key, receipt) = keys(pair);
        let b = compare(raw.hosted_pair(key, receipt)?, pair);
        if !first.0.generation_current() { return Ok(Changed); }
        b
    };
    Ok(if b == Current { a } else { b })
}

/// The carrier supplies semantic evidence, not a second media driver. A
/// volume also binds the exact allocated slots when it has observed them.
pub(super) struct Member<'a> {
    pub raw: &'a RawReadSource,
    pub accounting: &'a SingleReadAccounting,
    pub pair: Pair,
    pub selected: Option<Selected<'a>>,
}

impl Member<'_> {
    fn loan(&self, host: &HostIo) -> Result<&std::fs::File> {
        self.raw.hosted_file.as_ref().ok_or_else(invalid)?.loan(host)
    }
}

/// The semantic binding decides how to report lost evidence. The
/// physical observation, including the second member, is not optional.
#[derive(Clone, Copy)]
pub(super) enum View<'a> {
    File(&'a DetachedMemberSource),
    Volume(Instant),
}

pub(super) fn excluded_edge() -> StoreError {
    StoreError::InvalidOptions { reason: "selected volume edge is excluded by the current append" }
}

pub(super) fn busy() -> StoreError {
    lane_error("recheck or resume hosted read", io::ErrorKind::WouldBlock.into())
}

pub(super) struct Record<'a> {
    pub view: View<'a>,
    pub first: Member<'a>,
    pub mate: Option<Member<'a>>,
    pub placement: Placement,
    /// A separately selected child can share the input, never a vote.
    pub leaf: Option<Pair>,
}

impl Record<'_> {
    fn current(&self, posted: bool) -> Result<bool> {
        let other = self.mate.as_ref().map(|member| (member.raw, member.pair))
            .or_else(|| self.leaf.map(|pair| (self.first.raw, pair)));
        let observed = observe((self.first.raw, self.first.pair), other)?;
        match self.view {
            View::File(source) => {
                if source.hosted_generation_current() {
                    match observed {
                        Observation::Current => return Ok(true),
                        Observation::Pending => return Ok(false),
                        Observation::Changed | Observation::Excluded => (),
                    }
                }
                if posted { Err(busy()) } else { Ok(false) }
            }
            View::Volume(_) => match observed {
                Observation::Current => Ok(true),
                Observation::Pending => Ok(false),
                Observation::Excluded => Err(excluded_edge()),
                Observation::Changed => Err(invalid()),
            },
        }
    }

    fn unexpired(&self) -> Result<()> {
        if matches!(self.view, View::Volume(end) if Instant::now() >= end) {
            return Err(lane_error("host read deadline", io::ErrorKind::TimedOut.into()));
        }
        Ok(())
    }
}

pub(super) type Ranges = [(u64, usize); 2];

pub(super) fn ranges(lease: &RawReadLease, (payload, copy): Pair, limit: usize) -> Result<Option<Ranges>> {
    if copy.payload_len > 4096 { return Ok(None); }
    let body = lease.hosted_range(payload).ok_or_else(invalid)?;
    let authority = lease.hosted_range(copy).ok_or_else(invalid)?;
    Ok((body.1.saturating_add(authority.1) <= limit).then_some([body, authority]))
}

/// A joined request must contain exactly four frames, no intervening bytes.
pub(super) fn packed_pair(pair: Pair, frames: Ranges) -> Option<(u64, usize)> {
    let [body, receipt] = frames;
    if body.0.checked_add(body.1 as u64)? != receipt.0
        || pair.0.sequence.checked_add(1)? != pair.1.sequence { return None; }
    Some((body.0, body.1.checked_add(receipt.1)?))
}

/// Each pair must be self-contained. They may occur in either order,
/// with arbitrary unrelated records between them. No gap is transferred.
fn joined_ranges(lease: &RawReadLease, parent: Pair, frames: Ranges, leaf: Pair) -> Result<Option<Ranges>> {
    let Some(a) = packed_pair(parent, frames) else { return Ok(None); };
    let Some(b) = ranges(lease, leaf, MAX_IMAGE)?.and_then(|frames| packed_pair(leaf, frames))
        else { return Ok(None); };
    if a.1.saturating_add(b.1) > MAX_IMAGE { return Ok(None); }
    let disjoint = a.0.checked_add(a.1 as u64).is_some_and(|end| end <= b.0)
        || b.0.checked_add(b.1 as u64).is_some_and(|end| end <= a.0);
    Ok(disjoint.then_some([a, b]))
}

/// Before send, absence of capacity is distinct from an ineligible layout.
pub enum HostedMemberPost {
    Posted,
    Busy,
    Unsupported,
}

enum Return {
    Reading(Pending),
    Checking(Checking),
    Rejoin(Verified),
}

struct Transfer {
    stage: Return,
    boundary: usize,
    mate: Option<Ranges>,
    primary: Option<CheckedImage>,
    wide: Option<WideReadSpace>,
}

/// One pinned transfer. File operations own their pins. A volume walk
/// lends its pins for one record at a time, never an entire allocation per
/// descriptor. Only the outstanding member survives a lost completion.
pub(super) struct RecordRead<P: BorrowMut<RawReadLease>> {
    first: P,
    other: Option<P>,
    transfer: Option<Transfer>,
}

pub(super) struct ReturnedRecord {
    pub checked: CheckedImage,
    pub charge: ReturnedRead,
    pub wide: Option<WideReadSpace>,
}

fn lane_error(message: &'static str, error: io::Error) -> StoreError {
    io_error(message, Path::new("host READ lane"), error)
}

impl<P: BorrowMut<RawReadLease>> RecordRead<P> {
    pub(super) fn new(first: P, other: Option<P>) -> Self {
        Self { first, other, transfer: None }
    }

    pub(super) fn lease(&self) -> &RawReadLease { self.first.borrow() }

    /// Qualify both complete loans and reserve the complete continuation
    /// before the first send. No fresh offer can enter a posted transfer.
    pub(super) fn post(&mut self, host: &HostIo, lane: Lane, record: &mut Record<'_>,
        space: Option<&ReadResultSpace>,
    ) -> Result<HostedMemberPost> {
        use HostedMemberPost::*;
        if self.transfer.is_some() || host.lost() || self.other.is_some() != record.mate.is_some()
            || record.mate.is_some() != record.placement.mirror.is_some() { return Err(invalid()); }
        record.unexpired()?;
        let limit = if space.is_some() { MAX_WIDE_READ_IMAGE } else { MAX_IMAGE };
        let pair = record.first.pair;
        let Some(primary) = ranges(self.lease(), pair, limit)? else { return Ok(Unsupported); };
        let mate = if let Some(mate) = &record.mate {
            if record.leaf.is_some() || pair.0.key != mate.pair.0.key
                || pair.0.payload_len != mate.pair.0.payload_len { return Err(invalid()); }
            mate.loan(host)?;
            let lease = self.other.as_ref().ok_or_else(invalid)?.borrow();
            let Some(frames) = ranges(lease, mate.pair, limit)? else { return Ok(Unsupported); };
            Some(frames)
        } else { None };
        // An optional child is only a locality hint. Commit its identity
        // to the stamp iff the request actually includes both pairs.
        let input = if let Some(leaf) = record.leaf {
            match joined_ranges(self.lease(), pair, primary, leaf)? {
                Some(joined) => joined,
                None => { record.leaf = None; primary }
            }
        } else { primary };
        let wide = |ranges: Ranges| ranges[0].1.saturating_add(ranges[1].1) > MAX_IMAGE;
        let debit = if wide(input) || mate.is_some_and(wide) {
            let Some(debit) = space.and_then(|result| host.reserve_wide_read(result)) else { return Ok(Busy); };
            Some(debit)
        } else { None };
        let file = record.first.loan(host)?;
        let Some(offer) = host.reserve(lane).map_err(|error| lane_error("reserve hosted read", error))?
            else { return Ok(Busy); };
        if !record.current(false)? { return Ok(Busy); }
        record.unexpired()?;
        let pending = match offer.read_framed(file, input, debit.as_ref(), mate) {
            Ok(pending) => pending,
            // The async owner can defer a definite no-send. Do not retry
            // an offer/post error inside a synchronous volume operation.
            Err(e) if matches!(record.view, View::File(_)) && e.kind() == io::ErrorKind::WouldBlock => return Ok(Busy),
            Err(e) => return Err(lane_error("submit hosted read", e)),
        };
        self.transfer = Some(Transfer { stage: Return::Reading(pending), boundary: primary[0].1,
            mate, primary: None, wide: debit });
        Ok(Posted)
    }

    pub(super) fn readiness(&self) -> Option<BorrowedFd<'_>> {
        match &self.transfer.as_ref()?.stage {
            Return::Reading(io) => Some(io.readiness()),
            Return::Checking(task) => Some(task.readiness()),
            Return::Rejoin(_) => None,
        }
    }

    /// A verifier can finish privately. Do not spend another mirror leg
    /// for a withdrawn request. A physical loan still needs a terminal.
    pub(super) fn drain(&mut self) -> Result<bool> {
        let posted = self.transfer.as_mut().ok_or_else(invalid)?;
        let Return::Reading(pending) = &mut posted.stage else {
            self.transfer.take();
            return Ok(true);
        };
        let result = match pending.poll() {
            Ok(Some(Completion::Read(_))) => Ok(true),
            Ok(None) => Ok(false),
            Ok(Some(_)) => Err(invalid()),
            Err(error) => Err(lane_error("drain hosted read", error)),
        };
        if pending.terminal() { self.transfer.take(); }
        result
    }

    /// No evidence or CPU work is repeated if the local index is busy.
    /// The issuer alone can spend the retained mate offer. It has no new
    /// admission step, even with one worker and one port.
    pub(super) fn collect(&mut self, record: &Record<'_>, slot: &mut Option<ReadResultSpace>)
        -> Result<Option<ReturnedRecord>>
    {
        let transfer = self.transfer.as_mut().ok_or_else(invalid)?;
        let replica = record.mate.is_some() && transfer.mate.is_none();
        let (member, lease) = if replica {
            (record.mate.as_ref().ok_or_else(invalid)?, self.other.as_ref().ok_or_else(invalid)?.borrow())
        } else { (&record.first, self.first.borrow()) };
        match &mut transfer.stage {
            Return::Reading(pending) => {
                let image = match pending.poll() {
                    Ok(None) => return Ok(None),
                    Ok(Some(Completion::Read(image))) => image,
                    Ok(Some(_)) => return Err(invalid()),
                    Err(e) => return Err(lane_error("collect hosted read", terminal_read_error(e))),
                };
                let mut posted = self.transfer.take().expect("collected hosted read");
                let Return::Reading(pending) = posted.stage else { unreachable!() };
                let expect = match (replica, posted.primary.take()) {
                    (true, Some(image)) => Expectation::Replica(image),
                    (false, None) => Expectation::Parent { placement: record.placement, with_leaf: record.leaf.is_some() },
                    _ => return Err(invalid()),
                };
                let charge = pending.returned(posted.mate.is_some(), slot)
                    .map_err(|e| lane_error("fund terminal read", e))?;
                let verified = Verification::start(lease, member.pair, (image, posted.boundary, charge),
                    member.selected, expect);
                posted.stage = match verified {
                    Ok(Verification::Pending(check)) => {
                        posted.stage = Return::Checking(check);
                        self.transfer = Some(posted);
                        return Ok(None);
                    }
                    Ok(Verification::Ready(result)) => Return::Rejoin(member.accounting.observe(Ok(result))?),
                    Err(error) => return member.accounting.observe(Err(error)),
                };
                self.transfer = Some(posted);
            }
            Return::Checking(task) => {
                let result = match task.poll() {
                    Ok(None) => return Ok(None),
                    result => result.and_then(|value| value.ok_or_else(invalid)),
                };
                transfer.stage = Return::Rejoin(member.accounting.observe(result)?);
            }
            Return::Rejoin(_) => {}
        }
        if !record.current(true)? { return Ok(None); }
        let Transfer { stage, mate, wide, .. } = self.transfer.take().ok_or_else(invalid)?;
        let Return::Rejoin((checked, charge)) = stage else { return Err(invalid()); };
        if charge.issuing_host().lost() { return Err(invalid()); }
        record.unexpired()?;
        if let Some(ranges) = mate {
            let file = record.mate.as_ref().ok_or_else(invalid)?.loan(charge.issuing_host())?;
            let pending = charge.into_mate().ok_or_else(invalid)?.read_framed_mate(file, ranges, wide.as_ref())
                .map_err(|e| lane_error("submit mirror mate", terminal_read_error(e)))?;
            self.transfer = Some(Transfer { stage: Return::Reading(pending), boundary: ranges[0].1,
                mate: None, primary: Some(checked), wide });
            return Ok(None);
        }
        Ok(Some(ReturnedRecord { checked, charge, wide }))
    }

    /// Detached volume and map reads wait for exactly the event the
    /// asynchronous file carrier would register with its dispatcher.
    pub(super) fn read(mut self, host: &HostIo, mut record: Record<'_>) -> Result<ReturnedRecord> {
        let View::Volume(deadline) = record.view else { return Err(invalid()); };
        loop {
            match self.post(host, Lane::Read, &mut record, None)? {
                HostedMemberPost::Posted => break,
                HostedMemberPost::Unsupported => return Err(invalid()),
                HostedMemberPost::Busy => host.wait_event(None, deadline)
                    .map_err(|e| lane_error("wait for read grant", e))?,
            }
        }
        loop {
            if let Some(result) = self.collect(&record, &mut None)? {
                return Ok(result);
            }
            host.wait_event(self.readiness(), deadline).map_err(|e| lane_error("wait for record read", e))?;
        }
    }
}

impl<P: BorrowMut<RawReadLease>> Drop for RecordRead<P> {
    fn drop(&mut self) {
        let Some(Transfer { stage: Return::Reading(io), primary, .. }) = &self.transfer else { return; };
        if io.terminal() { return; }
        let pin = if primary.is_some() { self.other.as_mut().expect("posted mate owns a pin") }
            else { &mut self.first };
        pin.borrow_mut().abandon_hosted_pin();
    }
}
