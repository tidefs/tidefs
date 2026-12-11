// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded direct checkpoint; preserve the Store history and physical births.
use super::{
    dirty, ordinary_checkpoint,
    ordinary_publish::verify_copy,
    ordinary_receipt::{read_selected_receipt, verify_record, WriteBase},
    ordinary_volume::{sort, MAX_RECORDS},
    pool_keys_wire,
    raw_inventory_wire::{Inventory, Kind, Layout, Row, HEADER},
    raw_receipt_wire::{self, ALIGN, DATA_START, SPAN_SELECTOR},
    raw_span_wire::{self, Selector, DESCRIPTOR_LEN, SELECTOR_LEN},
    record_wire::{
        self, Header, RecordKind, RECORD_FOOTER_LEN, RECORD_FORMAT_VERSION, RECORD_HEADER_LEN,
        RECORD_HEADER_LEN_U64,
    },
    Member,
};
use core::ops::Range;
use kernel::{error::code, prelude::*};

// Require enough data credit for future writes. Never rotate merely to
// make another futile attempt at the same full window.
const MIN_NEW_DATA: u64 = 1024 * 1024;

// A fresh window excludes even the predecessor's now obsolete stop and
// metadata. Unlike a generic Store transition, we can write its initial
// zero header before selection without touching any predecessor byte.
#[inline(never)]
fn plan(
    rows: &mut [Row],
    prefix: Range<u64>,
    old_metadata: Range<u64>,
    limit: u64,
    bytes: u64,
) -> Option<(u64, Range<u64>)> {
    sort(rows, |a, b| a.start < b.start);
    if rows.windows(2).any(|p| p[0].end > p[1].start) {
        return None;
    }
    let mut at = DATA_START;
    let mut best = 0..0;
    // Merge the already sorted rows with the two coarse reserved ranges.
    let mut fixed = [prefix, old_metadata];
    if fixed[0].start > fixed[1].start {
        fixed.swap(0, 1);
    }
    let mut fixed = fixed.into_iter().filter(|r| !r.is_empty()).peekable();
    let mut rows = rows.iter().peekable();
    loop {
        let next = match (fixed.peek(), rows.peek()) {
            (Some(f), Some(r)) if r.start < f.start => rows.next().map(|r| r.start..r.end),
            (Some(_), _) => fixed.next(),
            (None, Some(_)) => rows.next().map(|r| r.start..r.end),
            (None, None) => None,
        };
        let end = next.as_ref().map_or(limit, |r| r.start) / ALIGN * ALIGN;
        let start = at.checked_next_multiple_of(ALIGN)?;
        if end.saturating_sub(start) > best.end - best.start {
            best = start..end;
        }
        let Some(next) = next else {
            break;
        };
        at = at.max(next.end);
    }
    let descriptor = best.end.checked_sub(bytes)?;
    let window = best.start..descriptor;
    let capacity = limit.checked_sub(DATA_START)?;
    if !raw_span_wire::valid_window(window.start, window.end, limit)
        || raw_span_wire::data_append_credit(capacity, window.end - window.start) < MIN_NEW_DATA
    {
        return None;
    }
    Some((descriptor, window))
}

