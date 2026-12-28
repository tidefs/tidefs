// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Exact member index and recovery history at one sealed append boundary.
//! Its retained ranges must be disjoint from the selected append window.

use super::{
    raw_span, raw_span_wire, BlockStoreIdentity, IntegrityDigest64, ObjectLocation,
    RawMirrorOmissions, Result, StoreError, StoreHistory, StoreIndex, RECORD_HEADER_LEN_U64,
};
use crate::ObjectKey;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

pub(super) use super::raw_inventory_wire::Layout;
use super::raw_inventory_wire::{Inventory, Kind, Row, HEADER, OMISSION_ENTRY};

// Old readers, including the native writer, refuse the marked address
// width. Keep the fixture extension in the descriptor-authenticated image.
const HOLD_FLAG: u8 = 0x80;
pub(super) const HOLD_BYTES: usize = 16;

pub(super) fn append_hold(payload: &mut Vec<u8>, hold: Range<u64>) -> Result<()> {
    if payload.len() > raw_span::MAX_CHECKPOINT_BYTES - HOLD_BYTES
        || !payload.get(HEADER - 1).is_some_and(|width| (1..=8).contains(width))
    {
        return Err(invalid("raw checkpoint cannot encode its held workspace"));
    }
    payload[HEADER - 1] |= HOLD_FLAG;
    payload.extend_from_slice(&hold.start.to_le_bytes());
    payload.extend_from_slice(&hold.end.to_le_bytes());
    Ok(())
}

pub(super) fn decode_hold(payload: &[u8], metadata: Range<u64>, window: Range<u64>, limit: u64) -> Result<Option<(u64, u64)>> {
    if payload.get(HEADER - 1).is_none_or(|&byte| byte & HOLD_FLAG == 0) {
        return Ok(None);
    }
    let tail = payload.get(HEADER..).and_then(|bytes| bytes.last_chunk::<HOLD_BYTES>())
        .ok_or_else(|| invalid("truncated raw checkpoint held workspace"))?;
    let start = u64::from_le_bytes(tail[..8].try_into().unwrap());
    let end = u64::from_le_bytes(tail[8..].try_into().unwrap());
    if !super::raw_span_wire::valid_window(start, end, limit)
        || (start < window.end && window.start < end)
        || (start < metadata.end && metadata.start < end)
    {
        return Err(invalid("invalid raw checkpoint held workspace"));
    }
    Ok(Some((start, end)))
}

impl Layout {
    pub(super) fn encoded_len(
        self,
        history: &StoreHistory,
        omissions: &RawMirrorOmissions,
    ) -> Option<usize> {
        let count = history.values().try_fold(0usize, |n, rows| n.checked_add(rows.len()))?;
        self.encoded_len_for_records(count, omissions.len())
    }

