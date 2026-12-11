// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only verification of the selected receipt in a clean genesis span.
//! No repair, selector rewrite or append-history fallback.

use super::{
    blake3, dirty, ordinary_catalog, ordinary_root,
    ordinary_volume::{Index, Verified},
    pool_keys_wire,
    raw_receipt_wire::{self, BlockStoreIdentity, Choice, ReceiptBirth},
    raw_span_wire::{self, Selector},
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
fn production_payload_digest(record: Header, payload: &[u8]) -> [u8; 32] {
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
fn production_record_digest(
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
fn verify_record(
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

fn read_receipt_choice(member: &Member, id: BlockStoreIdentity) -> Result<ReceiptBirth> {
    let mut copies = [None; 3];
    let mut raw = [0; raw_receipt_wire::LEN];
    for (offset, copy) in raw_receipt_wire::OFFSETS.into_iter().zip(&mut copies) {
        member.read_exact(offset, &mut raw)?;
        *copy = Choice::decode(raw, id);
    }
    let choice = raw_receipt_wire::select(copies)
        .map_err(|_| corrupt(raw_receipt_wire::OFFSETS[0], "no consistent receipt choice"))?;
    choice
        .receipt
        .ok_or_else(|| corrupt(raw_receipt_wire::OFFSETS[0], "no selected receipt birth"))
}

// Keep the exhaustive raw scan and proof separate from the graph walk:
// kernel stacks must not hold both passes' scratch at once.
struct Admitted {
    volume: super::volume_root_wire::Volume,
    index: Index,
    end: u64,
    canonical_receipt_key: [u8; 32],
    reserved: u64,
}

#[inline(never)]
pub(super) fn check(
    member: &Member,
    limit: u64,
    id: BlockStoreIdentity,
    epoch: u64,
    name: &str,
) -> Result<Verified> {
    let admitted = admit(member, limit, id, epoch, name)?;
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
    let extents = super::ordinary_volume::inspect(&authority, &volume)?;
    pr_info!(
        "ordinary named volume map verified: generation={} bytes={} extents={}\n",
        volume.generation,
        volume.capacity,
        extents.len()
    );
    Ok(Verified { volume, extents })
}

#[inline(never)]
fn require_genesis(member: &Member, id: BlockStoreIdentity) -> Result<()> {
    let mut copies = [None; 2];
    let mut raw = [0; raw_span_wire::SELECTOR_LEN];
    for (i, copy) in copies.iter_mut().enumerate() {
        member.read_exact(
            raw_receipt_wire::SPAN_SELECTOR + i as u64 * raw_receipt_wire::ALIGN,
            &mut raw,
        )?;
        *copy = Selector::decode(&raw, id);
    }
    let Some((span, _)) = raw_span_wire::select_pair(copies).map_err(|_| dirty())? else {
        return Err(dirty());
    };
    if span != Selector::GENESIS {
        pr_info!("ordinary member: selected raw span needs checkpoint or serial recovery\n");
        return Err(unsupported());
    }
    Ok(())
}

// Scan the bounded initial append span, ending at an all-zero terminator.
// Do not infer checkpoint recovery by scanning stale bytes beyond it.
#[inline(never)]
fn admit(
    member: &Member,
    limit: u64,
    id: BlockStoreIdentity,
    epoch: u64,
    name: &str,
) -> Result<Admitted> {
    require_genesis(member, id)?;
    let birth = read_receipt_choice(member, id)?;
    let root_key = pool_keys_wire::canonical_root_key();
    let key = pool_keys_wire::placement_receipt_key(root_key);
    let reservation_key = pool_keys_wire::generation_high_water_key();
    let mut at = raw_receipt_wire::DATA_START;
    let mut sequence = 1;
    let mut found = None;
    let mut root = None;
    let mut reservation = None;
    let mut header = [0; RECORD_HEADER_LEN];
    let mut footer = [0; RECORD_FOOTER_LEN];
    let scan_limit = limit.min(at + 2 * raw_span_wire::TARGET);
    let mut index = Index::new();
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
        let record = record_wire::decode_header(&header, || Some(key))
            .map_err(|_| corrupt(at, "invalid header before raw terminator"))?;
        if record.format_version != RECORD_FORMAT_VERSION
            || record.raw_window_epoch != 0
            || record.sequence != sequence
            || record.sequence == u64::MAX
        {
            return Err(corrupt(
                at,
                "raw record does not extend the genesis inventory",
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
            let parent = record
                .raw_receipt_parent
                .filter(|_| {
                    record.kind == RecordKind::Put
                        && record.key == key
                        && record.compression_algorithm == 0
                })
                .ok_or_else(|| corrupt(at, "wrong record at selected receipt sequence"))?;
            let len = usize::try_from(record.payload_len)
                .ok()
                .filter(|len| *len <= MAX_RECEIPT_BYTES)
                .ok_or_else(unsupported)?;
            let mut payload = KVVec::from_elem(0u8, len, GFP_KERNEL)?;
            member.read_exact(range.payload_offset, payload.as_mut_slice())?;
            verify_record(member, record, &header, range, &footer, payload.as_slice())?;
            if ReceiptBirth::from_record(
                sequence,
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
            // The prepare bit is part of the birth digest. A singleton
            // also stages before it selects; only the selector promotes
            // this exact birth. No unselected prepare can authorize a read.
            found = Some((payload, range.payload_offset));
        } else if record.kind != RecordKind::Put {
            // Tombstones affect the accepted inventory only after full proof.
            if record.key == key || record.payload_len != 0 || record.compression_algorithm != 0 {
                return Err(unsupported());
            }
            verify_record(member, record, &header, range, &footer, &[])?;
        }
        if let Some(slot) = if record.key == root_key {
            Some(&mut root)
        } else if record.key == reservation_key {
            Some(&mut reservation)
        } else {
            None
        } {
            *slot = (record.kind == RecordKind::Put).then_some((record, range));
        }
        index.push(record, at)?;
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
    let (record, range) =
        reservation.ok_or_else(|| corrupt(at, "missing placement generation high-water record"))?;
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
    let (record, range) = root.ok_or_else(|| corrupt(at, "missing current Pool root record"))?;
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
    let reference = ordinary_catalog::resolve(bytes.as_slice(), name, id.device_guid, sequence)?;
    let authority = super::ordinary_volume::Objects {
        index: &index,
        member,
        end: at,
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
    Ok(Admitted {
        volume,
        index,
        end: at,
        canonical_receipt_key: key,
        reserved,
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
