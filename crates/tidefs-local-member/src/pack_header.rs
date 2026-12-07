// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Common physical envelope. The caller authenticates the header/body and
//! interprets bytes 32..48: a member ID for authority, a nonce for auxiliary copies.
pub(crate) const BANK_FRAMES: usize = 17; // at most one native volume map
pub(crate) fn count(header: &[u8], size: u64, limit: usize) -> Option<usize> {
    if header.len() != 4096
        || &header[..8] != b"TIDEPK01"
        || header[12..16] != [0; 4]
        || header[80..].iter().any(|b| *b != 0)
    {
        return None;
    }
    let n = u32::from_le_bytes(header[8..12].try_into().ok()?);
    let bytes = (1 + u64::from(n)) * 4096;
    (n != 0 && n as usize <= limit && bytes == size).then_some(n as usize)
}

/// Choose a page by the digest of its sealed bytes, never by
/// logical ordinal or bank ordinal. The caller still checks the frame key.
pub(crate) fn page<'a>(
    mut digests: impl Iterator<Item = &'a [u8; 32]>,
    expected: &[u8],
) -> Option<usize> {
    include!("authority_page.in")
}

use super::{Error, FrameRef, FRAME_BYTES};
pub(super) fn encode(
    pool: [u8; 16],
    identifier: [u8; 16],
    frames: &[(FrameRef, [u8; FRAME_BYTES])],
) -> Result<[u8; FRAME_BYTES], Error> {
    use tidefs_canonical_frame::verify;
    let count = u32::try_from(frames.len()).map_err(|_| Error::InvalidPackTarget)?;
    let mut body = blake3::Hasher::new();
    for (r, b) in frames {
        verify(r, b)?;
        body.update(b);
    }
    let mut h = [0; FRAME_BYTES];
    h[..8].copy_from_slice(b"TIDEPK01");
    h[8..12].copy_from_slice(&count.to_le_bytes());
    h[16..32].copy_from_slice(&pool);
    h[32..48].copy_from_slice(&identifier);
    h[48..80].copy_from_slice(body.finalize().as_bytes());
    Ok(h)
}
