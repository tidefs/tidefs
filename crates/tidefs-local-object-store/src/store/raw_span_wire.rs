// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Identity-bound raw span selection and descriptor walk. No allocation or
//! member I/O. Callers must finish the walk and verify any selected inventory
//! before admitting record reads. A descriptor is not an inventory authority.

use super::raw_receipt_wire::{BlockStoreIdentity, ALIGN, DATA_START, SPAN_SELECTOR as SELECTOR};
use super::{blake3, RECORD_HEADER_LEN_U64};

pub(crate) const TARGET: u64 = 8 * 1024 * 1024;

/// Bytes available to Data in the held append range, excluding the existing
/// metadata and recovery reserve. `remaining` excludes the zero terminator.
pub(crate) fn data_append_credit(capacity: u64, remaining: u64) -> u64 {
    remaining.saturating_sub((capacity / 32).min(TARGET))
}

const POINTER_LEN: usize = 40;
const SELECTOR_MAGIC: &[u8; 8] = b"TFRAWSEL";
pub(crate) const DESCRIPTOR_MAGIC: &[u8; 8] = b"TFRAWDES";
pub(crate) const INGEST_RECLAIM_MAGIC: &[u8; 8] = b"TFRAWRCM";
pub(crate) const INGEST_RECLAIM_REQUIRES_GUARDED_STARTUP: &str =
    "selected ingest reclaim requires guarded startup";
const DIGEST_LEN: usize = 32;
pub(crate) const SELECTOR_LEN: usize = 8 + 8 + POINTER_LEN + DIGEST_LEN;
pub(crate) const MAX_CHECKPOINT_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_DELTAS: usize = 128;
pub(crate) const MAX_DELTA_ROWS: usize = 6;
pub(crate) const MAX_DELTA_BYTES: usize = ALIGN as usize;
/// Bound the sum of complete detached footprints between base folds;
/// `MAX_DELTAS` independently caps descriptor and row lookup count.
pub(crate) const MAX_DELTA_RECOVERY_BYTES: u64 = 16 * 1024 * 1024;
const DELTA: u64 = 1 << 63;
pub(crate) const DESCRIPTOR_BODY_LEN: usize = 8 + 8 + 8 + 8 + POINTER_LEN + 8 + DIGEST_LEN;
pub(crate) const DESCRIPTOR_LEN: usize = DESCRIPTOR_BODY_LEN + DIGEST_LEN;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pointer {
    pub(crate) offset: u64,
    pub(crate) digest: [u8; DIGEST_LEN],
}

impl Pointer {
    fn decode(bytes: &[u8]) -> Self {
        Self {
            offset: number(&bytes[..8]),
            digest: bytes[8..].try_into().unwrap(),
        }
    }

