// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Assemble a read from immutable frames even if they never coexist in cache.
use super::*;
#[must_use = "capture all required frames, or discard the private read"]
pub struct InlineAssembly<'a> {
    staged: PreparedRead<'a>,
    range: InlineRange,
    missing: VecDeque<FrameRef>,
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
        let mut missing = VecDeque::new();
        for r in m.touched(q) {
            if let Some(e) = s
                .frames
                .iter()
                .find(|e| e.pool == q.scope.pool && e.frame == *r)
            {
                inline::copy_overlap(q, &mut self.staged.bytes, r, &e.data)
            } else {
                missing.push_back(*r)
            }
        }
        drop(s);
        Ok(InlineAssembly {
            staged: self.staged,
            range: q,
            missing,
        })
    }
}
impl<'a> InlineAssembly<'a> {
    /// Select a demand only while the original read grant is open. Do not
    /// hold the gate during a fetch: the peer must still check its own pin at
    /// submission and completion, and the block must pass its final check.
    pub fn next_frame(&self) -> Result<Option<FrameRef>, CacheReadError> {
        let Some(&r) = self.missing.front() else {
            return Ok(None);
        };
        Ok(self
            .staged
            .pin
            .as_ref()
            .expect("pin until drop")
            .publish_read(|| Some(r))?)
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
        let e = s
            .frames
            .iter()
            .find(|e| e.pool == self.range.scope.pool && e.frame == r)
            .ok_or(CacheReadError::NotCached)?;
        inline::copy_overlap(self.range, &mut self.staged.bytes, &r, &e.data);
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
