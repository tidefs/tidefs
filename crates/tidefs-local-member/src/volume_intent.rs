// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded redo for a batch of local block writes sharing one canonical root.
use super::*;
use std::os::unix::fs::FileExt;

use tidefs_canonical_frame::intent_wire::{
    self, Base, Image, Pair, ReceiptError, ReceiptIo, ScanError,
};
pub(super) use tidefs_canonical_frame::intent_wire::{LIMIT, WRITE_BYTES};

pub(super) struct Write {
    pub offset: u64,
    pub bytes: [u8; WRITE_BYTES],
}

pub(super) struct Batch {
    pub base: RootStamp,
    pub dataset: DatasetId,
    pub writes: Vec<Write>,
    repairs: Vec<(u64, Box<Image>)>,
}

fn binding(r: &MemberReader, base: RootStamp) -> Base {
    Base {
        identity: r.identity,
        generation: base.generation,
        digest: base.digest,
    }
}

struct Port<'a>(&'a std::fs::File);

impl ReceiptIo for Port<'_> {
    type Error = std::io::Error;

    fn store(&mut self, offset: u64, bytes: &Image) -> Result<(), Self::Error> {
        self.0.write_all_at(bytes, offset)
    }
    fn stabilize(&mut self) -> Result<(), Self::Error> {
        #[cfg(target_os = "linux")]
        return self.0.sync_data();
        #[cfg(not(target_os = "linux"))]
        self.0.sync_all()
    }
    fn read(&mut self, offset: u64, bytes: &mut Image) -> Result<(), Self::Error> {
        self.0.read_exact_at(bytes, offset)
    }
}

fn receipt_error(error: ReceiptError<std::io::Error>) -> Error {
    match error {
        ReceiptError::Io(e) => Error::from(e),
        ReceiptError::Readback => Error::ReadbackMismatch,
    }
}

impl Batch {
    pub fn new(base: RootStamp, dataset: DatasetId) -> Self {
        Self {
            base,
            dataset,
            writes: Vec::new(),
            repairs: Vec::new(),
        }
    }

    pub(super) fn updates(&self) -> impl Iterator<Item = (u64, VolumeUpdate<'_>)> {
        self.writes
            .iter()
            .map(|w| (w.offset, VolumeUpdate::Write(&w.bytes)))
    }

    fn encode(&self, r: &MemberReader, n: usize, w: &Write) -> Image {
        let mut bytes = [0; core::mem::size_of::<Image>()];
        intent_wire::encode_into(
            binding(r, self.base),
            n,
            intent_wire::Write {
                dataset: self.dataset,
                offset: w.offset,
                bytes: &w.bytes,
            },
            &mut bytes,
            |b| *blake3::hash(b).as_bytes(),
        );
        bytes
    }

    pub fn confirm_held(&self, r: &MemberReader) -> Result<(), Error> {
        let mut observed = [0; core::mem::size_of::<Image>()];
        let mut port = Port(&r.file);
        for (n, write) in self.writes.iter().enumerate() {
            let pair = Pair::new(binding(r, self.base), n, r.layout.backup())
                .ok_or(Error::InvalidVolumeIntent)?;
            pair.confirm(&mut port, &self.encode(r, n, write), &mut observed)
                .map_err(receipt_error)?;
        }
        Ok(())
    }

    pub fn append(&mut self, r: &MemberReader, w: Write) -> Result<(), Error> {
        let n = self.writes.len();
        if w.offset % WRITE_BYTES as u64 != 0 {
            return Err(Error::InvalidVolumeIntent);
        }
        let pair = Pair::new(binding(r, self.base), n, r.layout.backup())
            .ok_or(Error::InvalidVolumeIntent)?;
        // IntentWindow.live_append_checks_entire_prefix: cold recovery
        // must read the predecessor slots before it can reach this one.
        self.confirm_held(r)?;
        pair.publish(
            &mut Port(&r.file),
            &self.encode(r, n, &w),
            &mut [0; core::mem::size_of::<Image>()],
        )
        .map_err(receipt_error)?;
        self.writes.push(w);
        Ok(())
    }

    pub fn read(r: &MemberReader, base: RootStamp, writable: bool) -> Result<Option<Self>, Error> {
        if r.layout.format != crate::MemberFormat::Replayable {
            return Ok(None);
        }
        let mut writes = Vec::new();
        let mut repairs = Vec::new();
        let dataset = intent_wire::scan(
            binding(r, base),
            r.layout.backup(),
            &mut [[0; core::mem::size_of::<Image>()]; 2],
            |at, bytes| r.file.read_exact_at(bytes, at),
            |error| writable && error.raw_os_error() == Some(libc::EIO),
            |b| *blake3::hash(b).as_bytes(),
            |w, repair| {
                if let Some((at, image)) = repair {
                    repairs.push((at, Box::new(*image)));
                }
                writes.push(Write {
                    offset: w.offset,
                    bytes: *w.bytes,
                })
            },
        )
        .map_err(|e| match e {
            ScanError::Io(error) => Error::from(error),
            ScanError::Invalid => Error::InvalidVolumeIntent,
        })?;
        Ok(dataset.map(|dataset| Self {
            base,
            dataset,
            writes,
            repairs,
        }))
    }

    // Run only under the same exclusive description that scanned the full
    // window. No selected root or verified mate is written by this repair.
    pub fn repair_unreadable(&mut self, r: &MemberReader) -> Result<(), Error> {
        if self.repairs.is_empty() {
            return Ok(());
        }
        let mut port = Port(&r.file);
        for (at, image) in &self.repairs {
            port.store(*at, image)?;
        }
        port.stabilize()?;
        let mut observed = [0; core::mem::size_of::<Image>()];
        for (at, image) in &self.repairs {
            port.read(*at, &mut observed)?;
            if observed != **image {
                return Err(Error::ReadbackMismatch);
            }
        }
        self.repairs.clear();
        Ok(())
    }

    pub fn check_range(&self, capacity: u64) -> Result<(), Error> {
        for w in &self.writes {
            range(capacity, w.offset, WRITE_BYTES)?;
        }
        Ok(())
    }

    // Both endpoints come from the already checked read range. A read of
    // base bytes alone need not consult unrelated pending writes.
    pub fn read_overlay(
        &self,
        reader: &MemberReader,
        base: RootStamp,
        offset: u64,
        end: u64,
        bytes: &mut [u8],
    ) -> Result<(), Error> {
        let affects = offset < end
            && self
                .writes
                .iter()
                .any(|w| w.offset < end && offset < w.offset + WRITE_BYTES as u64);
        include!("intent_read_overlay.inc");
        Ok(())
    }

    fn overlay(&self, offset: u64, bytes: &mut [u8]) {
        let end = offset + bytes.len() as u64;
        for w in &self.writes {
            let begin = offset.max(w.offset);
            let limit = end.min(w.offset + WRITE_BYTES as u64);
            if begin < limit {
                bytes[(begin - offset) as usize..(limit - offset) as usize].copy_from_slice(
                    &w.bytes[(begin - w.offset) as usize..(limit - w.offset) as usize],
                );
            }
        }
    }
}
