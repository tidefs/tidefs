// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::{GateError, Holder, Use};
use std::{
    collections::VecDeque,
    num::NonZeroU64,
    sync::{Arc, Mutex},
};
use tidefs_canonical_frame::{FrameRef, MAX_PAYLOAD};
use tidefs_local_member::{AttachedVolume, Error, VolumeProjection};

mod assembly;
pub use assembly::InlineAssembly;
mod inline;
pub use inline::{
    inline_io_range, InlineFill, InlineLookup, InlineRange, INLINE_BLOCK_BYTES, INLINE_BYTES,
    INLINE_CHUNKS,
};
const CACHE_FRAMES: usize = 32;
#[derive(Debug)]
pub enum CacheReadError {
    Gate(GateError),
    WrongView,
    InvalidFrame,
    /// A frame named by an authenticated map has no local immutable payload.
    NotCached,
    Range,
    Member(Error),
    Poisoned,
}
impl From<GateError> for CacheReadError {
    fn from(e: GateError) -> Self {
        Self::Gate(e)
    }
}
impl From<Error> for CacheReadError {
    fn from(e: Error) -> Self {
        Self::Member(e)
    }
}
struct Entry {
    pool: [u8; 16],
    frame: FrameRef,
    data: Arc<[u8]>,
}

/// Bounded FIFO of verified immutable payloads, with no lookup by mutable
/// offset, path or naked digest. Never lends unpinned cache memory to callers.
pub struct VolumeCache {
    state: Mutex<CacheState>,
}
struct CacheState {
    frames: VecDeque<Entry>,
    limit: usize,
    map: Option<inline::Map>,
}
impl CacheState {
    // A canonical frame reference does not include its pool. Every retained
    // payload lookup, including duplicate detection, must check both.
    fn payload(&self, pool: [u8; 16], frame: &FrameRef) -> Option<&Arc<[u8]>> {
        self.frames
            .iter()
            .find(|e| e.pool == pool && e.frame == *frame)
            .map(|e| &e.data)
    }
    fn insert(&mut self, e: Entry) {
        if self.limit == 0 || self.payload(e.pool, &e.frame).is_some() {
            return;
        }
        if self.frames.len() == self.limit {
            self.frames.pop_front();
        }
        self.frames.push_back(e);
    }
}
impl Default for VolumeCache {
    fn default() -> Self {
        Self {
            state: Mutex::new(CacheState {
                frames: VecDeque::with_capacity(CACHE_FRAMES),
                limit: CACHE_FRAMES,
                map: None,
            }),
        }
    }
}
impl VolumeCache {
    /// Full-size wire frames conservatively bound the resident payload.
    pub const MAX_RETAINED_PAYLOAD_BYTES: u64 =
        (CACHE_FRAMES * tidefs_canonical_frame::FRAME_BYTES) as u64;

    /// Set the retained payload budget (0..=32 frames). Zero retains no
    /// payload; authenticated reads still publish their private results.
    /// Shrinking drops the oldest entries immediately. This never evicts the
    /// verified map or revokes a grant, and does not bound in-flight buffers.
    pub fn set_frame_limit(&self, limit: usize) -> Result<(), CacheReadError> {
        if limit > CACHE_FRAMES {
            return Err(CacheReadError::Range);
        }
        let mut state = self.state.lock().map_err(|_| CacheReadError::Poisoned)?;
        state.limit = limit;
        while state.frames.len() > limit {
            state.frames.pop_front();
        }
        Ok(())
    }
    /// Stage a bounded synchronous range read. Hits, holes and empty requests
    /// go through the same admission gate as a member read. No implicit retries.
    pub fn prepare<'a>(
        &'a self,
        holder: &'a Holder,
        serial: NonZeroU64,
        map: &VolumeProjection<'_>,
        offset: u64,
        len: usize,
    ) -> Result<PreparedRead<'a>, CacheReadError> {
        let (pin, view) = holder.begin_read_view(serial)?;
        let mut staged = PreparedRead {
            cache: self,
            pin: Some(pin),
            bytes: Vec::new(),
            fills: Vec::new(),
            map: None,
        };
        let s = holder.scope();
        if s.pool != map.pool() || s.dataset != map.dataset().0 || view.root_digest != map.digest()
        {
            return Err(CacheReadError::WrongView);
        }
        if len > AttachedVolume::MAX_IO_BYTES
            || offset
                .checked_add(len as u64)
                .is_none_or(|end| end > map.capacity())
        {
            return Err(CacheReadError::Range);
        }
        staged.bytes.resize(len, 0);
        let mut at = 0;
        while at < len {
            let pos = offset + at as u64;
            let within = (pos % MAX_PAYLOAD as u64) as usize;
            let n = (MAX_PAYLOAD - within).min(len - at);
            if let Some(chunk) = map.chunk(pos / MAX_PAYLOAD as u64)? {
                let frame = chunk.reference();
                let hit = self
                    .state
                    .lock()
                    .map_err(|_| CacheReadError::Poisoned)?
                    .payload(s.pool, &frame)
                    .cloned();
                let data = match hit {
                    Some(d) => d,
                    None => {
                        let data: Arc<[u8]> = chunk.read_verified()?.into();
                        staged.fills.push(Entry {
                            pool: s.pool,
                            frame,
                            data: data.clone(),
                        });
                        data
                    }
                };
                staged.bytes[at..at + n].copy_from_slice(&data[within..within + n]);
            }
            at += n;
        }
        Ok(staged)
    }
}

