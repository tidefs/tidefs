// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One read-only export pin in addition to the per-read and per-receive pins.
use super::*;
use tidefs_canonical_frame::FrameRef;
use tidefs_delegation_rpc::{
    Access, CacheReadError, GrantOffer, Holder, InlineLookup, PreparedRead, Use, VolumeCache,
    INLINE_BLOCK_BYTES as BLOCK,
};
#[must_use = "dropping a live reader attachment strands its device pin"]
pub struct ReaderQueue<'a> {
    pin: Use<'a>,
    h: &'a Holder,
    o: GrantOffer,
    cache: &'a VolumeCache,
}
impl Client {
    pub(super) fn check_read_offer(&self, h: &Holder, o: GrantOffer) -> io::Result<()> {
        if self.holder_scope(h)? != o.scope || o.mode != Access::Read {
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
        let (pin, view) = h.begin_read_view(o.serial).map_err(|_| denied())?;
        if view != o.view {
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
        fetch: impl FnMut(FrameRef) -> io::Result<()>,
    ) -> io::Result<()> {
        self.read_if_available(block, dst, fetch)?
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }
    /// After a nonfatal fill attempt, capture the exact frame from the cache.
    /// `Ok(None)` leaves `dst` unchanged. An error from the callback aborts
    /// the request even if another reader has filled the frame.
    pub fn read_if_available(
        &self,
        block: usize,
        dst: &mut [u8],
        fetch: impl FnMut(FrameRef) -> io::Result<()>,
    ) -> io::Result<Option<()>> {
        if dst.len() != BLOCK {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.prepare_if_available(block, fetch)?
            .map(|r| r.publish(dst))
            .transpose()
            .map_err(read::cache_err)
    }
    /// As `read_if_available`, but return the assembled block without copying it.
    pub fn read_owned_if_available(
        &self,
        block: usize,
        fetch: impl FnMut(FrameRef) -> io::Result<()>,
    ) -> io::Result<Option<Vec<u8>>> {
        self.prepare_if_available(block, fetch)?
            .map(PreparedRead::publish_owned)
            .transpose()
            .map_err(read::cache_err)
    }
    fn prepare_if_available(
        &self,
        block: usize,
        mut fetch: impl FnMut(FrameRef) -> io::Result<()>,
    ) -> io::Result<Option<PreparedRead<'_>>> {
        if block >= crate::VOLUME_BYTES as usize / BLOCK {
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
                    fetch(r)?;
                    // A concurrent fill can install or evict this exact frame
                    // before capture. The fetch outcome proves no residency.
                    match assembly.capture() {
                        Ok(()) => (),
                        Err(CacheReadError::NotCached) => return Ok(None),
                        Err(e) => return Err(read::cache_err(e)),
                    }
                }
                assembly.finish().map_err(read::cache_err)?
            }
        };
        Ok(Some(result))
    }
    pub fn finish_quiesced(self, confirm: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        confirm()?;
        self.pin.retire_and_complete().map_err(|_| denied())
    }
}
