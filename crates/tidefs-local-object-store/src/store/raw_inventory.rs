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
        let header = HEADER.checked_add(omissions.len().checked_mul(OMISSION_ENTRY)?)?;
        history
            .values()
            .try_fold(header, |bytes, records| {
                bytes.checked_add(records.len().checked_mul(self.row_bytes())?)
            })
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
    let Some(capacity) = layout.encoded_len(history, omissions) else {
        return Ok(None);
    };
    let canonical_receipt = crate::pool::canonical_root_receipt_key();
    if index.iter().any(|(key, current)| {
        retired.contains(&current.sequence)
            || if *key == canonical_receipt {
                // The independent selector, not this inventory, owns which
                // birth is live. A later unselected append may be present.
                !history
                    .get(key)
                    .is_some_and(|records| records.contains(current))
            } else {
                history.get(key).and_then(|records| records.last()) != Some(current)
            }
    }) {
        return Err(invalid("raw checkpoint index differs from its put history"));
    }
    let mut bytes = Vec::with_capacity(capacity);
    bytes.extend_from_slice(&layout.header(next_sequence, omissions.len() as u64));
    for (key, digest) in omissions {
        if history.contains_key(key)
            || history.contains_key(&crate::pool::placement_receipt_object_key(*key))
        {
            return Err(invalid("raw checkpoint omission still has a physical slot"));
        }
        bytes.extend_from_slice(key.as_bytes());
        bytes.extend_from_slice(digest);
    }
    for (key, records) in history {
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
                } else if *key != canonical_receipt && index.get(key) == Some(record) {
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
    debug_assert_eq!(bytes.len(), capacity);
    Ok(Some(bytes))
}

type Decoded = (
    StoreIndex,
    StoreHistory,
    BTreeSet<u64>,
    u64,
    RawMirrorOmissions,
);

pub(super) fn decode(mut checkpoint: raw_span::Checkpoint) -> Result<Decoded> {
    if checkpoint.hold.is_some() {
        checkpoint.payload.truncate(checkpoint.payload.len() - HOLD_BYTES);
        checkpoint.payload[HEADER - 1] &= !HOLD_FLAG;
    }
    let inventory = Inventory::decode(&checkpoint.payload).map_err(invalid)?;
    decode_checked(&checkpoint, inventory, |_, _| {})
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
#[allow(dead_code)] // Not yet called by guarded startup.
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
    if checkpoint.hold.is_some() || payload.len() > raw_span::MAX_CHECKPOINT_BYTES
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
