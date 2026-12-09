// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous storage adapter for the trusted receipt-ring producer. No DMA.
use super::{
    command,
    completion::{self, CompletionQueue, CompletionRecord},
    receipt_queue::ReceiptQueue,
    Error, FramePlacement, FreshMember, JoinCommand, JoinCompletion, JoinStatus, ReceiptOffer,
    ReceiptPositions,
};
use std::{fs::File, io, num::NonZeroU64};
use tidefs_canonical_frame::{FrameKey, Kind, FRAME_BYTES};

#[path = "software_join.rs"]
mod software;
pub(super) use software::{JoinedMember, SoftwareBatch};

// Host-side publication credits, not DMA or board slots. Keep a credit until
// the driver observes a terminal event, even after handing the bytes to it.
const RECEIPT_SLOTS: usize = 16;

/// Destination, bus samples and bytes of one synchronous completion write.
/// Preserve both edges before reading the producer registers.
pub struct CompletionTransfer<'a> {
    pub position: u64,
    pub before: &'a VerifyOffer,
    pub sampled: &'a VerifyInput,
    pub after: &'a VerifyOffer,
    pub record: &'a CompletionRecord,
}

struct Slot {
    page: usize,
    image: Box<[u8; FRAME_BYTES]>,
    submitted: WriteBinding,
    state: ReceiptState,
    abort_requested: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ReceiptState {
    AwaitingAdmission,
    Admitted,
    Queued,
    Presented,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Drain {
    Open,
    Sealed,
    Closed,
    Released,
}

/// The session authority supplies a fresh nonzero ID *after* draining old I/O.
/// A caller may not start a second incarnation under the same ID. Operation
/// numbers are local to this session and never wrap. Only one prepared write
/// may borrow its append-only member at a time.
pub struct ReceiptSession {
    // Own the locked writer. Dropping or forgetting a live session cannot
    // return this capability to the caller. Only a clean finish does that.
    writer: FreshMember,
    quarantined: bool,
    drain: Drain,
    id: NonZeroU64,
    watermark: u64,
    commands: command::CommandQueue,
    receipts: ReceiptQueue,
    completions: CompletionQueue,
    slots: Vec<Slot>,
    credits: usize,
}

/// Trusted host binding. Not a media receipt. The file adapter admits one
/// fixed topology (placement generation 1) and a 4 KiB extent. The separate
/// allocation generation in the physical placement is bound to the exact write.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WriteBinding {
    pub session: NonZeroU64,
    pub operation: NonZeroU64,
    pub ticket: NonZeroU64,
    pub handle: NonZeroU64,
    pub placement: FramePlacement,
    pub placement_generation: NonZeroU64,
}

/// Sampled input to the internal single-slot VerifyIO port, low bit first.
/// This is not a PCIe descriptor or a host MMIO interface.
pub type VerifyInput = [u8; 216];
/// 455 output bits of VerifyIO, least significant byte first. Bit 455 is padding.
pub type VerifyOffer = [u8; 57];

fn wire(b: WriteBinding) -> [u8; 64] {
    include!("receipt_wire.inc")
}

fn u64_field(word: &[u8], bit: usize) -> u64 {
    let byte = bit / 8;
    let shift = bit % 8;
    let mut field = [0; 8];
    for (i, dst) in field.iter_mut().enumerate() {
        let pair = u16::from_le_bytes([word[byte + i], word[byte + i + 1]]);
        *dst = (pair >> shift) as u8;
    }
    u64::from_le_bytes(field)
}

impl WriteBinding {
    /// Drive only start and the immutable Join command. Beat, reset, abort and
    /// receipt inputs are all clear. The high two padding bits are unused.
    pub fn join_start(&self) -> VerifyInput {
        let mut bus = [0; 216];
        let mut bit = 267;
        let mut append = |bytes: &[u8]| {
            for &byte in bytes {
                let lane = (u16::from(byte) << (bit % 8)).to_le_bytes();
                bus[bit / 8] |= lane[0];
                bus[bit / 8 + 1] |= lane[1];
                bit += 8;
            }
        };
        let frame = &self.placement.frame;
        let key = &frame.key;
        let kind: u16 = match key.kind {
            Kind::Data => 1,
            Kind::Metadata => 2,
        };
        append(&kind.to_le_bytes());
        append(&frame.payload_len.to_le_bytes());
        append(&key.object.0);
        append(&key.version.to_le_bytes());
        append(&key.ordinal.to_le_bytes());
        append(&key.dataset.0);
        append(&frame.digest);
        append(&self.session.get().to_le_bytes());
        append(&self.operation.get().to_le_bytes());
        // Join is one bit. Ticket and binding follow at bits 1084 and 1148.
        bus[32] = 4;
        bus[135] |= 8;
        for (i, byte) in self
            .ticket
            .get()
            .to_le_bytes()
            .into_iter()
            .chain(self.handle.get().to_le_bytes())
            .enumerate()
        {
            bus[135 + i] |= byte << 4;
            bus[136 + i] |= byte >> 4;
        }
        bus
    }

