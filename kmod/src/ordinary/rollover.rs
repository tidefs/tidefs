// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded direct Store checkpoint under continuous exclusive custody.
use super::{
    checkpoint, dirty,
    object::{sort, Index, MAX_RECORDS},
    pool_keys_wire,
    pool_root_wire::Dataset,
    publish::{verify_copy, zero_tail, Credit, WriteBase},
    raw_inventory_wire::{Inventory, Kind, Layout, Row, HEADER},
    raw_receipt_wire::{self, ALIGN, DATA_START, SPAN_SELECTOR},
    raw_span_wire::{self, Selector, DESCRIPTOR_LEN, SELECTOR_LEN},
    receipt::{
        admit_pool_root, read_plain, read_selected_receipt, verify_record, VerifiedPoolRoot,
    },
    record_wire::{
        self, Header, RecordKind, RECORD_FOOTER_LEN, RECORD_FORMAT_VERSION, RECORD_HEADER_LEN,
        RECORD_HEADER_LEN_U64,
    },
    Member,
};
use core::ops::Range;
use kernel::{alloc::KBox, error::code, prelude::*};

/// Install a retaining inventory only after the carrier verifies its named
/// view under the same exclusive claim. No new Pool choice is published.
#[inline(never)]
pub(crate) fn promote_serial<'a>(
    held: KBox<VerifiedPoolRoot<'a>>,
    pool: &str,
    row: usize,
    reference: Dataset,
    started: &mut bool,
) -> Result<KBox<VerifiedPoolRoot<'a>>> {
    if held.prepared.is_some()
        || !held
            .write
            .as_ref()
            .is_some_and(|cursor| cursor.requires_inventory())
    {
        return Err(super::unsupported());
    }
    let member = held.member;
    let mut base = WriteBase::from_held(held, row, reference)?;
    if member.clean_identity(pool)? != (base.id, base.placement_epoch, base.member_end) {
        return Err(dirty());
    }
    rotate(member, &mut base, started, |_, _, _| Ok(None))?;
    let after = admit_pool_root(member, pool, true)?;
    let cursor = after.write.as_ref().ok_or_else(dirty)?;
    if after.prepared.is_some()
        || (after.id, after.epoch, after.end) != (base.id, base.placement_epoch, base.member_end)
        || after.bytes.as_slice() != base.pool_root.as_slice()
        || after.next != base.next
        || after.reserved != base.reserved
        || cursor.choice != base.choice
        || cursor.span != base.span
        || cursor.stop != base.stop
        || cursor.records != base.records
        || cursor.window_epoch != base.window_epoch
        || cursor.space_end != base.space_end
    {
        return Err(dirty());
    }
    Ok(after)
}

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

/// Successor gaps can include old inventory rows and the predecessor's
/// replay prefix. As with the retaining lane, both the descriptor and
/// the first stop must be staged in predecessor-free space. Only that
/// stop, not the rest of the successor window, is written before cutover.
fn data_gaps(rows: &mut [Row], limit: u64) -> Result<KVVec<Range<u64>>> {
    sort(rows, |a, b| a.start < b.start);
    if rows.windows(2).any(|p| p[0].end > p[1].start) {
        return Err(dirty());
    }
    let mut previous = DATA_START;
    let mut gaps = KVVec::new();
    for (start, end) in Iterator::chain(rows.iter().map(|r| (r.start, r.end)), [(limit, limit)]) {
        let lo = previous.checked_next_multiple_of(ALIGN).ok_or_else(dirty)?;
        let hi = start / ALIGN * ALIGN;
        if raw_span_wire::valid_window(lo, hi, limit) {
            gaps.push(lo..hi, GFP_KERNEL)?;
        }
        previous = end;
    }
    Ok(gaps)
}

fn exclude(mut gaps: KVVec<Range<u64>>, a: Range<u64>, b: Range<u64>) -> Result<KVVec<Range<u64>>> {
    for fixed in [a, b] {
        if fixed.is_empty() {
            continue;
        }
        let mut next = KVVec::new();
        let before = fixed.start / ALIGN * ALIGN;
        let after = fixed
            .end
            .checked_next_multiple_of(ALIGN)
            .ok_or_else(dirty)?;
        for g in gaps {
            let left = g.start..g.end.min(before);
            let right = g.start.max(after)..g.end;
            if left.start < left.end {
                next.push(left, GFP_KERNEL)?;
            }
            if right.start < right.end {
                next.push(right, GFP_KERNEL)?;
            }
        }
        gaps = next;
    }
    Ok(gaps)
}

