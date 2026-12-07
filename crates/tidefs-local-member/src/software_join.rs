// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Locked file pool writer. The default Join runs in software; a pool with a
//! private clocked file port uses the same storage and transaction authority.
use super::*;
use crate::{RootSet, RootStamp};
use std::{
    ops::Deref,
    sync::atomic::{AtomicU64, Ordering},
};
use tidefs_canonical_frame::verify_with_digest;

/// An immutable borrow allows normal reads and allocation preflight. There
/// is deliberately no DerefMut: pooled writes cannot bypass the participant.
pub(crate) struct JoinedMember {
    session: ReceiptSession,
    port: Option<Box<dyn crate::FileJoinPort>>,
    #[cfg(test)]
    pub(crate) corrupt_next_delivery: bool,
}
impl Deref for JoinedMember {
    type Target = FreshMember;
    fn deref(&self) -> &Self::Target {
        &self.session.writer
    }
}

// Once the file confirms an append, a failed or unwound Join must fence
// its writer. An empty completion ring is not a transaction outcome.
struct PendingJoin<'a> {
    writer: &'a mut JoinedMember,
    complete: bool,
}
impl Drop for PendingJoin<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.writer.fence();
        }
    }
}

// Capture only the command identity relevant to receipt matching. The full
// command (including its handle and address) is checked against the trusted
// registration before reading the frame. Do not compare a receipt to itself.
struct VerifiedJoin {
    ids: [u8; 24],
    handle: [u8; 8],
    digest: [u8; 32],
}
impl VerifiedJoin {
    fn capture(cmd: &JoinCommand, digest: [u8; 32]) -> Self {
        let mut ids = [0; 24];
        ids[..16].copy_from_slice(&cmd[8..24]);
        ids[16..].copy_from_slice(&cmd[104..112]);
        Self {
            ids,
            handle: cmd[112..120].try_into().unwrap(),
            digest,
        }
    }
    fn accepts(&self, record: &[u8; 64]) -> bool {
        record[..24] == self.ids && record[24..32] == self.handle && record[32..] == self.digest
    }
}

impl JoinedMember {
    pub(crate) fn incarnation(&self) -> NonZeroU64 {
        self.session.id
    }

