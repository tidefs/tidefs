// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Assemble a read from immutable frames even if they never coexist in cache.
use super::*;
#[must_use = "capture all required frames, or discard the private read"]
pub struct InlineAssembly<'a> {
    staged: PreparedRead<'a>,
    range: InlineRange,
    missing: VecDeque<FrameRef>,
}
impl CacheState {
    // Copy only the overlap named by the pinned map, never by ordinal alone.
    fn capture_slice(&self, range: InlineRange, bytes: &mut [u8], r: &FrameRef) -> bool {
        let Some(e) = self
            .frames
            .iter()
            .find(|e| e.pool == range.scope.pool && e.frame == *r)
        else {
            return false;
        };
        inline::copy_overlap(range, bytes, r, &e.data);
        true
    }
}
impl<'a> InlineFill<'a> {
    /// Keep the original read pin. Only a complete checked map can identify
    /// holes. Snapshot already cached slices before fetching a missing frame:
    /// fetching it may evict a later piece of this very read.
    pub fn assemble(mut self) -> Result<InlineAssembly<'a>, CacheReadError> {
        let q = self.range;
        let s = self
            .staged
            .cache
            .state
            .lock()
            .map_err(|_| CacheReadError::Poisoned)?;
        let m = s
            .map
            .as_ref()
            .filter(|m| m.matches(q.scope, q.view))
            .ok_or(CacheReadError::WrongView)?;
        self.staged.bytes.fill(0);
        let missing = m
            .touched(q)
            .filter(|r| !s.capture_slice(q, &mut self.staged.bytes, r))
            .copied()
            .collect();
        drop(s);
        Ok(InlineAssembly {
            staged: self.staged,
            range: q,
            missing,
        })
    }
}
impl<'a> InlineAssembly<'a> {
    /// Recheck all pending slices before choosing a demand: an independent
    /// fill may have arrived, and fetching its neighbour could evict it.
    /// Nothing is posted under the cache or grant lock.
    pub fn next_frame(&mut self) -> Result<Option<FrameRef>, CacheReadError> {
        if self.missing.is_empty() {
            return Ok(None);
        }
        let state = self
            .staged
            .cache
            .state
            .lock()
            .map_err(|_| CacheReadError::Poisoned)?;
        let pin = self.staged.pin.as_ref().expect("pin until drop");
        Ok(pin.publish_read(|| {
            self.missing
                .retain(|r| !state.capture_slice(self.range, &mut self.staged.bytes, r));
            self.missing.front().copied()
        })?)
    }
    /// The fetch callback cannot supply bytes or mark a frame ready. Only
    /// the cache entry for this pool and full map-selected reference counts.
    pub fn capture(&mut self) -> Result<(), CacheReadError> {
        let r = *self.missing.front().ok_or(CacheReadError::Range)?;
        let s = self
            .staged
            .cache
            .state
            .lock()
            .map_err(|_| CacheReadError::Poisoned)?;
        if !s.capture_slice(self.range, &mut self.staged.bytes, &r) {
            // A miss alone is recoverable; a retired read must not be reported
            // as cache pressure. Hits still check the gate at final publication.
            self.staged
                .pin
                .as_ref()
                .expect("pin until drop")
                .publish_read(|| ())?;
            return Err(CacheReadError::NotCached);
        }
        self.missing.pop_front();
        Ok(())
    }
    /// Capturing the last frame grants no right to publish after recall.
    pub fn finish(self) -> Result<PreparedRead<'a>, CacheReadError> {
        if !self.missing.is_empty() {
            return Err(CacheReadError::NotCached);
        }
        Ok(self.staged)
    }
}
