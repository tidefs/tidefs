// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One read-only export pin in addition to the per-read and per-receive pins.
use super::*;
use tidefs_canonical_frame::FrameRef;
use tidefs_delegation_rpc::{
    Access, CacheReadError, GrantOffer, Holder, InlineLookup, Use, VolumeCache,
    INLINE_BLOCK_BYTES as BLOCK,
};
/// A fetch never delivers application bytes. Only capture from the verified
/// cache can satisfy it. Unavailable means this route supplied no frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameAvailability {
    CheckCache,
    Unavailable,
}
#[must_use = "dropping a live reader attachment strands its device pin"]
pub struct ReaderQueue<'a> {
    pin: Use<'a>,
    h: &'a Holder,
    o: GrantOffer,
    cache: &'a VolumeCache,
}
impl Client {
    pub(super) fn check_read_offer(&self, h: &Holder, o: GrantOffer) -> io::Result<()> {
        let (s, leaf) = h.principal();
        if !self.domain.has_volume()
            || (s.pool, s.dataset, leaf) != (self.domain.pool, self.domain.dataset, &self.leaf)
            || o.scope != s
            || o.mode != Access::Read
        {
            return Err(denied());
        }
        Ok(())
    }
    pub fn attach_reader_queue<'a>(
        &self,
        h: &'a Holder,
        o: GrantOffer,
        cache: &'a VolumeCache,
    ) -> io::Result<ReaderQueue<'a>> {
        self.check_read_offer(h, o)?;
        let pin = h.begin(o.serial, Access::Read).map_err(|_| denied())?;
        if pin.read_view() != Some(o.view) {
            pin.complete().map_err(|_| denied())?;
            return Err(denied());
        }
        Ok(ReaderQueue { pin, h, o, cache })
    }
}
impl ReaderQueue<'_> {
    pub fn read(
        &self,
        block: usize,
        dst: &mut [u8],
        mut fetch: impl FnMut(FrameRef) -> io::Result<()>,
    ) -> io::Result<()> {
        self.read_if_available(block, dst, |r| {
            fetch(r).map(|()| FrameAvailability::CheckCache)
        })?
        .ok_or_else(|| io::ErrorKind::NotFound.into())
    }
    /// None means a selected frame was unavailable. Drop the private assembly
    /// without touching dst. Every later request starts again at the grant gate.
    pub fn read_if_available(
        &self,
        block: usize,
        dst: &mut [u8],
        mut fetch: impl FnMut(FrameRef) -> io::Result<FrameAvailability>,
    ) -> io::Result<Option<()>> {
        if dst.len() != BLOCK || block >= crate::VOLUME_BYTES as usize / BLOCK {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let result = match self
            .cache
            .inline(self.h, self.o.serial, (block * BLOCK) as u64, BLOCK)
            .map_err(read::cache_err)?
        {
            InlineLookup::Hit(r) => r,
            InlineLookup::Miss(m) => {
                let mut assembly = m.assemble().map_err(read::cache_err)?;
                while let Some(r) = assembly.next_frame().map_err(read::cache_err)? {
                    let availability = fetch(r)?;
                    // A checked-absent peer cannot supply this frame, but an
                    // independent fill may already have installed it locally.
                    match assembly.capture() {
                        Ok(()) => (),
                        Err(CacheReadError::NotCached)
                            if availability == FrameAvailability::Unavailable =>
                        {
                            return Ok(None)
                        }
                        Err(CacheReadError::NotCached) => {
                            return Err(io::ErrorKind::NotFound.into())
                        }
                        Err(e) => return Err(read::cache_err(e)),
                    }
                }
                assembly.finish().map_err(read::cache_err)?
            }
        };
        result.publish(dst).map(Some).map_err(read::cache_err)
    }
    pub fn finish_quiesced(self, confirm: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        confirm()?;
        self.pin.retire_and_complete().map_err(|_| denied())
    }
}