// Re-read the exact selected frontier and rebuild the ordinary inventory.
// A delete is a replay operation, not a row; a retire also keeps the old
// birth but marks it retired. No object is omitted or relocated here.
#[inline(never)]
fn inventory(member: &Member, base: &WriteBase) -> Result<(KVVec<Row>, Range<u64>, Range<u64>)> {
    let mut rows = KVVec::new();
    let root = pool_keys_wire::canonical_root_key();
    let receipt = pool_keys_wire::placement_receipt_key(root);
    let selected = base.choice.receipt.ok_or_else(dirty)?;
    let scan = ordinary_checkpoint::select(
        member,
        base.member_end,
        base.id,
        receipt,
        selected.sequence,
        None,
        Some(&mut rows),
    )?;
    if !scan.settled || scan.selection != base.span || scan.epoch != base.window_epoch {
        return Err(dirty());
    }
    let mut mutations = KVVec::new();
    let (mut at, mut birth) = (scan.start, scan.next);
    let mut selected_row = scan.receipt;
    let mut root_row = None;
    let mut raw = [0; RECORD_HEADER_LEN];
    let mut footer = [0; RECORD_FOOTER_LEN];
    let mut count = rows.len();
    while at < base.stop {
        if count == base.records || count == MAX_RECORDS {
            return Err(dirty());
        }
        member.read_exact(at, &mut raw)?;
        let h = record_wire::decode_header(&raw, || Some(receipt)).map_err(|_| dirty())?;
        if h.sequence != birth
            || h.raw_window_epoch != scan.epoch
            || h.format_version != RECORD_FORMAT_VERSION
        {
            return Err(dirty());
        }
        let range = record_wire::checked_record_range(h.format_version, h.payload_len, at)
            .filter(|r| r.end_offset <= base.stop)
            .ok_or_else(dirty)?;
        member.read_exact(range.footer_offset, &mut footer)?;
        record_wire::decode_footer(&footer, h).map_err(|_| dirty())?;
        let row = Row {
            key: h.key,
            sequence: birth,
            start: at,
            end: range.end_offset,
            len: h.payload_len,
            checksum: h.payload_checksum,
            kind: Kind::Historical,
        };
        if birth == selected.sequence {
            read_selected_receipt(member, selected, receipt, h, range)?;
            selected_row = Some(row);
        }
        if h.kind == RecordKind::Put {
            rows.push(row, GFP_KERNEL)?;
        } else {
            if h.key == receipt || h.payload_len != 0 || h.compression_algorithm != 0 {
                return Err(dirty());
            }
            verify_record(member, h, &raw, range, &footer, &[])?;
        }
        if h.key != receipt {
            mutations.push((h.key, birth, h.kind), GFP_KERNEL)?;
        }
        at = range.end_offset;
        count += 1;
        birth = birth.checked_add(1).ok_or_else(dirty)?;
    }
    if selected_row.is_none() || at != base.stop || birth != base.next || count != base.records {
        return Err(dirty());
    }
    super::ordinary_publish::zero_tail(member, base.stop)?;
    sort(rows.as_mut_slice(), |a, b| {
        (&a.key, a.sequence) < (&b.key, b.sequence)
    });
    sort(mutations.as_mut_slice(), |a, b| (&a.0, a.1) < (&b.0, b.1));
    let mut groups = mutations.as_slice().chunk_by(|a, b| a.0 == b.0).peekable();
    for group in rows.as_mut_slice().chunk_by_mut(|a, b| a.key == b.key) {
        if group[0].key != receipt {
            while groups.peek().is_some_and(|g| g[0].0 < group[0].key) {
                groups.next();
            }
            if groups.peek().is_some_and(|g| g[0].0 == group[0].key) {
                let mut current = group.iter().position(|row| row.kind == Kind::Current);
                let muts = groups.next().ok_or_else(dirty)?;
                let mut following = group.partition_point(|row| row.sequence < scan.next);
                for &(_, seq, kind) in muts {
                    if let Some(i) = current.take() {
                        group[i].kind = if kind == RecordKind::Retire {
                            Kind::Retired
                        } else {
                            Kind::Historical
                        };
                    }
                    if kind == RecordKind::Put {
                        let row = group
                            .get_mut(following)
                            .filter(|r| r.sequence == seq)
                            .ok_or_else(dirty)?;
                        row.kind = Kind::Current;
                        current = Some(following);
                        following += 1;
                    }
                }
            }
        }
        if group[0].key == root {
            root_row = group.iter().find(|row| row.kind == Kind::Current).copied();
        }
    }
    let root_row = root_row.ok_or_else(dirty)?;
    let (h, range) = row_header(member, root_row, receipt)?;
    let bytes = super::ordinary_receipt::read_plain(member, h, range, base.pool_root.len())?;
    if bytes.as_slice() != base.pool_root.as_slice() {
        return Err(dirty());
    }
    if let Some(row) = scan.receipt {
        let (h, range) = row_header(member, row, receipt)?;
        read_selected_receipt(member, selected, receipt, h, range)?;
    }
    let stop = base
        .stop
        .checked_add(RECORD_HEADER_LEN_U64)
        .ok_or_else(dirty)?;
    Ok((
        rows,
        scan.start..stop,
        scan.selection.tip.offset..scan.metadata_end,
    ))
}

fn row_header(
    member: &Member,
    row: Row,
    receipt: [u8; 32],
) -> Result<(Header, record_wire::CheckedRecordRange)> {
    let mut raw = [0; RECORD_HEADER_LEN];
    member.read_exact(row.start, &mut raw)?;
    let h = record_wire::decode_header(&raw, || Some(receipt)).map_err(|_| dirty())?;
    let range = record_wire::checked_record_range(h.format_version, h.payload_len, row.start)
        .ok_or_else(dirty)?;
    if h.kind != RecordKind::Put
        || h.format_version != RECORD_FORMAT_VERSION
        || h.key != row.key
        || h.sequence != row.sequence
        || h.payload_len != row.len
        || h.payload_checksum != row.checksum
        || range.end_offset != row.end
    {
        return Err(dirty());
    }
    Ok((h, range))
}

