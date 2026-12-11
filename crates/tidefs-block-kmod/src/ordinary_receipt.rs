// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only verification of the selected receipt and clean append suffix.
//! No repair, selector rewrite or append-history fallback.

use super::{
    blake3, dirty, ordinary_catalog, ordinary_checkpoint, ordinary_root,
    ordinary_volume::{Index, Verified, MAX_RECORDS},
    pool_keys_wire,
    raw_receipt_wire::{self, BlockStoreIdentity, Choice, ReceiptBirth},
    raw_span_wire,
    record_wire::{
        self, CheckedRecordRange, Header, RecordKind, INTEGRITY_TRAILER_V2_LEN, RECORD_FOOTER_LEN,
        RECORD_FORMAT_VERSION, RECORD_HEADER_LEN, RECORD_HEADER_LEN_U64,
    },
    unsupported, Member,
};
use kernel::prelude::*;

const MAX_RECEIPT_BYTES: usize = 64 * 1024;

pub(super) fn corrupt(at: u64, reason: &str) -> Error {
    pr_err!("ordinary member: {} at {}\n", reason, at);
    dirty()
}

// Keep one BLAKE3 state at a time on the kernel stack. Unlike userspace Store,
// ordinary admission cannot afford a nested prefix clone in its deepest scan
// frame. These sequential passes produce the same wire digest.
#[inline(never)]
pub(super) fn production_payload_digest(record: Header, payload: &[u8]) -> [u8; 32] {
    let context = match record.kind {
        RecordKind::Put => record_wire::DOMAIN_CONTEXT_PUT_RECORD,
        RecordKind::Delete | RecordKind::Retire => record_wire::DOMAIN_CONTEXT_DELETE_RECORD,
    };
    let mut hasher = blake3::Hasher::new_derive_key(context);
    record_wire::integrity_prefix(&mut hasher, record);
    hasher.update(payload);
    *hasher.finalize().as_bytes()
}

#[inline(never)]
pub(super) fn production_record_digest(
    record: Header,
    payload_digest: [u8; 32],
    header: &[u8; RECORD_HEADER_LEN],
    payload: &[u8],
    footer: &[u8; RECORD_FOOTER_LEN],
) -> [u8; 32] {
    let context = match record.kind {
        RecordKind::Put => record_wire::DOMAIN_CONTEXT_PUT_RECORD,
        RecordKind::Delete | RecordKind::Retire => record_wire::DOMAIN_CONTEXT_DELETE_RECORD,
    };
    let mut hasher = blake3::Hasher::new_derive_key(context);
    record_wire::integrity_prefix(&mut hasher, record);
    record_wire::integrity_record_suffix(&mut hasher, &payload_digest, header, payload, footer);
    *hasher.finalize().as_bytes()
}

// The caller reads these bytes from the checked offsets on the held member.
#[inline(never)]
pub(super) fn verify_record(
    member: &Member,
    record: Header,
    header: &[u8; RECORD_HEADER_LEN],
    range: CheckedRecordRange,
    footer: &[u8; RECORD_FOOTER_LEN],
    payload: &[u8],
) -> Result<()> {
    if record_wire::checksum64(payload) != record.payload_checksum {
        return Err(corrupt(range.payload_offset, "payload checksum mismatch"));
    }
    let at = range.integrity_trailer_offset.ok_or(dirty())?;
    let mut bytes = [0; INTEGRITY_TRAILER_V2_LEN];
    member.read_exact(at, &mut bytes)?;
    let trailer = record_wire::decode_trailer(&bytes)
        .map_err(|(delta, reason)| corrupt(at + delta, reason))?;
    record_wire::verify_trailer_header(
        trailer.format_version,
        trailer.digest_suite,
        record.format_version,
    )
    .map_err(|reason| corrupt(at, reason))?;
    if bytes[80..] != [0; INTEGRITY_TRAILER_V2_LEN - 80] {
        pr_info!(
            "ordinary member: unsupported record trailer flags at {}\n",
            at
        );
        return Err(unsupported());
    }
    let body = production_payload_digest(record, payload);
    if body != trailer.payload_digest {
        return Err(corrupt(at + 16, "payload digest mismatch"));
    }
    let full = production_record_digest(record, body, header, payload, footer);
    if full != trailer.record_digest {
        return Err(corrupt(at + 48, "record digest mismatch"));
    }
    Ok(())
}

