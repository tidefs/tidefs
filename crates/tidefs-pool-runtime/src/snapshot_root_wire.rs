// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Snapshot descriptor encoding used by Pool and the native checkpoint scan.
use super::blake3;

const MAGIC: &[u8; 8] = b"TFSSNP02";
const VERSION: u16 = 2;
const BODY_LEN: usize = 107;
pub(crate) const LEN: usize = BODY_LEN + 32;

pub(crate) struct Snapshot {
    pub(crate) generation: u64,
    pub(crate) source_id: [u8; 16],
    pub(crate) source_kind: u8,
    pub(crate) source_generation: u64,
    pub(crate) source_key: [u8; 32],
    pub(crate) source_digest: [u8; 32],
}

impl Snapshot {
    #[allow(dead_code)] // Only userspace publishes snapshot descriptors.
    pub(crate) fn encode(&self) -> [u8; LEN] {
        let mut bytes = [0; LEN];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..10].copy_from_slice(&VERSION.to_le_bytes());
        bytes[10..18].copy_from_slice(&self.generation.to_le_bytes());
        bytes[18..34].copy_from_slice(&self.source_id);
        bytes[34] = self.source_kind;
        bytes[35..43].copy_from_slice(&self.source_generation.to_le_bytes());
        bytes[43..75].copy_from_slice(&self.source_key);
        bytes[75..BODY_LEN].copy_from_slice(&self.source_digest);
        let checksum = blake3::hash(&bytes[..BODY_LEN]);
        bytes[BODY_LEN..].copy_from_slice(checksum.as_bytes());
        bytes
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() != LEN || &bytes[..8] != MAGIC {
            return Err("bad snapshot-root header");
        }
        if blake3::hash(&bytes[..BODY_LEN]).as_bytes() != &bytes[BODY_LEN..] {
            return Err("snapshot-root checksum mismatch");
        }
        if u16::from_le_bytes(bytes[8..10].try_into().unwrap()) != VERSION {
            return Err("unsupported snapshot-root version");
        }
        let generation = u64::from_le_bytes(bytes[10..18].try_into().unwrap());
        let source_generation = u64::from_le_bytes(bytes[35..43].try_into().unwrap());
        let source_kind = bytes[34];
        if generation == 0 || source_generation == 0 || !matches!(source_kind, 1 | 2) {
            return Err("invalid snapshot-root generation or source type");
        }
        Ok(Self {
            generation,
            source_id: bytes[18..34].try_into().unwrap(),
            source_kind,
            source_generation,
            source_key: bytes[43..75].try_into().unwrap(),
            source_digest: bytes[75..BODY_LEN].try_into().unwrap(),
        })
    }
}
