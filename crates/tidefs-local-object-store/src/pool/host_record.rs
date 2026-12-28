// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Physical proof shared by the posted filesystem and volume readers. A
//! checked frame is not itself evidence that a semantic view is current.
use super::*;
use crate::host_io::{HostIo, Image, ReturnedRead};
use crate::worker_budget::{ComputeOutcome, Computation};
use crate::store::{FrameBounds, io_error};
use std::os::fd::BorrowedFd;
use std::time::Instant;
use crate::store::{LeasedRawRecord, RawReadLease};
use std::ops::Range;

pub(super) type Pair = (ObjectLocation, ObjectLocation);
type Selected<'a> = (&'a LeasedRawRecord, &'a LeasedRawRecord);

fn invalid() -> StoreError {
    StoreError::InvalidOptions { reason: "hosted read differs from its member or selected placement" }
}

/// A matching worker status is not a request to repeat lane admission.
/// Keep deadline causes and other I/O details intact.
pub(super) fn terminal_read_error(error: std::io::Error) -> std::io::Error {
    if error.kind() == std::io::ErrorKind::WouldBlock { std::io::Error::other(error) } else { error }
}

/// The two callers know different facts about what their parent selected.
/// Both require the exact roster, receipt generation bounds and payload.
pub(super) enum Reference {
    File(Option<u64>),
    Volume([u8; 32]),
}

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
pub(super) enum Expectation {
    Parent { placement: Placement, with_leaf: bool },
    Replica(CheckedImage),
}

pub(super) type Verified = (CheckedImage, ReturnedRead);

/// The posting has reached a terminal read reply. Store the charged
/// return with the image, including while its receiver is cancelled.
pub(super) struct Checking(Computation<Result<Verified>>);

impl Checking {
    pub(super) fn readiness(&self) -> BorrowedFd<'_> { self.0.readiness() }

    pub(super) fn poll(&mut self) -> Result<Option<Verified>> {
        self.0.poll().map_err(|error| io_error("collect frame verification", Path::new("host verification"), error))?
            .transpose()
    }
}

pub(super) enum Verification {
    Ready(Verified),
    Pending(Checking),
}

impl Verification {
    pub(super) fn start(lease: &RawReadLease, pair: Pair, input: (Image, usize, ReturnedRead),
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

    /// The synchronous volume carrier retains the original request's
    /// deadline and import liveness. No wait takes place under the owner.
    pub(super) fn until(self, host: &HostIo, deadline: Instant) -> Result<Verified> {
        let mut job = match self {
            Self::Ready(result) => return Ok(result),
            Self::Pending(job) => job,
        };
        loop {
            if let Some(result) = job.poll()? { return Ok(result); }
            host.wait_volume_event(Some(job.readiness()), deadline)
                .map_err(|error| io_error("wait frame verification", Path::new("host verification"), error))?;
        }
    }
}
