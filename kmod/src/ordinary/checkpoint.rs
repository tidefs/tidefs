// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Select the Store's exact inventory and its bounded append window.
use super::{
    blake3, dirty,
    object::{sort, Index, MAX_RECORDS},
    raw_inventory_wire::{Inventory, Kind, Row},
    raw_receipt_wire::{self, BlockStoreIdentity, DATA_START},
    raw_span_wire::{self, Chain, Selector, Step},
    receipt::{corrupt, read_inventory_put, read_plain},
    record_wire::{record_overhead_for_format, RECORD_FORMAT_VERSION},
    unsupported, Member,
};
use core::ops::Range;
use kernel::{alloc::KBox, prelude::*};

// A valid inventory with MAX_RECORDS rows and no omissions fits. Reject
// larger allocations even when the descriptor has a matching digest.
use super::raw_inventory_wire::NATIVE_MAX_INVENTORY_BYTES as MAX_INVENTORY_BYTES;

pub(crate) struct Scan {
    pub(crate) sealed: KVVec<Range<u64>>,
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) epoch: u64,
    pub(crate) next: u64,
    pub(crate) rows: usize,
    pub(crate) receipt: Option<Row>,
    pub(crate) paired_root: Option<Row>,
    pub(crate) settled: bool,
    // The newer *full* inventory occupies exactly the first sector of an
    // authenticated adjacent selector pair. This is read evidence only.
    pub(crate) linked_first_full_copy: bool,
    pub(crate) selection: Selector,
    pub(crate) metadata: KVVec<Range<u64>>,
    pub(crate) split_copies: Option<KBox<[[u8; raw_span_wire::SELECTOR_LEN]; 2]>>,
}

