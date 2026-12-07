// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
pub const FRAME_BYTES: usize = 4096;
pub const HEADER_BYTES: usize = 64;
pub const MAX_PAYLOAD: usize = FRAME_BYTES - HEADER_BYTES;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Kind {
    Data,
    Metadata,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ObjectId(pub [u8; 16]);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DatasetId(pub [u8; 16]);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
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
    pub(crate) fn header(self, len: u32) -> [u8; HEADER_BYTES] {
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

/// Encode a canonical candidate. The hash provider must implement BLAKE3.
/// A candidate conveys no authority or durability until its writer commits it.
pub fn encode_with_hash(
    key: FrameKey,
    payload: &[u8],
    out: &mut [u8; FRAME_BYTES],
    hash: impl FnOnce(&[u8]) -> [u8; 32],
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
        digest: hash(out),
    })
}

/// Structural checks only. The caller must independently authenticate the bytes.
pub(crate) fn payload(frame: &[u8], key: FrameKey, len: u32) -> Result<&[u8], FrameError> {
    if frame.len() != FRAME_BYTES {
        return Err(FrameError::WrongFrameSize);
    }
    if len > MAX_PAYLOAD as u32 {
        return Err(FrameError::PayloadTooLarge);
    }
    if frame[..HEADER_BYTES] != key.header(len) {
        return Err(FrameError::HeaderMismatch);
    }
    let (payload, padding) = frame[HEADER_BYTES..].split_at(len as usize);
    if padding.iter().any(|b| *b != 0) {
        return Err(FrameError::NonzeroPadding);
    }
    Ok(payload)
}

/// Check the exact identity, canonical padding, and digest before returning any payload.
pub fn verify_with_hash<'a>(
    expected: &FrameRef,
    frame: &'a [u8],
    hash: impl FnOnce(&[u8]) -> [u8; 32],
) -> Result<(&'a [u8], [u8; 32]), FrameError> {
    let bytes = payload(frame, expected.key, expected.payload_len)?;
    let digest = hash(frame);
    if digest != expected.digest {
        return Err(FrameError::DigestMismatch);
    }
    Ok((bytes, digest))
}