    pub(super) fn encoded_len_for_records(self, records: usize, omissions: usize) -> Option<usize> {
        HEADER.checked_add(omissions.checked_mul(OMISSION_ENTRY)?)?
            .checked_add(records.checked_mul(self.row_bytes())?)
            .filter(|&size| size <= raw_span::MAX_CHECKPOINT_BYTES)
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
    let Some(capacity) = layout.encoded_len(history, omissions) else { return Ok(None); };
    encode_at(layout, index, history, &super::raw_projection::Edit::default(), retired,
        next_sequence, omissions, capacity).map(Some)
}

pub(super) fn encode_change(
    layout: Layout, index: &StoreIndex, history: &StoreHistory, edits: &super::raw_projection::Edit,
    retired: &BTreeSet<u64>, next_sequence: u64, omissions: &RawMirrorOmissions,
) -> Result<Option<Vec<u8>>> {
    let Some(capacity) = layout.encoded_len_for_records(edits.count, omissions.len()) else { return Ok(None); };
    encode_at(layout, index, history, edits, retired, next_sequence, omissions, capacity).map(Some)
}

fn encode_at(
    layout: Layout, index: &StoreIndex, history: &StoreHistory, edits: &super::raw_projection::Edit,
    retired: &BTreeSet<u64>, next_sequence: u64, omissions: &RawMirrorOmissions, capacity: usize,
) -> Result<Vec<u8>> {
    let canonical_receipt = crate::pool::canonical_root_receipt_key();
    if index.iter().any(|(key, previous)| {
        let Some(current) = edits.live(key, *previous) else { return false; };
        let Some(rows) = history.get(key) else { return true; };
        let records = edits.records(key, rows);
        retired.contains(&current.sequence)
            || if *key == canonical_receipt {
                // The independent selector, not this inventory, owns which
                // birth is live. A later unselected append may be present.
                !records.contains(&current)
            } else { records.last() != Some(&current) }
    }) {
        return Err(invalid("raw checkpoint index differs from its put history"));
    }
    let mut bytes = Vec::with_capacity(capacity);
    bytes.extend_from_slice(&layout.header(next_sequence, omissions.len() as u64));
    for (key, digest) in omissions {
        if edits.contains(history, key)
            || edits.contains(history, &crate::pool::placement_receipt_object_key(*key))
        {
            return Err(invalid("raw checkpoint omission still has a physical slot"));
        }
        bytes.extend_from_slice(key.as_bytes());
        bytes.extend_from_slice(digest);
    }
    for (key, records) in edits.entries(history) {
        let current = index.get(key).and_then(|row| edits.live(key, *row));
        for record in records {
            let row = Row {
                key: *key.as_bytes(),
                sequence: record.sequence,
                start: record.record_offset,
                end: 0, // Implied by the stored length, not serialized.
                len: record.payload_len,
                checksum: record.payload_checksum.get(),
                kind: if retired.contains(&record.sequence) {
                    Kind::Retired
                } else if *key != canonical_receipt && current.as_ref() == Some(record) {
                    Kind::Current
                } else {
                    Kind::Historical
                },
            };
            let at = bytes.len();
            bytes.resize(at + layout.row_bytes(), 0);
            layout.encode_row(&row, &mut bytes[at..])
                .ok_or_else(|| invalid("raw checkpoint address exceeds inventory width"))?;
        }
    }
    if bytes.len() != capacity { return Err(invalid("raw inventory changed during encoding")); }
    Ok(bytes)
}

#[cfg(target_os = "linux")]
pub(super) fn encode_delta(layout: Layout, ceiling: u64, rows: &StoreIndex) -> Result<Vec<u8>> {
    if rows.is_empty() || rows.len() > super::raw_span_wire::MAX_DELTA_ROWS {
        return Err(invalid("raw inventory delta exceeds its grant"));
    }
    let mut bytes = vec![0; HEADER + rows.len() * layout.row_bytes()];
    bytes[..HEADER].copy_from_slice(&layout.header(ceiling, 0));
    for (record, dest) in rows.values().zip(bytes[HEADER..].chunks_exact_mut(layout.row_bytes())) {
        let row = Row {
            key: record.key.as_bytes32(), sequence: record.sequence, start: record.record_offset,
            end: 0, len: record.payload_len, checksum: record.payload_checksum.get(), kind: Kind::Current,
        };
        if record.sequence == 0 || record.sequence >= ceiling || layout.encode_row(&row, dest).is_none() {
            return Err(invalid("raw inventory delta is outside its funded birth or address range"));
        }
    }
    Ok(bytes)
}

type Decoded = (
    StoreIndex,
    StoreHistory,
    BTreeSet<u64>,
    u64,
    RawMirrorOmissions,
);

pub(super) fn decode(
    mut checkpoint: raw_span::Checkpoint, mut verify_delta: impl FnMut(ObjectLocation) -> Result<()>,
) -> Result<Decoded> {
    if checkpoint.hold.is_some() {
        checkpoint.payload.truncate(checkpoint.payload.len() - HOLD_BYTES);
        checkpoint.payload[HEADER - 1] &= !HOLD_FLAG;
    }
    let inventory = Inventory::decode(&checkpoint.payload).map_err(invalid)?;
    let mut decoded = decode_checked(&checkpoint, inventory, |_, _| {})?;
    if checkpoint.deltas.is_empty() {
        return Ok(decoded);
    }
    let (index, history, _, next, omissions) = &mut decoded;
    for delta in &checkpoint.deltas {
        if delta.ceiling > *next {
            return Err(invalid("detached inventory exceeds the base birth ceiling"));
        }
        for &row in delta.rows.iter().flatten() {
            let key = ObjectKey::from_bytes32(row.key);
            // The common wire decoder has already checked each name
            // family. Only the combined history can detect a repeated key.
            if history.contains_key(&key) {
                return Err(invalid("detached inventory repeats a selected name"));
            }
            let loc = ObjectLocation {
                key, segment_id: 0, record_offset: row.start, payload_offset: row.start + RECORD_HEADER_LEN_U64,
                payload_len: row.len, sequence: row.sequence, payload_checksum: IntegrityDigest64(row.checksum),
            };
            verify_delta(loc)?;
            history.insert(key, vec![loc]);
            index.insert(key, loc);
        }
    }
    if omissions.keys().any(|key| history.contains_key(key)
        || history.contains_key(&crate::pool::placement_receipt_object_key(*key))) {
        return Err(invalid("detached inventory conflicts with a mirror omission"));
    }
    Ok(decoded)
}

fn decode_checked(
    checkpoint: &raw_span::Checkpoint,
    inventory: Inventory<'_>,
    mut observe_row: impl FnMut(Row, &[u8]),
) -> Result<Decoded> {
    let mut omitted = RawMirrorOmissions::new();
    for entry in inventory.omissions.chunks_exact(OMISSION_ENTRY) {
        let key = ObjectKey::from_bytes32(entry[..32].try_into().unwrap());
        if omitted
            .last_key_value()
            .is_some_and(|(last, _)| *last >= key)
            || key == crate::pool::Pool::canonical_root_key()
            || crate::is_pool_placement_scan_internal_key(key)
            || super::is_pool_pending_deletion_key(key)
        {
            return Err(invalid("invalid raw checkpoint omission key"));
        }
        omitted.insert(key, entry[32..].try_into().unwrap());
    }
    let mut index = BTreeMap::new();
    let mut history: StoreHistory = BTreeMap::new();
    let mut ranges = Vec::with_capacity(inventory.len());
    let mut sequences = BTreeSet::new();
    let mut retired = BTreeSet::new();
    let canonical_receipt = crate::pool::canonical_root_receipt_key();
    for row in inventory.encoded_rows(
        checkpoint.device_end,
        checkpoint.metadata.clone(),
        checkpoint.window.clone(),
        *canonical_receipt.as_bytes(),
        crate::record_wire::record_overhead_for_format(crate::RECORD_FORMAT_VERSION),
    ) {
        let (row, encoded) = row.map_err(invalid)?;
        if checkpoint.hold.as_ref().is_some_and(|hold| row.start < hold.end && hold.start < row.end) {
            return Err(invalid("raw checkpoint record overlaps its held workspace"));
        }
        let i = checkpoint.deltas.partition_point(|delta| delta.occupied.end <= row.start);
        if checkpoint.deltas.get(i).is_some_and(|delta| delta.occupied.start < row.end) {
            return Err(invalid("raw checkpoint record overlaps a detached grant"));
        }
        if !sequences.insert(row.sequence) {
            return Err(invalid("invalid raw checkpoint record"));
        }
        observe_row(row, encoded);
        ranges.push((row.start, row.end));
        let key = ObjectKey::from_bytes32(row.key);
        let record = ObjectLocation {
            key,
            segment_id: 0,
            record_offset: row.start,
            payload_offset: row.start + RECORD_HEADER_LEN_U64,
            payload_len: row.len,
            sequence: row.sequence,
            payload_checksum: IntegrityDigest64(row.checksum),
        };
        history.entry(key).or_default().push(record);
        match row.kind {
            Kind::Current => {
                index.insert(key, record);
            }
            Kind::Retired => {
                retired.insert(row.sequence);
            }
            Kind::Historical => {}
        }
    }
    for delta in &checkpoint.deltas {
        for row in delta.rows.iter().flatten() {
            if !sequences.insert(row.sequence) {
                return Err(invalid("detached inventory repeats a physical birth"));
            }
        }
    }
    ranges.sort_unstable();
    if ranges.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err(invalid("overlapping raw checkpoint record ranges"));
    }
    if omitted.keys().any(|key| {
        history.contains_key(key)
            || history.contains_key(&crate::pool::placement_receipt_object_key(*key))
    }) {
        return Err(invalid("raw checkpoint omission still has a physical slot"));
    }
    Ok((index, history, retired, inventory.next, omitted))
}

