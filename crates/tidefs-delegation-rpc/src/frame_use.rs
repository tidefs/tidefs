// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One asynchronous immutable-frame fill against a pinned volume map. The
//! transport owns this until its last device access has completed. Dropping it
//! with an uncertain result intentionally leaves the holder pin outstanding.
use crate::{CacheReadError, Holder, Use, VolumeCache};
use std::num::NonZeroU64;
use tidefs_canonical_frame::{verify, FrameRef, FRAME_BYTES};
use tidefs_local_member::VolumeProjection;
#[must_use = "an abandoned asynchronous fill retains its grant pin"]
pub struct FrameUse<'a> {
    pin: Use<'a>,
    expected: FrameRef,
    cache: Option<&'a VolumeCache>,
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
            cache: None,
        })
    }
    /// Bind one allocated frame of a verified inline map, even if its payload
    /// is absent locally. A miss or hole before posting must not strand a pin.
    pub fn begin_inline(
        h: &'a Holder,
        grant: NonZeroU64,
        cache: &'a VolumeCache,
        ordinal: u64,
    ) -> Result<Self, CacheReadError> {
        let (pin, _) = h.begin_read_view(grant)?;
        match cache.peer_ref(&pin, ordinal) {
            Ok(expected) => Ok(Self {
                pin,
                expected,
                cache: Some(cache),
            }),
            Err(e) => {
                pin.complete()?;
                Err(e)
            }
        }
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
            cache: None,
        })
    }
    /// Form canonical SEND bytes from this exact cached immutable reference.
    /// The caller's buffer is unchanged on miss, mismatch or closed grant.
    pub fn encode_cached(&self, out: &mut [u8; FRAME_BYTES]) -> Result<(), CacheReadError> {
        self.cache
            .ok_or(CacheReadError::WrongView)?
            .peer_bytes(&self.pin, self.expected, out)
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
        self.publish_to(frame, Some(dst))
    }
    /// A cache-only receive has no caller buffer. A member read that is not
    /// bound to a cache cannot use this as a successful no-op.
    pub fn install(self, frame: &[u8]) -> Result<(), CacheReadError> {
        self.publish_to(frame, None)
    }
    fn publish_to(self, frame: &[u8], dst: Option<&mut [u8]>) -> Result<(), CacheReadError> {
        let result = match verify(&self.expected, frame) {
            Err(_) => Err(CacheReadError::InvalidFrame),
            Ok(bytes) if dst.as_ref().is_some_and(|d| d.len() != bytes.len()) => {
                Err(CacheReadError::Range)
            }
            Ok(bytes) => match (self.cache, dst) {
                (Some(cache), dst) => cache.publish_peer(&self.pin, self.expected, bytes, dst),
                (None, Some(dst)) => self
                    .pin
                    .publish_read(|| dst.copy_from_slice(bytes))
                    .map_err(Into::into),
                (None, None) => Err(CacheReadError::WrongView),
            },
        };
        self.pin.complete()?;
        result
    }
    /// Called only on proven local quiescence. Not a return or durable ack.
    pub fn finish(self) -> Result<(), CacheReadError> {
        Ok(self.pin.complete()?)
    }
}