#[inline(never)]
pub(crate) fn select(
    member: &Member,
    limit: u64,
    id: BlockStoreIdentity,
    receipt_key: [u8; 32],
    selected_birth: u64,
    allow_serial: bool,
    mut index: Option<&mut Index>,
    mut retained: Option<&mut KVVec<Row>>,
) -> Result<Scan> {
    let at = raw_receipt_wire::SPAN_SELECTOR;
    let mut copies = [None; 2];
    let mut raw = [[0; raw_span_wire::SELECTOR_LEN]; 2];
    for (i, (copy, bytes)) in copies.iter_mut().zip(raw.iter_mut()).enumerate() {
        member.read_exact(at + i as u64 * raw_receipt_wire::ALIGN, bytes)?;
        *copy = Selector::decode(bytes, id);
    }
    let (span, predecessor) = raw_span_wire::select_pair(copies)
        .map_err(|why| corrupt(at, why))?
        .ok_or_else(|| corrupt(at, "no valid raw span selector"))?;
    let settled = copies == [Some(span); 2];
    if span == Selector::GENESIS {
        return Ok(Scan {
            sealed: KVVec::new(),
            start: raw_receipt_wire::DATA_START,
            end: limit,
            epoch: 0,
            next: 1,
            rows: 0,
            receipt: None,
            paired_root: None,
            settled,
            linked_first_full_copy: false,
            selection: span,
            metadata: KVVec::new(),
            split_copies: None,
        });
    }
    let mut chain = Chain::new(id, span, predecessor, limit);
    let mut deltas = KVVec::new();
    let mut metadata: KVVec<Range<u64>> = KVVec::new();
    let root_key = super::pool_keys_wire::canonical_root_key();
    let overhead = record_overhead_for_format(RECORD_FORMAT_VERSION);
    let mut recovery_bytes = 0u64;
    let (offset, start, end, metadata_end, len, digest, epoch) = loop {
        let offset = chain.descriptor_offset().map_err(|why| corrupt(at, why))?.ok_or(dirty())?;
        let mut bytes = [0; raw_span_wire::DESCRIPTOR_LEN];
        member.read_exact(offset, &mut bytes)?;
        let step = chain.step(&bytes).map_err(|why| corrupt(offset, why))?;
        match step {
            Step::Delta { start, end, metadata_end, len, digest } => {
                // The selected pointer, not the raw replay window, authorizes this read.
                let mut payload = KVVec::from_elem(0u8, len, GFP_KERNEL)?;
                member.read_exact(offset + raw_receipt_wire::ALIGN, payload.as_mut_slice())?;
                if !checkpoint_digest_matches(payload.as_slice(), &digest)? {
                    return Err(corrupt(offset, "selected detached inventory digest differs"));
                }
                let delta = Inventory::decode(payload.as_slice()).map_err(|why| corrupt(offset, why))?;
                let (charge, entries) = delta.delta_rows(limit, offset..metadata_end,
                    start..end, root_key, receipt_key, overhead, super::pool_keys_wire::placement_receipt_key)
                    .map_err(|why| corrupt(offset, why))?;
                recovery_bytes = recovery_bytes.checked_add(charge)
                    .filter(|&bytes| bytes <= raw_span_wire::MAX_DELTA_RECOVERY_BYTES)
                    .ok_or_else(|| corrupt(offset, "detached inventory exceeds selected recovery budget"))?;
                metadata.push(metadata_end - charge..metadata_end, GFP_KERNEL)?;
                for row in entries.into_iter().flatten() {
                    deltas.push((delta.next, row), GFP_KERNEL)?;
                }
            }
            Step::Inventory { start, end, metadata_end, len, digest, epoch } => {
                break (offset, start, end, metadata_end, len, digest, epoch);
            }
            Step::Sealed { .. } if allow_serial && settled => {
                return read_serial(chain, member, limit, span, offset, step);
            }
            Step::Sealed { .. } => {
                pr_info!("ordinary member: selected raw span needs serial recovery\n");
                return Err(unsupported());
            }
        }
    };
    metadata.push(offset..metadata_end, GFP_KERNEL)?;
    sort(metadata.as_mut_slice(), |a, b| a.start < b.start);
    if metadata.as_slice().windows(2).any(|p| p[0].end > p[1].start) {
        return Err(corrupt(offset, "overlapping detached inventory metadata"));
    }
    if len > MAX_INVENTORY_BYTES {
        return Err(unsupported());
    }
    let at = offset + raw_receipt_wire::ALIGN;
    let mut payload = KVVec::from_elem(0u8, len, GFP_KERNEL)?;
    member.read_exact(at, payload.as_mut_slice())?;
    if !checkpoint_digest_matches(&payload, &digest)? {
        return Err(corrupt(at, "selected raw checkpoint digest differs"));
    }
    let inventory = Inventory::decode(payload.as_slice()).map_err(|why| corrupt(at, why))?;
    // `Chain::step` has already checked that a present older selector
    // matches the new descriptor's exact parent. A lost/malformed mate
    // is not evidence that the publisher stopped after the first write.
    let first = ((span.first_copy_offset() - raw_receipt_wire::SPAN_SELECTOR) / raw_receipt_wire::ALIGN) as usize;
    let linked_first_full_copy = predecessor.is_some() && deltas.is_empty() && copies[first] == Some(span);
    if !inventory.omissions.is_empty() || inventory.len() > MAX_RECORDS {
        return Err(unsupported());
    }
    let mut receipt = None;
    let mut paired_root = None;
    let mut seen = KVVec::new();
    let mut delta_keys = KVVec::new();
    for &(ceiling, row) in deltas.iter() {
        if ceiling > inventory.next {
            return Err(corrupt(row.start, "detached inventory exceeds the base birth ceiling"));
        }
        seen.push((row.start, row.end, row.sequence), GFP_KERNEL)?;
        delta_keys.push(row.key, GFP_KERNEL)?;
    }
    sort(delta_keys.as_mut_slice(), |a, b| a < b);
    if delta_keys.as_slice().windows(2).any(|p| p[0] == p[1]) {
        return Err(corrupt(at, "duplicate detached key"));
    }
    let rows = inventory.len().checked_add(delta_keys.len()).filter(|&n| n <= MAX_RECORDS)
        .ok_or_else(unsupported)?;
    for row in inventory.rows(limit, offset..metadata_end, start..end, receipt_key, overhead) {
        let row = row.map_err(|why| corrupt(at, why))?;
        let i = metadata.as_slice().partition_point(|r| r.end <= row.start);
        if !deltas.is_empty() && (delta_keys.as_slice().binary_search(&row.key).is_ok()
            || metadata.as_slice().get(i).is_some_and(|r| r.start < row.end))
        {
            return Err(corrupt(row.start, "detached inventory overlaps base records"));
        }
        seen.push((row.start, row.end, row.sequence), GFP_KERNEL)?;
        if row.kind == Kind::Current {
            if let Some(index) = &mut index { index.push_current(&row)?; }
        }
        if row.sequence.checked_add(1) == Some(selected_birth)
            && row.key == root_key && row.kind != Kind::Retired
        {
            paired_root = Some(row);
        }
        if row.sequence == selected_birth {
            if row.key != receipt_key || row.kind == Kind::Retired {
                return Err(corrupt(row.start, "selected receipt birth is not retained"));
            }
            receipt = Some(row);
        }
        if let Some(rows) = &mut retained { rows.push(row, GFP_KERNEL)?; }
    }
    let seen = seen.as_mut_slice();
    sort(seen, |a, b| a.2 < b.2);
    if seen.windows(2).any(|p| p[0].2 == p[1].2) {
        return Err(corrupt(at, "duplicate raw checkpoint birth"));
    }
    sort(seen, |a, b| a.0 < b.0);
    if seen.windows(2).any(|p| p[0].1 > p[1].0) {
        return Err(corrupt(at, "overlapping raw checkpoint record ranges"));
    }
    for &(_, row) in deltas.iter() {
        let (header, range) = read_inventory_put(member, receipt_key, row)?;
        if header.raw_window_epoch != 0 {
            return Err(corrupt(row.start, "selected detached body is not an inventory-only frame"));
        }
        read_plain(member, header, range, row.len as usize)?;
        if let Some(index) = &mut index { index.push_current(&row)?; }
        if let Some(rows) = &mut retained { rows.push(row, GFP_KERNEL)?; }
    }
    Ok(Scan {
        sealed: KVVec::new(),
        start,
        end,
        epoch,
        next: inventory.next,
        rows,
        receipt,
        paired_root,
        settled,
        linked_first_full_copy,
        selection: span,
        metadata,
        split_copies: if settled { None } else { Some(KBox::new(raw, GFP_KERNEL)?) },
    })
}

