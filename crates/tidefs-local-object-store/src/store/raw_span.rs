// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Raw member span publication. Selector sectors and span descriptors are
//! metadata, not record space. A prepared descriptor has no authority until
//! the fixed selector names its exact bytes. A checkpoint terminates the
//! descriptor walk and replaces prefix replay with an exact record inventory.

use super::{io_error, BlockStoreIdentity, Result, StoreError, RECORD_HEADER_LEN_U64};
use std::fs::File;
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::path::Path;

pub(super) const ALIGN: u64 = 4096;
// A seal leaves a terminal header, aligns the descriptor, then starts the
// next span one sector after it. Use this bound before a separate barrier.
pub(super) const MAX_SEAL_GAP: u64 = RECORD_HEADER_LEN_U64 + 2 * ALIGN - 1;
pub(super) const TARGET: u64 = 8 * 1024 * 1024;
const SELECTOR: u64 =
    (super::BLOCK_DEVICE_DATA_REGION_OFFSET + super::BLOCK_DATA_FORMAT_HEADER_SIZE).div_ceil(ALIGN)
        * ALIGN;
pub(super) const DATA_START: u64 = SELECTOR + 2 * ALIGN;
const POINTER_LEN: usize = 40;
const SELECTOR_MAGIC: &[u8; 8] = b"TFRAWSEL";
const DESCRIPTOR_MAGIC: &[u8; 8] = b"TFRAWDES";
const DIGEST_LEN: usize = 32;
const SELECTOR_LEN: usize = 8 + 8 + POINTER_LEN + DIGEST_LEN;
pub(super) const MAX_CHECKPOINT_BYTES: usize = 32 * 1024 * 1024;
const DESCRIPTOR_BODY_LEN: usize = 8 + 8 + 8 + 8 + POINTER_LEN + 8 + DIGEST_LEN;
const DESCRIPTOR_LEN: usize = DESCRIPTOR_BODY_LEN + DIGEST_LEN;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Pointer {
    offset: u64,
    digest: [u8; DIGEST_LEN],
}

impl Pointer {
    fn decode(bytes: &[u8]) -> Self {
        Self {
            offset: number(&bytes[..8]),
            digest: bytes[8..].try_into().unwrap(),
        }
    }

