// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Complete-map witness for the bounded inline volume only. Missing bytes are
//! never interpreted as a hole without the entire authenticated logical map.
use super::*;
use crate::{BoundView, Scope};
use tidefs_canonical_frame::{verify, volume_root, DatasetId, Kind, ObjectId, FRAME_BYTES};
pub const INLINE_BYTES: u64 = 32 * 1024;
pub const INLINE_CHUNKS: usize = (INLINE_BYTES as usize).div_ceil(MAX_PAYLOAD);
/// Logical sector size of the canonical block carrier, independent of the
/// canonical frame's 4,032 usable bytes.
pub const INLINE_BLOCK_BYTES: usize = 4096;
/// Small byte ranges remain legal. The only larger shape is one whole aligned
/// sector. In the 32 KiB volume either shape touches at most two frames.
pub fn inline_io_range(at: u64, len: usize) -> bool {
    (len <= MAX_PAYLOAD
        || (len == INLINE_BLOCK_BYTES && at.is_multiple_of(INLINE_BLOCK_BYTES as u64)))
        && at
            .checked_add(len as u64)
            .is_some_and(|end| end <= INLINE_BYTES)
}
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct InlineRange {
    pub scope: Scope,
    pub grant: NonZeroU64,
    pub view: BoundView,
    pub offset: u64,
    pub len: u32,
}
impl InlineRange {
    pub fn valid(&self) -> bool {
        inline_io_range(self.offset, self.len as usize)
    }
    pub fn covers(&self, ordinal: u64) -> bool {
        self.valid()
            && self.len != 0
            && (self.offset / MAX_PAYLOAD as u64
                ..=(self.offset + self.len as u64 - 1) / MAX_PAYLOAD as u64)
                .contains(&ordinal)
    }
}
pub(super) struct Map {
    pool: [u8; 16],
    dataset: [u8; 16],
    root: [u8; 32],
    // Highest version in the whole map, not the index of the grant that loaded it.
    max_version: u64,
    refs: Vec<FrameRef>,
}
impl Map {
    fn checked(q: InlineRange, refs: Vec<FrameRef>) -> Result<Self, CacheReadError> {
        let bad = CacheReadError::InvalidFrame;
        if refs.len() > INLINE_CHUNKS {
            return Err(bad);
        }
        let mut prev = None;
        let mut max_version = 0;
        for r in &refs {
            let k = r.key;
            if k.ordinal >= INLINE_CHUNKS as u64
                || prev.is_some_and(|p| p >= k.ordinal)
                || k.kind != Kind::Data
                || k.dataset != DatasetId(q.scope.dataset)
                || k.object != ObjectId(*b"TIDE:VOL:RAW:v1\0")
                || k.version == 0
                || r.payload_len as u64
                    != (INLINE_BYTES - k.ordinal * MAX_PAYLOAD as u64).min(MAX_PAYLOAD as u64)
            {
                return Err(bad);
            }
            max_version = max_version.max(k.version);
            prev = Some(k.ordinal)
        }
        let root = volume_root(
            q.scope.pool,
            DatasetId(q.scope.dataset),
            INLINE_BYTES,
            refs.iter(),
        );
        if root != q.view.root_digest {
            return Err(CacheReadError::WrongView);
        }
        let map = Self {
            pool: q.scope.pool,
            dataset: q.scope.dataset,
            root,
            max_version,
            refs,
        };
        if !map.covers_index(q.view.applied_index) {
            return Err(bad);
        }
        Ok(map)
    }
    pub(super) fn touched(&self, q: InlineRange) -> impl Iterator<Item = &FrameRef> {
        self.refs.iter().filter(move |r| q.covers(r.key.ordinal))
    }
    fn covers_index(&self, applied: NonZeroU64) -> bool {
        self.max_version <= applied.get()
    }
    pub(super) fn matches(&self, scope: Scope, view: BoundView) -> bool {
        self.covers_index(view.applied_index)
            && (self.pool, self.dataset, self.root) == (scope.pool, scope.dataset, view.root_digest)
    }
    // Only called with a validated range and a checked map. Caller owns private bytes.
    fn render(
        &self,
        q: InlineRange,
        bytes: &mut [u8],
        mut get: impl FnMut(&FrameRef) -> Option<Arc<[u8]>>,
    ) -> bool {
        for r in self.refs.iter().filter(|r| q.covers(r.key.ordinal)) {
            let Some(data) = get(r) else { return false };
            copy_overlap(q, bytes, r, &data);
        }
        true
    }
}
// `r` is selected by the checked map for this range; `data` is its verified payload.
pub(super) fn copy_overlap(q: InlineRange, bytes: &mut [u8], r: &FrameRef, data: &[u8]) {
    let base = r.key.ordinal * MAX_PAYLOAD as u64;
    let lo = base.max(q.offset);
    let hi = (base + r.payload_len as u64).min(q.offset + q.len as u64);
    bytes[(lo - q.offset) as usize..(hi - q.offset) as usize]
        .copy_from_slice(&data[(lo - base) as usize..(hi - base) as usize]);
}
pub enum InlineLookup<'a> {
    Hit(PreparedRead<'a>),
    Miss(InlineFill<'a>),
}
#[must_use = "keep the pin until publication or discard"]
pub struct InlineFill<'a> {
    pub(super) staged: PreparedRead<'a>,
    pub(super) range: InlineRange,
}
impl VolumeCache {
    pub fn inline<'a>(
        &'a self,
        h: &'a Holder,
        grant: NonZeroU64,
        offset: u64,
        len: usize,
    ) -> Result<InlineLookup<'a>, CacheReadError> {
        let pin = h.begin(grant, Access::Read)?;
        let mut staged = PreparedRead {
            cache: self,
            pin: Some(pin),
            bytes: Vec::new(),
            fills: Vec::new(),
            map: None,
        };
        let range = InlineRange {
            scope: h.scope(),
            grant,
            view: staged
                .pin
                .as_ref()
                .and_then(Use::read_view)
                .ok_or(CacheReadError::WrongView)?,
            offset,
            len: u32::try_from(len).map_err(|_| CacheReadError::Range)?,
        };
        if !range.valid() {
            return Err(CacheReadError::Range);
        }
        staged.bytes.resize(len, 0);
        let state = self.state.lock().map_err(|_| CacheReadError::Poisoned)?;
        if let Some(map) = state
            .map
            .as_ref()
            .filter(|m| m.matches(range.scope, range.view))
        {
            if map.render(range, &mut staged.bytes, |r| {
                state
                    .frames
                    .iter()
                    .find(|e| e.pool == map.pool && e.frame == *r)
                    .map(|e| e.data.clone())
            }) {
                return Ok(InlineLookup::Hit(staged));
            }
        }
        Ok(InlineLookup::Miss(InlineFill { staged, range }))
    }
}
impl<'a> InlineFill<'a> {
    pub fn request(&self) -> InlineRange {
        self.range
    }
    /// Immutable identities missing from this range in a previously verified
    /// complete map. Absence of the map is an error, never a list of holes.
    pub fn missing_frames(&self) -> Result<Vec<FrameRef>, CacheReadError> {
        let state = self
            .staged
            .cache
            .state
            .lock()
            .map_err(|_| CacheReadError::Poisoned)?;
        let q = self.range;
        let m = state
            .map
            .as_ref()
            .filter(|m| m.matches(q.scope, q.view))
            .ok_or(CacheReadError::WrongView)?;
        Ok(m.refs
            .iter()
            .filter(|r| {
                q.covers(r.key.ordinal)
                    && !state
                        .frames
                        .iter()
                        .any(|e| e.pool == m.pool && e.frame == **r)
            })
            .copied()
            .collect())
    }
    /// Verify the full sparse map and exactly the touched, allocated frames, in
    /// order. No socket task ever receives the output buffer or cache lock.
    pub fn stage(
        mut self,
        refs: Vec<FrameRef>,
        frames: &[u8],
    ) -> Result<PreparedRead<'a>, CacheReadError> {
        let map = Map::checked(self.range, refs)?;
        let mut bytes = frames;
        for r in map.refs.iter().filter(|r| self.range.covers(r.key.ordinal)) {
            let (frame, rest) = bytes
                .split_at_checked(FRAME_BYTES)
                .ok_or(CacheReadError::InvalidFrame)?;
            bytes = rest;
            let payload = verify(r, frame).map_err(|_| CacheReadError::InvalidFrame)?;
            self.staged.fills.push(Entry {
                pool: map.pool,
                frame: *r,
                data: payload.into(),
            });
        }
        if !bytes.is_empty() {
            return Err(CacheReadError::InvalidFrame);
        }
        // A partial cache hit may have staged earlier bytes; holes must be zero.
        self.staged.bytes.fill(0);
        let ok = map.render(self.range, &mut self.staged.bytes, |r| {
            self.staged
                .fills
                .iter()
                .find(|e| e.frame == *r)
                .map(|e| e.data.clone())
        });
        if !ok {
            return Err(CacheReadError::InvalidFrame);
        }
        self.staged.map = Some(map);
        Ok(self.staged)
    }
}