    fn matches_start(&self, sampled: &VerifyInput) -> bool {
        let expect = self.join_start();
        // Compare every command bit [267,1212); ignore neighbouring beat
        // length and receipt bits, which do not belong to this transaction.
        sampled[33] & 0xf8 == expect[33]
            && sampled[34..151] == expect[34..151]
            && sampled[151] & 0x0f == expect[151]
    }
}

pub struct PreparedFrame<'a> {
    commands: &'a mut command::CommandQueue,
    page: usize,
    slots: &'a mut Vec<Slot>,
    writer: &'a mut FreshMember,
    binding: WriteBinding,
    image: Box<[u8; FRAME_BYTES]>,
}

/// A submitted binding remains in the session even if this write is dropped
/// or returns an error. Neither outcome is a terminal acknowledgement.
pub struct SubmittedFrame<'a> {
    record: JoinCommand,
    slot: &'a Slot,
    writer: &'a mut FreshMember,
}

/// The verified command's immutable source frame and start pins. Neither
/// the logical length nor dataset is taken from the proposed frame header.
pub struct ResolvedJoin<'a> {
    pub start: VerifyInput,
    pub image: &'a [u8; FRAME_BYTES],
}

/// Trusted metadata for one published command ring position. `expected` is
/// rebuilt from the submitted registration, never copied from the queue record.
pub struct JoinRegistration {
    position: u64,
    producer: u64,
    stored: JoinCommand,
    pub expected: JoinCommand,
    pub dataset: tidefs_canonical_frame::DatasetId,
    pub payload_len: u32,
}

impl JoinRegistration {
    /// Absolute position and one-past file producer at observation time. This
    /// snapshot does not commit the RTL producer register.
    pub fn ring_window(&self) -> (u64, u64) {
        (self.position, self.producer)
    }

    /// Exact record published at this position, even when it is malformed.
    pub fn record(&self) -> &JoinCommand {
        &self.stored
    }

    /// Confirm the bytes presented on this transaction against the raw queue
    /// entry at this position (not its canonical registration).
    pub fn matches_stored(&self, proposed: &JoinCommand) -> bool {
        proposed == &self.stored
    }
}

/// Constructed only after a successful write, covering sync and verified
/// readback. The placement is still a candidate, not an acknowledged pool root.
#[derive(Debug)]
pub struct LocalReceipt(WriteBinding);

impl LocalReceipt {
    fn require_binding(&self, binding: &WriteBinding) -> Result<(), Error> {
        if self.0 != *binding {
            return Err(Error::ReceiptBindingMismatch);
        }
        Ok(())
    }
}

impl FreshMember {
    pub fn receipt_session(self, fresh_id: NonZeroU64) -> Result<ReceiptSession, Error> {
        self.require_writer()?;
        let credits = if self.member.layout.format == super::MemberFormat::Replayable {
            super::root::REDO_MAX_ROWS
        } else {
            RECEIPT_SLOTS
        };
        Ok(ReceiptSession {
            writer: self,
            quarantined: false,
            drain: Drain::Open,
            id: fresh_id,
            watermark: 0,
            commands: command::CommandQueue::new(),
            receipts: ReceiptQueue::new(),
            completions: CompletionQueue::new(),
            slots: Vec::with_capacity(credits),
            credits,
        })
    }
}

impl ReceiptSession {
    fn live(&self) -> Result<(), Error> {
        self.writer.require_owner()?;
        if self.quarantined {
            Err(Error::ReceiptSessionQuarantined)
        } else {
            Ok(())
        }
    }

    /// Stop the session on timeout or loss of the transport. This is a one-way
    /// transition, not proof of DMA containment or of the fate of a file write.
    pub fn quarantine(&mut self) -> Result<(), Error> {
        self.writer.require_owner()?;
        self.quarantined = true;
        Ok(())
    }

    /// Report sampled control even when there is no command or result. Reset
    /// wins before looking up any binding; the whole incarnation is lost.
    pub fn observe_control(&mut self, sampled: &VerifyInput) -> Result<(), Error> {
        if sampled[32] & 8 != 0 {
            self.quarantine()?;
        }
        self.live()
    }

    /// Live and retired-but-unpolled bindings, never a set of successful writes.
    pub fn outstanding(&self) -> impl Iterator<Item = &WriteBinding> {
        self.slots
            .iter()
            .map(|slot| &slot.submitted)
            .chain(self.completions.bindings())
    }

    /// Consume the next published wire record, not a result inferred from
    /// the verifier returning to idle. Reset blocks delivery from the old session.
    pub fn poll_completion(&mut self) -> Result<Option<JoinCompletion>, Error> {
        self.live()?;
        self.completions.poll()
    }

