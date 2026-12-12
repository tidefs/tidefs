// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Locked file pool writer. The default Join runs in software; a pool with a
//! private clocked file port uses the same storage and transaction authority.
use super::*;
use crate::{RootSet, RootStamp, BLOCK};
use std::{
    ops::Deref,
    sync::atomic::{AtomicU64, Ordering},
};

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
// registration. Match the offered receipt against that registration, not
// against the bytes in the file receipt FIFO.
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

/// Private construction scope for the dependencies of one root publication.
/// `stage` returns only a proposed reference, for encoding dependent leaves.
/// The borrowing scope cannot publish a root until every Join has completed.
pub(crate) struct SoftwareBatch<'a> {
    pending: PendingJoin<'a>,
    expected: usize,
}
impl SoftwareBatch<'_> {
    pub(crate) fn stage(&mut self, key: FrameKey, payload: &[u8]) -> Result<FramePlacement, Error> {
        let s = &mut self.pending.writer.session;
        if s.slots.len() == self.expected {
            return Err(Error::ReceiptSlotsFull);
        }
        let prepared = s.prepare(key, payload)?;
        let binding = prepared.binding();
        let _ = prepared.submit();
        // Reserve once while the exclusive, non-publishing scope owns the cursor.
        // Even an unwound batch cannot return these grants to the live writer.
        s.writer.consume_slot(binding.placement.offset);
        Ok(binding.placement)
    }

    pub(crate) fn allocator_frontier(&self) -> u64 {
        let writer = &self.pending.writer.session.writer;
        writer.next + if writer.recycled.is_empty() { BLOCK } else { 0 }
    }

    pub(crate) fn publish(mut self, roots: RootSet) -> Result<RootStamp, Error> {
        let writer = &self.pending.writer.session.writer;
        if writer.member.layout.format != crate::MemberFormat::Replayable {
            self.finish_with(File::sync_all)?;
            return self.pending.writer.publish_root(roots);
        }
        let seal = writer.draft_root(roots)?;
        let stamp = seal.stamp();
        let reader = &writer.member;
        // This is the only carried root leaf in a volume edit. Its bytes
        // were authenticated by begin_edit and it may not overlap the batch.
        reader.verify_frame(&roots.lifecycle)?;
        let encoded = seal.bind(
            self.pending
                .writer
                .session
                .slots
                .iter()
                .map(|slot| (slot.submitted.placement, &*slot.image)),
        );
        let backup = reader.layout.backup();
        // persist_software_batch writes every new frame first, and publishes
        // neither their Join receipts nor the head before this sync and readback.
        self.finish_with(|file| encoded.write(file, backup))?;
        self.pending.writer.session.writer.head = Some((stamp, roots));
        Ok(stamp)
    }

    fn finish_with(&mut self, sync: impl FnOnce(&File) -> io::Result<()>) -> Result<(), Error> {
        let writer = &mut *self.pending.writer;
        if writer.session.slots.len() != self.expected {
            return Err(Error::ReceiptBindingMismatch);
        }
        let confirmations = writer.session.persist_software_batch(sync)?;
        for (binding, receipt) in confirmations {
            writer.finish_join(binding, receipt)?;
        }
        if !writer.session.drained() {
            return Err(Error::ReceiptUnavailable);
        }
        self.pending.complete = true;
        Ok(())
    }
}

impl JoinedMember {
    pub(crate) fn prepare_takeover(
        &mut self,
        scanned: &crate::root::RetainedRoots,
    ) -> Result<(), Error> {
        self.session.writer.member.prepare_takeover(scanned)
    }

