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