    /// Absolute file sink position for one live binding. Not a take or a poll.
    pub fn completion_destination(
        &self,
        binding: &WriteBinding,
    ) -> Result<(NonZeroU64, u64), Error> {
        self.index(binding)?;
        Ok((self.id, self.completions.positions().0))
    }

    /// Issue the two writes that return polled credit. A refused commit leaves
    /// the record polled; never repeat the delivery. Write submission alone
    /// is not confirmation: check `confirm_completion_credit` before proceeding.
    pub fn acknowledge_completions(
        &self,
        mut word: impl FnMut(NonZeroU64, u16, u32) -> io::Result<()>,
    ) -> Result<(), Error> {
        self.live()?;
        if self.drain == Drain::Released {
            return Err(Error::ReceiptSessionDraining);
        }
        let count = self.completions.positions().1;
        word(self.id, 0x0d8, count as u32)?;
        word(self.id, 0x0dc, (count >> 32) as u32)?;
        Ok(())
    }

    /// Reconcile the slot's committed consumer with the absolute position the
    /// host polled, with no intervening polls. This does not grant credit or
    /// replay an uncertain write. A pool fences its writer on any error.
    pub fn confirm_completion_credit(
        &self,
        mut word: impl FnMut(NonZeroU64, u16) -> io::Result<u32>,
    ) -> Result<(), Error> {
        self.live()?;
        if self.drain == Drain::Released {
            return Err(Error::ReceiptSessionDraining);
        }
        let committed = command::read_position(command::Position::CompletionConsumer, |addr| {
            word(self.id, addr)
        })?;
        if committed != self.completions.positions().1 {
            return Err(Error::InvalidJoinTransfer);
        }
        Ok(())
    }

    /// Seal submission, not service: previously queued commands, receipts and
    /// completions must still be driven. No preparation can outlive this borrow.
    pub fn begin_drain(&mut self) -> Result<(), Error> {
        self.live()?;
        self.writer.require_writer()?;
        if self.drain == Drain::Open {
            self.drain = Drain::Sealed;
        }
        Ok(())
    }

    /// Once the last queued head has advanced, new RTL admission can close.
    /// A captured operation can still need data, a receipt or a completion.
    pub fn close_request(&self) -> Result<Option<NonZeroU64>, Error> {
        self.live()?;
        self.writer.require_writer()?;
        Ok((self.drain == Drain::Sealed && self.commands.head().is_none()).then_some(self.id))
    }

    /// Sampled close acknowledgement for the request, not the idle bit.
    pub fn observe_close(&mut self, session: NonZeroU64) -> Result<(), Error> {
        if self.close_request()? != Some(session) {
            return Err(Error::InvalidJoinTransfer);
        }
        self.drain = Drain::Closed;
        Ok(())
    }

    /// File-side authorization only. The transport must also get the addressed
    /// release handshake from the idle, admission-closed slot.
    pub fn release_request(&self) -> Result<Option<NonZeroU64>, Error> {
        self.live()?;
        self.writer.require_writer()?;
        Ok((self.drain == Drain::Closed && self.drained()).then_some(self.id))
    }

    /// Report the session tag from a successful release edge, not its request.
    pub fn observe_release(&mut self, session: NonZeroU64) -> Result<(), Error> {
        if self.release_request()? != Some(session) {
            return Err(Error::InvalidJoinTransfer);
        }
        self.drain = Drain::Released;
        Ok(())
    }

    /// Return the locked writer only when all file-adapter entries have been
    /// taken and polled and neither the session nor the writer was fenced. If
    /// `begin_drain` was called, the device must also have acknowledged release.
    /// On failure the caller retains the session and its unresolved bindings.
    pub fn try_finish(self) -> Result<FreshMember, Box<Self>> {
        if self.quarantined
            || matches!(self.drain, Drain::Sealed | Drain::Closed)
            || !self.drained()
            || self.writer.require_writer().is_err()
        {
            Err(Box::new(self))
        } else {
            Ok(self.writer)
        }
    }

    fn drained(&self) -> bool {
        self.slots.is_empty()
            && self.commands.head().is_none()
            && self.receipts.head().is_none()
            && self.completions.is_empty()
    }

