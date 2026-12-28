// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One producer, not two checks of the same freshly assembled bytes.
//! All fields are private to this module. Nothing that receives an image
//! can change its bytes or substitute a receipt digest.

pub struct CanonicalImage {
    bytes: Vec<u8>,
    digest: [u8; 32],
}

impl CanonicalImage {
    /// Append the canonical checksum to the body and include that trailer
    /// in the placement receipt. This does not certify anything on media.
    pub fn finish(mut body: Vec<u8>) -> Self {
        let mut hash = blake3::Hasher::new();
        hash.update(&body);
        let trailer = hash.finalize();
        body.extend_from_slice(trailer.as_bytes());
        hash.update(trailer.as_bytes());
        Self { bytes: body, digest: *hash.finalize().as_bytes() }
    }

    pub fn digest(&self) -> [u8; 32] { self.digest }
    pub fn as_slice(&self) -> &[u8] { &self.bytes }
}

// Complete supplied wires do not necessarily use a canonical trailer.
// This includes the raw replacement and failure-cut fixtures. They must
// not be able to assert a digest, or to acquire an extra trailer.
impl From<Vec<u8>> for CanonicalImage {
    fn from(bytes: Vec<u8>) -> Self {
        Self { digest: super::digest32(&bytes), bytes }
    }
}

impl std::ops::Deref for CanonicalImage {
    type Target = [u8];
    fn deref(&self) -> &[u8] { self.as_slice() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bound_placement_covers_body_and_only_one_trailer() {
        for len in [0, 1, 32, 63, 64, 992, 1024, 1025, 65_536] {
            let mut body = Vec::with_capacity(len + 32);
            body.resize(len, 7);
            let allocation = body.as_ptr();
            let image = CanonicalImage::finish(body);
            assert_eq!(image.as_ptr(), allocation);
            assert_eq!(image.len(), len + 32);
            assert_eq!(&image[len..], blake3::hash(&image[..len]).as_bytes());
            assert_eq!(image.digest(), *blake3::hash(&image).as_bytes());
            let original = CanonicalImage::from(image.to_vec());
            assert_eq!(original.as_slice(), image.as_slice());
            assert_eq!(original.digest(), image.digest());
        }
    }
}
