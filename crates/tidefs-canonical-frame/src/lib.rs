// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![no_std]
#![forbid(unsafe_code)]

//! Immutable storage frames, format 1. A verified frame is not a storage receipt.
//! A reader must get the expected reference from an independently trusted manifest.

pub mod member_label;
mod pack_count;
pub use pack_count::pack_frame_count;
pub mod root_history;
pub mod root_wire;
mod wire;
pub use wire::{
    DatasetId, FrameError, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES, HEADER_BYTES,
    MAX_PAYLOAD,
};

/// Logical volume map identity, independent of physical placement. The caller
/// must supply the complete recovered map in strictly increasing ordinal order.
pub fn volume_root<'a>(
    pool: [u8; 16],
    dataset: DatasetId,
    capacity: u64,
    refs: impl ExactSizeIterator<Item = &'a FrameRef>,
) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"TIDEFS:VOLUME:READ-MAP:v1\0");
    h.update(&pool);
    h.update(&dataset.0);
    h.update(&capacity.to_le_bytes());
    h.update(&(refs.len() as u64).to_le_bytes());
    for r in refs {
        h.update(&r.key.ordinal.to_le_bytes());
        h.update(&r.key.version.to_le_bytes());
        h.update(&r.payload_len.to_le_bytes());
        h.update(&r.digest);
    }
    *h.finalize().as_bytes()
}

/// Form a candidate reference without allocating a frame on the kernel stack.
/// An oversized payload leaves the caller's output unchanged.
pub fn encode_into(
    key: FrameKey,
    payload: &[u8],
    out: &mut [u8; FRAME_BYTES],
) -> Result<FrameRef, FrameError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(FrameError::PayloadTooLarge);
    }
    let payload_len = payload.len() as u32;
    out[..HEADER_BYTES].copy_from_slice(&key.header(payload_len));
    let (data, padding) = out[HEADER_BYTES..].split_at_mut(payload.len());
    data.copy_from_slice(payload);
    padding.fill(0);
    Ok(FrameRef {
        key,
        payload_len,
        digest: *blake3::hash(out).as_bytes(),
    })
}

/// Return a bounded payload view only after checking identity, representation and
/// all 4096 bytes against the expected reference. Never discover identity or
/// determine a slice boundary from unauthenticated media fields.
pub fn verify<'a>(expected: &FrameRef, frame: &'a [u8]) -> Result<&'a [u8], FrameError> {
    verify_with_digest(expected, frame).map(|(payload, _)| payload)
}

/// The same checks as `verify`, also returning the digest computed over the
/// supplied bytes. A participant can use it in a completion without rehashing.
pub fn verify_with_digest<'a>(
    expected: &FrameRef,
    frame: &'a [u8],
) -> Result<(&'a [u8], [u8; 32]), FrameError> {
    let payload = wire::payload(frame, expected.key, expected.payload_len)?;
    let actual = *blake3::hash(frame).as_bytes();
    if actual != expected.digest {
        return Err(FrameError::DigestMismatch);
    }
    Ok((payload, actual))
}