    pub fn prepare(&mut self, key: FrameKey, payload: &[u8]) -> Result<PreparedFrame<'_>, Error> {
        self.live()?;
        if self.drain != Drain::Open {
            return Err(Error::ReceiptSessionDraining);
        }
        if self.slots.len() == self.credits {
            return Err(Error::ReceiptSlotsFull);
        }
        self.completions.reserve(self.slots.len())?;
        let mut image = Box::new([0; FRAME_BYTES]);
        let placement = self.writer.prepare_image(key, payload, &mut image)?;
        let operation = self
            .watermark
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(Error::ReceiptIdExhausted)?;
        self.watermark = operation.get();
        let binding = WriteBinding {
            session: self.id,
            operation,
            ticket: operation,
            // Never reuse a binding for a different candidate, even if a
            // prepare was dropped and the next write uses the same extent.
            handle: operation,
            placement,
            placement_generation: NonZeroU64::MIN,
        };
        let page = (0..self.credits)
            .find(|p| !self.slots.iter().any(|s| s.page == *p))
            .expect("reserved staging page");
        Ok(PreparedFrame {
            commands: &mut self.commands,
            page,
            slots: &mut self.slots,
            writer: &mut self.writer,
            binding,
            image,
        })
    }

    /// One file-wide barrier for a bounded, private software batch. The
    /// caller still has to admit and drain each exact Join before publication.
    fn persist_software_batch(
        &mut self,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<Vec<(WriteBinding, LocalReceipt)>, Error> {
        use std::os::unix::fs::FileExt;
        include!("write_software_batch.inc")
    }

    /// One-past published and one-past consumed positions, not operation IDs.
    pub fn command_positions(&self) -> (u64, u64) {
        self.commands.positions()
    }

    /// Snapshot the session and one-past command position for the producer
    /// register pair. Sealing stops new submissions but lets the host publish
    /// already queued heads. A quarantined or closed session cannot publish.
    pub fn command_publication(&self) -> Result<(NonZeroU64, u64), Error> {
        self.live()?;
        self.writer.require_writer()?;
        if matches!(self.drain, Drain::Closed | Drain::Released) {
            return Err(Error::ReceiptSessionDraining);
        }
        Ok((self.id, self.commands.positions().0))
    }

    /// Read the addressed device position without transferring queue ownership.
    /// `word` performs one ordered 32-bit register read, returning an error
    /// on a refused or lost read. Do not mix sessions or synthesize zeroes.
    pub fn read_command_consumer(
        &self,
        word: impl FnMut(NonZeroU64, u16) -> io::Result<u32>,
    ) -> Result<u64, Error> {
        self.read_position(command::Position::Consumer, word)
    }

    /// One-past the last decided ring entry. This includes malformed stored
    /// heads whose Invalid completion has not transferred. Not an operation ID.
    pub fn read_admission_position(
        &self,
        word: impl FnMut(NonZeroU64, u16) -> io::Result<u32>,
    ) -> Result<u64, Error> {
        self.read_position(command::Position::Admission, word)
    }

    fn read_position(
        &self,
        position: command::Position,
        mut word: impl FnMut(NonZeroU64, u16) -> io::Result<u32>,
    ) -> Result<u64, Error> {
        self.live()?;
        if self.drain == Drain::Released {
            return Err(Error::ReceiptSessionDraining);
        }
        let (producer, consumer) = match position {
            command::Position::ReceiptConsumer => (
                self.receipts.positions.producer,
                self.receipts.positions.consumer,
            ),
            _ => self.command_positions(),
        };
        let observed = command::read_position(position, |address| word(self.id, address))?;
        if !(consumer..=producer).contains(&observed) {
            return Err(Error::InvalidJoinTransfer);
        }
        Ok(observed)
    }

    /// Peek without consuming. Only the head can be dispatched or rejected.
    pub fn command_head(&self) -> Result<Option<JoinCommand>, Error> {
        self.live()?;
        Ok(self.commands.head().map(|(_, record)| *record))
    }

    /// Sidecar for the current queue head. Do not select this using the
    /// proposed record's address or operation. No staging bytes are fetched.
    pub fn head_registration(&self) -> Result<Option<JoinRegistration>, Error> {
        self.command_at(self.commands.positions().1)
    }

    /// Observe a published record and its independent registration at an absolute
    /// device-requested position. Reading does not admit, consume or retire it.
    pub fn command_at(&self, position: u64) -> Result<Option<JoinRegistration>, Error> {
        self.live()?;
        Ok(self.commands.at(position).map(|(op, stored)| {
            let slot = self
                .slots
                .iter()
                .find(|s| s.submitted.operation == *op)
                .expect("queued binding");
            let frame = &slot.submitted.placement.frame;
            JoinRegistration {
                position,
                producer: self.commands.positions().0,
                stored: *stored,
                expected: command::encode(&slot.submitted, slot.page),
                dataset: frame.key.dataset,
                payload_len: frame.payload_len,
            }
        }))
    }

    /// Reject a malformed record *stored at the head*. A caller's stale or
    /// altered observation cannot consume a valid queue entry. Do not fetch
    /// its proposed page; complete against the original host registration.
    pub fn reject_invalid_head(&mut self) -> Result<bool, Error> {
        self.live()?;
        let Some((op, record)) = self.commands.head() else {
            return Ok(false);
        };
        let i = self
            .slots
            .iter()
            .position(|s| s.submitted.operation == *op)
            .expect("queued binding");
        let slot = &self.slots[i];
        if *record == command::encode(&slot.submitted, slot.page) {
            return Ok(false);
        }
        self.completions
            .publish(slot.submitted, JoinStatus::Invalid, [0; 32]);
        self.commands.advance();
        self.slots.swap_remove(i);
        Ok(true)
    }

    fn require_head(&self, slot: &Slot, record: &JoinCommand) -> Result<(), Error> {
        match self.commands.head() {
            Some((op, stored)) if *op == slot.submitted.operation && stored == record => Ok(()),
            _ => Err(Error::CommandNotAtHead),
        }
    }

    /// Look up the proposed staging page, then check every command byte
    /// against its live registration (including ABI, reserved and identity).
    /// A valid address alone never selects data or publishes a receipt.
    pub fn resolve_join(&self, record: &JoinCommand) -> Result<ResolvedJoin<'_>, Error> {
        let slot = &self.slots[self.command_index(record)?];
        // An abort request suppresses receipt handoff, not ordered command
        // service. The addressed abort still needs a captured operation.
        if slot.state != ReceiptState::AwaitingAdmission {
            return Err(Error::ReceiptUnavailable);
        }
        self.require_head(slot, record)?;
        Ok(ResolvedJoin {
            start: slot.submitted.join_start(),
            image: &slot.image,
        })
    }

    /// Service one 32-byte read of the immutable image registered for this
    /// `(operation << 64 | session)` tag. The address is a staging token, not
    /// a host pointer or member offset. No caller-supplied binding selects data.
    pub fn read_staging_beat(&self, tag: u128, address: u64) -> Result<[u8; 32], Error> {
        self.live()?;
        if tag as u64 != self.id.get() {
            return Err(Error::ReceiptBindingMismatch);
        }
        let slot = self
            .slots
            .iter()
            .find(|s| s.submitted.operation.get() == (tag >> 64) as u64)
            .ok_or(Error::ReceiptBindingMismatch)?;
        if slot.state == ReceiptState::AwaitingAdmission {
            return Err(Error::ReceiptNotAdmitted);
        }
        let offset = address
            .checked_sub(command::page_address(slot.page))
            .ok_or(Error::InvalidOffset)?;
        if offset % 32 != 0 || offset > (FRAME_BYTES - 32) as u64 {
            return Err(Error::InvalidOffset);
        }
        let offset = offset as usize;
        Ok(slot.image[offset..offset + 32]
            .try_into()
            .expect("bounded staging beat"))
    }

    fn command_index(&self, record: &JoinCommand) -> Result<usize, Error> {
        self.live()?;
        let page = command::page(record, self.credits).ok_or(Error::InvalidJoinCommand)?;
        let index = self
            .slots
            .iter()
            .position(|s| s.page == page)
            .ok_or(Error::InvalidJoinCommand)?;
        if command::encode(&self.slots[index].submitted, page) != *record {
            return Err(Error::InvalidJoinCommand);
        }
        Ok(index)
    }

    fn index(&self, binding: &WriteBinding) -> Result<usize, Error> {
        // A forked process inherits a copy of the table, not a second credit.
        self.live()?;
        self.slots
            .iter()
            .position(|s| s.submitted == *binding)
            .ok_or(Error::ReceiptBindingMismatch)
    }

    fn entry(&mut self, binding: &WriteBinding) -> Result<&mut Slot, Error> {
        let i = self.index(binding)?;
        Ok(&mut self.slots[i])
    }

    /// Observe one start transaction on the single-slot verifier. `before` and
    /// `after` are bits 387..391 of consecutive offers, with `sampled` the
    /// reply to `before`. The source must preserve this ordering across reset.
    pub fn observe_start(
        &mut self,
        record: &JoinCommand,
        before: u8,
        sampled: &VerifyInput,
        after: u8,
    ) -> Result<(), Error> {
        self.observe_control(sampled)?;
        let index = self.command_index(record)?;
        self.require_head(&self.slots[index], record)?;
        let entry = &mut self.slots[index];
        // Start-ready alone -> beat-ready alone. A busy slot also asserts
        // beat-ready, so the second offer cannot establish a start by itself.
        if before != 4 || after != 2 || sampled[32] & 0x0c != 4 {
            return Err(Error::ReceiptNotAdmitted);
        }
        if !entry.submitted.matches_start(sampled) {
            return Err(Error::ReceiptBindingMismatch);
        }
        // A request to abort suppresses publication, not observation. An error
        // that won the race with the abort still belongs to the admitted Join.
        self.admit(index);
        Ok(())
    }

    /// Reconcile a captured successful RTL start with a later, addressed
    /// register read. For this single-slot adapter no other command may be
    /// dispatched between the edge and this check. A decision alone is not
    /// admission: observe_start still checks the exact stored head and pins.
    pub fn observe_rtl_start(
        &mut self,
        record: &JoinCommand,
        before: u8,
        sampled: &VerifyInput,
        after: u8,
        word: impl FnMut(NonZeroU64, u16) -> io::Result<u32>,
    ) -> Result<(), Error> {
        self.observe_control(sampled)?; // destructive reset wins even if reads fail
        let head = self.commands.positions().1;
        let decided = self.read_admission_position(word)?;
        if decided == head {
            return Err(Error::ReceiptNotAdmitted);
        }
        if head.checked_add(1) != Some(decided) {
            return Err(Error::InvalidJoinTransfer);
        }
        self.observe_start(record, before, sampled, after)
    }

    fn admit(&mut self, index: usize) {
        self.slots[index].state = ReceiptState::Admitted;
        self.commands.advance();
    }

    /// Publish once to the receipt FIFO. On full, the original confirmation
    /// is still usable: no bytes or slot state have been transferred.
    pub fn post_receipt(
        &mut self,
        binding: &WriteBinding,
        receipt: &LocalReceipt,
    ) -> Result<(), Error> {
        let i = self.index(binding)?;
        let slot = &self.slots[i];
        receipt.require_binding(&slot.submitted)?;
        if slot.abort_requested {
            return Err(Error::ReceiptUnavailable);
        }
        match slot.state {
            ReceiptState::AwaitingAdmission => return Err(Error::ReceiptNotAdmitted),
            ReceiptState::Queued | ReceiptState::Presented => {
                return Err(Error::ReceiptUnavailable)
            }
            ReceiptState::Admitted => (),
        }
        self.receipts.publish(wire(receipt.0))?;
        self.slots[i].state = ReceiptState::Queued;
        Ok(())
    }

    pub fn receipt_positions(&self) -> ReceiptPositions {
        self.receipts.positions
    }

    /// Publish fenced receipts, including those for operations still draining
    /// after command admission closed. No new storage work is authorized.
    pub fn receipt_publication(&self) -> Result<(NonZeroU64, u64), Error> {
        self.live()?;
        if self.drain == Drain::Released {
            return Err(Error::ReceiptSessionDraining);
        }
        Ok((self.id, self.receipts.positions.producer))
    }

    pub fn read_receipt_consumer(
        &self,
        word: impl FnMut(NonZeroU64, u16) -> io::Result<u32>,
    ) -> Result<u64, Error> {
        self.read_position(command::Position::ReceiptConsumer, word)
    }

    /// Peek without consuming. The driver routes to the captured operation;
    /// its address is not present on the verifier's nonterminal output pins.
    pub fn receipt_head(&self) -> Result<Option<ReceiptOffer>, Error> {
        self.live()?;
        Ok(self.receipts.head())
    }

    /// Confirm the proposed position AND all 64 bytes against the current
    /// file FIFO, not against the verifier manifest or an earlier snapshot.
    pub fn matches_receipt_head(&self, proposed: &ReceiptOffer) -> Result<bool, Error> {
        Ok(self.receipt_head()?.as_ref() == Some(proposed))
    }

    /// Only the verifier's receipt-latch handshake spends the FIFO entry.
    /// A reported take with irreconcilable samples leaves the session fenced.
    pub fn observe_rtl_receipt(
        &mut self,
        binding: &WriteBinding,
        position: u64,
        before: &VerifyOffer,
        sampled: &VerifyInput,
        taken: bool,
    ) -> Result<(), Error> {
        self.observe_control(sampled)?;
        if !taken {
            return Err(Error::InvalidReceiptTransfer);
        }
        let result = self.observe_receipt(binding, position, before, sampled);
        if result.is_err() {
            self.quarantine()?;
        }
        result
    }

    /// Observe the actual receipt-valid and record pins at a pending slot.
    /// This establishes presentation, not a proof of the internal latch or
    /// of stable-local. Only a separate checked terminal transfer does that.
    pub fn observe_receipt(
        &mut self,
        binding: &WriteBinding,
        position: u64,
        before: &VerifyOffer,
        sampled: &VerifyInput,
    ) -> Result<(), Error> {
        self.observe_control(sampled)?;
        let i = self.index(binding)?;
        let head = self.receipts.head().ok_or(Error::InvalidReceiptTransfer)?;
        let addressed_abort = sampled[215] & 32 != 0
            && u64_field(sampled, 955) == binding.session.get()
            && u64_field(sampled, 1019) == binding.operation.get();
        // 0: computing/waiting; 2: ready for a beat. Never idle or held.
        if !matches!((before[48] >> 3) & 15, 0 | 2)
            || addressed_abort
            || self.slots[i].state != ReceiptState::Queued
            || head.position != position
            || head.record != wire(*binding)
            || !head.sampled(sampled)
        {
            return Err(Error::InvalidReceiptTransfer);
        }
        self.receipts.advance(false);
        self.slots[i].state = ReceiptState::Presented;
        Ok(())
    }

    /// Identify an obsolete FIFO head without spending it. Abort alone is
    /// insufficient: a queued binding remains live until a terminal transfer.
    pub fn stale_receipt_head(&self) -> Result<Option<ReceiptOffer>, Error> {
        let Some(head) = self.receipt_head()? else {
            return Ok(None);
        };
        Ok((!self
            .slots
            .iter()
            .any(|slot| slot.state == ReceiptState::Queued && wire(slot.submitted) == head.record))
        .then_some(head))
    }

    /// Drop an obsolete head on the software-only transport.
    pub fn discard_stale_receipt(&mut self) -> Result<bool, Error> {
        if self.stale_receipt_head()?.is_none() {
            return Ok(false);
        }
        self.receipts.advance(true);
        Ok(true)
    }

    /// Reconcile an actual device discard with the current, already-retired
    /// file head. A taken but irreconcilable discard is not retryable.
    pub fn observe_rtl_discard(
        &mut self,
        receipt: &ReceiptOffer,
        discarded: bool,
    ) -> Result<(), Error> {
        self.live()?;
        if !discarded {
            return Err(Error::InvalidReceiptTransfer);
        }
        if self.stale_receipt_head()?.as_ref() != Some(receipt) {
            self.quarantine()?;
            return Err(Error::InvalidReceiptTransfer);
        }
        self.receipts.advance(true);
        Ok(())
    }

    /// Suppress any new handoff immediately; do not free the credit or infer
    /// the fate of the storage write. Already handed-off bytes are not revoked.
    pub fn request_abort(&mut self, binding: &WriteBinding) -> Result<(), Error> {
        self.entry(binding)?.abort_requested = true;
        Ok(())
    }

    /// Suppress new receipts and send the addressed low/high/trigger sequence
    /// for an admitted binding. A failed write leaves abort requested: retry
    /// from the low word. Even a successful trigger is not a completion.
    pub fn write_abort(
        &mut self,
        binding: &WriteBinding,
        mut word: impl FnMut(NonZeroU64, u16, u32) -> io::Result<()>,
    ) -> Result<(), Error> {
        let slot = self.entry(binding)?;
        if slot.state == ReceiptState::AwaitingAdmission {
            return Err(Error::ReceiptNotAdmitted);
        }
        slot.abort_requested = true;
        let op = binding.operation.get();
        word(binding.session, 0x100, op as u32)?;
        word(binding.session, 0x104, (op >> 32) as u32)?;
        word(binding.session, 0x108, 1)?;
        Ok(())
    }

    /// Consume the result of a Join only on a transfer from its held offer to
    /// idle. `sampled` is the response to `before`, not the next tick's inputs.
    /// A timeout, a reset to idle, or a terminal result held under backpressure
    /// does not release a credit. The transport must supply consecutive samples.
    pub fn observe_take(
        &mut self,
        binding: &WriteBinding,
        before: &VerifyOffer,
        sampled: &VerifyInput,
        after: &VerifyOffer,
    ) -> Result<(), Error> {
        self.finish_take(binding, before, sampled, after, None)
    }

    /// Consume the v1 completion bytes sampled on the same edge as a
    /// terminal take. If the reported take cannot be reconciled, quarantine
    /// the session: do not retry publication after the device released its
    /// slot. A stalled observation (no take) does not lose the session.
    pub fn observe_record_take(
        &mut self,
        binding: &WriteBinding,
        before: &VerifyOffer,
        sampled: &VerifyInput,
        after: &VerifyOffer,
        record: &CompletionRecord,
    ) -> Result<(), Error> {
        let result = self.finish_take(binding, before, sampled, after, Some(record));
        if result.is_err() && sampled[32] & 9 == 1 {
            self.quarantine()?;
        }
        result
    }

    /// Reconcile the destination and an ordered post-take producer read before
    /// making a completion pollable. The synchronous sink dispatches no other
    /// transfer during this check. Uncertainty after a take fences the session.
    pub fn observe_rtl_completion(
        &mut self,
        binding: &WriteBinding,
        transfer: CompletionTransfer<'_>,
        mut word: impl FnMut(NonZeroU64, u16) -> io::Result<u32>,
    ) -> Result<(), Error> {
        let CompletionTransfer {
            position,
            before,
            sampled,
            after,
            record,
        } = transfer;
        self.observe_control(sampled)?;
        if sampled[32] & 1 == 0 {
            return Err(Error::InvalidJoinTransfer);
        }
        let result = (|| {
            let (id, expected) = self.completion_destination(binding)?;
            if expected != position {
                return Err(Error::InvalidJoinTransfer);
            }
            let producer = command::read_position(command::Position::CompletionProducer, |addr| {
                word(id, addr)
            })?;
            if expected.checked_add(1) != Some(producer) {
                return Err(Error::InvalidJoinTransfer);
            }
            self.finish_take(binding, before, sampled, after, Some(record))
        })();
        if result.is_err() {
            self.quarantine()?;
        }
        result
    }

    fn finish_take(
        &mut self,
        binding: &WriteBinding,
        before: &VerifyOffer,
        sampled: &VerifyInput,
        after: &VerifyOffer,
        wire: Option<&CompletionRecord>,
    ) -> Result<(), Error> {
        self.observe_control(sampled)?;
        let i = self.index(binding)?;
        let slot = &self.slots[i];
        let mut idle = [0; 57];
        idle[32] = 6; // no result, no digest
        idle[48] = 4 << 3; // start-ready
        let code = before[32] & 7;
        let ctl = (before[48] >> 3) & 15;
        if sampled[32] & 9 != 1
            || after != &idle
            || before[56] & 0x80 != 0
            || ctl != (if code == 0 { 9 } else { 1 })
        {
            return Err(Error::InvalidJoinTransfer);
        }
        if u64_field(before, 259) != binding.session.get()
            || u64_field(before, 323) != binding.operation.get()
            || u64_field(before, 391) != binding.ticket.get()
        {
            return Err(Error::ReceiptBindingMismatch);
        }
        let mut digest = [0; 32];
        digest.copy_from_slice(&before[..32]);
        let admitted = slot.state != ReceiptState::AwaitingAdmission;
        let status = match code {
            0 if slot.state == ReceiptState::Presented
                && digest == binding.placement.frame.digest =>
            {
                JoinStatus::StableLocal
            }
            1 if admitted && digest == [0; 32] => JoinStatus::Invalid,
            2 if admitted => JoinStatus::Invalid,
            3 | 4 if admitted => JoinStatus::IntegrityMismatch,
            5 if admitted && digest != binding.placement.frame.digest => {
                JoinStatus::IntegrityMismatch
            }
            6 if !admitted && digest == [0; 32] => JoinStatus::Invalid,
            7 if admitted && slot.abort_requested => JoinStatus::Aborted,
            _ => return Err(Error::InvalidJoinTransfer),
        };
        let expected = completion::encode(*binding, status, digest);
        let record = wire.unwrap_or(&expected);
        if *record != expected {
            return Err(Error::InvalidJoinCompletion);
        }
        if !admitted {
            let canonical = command::encode(&slot.submitted, slot.page);
            if wire.is_some() {
                // A code-6 record on the registered v1 port belongs only to a
                // malformed *stored* head, even if the device reports a take.
                match self.commands.head() {
                    Some((owner, raw)) if *owner == binding.operation && raw != &canonical => (),
                    _ => return Err(Error::InvalidJoinTransfer),
                }
            } else {
                // Raw VerifyIO transport: a verifier can refuse a presented
                // start without accepting the canonical head into a slot.
                self.require_head(slot, &canonical)?;
            }
            self.commands.advance();
        }
        self.completions.publish_record(*binding, *record);
        self.slots.swap_remove(i);
        Ok(())
    }

    fn retire(&mut self, i: usize, status: JoinStatus, digest: [u8; 32]) {
        self.completions
            .publish(self.slots[i].submitted, status, digest);
        self.slots.swap_remove(i);
    }
}
impl<'a> PreparedFrame<'a> {
    pub fn binding(&self) -> WriteBinding {
        self.binding
    }
    pub fn image(&self) -> &[u8; FRAME_BYTES] {
        &self.image
    }
    /// Retain the full binding before submitting the command to the transport.
    /// Dropping a preparation before this step consumes no publication credit.
    pub fn submit(self) -> SubmittedFrame<'a> {
        let record = self.command();
        self.submit_record(record)
    }
    pub fn command(&self) -> JoinCommand {
        command::encode(&self.binding, self.page)
    }

    /// Publish wire bytes with this preparation's trusted sidecar identity.
    /// Even a malformed descriptor owns its reserved error completion.
    pub fn submit_record(self, record: JoinCommand) -> SubmittedFrame<'a> {
        self.commands.publish(self.binding.operation, record);
        self.slots.push(Slot {
            page: self.page,
            image: self.image,
            submitted: self.binding,
            state: ReceiptState::AwaitingAdmission,
            abort_requested: false,
        });
        SubmittedFrame {
            record,
            slot: self.slots.last().unwrap(),
            writer: self.writer,
        }
    }
}
impl SubmittedFrame<'_> {
    pub fn command(&self) -> JoinCommand {
        self.record
    }

    pub fn persist(self) -> Result<LocalReceipt, Error> {
        self.persist_with(File::sync_all)
    }
    pub(super) fn persist_with(
        self,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<LocalReceipt, Error> {
        let binding = self.slot.submitted;
        let placement = self
            .writer
            .write_prepared(binding.placement, &self.slot.image, sync)?;
        Ok(LocalReceipt(WriteBinding {
            placement,
            ..binding
        }))
    }
}
