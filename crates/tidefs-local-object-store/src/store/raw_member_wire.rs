// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Identity and geometry of the immutable raw Store header. This wire is
//! shared by the Store and kernel-native member admission.

use super::{
    blake3,
    raw_receipt_wire::{self, BlockStoreIdentity},
};

/// Magic bytes for the identity-bound block-device data-region format header.
const BLOCK_DATA_MAGIC: [u8; 8] = *b"TFSBLK2\0";
/// Size of the block-device format header.
const BLOCK_DATA_FORMAT_HEADER_SIZE: u64 = raw_receipt_wire::FORMAT_HEADER_LEN;
/// Block-device format version.
const BLOCK_DATA_FORMAT_VERSION: u32 = 2;
const BLOCK_DATA_FORMAT_CHECKSUM_OFFSET: usize = 48;
// Reserve the last 512-byte sector before the raw span selectors for local
// label retirement. It is outside either discovery label area and outside
// the Store header and object log. Import never treats it as a discovery root.
pub(crate) const DESTROY_INTENT_OFFSET: u64 = raw_receipt_wire::SPAN_SELECTOR - 512;

fn block_format_digest(bytes: &[u8]) -> blake3::Hash {
    // Reject superseded development media before interpreting descriptors.
    let mut hash = blake3::Hasher::new();
    hash.update(b"tidefs:raw-member:span-inventory-and-receipt-witness");
    hash.update(bytes);
    hash.finalize()
}

pub(crate) fn encode(identity: BlockStoreIdentity) -> [u8; 80] {
    let mut encoded = [0u8; BLOCK_DATA_FORMAT_HEADER_SIZE as usize];
    encoded[0..8].copy_from_slice(&BLOCK_DATA_MAGIC);
    encoded[8..12].copy_from_slice(&BLOCK_DATA_FORMAT_VERSION.to_le_bytes());
    encoded[12..16].copy_from_slice(&(BLOCK_DATA_FORMAT_HEADER_SIZE as u32).to_le_bytes());
    encoded[16..32].copy_from_slice(&identity.pool_guid);
    encoded[32..48].copy_from_slice(&identity.device_guid);
    let checksum = block_format_digest(&encoded[..BLOCK_DATA_FORMAT_CHECKSUM_OFFSET]);
    encoded[BLOCK_DATA_FORMAT_CHECKSUM_OFFSET..].copy_from_slice(checksum.as_bytes());
    encoded
}

pub(crate) fn decode(encoded: &[u8; 80]) -> Result<Option<BlockStoreIdentity>, &'static str> {
    if encoded.iter().all(|byte| *byte == 0) {
        return Ok(None);
    }
    if encoded[0..8] != BLOCK_DATA_MAGIC {
        return Err("block-device store format header has invalid or retired magic");
    }
    if u32::from_le_bytes(encoded[8..12].try_into().unwrap()) != BLOCK_DATA_FORMAT_VERSION
        || u32::from_le_bytes(encoded[12..16].try_into().unwrap())
            != BLOCK_DATA_FORMAT_HEADER_SIZE as u32
    {
        return Err("block-device store format header has an incompatible version or size");
    }
    if encoded[BLOCK_DATA_FORMAT_CHECKSUM_OFFSET..]
        != *block_format_digest(&encoded[..BLOCK_DATA_FORMAT_CHECKSUM_OFFSET]).as_bytes()
    {
        return Err("block-device store format header checksum mismatch");
    }
    let mut pool_guid = [0u8; 16];
    pool_guid.copy_from_slice(&encoded[16..32]);
    let mut device_guid = [0u8; 16];
    device_guid.copy_from_slice(&encoded[32..48]);
    Ok(Some(BlockStoreIdentity {
        pool_guid,
        device_guid,
    }))
}
