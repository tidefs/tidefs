// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One read-only export pin in addition to the per-read and per-receive pins.
use super::*;
use tidefs_canonical_frame::FrameRef;
use tidefs_delegation_rpc::Access;
use tidefs_delegation_rpc::{
    GrantOffer, Holder, InlineLookup, Use, VolumeCache, INLINE_BLOCK_BYTES as BLOCK,
};
#[must_use = "dropping a live reader attachment strands its device pin"]
pub struct ReaderQueue<'a> {
    pin: Use<'a>,
    h: &'a Holder,
    o: GrantOffer,
    cache: &'a VolumeCache,
}
impl Client {
    pub fn attach_reader_queue<'a>(
        &self,
        h: &'a Holder,
        o: GrantOffer,
        cache: &'a VolumeCache,
    ) -> io::Result<ReaderQueue<'a>> {
        let (s, leaf) = h.principal();
        if !self.domain.has_volume()
            || (s.pool, s.dataset, leaf) != (self.domain.pool, self.domain.dataset, &self.leaf)
            || o.scope != s
            || o.mode != Access::Read
        {
            return Err(denied());
        }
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
        if dst.len() != BLOCK || block >= crate::VOLUME_BYTES as usize / BLOCK {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let lookup = || {
            self.cache
                .inline(self.h, self.o.serial, (block * BLOCK) as u64, BLOCK)
                .map_err(read::cache_err)
        };
        let result = match lookup()? {
            InlineLookup::Hit(r) => r,
            InlineLookup::Miss(m) => {
                let frames = m.missing_frames().map_err(read::cache_err)?;
                drop(m);
                for r in frames {
                    fetch(r)?;
                }
                let InlineLookup::Hit(r) = lookup()? else {
                    return Err(io::ErrorKind::NotFound.into());
                };
                r
            }
        };
        result.publish(dst).map_err(read::cache_err)
    }
    pub fn finish_quiesced(self, confirm: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        confirm()?;
        self.pin.retire_and_complete().map_err(|_| denied())
    }
}
