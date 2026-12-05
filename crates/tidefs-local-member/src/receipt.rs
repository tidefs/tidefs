// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous storage adapter for the trusted receipt-ring producer. No DMA.
use super::{Error, FramePlacement, FreshMember};
use std::{fs::File, io, num::NonZeroU64};
use tidefs_canonical_frame::{FrameKey, FRAME_BYTES};

/// The session authority supplies a fresh nonzero ID *after* draining old I/O.
/// A caller may not start a second incarnation under the same ID. Operation
/// numbers are local to this session and never wrap. Only one prepared write
/// may borrow its append-only member at a time.
pub struct ReceiptSession<'a> {
    writer: &'a mut FreshMember,
    id: NonZeroU64,
    watermark: u64,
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
    writer: &'a mut FreshMember,
    binding: WriteBinding,
    image: Box<[u8; FRAME_BYTES]>,
}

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
        })
    }
}

impl ReceiptSession<'_> {
    pub fn prepare(&mut self, key: FrameKey, payload: &[u8]) -> Result<PreparedFrame<'_>, Error> {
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
            writer: self.writer,
            binding,
            image,
        })
    }
}
impl PreparedFrame<'_> {
    pub fn binding(&self) -> WriteBinding {
        self.binding
    }
    pub fn image(&self) -> &[u8; FRAME_BYTES] {
        &self.image
    }
    pub fn persist(self) -> Result<LocalReceipt, Error> {
        self.persist_with(File::sync_all)
    }
    pub(super) fn persist_with(
        self,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<LocalReceipt, Error> {
        let placement = self
            .writer
            .write_prepared(self.binding.placement, &self.image, sync)?;
        Ok(LocalReceipt(WriteBinding {
            placement,
            ..self.binding
        }))
    }
}
impl LocalReceipt {
    pub fn binding(&self) -> WriteBinding {
        self.0
    }
    /// Receipt ring: four LE u64s followed by the raw BLAKE3 digest. The
    /// opaque handle is interpreted only within the session's immutable map.
    pub fn wire(&self) -> [u8; 64] {
        let b = self.0;
        include!("receipt_wire.inc")
    }
}
