// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Materialize one explicitly identified dense volume pack. Neither the file
//! name nor the root-like contents of an arbitrary frame grant authority.
use crate::blake3;
use crate::raw_block_file::PackSource;
use kernel::{error::code, prelude::*};

#[path = "../../tidefs-canonical-frame/src/pack_count.rs"]
mod envelope;
// Kbuild cannot link a Cargo dependency. Compile the same pure wire decoder;
// the independent authority here is the whole pack ID, not a FrameRef.
#[allow(dead_code)]
#[path = "../../tidefs-canonical-frame/src/wire.rs"]
mod wire;
use wire::{DatasetId, FrameKey, Kind, ObjectId};
pub(super) use wire::{FRAME_BYTES as FRAME, HEADER_BYTES, MAX_PAYLOAD as PAYLOAD};
pub(super) const MAX_ROWS: usize = 256;

pub(crate) struct PackImage(KVec<u8>);
impl PackImage {
    pub(crate) fn load(sectors: u64, id: [u8; 32]) -> Result<Self> {
        let mut bytes = KVec::new();
        let src = PackSource::open()?;
        verify(
            sectors,
            id,
            src.len(),
            |index, frame| src.read((index * FRAME) as u64, frame),
            |row| {
                bytes.extend_from_slice(row, GFP_KERNEL)?;
                Ok(())
            },
        )?;
        Ok(Self(bytes))
    }
    pub(crate) fn read(&self, sector: u64, dst: &mut [u8]) -> Result {
        let off = sector
            .checked_mul(512)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(code::EINVAL)?;
        let end = off.checked_add(dst.len()).ok_or(code::EINVAL)?;
        dst.copy_from_slice(self.0.get(off..end).ok_or(code::EINVAL)?);
        Ok(())
    }
}

/// The sink remains private until verification of the full group succeeds.
pub(super) fn verify(
    sectors: u64,
    id: [u8; 32],
    size: u64,
    mut get: impl FnMut(usize, &mut [u8]) -> Result,
    mut accept: impl FnMut(&[u8]) -> Result,
) -> Result {
    let capacity = sectors
        .checked_mul(512)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(code::EINVAL)?;
    let count = capacity.div_ceil(PAYLOAD);
    if capacity == 0 || capacity % FRAME != 0 || count > MAX_ROWS || id == [0; 32] {
        return Err(code::EINVAL);
    }
    let mut frame = KVec::from_elem(0u8, FRAME, GFP_KERNEL)?;
    get(0, &mut frame)?;
    if blake3::hash(&frame).0 != id
        || envelope::pack_frame_count(&frame, size, MAX_ROWS) != Some(count)
    {
        return Err(code::EINVAL);
    }
    let expected: [u8; 32] = frame[48..80].try_into().map_err(|_| code::EINVAL)?;
    let mut copied = 0;
    let mut hash = blake3::Hasher::new();
    let mut dataset = [0; 16];
    for q in 0..count {
        get(q + 1, &mut frame)?;
        hash.update(&frame);
        let len = PAYLOAD.min(capacity - q * PAYLOAD);
        if q == 0 {
            dataset.copy_from_slice(&frame[48..64]);
        }
        let version = u64::from_le_bytes(frame[32..40].try_into().map_err(|_| code::EINVAL)?);
        if version == 0 {
            return Err(code::EINVAL);
        }
        let key = FrameKey {
            kind: Kind::Data,
            object: ObjectId(*b"TIDE:VOL:RAW:v1\0"),
            version,
            ordinal: q as u64,
            dataset: DatasetId(dataset),
        };
        let payload = wire::payload(&frame, key, len as u32).map_err(|_| code::EINVAL)?;
        accept(payload)?;
        copied += payload.len();
    }
    let exact = hash.finalize().0 == expected;
    let complete = copied == capacity;
    if !include!("pack_image_publish.in") {
        return Err(code::EIO);
    }
    Ok(())
}
