// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous storage adapter for the trusted receipt-ring producer. No DMA.
use super::{Error, FramePlacement, FreshMember};
use std::{fs::File, io, num::NonZeroU64};
use tidefs_canonical_frame::{FrameKey, FRAME_BYTES};

// Host-side publication credits, not DMA or board slots. Keep a credit until
// the driver observes a terminal event, even after handing the bytes to it.
const RECEIPT_SLOTS: usize = 16;

struct Slot {
    submitted: WriteBinding,
    state: ReceiptState,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ReceiptState {
    AwaitingAdmission,
    Admitted,
    HandedOff,
    Aborting,
}

/// The session authority supplies a fresh nonzero ID *after* draining old I/O.
/// A caller may not start a second incarnation under the same ID. Operation
/// numbers are local to this session and never wrap. Only one prepared write
/// may borrow its append-only member at a time.
pub struct ReceiptSession<'a> {
    writer: &'a mut FreshMember,
    id: NonZeroU64,
    watermark: u64,
    slots: Vec<Slot>,
}

/// Trusted host binding. Not a media receipt. The file adapter admits one
/// fixed topology (generation 1), one 4 KiB extent and no allocation reuse.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WriteBinding {
    pub session: NonZeroU64,
    pub operation: NonZeroU64,
    pub ticket: NonZeroU64,
    pub handle: NonZeroU64,
    pub placement: FramePlacement,
    pub placement_generation: NonZeroU64,
}

pub struct PreparedFrame<'a> {
    slots: &'a mut Vec<Slot>,
    writer: &'a mut FreshMember,
    binding: WriteBinding,
    image: Box<[u8; FRAME_BYTES]>,
}

/// A submitted binding remains in the session even if this write is dropped
/// or returns an error. Neither outcome is a terminal acknowledgement.
pub struct SubmittedFrame<'a>(PreparedFrame<'a>);

/// Constructed only after a successful write, covering sync and verified
/// readback. The placement is still a candidate, not an acknowledged pool root.
#[derive(Debug)]
pub struct LocalReceipt(WriteBinding);

impl FreshMember {
    pub fn receipt_session(&mut self, fresh_id: NonZeroU64) -> Result<ReceiptSession<'_>, Error> {
        self.require_writer()?;
        Ok(ReceiptSession {
            writer: self,
            id: fresh_id,
            watermark: 0,
            slots: Vec::with_capacity(RECEIPT_SLOTS),
        })
    }
}

impl ReceiptSession<'_> {
    pub fn prepare(&mut self, key: FrameKey, payload: &[u8]) -> Result<PreparedFrame<'_>, Error> {
        if self.slots.len() == RECEIPT_SLOTS {
            return Err(Error::ReceiptSlotsFull);
        }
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
        Ok(PreparedFrame {
            slots: &mut self.slots,
            writer: self.writer,
            binding,
            image,
        })
    }

    fn index(&self, binding: &WriteBinding) -> Result<usize, Error> {
        // A forked process inherits a copy of the table, not a second credit.
        self.writer.require_owner()?;
        self.slots
            .iter()
            .position(|s| s.submitted == *binding)
            .ok_or(Error::ReceiptBindingMismatch)
    }

    fn entry(&mut self, binding: &WriteBinding) -> Result<&mut Slot, Error> {
        let i = self.index(binding)?;
        Ok(&mut self.slots[i])
    }

    /// Report positive admission of this exact command. An observed watermark
    /// alone is not success: the board can also reject a submitted command.
    pub fn acknowledge_admission(&mut self, binding: &WriteBinding) -> Result<(), Error> {
        let entry = self.entry(binding)?;
        match entry.state {
            ReceiptState::AwaitingAdmission => entry.state = ReceiptState::Admitted,
            ReceiptState::Admitted | ReceiptState::HandedOff => (),
            ReceiptState::Aborting => return Err(Error::ReceiptUnavailable),
        }
        Ok(())
    }

    /// Call only when the transport can take ownership of the 64 bytes. The
    /// caller must retain them across backpressure; they cannot be taken twice.
    pub fn take_receipt(
        &mut self,
        binding: &WriteBinding,
        receipt: &LocalReceipt,
    ) -> Result<[u8; 64], Error> {
        let entry = self.entry(binding)?;
        if receipt.0 != entry.submitted {
            return Err(Error::ReceiptBindingMismatch);
        }
        match entry.state {
            ReceiptState::AwaitingAdmission => return Err(Error::ReceiptNotAdmitted),
            ReceiptState::Aborting | ReceiptState::HandedOff => {
                return Err(Error::ReceiptUnavailable)
            }
            ReceiptState::Admitted => (),
        }
        let b = receipt.0;
        let record = include!("receipt_wire.inc");
        entry.state = ReceiptState::HandedOff;
        Ok(record)
    }

    /// Suppress any new handoff immediately; do not free the credit or infer
    /// the fate of the storage write. Already handed-off bytes are not revoked.
    pub fn request_abort(&mut self, binding: &WriteBinding) -> Result<(), Error> {
        self.entry(binding)?.state = ReceiptState::Aborting;
        Ok(())
    }

    /// Release the entry on terminal completion/rejection, not on timeout.
    pub fn retire(&mut self, binding: &WriteBinding) -> Result<(), Error> {
        let i = self.index(binding)?;
        self.slots.swap_remove(i);
        Ok(())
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
        self.slots.push(Slot {
            submitted: self.binding,
            state: ReceiptState::AwaitingAdmission,
        });
        SubmittedFrame(self)
    }
}
impl SubmittedFrame<'_> {
    pub fn persist(self) -> Result<LocalReceipt, Error> {
        self.persist_with(File::sync_all)
    }
    pub(super) fn persist_with(
        self,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<LocalReceipt, Error> {
        let prepared = self.0;
        let placement =
            prepared
                .writer
                .write_prepared(prepared.binding.placement, &prepared.image, sync)?;
        Ok(LocalReceipt(WriteBinding {
            placement,
            ..prepared.binding
        }))
    }
}