    pub(crate) fn write(self, bytes: &mut [u8]) {
        bytes[..8].copy_from_slice(&self.offset.to_le_bytes());
        bytes[8..].copy_from_slice(&self.digest);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Selector {
    pub(crate) generation: u64,
    pub(crate) tip: Pointer,
}

impl Selector {
    pub(crate) const GENESIS: Self = Self {
        generation: 1,
        tip: Pointer {
            offset: 0,
            digest: [0; DIGEST_LEN],
        },
    };

    pub(crate) fn following_descriptor(
        self,
        id: BlockStoreIdentity,
        offset: u64,
        start: u64,
        end: u64,
        inventory: &[u8],
    ) -> Option<(Self, [u8; DESCRIPTOR_LEN])> {
        self.follow(id, offset, start, end, inventory, false)
    }

    #[allow(dead_code)] // Only userspace places detached writes.
    pub(crate) fn following_delta(
        self, id: BlockStoreIdentity, offset: u64, start: u64, end: u64, rows: &[u8],
    ) -> Option<(Self, [u8; DESCRIPTOR_LEN])> {
        if rows.is_empty() || rows.len() > MAX_DELTA_BYTES {
            return None;
        }
        self.follow(id, offset, start, end, rows, true)
    }

    fn follow(
        self, id: BlockStoreIdentity, offset: u64, start: u64, end: u64, inventory: &[u8], delta: bool,
    ) -> Option<(Self, [u8; DESCRIPTOR_LEN])> {
        let generation = self.generation.checked_add(1)?;
        let mut bytes = [0; DESCRIPTOR_LEN];
        bytes[..8].copy_from_slice(DESCRIPTOR_MAGIC);
        bytes[8..16].copy_from_slice(&generation.to_le_bytes());
        bytes[16..24].copy_from_slice(&start.to_le_bytes());
        bytes[24..32].copy_from_slice(&end.to_le_bytes());
        self.tip.write(&mut bytes[32..72]);
        if !inventory.is_empty() {
            let len = inventory.len() as u64 | if delta { DELTA } else { 0 };
            bytes[72..80].copy_from_slice(&len.to_le_bytes());
            bytes[80..DESCRIPTOR_BODY_LEN].copy_from_slice(blake3::hash(inventory).as_bytes());
        }
        seal(id, &mut bytes);
        let tip = Pointer {
            offset,
            digest: bytes[DESCRIPTOR_BODY_LEN..].try_into().unwrap(),
        };
        Some((Self { generation, tip }, bytes))
    }

    pub(crate) fn first_copy_offset(self) -> u64 {
        SELECTOR + (self.generation % 2) * ALIGN
    }

    pub(crate) fn encode(self, id: BlockStoreIdentity) -> [u8; SELECTOR_LEN] {
        let mut bytes = [0; SELECTOR_LEN];
        bytes[..8].copy_from_slice(SELECTOR_MAGIC);
        bytes[8..16].copy_from_slice(&self.generation.to_le_bytes());
        self.tip.write(&mut bytes[16..56]);
        seal(id, &mut bytes);
        bytes
    }

    pub(crate) fn decode(bytes: &[u8; SELECTOR_LEN], id: BlockStoreIdentity) -> Option<Self> {
        if &bytes[..8] != SELECTOR_MAGIC || !valid_digest(id, bytes) {
            return None;
        }
        let selection = Self {
            generation: number(&bytes[8..16]),
            tip: Pointer::decode(&bytes[16..56]),
        };
        if selection == Self::GENESIS || (selection.generation > 1 && selection.tip.offset != 0) {
            Some(selection)
        } else {
            None
        }
    }
}

fn number(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().unwrap())
}

/// Extract the link after the caller has authenticated the descriptor.
pub(crate) fn descriptor_parent(bytes: &[u8; DESCRIPTOR_LEN]) -> Pointer {
    Pointer::decode(&bytes[32..72])
}

fn digest(id: BlockStoreIdentity, bytes: &[u8]) -> [u8; DIGEST_LEN] {
    let mut hash = blake3::Hasher::new();
    hash.update(&id.pool_guid);
    hash.update(&id.device_guid);
    hash.update(bytes);
    *hash.finalize().as_bytes()
}

pub(crate) fn seal(id: BlockStoreIdentity, bytes: &mut [u8]) {
    let (body, stored) = bytes.split_at_mut(bytes.len() - DIGEST_LEN);
    stored.copy_from_slice(&digest(id, body));
}

fn valid_digest(id: BlockStoreIdentity, bytes: &[u8]) -> bool {
    let (body, stored) = bytes.split_at(bytes.len() - DIGEST_LEN);
    stored == digest(id, body)
}

pub(crate) fn successor(start: u64, end: u64, limit: u64) -> Option<(u64, u64)> {
    if start < DATA_START || end.checked_sub(start)? < TARGET {
        return None;
    }
    let descriptor = end
        .checked_add(RECORD_HEADER_LEN_U64)?
        .checked_next_multiple_of(ALIGN)?;
    let next = descriptor.checked_add(ALIGN)?;
    (next.checked_add(ALIGN)? <= limit).then_some((descriptor, next))
}

pub(crate) fn inventory_end(descriptor: u64, len: u64) -> Option<u64> {
    descriptor
        .checked_add(ALIGN)?
        .checked_add(len)?
        .checked_next_multiple_of(ALIGN)
}

pub(crate) fn valid_window(start: u64, end: u64, limit: u64) -> bool {
    start >= DATA_START
        && start % ALIGN == 0
        && end % ALIGN == 0
        && end <= limit
        && end.checked_sub(start).is_some_and(|len| len >= ALIGN)
}

/// Adjacent generations do not suffice on their own: `Chain::step` also
/// checks that the first descriptor links to the observed older pointer.
pub(crate) fn select_pair(
    copies: [Option<Selector>; 2],
) -> Result<Option<(Selector, Option<Selector>)>, &'static str> {
    Ok(Some(match copies {
        [None, None] => return Ok(None),
        [Some(a), None] | [None, Some(a)] => (a, None),
        [Some(a), Some(b)] if a == b => (a, None),
        [Some(a), Some(b)] => {
            let (older, newer) = if a.generation < b.generation {
                (a, b)
            } else {
                (b, a)
            };
            if older.generation.checked_add(1) != Some(newer.generation) {
                return Err("raw span selector generations disagree");
            }
            (newer, Some(older))
        }
    }))
}

pub(crate) struct Chain {
    id: BlockStoreIdentity,
    tip: Pointer,
    generation: u64,
    limit: u64,
    selection: Selector,
    split_predecessor: Option<Selector>,
    newer_start: Option<u64>,
    deltas: usize,
    delta_window: Option<(u64, u64)>,
}

pub(crate) enum Step {
    Sealed {
        start: u64,
        end: u64,
        next: u64,
    },
    Inventory {
        start: u64,
        end: u64,
        metadata_end: u64,
        len: usize,
        digest: [u8; DIGEST_LEN],
        epoch: u64,
    },
    Delta {
        start: u64,
        end: u64,
        metadata_end: u64,
        len: usize,
        digest: [u8; DIGEST_LEN],
    },
}

impl Chain {
    pub(crate) const fn new(
        id: BlockStoreIdentity,
        selection: Selector,
        split_predecessor: Option<Selector>,
        limit: u64,
    ) -> Self {
        Self {
            id,
            tip: selection.tip,
            generation: selection.generation,
            limit,
            selection,
            split_predecessor,
            newer_start: None,
            deltas: 0,
            delta_window: None,
        }
    }

