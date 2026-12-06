// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One asynchronous immutable-frame fill against a pinned volume map. The
//! transport owns this until its last device access has completed. Dropping it
//! with an uncertain result intentionally leaves the holder pin outstanding.
use crate::{Access, CacheReadError, Holder, Use, VolumeCache};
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
        let pin = holder.begin(grant, Access::Read)?;
        if pin.read_view().map(|v| v.root_digest) != Some(map.digest()) {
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
        let pin = h.begin(grant, Access::Read)?;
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
        let result = match verify(&self.expected, frame) {
            Ok(bytes) if bytes.len() == dst.len() => match self.cache {
                Some(cache) => cache.publish_peer(&self.pin, self.expected, bytes, dst),
                None => self
                    .pin
                    .publish_read(|| dst.copy_from_slice(bytes))
                    .map_err(Into::into),
            },
            Ok(_) => Err(CacheReadError::Range),
            Err(_) => Err(CacheReadError::InvalidFrame),
        };
        self.pin.complete()?;
        result
    }
    /// Called only on proven local quiescence. Not a return or durable ack.
    pub fn finish(self) -> Result<(), CacheReadError> {
        Ok(self.pin.complete()?)
    }
}
