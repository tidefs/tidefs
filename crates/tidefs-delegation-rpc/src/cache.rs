// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::{GateError, Holder, Use, VOLUME_BLOCK_BYTES};
use std::{
    collections::VecDeque,
    num::NonZeroU64,
    sync::Mutex,
};
use tidefs_canonical_frame::{FrameRef, MAX_PAYLOAD};
use tidefs_local_member::{AttachedVolume, Error, VolumeProjection};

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
    data: Box<[u8]>,
}

/// Bounded retention of verified immutable payloads. A witnessed fill
/// preserves its matching sibling if both fit. The full-size peer cache
/// gives recently published hits a second chance. No lookup by mutable
/// offset, path or naked digest, and no loan of cache memory to callers.
pub struct VolumeCache {
    state: Mutex<CacheState>,
}
struct CacheState {
    frames: VecDeque<Entry>,
    payload_limit: usize,
    payload_bytes: usize,
    recent: u32,
    limit: u8,
    hand: u8,
}
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<CacheState>()
    == std::mem::size_of::<(VecDeque<Entry>, usize, usize, usize)>());
impl CacheState {
    // A canonical frame reference does not include its pool. Every retained
    // payload lookup, including duplicate detection, must check both.
    fn payload(&self, pool: [u8; 16], frame: &FrameRef) -> Option<&[u8]> {
        self.frames.iter().find(|e| e.pool == pool && e.frame == *frame)
            .map(|e| e.data.as_ref())
    }
    fn slot(&self, pool: [u8; 16], frame: &FrameRef) -> Option<usize> {
        self.frames.iter().position(|e| e.pool == pool && e.frame == *frame)
    }

    // At full count, select a victim without moving entries or growing the
    // table. Byte-only pressure uses the bounded front-removal path.
    fn clock_victim(&mut self, pool: [u8; 16], sibling: FrameRef) -> usize {
        // One turn clears all eligible second chances. At most one entry
        // can be the exact sibling, so two more visits must find a victim.
        for _ in 0..CACHE_FRAMES + 2 {
            let i = usize::from(self.hand);
            self.hand = ((i + 1) % CACHE_FRAMES) as u8;
            let entry = &self.frames[i];
            if entry.pool == pool && entry.frame == sibling {
                continue;
            }
            let bit = 1u32 << i;
            let touched = self.recent & bit != 0;
            self.recent &= !bit;
            if !touched {
                return i;
            }
        }
        unreachable!("at most one exact sibling in a full cache")
    }
    fn insert(
        &mut self,
        pool: [u8; 16],
        frame: FrameRef,
        sibling: Option<FrameRef>,
        data: impl FnOnce() -> Box<[u8]>,
    ) {
        let len = frame.payload_len as usize;
        let limit = usize::from(self.limit);
        if limit == 0 || self.payload_limit == 0 || len > self.payload_limit
            || self.payload(pool, &frame).is_some()
        {
            return;
        }
        if self.frames.capacity() < limit {
            // Fund the entire table in advance, but allocate only after a fill.
            self.frames.reserve_exact(limit - self.frames.len());
            // These allocations must spend at most the table allowance even
            // if a VecDeque implementation reserves more than requested.
            if self.frames.capacity() > CACHE_FRAMES {
                self.clear();
                return;
            }
        }
        if limit == CACHE_FRAMES && self.frames.len() == limit {
            if let Some(sibling) = sibling {
                let i = self.clock_victim(pool, sibling);
                let entry = &mut self.frames[i];
                let remaining = self.payload_bytes - entry.data.len();
                if remaining <= self.payload_limit - len {
                    // Release the old payload before allocating the new one.
                    drop(std::mem::take(&mut entry.data));
                    self.payload_bytes = remaining;
                    let data = data();
                    assert_eq!(len, data.len(), "verified payload length");
                    *entry = Entry { pool, frame, data };
                    self.payload_bytes += len;
                    return;
                }
            }
        }
        while self.frames.len() == limit || self.payload_bytes > self.payload_limit - len {
            let front = &self.frames[0];
            let preserve = limit > 1 && front.pool == pool && sibling == Some(front.frame);
            if preserve && self.frames.len() == 1 {
                return;
            }
            // If the front is the sibling, the next entry is eligible.
            self.remove(usize::from(preserve));
        }
        let data = data();
        assert_eq!(len, data.len(), "verified payload length");
        self.frames.push_back(Entry { pool, frame, data });
        self.payload_bytes += len;
    }

