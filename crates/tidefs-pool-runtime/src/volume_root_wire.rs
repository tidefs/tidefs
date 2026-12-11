// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Framing and geometry for the ordinary immutable volume root.
use super::blake3;
pub(crate) const MAGIC: &[u8; 8] = b"TFSVOL02";
pub(crate) const VERSION: u16 = 2;
pub(crate) const BLOCK: u32 = 4096;
pub(crate) const CHUNK: usize = 1024 * 1024;
pub(crate) const LEAF_BLOCKS: u16 = (CHUNK / BLOCK as usize) as u16;
pub(crate) const PAYLOAD_LEN: usize = 8 + 2 + 8 + 8 + 4 * 5 + 8 + 8 + 1 + 2 + 1 + 64;
pub(crate) const LEN: usize = PAYLOAD_LEN + 32;

#[derive(Clone, Copy)]
pub(crate) struct Volume {
    pub(crate) generation: u64,
    pub(crate) capacity: u64,
    pub(crate) block: u32,
    pub(crate) logical: u32,
    pub(crate) physical: u32,
    pub(crate) optimal: u32,
    pub(crate) discard: u32,
    pub(crate) resize_generation: u64,
    pub(crate) snapshot_generation: u64,
    pub(crate) map: Option<([u8; 32], [u8; 32])>,
}

pub(crate) fn map_level(capacity: u64) -> u8 {
    let mut last = capacity.div_ceil(CHUNK as u64).saturating_sub(1);
    let mut level = 0;
    while last >= 256 {
        last >>= 8;
        level += 1;
    }
    level
}

pub(crate) fn valid_geometry(
    capacity: u64,
    block: u32,
    logical: u32,
    physical: u32,
    discard: u32,
) -> bool {
    capacity != 0
        && block == BLOCK
        && capacity % u64::from(BLOCK) == 0
        && logical == block
        && physical >= logical
        && discard != 0
}

impl Volume {
    #[allow(dead_code)] // The native projection changes only map and generation.
    pub(crate) fn with_successor(&self, generation: u64, map: ([u8; 32], [u8; 32])) -> Self {
        Self {
            generation,
            map: Some(map),
            ..*self
        }
    }

    pub(crate) fn encode(&self) -> [u8; LEN] {
        let mut bytes = [0; LEN];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..10].copy_from_slice(&VERSION.to_le_bytes());
        bytes[10..18].copy_from_slice(&self.generation.to_le_bytes());
        bytes[18..26].copy_from_slice(&self.capacity.to_le_bytes());
        bytes[26..30].copy_from_slice(&self.block.to_le_bytes());
        bytes[30..34].copy_from_slice(&self.logical.to_le_bytes());
        bytes[34..38].copy_from_slice(&self.physical.to_le_bytes());
        bytes[38..42].copy_from_slice(&self.optimal.to_le_bytes());
        bytes[42..46].copy_from_slice(&self.discard.to_le_bytes());
        bytes[46..54].copy_from_slice(&self.resize_generation.to_le_bytes());
        bytes[54..62].copy_from_slice(&self.snapshot_generation.to_le_bytes());
        bytes[62] = map_level(self.capacity);
        bytes[63..65].copy_from_slice(&LEAF_BLOCKS.to_le_bytes());
        if let Some((key, digest)) = self.map {
            bytes[65] = 1;
            bytes[66..98].copy_from_slice(&key);
            bytes[98..130].copy_from_slice(&digest);
        }
        let digest = blake3::hash(&bytes[..PAYLOAD_LEN]);
        bytes[PAYLOAD_LEN..].copy_from_slice(digest.as_bytes());
        bytes
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() != LEN {
            return Err("bad volume-root header");
        }
        if blake3::hash(&bytes[..PAYLOAD_LEN]).as_bytes() != &bytes[PAYLOAD_LEN..] {
            return Err("volume-root checksum mismatch");
        }
        let u64_at = |at| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let u32_at = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        if &bytes[..8] != MAGIC || bytes[8..10] != VERSION.to_le_bytes() {
            return Err("bad volume-root format");
        }
        let (capacity, block, logical, physical, optimal, discard) = (
            u64_at(18),
            u32_at(26),
            u32_at(30),
            u32_at(34),
            u32_at(38),
            u32_at(42),
        );
        if !valid_geometry(capacity, block, logical, physical, discard) {
            return Err("invalid committed volume geometry");
        }
        if bytes[62] != map_level(capacity) {
            return Err("volume map depth differs from its geometry");
        }
        if bytes[63..65] != LEAF_BLOCKS.to_le_bytes() {
            return Err("bad volume-map leaf geometry");
        }
        let key = bytes[66..98].try_into().unwrap();
        let digest = bytes[98..130].try_into().unwrap();
        let map = match bytes[65] {
            0 if key == [0; 32] && digest == [0; 32] => None,
            1 => Some((key, digest)),
            _ => return Err("volume map root presence is invalid"),
        };
        Ok(Self {
            generation: u64_at(10),
            capacity,
            block,
            logical,
            physical,
            optimal,
            discard,
            resize_generation: u64_at(46),
            snapshot_generation: u64_at(54),
            map,
        })
    }
}