    pub(crate) fn new(writer: FreshMember) -> Result<Self, Error> {
        // IDs are scoped to private in-process queues. No other process or
        // previous incarnation can post here. This is not a board session ID.
        static LAST: AtomicU64 = AtomicU64::new(0);
        let prior = LAST
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Error::ReceiptIdExhausted)?;
        Ok(Self {
            port: None,
            session: writer.receipt_session(NonZeroU64::new(prior + 1).unwrap())?,
            #[cfg(test)]
            corrupt_next_delivery: false,
        })
    }

    pub(crate) fn with_port(
        writer: FreshMember,
        mut port: Box<dyn crate::FileJoinPort>,
    ) -> Result<Self, Error> {
        let mut member = Self::new(writer)?;
        port.arm(member.session.id)?;
        member.port = Some(port);
        Ok(member)
    }

    pub(crate) fn install_free_slots(&mut self, slots: Vec<u64>) -> Result<(), Error> {
        self.require_writer()?;
        if !self.session.drained() {
            self.fence();
            return Err(Error::ReceiptUnavailable);
        }
        self.session.writer.recycled = slots;
        Ok(())
    }
    pub(crate) fn fence(&mut self) {
        self.session.writer.fenced = true;
    }
    /// Never acknowledge a barrier with a Join still in flight. All canonical
    /// pool mutations are synchronous; there is no background work to drive.
    fn sync_backing(&self) -> Result<(), Error> {
        if !self.session.drained() {
            return Err(Error::ReceiptUnavailable);
        }
        Ok(self.reader().file.sync_all()?)
    }
    /// One drained Join, one file-wide sync, then the verified held view. The
    /// target can refuse the view, but cannot supply another root receipt.
    pub(crate) fn sync_held(
        &mut self,
        validate: impl FnOnce(&crate::PoolView<'_>) -> Result<(), Error>,
    ) -> Result<RootStamp, Error> {
        include!("joined_barrier.inc")
    }
    pub(crate) fn publish_root(&mut self, roots: RootSet) -> Result<RootStamp, Error> {
        self.require_writer()?;
        if !self.session.drained() {
            self.fence();
            return Err(Error::ReceiptUnavailable);
        }
        self.session.writer.publish_root(roots)
    }

    /// Only a stable, polled Join for this exact placement can be referenced
    /// by the pool transaction. No receipt is made from the frame hash.
    pub(crate) fn persist_frame(
        &mut self,
        key: FrameKey,
        payload: &[u8],
    ) -> Result<FramePlacement, Error> {
        self.require_writer()?;
        let prepared = self.session.prepare(key, payload)?;
        let binding = prepared.binding();
        let confirmation = prepared.submit().persist()?;
        let mut pending = PendingJoin {
            writer: self,
            complete: false,
        };
        let writer = &mut *pending.writer;
        let placement = match &mut writer.port {
            Some(port) => {
                crate::pool_join::finish(
                    port.as_mut(),
                    &mut writer.session,
                    &binding,
                    &confirmation,
                )?;
                binding.placement
            }
            None => writer.finish_join(binding, confirmation)?,
        };
        pending.complete = true;
        Ok(placement)
    }

    fn finish_join(
        &mut self,
        binding: WriteBinding,
        confirmation: LocalReceipt,
    ) -> Result<FramePlacement, Error> {
        let s = &mut self.session;
        let cmd = s.command_head()?.ok_or(Error::InvalidJoinCommand)?;
        let i = s.command_index(&cmd)?;
        let slot = &s.slots[i];
        s.require_head(slot, &cmd)?;
        if slot.submitted != binding
            || slot.state != ReceiptState::AwaitingAdmission
            || slot.abort_requested
        {
            return Err(Error::ReceiptBindingMismatch);
        }
        let (_, actual) = verify_with_digest(&slot.submitted.placement.frame, &slot.image[..])?;
        let verified = VerifiedJoin::capture(&cmd, actual);
        s.admit(i);
        s.post_receipt(&binding, &confirmation)?;
        let offered = s.receipt_head()?.ok_or(Error::InvalidReceiptTransfer)?;
        #[cfg(test)]
        let offered = {
            let mut offered = offered;
            if std::mem::take(&mut self.corrupt_next_delivery) {
                offered.record[24] ^= 1;
            }
            offered
        };
        if !verified.accepts(&offered.record) {
            return Err(Error::InvalidReceiptTransfer);
        }
        s.receipts.advance(false);
        s.retire(i, JoinStatus::StableLocal, actual);
        let done = s.poll_completion()?.ok_or(Error::InvalidJoinCompletion)?;
        if done.binding != binding
            || done.status != JoinStatus::StableLocal
            || *done.digest() != actual
        {
            return Err(Error::InvalidJoinCompletion);
        }
        Ok(done.binding.placement)
    }
}

#[cfg(test)]
mod barrier_tests {
    use super::*;
    use tidefs_canonical_frame::{DatasetId, Kind, ObjectId};
    #[test]
    fn submitted_command_cannot_yield_a_flush_stamp() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = crate::MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let raw =
            FreshMember::create_new(&path, id, 2 * crate::LABEL_AREA_BYTES + 4 * crate::BLOCK)
                .unwrap();
        let mut writer = JoinedMember::new(raw).unwrap();
        let key = FrameKey {
            kind: Kind::Data,
            object: ObjectId([3; 16]),
            version: 1,
            ordinal: 0,
            dataset: DatasetId([4; 16]),
        };
        let _submitted = writer.session.prepare(key, b"waiting").unwrap().submit();
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(
            writer.sync_held(|_| panic!("target called before Join drained")),
            Err(Error::ReceiptUnavailable)
        ));
        assert!(matches!(
            writer.sync_held(|_| panic!("fenced target")),
            Err(Error::WriterFenced)
        ));
        assert!(std::fs::read(&path).unwrap() == before);
    }
}
