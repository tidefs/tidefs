// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Identity-bound receipt births and selector authority on ordinary raw media.
//! No file I/O, allocation, or fallback to append history. A selected birth
//! still requires exact verification against the recovered member inventory.

use super::blake3;

/// Immutable identity of one byte-addressable member of a labelled Pool.
///
/// Mutable topology, capacity, and layout stay in Pool label authority.  A
/// device can be grown, reordered, exported, or admitted to a later topology
/// without changing the incarnation of the object log stored on it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BlockStoreIdentity {
    pub pool_guid: [u8; 16],
    pub device_guid: [u8; 16],
}

pub(crate) const ALIGN: u64 = 4096;
// The system-area end is also the start of the identity-bound Store header.
pub(crate) const FORMAT_OFFSET: u64 = 270_336;
pub(crate) const FORMAT_HEADER_LEN: u64 = 80;
pub(crate) const SPAN_SELECTOR: u64 = (FORMAT_OFFSET + FORMAT_HEADER_LEN).div_ceil(ALIGN) * ALIGN;
const SLOTS: [u64; 2] = [SPAN_SELECTOR + 2 * ALIGN, SPAN_SELECTOR + 3 * ALIGN];
pub(crate) const WITNESS: usize = 2;
pub(crate) const OFFSETS: [u64; 3] = [SLOTS[0], SLOTS[1], SLOTS[1] + ALIGN];
pub(crate) const DATA_START: u64 = OFFSETS[WITNESS] + ALIGN;
pub(crate) const LEN: usize = 80;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ReceiptBirth {
    pub sequence: u64,
    pub digest: [u8; 32],
}

impl ReceiptBirth {
    pub fn from_record(sequence: u64, parent: u64, roster_prepared: bool, payload: &[u8]) -> Self {
        let mut hash = blake3::Hasher::new_derive_key("tidefs:raw-member:selected-receipt");
        hash.update(&sequence.to_le_bytes());
        hash.update(&parent.to_le_bytes());
        hash.update(&[u8::from(roster_prepared)]);
        hash.update(payload);
        Self { sequence, digest: *hash.finalize().as_bytes() }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Choice {
    pub generation: u64,
    pub receipt: Option<ReceiptBirth>,
}

impl Choice {
    pub(crate) const EMPTY: Self = Self { generation: 0, receipt: None };

    pub(crate) fn successor(self, receipt: Option<ReceiptBirth>) -> Option<Self> {
        Some(Self { generation: self.generation.checked_add(1)?, receipt })
    }

    pub(crate) const fn first_normal(self) -> usize {
        (self.generation & 1) as usize
    }

    pub(crate) fn encode(self, id: BlockStoreIdentity) -> [u8; LEN] {
        let mut bytes = [0; LEN];
        bytes[..8].copy_from_slice(&self.generation.to_le_bytes());
        if let Some(birth) = self.receipt {
            bytes[8..16].copy_from_slice(&birth.sequence.to_le_bytes());
            bytes[16..48].copy_from_slice(&birth.digest);
        }
        let mut hash = blake3::Hasher::new_derive_key("tidefs:raw-member:canonical-receipt-choice");
        hash.update(&id.pool_guid);
        hash.update(&id.device_guid);
        hash.update(&bytes[..48]);
        bytes[48..].copy_from_slice(hash.finalize().as_bytes());
        bytes
    }

    pub(crate) fn decode(bytes: [u8; LEN], id: BlockStoreIdentity) -> Option<Self> {
        let generation = u64::from_le_bytes(bytes[..8].try_into().unwrap());
        let sequence = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
        let choice = Self {
            generation,
            receipt: (sequence != 0).then(|| ReceiptBirth {
                sequence,
                digest: bytes[16..48].try_into().unwrap(),
            }),
        };
        (choice.encode(id) == bytes && (generation != 0 || choice.receipt.is_none()))
            .then_some(choice)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChoiceError {
    Missing,
    NormalConflict,
    WitnessConflict,
}

/// The two normal copies establish authority. A witness can recover an exact
/// birth only when neither normal copy authenticates. An incompatible valid
/// copy is a refusal, not an excuse to try an older birth.
pub(crate) fn select(copies: [Option<Choice>; 3]) -> Result<Choice, ChoiceError> {
    let [a, b, witness] = copies;
    let choice = match (a, b) {
        (None, None) => witness.ok_or(ChoiceError::Missing)?,
        (Some(choice), None) | (None, Some(choice)) => choice,
        (Some(a), Some(b)) if a == b => a,
        (Some(a), Some(b)) if a.generation.checked_add(1) == Some(b.generation) => b,
        (Some(a), Some(b)) if b.generation.checked_add(1) == Some(a.generation) => a,
        (Some(_), Some(_)) => return Err(ChoiceError::NormalConflict),
    };
    if witness.is_some_and(|w| w.generation.abs_diff(choice.generation) > 1
        || (w.generation == choice.generation && w != choice))
    {
        return Err(ChoiceError::WitnessConflict);
    }
    Ok(choice)
}