fn verify_span(member: &Member, at: u64, expected: &[u8; SELECTOR_LEN]) -> Result<()> {
    let mut observed = [0; SELECTOR_LEN];
    member.read_exact(at, &mut observed)?;
    if &observed != expected {
        return Err(dirty());
    }
    Ok(())
}

#[inline(never)]
pub(super) fn rotate(member: &mut Member, base: &mut WriteBase, started: &mut bool) -> Result<()> {
    let (mut rows, prefix, metadata) = inventory(member, base).inspect_err(|_| *started = true)?;
    let layout = Layout::for_member(base.member_end);
    let len = HEADER + layout.row_bytes() * rows.len();
    let metadata_bytes = raw_span_wire::inventory_end(0, len as u64).ok_or(code::ENOSPC)?;
    let (descriptor, window) = plan(
        rows.as_mut_slice(),
        prefix,
        metadata,
        base.member_end,
        metadata_bytes,
    )
    .ok_or(code::ENOSPC)?;
    sort(rows.as_mut_slice(), |a, b| {
        (&a.key, a.sequence) < (&b.key, b.sequence)
    });
    let mut payload = KVVec::from_elem(0u8, len, GFP_KERNEL)?;
    payload[..HEADER].copy_from_slice(&layout.header(base.next, 0));
    for (row, slot) in rows
        .iter()
        .zip(payload[HEADER..].chunks_exact_mut(layout.row_bytes()))
    {
        layout.encode_row(row, slot).ok_or_else(dirty)?;
    }
    let receipt = pool_keys_wire::placement_receipt_key(pool_keys_wire::canonical_root_key());
    let decoded = Inventory::decode(payload.as_slice()).map_err(|_| dirty())?;
    let end = raw_span_wire::inventory_end(descriptor, len as u64).ok_or_else(dirty)?;
    for row in decoded.rows(
        base.member_end,
        descriptor..end,
        window.clone(),
        receipt,
        record_wire::RECORD_OVERHEAD_BYTES,
    ) {
        row.map_err(|_| dirty())?;
    }
    let (next, desc) = base
        .span
        .following_descriptor(
            base.id,
            descriptor,
            window.start,
            window.end,
            payload.as_slice(),
        )
        .ok_or(code::EOVERFLOW)?;
    let mut observed = KVVec::from_elem(0u8, len, GFP_KERNEL)?;
    let prev = base.span.encode(base.id);
    *started = true;
    verify_span(member, SPAN_SELECTOR, &prev)?;
    verify_span(member, SPAN_SELECTOR + ALIGN, &prev)?;
    for slot in 0..raw_receipt_wire::OFFSETS.len() {
        verify_copy(member, slot, base.id, base.choice)?;
    }
    member.write_exact(window.start, &[0; RECORD_HEADER_LEN])?;
    member.write_exact(descriptor + ALIGN, payload.as_slice())?;
    member.write_exact(descriptor, &desc)?;
    member.sync()?;
    member.read_exact(descriptor + ALIGN, observed.as_mut_slice())?;
    let mut readback = [0; DESCRIPTOR_LEN];
    member.read_exact(descriptor, &mut readback)?;
    if observed.as_slice() != payload.as_slice() || readback != desc {
        return Err(dirty());
    }
    super::ordinary_publish::zero_tail(member, window.start)?;
    verify_span(member, SPAN_SELECTOR, &prev)?;
    verify_span(member, SPAN_SELECTOR + ALIGN, &prev)?;
    for slot in 0..raw_receipt_wire::OFFSETS.len() {
        verify_copy(member, slot, base.id, base.choice)?;
    }
    activate(member, next, base.id)?;
    base.span = next;
    base.window_epoch = next.generation;
    base.stop = window.start;
    base.space_end = window.end;
    base.append_end = window
        .end
        .min(window.start.saturating_add(2 * raw_span_wire::TARGET));
    base.records = rows.len();
    Ok(())
}

fn activate(
    member: &mut Member,
    next: Selector,
    id: raw_receipt_wire::BlockStoreIdentity,
) -> Result<()> {
    let bytes = next.encode(id);
    let first = next.first_copy_offset();
    let second = SPAN_SELECTOR + ((first - SPAN_SELECTOR) ^ ALIGN);
    for at in [first, second] {
        member.write_exact(at, &bytes)?;
        member.sync()?;
        verify_span(member, at, &bytes)?;
    }
    verify_span(member, first, &bytes)
}