/// Decode the planned or sealed inventory and compute its projection together.
/// This does not verify its selection, image seal, or self frames.
pub(super) fn ingest_reclaim_projection(
    checkpoint: &raw_span::Checkpoint,
    id: BlockStoreIdentity,
    root_birth: u64,
    receipt_birth: u64,
) -> Result<(Decoded, [u8; 32])> {
    let limit = checkpoint.device_end;
    let metadata = &checkpoint.metadata;
    let window = &checkpoint.window;
    let payload = &checkpoint.payload;
    if checkpoint.hold.is_some() || !checkpoint.deltas.is_empty() || payload.len() > raw_span::MAX_CHECKPOINT_BYTES
        || payload.get(HEADER - 1).copied() != Some(Layout::for_member(limit).address_bytes as u8)
        || !raw_span_wire::valid_window(metadata.start, metadata.end, limit)
        || !raw_span_wire::valid_window(window.start, window.end, limit)
        || (metadata.start < window.end && window.start < metadata.end)
        || raw_span_wire::inventory_end(metadata.start, payload.len() as u64) != Some(metadata.end)
        || root_birth == 0 || root_birth.checked_add(1) != Some(receipt_birth)
    {
        return Err(invalid("invalid ingest reclaim projection geometry or births"));
    }
    let inventory = Inventory::decode(payload).map_err(invalid)?;
    let mut digest = blake3::Hasher::new_derive_key("tidefs:raw-member:ingest-reclaim-projection");
    digest.update(&id.pool_guid);
    digest.update(&id.device_guid);
    for number in [limit, metadata.start, metadata.end, window.start, window.end, inventory.len() as u64] {
        digest.update(&number.to_le_bytes());
    }
    digest.update(&payload[..HEADER]);
    digest.update(inventory.omissions);
    let root = *crate::pool::Pool::canonical_root_key().as_bytes();
    let receipt = *crate::pool::canonical_root_receipt_key().as_bytes();
    let mut seen = [false; 2];
    let decoded = decode_checked(checkpoint, inventory, |row, encoded| {
        if (row.key, row.sequence) == (root, root_birth) && row.kind == Kind::Current {
            seen[0] = true;
        } else if (row.key, row.sequence) == (receipt, receipt_birth) && row.kind == Kind::Historical {
            seen[1] = true;
        } else {
            digest.update(encoded);
            return;
        }
        // The last nine bytes are the checksum and kind. Preserve kind.
        digest.update(&encoded[..encoded.len() - 9]);
        digest.update(&[0; 8]);
        digest.update(&encoded[encoded.len() - 1..]);
    })?;
    if seen != [true; 2] {
        return Err(invalid("ingest reclaim projection requires the assigned pair"));
    }
    Ok((decoded, *digest.finalize().as_bytes()))
}