#[inline(never)]
fn plan_reuse(
    rows: &mut [Row],
    keep: &mut [Row],
    prefix: Range<u64>,
    metadata: Range<u64>,
    limit: u64,
    bytes: u64,
) -> Result<Option<(u64, Range<u64>)>> {
    let staging = exclude(data_gaps(rows, limit)?, prefix, metadata)?;
    let successor = data_gaps(keep, limit)?;
    let mut starts = KVVec::new();
    let mut right = 0;
    for safe in staging.iter() {
        while successor.get(right).is_some_and(|g| g.end <= safe.start) {
            right += 1;
        }
        let g = successor
            .get(right)
            .filter(|g| g.start <= safe.start && safe.end <= g.end)
            .ok_or_else(dirty)?;
        // A successor gap has one earliest predecessor-free start and may
        // have more immediately after the descriptor at alternative spots.
        starts.push((safe.start, g.end), GFP_KERNEL)?;
    }
    let mut widest = [0..0, 0..0];
    for &(start, end) in starts.iter() {
        if end == widest[0].end {
            continue;
        }
        if end - start > widest[0].end - widest[0].start {
            widest = [start..end, widest[0].clone()];
        } else if end != widest[1].end && end - start > widest[1].end - widest[1].start {
            widest[1] = start..end;
        }
    }
    let mut best: Option<(u64, Range<u64>)> = None;
    let mut first = 0;
    for (stage, &(start, end)) in staging.iter().zip(starts.iter()) {
        while starts[first].1 < end {
            first += 1;
        }
        let lo = starts[first].0;
        let Some(last) = stage.end.checked_sub(bytes).filter(|&p| p >= start) else {
            continue;
        };
        for descriptor in [start, last] {
            let after = descriptor + bytes;
            let mut candidates = [
                lo..descriptor,
                0..0,
                widest[usize::from(widest[0].end == end)].clone(),
            ];
            if after < stage.end {
                candidates[1] = after..end;
            } else {
                let j = starts.partition_point(|&(s, _)| s < after);
                if let Some(&(s, e)) = starts.get(j).filter(|&&(_, e)| e == end) {
                    candidates[1] = s..e;
                }
            }
            for w in candidates {
                if raw_span_wire::valid_window(w.start, w.end, limit)
                    && raw_span_wire::data_append_credit(limit - DATA_START, w.end - w.start)
                        >= MIN_NEW_DATA
                    && best
                        .as_ref()
                        .is_none_or(|(_, old)| w.end - w.start > old.end - old.start)
                {
                    best = Some((descriptor, w));
                }
            }
        }
    }
    Ok(best)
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
    let serial = base.window_epoch == 0 && base.span != Selector::GENESIS;
    let scan = checkpoint::select(
        member,
        base.member_end,
        base.id,
        receipt,
        selected.sequence,
        serial,
        None,
        Some(&mut rows),
    )?;
    if !scan.settled
        || scan.selection != base.span
        || scan.epoch != base.window_epoch
        || serial == scan.sealed.is_empty()
        || !(scan.start..scan.end).contains(&base.stop)
    {
        return Err(dirty());
    }
    let mut mutations = KVVec::new();
    let mut birth = scan.next;
    let mut selected_row = scan.receipt;
    let mut root_row = None;
    let mut raw = [0; RECORD_HEADER_LEN];
    let mut footer = [0; RECORD_FOOTER_LEN];
    let mut count = rows.len();
    for run in Iterator::chain(scan.sealed.iter().cloned(), [scan.start..base.stop]) {
        let mut at = run.start;
        while at < run.end {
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
                .filter(|r| r.end_offset <= run.end)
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
        if at != run.end {
            return Err(dirty());
        }
    }
    if selected_row.is_none() || birth != base.next || count != base.records {
        return Err(dirty());
    }
    zero_tail(member, base.stop)?;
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
    let bytes = read_plain(member, h, range, base.pool_root.len())?;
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
    let protected = if serial {
        DATA_START..stop
    } else {
        scan.start..stop
    };
    let metadata = if serial {
        0..0
    } else {
        scan.selection.tip.offset..scan.metadata_end
    };
    Ok((rows, protected, metadata))
}

pub(crate) fn row_header(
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
pub(crate) fn rotate(
    member: &Member,
    base: &mut WriteBase,
    started: &mut bool,
    project: impl FnOnce(&Member, &WriteBase, &[Row]) -> Result<Option<KVVec<Row>>>,
) -> Result<()> {
    rotate_quoted(member, base, started, None, project)
}

#[inline(never)]
pub(crate) fn rotate_quoted(
    member: &Member,
    base: &mut WriteBase,
    started: &mut bool,
    quote: Option<Credit>,
    project: impl FnOnce(&Member, &WriteBase, &[Row]) -> Result<Option<KVVec<Row>>>,
) -> Result<()> {
    rotate_inner(member, base, started, quote, false, project)
}

/// Quiescent maintenance must select a retirement projection or leave the
/// current inventory alone. A retaining rollover would only spend space.
pub(crate) fn retire(
    member: &Member,
    base: &mut WriteBase,
    started: &mut bool,
    project: impl FnOnce(&Member, &WriteBase, &[Row]) -> Result<Option<KVVec<Row>>>,
) -> Result<()> {
    rotate_inner(member, base, started, None, true, project)
}

#[inline(never)]
fn rotate_inner(
    member: &Member,
    base: &mut WriteBase,
    started: &mut bool,
    quote: Option<Credit>,
    require_projection: bool,
    project: impl FnOnce(&Member, &WriteBase, &[Row]) -> Result<Option<KVVec<Row>>>,
) -> Result<()> {
    // A held prefix names this exact span, not just its object keys.
    // Do not relocate it; the admitting writer must leave fold credit.
    if base.choice.intent.is_some() {
        return Err(code::ENOSPC);
    }
    let permits = |rows: usize, window: &Range<u64>| {
        quote.is_none_or(|ask| {
            let width = window.end - window.start;
            rows.checked_add(ask.records)
                .is_some_and(|n| n <= MAX_RECORDS)
                && ask.bytes <= width.min(2 * raw_span_wire::TARGET)
                && ask.bytes
                    <= raw_span_wire::data_append_credit(base.member_end - DATA_START, width)
        })
    };
    let (mut rows, prefix, metadata) = inventory(member, base).inspect_err(|_| *started = true)?;
    let layout = Layout::for_member(base.member_end);
    let encoded_len = |n: usize| HEADER + layout.row_bytes() * n;
    let mut projected = project(member, base, rows.as_slice()).inspect_err(|_| *started = true)?;
    let mut index = None;
    let mut placement = None;
    if let Some(keep) = &mut projected {
        let bytes =
            raw_span_wire::inventory_end(0, encoded_len(keep.len()) as u64).ok_or(code::ENOSPC)?;
        placement = plan_reuse(
            rows.as_mut_slice(),
            keep.as_mut_slice(),
            prefix.clone(),
            metadata.clone(),
            base.member_end,
            bytes,
        )?;
        placement = placement.filter(|(_, w)| permits(keep.len(), w));
        if placement.is_some() {
            let mut next_index = Index::new();
            for row in keep.iter().filter(|r| r.kind == Kind::Current) {
                next_index.push_current(row)?;
            }
            next_index.seal();
            index = Some(next_index);
            rows = projected.take().ok_or_else(dirty)?;
        }
    }
    if require_projection && placement.is_none() {
        return Err(code::ENOSPC);
    }
    let len = encoded_len(rows.len());
    let metadata_bytes = raw_span_wire::inventory_end(0, len as u64).ok_or(code::ENOSPC)?;
    let (descriptor, window) = placement
        .or_else(|| {
            plan(
                rows.as_mut_slice(),
                prefix,
                metadata,
                base.member_end,
                metadata_bytes,
            )
        })
        .filter(|(_, w)| permits(rows.len(), w))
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
    let serial = base.window_epoch == 0 && base.span != Selector::GENESIS;
    if serial {
        member.evict_readback(descriptor, ALIGN as usize + len)?;
        member.evict_readback(window.start, RECORD_HEADER_LEN)?;
    }
    member.read_exact(descriptor + ALIGN, observed.as_mut_slice())?;
    let mut readback = [0; DESCRIPTOR_LEN];
    member.read_exact(descriptor, &mut readback)?;
    if observed.as_slice() != payload.as_slice() || readback != desc {
        return Err(dirty());
    }
    zero_tail(member, window.start)?;
    verify_span(member, SPAN_SELECTOR, &prev)?;
    verify_span(member, SPAN_SELECTOR + ALIGN, &prev)?;
    for slot in 0..raw_receipt_wire::OFFSETS.len() {
        verify_copy(member, slot, base.id, base.choice)?;
    }
    if serial {
        zero_tail(member, base.stop)?;
    }
    activate(member, next, base.id, serial)?;
    base.span = next;
    base.window_epoch = next.generation;
    base.stop = window.start;
    base.space_end = window.end;
    base.append_end = window
        .end
        .min(window.start.saturating_add(2 * raw_span_wire::TARGET));
    base.records = rows.len();
    if let Some(index) = index {
        base.index = index;
    }
    Ok(())
}

fn activate(
    member: &Member,
    next: Selector,
    id: raw_receipt_wire::BlockStoreIdentity,
    cold: bool,
) -> Result<()> {
    let bytes = next.encode(id);
    let first = next.first_copy_offset();
    let second = SPAN_SELECTOR + ((first - SPAN_SELECTOR) ^ ALIGN);
    for at in [first, second] {
        if cold {
            member.commit_sector(at, &bytes)?;
        } else {
            member.write_exact(at, &bytes)?;
            member.sync()?;
            verify_span(member, at, &bytes)?;
        }
    }
    verify_span(member, first, &bytes)
}