    fn remove(&mut self, slot: usize) {
        let entry = self.frames.remove(slot).expect("resident frame");
        self.payload_bytes -= entry.data.len();
        self.recent = 0;
        self.hand = 0;
    }

    fn clear(&mut self) {
        self.frames = VecDeque::new();
        self.payload_bytes = 0;
        self.recent = 0;
        self.hand = 0;
    }
}
impl Default for VolumeCache {
    fn default() -> Self {
        Self {
            state: Mutex::new(CacheState {
                frames: VecDeque::new(),
                payload_limit: usize::MAX,
                payload_bytes: 0,
                recent: 0,
                limit: CACHE_FRAMES as u8,
                hand: 0,
            }),
        }
    }
}
impl VolumeCache {
    /// Full-size wire frames conservatively bound the resident payload.
    pub const MAX_RETAINED_PAYLOAD_BYTES: u64 =
        (CACHE_FRAMES * tidefs_canonical_frame::FRAME_BYTES) as u64;

    /// Bound retained payload and entry-table allocation bytes together.
    /// Excludes the fixed cache object, allocator overhead and private I/O.
    pub fn with_resident_limit(bytes: usize) -> Self {
        let mut cache = Self::default();
        let state = cache.state.get_mut().expect("new cache lock");
        let table = CACHE_FRAMES * std::mem::size_of::<Entry>();
        state.payload_limit = bytes.saturating_sub(table);
        if state.payload_limit == 0 {
            state.limit = 0;
        }
        cache
    }

    /// Set the retained payload budget (0..=32 frames). Zero retains no
    /// payload; authenticated reads still publish their private results.
    /// Shrinking drops excess payloads immediately. This neither revokes
    /// a grant nor bounds in-flight buffers.
    pub fn set_frame_limit(&self, limit: usize) -> Result<(), CacheReadError> {
        if limit > CACHE_FRAMES {
            return Err(CacheReadError::Range);
        }
        let mut state = self.state.lock().map_err(|_| CacheReadError::Poisoned)?;
        state.limit = limit as u8;
        state.recent = 0;
        state.hand = 0;
        if limit == 0 {
            state.clear();
            return Ok(());
        }
        while state.frames.len() > limit {
            state.remove(0);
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
            fills: None,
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
        let mut fills = Vec::new();
        let mut at = 0;
        while at < len {
            let pos = offset + at as u64;
            let within = (pos % MAX_PAYLOAD as u64) as usize;
            let n = (MAX_PAYLOAD - within).min(len - at);
            if let Some(chunk) = map.chunk(pos / MAX_PAYLOAD as u64)? {
                let frame = chunk.reference();
                let dst = &mut staged.bytes[at..at + n];
                let hit = self
                    .state
                    .lock()
                    .map_err(|_| CacheReadError::Poisoned)?
                    .payload(s.pool, &frame)
                    .map(|data| dst.copy_from_slice(&data[within..within + n]))
                    .is_some();
                if !hit {
                    let data = chunk.read_verified()?.into_boxed_slice();
                    dst.copy_from_slice(&data[within..within + n]);
                    fills.push(Entry {
                        pool: s.pool,
                        frame,
                        data,
                    });
                }
            }
            at += n;
        }
        staged.fills = Some(Fills::Mapped(fills));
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
            || refs[1].payload_len as usize != VOLUME_BLOCK_BYTES - MAX_PAYLOAD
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
            bytes: Vec::new(),
            fills: None,
        };
        if offer.view != view {
            return Err(CacheReadError::WrongView.into());
        }
        staged.bytes.resize(VOLUME_BLOCK_BYTES, 0);
        let pool = offer.scope.pool;
        let mut missing = [false; 2];
        let mut hits = [None; 2];
        let mut frame = [0; tidefs_canonical_frame::FRAME_BYTES];
        let mut snapshot = None;
        let mut zero_tail = None;
        for (part, ((frame_ref, dst), fill)) in refs
            .into_iter()
            .zip(staged.bytes.chunks_mut(MAX_PAYLOAD))
            .zip(&mut missing)
            .enumerate()
        {
            let state = match snapshot.take() {
                Some(state) => state,
                None => self.state.lock().map_err(|_| CacheReadError::Poisoned)?,
            };
            if let Some(i) = state.slot(pool, &frame_ref) {
                dst.copy_from_slice(&state.frames[i].data);
                if usize::from(state.limit) == CACHE_FRAMES {
                    hits[part] = Some(i as u8);
                }
                snapshot = Some(state);
                continue;
            }
            let retain = state.limit != 0;
            // Only consecutive hits share a guard. A peer fetch may wait or
            // change residency; the next fragment takes a fresh snapshot.
            drop(state);
            // Precheck the short fragment so that a fully zero block still
            // takes the no-fill fast path without another cache snapshot.
            let tail_matches = *zero_tail.get_or_insert_with(|| witnessed_zero(refs[1], &mut frame));
            if part == 1 && tail_matches {
                continue;
            }
            if part == 0 && witnessed_zero(frame_ref, &mut frame) {
                if tail_matches {
                    return Ok(staged);
                }
                // Only this fragment matched. The tail still needs a
                // verified resident copy or peer receive before publication.
                continue;
            }
            fetch(frame_ref, dst)?;
            if tidefs_canonical_frame::encode_into(frame_ref.key, dst, &mut frame) != Ok(frame_ref) {
                return Err(CacheReadError::InvalidFrame.into());
            }
            // Until publication, the private result is the only copy of a
            // fetched fragment owned by this read. A bypass records no fill.
            if retain {
                *fill = true;
            }
        }
        drop(snapshot);
        staged.fills = Some(Fills::Witnessed { pool, refs, missing, hits });
        Ok(staged)
    }
}

