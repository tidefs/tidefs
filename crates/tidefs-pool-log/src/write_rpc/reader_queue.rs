// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One read-only export pin in addition to the per-read and per-receive pins.
use super::*;
use tidefs_delegation_rpc::{Access, GrantOffer, Holder, Use};
#[must_use = "dropping a live reader attachment strands its device pin"]
pub struct ReaderQueue<'a> {
    pin: Use<'a>,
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
    ) -> io::Result<ReaderQueue<'a>> {
        self.check_read_offer(h, o)?;
        let (pin, view) = h.begin_read_view(o.serial).map_err(|_| denied())?;
        if view != o.view {
            pin.complete().map_err(|_| denied())?;
            return Err(denied());
        }
        Ok(ReaderQueue { pin })
    }
}
impl ReaderQueue<'_> {
    /// End an unused attachment pin. The caller must know that neither
    /// carrier allocation nor a backend read could have been attempted.
    pub fn finish_unused(self) -> io::Result<()> {
        self.pin.complete().map_err(|_| denied())
    }

    pub fn finish_quiesced(self, confirm: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        confirm()?;
        self.pin.retire_and_complete().map_err(|_| denied())
    }
}