fn read_receipt_choice(member: &Member, id: BlockStoreIdentity, write: bool) -> Result<Choice> {
    let mut copies = [None; 3];
    let mut raw = [0; raw_receipt_wire::LEN];
    for (offset, copy) in raw_receipt_wire::OFFSETS.into_iter().zip(&mut copies) {
        member.read_exact(offset, &mut raw)?;
        *copy = Choice::decode(raw, id);
    }
    let choice = raw_receipt_wire::select(copies)
        .map_err(|_| corrupt(raw_receipt_wire::OFFSETS[0], "no consistent receipt choice"))?;
    if write && copies != [Some(choice); 3] {
        return Err(unsupported());
    }
    Ok(choice)
}

// Keep the exhaustive raw scan and proof separate from the graph walk:
// kernel stacks must not hold both passes' scratch at once.
pub(super) struct WriteBase {
    pub(super) id: BlockStoreIdentity,
    pub(super) placement_epoch: u64,
    pub(super) window_epoch: u64,
    pub(super) span: raw_span_wire::Selector,
    pub(super) stop: u64,
    pub(super) append_end: u64,
    pub(super) member_end: u64,
    pub(super) space_end: u64,
    pub(super) next: u64,
    pub(super) records: usize,
    pub(super) choice: Choice,
    pub(super) reference: super::pool_root_wire::Dataset,
    pub(super) row: usize,
    pub(super) frontier: usize,
    pub(super) pool_root: KVVec<u8>,
    pub(super) index: Index,
    pub(super) reserved: u64,
    // Volatile within exclusive custody. On admission, skip every value
    // covered by the last authenticated on-media high-water mark.
    pub(super) last_used_generation: u64,
}

struct Admitted {
    volume: super::volume_root_wire::Volume,
    index: Index,
    end: u64,
    canonical_receipt_key: [u8; 32],
    reserved: u64,
    write: Option<WriteHeader>,
}

struct WriteHeader {
    choice: Choice,
    window_epoch: u64,
    span: raw_span_wire::Selector,
    stop: u64,
    append_end: u64,
    space_end: u64,
    next: u64,
    records: usize,
    reference: super::pool_root_wire::Dataset,
    row: usize,
    frontier: usize,
    root: KVVec<u8>,
}

#[inline(never)]
pub(super) fn check(
    member: &Member,
    limit: u64,
    id: BlockStoreIdentity,
    epoch: u64,
    name: &str,
    write: bool,
) -> Result<(Verified, Option<WriteBase>)> {
    let admitted = admit(member, limit, id, epoch, name, write)?;
    let authority = super::ordinary_volume::Objects {
        index: &admitted.index,
        member,
        end: admitted.end,
        canonical_receipt_key: admitted.canonical_receipt_key,
        device: id.device_guid,
        epoch,
        reserved: admitted.reserved,
    };
    let volume = admitted.volume;
    let (extents, usage) = super::ordinary_volume::inspect(&authority, &volume)?;
    pr_info!(
        "ordinary named volume map verified: generation={} bytes={} extents={}\n",
        volume.generation,
        volume.capacity,
        extents.len()
    );
    let base = admitted.write.map(|w| WriteBase {
        id,
        placement_epoch: epoch,
        window_epoch: w.window_epoch,
        span: w.span,
        stop: w.stop,
        append_end: w.append_end,
        space_end: w.space_end,
        member_end: limit,
        next: w.next,
        records: w.records,
        choice: w.choice,
        reference: w.reference,
        row: w.row,
        frontier: w.frontier,
        pool_root: w.root,
        index: admitted.index,
        reserved: admitted.reserved,
        last_used_generation: admitted.reserved,
    });
    Ok((
        Verified {
            volume,
            extents,
            usage,
        },
        base,
    ))
}

#[inline(never)]
pub(super) fn read_selected_receipt(
    member: &Member,
    birth: ReceiptBirth,
    key: [u8; 32],
    record: Header,
    range: CheckedRecordRange,
) -> Result<(KVVec<u8>, u64)> {
    let at = range.payload_offset - RECORD_HEADER_LEN_U64;
    let parent = record
        .raw_receipt_parent
        .filter(|_| record.kind == RecordKind::Put && record.key == key)
        .ok_or_else(|| corrupt(at, "wrong record at selected receipt sequence"))?;
    let payload = read_plain(member, record, range, MAX_RECEIPT_BYTES)?;
    if ReceiptBirth::from_record(
        record.sequence,
        parent,
        record.raw_receipt_prepared,
        payload.as_slice(),
    ) != birth
    {
        return Err(corrupt(
            range.payload_offset,
            "selected receipt birth digest mismatch",
        ));
    }
    Ok((payload, range.payload_offset))
}