fn witnessed_zero(
    reference: FrameRef,
    frame: &mut [u8; tidefs_canonical_frame::FRAME_BYTES],
) -> bool {
    const ZERO: [u8; MAX_PAYLOAD] = [0; MAX_PAYLOAD];
    tidefs_canonical_frame::encode_into(
        reference.key, &ZERO[..reference.payload_len as usize], frame,
    ) == Ok(reference)
}

/// All media I/O has finished. The private bytes have not yet been published.
/// Dropping discards all private results; there is no queued I/O to abandon.
#[must_use = "publish to the synchronous caller, or discard the read"]
pub struct PreparedRead<'a> {
    cache: &'a VolumeCache,
    pin: Option<Use<'a>>,
    bytes: Vec<u8>,
    fills: Option<Fills>,
}
enum Fills {
    Mapped(Vec<Entry>),
    Witnessed {
        pool: [u8; 16],
        refs: [FrameRef; 2],
        missing: [bool; 2],
        hits: [Option<u8>; 2],
    },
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
                match &mut self.fills {
                    Some(Fills::Mapped(fills)) => {
                        for e in fills.drain(..) {
                            state.insert(e.pool, e.frame, None, || e.data);
                        }
                    }
                    Some(Fills::Witnessed { pool, refs, missing, hits }) => {
                        if usize::from(state.limit) == CACHE_FRAMES {
                            for (i, frame) in hits.iter().zip(refs.iter()) {
                                if let Some(i) = i.map(usize::from) {
                                    // A fill may have changed the slot since prepare.
                                    if state.frames.get(i).is_some_and(|e| e.pool == *pool && e.frame == *frame) {
                                        state.recent |= 1u32 << i;
                                    }
                                }
                            }
                        }
                        // With one slot, keeping either matching fragment
                        // saves one fetch on another read of this block. Do
                        // not evict it just to retain its sibling instead.
                        let single = state.limit == 1;
                        let keep = single && state.frames.front().is_some_and(|e| {
                            e.pool == *pool && refs.contains(&e.frame)
                        });
                        if !keep {
                            for (part, (retain, bytes)) in
                                missing.iter().zip(self.bytes.chunks(MAX_PAYLOAD)).enumerate()
                            {
                                if *retain {
                                    state.insert(*pool, refs[part], Some(refs[1 - part]), || bytes.into());
                                    if single {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    None => (),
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

#[cfg(test)]
mod tests {
    use super::*;
    use tidefs_canonical_frame::{DatasetId, FrameKey, Kind, ObjectId, FRAME_BYTES};

    #[test]
    fn full_clock_turn_clears_chances_without_evicting_the_matching_sibling() {
        const CELL: usize = 128 * 1024;
        let cache = VolumeCache::with_resident_limit(CELL);
        let pool = [1; 16];
        let mut key = FrameKey {
            kind: Kind::Data,
            object: ObjectId([2; 16]),
            dataset: DatasetId([3; 16]),
            version: 1,
            ordinal: 0,
        };
        let bytes = [42; 64];
        let mut state = cache.state.lock().unwrap();
        let mut frame = |ordinal| {
            key.ordinal = ordinal;
            tidefs_canonical_frame::encode_into(key, &bytes, &mut [0; FRAME_BYTES]).unwrap()
        };
        for i in 0..CACHE_FRAMES {
            state.insert(pool, frame(i as u64), None, || Box::new(bytes));
        }
        state.recent = u32::MAX;
        let sibling = frame(0);
        state.insert(pool, frame(32), Some(sibling), || Box::new(bytes));
        assert_eq!(state.hand, 2);
        assert_eq!(state.recent, 1);
        assert!(state.payload(pool, &sibling).is_some());
        assert!(state.payload(pool, &frame(1)).is_none());
        assert!(state.payload(pool, &frame(32)).is_some());
        assert_eq!(state.frames.capacity(), CACHE_FRAMES);
        assert_eq!(state.payload_bytes, CACHE_FRAMES * bytes.len());
    }

    #[test]
    fn resident_limit_charges_table_and_long_payloads() {
        const CELL: usize = 128 * 1024;
        let cache = VolumeCache::with_resident_limit(CELL);
        let pool = [1; 16];
        let mut key = FrameKey {
            kind: Kind::Data,
            object: ObjectId([2; 16]),
            dataset: DatasetId([3; 16]),
            version: 1,
            ordinal: 0,
        };
        let mut state = cache.state.lock().unwrap();
        let mut refs = Vec::new();
        for ordinal in 0..CACHE_FRAMES {
            key.ordinal = ordinal as u64;
            let bytes = [42; MAX_PAYLOAD];
            let frame = tidefs_canonical_frame::encode_into(key, &bytes, &mut [0; FRAME_BYTES]).unwrap();
            refs.push(frame);
            state.insert(pool, frame, None, || Box::new(bytes));
            assert!(state.payload_bytes + state.frames.capacity() * std::mem::size_of::<Entry>() <= CELL);
        }
        assert_eq!(state.frames.len(), 31);
        assert!(state.payload(pool, &refs[0]).is_none());
        state.insert(pool, refs[0], None, || vec![42; MAX_PAYLOAD].into_boxed_slice());
        assert!(state.payload(pool, &refs[0]).is_some());
        assert!(state.payload(pool, &refs[1]).is_none());
        assert!(state.payload(pool, &refs[31]).is_some());
        assert_eq!(state.payload_bytes, 31 * MAX_PAYLOAD);
        drop(state);
        cache.set_frame_limit(2).unwrap();
        assert_eq!(cache.state.lock().unwrap().payload_bytes, 2 * MAX_PAYLOAD);
        cache.set_frame_limit(0).unwrap();
        let state = cache.state.lock().unwrap();
        assert_eq!((state.payload_bytes, state.frames.capacity()), (0, 0));
    }

    #[test]
    fn entry_table_follows_admitted_fills_and_zero_limit() {
        let cache = VolumeCache::default();
        let capacity = || cache.state.lock().unwrap().frames.capacity();
        assert_eq!(capacity(), 0);
        let pool = [1; 16];
        let key = FrameKey {
            kind: Kind::Data,
            object: ObjectId([2; 16]),
            dataset: DatasetId([3; 16]),
            version: 1,
            ordinal: 7,
        };
        let bytes = [42; 64];
        let frame = tidefs_canonical_frame::encode_into(key, &bytes, &mut [0; FRAME_BYTES]).unwrap();
        cache.set_frame_limit(0).unwrap();
        cache.state.lock().unwrap().insert(pool, frame, None, || panic!("retention denied"));
        assert_eq!(capacity(), 0);

        cache.set_frame_limit(2).unwrap();
        assert_eq!(capacity(), 0);
        cache.state.lock().unwrap().insert(pool, frame, None, || Box::new(bytes));
        assert_eq!(capacity(), 2);
        cache.state.lock().unwrap().insert(pool, frame, None, || panic!("already present"));
        assert_eq!(capacity(), 2);
        cache.set_frame_limit(0).unwrap();
        assert_eq!(capacity(), 0);
        assert!(cache.state.lock().unwrap().payload(pool, &frame).is_none());
    }
}
