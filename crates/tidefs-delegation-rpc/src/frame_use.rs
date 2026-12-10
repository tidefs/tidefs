// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One asynchronous immutable-frame fill against a pinned volume map. The
//! transport owns this until its last device access has completed. Dropping it
//! with an uncertain result intentionally leaves the holder pin outstanding.
use crate::{CacheReadError, Holder, Use};
use std::num::NonZeroU64;
use tidefs_canonical_frame::{verify, FrameRef};
use tidefs_local_member::VolumeProjection;
#[must_use = "an abandoned asynchronous fill retains its grant pin"]
pub struct FrameUse<'a> {
    pin: Use<'a>,
    expected: FrameRef,
}
/// A checked receive into a caller-owned staging slice. While this receipt
/// lives, the bytes cannot be changed through safe Rust. It conveys no grant
/// or right to publish the complete block.
pub struct VerifiedReceive<'a> {
    bytes: &'a [u8],
    expected: FrameRef,
    scope: crate::Scope,
    serial: NonZeroU64,
    view: crate::BoundView,
}
impl VerifiedReceive<'_> {
    pub(crate) fn matches(&self, offer: crate::GrantOffer, expected: FrameRef, dst: *const u8) -> bool {
        self.scope == offer.scope && self.serial == offer.serial && self.view == offer.view
            && self.expected == expected && self.bytes.as_ptr() == dst
    }
}
impl<'a> FrameUse<'a> {
    pub fn begin(
        holder: &'a Holder,
        grant: NonZeroU64,
        map: &VolumeProjection<'_>,
        ordinal: u64,
    ) -> Result<Self, CacheReadError> {
        let expected = map
            .chunk(ordinal)?
            .ok_or(CacheReadError::Range)?
            .reference();
        let scope = holder.scope();
        if (scope.pool, scope.dataset) != (map.pool(), map.dataset().0) {
            return Err(CacheReadError::WrongView);
        }
        let (pin, view) = holder.begin_read_view(grant)?;
        if view.root_digest != map.digest() {
            pin.complete()?;
            return Err(CacheReadError::WrongView);
        }
        Ok(Self {
            pin,
            expected,
        })
    }
    /// Bind an already authenticated frame witness to its exact local read
    /// offer. `expected` must come from the trusted volume, not the RDMA peer.
    /// A witness alone does not permit a post or publication after recall.
    pub fn begin_witnessed(
        h: &'a Holder,
        offer: crate::GrantOffer,
        expected: FrameRef,
    ) -> Result<Self, CacheReadError> {
        if offer.scope != h.scope()
            || offer.mode != crate::Access::Read
            || expected.key.dataset.0 != offer.scope.dataset
        {
            return Err(CacheReadError::WrongView);
        }
        let (pin, view) = h.begin_read_view(offer.serial)?;
        if offer.view != view {
            pin.complete()?;
            return Err(CacheReadError::WrongView);
        }
        Ok(Self {
            pin,
            expected,
        })
    }
    /// Linearize the single bounded queue post with recall. The inner operation
    /// must not block for a reply/completion or reenter the holder. An outer
    /// error means the provider was never invoked; an inner failure is ambiguous.
    pub fn submit_if_open<T>(&self, post: impl FnOnce() -> T) -> Result<T, CacheReadError> {
        Ok(self.pin.publish_read(post)?)
    }
    pub fn view(&self) -> crate::BoundView {
        self.pin
            .read_view()
            .expect("only a read-only grant admits frame use")
    }
    pub fn expected(&self) -> FrameRef {
        self.expected
    }
    /// Call only after the transport has retrieved the exact receive completion.
    /// A rejected result is discarded; nothing is copied on any validation error.
    pub fn publish(self, frame: &[u8], dst: &mut [u8]) -> Result<(), CacheReadError> {
        let result = match verify(&self.expected, frame) {
            Err(_) => Err(CacheReadError::InvalidFrame),
            Ok(bytes) if dst.len() != bytes.len() => Err(CacheReadError::Range),
            Ok(bytes) => self.pin.publish_read(|| dst.copy_from_slice(bytes)).map_err(Into::into),
        };
        self.pin.complete()?;
        result
    }
    /// Like `publish`, but carry the result of verification into private
    /// block staging instead of reconstructing the same frame there.
    pub fn publish_verified<'b>(
        self,
        frame: &[u8],
        dst: &'b mut [u8],
    ) -> Result<VerifiedReceive<'b>, CacheReadError> {
        let expected = self.expected;
        let scope = self.pin.principal().0;
        let serial = self.pin.serial();
        let view = self.view();
        self.publish(frame, dst)?;
        Ok(VerifiedReceive { bytes: dst, expected, scope, serial, view })
    }
    /// Called only on proven local quiescence. Not a return or durable ack.
    pub fn finish(self) -> Result<(), CacheReadError> {
        Ok(self.pin.complete()?)
    }
}