    pub(crate) fn finish_cold_reads(&mut self) {
        self.session.writer.member.replay_frames = false;
    }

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
        if writer.member.layout.format == crate::MemberFormat::Replayable {
            return Err(Error::UnsupportedBacking);
        }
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
    fn settle_held(&self, volume: bool) -> Result<(), Error> {
        if !self.session.drained() {
            return Err(Error::ReceiptUnavailable);
        }
        // Exclusive software writes on the plain local member have already
        // synced and verified every frame and both root mirrors before
        // returning. Unconfirmed writes fence this owner. FLUSH still reads
        // the held chain and verifies the volume before returning its receipt.
        let plain_local = matches!(
            self.reader().layout.format,
            crate::MemberFormat::AppendOnly
                | crate::MemberFormat::Reclaimable
                | crate::MemberFormat::Replayable
        );
        include!("held_needs_sync.inc");
        Ok(())
    }
    /// A target may refuse the verified view, but cannot supply another root.
    pub(crate) fn sync_held(
        &mut self,
        validate: impl FnOnce(&crate::PoolView<'_>) -> Result<(), Error>,
    ) -> Result<RootStamp, Error> {
        self.sync_held_for(false, validate)
    }
    pub(crate) fn sync_held_volume(
        &mut self,
        validate: impl FnOnce(&crate::PoolView<'_>) -> Result<(), Error>,
    ) -> Result<RootStamp, Error> {
        self.sync_held_for(true, validate)
    }
    fn sync_held_for(
        &mut self,
        volume: bool,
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

    pub(crate) fn can_batch(&self, frames: usize) -> bool {
        (1..=self.session.credits).contains(&frames)
            && self.port.is_none()
            && self.session.drained()
    }

    pub(crate) fn filesystem_batch(&mut self, frames: usize) -> Result<SoftwareBatch<'_>, Error> {
        let writer = &mut self.session.writer;
        if writer.member.format() == crate::MemberFormat::AppendOnly {
            writer
                .filesystem_window
                .as_mut()
                .ok_or(Error::InvalidAllocation)?
                .begin_edit(writer.next);
        }
        Ok(self.software_batch(frames))
    }

    pub(crate) fn software_batch(&mut self, frames: usize) -> SoftwareBatch<'_> {
        assert!(self.can_batch(frames));
        SoftwareBatch {
            pending: PendingJoin {
                writer: self,
                complete: false,
            },
            expected: frames,
        }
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
        // The private slot still owns the sealed bytes that produced this
        // digest. Only their exact sync/readback receipt can confirm it.
        let actual = include!("software_join_digest.inc");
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
    fn software_join_refuses_a_genuine_receipt_for_another_operation_before_admission() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = crate::MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let raw =
            FreshMember::create_new(&path, id, 2 * crate::LABEL_AREA_BYTES + 4 * BLOCK).unwrap();
        let mut writer = JoinedMember::new(raw).unwrap();
        let key = FrameKey {
            kind: Kind::Data,
            object: ObjectId([3; 16]),
            version: 1,
            ordinal: 0,
            dataset: DatasetId([4; 16]),
        };
        {
            let mut batch = writer.software_batch(2);
            batch.stage(key, b"first").unwrap();
            batch
                .stage(FrameKey { ordinal: 1, ..key }, b"second")
                .unwrap();
            let joined = &mut *batch.pending.writer;
            let mut confirmations = joined
                .session
                .persist_software_batch(File::sync_all)
                .unwrap();
            let (_, wrong) = confirmations.pop().unwrap();
            let (first, _) = confirmations.pop().unwrap();
            let cmd = joined.session.command_head().unwrap().unwrap();
            assert!(matches!(
                joined.finish_join(first, wrong),
                Err(Error::ReceiptBindingMismatch)
            ));
            assert_eq!(joined.session.command_head().unwrap(), Some(cmd));
            assert!(joined.session.receipt_head().unwrap().is_none());
            assert!(joined.session.poll_completion().unwrap().is_none());
        }
        assert!(matches!(writer.require_writer(), Err(Error::WriterFenced)));
    }

    #[test]
    fn batch_sets_no_stable_receipt_on_unconfirmed_file_bytes() {
        use std::os::unix::fs::FileExt;
        for bad_readback in [false, true] {
            let t = tempfile::tempdir().unwrap();
            let path = t.path().join("member");
            let id = crate::MemberIdentity {
                pool: [7; 16],
                member: [8; 16],
            };
            let raw = FreshMember::create_new(&path, id, 2 * crate::LABEL_AREA_BYTES + 4 * BLOCK)
                .unwrap();
            let mut writer = JoinedMember::new(raw).unwrap();
            let key = FrameKey {
                kind: Kind::Data,
                object: ObjectId([3; 16]),
                version: 1,
                ordinal: 0,
                dataset: DatasetId([4; 16]),
            };
            let mut batch = writer.software_batch(2);
            let a = batch.stage(key, b"first").unwrap();
            let b = batch
                .stage(FrameKey { ordinal: 1, ..key }, b"second")
                .unwrap();
            assert_eq!(a.offset + BLOCK, b.offset);
            let err = batch.finish_with(|file| {
                // Both writes have issued; no readback/receipt has run yet.
                let mut seen = [0; FRAME_BYTES];
                file.read_exact_at(&mut seen, a.offset)?;
                tidefs_canonical_frame::verify(&a.frame, &seen).unwrap();
                file.read_exact_at(&mut seen, b.offset)?;
                tidefs_canonical_frame::verify(&b.frame, &seen).unwrap();
                if bad_readback {
                    file.write_all_at(
                        b"!",
                        b.offset + tidefs_canonical_frame::HEADER_BYTES as u64,
                    )?;
                    file.sync_all()
                } else {
                    Err(io::Error::other("lost barrier completion"))
                }
            });
            assert!(err.is_err());
            drop(batch);
            assert!(writer.session.receipt_head().unwrap().is_none());
            assert!(writer.session.poll_completion().unwrap().is_none());
            assert!(matches!(writer.require_writer(), Err(Error::WriterFenced)));
        }
    }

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
