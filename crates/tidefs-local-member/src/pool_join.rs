// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous file transport. The port supplies clock observations, never a
//! placement, root, completion status of its choosing, or mutable file session.
use crate::{
    CompletionRecord, CompletionTransfer, Error, JoinRegistration, JoinStatus, LocalReceipt,
    ReceiptOffer, ReceiptSession, VerifyInput, VerifyOffer, WriteBinding,
};
use std::{io, num::NonZeroU64};

/// One edge, in order: held output, sampled input, and resulting output.
pub struct JoinEdge {
    pub before: VerifyOffer,
    pub sampled: VerifyInput,
    pub after: VerifyOffer,
}

/// Trusted synchronous port for a private regular-file Join slot. Implementations
/// must report actual transfers, not predictions. No DMA or background access:
/// the port and its slot belong exclusively to this pool for their lifetime.
/// If a callback unwinds during a confirmed append, the unwind propagates.
/// Catching it does not restore the writer; drop the writer and reopen the pool.
/// Dropping a pool is not an acknowledgement that a physical device drained.
pub trait FileJoinPort: Send + Sync {
    fn arm(&mut self, owner: NonZeroU64) -> io::Result<()>;
    fn write_word(&mut self, owner: NonZeroU64, address: u16, data: u32) -> io::Result<()>;
    fn read_word(&mut self, owner: NonZeroU64, address: u16) -> io::Result<u32>;
    fn start(&mut self, head: &JoinRegistration) -> io::Result<JoinEdge>;
    fn receipt(&mut self, head: ReceiptOffer) -> io::Result<(JoinEdge, bool)>;
    /// Clock the participant until it offers a completion. Read callbacks are
    /// bounded to this operation's registered, immutable staging page.
    fn run(
        &mut self,
        read: &mut dyn FnMut(u128, u64) -> Result<[u8; 32], Error>,
    ) -> Result<(), Error>;
    fn take(
        &mut self,
        owner: NonZeroU64,
        position: u64,
    ) -> io::Result<(JoinEdge, CompletionRecord)>;
}

fn control(offer: &VerifyOffer) -> u8 {
    (offer[48] >> 3) & 15
}

pub(crate) fn finish(
    port: &mut dyn FileJoinPort,
    s: &mut ReceiptSession,
    b: &WriteBinding,
    local: &LocalReceipt,
) -> Result<(), Error> {
    let (owner, end) = s.command_publication()?;
    port.write_word(owner, 0x050, end as u32)?;
    port.write_word(owner, 0x054, (end >> 32) as u32)?;
    let pos = s.read_command_consumer(|id, a| port.read_word(id, a))?;
    let head = s.command_at(pos)?.ok_or(Error::InvalidJoinCommand)?;
    let edge = port.start(&head)?;
    s.observe_rtl_start(
        head.record(),
        control(&edge.before),
        &edge.sampled,
        control(&edge.after),
        |id, a| port.read_word(id, a),
    )?;
    s.post_receipt(b, local)?;
    let (_, end) = s.receipt_publication()?;
    port.write_word(owner, 0x090, end as u32)?;
    port.write_word(owner, 0x094, (end >> 32) as u32)?;
    let rx = s.receipt_head()?.ok_or(Error::InvalidReceiptTransfer)?;
    let (edge, taken) = port.receipt(rx)?;
    s.observe_rtl_receipt(b, rx.position, &edge.before, &edge.sampled, taken)?;
    if s.read_receipt_consumer(|id, a| port.read_word(id, a))? != s.receipt_positions().consumer {
        return Err(Error::InvalidReceiptTransfer);
    }
    port.run(&mut |tag, address| s.read_staging_beat(tag, address))?;
    let (_, position) = s.completion_destination(b)?;
    let (edge, record) = port.take(owner, position)?;
    s.observe_rtl_completion(
        b,
        CompletionTransfer {
            position,
            before: &edge.before,
            sampled: &edge.sampled,
            after: &edge.after,
            record: &record,
        },
        |id, a| port.read_word(id, a),
    )?;
    let done = s.poll_completion()?.ok_or(Error::InvalidJoinCompletion)?;
    if done.binding != *b {
        return Err(Error::ReceiptBindingMismatch);
    }
    if done.status != JoinStatus::StableLocal {
        return Err(Error::JoinFailed(done.status));
    }
    if done.digest() != &b.placement.frame.digest {
        return Err(Error::InvalidJoinCompletion);
    }
    s.acknowledge_completions(|id, a, data| port.write_word(id, a, data))?;
    s.confirm_completion_credit(|id, a| port.read_word(id, a))
}
