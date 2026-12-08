// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded redo for a batch of local block writes sharing one canonical root.
use super::*;
use std::os::unix::fs::FileExt;

use tidefs_canonical_frame::intent_wire::{self, position, Base, Image, ScanError};
pub(super) use tidefs_canonical_frame::intent_wire::{LIMIT, WRITE_BYTES};

pub(super) struct Write {
    pub offset: u64,
    pub bytes: [u8; WRITE_BYTES],
}

pub(super) struct Batch {
    pub base: RootStamp,
    pub dataset: DatasetId,
    pub writes: Vec<Write>,
}

fn binding(r: &MemberReader, base: RootStamp) -> Base {
    Base {
        identity: r.identity,
        generation: base.generation,
        digest: base.digest,
    }
}

impl Batch {
    pub fn new(base: RootStamp, dataset: DatasetId) -> Self {
        Self {
            base,
            dataset,
            writes: Vec::new(),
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

    fn confirm_pair(&self, r: &MemberReader, n: usize, bytes: &Image) -> Result<(), Error> {
        let at = position(self.base.generation.get(), n);
        for offset in [r.layout.backup() + at, at] {
            let mut observed = [0; core::mem::size_of::<Image>()];
            r.file.read_exact_at(&mut observed, offset)?;
            if &observed != bytes {
                return Err(Error::ReadbackMismatch);
            }
        }
        Ok(())
    }

    pub fn confirm_held(&self, r: &MemberReader) -> Result<(), Error> {
        for (n, write) in self.writes.iter().enumerate() {
            self.confirm_pair(r, n, &self.encode(r, n, write))?;
        }
        Ok(())
    }

    pub fn append(&mut self, r: &MemberReader, w: Write) -> Result<(), Error> {
        let n = self.writes.len();
        if n >= LIMIT || w.offset % WRITE_BYTES as u64 != 0 {
            return Err(Error::InvalidVolumeIntent);
        }
        let bytes = self.encode(r, n, &w);
        let at = position(self.base.generation.get(), n);
        let offsets = [r.layout.backup() + at, at];
        for offset in offsets {
            r.file.write_all_at(&bytes, offset)?;
        }
        // Both independently readable copies are complete before acknowledgment.
        #[cfg(target_os = "linux")]
        r.file.sync_data()?;
        #[cfg(not(target_os = "linux"))]
        r.file.sync_all()?;
        self.confirm_pair(r, n, &bytes)?;
        self.writes.push(w);
        Ok(())
    }

    pub fn read(r: &MemberReader, base: RootStamp) -> Result<Option<Self>, Error> {
        if r.layout.format != crate::MemberFormat::Replayable {
            return Ok(None);
        }
        let mut writes = Vec::new();
        let dataset = intent_wire::scan(
            binding(r, base),
            r.layout.backup(),
            &mut [[0; core::mem::size_of::<Image>()]; 2],
            |at, bytes| r.file.read_exact_at(bytes, at),
            |b| *blake3::hash(b).as_bytes(),
            |w| {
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
        }))
    }

    pub fn check_range(&self, capacity: u64) -> Result<(), Error> {
        for w in &self.writes {
            range(capacity, w.offset, WRITE_BYTES)?;
        }
        Ok(())
    }

    pub fn overlay(&self, offset: u64, bytes: &mut [u8]) {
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
