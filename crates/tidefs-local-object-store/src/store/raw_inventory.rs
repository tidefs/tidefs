// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Exact member index and recovery history at one sealed append boundary.
//! Its retained ranges must be disjoint from the selected append window.

use super::{
    raw_span, IntegrityDigest64, LocalObjectStore, ObjectLocation, Result, StoreError,
    RawMirrorOmissions, StoreHistory, StoreIndex, RECORD_HEADER_LEN_U64,
};
use crate::ObjectKey;
use std::collections::{BTreeMap, BTreeSet};

const HEADER: usize = 17;
const OMISSION_ENTRY: usize = 64;
const KEY_BYTES: usize = 32;
const BIRTH_BYTES: usize = 8;
const CHECKSUM_BYTES: usize = 8;

// A relocated record still fits the same width, even when a birth advances.
#[derive(Clone, Copy)]
pub(super) struct Layout {
    address_bytes: usize,
}

impl Layout {
    pub(super) fn for_member(device_end: u64) -> Self {
        let address_bytes = ((u64::BITS - device_end.leading_zeros()) as usize)
            .div_ceil(8)
            .max(1);
        Self { address_bytes }
    }

    const fn row_bytes(self) -> usize {
        KEY_BYTES + 2 * self.address_bytes + BIRTH_BYTES + CHECKSUM_BYTES + 1
    }

    pub(super) fn encoded_len(
        self,
        history: &StoreHistory,
        omissions: &RawMirrorOmissions,
    ) -> Option<usize> {
        let header = HEADER.checked_add(omissions.len().checked_mul(OMISSION_ENTRY)?)?;
        history.values().try_fold(header, |bytes, records| {
            bytes.checked_add(records.len().checked_mul(self.row_bytes())?)
        }).filter(|&size| size <= raw_span::MAX_CHECKPOINT_BYTES)
    }

    fn write_address(self, out: &mut Vec<u8>, value: u64) -> Result<()> {
        let value = value.to_le_bytes();
        let (encoded, rest) = value.split_at(self.address_bytes);
        if rest.iter().any(|&byte| byte != 0) {
            return Err(invalid("raw checkpoint address exceeds inventory width"));
        }
        out.extend_from_slice(encoded);
        Ok(())
    }

    fn read_address(self, encoded: &[u8]) -> u64 {
        let mut value = [0; 8];
        value[..self.address_bytes].copy_from_slice(encoded);
        u64::from_le_bytes(value)
    }
}

pub(super) fn encode(
    layout: Layout,
    index: &StoreIndex,
    history: &StoreHistory,
    retired: &BTreeSet<u64>,
    next_sequence: u64,
    omissions: &RawMirrorOmissions,
) -> Result<Option<Vec<u8>>> {
    let Some(capacity) = layout.encoded_len(history, omissions) else {
        return Ok(None);
    };
    let canonical_receipt = crate::pool::canonical_root_receipt_key();
    if index.iter().any(|(key, current)| {
        retired.contains(&current.sequence)
            || if *key == canonical_receipt {
                // The independent selector, not this inventory, owns which
                // birth is live. A later unselected append may be present.
                !history.get(key).is_some_and(|records| records.contains(current))
            } else {
                history.get(key).and_then(|records| records.last()) != Some(current)
            }
    }) {
        return Err(invalid("raw checkpoint index differs from its put history"));
    }
    let mut bytes = Vec::with_capacity(capacity);
    bytes.extend_from_slice(&next_sequence.to_le_bytes());
    bytes.extend_from_slice(&(omissions.len() as u64).to_le_bytes());
    bytes.push(layout.address_bytes as u8);
    for (key, digest) in omissions {
        if history.contains_key(key) || history.contains_key(&crate::pool::placement_receipt_object_key(*key)) {
            return Err(invalid("raw checkpoint omission still has a physical slot"));
        }
        bytes.extend_from_slice(key.as_bytes());
        bytes.extend_from_slice(digest);
    }
    for (key, records) in history {
        for record in records {
            bytes.extend_from_slice(key.as_bytes());
            layout.write_address(&mut bytes, record.record_offset)?;
            layout.write_address(&mut bytes, record.payload_len)?;
            bytes.extend_from_slice(&record.sequence.to_le_bytes());
            bytes.extend_from_slice(&record.payload_checksum.get().to_le_bytes());
            bytes.push(if retired.contains(&record.sequence) {
                2
            } else {
                u8::from(*key != canonical_receipt && index.get(key) == Some(record))
            });
        }
    }
    debug_assert_eq!(bytes.len(), capacity);
    Ok(Some(bytes))
}

