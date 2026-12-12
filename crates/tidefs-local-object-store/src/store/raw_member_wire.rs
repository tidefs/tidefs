// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Identity and geometry of the immutable raw Store header. This wire is
//! shared by the Store and kernel-native member admission.

use super::{
    blake3,
    raw_receipt_wire::{self, BlockStoreIdentity},
};

/// The optional log arena is one contiguous tail reservation. It remains
/// fixed for the lifetime of the experimental member; resize is refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct IntentArena {
    pub(crate) start: u64,
    pub(crate) end: u64,
}

pub(crate) const INTENT_HEADER_LEN: usize = 96;
const INTENT_HEADER_VERSION: u32 = 3;
const INTENT_HEADER_CHECKSUM_OFFSET: usize = 64;

impl IntentArena {
    pub(crate) fn ordinary_end(self, before_backup_label: u64, min_ordinary_end: u64)
        -> Result<u64, &'static str>
    {
        if self.end != before_backup_label || self.start < min_ordinary_end
            || self.start % raw_receipt_wire::ALIGN != 0 || self.end % raw_receipt_wire::ALIGN != 0
            || self.end.checked_sub(self.start).is_none_or(|len| len < 2 * raw_receipt_wire::ALIGN)
        {
            return Err("invalid reserved intent arena geometry");
        }
        Ok(self.start)
    }
}

#[cfg(test)]
pub(crate) fn encode_intent_header(identity: BlockStoreIdentity, arena: IntentArena) -> [u8; INTENT_HEADER_LEN] {
    let mut encoded = [0; INTENT_HEADER_LEN];
    encoded[..48].copy_from_slice(&encode(identity)[..48]);
    encoded[8..12].copy_from_slice(&INTENT_HEADER_VERSION.to_le_bytes());
    encoded[12..16].copy_from_slice(&(INTENT_HEADER_LEN as u32).to_le_bytes());
    encoded[48..56].copy_from_slice(&arena.start.to_le_bytes());
    encoded[56..64].copy_from_slice(&arena.end.to_le_bytes());
    let digest = intent_format_digest(&encoded[..INTENT_HEADER_CHECKSUM_OFFSET]);
    encoded[INTENT_HEADER_CHECKSUM_OFFSET..].copy_from_slice(digest.as_bytes());
    encoded
}

fn intent_format_digest(header: &[u8]) -> blake3::Hash {
    let mut hash = blake3::Hasher::new_derive_key("tidefs:raw-member:reserved-intent-arena");
    hash.update(header);
    hash.finalize()
}

pub(crate) fn claims_intent_geometry(prefix: &[u8; 12]) -> bool {
    prefix[..8] == BLOCK_DATA_MAGIC
        && u32::from_le_bytes(prefix[8..].try_into().unwrap()) == INTENT_HEADER_VERSION
}

/// The kernel-native admission continues to use `decode` and refuses this
/// experimental geometry. Only the userspace Store consumes the new header.
pub(crate) fn decode_geometry(encoded: &[u8; INTENT_HEADER_LEN])
    -> Result<Option<(BlockStoreIdentity, Option<IntentArena>)>, &'static str>
{
    if encoded[..8] != BLOCK_DATA_MAGIC
        || u32::from_le_bytes(encoded[8..12].try_into().unwrap()) != INTENT_HEADER_VERSION
    {
        return decode(encoded[..BLOCK_DATA_FORMAT_HEADER_SIZE as usize].try_into().unwrap())
            .map(|identity| identity.map(|id| (id, None)));
    }
    if u32::from_le_bytes(encoded[12..16].try_into().unwrap()) != INTENT_HEADER_LEN as u32
        || encoded[INTENT_HEADER_CHECKSUM_OFFSET..]
            != *intent_format_digest(&encoded[..INTENT_HEADER_CHECKSUM_OFFSET]).as_bytes()
    {
        return Err("reserved intent arena header size or checksum mismatch");
    }
    let identity = BlockStoreIdentity {
        pool_guid: encoded[16..32].try_into().unwrap(),
        device_guid: encoded[32..48].try_into().unwrap(),
    };
    let arena = IntentArena {
        start: u64::from_le_bytes(encoded[48..56].try_into().unwrap()),
        end: u64::from_le_bytes(encoded[56..64].try_into().unwrap()),
    };
    Ok(Some((identity, Some(arena))))
}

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
