// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Ordinary Pool logical root and receipt key derivation.
use super::{blake3, record_wire};

pub(crate) const PLACEMENT_RECEIPT_CONTEXT: &str = "TideFS pool placement receipt object key v1";
pub(crate) const POOL_PLACEMENT_RECEIPT_KEY_PREFIX: [u8; 8] = *b"TFSPRCPT";

pub(crate) fn canonical_root_key() -> [u8; 32] {
    record_wire::name_key(b"tidefs:canonical-pool-root:v1")
}

pub(crate) fn placement_receipt_key(key: [u8; 32]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_derive_key(PLACEMENT_RECEIPT_CONTEXT);
    hasher.update(b"receipt");
    hasher.update(&key);
    let mut bytes = *hasher.finalize().as_bytes();
    bytes[..8].copy_from_slice(&POOL_PLACEMENT_RECEIPT_KEY_PREFIX);
    bytes
}

pub(crate) const POOL_RECEIPT_GENERATION_HIGH_WATER_KEY_PREFIX: [u8; 8] = *b"TFSPRGHW";
pub(crate) const GENERATION_HIGH_WATER_MAGIC: [u8; 8] = *b"TFSPGH1\0";

pub(crate) fn generation_high_water_key() -> [u8; 32] {
    let mut bytes = *blake3::hash(b"tidefs-pool-receipt-generation-high-water-v1").as_bytes();
    bytes[..8].copy_from_slice(&POOL_RECEIPT_GENERATION_HIGH_WATER_KEY_PREFIX);
    bytes
}

pub(crate) fn decode_generation_high_water(bytes: &[u8]) -> Option<([u8; 16], u64)> {
    if bytes.len() != 64
        || bytes[..8] != GENERATION_HIGH_WATER_MAGIC
        || bytes[32..] != *blake3::hash(&bytes[..32]).as_bytes()
    {
        return None;
    }
    Some((
        bytes[8..24].try_into().ok()?,
        u64::from_le_bytes(bytes[24..32].try_into().ok()?),
    ))
}

pub(crate) fn placement_key_pair(key: [u8; 32]) -> (u64, u64) {
    let digest = blake3::hash(&key);
    let bytes = digest.as_bytes();
    (
        u64::from_le_bytes(bytes[..8].try_into().unwrap()),
        u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
    )
}