impl VolumeCache {
    // Only the complete verified sparse map can supply this reference. A
    // cached payload by itself is not evidence that the volume points to it.
    pub(crate) fn peer_ref(&self, pin: &Use<'_>, ordinal: u64) -> Result<FrameRef, CacheReadError> {
        let scope = pin.principal().0;
        let view = pin.read_view().ok_or(CacheReadError::WrongView)?;
        let state = self.state.lock().map_err(|_| CacheReadError::Poisoned)?;
        let map = state
            .map
            .as_ref()
            .filter(|m| m.matches(scope, view))
            .ok_or(CacheReadError::WrongView)?;
        map.refs
            .iter()
            .find(|r| r.key.ordinal == ordinal)
            .copied()
            .ok_or(CacheReadError::Range)
    }
    pub(crate) fn peer_bytes(
        &self,
        pin: &Use<'_>,
        r: FrameRef,
        out: &mut [u8; FRAME_BYTES],
    ) -> Result<(), CacheReadError> {
        let pool = pin.principal().0.pool;
        let data = self
            .state
            .lock()
            .map_err(|_| CacheReadError::Poisoned)?
            .frames
            .iter()
            .find(|e| e.pool == pool && e.frame == r)
            .map(|e| e.data.clone());
        let Some(data) = data else {
            pin.publish_read(|| ())?;
            return Err(CacheReadError::NotCached);
        };
        let mut frame = [0; FRAME_BYTES];
        if tidefs_canonical_frame::encode_into(r.key, &data, &mut frame) != Ok(r) {
            return Err(CacheReadError::InvalidFrame);
        }
        Ok(pin.publish_read(|| out.copy_from_slice(&frame))?)
    }
    pub(crate) fn publish_peer(
        &self,
        pin: &Use<'_>,
        frame: FrameRef,
        bytes: &[u8],
        dst: &mut [u8],
    ) -> Result<(), CacheReadError> {
        let e = Entry {
            pool: pin.principal().0.pool,
            frame,
            data: bytes.into(),
        };
        let mut state = self.state.lock().map_err(|_| CacheReadError::Poisoned)?;
        // Same lock order as PreparedRead::publish. Install and copy in one
        // admission check; never replace the cache's logical map from a WC.
        Ok(pin.publish_read(|| {
            state.insert(e);
            dst.copy_from_slice(bytes)
        })?)
    }
}
