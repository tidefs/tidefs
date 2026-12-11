// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Exact member index and recovery history at one sealed append boundary.
//! Its retained ranges must be disjoint from the selected append window.

use super::{
    raw_span, IntegrityDigest64, ObjectLocation, RawMirrorOmissions, Result, StoreError,
    StoreHistory, StoreIndex, RECORD_HEADER_LEN_U64,
};
use crate::ObjectKey;
use std::collections::{BTreeMap, BTreeSet};

pub(super) use super::raw_inventory_wire::Layout;
use super::raw_inventory_wire::{Inventory, Kind, HEADER, OMISSION_ENTRY};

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

    fn write_address(self, out: &mut Vec<u8>, value: u64) -> Result<()> {
        let value = value.to_le_bytes();
        let (encoded, rest) = value.split_at(self.address_bytes);
        if rest.iter().any(|&byte| byte != 0) {
            return Err(invalid("raw checkpoint address exceeds inventory width"));
        }
        out.extend_from_slice(encoded);
        Ok(())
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
    bytes.extend_from_slice(&next_sequence.to_le_bytes());
    bytes.extend_from_slice(&(omissions.len() as u64).to_le_bytes());
    bytes.push(layout.address_bytes as u8);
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
) -> Result<(
    StoreIndex,
    StoreHistory,
    BTreeSet<u64>,
    u64,
    RawMirrorOmissions,
)> {
    let inventory = Inventory::decode(&checkpoint.payload).map_err(invalid)?;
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
    for row in inventory.rows(
        checkpoint.device_end,
        checkpoint.metadata,
        checkpoint.window,
        *canonical_receipt.as_bytes(),
        crate::record_wire::record_overhead_for_format(crate::RECORD_FORMAT_VERSION),
    ) {
        let row = row.map_err(invalid)?;
        if !sequences.insert(row.sequence) {
            return Err(invalid("invalid raw checkpoint record"));
        }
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

fn invalid(reason: &'static str) -> StoreError {
    StoreError::InvalidOptions { reason }
}
