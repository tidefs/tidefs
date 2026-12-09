// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Exact member index and recovery history at one sealed append boundary.
//! Its retained ranges must be disjoint from the selected append window.

use super::{
    raw_span, IntegrityDigest64, LocalObjectStore, ObjectLocation, Result, StoreError,
    StoreHistory, StoreIndex, RECORD_HEADER_LEN_U64,
};
use crate::ObjectKey;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

const HEADER: usize = 8;
const ENTRY: usize = 65;
const BODY_ARENA: u8 = 3;

pub(super) fn encode(
    index: &StoreIndex,
    history: &StoreHistory,
    retired: &BTreeSet<u64>,
    next_sequence: u64,
    body_arena: Option<&Range<u64>>,
) -> Result<Option<Vec<u8>>> {
    let capacity = history.values().try_fold(HEADER + usize::from(body_arena.is_some()) * ENTRY, |bytes, records| {
        bytes.checked_add(records.len().checked_mul(ENTRY)?)
    });
    let Some(capacity) = capacity.filter(|size| *size <= raw_span::MAX_CHECKPOINT_BYTES) else {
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
    if let Some(arena) = body_arena {
        let mut row = [0; ENTRY];
        row[32..40].copy_from_slice(&arena.start.to_le_bytes());
        row[40..48].copy_from_slice(&arena.end.to_le_bytes());
        row[64] = BODY_ARENA;
        bytes.extend_from_slice(&row);
    }
    for (key, records) in history {
        for record in records {
            bytes.extend_from_slice(key.as_bytes());
            bytes.extend_from_slice(&record.record_offset.to_le_bytes());
            bytes.extend_from_slice(&record.payload_len.to_le_bytes());
            bytes.extend_from_slice(&record.sequence.to_le_bytes());
            bytes.extend_from_slice(&record.payload_checksum.get().to_le_bytes());
            bytes.push(if retired.contains(&record.sequence) {
                2
            } else {
                u8::from(*key != canonical_receipt && index.get(key) == Some(record))
            });
        }
    }
    Ok(Some(bytes))
}

pub(super) fn decode(
    checkpoint: raw_span::Checkpoint,
) -> Result<(StoreIndex, StoreHistory, BTreeSet<u64>, u64, Option<Range<u64>>)> {
    let Some((header, entries)) = checkpoint.payload.split_at_checked(HEADER) else {
        return Err(invalid("truncated raw checkpoint header"));
    };
    let next_sequence = read_u64(header);
    if entries.len() % ENTRY != 0 || next_sequence == 0 {
        return Err(invalid("invalid raw checkpoint size or sequence"));
    }
    let mut index = BTreeMap::new();
    let mut history: StoreHistory = BTreeMap::new();
    let mut ranges = Vec::with_capacity(entries.len() / ENTRY);
    let mut sequences = BTreeSet::new();
    let mut previous = None;
    let mut retired = BTreeSet::new();
    let canonical_receipt = crate::pool::canonical_root_receipt_key();
    let mut body_arena = None;
    for (i, entry) in entries.chunks_exact(ENTRY).enumerate() {
        let key = ObjectKey::from_bytes32(entry[..32].try_into().unwrap());
        let record_offset = read_u64(&entry[32..40]);
        let payload_len = read_u64(&entry[40..48]);
        let sequence = read_u64(&entry[48..56]);
        let checksum = read_u64(&entry[56..64]);
        let kind = entry[64];
        if kind == BODY_ARENA {
            let end = payload_len; // This row stores the exclusive end, not a payload length.
            if i != 0 || key.as_bytes() != &[0; 32] || sequence != 0 || checksum != 0
                || record_offset < raw_span::DATA_START || record_offset >= end
                || record_offset % raw_span::ALIGN != 0 || end % raw_span::ALIGN != 0
                || end > checkpoint.device_end
                || [&checkpoint.metadata, &checkpoint.window].into_iter()
                    .any(|range| record_offset < range.end && range.start < end)
            {
                return Err(invalid("invalid selected raw body arena"));
            }
            ranges.push((record_offset, end));
            body_arena = Some(record_offset..end);
            continue;
        }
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
    Ok((index, history, retired, next_sequence, body_arena))
}

fn read_u64(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().unwrap())
}

fn invalid(reason: &'static str) -> StoreError {
    StoreError::InvalidOptions { reason }
}
