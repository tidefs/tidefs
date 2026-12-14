// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One fixed block queue owns the writer pin from attach until device teardown.
//! No operation ID is recovered from a caller's tag or reused after an error.
use super::*;
use tidefs_delegation_rpc::{
    authority::{WriteOutcome, WriteStatus},
    GrantOffer, Holder, Use, VOLUME_BLOCK_BYTES,
};
#[must_use = "dropping a live block queue intentionally strands its holder pin"]
pub struct BlockQueue<'a> {
    client: &'a Client,
    holder: &'a Holder,
    pin: Use<'a>,
    offer: GrantOffer,
    root: [u8; 32],
    index: Nz,
    next: Option<Nz>,
    pending: Option<WriteRequest>,
    stopped: bool,
    failed_write: bool,
}
impl Client {
    pub fn attach_block_queue<'a>(
        &'a self,
        h: &'a Holder,
        o: GrantOffer,
    ) -> io::Result<BlockQueue<'a>> {
        self.holder_scope(h)?;
        let pin = h.attach_writer(o).map_err(|_| denied())?;
        Ok(BlockQueue {
            client: self,
            holder: h,
            pin,
            offer: o,
            root: o.view.root_digest,
            index: o.view.applied_index,
            next: Some(Nz::MIN),
            pending: None,
            stopped: false,
            failed_write: false,
        })
    }
}
impl BlockQueue<'_> {
    /// Verified domain capacity, in 4 KiB sectors.
    pub fn block_count(&self) -> u64 {
        self.client.domain.volume_bytes / VOLUME_BLOCK_BYTES as u64
    }

    fn offset(&self, block: usize, len: usize) -> io::Result<u64> {
        let at = u64::try_from(block)
            .ok()
            .and_then(|b| b.checked_mul(VOLUME_BLOCK_BYTES as u64));
        at.filter(|&at| len == VOLUME_BLOCK_BYTES && self.client.domain.io_range(at, len))
            .ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }
    fn idle(&self) -> io::Result<()> {
        if self.pending.is_some() {
            Err(io::ErrorKind::WouldBlock.into())
        } else if self.stopped {
            Err(denied())
        } else {
            Ok(())
        }
    }
    fn open(&self) -> io::Result<()> {
        self.idle()?;
        self.pin
            .publish_committed(self.root, &[], &mut [])
            .map_err(|_| denied())
    }
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub async fn read(&self, id: u64, block: usize, dst: &mut [u8]) -> io::Result<()> {
        let at = self.offset(block, dst.len())?;
        self.open()?;
        self.client
            .writer_read_round(id)?
            .read(&self.pin, self.offer.serial, self.root, at, dst)
            .await
    }
    /// Recheck the same committed root and pin at each candidate. Only an
    /// interrupted read may move to another slot; a bad reply is terminal.
    pub async fn read_routed(&self, first: u64, block: usize, dst: &mut [u8]) -> io::Result<u64> {
        let (slot, ()) = self
            .client
            .probe_read_roster(first, async |id| self.read(id, block, dst).await)
            .await?;
        Ok(slot)
    }
    /// Save the complete operand before any await. Cancellation or an ambiguous
    /// transport result leaves precisely this request eligible for recovery.
    pub async fn write(&mut self, id: u64, block: usize, bytes: &[u8]) -> io::Result<WriteOutcome> {
        index(id)?;
        self.stage(block, bytes)?;
        self.submit_saved(id).await
    }
    fn stage(&mut self, block: usize, bytes: &[u8]) -> io::Result<()> {
        let at = self.offset(block, bytes.len())?;
        self.open()?;
        let op = self
            .next
            .ok_or_else(|| io::Error::other("block operation ids exhausted"))?;
        let (s, leaf) = self.pin.principal();
        self.pending = Some(WriteRequest::from_peer(
            s,
            leaf,
            self.offer.serial,
            op,
            self.root,
            at,
            bytes,
        )?);
        self.next = op.get().checked_add(1).and_then(Nz::new);
        Ok(())
    }
    async fn submit_saved(&mut self, id: u64) -> io::Result<WriteOutcome> {
        // Another observer may have closed the gate during a receipt lookup.
        // Select the data RPC only for a still-open attachment.
        self.stopped |= self.pin.publish_committed(self.root, &[], &mut []).is_err();
        if self.stopped {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let r = self.client.write(id, self.operand()?).await?;
        self.settle(r)
    }
    fn operand(&self) -> io::Result<&WriteRequest> {
        self.pending
            .as_ref()
            .ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }
    /// Observe only. An absent, unavailable or mismatched receipt leaves the
    /// original write pending; even a matching receipt does not detach the device.
    pub async fn reconcile(&mut self, id: u64) -> io::Result<Option<WriteOutcome>> {
        let r = self.client.write_receipt(id, self.operand()?).await?;
        r.map(|reply| self.settle(reply)).transpose()
    }
    fn settle(&mut self, r: WriteReply) -> io::Result<WriteOutcome> {
        let o = r.outcome();
        if o.index <= self.index {
            return Err(io::Error::other("non-advancing block decision"));
        }
        self.pending = None;
        if o.status != WriteStatus::Written {
            self.failed_write = true;
            self.stopped = true;
            return Err(io::Error::other(format!(
                "block write refused: {:?}",
                o.status
            )));
        }
        self.root = o.root;
        self.index = o.index;
        Ok(o)
    }
    /// No write-back cache: every preceding write on this sole queue has already
    /// committed. A flush never resolves or ignores an unknown operation.
    pub fn flush(&self) -> io::Result<Nz> {
        self.open()?;
        Ok(self.index)
    }
    /// Local evidence only for final device teardown, not a guest flush or
    /// permission for more I/O. Recall does not undo a prior stable receipt.
    pub fn drained_receipt(&self) -> io::Result<Nz> {
        if self.pending() || self.failed_write {
            return Err(io::Error::other("unsettled or failed block write"));
        }
        Ok(self.index)
    }
    /// Observe (never initiate) recall. A stopped queue is not a drained device.
    pub async fn recalled(&mut self, id: u64) -> io::Result<bool> {
        match self
            .client
            .poll_recall(id, self.holder, self.offer.serial)
            .await?
        {
            RecallPoll::NoRecall => Ok(self.stopped),
            RecallPoll::Draining => {
                self.stopped = true;
                Ok(true)
            }
            RecallPoll::Ready(_) => Err(io::Error::other("attachment pin missing")),
        }
    }
    /// End the attachment pin only when the caller can exclude both carrier
    /// allocation and backend I/O. This does not reopen the writer offer.
    pub fn finish_unused(self) -> io::Result<()> {
        if self.next != Some(Nz::MIN) {
            return Err(denied());
        }
        self.pin.complete().map_err(|_| denied())
    }

    /// Call only after a clean kernel teardown. The callback must also confirm
    /// that external consumers can no longer expose old data. Either failure
    /// strands the lifetime pin; an RPC reply cannot discharge it.
    pub fn finish_quiesced(
        self,
        confirm_consumers_gone: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        self.drained_receipt()?;
        confirm_consumers_gone()?;
        self.pin.retire_and_complete().map_err(|_| denied())
    }
}

#[path = "block_routing.rs"]
mod routing;