// Read both inventory-backed and post-checkpoint references from the held
// member. Only the exact selected append range may extend the inventory.
#[inline(never)]
fn admit(
    member: &Member,
    limit: u64,
    id: BlockStoreIdentity,
    epoch: u64,
    name: &str,
    write: bool,
) -> Result<Admitted> {
    let choice = read_receipt_choice(member, id, write)?;
    let birth = choice
        .receipt
        .ok_or_else(|| corrupt(raw_receipt_wire::OFFSETS[0], "no selected receipt birth"))?;
    let root_key = pool_keys_wire::canonical_root_key();
    let key = pool_keys_wire::placement_receipt_key(root_key);
    let reservation_key = pool_keys_wire::generation_high_water_key();
    let mut index = Index::new();
    let scan = ordinary_checkpoint::select(member, limit, id, key, birth.sequence, Some(&mut index), None)?;
    if write && !scan.settled {
        return Err(unsupported());
    }
    let mut records = scan.rows;
    let mut at = scan.start;
    let mut sequence = scan.next;
    let mut found = None;
    let mut header = [0; RECORD_HEADER_LEN];
    let mut footer = [0; RECORD_FOOTER_LEN];
    let scan_limit = scan.end.min(at.saturating_add(2 * raw_span_wire::TARGET));
    if let Some(row) = scan.receipt {
        member.read_exact(row.start, &mut header)?;
        let record = record_wire::decode_header(&header, || Some(key))
            .ok()
            .filter(|r| {
                r.format_version == RECORD_FORMAT_VERSION
                    && r.sequence == row.sequence
                    && r.payload_len == row.len
                    && r.payload_checksum == row.checksum
            })
            .ok_or_else(|| corrupt(row.start, "indexed receipt identity changed"))?;
        let range = record_wire::checked_record_range(record.format_version, row.len, row.start)
            .filter(|range| range.end_offset == row.end)
            .ok_or(dirty())?;
        found = Some(read_selected_receipt(member, birth, key, record, range)?);
    }
    loop {
        if at
            .checked_add(RECORD_HEADER_LEN_U64)
            .is_none_or(|end| end > scan_limit)
        {
            return Err(unsupported());
        }
        member.read_exact(at, &mut header)?;
        if header == [0; RECORD_HEADER_LEN] {
            break;
        }
        if records == MAX_RECORDS {
            return Err(unsupported());
        }
        records += 1;
        let record = record_wire::decode_header(&header, || Some(key))
            .map_err(|_| corrupt(at, "invalid header before raw terminator"))?;
        if record.format_version != RECORD_FORMAT_VERSION
            || record.raw_window_epoch != scan.epoch
            || record.sequence != sequence
            || record.sequence == u64::MAX
        {
            return Err(corrupt(
                at,
                "raw record does not extend the selected inventory",
            ));
        }
        let range =
            record_wire::checked_record_range(record.format_version, record.payload_len, at)
                .filter(|range| range.end_offset <= scan_limit)
                .ok_or_else(unsupported)?;
        member.read_exact(range.footer_offset, &mut footer)?;
        record_wire::decode_footer(&footer, record)
            .map_err(|_| corrupt(range.footer_offset, "invalid record footer"))?;
        if sequence == birth.sequence {
            found = Some(read_selected_receipt(member, birth, key, record, range)?);
        } else if record.kind != RecordKind::Put {
            // Tombstones affect the accepted inventory only after full proof.
            if record.key == key || record.payload_len != 0 || record.compression_algorithm != 0 {
                return Err(unsupported());
            }
            verify_record(member, record, &header, range, &footer, &[])?;
        }
        if record.key != key {
            index.push(record, at)?;
        }
        at = range.end_offset;
        sequence += 1;
    }
    index.seal();
    // Refuse a live deletion journal. A fully checked removal of the
    // handoff record clears it, as in the ordinary raw Store index.
    if index.has_pending_deletions() {
        pr_info!("ordinary member: live Pool deletion journal needs recovery\n");
        return Err(unsupported());
    }
    let (receipt, receipt_at) =
        found.ok_or_else(|| corrupt(at, "selected receipt birth absent from framed inventory"))?;
    let (record, range) = index
        .current(member, limit, key, reservation_key)?
        .ok_or_else(|| corrupt(at, "missing placement generation high-water record"))?;
    let marker = read_plain(member, record, range, 64)?;
    let (_, reserved) = pool_keys_wire::decode_generation_high_water(marker.as_slice())
        .filter(|(guid, reserved)| *guid == id.pool_guid && *reserved != 0)
        .ok_or_else(|| {
            corrupt(
                range.payload_offset,
                "invalid Pool placement generation high-water",
            )
        })?;
    let authority = ordinary_root::decode(
        receipt.as_slice(),
        root_key,
        id.device_guid,
        epoch,
        reserved,
    )
    .ok_or_else(|| {
        corrupt(
            receipt_at,
            "selected receipt does not authorize the held Pool root",
        )
    })?;
    let (record, range) = index
        .current(member, limit, key, root_key)?
        .ok_or_else(|| corrupt(at, "missing current Pool root record"))?;
    if record.payload_len != authority.len {
        return Err(corrupt(
            range.payload_offset,
            "Pool root length disagrees with selected receipt",
        ));
    }
    let bytes = read_plain(member, record, range, ordinary_root::MAX_ROOT_BYTES)?;
    if *blake3::hash(bytes.as_slice()).as_bytes() != authority.digest {
        return Err(corrupt(
            range.payload_offset,
            "Pool root digest disagrees with selected receipt",
        ));
    }
    let (index_in_catalog, reference) =
        ordinary_catalog::resolve(bytes.as_slice(), name, id.device_guid, sequence, write)?;
    let authority = super::ordinary_volume::Objects {
        index: &index,
        member,
        end: limit,
        canonical_receipt_key: key,
        device: id.device_guid,
        epoch,
        reserved,
    };
    let named = super::volume_map_wire::Reference {
        key: reference.key,
        digest: reference.digest,
    };
    let object = authority.locate(named, true)?;
    let payload = object.read(member, super::volume_root_wire::LEN)?;
    let volume = super::volume_root_wire::Volume::decode(payload.as_slice()).map_err(|why| {
        pr_err!("ordinary member: {}\n", why);
        dirty()
    })?;
    if volume.generation != reference.generation {
        return Err(dirty());
    }
    let write = if write {
        let root = super::pool_root_wire::Root::decode(bytes.as_slice()).map_err(|_| dirty())?;
        let (row, frontier) = root
            .singleton_volume_offsets(index_in_catalog)
            .ok_or_else(unsupported)?;
        // An inventory window bounds ordinary replay. Before genesis hits
        // its first Store seal threshold, roll to a self-contained inventory;
        // never publish or repair a serial span from native custody.
        let append_end = if scan.epoch == 0 {
            scan_limit.min(scan.start.saturating_add(raw_span_wire::TARGET - 1))
        } else {
            scan_limit
        };
        Some(WriteHeader {
            choice,
            window_epoch: scan.epoch,
            span: scan.selection,
            stop: at,
            append_end,
            space_end: scan.end,
            next: sequence,
            records,
            reference,
            row,
            frontier,
            root: bytes,
        })
    } else {
        None
    };
    Ok(Admitted {
        volume,
        index,
        end: limit,
        canonical_receipt_key: key,
        reserved,
        write,
    })
}

