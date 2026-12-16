// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Select the Store's exact inventory and its bounded append window.
use super::{
    blake3, dirty,
    object::{sort, Index, MAX_RECORDS},
    raw_inventory_wire::{Inventory, Kind, Row},
    raw_receipt_wire::{self, BlockStoreIdentity, DATA_START},
    raw_span_wire::{self, Chain, Selector, Step},
    receipt::corrupt,
    record_wire::{record_overhead_for_format, RECORD_FORMAT_VERSION},
    unsupported, Member,
};
use core::ops::Range;
use kernel::prelude::*;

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
    pub(crate) selection: Selector,
    pub(crate) metadata_end: u64,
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
    let mut raw = [0; raw_span_wire::SELECTOR_LEN];
    for (i, copy) in copies.iter_mut().enumerate() {
        member.read_exact(at + i as u64 * raw_receipt_wire::ALIGN, &mut raw)?;
        *copy = Selector::decode(&raw, id);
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
            selection: span,
            metadata_end: 0,
        });
    }
    let mut chain = Chain::new(id, span, predecessor, limit);
    let offset = chain
        .descriptor_offset()
        .map_err(|why| corrupt(at, why))?
        .ok_or(dirty())?;
    let mut bytes = [0; raw_span_wire::DESCRIPTOR_LEN];
    member.read_exact(offset, &mut bytes)?;
    let step = chain.step(&bytes).map_err(|why| corrupt(offset, why))?;
    let (start, end, metadata_end, len, digest) = match step {
        Step::Inventory {
            start,
            end,
            metadata_end,
            len,
            digest,
        } => (start, end, metadata_end, len, digest),
        Step::Sealed { .. } if allow_serial && settled => {
            return read_serial(chain, member, limit, span, offset, step);
        }
        Step::Sealed { .. } => {
            pr_info!("ordinary member: selected raw span needs serial recovery\n");
            return Err(unsupported());
        }
    };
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
    if !inventory.omissions.is_empty() || inventory.len() > MAX_RECORDS {
        return Err(unsupported());
    }
    let mut receipt = None;
    let mut paired_root = None;
    let root_key = super::pool_keys_wire::canonical_root_key();
    let mut seen = KVVec::new();
    for row in inventory.rows(
        limit,
        offset..metadata_end,
        start..end,
        receipt_key,
        record_overhead_for_format(RECORD_FORMAT_VERSION),
    ) {
        let row = row.map_err(|why| corrupt(at, why))?;
        seen.push((row.start, row.end, row.sequence), GFP_KERNEL)?;
        if row.kind == Kind::Current {
            if let Some(index) = &mut index {
                index.push_current(&row)?;
            }
        }
        if row.sequence.checked_add(1) == Some(selected_birth)
            && row.key == root_key
            && row.kind != Kind::Retired
        {
            paired_root = Some(row);
        }
        if row.sequence == selected_birth {
            if row.key != receipt_key || row.kind == Kind::Retired {
                return Err(corrupt(row.start, "selected receipt birth is not retained"));
            }
            receipt = Some(row);
        }
        if let Some(rows) = &mut retained {
            rows.push(row, GFP_KERNEL)?;
        }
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
    Ok(Scan {
        sealed: KVVec::new(),
        start,
        end,
        epoch: span.generation,
        next: inventory.next,
        rows: inventory.len(),
        receipt,
        paired_root,
        settled,
        selection: span,
        metadata_end,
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
        selection,
        metadata_end: 0,
    })
}
