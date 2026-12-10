// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Recovery of one saved operand. An applied receipt is immutable; its
//! absence on any number of replicas is not proof that the write failed.
use super::*;
impl BlockQueue<'_> {
    async fn find_receipt(&mut self, first: u64) -> io::Result<Option<(u64, WriteOutcome)>> {
        for id in self.client.route_slots(first)? {
            match self.reconcile(id).await {
                Ok(Some(o)) => return Ok(Some((id, o))),
                Ok(None) => (),
                Err(e) if interrupted(&e) => (),
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }
    /// Resume the existing operand, including after cancellation. Check every
    /// receipt route before considering a resend to the specified data voter.
    pub async fn retry(&mut self, id: u64) -> io::Result<WriteOutcome> {
        if let Some((_, outcome)) = self.find_receipt(id).await? {
            return Ok(outcome);
        }
        self.submit_saved(id).await
    }
    /// Stage one block. Within the device write budget, reconcile a lost
    /// reply and, if still open, resume only the exact saved operand. Timeout
    /// or cancellation leaves that operand pending, not a reusable tag.
    pub async fn write_routed(
        &mut self,
        first: u64,
        block: usize,
        bytes: &[u8],
    ) -> io::Result<(u64, WriteOutcome)> {
        let slots = self.client.route_slots(first)?;
        self.stage(block, bytes)?;
        tokio::time::timeout(std::time::Duration::from_secs(22), async {
            loop {
                match self.route_saved(slots.clone()).await {
                    Err(e) if self.pending() && interrupted(&e) => {
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                    other => return other,
                }
            }
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
    async fn route_saved(&mut self, slots: impl Iterator<Item = u64>) -> io::Result<(u64, WriteOutcome)> {
        let mut last = io::Error::from(io::ErrorKind::WouldBlock);
        for id in slots {
            match self.submit_saved(id).await {
                Ok(o) => return Ok((id, o)),
                Err(e) if self.pending() && interrupted(&e) => last = e,
                Err(e) => return Err(e),
            }
            if let Some(hit) = self.find_receipt(id).await? {
                return Ok(hit);
            }
        }
        Err(last)
    }
}