    fn write(self, bytes: &mut [u8]) {
        bytes[..8].copy_from_slice(&self.offset.to_le_bytes());
        bytes[8..].copy_from_slice(&self.digest);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Selector {
    generation: u64,
    tip: Pointer,
}

impl Selector {
    const GENESIS: Self = Self {
        generation: 1,
        tip: Pointer {
            offset: 0,
            digest: [0; DIGEST_LEN],
        },
    };

    fn first_copy_offset(self) -> u64 {
        SELECTOR + (self.generation % 2) * ALIGN
    }

    fn encode(self, id: BlockStoreIdentity) -> [u8; SELECTOR_LEN] {
        let mut bytes = [0; SELECTOR_LEN];
        bytes[..8].copy_from_slice(SELECTOR_MAGIC);
        bytes[8..16].copy_from_slice(&self.generation.to_le_bytes());
        self.tip.write(&mut bytes[16..56]);
        seal(id, &mut bytes);
        bytes
    }

    fn decode(bytes: &[u8; SELECTOR_LEN], id: BlockStoreIdentity) -> Option<Self> {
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

fn digest(id: BlockStoreIdentity, bytes: &[u8]) -> [u8; DIGEST_LEN] {
    let mut hash = blake3::Hasher::new();
    hash.update(&id.pool_guid);
    hash.update(&id.device_guid);
    hash.update(bytes);
    *hash.finalize().as_bytes()
}

fn seal(id: BlockStoreIdentity, bytes: &mut [u8]) {
    let (body, stored) = bytes.split_at_mut(bytes.len() - DIGEST_LEN);
    stored.copy_from_slice(&digest(id, body));
}

fn valid_digest(id: BlockStoreIdentity, bytes: &[u8]) -> bool {
    let (body, stored) = bytes.split_at(bytes.len() - DIGEST_LEN);
    stored == digest(id, body)
}

fn invalid(reason: &'static str) -> StoreError {
    StoreError::InvalidOptions { reason }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Active {
    id: BlockStoreIdentity,
    selection: Selector,
    pub start: u64,
    pub checkpoint_start: Option<u64>,
    repair_copy: Option<u64>,
}

impl Active {
    pub(super) fn initialize(file: &File, path: &Path, id: BlockStoreIdentity) -> Result<()> {
        for offset in [SELECTOR, SELECTOR + ALIGN] {
            file.write_all_at(&Selector::GENESIS.encode(id), offset)
                .map_err(|source| io_error("initialize raw span selector", path, source))?;
        }
        Ok(())
    }

    pub(super) fn recover(
        file: &File,
        path: &Path,
        id: BlockStoreIdentity,
        limit: u64,
    ) -> Result<(Self, Vec<Range<u64>>, Option<Checkpoint>)> {
        let mut copies = [None; 2];
        let mut read_error = None;
        for (i, offset) in [SELECTOR, SELECTOR + ALIGN].into_iter().enumerate() {
            let mut bytes = [0; SELECTOR_LEN];
            match file.read_exact_at(&mut bytes, offset) {
                Ok(()) => copies[i] = Selector::decode(&bytes, id),
                Err(source) => {
                    read_error.get_or_insert(source);
                }
            }
        }
        let (selection, predecessor) = match copies {
            [None, None] => {
                return Err(match read_error {
                    Some(source) => io_error("read raw span selector", path, source),
                    None => invalid("no valid raw span selector"),
                });
            }
            [Some(a), None] | [None, Some(a)] => (a, None),
            [Some(a), Some(b)] if a == b => (a, None),
            [Some(a), Some(b)] => {
                let (older, newer) = if a.generation < b.generation {
                    (a, b)
                } else {
                    (b, a)
                };
                if older.generation.checked_add(1) != Some(newer.generation) {
                    return Err(invalid("raw span selector generations disagree"));
                }
                (newer, Some(older))
            }
        };
        let mut active_start = DATA_START;
        let mut ranges = Vec::new();
        let mut tip = selection.tip;
        let mut generation = selection.generation;
        let mut checkpoint = None;
        let mut checkpoint_start = None;
        let mut newer_start = None;
        while generation > 1 {
            if tip.offset < DATA_START
                || tip.offset % ALIGN != 0
                || tip.offset.checked_add(ALIGN).is_none_or(|end| end > limit)
            {
                return Err(invalid("raw span descriptor leaves member geometry"));
            }
            let mut bytes = [0; DESCRIPTOR_LEN];
            file.read_exact_at(&mut bytes, tip.offset)
                .map_err(|source| io_error("read raw span descriptor", path, source))?;
            if &bytes[..8] != DESCRIPTOR_MAGIC
                || !valid_digest(id, &bytes)
                || bytes[DESCRIPTOR_BODY_LEN..] != tip.digest
                || number(&bytes[8..16]) != generation
            {
                return Err(invalid("invalid selected raw span descriptor"));
            }
            let start = number(&bytes[16..24]);
            let end = number(&bytes[24..32]);
            let previous = Pointer::decode(&bytes[32..72]);
            let checkpoint_len = number(&bytes[72..80]);
            let checkpoint_digest = &bytes[80..DESCRIPTOR_BODY_LEN];
            let Some((descriptor, next)) = successor(start, end, limit, checkpoint_len) else {
                return Err(invalid("raw span descriptor has invalid bounds"));
            };
            if descriptor != tip.offset {
                return Err(invalid("raw span descriptor is not after its records"));
            }
            if generation == selection.generation {
                if predecessor.is_some_and(|p| p.tip != previous) {
                    return Err(invalid(
                        "raw span selector predecessor disagrees with descriptor",
                    ));
                }
                active_start = next;
            }
            if newer_start.is_some_and(|newer| newer != next)
                || (generation == 2 && (previous != Pointer::default() || start != DATA_START))
                || (generation > 2 && previous.offset >= start)
            {
                return Err(invalid("raw span descriptors overlap or leave a gap"));
            }
            if checkpoint_len != 0 {
                let mut payload = vec![0; checkpoint_len as usize];
                file.read_exact_at(&mut payload, descriptor + ALIGN)
                    .map_err(|source| io_error("read selected raw checkpoint", path, source))?;
                if blake3::hash(&payload).as_bytes() != checkpoint_digest {
                    return Err(invalid("selected raw checkpoint digest differs"));
                }
                checkpoint_start = Some(next);
                checkpoint = Some(Checkpoint {
                    covered_end: end,
                    payload,
                });
                break;
            }
            if checkpoint_digest.iter().any(|byte| *byte != 0) {
                return Err(invalid("noncanonical raw span descriptor"));
            }
            newer_start = Some(start);
            ranges.push(start..end);
            tip = previous;
            generation -= 1;
        }
        if active_start > limit.saturating_sub(RECORD_HEADER_LEN_U64) {
            return Err(invalid("raw span selector leaves member geometry"));
        }
        ranges.reverse();
        Ok((
            Self {
                id,
                selection,
                start: active_start,
                checkpoint_start,
                repair_copy: copies
                    .iter()
                    .position(|copy| *copy != Some(selection))
                    .map(|index| SELECTOR + index as u64 * ALIGN),
            },
            ranges,
            checkpoint,
        ))
    }

    pub(super) fn identity(self) -> BlockStoreIdentity {
        self.id
    }

    pub(super) fn repair_if_needed(&mut self, file: &File, path: &Path) -> Result<()> {
        if let Some(offset) = self.repair_copy {
            write_selector(file, path, self.selection, self.id, offset)?;
            self.repair_copy = None;
        }
        Ok(())
    }

    pub(super) fn prepare(
        self,
        end: u64,
        limit: u64,
        payload: Vec<u8>,
    ) -> Result<Option<Transition>> {
        let Some((offset, start)) = successor(self.start, end, limit, payload.len() as u64) else {
            return Ok(None);
        };
        let generation = self
            .selection
            .generation
            .checked_add(1)
            .ok_or_else(|| invalid("raw span generation exhausted"))?;
        let mut bytes = [0; DESCRIPTOR_LEN];
        bytes[..8].copy_from_slice(DESCRIPTOR_MAGIC);
        bytes[8..16].copy_from_slice(&generation.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.start.to_le_bytes());
        bytes[24..32].copy_from_slice(&end.to_le_bytes());
        self.selection.tip.write(&mut bytes[32..72]);
        if !payload.is_empty() {
            bytes[72..80].copy_from_slice(&(payload.len() as u64).to_le_bytes());
            bytes[80..DESCRIPTOR_BODY_LEN].copy_from_slice(blake3::hash(&payload).as_bytes());
        }
        seal(self.id, &mut bytes);
        let tip = Pointer {
            offset,
            digest: bytes[DESCRIPTOR_BODY_LEN..].try_into().unwrap(),
        };
        Ok(Some(Transition {
            next: Self {
                id: self.id,
                selection: Selector { generation, tip },
                start,
                checkpoint_start: if payload.is_empty() {
                    self.checkpoint_start
                } else {
                    Some(start)
                },
                repair_copy: None,
            },
            payload,
            bytes,
        }))
    }
}

fn successor(start: u64, end: u64, limit: u64, checkpoint_len: u64) -> Option<(u64, u64)> {
    if start < DATA_START
        || checkpoint_len > MAX_CHECKPOINT_BYTES as u64
        || (end.checked_sub(start)? < TARGET && checkpoint_len == 0)
    {
        return None;
    }
    let descriptor = end
        .checked_add(RECORD_HEADER_LEN_U64)?
        .checked_next_multiple_of(ALIGN)?;
    let next = descriptor
        .checked_add(ALIGN)?
        .checked_add(checkpoint_len)?
        .checked_next_multiple_of(ALIGN)?;
    (next.checked_add(ALIGN)? <= limit).then_some((descriptor, next))
}

pub(super) struct Checkpoint {
    pub covered_end: u64,
    pub payload: Vec<u8>,
}

pub(super) struct Transition {
    pub next: Active,
    bytes: [u8; DESCRIPTOR_LEN],
    payload: Vec<u8>,
}

impl Transition {
    pub(super) fn checkpoint_bytes(&self) -> u64 {
        self.payload.len() as u64
    }

    pub(super) fn stage(&self, file: &File, path: &Path) -> Result<()> {
        if !self.payload.is_empty() {
            file.write_all_at(&self.payload, self.next.selection.tip.offset + ALIGN)
                .map_err(|source| io_error("write raw checkpoint", path, source))?;
        }
        file.write_all_at(&[0; RECORD_HEADER_LEN_U64 as usize], self.next.start)
            .map_err(|source| io_error("initialize raw span successor", path, source))?;
        file.write_all_at(&self.bytes, self.next.selection.tip.offset)
            .map_err(|source| io_error("write raw span descriptor", path, source))
    }

    pub(super) fn publish(self, file: &File, path: &Path) -> Result<Active> {
        if !self.payload.is_empty() {
            let mut observed = vec![0; self.payload.len()];
            file.read_exact_at(&mut observed, self.next.selection.tip.offset + ALIGN)
                .map_err(|source| io_error("verify raw checkpoint", path, source))?;
            if observed != self.payload {
                return Err(invalid("raw checkpoint changed after sync"));
            }
        }
        let mut successor = [0; RECORD_HEADER_LEN_U64 as usize];
        file.read_exact_at(&mut successor, self.next.start)
            .map_err(|source| io_error("verify raw span successor", path, source))?;
        if successor.iter().any(|byte| *byte != 0) {
            return Err(invalid("raw span successor was not empty after sync"));
        }
        let mut observed = [0; DESCRIPTOR_LEN];
        file.read_exact_at(&mut observed, self.next.selection.tip.offset)
            .map_err(|source| io_error("verify raw span descriptor", path, source))?;
        if observed != self.bytes {
            return Err(invalid(
                "raw span descriptor failed verification after sync",
            ));
        }
        let first = self.next.selection.first_copy_offset();
        let second = SELECTOR + ((first - SELECTOR) ^ ALIGN);
        // Do not admit successor appends until both copies name it. A torn
        // first copy can leave the old choice, but once successor writes can
        // be acknowledged, losing one sector cannot select the predecessor.
        for offset in [first, second] {
            write_selector(file, path, self.next.selection, self.next.id, offset)?;
        }
        Ok(self.next)
    }
}

fn write_selector(
    file: &File,
    path: &Path,
    selection: Selector,
    id: BlockStoreIdentity,
    offset: u64,
) -> Result<()> {
    let bytes = selection.encode(id);
    file.write_all_at(&bytes, offset)
        .and_then(|()| file.sync_data())
        .map_err(|source| io_error("publish raw span selector", path, source))?;
    let mut observed = [0; SELECTOR_LEN];
    file.read_exact_at(&mut observed, offset)
        .map_err(|source| io_error("verify raw span selector", path, source))?;
    if observed != bytes {
        return Err(invalid("raw span selector failed verification after sync"));
    }
    Ok(())
}