pub(super) fn decode(
    checkpoint: raw_span::Checkpoint,
) -> Result<(StoreIndex, StoreHistory, BTreeSet<u64>, u64, RawMirrorOmissions)> {
    let Some((header, entries)) = checkpoint.payload.split_at_checked(HEADER) else {
        return Err(invalid("truncated raw checkpoint header"));
    };
    let next_sequence = read_u64(&header[..8]);
    let address_bytes = usize::from(header[16]);
    if !(1..=8).contains(&address_bytes) {
        return Err(invalid("invalid raw checkpoint address width"));
    }
    let layout = Layout { address_bytes };
    let row_bytes = layout.row_bytes();
    let omission_bytes = usize::try_from(read_u64(&header[8..16])).ok()
        .and_then(|count| count.checked_mul(OMISSION_ENTRY))
        .ok_or_else(|| invalid("raw checkpoint omission count overflows"))?;
    let (omissions, entries) = entries.split_at_checked(omission_bytes)
        .ok_or_else(|| invalid("truncated raw checkpoint omissions"))?;
    let mut omitted = RawMirrorOmissions::new();
    for entry in omissions.chunks_exact(OMISSION_ENTRY) {
        let key = ObjectKey::from_bytes32(entry[..32].try_into().unwrap());
        if omitted.last_key_value().is_some_and(|(last, _)| *last >= key)
            || key == crate::pool::Pool::canonical_root_key()
            || crate::is_pool_placement_scan_internal_key(key)
            || super::is_pool_pending_deletion_key(key)
        {
            return Err(invalid("invalid raw checkpoint omission key"));
        }
        omitted.insert(key, entry[32..].try_into().unwrap());
    }
    if entries.len() % row_bytes != 0 || next_sequence == 0 {
        return Err(invalid("invalid raw checkpoint size or sequence"));
    }
    let mut index = BTreeMap::new();
    let mut history: StoreHistory = BTreeMap::new();
    let mut ranges = Vec::with_capacity(entries.len() / row_bytes);
    let mut sequences = BTreeSet::new();
    let mut previous = None;
    let mut retired = BTreeSet::new();
    let canonical_receipt = crate::pool::canonical_root_receipt_key();
    for entry in entries.chunks_exact(row_bytes) {
        let (key, entry) = entry.split_at(KEY_BYTES);
        let key = ObjectKey::from_bytes32(key.try_into().unwrap());
        let (offset, entry) = entry.split_at(address_bytes);
        let (length, entry) = entry.split_at(address_bytes);
        let (birth, entry) = entry.split_at(BIRTH_BYTES);
        let (checksum, kind) = entry.split_at(CHECKSUM_BYTES);
        let record_offset = layout.read_address(offset);
        let payload_len = layout.read_address(length);
        let sequence = read_u64(birth);
        let checksum = read_u64(checksum);
        let kind = kind[0];
        let end = record_offset
            .checked_add(LocalObjectStore::checked_record_total_len_u64(payload_len))
            .ok_or_else(|| invalid("raw checkpoint record address overflows"))?;
        if record_offset < raw_span::DATA_START
            || end > checkpoint.device_end
            || [&checkpoint.metadata, &checkpoint.window]
                .into_iter()
                .any(|range| record_offset < range.end && range.start < end)
            || sequence == 0
            || sequence >= next_sequence
            || !sequences.insert(sequence)
            || previous.is_some_and(|prior| prior >= (key, sequence))
            || index.contains_key(&key)
            || kind > 2
            || (key == canonical_receipt && kind == 1)
        {
            return Err(invalid("invalid raw checkpoint record"));
        }
        previous = Some((key, sequence));
        ranges.push((record_offset, end));
        let record = ObjectLocation {
            key,
            segment_id: 0,
            record_offset,
            payload_offset: record_offset + RECORD_HEADER_LEN_U64,
            payload_len,
            sequence,
            payload_checksum: IntegrityDigest64(checksum),
        };
        history.entry(key).or_default().push(record);
        if kind == 1 {
            index.insert(key, record);
        } else if kind == 2 {
            retired.insert(sequence);
        }
    }
    ranges.sort_unstable();
    if ranges.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err(invalid("overlapping raw checkpoint record ranges"));
    }
    if omitted.keys().any(|key| history.contains_key(key)
        || history.contains_key(&crate::pool::placement_receipt_object_key(*key))) {
        return Err(invalid("raw checkpoint omission still has a physical slot"));
    }
    Ok((index, history, retired, next_sequence, omitted))
}

fn read_u64(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().unwrap())
}

fn invalid(reason: &'static str) -> StoreError {
    StoreError::InvalidOptions { reason }
}