fn invalid(reason: &'static str) -> StoreError {
    StoreError::InvalidOptions { reason }
}

#[cfg(test)]
mod detached_names_tests {
    use super::super::{
        committed_root_key, is_public_scan_internal_key, is_stats_internal_key,
        persistent_reclaim_metadata_keys, COMPACTION_TARGET_KEY_PREFIX,
        DEAD_OBJECT_RECLAIM_ENTRY_KEY_PREFIX, POOL_PENDING_DELETION_KEY_PREFIX,
    };
    use crate::ObjectKey;

    #[test]
    fn detached_policy_matches_the_store_authority_names() {
        let root = crate::pool::Pool::canonical_root_key();
        let receipt = crate::pool::canonical_root_receipt_key();
        let data = ObjectKey::from_name(b"ordinary detached body");
        let mut keys = vec![root, receipt, data, crate::pool::placement_receipt_object_key(data),
            committed_root_key(), ObjectKey::from_bytes32(crate::pool_keys_wire::REBAKE_ATTEMPT_KEY)];
        keys.extend(persistent_reclaim_metadata_keys().iter().copied());
        for prefix in [crate::POOL_PLACEMENT_SHARD_KEY_PREFIX, crate::POOL_PLACEMENT_RECEIPT_KEY_PREFIX,
            crate::POOL_RECEIPT_GENERATION_HIGH_WATER_KEY_PREFIX, POOL_PENDING_DELETION_KEY_PREFIX,
            COMPACTION_TARGET_KEY_PREFIX, DEAD_OBJECT_RECLAIM_ENTRY_KEY_PREFIX]
        {
            let mut bytes = [0x69; 32];
            bytes[..8].copy_from_slice(&prefix);
            keys.push(ObjectKey::from_bytes32(bytes));
        }
        for key in keys {
            let prior = key != root && key != receipt && (crate::is_pool_placement_receipt_key(key)
                || (!is_public_scan_internal_key(key) && !is_stats_internal_key(key)));
            assert_eq!(super::super::raw_body::allowed_key(key), prior, "{key:?}");
        }
    }
}
