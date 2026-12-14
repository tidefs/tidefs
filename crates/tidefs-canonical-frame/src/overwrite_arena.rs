// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Direct root selection for the overwrite arena. A decoded choice is not
//! proof that its root is durable or that the caller owns the member.

use crate::FRAME_BYTES;

pub mod compact;
pub mod page;
pub mod root;
pub mod view;

pub const ARENA_SLOTS: u64 = 16_384;
/// The format owns these extents separately from labels and selector copies.
pub const ARENA_START: u64 = 1 << 20;
pub const DATA_START: u64 = ARENA_START + ARENA_SLOTS * FRAME_BYTES as u64;
pub const GRAIN_BYTES: u64 = 128 << 10;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Geometry {
    member_bytes: u64,
    grains: u64,
}

impl Geometry {
    pub fn from_member_bytes(member_bytes: u64, backup_label_bytes: u64) -> Option<Self> {
        if member_bytes > i64::MAX as u64 || member_bytes % FRAME_BYTES as u64 != 0 {
            return None;
        }
        let usable = member_bytes.checked_sub(backup_label_bytes)?.checked_sub(DATA_START)?;
        let grains = usable / GRAIN_BYTES;
        (grains >= 2).then_some(Self { member_bytes, grains })
    }

    pub const fn grains(self) -> u64 { self.grains }

    pub const fn member_bytes(self) -> u64 { self.member_bytes }

    pub fn data_offset(self, grain: u64) -> Option<u64> {
        (grain < self.grains).then(|| DATA_START + grain * GRAIN_BYTES)
    }

    pub fn page_offset(slot: u64) -> Option<u64> {
        (slot < ARENA_SLOTS).then(|| ARENA_START + slot * FRAME_BYTES as u64)
    }
}

pub const SELECTOR_OFFSETS: [u64; 3] = [282_624, 286_720, 290_816];
const MAGIC: &[u8; 8] = b"TIDERNG1";
const ENVELOPE_END: usize = 144;
const TAG: usize = FRAME_BYTES - 32;
const DOMAIN: &[u8] = b"TIDEFS:overwrite-arena:choice:v1\0";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ArenaRef {
    pub slot: u64,
    pub epoch: u64,
    pub sequence: u64,
    pub digest: [u8; 32],
}