impl VolumeCache {
    /// Capture one authenticated canonical block without publishing a partial
    /// cache fill. A miss can supply only private bytes; the witness, not the
    /// callback, determines their expected identity. No borrowed cache data
    /// or application buffer reaches the callback's transport.
    pub fn prepare_witnessed_block<'a, E: From<CacheReadError>>(
        &'a self,
        h: &'a Holder,
        offer: crate::GrantOffer,
        refs: [FrameRef; 2],
        mut fetch: impl FnMut(FrameRef, &mut [u8]) -> Result<(), E>,
    ) -> Result<PreparedRead<'a>, E> {
        if offer.scope != h.scope()
            || offer.mode != crate::Access::Read
            || refs[0].payload_len as usize != MAX_PAYLOAD
            || refs[1].payload_len as usize != INLINE_BLOCK_BYTES - MAX_PAYLOAD
            || refs[0].key.ordinal % 2 != 0
            || refs[1].key.ordinal != refs[0].key.ordinal + 1
            || refs.iter().any(|r| r.key.dataset.0 != offer.scope.dataset)
        {
            return Err(CacheReadError::WrongView.into());
        }
        let (pin, view) = h
            .begin_read_view(offer.serial)
            .map_err(CacheReadError::from)?;
        let mut staged = PreparedRead {
            cache: self,
            pin: Some(pin),
            bytes: vec![0; INLINE_BLOCK_BYTES],
            fills: Vec::new(),
            map: None,
        };
        if offer.view != view {
            return Err(CacheReadError::WrongView.into());
        }
        let pool = offer.scope.pool;
        let mut frame = [0; tidefs_canonical_frame::FRAME_BYTES];
        for (frame_ref, dst) in refs.into_iter().zip(staged.bytes.chunks_mut(MAX_PAYLOAD)) {
            let hit = self
                .state
                .lock()
                .map_err(|_| CacheReadError::Poisoned)?
                .payload(pool, &frame_ref)
                .cloned();
            if let Some(bytes) = hit {
                dst.copy_from_slice(&bytes);
            } else {
                fetch(frame_ref, dst)?;
                if tidefs_canonical_frame::encode_into(frame_ref.key, dst, &mut frame)
                    != Ok(frame_ref)
                {
                    return Err(CacheReadError::InvalidFrame.into());
                }
                staged.fills.push(Entry {
                    pool,
                    frame: frame_ref,
                    data: Arc::from(&*dst),
                });
            }
        }
        Ok(staged)
    }
}

/// All media I/O has finished. The private bytes have not yet been published.
/// Dropping discards all private results; there is no queued I/O to abandon.
#[must_use = "publish to the synchronous caller, or discard the read"]
pub struct PreparedRead<'a> {
    cache: &'a VolumeCache,
    pin: Option<Use<'a>>,
    bytes: Vec<u8>,
    fills: Vec<Entry>,
    map: Option<inline::Map>,
}
impl PreparedRead<'_> {
    pub fn publish(self, dst: &mut [u8]) -> Result<(), CacheReadError> {
        if dst.len() != self.bytes.len() {
            return Err(CacheReadError::Range);
        }
        self.publish_with(|bytes| dst.copy_from_slice(bytes))
    }
    /// Publish the private result itself, not a reference to retained cache memory.
    pub fn publish_owned(self) -> Result<Vec<u8>, CacheReadError> {
        self.publish_with(std::mem::take)
    }
    fn publish_with<T>(
        mut self,
        deliver: impl FnOnce(&mut Vec<u8>) -> T,
    ) -> Result<T, CacheReadError> {
        let mut state = self
            .cache
            .state
            .lock()
            .map_err(|_| CacheReadError::Poisoned)?;
        Ok(self
            .pin
            .as_ref()
            .expect("pin until drop")
            .publish_read(|| {
                if let Some(map) = self.map.take() {
                    state.map = Some(map)
                }
                for e in self.fills.drain(..) {
                    state.insert(e);
                }
                deliver(&mut self.bytes)
            })?)
    }
}
impl Drop for PreparedRead<'_> {
    fn drop(&mut self) {
        if let Some(pin) = self.pin.take() {
            let _ = pin.complete();
        }
    }
}
