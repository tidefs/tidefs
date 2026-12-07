// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![no_std]
#![forbid(unsafe_code)]

//! Immutable storage frames, format 1. A verified frame is not a storage receipt.
//! A reader must get the expected reference from an independently trusted manifest.

pub const FRAME_BYTES: usize = 4096;
pub const HEADER_BYTES: usize = 64;
pub const MAX_PAYLOAD: usize = FRAME_BYTES - HEADER_BYTES;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Data,
    Metadata,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ObjectId(pub [u8; 16]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DatasetId(pub [u8; 16]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameKey {
    pub kind: Kind,
    pub object: ObjectId,
    pub version: u64,
    pub ordinal: u64,
    pub dataset: DatasetId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameRef {
    pub key: FrameKey,
    pub payload_len: u32,
    pub digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameError {
    WrongFrameSize,
    PayloadTooLarge,
    HeaderMismatch,
    NonzeroPadding,
    DigestMismatch,
}

impl FrameKey {
    fn header(self, len: u32) -> [u8; HEADER_BYTES] {
        let kind: u16 = match self.kind {
            Kind::Data => 1,
            Kind::Metadata => 2,
        };
        let mut h = [0; HEADER_BYTES];
        h[..8].copy_from_slice(b"TIDEFRM\0");
        h[8..10].copy_from_slice(&1u16.to_le_bytes());
        h[10..12].copy_from_slice(&kind.to_le_bytes());
        h[12..16].copy_from_slice(&len.to_le_bytes());
        h[16..32].copy_from_slice(&self.object.0);
        h[32..40].copy_from_slice(&self.version.to_le_bytes());
        h[40..48].copy_from_slice(&self.ordinal.to_le_bytes());
        h[48..64].copy_from_slice(&self.dataset.0);
        h
    }
}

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
    if frame.len() != FRAME_BYTES {
        return Err(FrameError::WrongFrameSize);
    }
    if expected.payload_len > MAX_PAYLOAD as u32 {
        return Err(FrameError::PayloadTooLarge);
    }
    if frame[..HEADER_BYTES] != expected.key.header(expected.payload_len) {
        return Err(FrameError::HeaderMismatch);
    }
    let (payload, padding) = frame[HEADER_BYTES..].split_at(expected.payload_len as usize);
    if padding.iter().any(|b| *b != 0) {
        return Err(FrameError::NonzeroPadding);
    }
    let actual = *blake3::hash(frame).as_bytes();
    if actual != expected.digest {
        return Err(FrameError::DigestMismatch);
    }
    Ok((payload, actual))
}