impl ArenaRef {
    /// Immutable parents only name already allocated descendants.
    pub fn precedes(self, parent: Self) -> bool {
        self.slot < ARENA_SLOTS && self.slot != parent.slot && self.epoch != 0
            && self.sequence != 0 && (self.epoch, self.sequence) < (parent.epoch, parent.sequence)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Identity {
    pub pool: [u8; 16],
    pub member: [u8; 16],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Choice {
    pub generation: u64,
    pub root: ArenaRef,
    pub predecessor: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerifiedChoice {
    choice: Choice,
    tag: [u8; 32],
}

impl VerifiedChoice {
    pub const fn choice(self) -> Choice {
        self.choice
    }

    pub const fn tag(self) -> [u8; 32] {
        self.tag
    }

    pub fn immediately_follows(self, old: Self) -> bool {
        old.choice.generation.checked_add(1) == Some(self.choice.generation)
            && self.choice.predecessor == old.tag
            && self.choice.root.slot != old.choice.root.slot
            && match self.choice.root.epoch {
                epoch if epoch == old.choice.root.epoch => {
                    self.choice.root.sequence > old.choice.root.sequence
                }
                epoch if old.choice.root.epoch.checked_add(1) == Some(epoch) => {
                    self.choice.root.sequence == 0
                }
                _ => false,
            }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChoiceError {
    InvalidFields,
    NoAuthenticatedChoice,
    ConflictingCopies,
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn tag(key: &[u8; 32], bytes: &[u8]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new_keyed(key);
    hash.update(DOMAIN);
    hash.update(bytes);
    *hash.finalize().as_bytes()
}

impl Choice {
    fn validate(self) -> Result<(), ChoiceError> {
        if self.root.slot >= ARENA_SLOTS || self.root.epoch == 0 || self.generation == 0
            || self.root.epoch > self.generation
            || (self.generation == 1) != (self.predecessor == [0; 32])
            || (self.generation == 1 && self.root.sequence == 0)
        {
            return Err(ChoiceError::InvalidFields);
        }
        Ok(())
    }

    /// Encode a candidate for the exclusive publisher. Does not select it.
    pub fn encode(
        self,
        key: &[u8; 32],
        identity: Identity,
        frame: &mut [u8; FRAME_BYTES],
    ) -> Result<VerifiedChoice, ChoiceError> {
        self.validate()?;
        frame.fill(0);
        frame[..8].copy_from_slice(MAGIC);
        frame[8..24].copy_from_slice(&identity.pool);
        frame[24..40].copy_from_slice(&identity.member);
        frame[40..48].copy_from_slice(&self.generation.to_le_bytes());
        frame[48..56].copy_from_slice(&self.root.slot.to_le_bytes());
        frame[56..64].copy_from_slice(&self.root.epoch.to_le_bytes());
        frame[64..72].copy_from_slice(&self.root.sequence.to_le_bytes());
        frame[72..104].copy_from_slice(&self.root.digest);
        frame[104..136].copy_from_slice(&self.predecessor);
        frame[136..144].copy_from_slice(&ARENA_SLOTS.to_le_bytes());
        let tag = tag(key, &frame[..TAG]);
        frame[TAG..].copy_from_slice(&tag);
        Ok(VerifiedChoice { choice: self, tag })
    }

    /// A torn or unauthenticated copy supplies no evidence. Authenticated
    /// fields that this format cannot interpret are a refusal, not absence.
    pub fn decode(
        key: &[u8; 32],
        identity: Identity,
        frame: &[u8; FRAME_BYTES],
    ) -> Result<Option<VerifiedChoice>, ChoiceError> {
        let tag = tag(key, &frame[..TAG]);
        let observed = blake3::Hash::from_bytes(frame[TAG..].try_into().unwrap());
        if observed != blake3::Hash::from_bytes(tag) {
            return Ok(None);
        }
        if &frame[..8] != MAGIC || frame[8..24] != identity.pool
            || frame[24..40] != identity.member || u64_at(frame, 136) != ARENA_SLOTS
            || frame[ENVELOPE_END..TAG].iter().any(|&byte| byte != 0)
        {
            return Err(ChoiceError::InvalidFields);
        }
        let choice = Choice {
            generation: u64_at(frame, 40),
            root: ArenaRef {
                slot: u64_at(frame, 48),
                epoch: u64_at(frame, 56),
                sequence: u64_at(frame, 64),
                digest: frame[72..104].try_into().unwrap(),
            },
            predecessor: frame[104..136].try_into().unwrap(),
        };
        choice.validate()?;
        Ok(Some(VerifiedChoice { choice, tag }))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Selection {
    pub winner: VerifiedChoice,
    pub repair_mask: u8,
}

/// Choose by fixed-copy evidence, before opening any root. Callers must
/// refuse if that root cannot verify; there is no fallback choice here.
pub fn select(copies: [Option<VerifiedChoice>; 3]) -> Result<Selection, ChoiceError> {
    let [a, b, witness] = copies;
    let winner = match (a, b) {
        (None, None) => witness.ok_or(ChoiceError::NoAuthenticatedChoice)?,
        (Some(a), None) | (None, Some(a)) => a,
        (Some(a), Some(b)) if a == b || a.immediately_follows(b) => a,
        (Some(a), Some(b)) if b.immediately_follows(a) => b,
        _ => return Err(ChoiceError::ConflictingCopies),
    };
    if let Some(w) = witness {
        if w != winner && !w.immediately_follows(winner) && !winner.immediately_follows(w) {
            return Err(ChoiceError::ConflictingCopies);
        }
    }
    let repair_mask = copies.iter().enumerate().fold(0, |mask, (slot, copy)| {
        mask | (u8::from(*copy != Some(winner)) << slot)
    });
    Ok(Selection { winner, repair_mask })
}