    pub(crate) fn descriptor_offset(&self) -> Result<Option<u64>, &'static str> {
        if self.generation <= 1 {
            return Ok(None);
        }
        if self.tip.offset < DATA_START
            || self.tip.offset % ALIGN != 0
            || self
                .tip
                .offset
                .checked_add(ALIGN)
                .is_none_or(|end| end > self.limit)
        {
            return Err("raw span descriptor leaves member geometry");
        }
        Ok(Some(self.tip.offset))
    }

    pub(crate) fn step(&mut self, bytes: &[u8; DESCRIPTOR_LEN]) -> Result<Step, &'static str> {
        self.step_for(bytes, false)
    }

    /// Authenticate a marked inventory. The caller must read both copies
    /// and supply any decoded predecessor when constructing the chain.
    #[allow(dead_code)] // Ordinary native opens never call this.
    pub(crate) fn step_reclaim(
        &mut self,
        bytes: &[u8; DESCRIPTOR_LEN],
    ) -> Result<Step, &'static str> {
        self.step_for(bytes, true)
    }

    fn step_for(&mut self, bytes: &[u8; DESCRIPTOR_LEN], marked_only: bool) -> Result<Step, &'static str> {
        let at = self
            .descriptor_offset()?
            .ok_or("unexpected raw span descriptor")?;
        let first = self.generation == self.selection.generation;
        let reclaim = if &bytes[..8] == DESCRIPTOR_MAGIC {
            false
        } else if &bytes[..8] == INGEST_RECLAIM_MAGIC {
            true
        } else {
            return Err("invalid selected raw span descriptor");
        };
        if !valid_digest(self.id, bytes)
            || bytes[DESCRIPTOR_BODY_LEN..] != self.tip.digest
            || number(&bytes[8..16]) != self.generation
        {
            return Err("invalid selected raw span descriptor");
        }
        let start = number(&bytes[16..24]);
        let end = number(&bytes[24..32]);
        let previous = descriptor_parent(bytes);
        let encoded_len = number(&bytes[72..80]);
        let delta = encoded_len & DELTA != 0;
        let checkpoint_len = encoded_len & !DELTA;
        let checkpoint_digest = &bytes[80..DESCRIPTOR_BODY_LEN];
        if first && self.split_predecessor.is_some_and(|p| p.tip != previous) {
            return Err("raw span selector predecessor disagrees with descriptor");
        }
        // Both ordinary carriers stop before reading the inventory or
        // acting on either selector. Never retry the older choice.
        if reclaim && !marked_only {
            return Err(INGEST_RECLAIM_REQUIRES_GUARDED_STARTUP);
        }
        if marked_only && (!reclaim || !first || checkpoint_len == 0) {
            return Err("ingest reclaim requires a marked checkpoint");
        }
        if delta && (marked_only || checkpoint_len == 0 || checkpoint_len > MAX_DELTA_BYTES as u64
            || self.deltas >= MAX_DELTAS || self.newer_start.is_some() || self.generation <= 2)
        {
            return Err("invalid detached inventory delta");
        }
        if checkpoint_len != 0 {
            let metadata_end = inventory_end(at, checkpoint_len)
                .filter(|&address| address <= self.limit)
                .ok_or("selected raw checkpoint metadata leaves member")?;
            if (!first && self.deltas == 0)
                || checkpoint_len > MAX_CHECKPOINT_BYTES as u64
                || (at < end && start < metadata_end)
                || !valid_window(start, end, self.limit)
                || self.delta_window.is_some_and(|window| window != (start, end))
            {
                return Err("selected raw checkpoint window has invalid bounds");
            }
            let digest = checkpoint_digest.try_into().unwrap();
            if delta {
                self.deltas += 1;
                self.delta_window = Some((start, end));
                self.tip = previous;
                self.generation -= 1;
                return Ok(Step::Delta { start, end, metadata_end, len: checkpoint_len as usize, digest });
            }
            let epoch = self.generation;
            self.generation = 1;
            return Ok(Step::Inventory {
                start,
                end,
                metadata_end,
                len: checkpoint_len as usize,
                digest,
                epoch,
            });
        }
        if self.deltas != 0 {
            return Err("detached inventory delta has no base checkpoint");
        }
        let (descriptor, next) =
            successor(start, end, self.limit).ok_or("raw span descriptor has invalid bounds")?;
        if descriptor != at {
            return Err("raw span descriptor is not after its records");
        }
        if self.newer_start.is_some_and(|newer| newer != next)
            || (self.generation == 2 && (previous != Pointer::default() || start != DATA_START))
            || (self.generation > 2 && previous.offset >= start)
        {
            return Err("raw span descriptors overlap or leave a gap");
        }
        if checkpoint_digest.iter().any(|byte| *byte != 0) {
            return Err("noncanonical raw span descriptor");
        }
        self.newer_start = Some(start);
        self.tip = previous;
        self.generation -= 1;
        Ok(Step::Sealed { start, end, next })
    }
}