// Keep the full BLAKE3 frontier out of this deep admission stack. Allocation
// failure cannot select the inventory, and scratch is private to this read.
#[inline(never)]
pub(super) fn checkpoint_digest_matches(bytes: &[u8], expected: &[u8; 32]) -> Result<bool> {
    let mut scratch = KVVec::from_elem([0u32; 8], 64, GFP_KERNEL)?;
    let frontier = scratch.as_mut_slice().try_into().map_err(|_| dirty())?;
    Ok(blake3::hash_with_scratch(bytes, frontier).as_bytes() == expected)
}

// Only cold admission and a retaining rollover use this path. The horizon includes
// descriptor gaps as well as record bytes, and never resets at a span boundary.
#[inline(never)]
fn read_serial(
    mut chain: Chain,
    member: &Member,
    limit: u64,
    selection: Selector,
    mut offset: u64,
    mut step: Step,
) -> Result<Scan> {
    let end = limit.min(DATA_START + 2 * raw_span_wire::TARGET);
    let mut sealed = KVVec::new();
    let mut start = None;
    loop {
        let Step::Sealed {
            start: first,
            end: last,
            next,
        } = step
        else {
            return Err(corrupt(offset, "serial chain contains an inventory"));
        };
        if next > end
            || (sealed.len() as u64) >= end.saturating_sub(DATA_START) / raw_span_wire::TARGET
        {
            pr_info!("ordinary member: selected serial span exceeds native replay budget (next offset {}, limit {})\n", next, end);
            return Err(unsupported());
        }
        start.get_or_insert(next);
        sealed.push(first..last, GFP_KERNEL)?;
        let Some(previous) = chain
            .descriptor_offset()
            .map_err(|why| corrupt(offset, why))?
        else {
            break;
        };
        if previous
            .checked_add(raw_receipt_wire::ALIGN)
            .is_none_or(|stop| stop > end)
        {
            return Err(unsupported());
        }
        offset = previous;
        let mut bytes = [0; raw_span_wire::DESCRIPTOR_LEN];
        member.read_exact(offset, &mut bytes)?;
        step = chain.step(&bytes).map_err(|why| corrupt(offset, why))?;
    }
    sealed.as_mut_slice().reverse();
    Ok(Scan {
        sealed,
        start: start.ok_or_else(dirty)?,
        end,
        epoch: 0,
        next: 1,
        rows: 0,
        receipt: None,
        paired_root: None,
        settled: true,
        linked_first_full_copy: false,
        selection,
        metadata: KVVec::new(),
        split_copies: None,
    })
}