#[inline(never)]
pub(super) fn read_plain(
    member: &Member,
    record: Header,
    range: CheckedRecordRange,
    max: usize,
) -> Result<KVVec<u8>> {
    let len = usize::try_from(record.payload_len)
        .ok()
        .filter(|len| *len <= max)
        .ok_or_else(|| {
            pr_info!(
                "ordinary member: referenced record at {} exceeds read bound {}\n",
                range.payload_offset,
                max
            );
            unsupported()
        })?;
    if record.compression_algorithm != 0 {
        pr_info!(
            "ordinary member: compressed referenced record at {} is unsupported\n",
            range.payload_offset
        );
        return Err(unsupported());
    }
    let mut header = [0; RECORD_HEADER_LEN];
    let mut footer = [0; RECORD_FOOTER_LEN];
    member.read_exact(range.payload_offset - RECORD_HEADER_LEN_U64, &mut header)?;
    member.read_exact(range.footer_offset, &mut footer)?;
    record_wire::decode_footer(&footer, record)
        .map_err(|_| corrupt(range.footer_offset, "invalid record footer"))?;
    let mut payload = KVVec::from_elem(0u8, len, GFP_KERNEL)?;
    member.read_exact(range.payload_offset, payload.as_mut_slice())?;
    verify_record(member, record, &header, range, &footer, payload.as_slice())?;
    Ok(payload)
}
