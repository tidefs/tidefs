// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only verification of the selected receipt and clean append suffix.
//! No repair or selector rewrite. A newer unselected canonical record
//! cannot shadow the exact root paired with the selected receipt.

use super::{
    blake3, checkpoint, dirty,
    object::{Index, Objects, MAX_RECORDS},
    placement, pool_keys_wire,
    raw_inventory_wire::Row,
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

pub(crate) fn corrupt(at: u64, reason: &str) -> Error {
    pr_err!("ordinary member: {} at {}\n", reason, at);
    dirty()
}

// Keep one BLAKE3 state at a time on the kernel stack. Unlike userspace Store,
// ordinary admission cannot afford a nested prefix clone in its deepest scan
// frame. These sequential passes produce the same wire digest.
#[inline(never)]
pub(crate) fn production_payload_digest(record: Header, payload: &[u8]) -> [u8; 32] {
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
pub(crate) fn production_record_digest(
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
pub(crate) fn verify_record(
    member: &Member,
    record: Header,
    header: &[u8; RECORD_HEADER_LEN],
    range: CheckedRecordRange,
    footer: &[u8; RECORD_FOOTER_LEN],
    payload: &[u8],
) -> Result<()> {
    checked_trailer(member, record, header, range, footer, payload).map(|_| ())
}

#[inline(never)]
fn checked_trailer(
    member: &Member,
    record: Header,
    header: &[u8; RECORD_HEADER_LEN],
    range: CheckedRecordRange,
    footer: &[u8; RECORD_FOOTER_LEN],
    payload: &[u8],
) -> Result<[u8; INTEGRITY_TRAILER_V2_LEN]> {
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
    if [trailer.shard_count, trailer.shard_index, trailer.ec_k, trailer.ec_m] != [0; 4] {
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
    Ok(bytes)
}

pub(crate) fn read_receipt_choice(
    member: &Member,
    id: BlockStoreIdentity,
    write: bool,
) -> Result<Choice> {
    Ok(receipt_choices(member, id, write)?.0)
}

fn selector_copies(member: &Member, id: BlockStoreIdentity) -> Result<[Option<Choice>; 3]> {
    let mut copies = [None; 3];
    let mut raw = [0; raw_receipt_wire::LEN];
    for (offset, copy) in raw_receipt_wire::OFFSETS.into_iter().zip(&mut copies) {
        member.read_exact(offset, &mut raw)?;
        *copy = Choice::decode(raw, id);
    }
    Ok(copies)
}

fn receipt_choices(
    member: &Member,
    id: BlockStoreIdentity,
    write: bool,
) -> Result<(Choice, Option<Choice>)> {
    selected_choices(selector_copies(member, id)?, write)
}

fn selected_choices(copies: [Option<Choice>; 3], write: bool) -> Result<(Choice, Option<Choice>)> {
    let choice = raw_receipt_wire::select(copies)
        .map_err(|_| corrupt(raw_receipt_wire::OFFSETS[0], "no consistent receipt choice"))?;
    if write && copies != [Some(choice); 3] {
        return Err(unsupported());
    }
    let prepared = copies[raw_receipt_wire::WITNESS].filter(|w| {
        copies[..2] == [Some(choice); 2]
            && w.receipt.is_some()
            && choice.generation.checked_add(1) == Some(w.generation)
    });
    Ok((choice, prepared))
}

#[derive(Clone, Copy)]
struct PreparedCopies {
    old: Choice,
    next: Choice,
    first_is_selected: bool,
}

impl PreparedCopies {
    fn decode(copies: [Option<Choice>; 3]) -> Option<Self> {
        let next = copies[raw_receipt_wire::WITNESS]?;
        let first = copies[next.first_normal()]?;
        let old = copies[next.first_normal() ^ 1]?;
        old.receipt?;
        next.receipt?;
        (old.successor(next.receipt) == Some(next) && (first == old || first == next)).then_some(
            Self {
                old,
                next,
                first_is_selected: first == next,
            },
        )
    }

    fn expected(self) -> [Option<Choice>; 3] {
        let mut copies = [Some(self.old), Some(self.old), Some(self.next)];
        if self.first_is_selected {
            copies[self.next.first_normal()] = Some(self.next);
        }
        copies
    }
}

/// Checked candidate from the Tail and exact next witness. The application
/// must establish graph semantics before it may call `seal`.
pub(crate) struct PreparedRoot {
    pub(crate) bytes: KVVec<u8>,
    pub(crate) sequence: u64,
    pub(crate) placement: u64,
    copies: PreparedCopies,
    stop: u64,
}

impl PreparedRoot {
    #[inline(never)]
    pub(crate) fn seal(&self, held: &VerifiedPoolRoot<'_>, started: &mut bool) -> Result<()> {
        let member = held.member;
        if selector_copies(member, held.id)? != self.copies.expected() {
            return Err(dirty());
        }
        let mut tail = [0; RECORD_HEADER_LEN];
        member.read_exact(self.stop, &mut tail)?;
        if tail != [0; RECORD_HEADER_LEN] {
            return Err(dirty());
        }
        // Both normal records select the verified candidate. The witness
        // is already durable and was not changed by this repair.
        *started = true;
        let first = self.copies.next.first_normal();
        let bytes = self.copies.next.encode(held.id);
        if !self.copies.first_is_selected {
            member.write_exact(raw_receipt_wire::OFFSETS[first], &bytes)?;
        }
        member.write_exact(raw_receipt_wire::OFFSETS[first ^ 1], &bytes)?;
        member.sync()?;
        if selector_copies(member, held.id)? != [Some(self.copies.next); 3] {
            return Err(dirty());
        }
        Ok(())
    }
}

// Authority and inventory come from the same held member and selected
// birth. Keep them together; a dataset decoder must not reopen by path or
// combine this root with the index of another selection.
pub(crate) struct VerifiedPoolRoot<'a> {
    pub(crate) member: &'a Member,
    pub(crate) id: BlockStoreIdentity,
    pub(crate) epoch: u64,
    pub(crate) index: Index,
    pub(crate) end: u64,
    pub(crate) canonical_receipt_key: [u8; 32],
    pub(crate) reserved: u64,
    pub(crate) next: u64,
    pub(crate) bytes: KVVec<u8>,
    pub(crate) write: Option<WriteCursor>,
    pub(crate) prepared: Option<PreparedRoot>,
}

impl VerifiedPoolRoot<'_> {
    pub(crate) fn objects(&self) -> Objects<'_> {
        Objects {
            index: &self.index,
            member: self.member,
            end: self.end,
            canonical_receipt_key: self.canonical_receipt_key,
            device: self.id.device_guid,
            epoch: self.epoch,
            reserved: self.reserved,
        }
    }
}

pub(crate) struct WriteCursor {
    pub(crate) choice: Choice,
    pub(crate) window_epoch: u64,
    pub(crate) span: raw_span_wire::Selector,
    pub(crate) stop: u64,
    pub(crate) append_end: u64,
    pub(crate) space_end: u64,
    pub(crate) records: usize,
}

impl WriteCursor {
    pub(crate) fn requires_inventory(&self) -> bool {
        self.window_epoch == 0 && self.span != raw_span_wire::Selector::GENESIS
    }
}

#[inline(never)]
pub(crate) fn read_selected_receipt(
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

#[inline(never)]
fn read_inventory_put(
    member: &Member,
    receipt_key: [u8; 32],
    row: Row,
) -> Result<(Header, CheckedRecordRange)> {
    let mut header = [0; RECORD_HEADER_LEN];
    member.read_exact(row.start, &mut header)?;
    let record = record_wire::decode_header(&header, || Some(receipt_key))
        .ok()
        .filter(|r| {
            r.format_version == RECORD_FORMAT_VERSION
                && r.kind == RecordKind::Put
                && r.key == row.key
                && r.sequence == row.sequence
                && r.payload_len == row.len
                && r.payload_checksum == row.checksum
        })
        .ok_or_else(|| corrupt(row.start, "indexed record identity changed"))?;
    let range = record_wire::checked_record_range(record.format_version, row.len, row.start)
        .filter(|range| range.end_offset == row.end)
        .ok_or(dirty())?;
    Ok((record, range))
}

// Read both inventory-backed and post-checkpoint references from the held
// member. Only the exact selected append range may extend the inventory.
#[inline(never)]
pub(crate) fn admit_pool_root<'a>(
    member: &'a Member,
    pool: &str,
    write: bool,
) -> Result<VerifiedPoolRoot<'a>> {
    admit(member, pool, write, false)
}

/// A writable filesystem import may hold an exact prepared candidate, but
/// it cannot append until the dataset-specific mount completes recovery.
pub(crate) fn admit_filesystem_writer<'a>(
    member: &'a Member,
    pool: &str,
) -> Result<VerifiedPoolRoot<'a>> {
    admit(member, pool, true, true)
}

#[inline(never)]
fn admit<'a>(
    member: &'a Member,
    pool: &str,
    write: bool,
    allow_prepared: bool,
) -> Result<VerifiedPoolRoot<'a>> {
    let (id, epoch, limit) = member.clean_identity(pool)?;
    let copies = selector_copies(member, id)?;
    let repair = if allow_prepared {
        PreparedCopies::decode(copies)
    } else {
        None
    };
    let (choice, prepared) = match repair {
        Some(exact) => (exact.old, Some(exact.next)),
        None => selected_choices(copies, write)?,
    };
    let prepared_birth = prepared.and_then(|candidate| candidate.receipt);
    let birth = choice
        .receipt
        .ok_or_else(|| corrupt(raw_receipt_wire::OFFSETS[0], "no selected receipt birth"))?;
    let root_key = pool_keys_wire::canonical_root_key();
    let key = pool_keys_wire::placement_receipt_key(root_key);
    let reservation_key = pool_keys_wire::generation_high_water_key();
    let mut index = Index::new();
    let scan = checkpoint::select(
        member,
        limit,
        id,
        key,
        birth.sequence,
        !write || copies == [Some(choice); 3],
        Some(&mut index),
        None,
    )?;
    let serial = !scan.sealed.is_empty();
    if write && !scan.settled {
        return Err(unsupported());
    }
    let mut records = scan.rows;
    let mut active_stop = None;
    let mut sequence = scan.next;
    let mut found = None;
    let mut header = [0; RECORD_HEADER_LEN];
    let mut footer = [0; RECORD_FOOTER_LEN];
    let scan_limit = scan
        .end
        .min(scan.start.saturating_add(2 * raw_span_wire::TARGET));
    if let Some(row) = scan.receipt {
        let (record, range) = read_inventory_put(member, key, row)?;
        found = Some(read_selected_receipt(member, birth, key, record, range)?);
    }
    let mut paired_append = None;
    let mut prepared_append = None;
    for (run, sealed) in Iterator::chain(
        scan.sealed.iter().cloned().map(|r| (r, true)),
        [(scan.start..scan_limit, false)],
    ) {
        let mut at = run.start;
        let end = run.end;
        loop {
            if sealed && at == end {
                break;
            }
            if at
                .checked_add(RECORD_HEADER_LEN_U64)
                .is_none_or(|last| last > end)
            {
                return Err(if sealed {
                    corrupt(at, "truncated record stream in selected raw span")
                } else {
                    unsupported()
                });
            }
            member.read_exact(at, &mut header)?;
            if header == [0; RECORD_HEADER_LEN] {
                if sealed {
                    return Err(corrupt(at, "early stop in selected raw span"));
                }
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
                    "raw record does not extend the selected replay frontier",
                ));
            }
            let range =
                record_wire::checked_record_range(record.format_version, record.payload_len, at)
                    .filter(|range| range.end_offset <= end)
                    .ok_or_else(|| {
                        if sealed {
                            corrupt(at, "record crosses selected raw span")
                        } else {
                            unsupported()
                        }
                    })?;
            member.read_exact(range.footer_offset, &mut footer)?;
            record_wire::decode_footer(&footer, record)
                .map_err(|_| corrupt(range.footer_offset, "invalid record footer"))?;
            if sequence.checked_add(1) == Some(birth.sequence) && record.key == root_key {
                if record.kind == RecordKind::Put {
                    paired_append = Some((record, range));
                }
            }
            if prepared_birth.is_some_and(|candidate| candidate.sequence == sequence) {
                prepared_append = Some((record, range));
            }
            if sequence == birth.sequence {
                found = Some(read_selected_receipt(member, birth, key, record, range)?);
            } else if record.kind != RecordKind::Put {
                // Tombstones affect the accepted inventory only after full proof.
                if record.key == key || record.payload_len != 0 || record.compression_algorithm != 0
                {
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
        if !sealed {
            active_stop = Some(at);
        }
    }
    let at = active_stop.ok_or_else(dirty)?;
    index.seal();
    // Refuse a live deletion journal. A fully checked removal of the
    // handoff record clears it, as in the ordinary raw Store index.
    if index.has_pending_deletions() {
        pr_info!("ordinary member: live Pool deletion journal needs recovery\n");
        return Err(unsupported());
    }
    let (receipt, receipt_at) =
        found.ok_or_else(|| corrupt(at, "selected receipt birth absent from framed replay"))?;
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
    let authority = placement::decode(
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
    let mut pending = None;
    let (record, range) = if record.sequence < birth.sequence {
        if write && prepared.is_some() {
            return Err(unsupported());
        }
        (record, range)
    } else if record.sequence > birth.sequence {
        if write && !allow_prepared {
            return Err(unsupported());
        }
        let witnessed =
            prepared_birth
                .zip(prepared_append)
                .filter(|(_, (header, prepared_range))| {
                    record.sequence.checked_add(1) == Some(header.sequence)
                        && range.end_offset == prepared_range.payload_offset - RECORD_HEADER_LEN_U64
                        && header.raw_receipt_parent == Some(birth.sequence)
                        && header.raw_receipt_prepared
                });
        if let Some((candidate, (prepared_header, prepared_range))) = witnessed {
            let (successor, prepared_receipt_at) =
                read_selected_receipt(member, candidate, key, prepared_header, prepared_range)?;
            if write {
                if sequence != candidate.sequence.checked_add(1).ok_or_else(dirty)?
                    || prepared_range.end_offset != at
                {
                    return Err(unsupported());
                }
                let proof =
                    placement::decode(&successor, root_key, id.device_guid, epoch, reserved)
                        .filter(|proof| {
                            proof.len == record.payload_len
                                && proof.generation > authority.generation
                        })
                        .ok_or_else(|| {
                            corrupt(prepared_receipt_at, "invalid prepared Pool receipt")
                        })?;
                let bytes = read_plain(member, record, range, placement::MAX_ROOT_BYTES)?;
                if *blake3::hash(&bytes).as_bytes() != proof.digest {
                    return Err(corrupt(
                        range.payload_offset,
                        "prepared Pool root digest disagrees",
                    ));
                }
                pending = Some(PreparedRoot {
                    bytes,
                    sequence: record.sequence,
                    placement: proof.generation,
                    copies: repair.ok_or_else(dirty)?,
                    stop: at,
                });
            }
        } else if write || !scan.settled || serial || copies != [Some(choice); 3] {
            return Err(corrupt(range.payload_offset, "unwitnessed newer Pool root"));
        }
        // Both normal choices and the witness may still agree on the old
        // birth after an unsuccessful prepare. Only read its verified pair;
        // the newer append can neither replace it nor authorize a writer.
        let paired = match (paired_append, scan.paired_root) {
            (Some(pair), None) => Some(pair),
            (None, Some(row)) => Some(read_inventory_put(member, key, row)?),
            _ => None,
        };
        paired
            .filter(|(_, range)| {
                range.end_offset.checked_add(RECORD_HEADER_LEN_U64) == Some(receipt_at)
            })
            .ok_or_else(|| corrupt(receipt_at, "selected Pool root pair is missing"))?
    } else {
        return Err(corrupt(receipt_at, "Pool root and receipt share a birth"));
    };
    if record.payload_len != authority.len {
        return Err(corrupt(
            range.payload_offset,
            "Pool root length disagrees with selected receipt",
        ));
    }
    let bytes = read_plain(member, record, range, placement::MAX_ROOT_BYTES)?;
    if *blake3::hash(bytes.as_slice()).as_bytes() != authority.digest {
        return Err(corrupt(
            range.payload_offset,
            "Pool root digest disagrees with selected receipt",
        ));
    }
    let write = if write && pending.is_none() {
        // A selected serial span carries replay evidence, not append credit.
        // Genesis must rotate before its first userspace seal threshold.
        let append_end = if serial {
            at
        } else if scan.epoch == 0 {
            scan_limit.min(scan.start.saturating_add(raw_span_wire::TARGET - 1))
        } else {
            scan_limit
        };
        Some(WriteCursor {
            choice,
            window_epoch: scan.epoch,
            span: scan.selection,
            stop: at,
            append_end,
            space_end: scan.end,
            records,
        })
    } else {
        None
    };
    Ok(VerifiedPoolRoot {
        member,
        id,
        epoch,
        index,
        end: limit,
        canonical_receipt_key: key,
        reserved,
        next: sequence,
        bytes,
        write,
        prepared: pending,
    })
}

#[inline(never)]
fn plain_payload_len(
    record: Header,
    range: CheckedRecordRange,
    max: usize,
) -> Result<usize> {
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
    Ok(len)
}

pub(crate) struct RecordEnvelope {
    header: [u8; RECORD_HEADER_LEN],
    footer: [u8; RECORD_FOOTER_LEN],
    trailer: [u8; INTEGRITY_TRAILER_V2_LEN],
}

impl RecordEnvelope {
    const EMPTY: Self = Self {
        header: [0; RECORD_HEADER_LEN],
        footer: [0; RECORD_FOOTER_LEN],
        trailer: [0; INTEGRITY_TRAILER_V2_LEN],
    };

    fn read_frame(&mut self, member: &Member, range: CheckedRecordRange) -> Result<()> {
        member.read_exact(range.payload_offset - RECORD_HEADER_LEN_U64, &mut self.header)?;
        member.read_exact(range.footer_offset, &mut self.footer)
    }

    #[inline(never)]
    pub(crate) fn matches(&self, member: &Member, range: CheckedRecordRange) -> Result<()> {
        let mut observed = Self::EMPTY;
        observed.read_frame(member, range)?;
        member.read_exact(range.integrity_trailer_offset.ok_or(dirty())?, &mut observed.trailer)?;
        if observed.header != self.header || observed.footer != self.footer
            || observed.trailer != self.trailer
        {
            return Err(corrupt(range.payload_offset, "selected record envelope changed"));
        }
        Ok(())
    }
}

#[inline(never)]
pub(crate) fn read_checked_envelope(
    member: &Member,
    record: Header,
    range: CheckedRecordRange,
    max: usize,
) -> Result<(KVVec<u8>, RecordEnvelope)> {
    let len = plain_payload_len(record, range, max)?;
    let mut envelope = RecordEnvelope::EMPTY;
    envelope.read_frame(member, range)?;
    record_wire::decode_footer(&envelope.footer, record)
        .map_err(|_| corrupt(range.footer_offset, "invalid record footer"))?;
    let mut payload = KVVec::from_elem(0u8, len, GFP_KERNEL)?;
    member.read_exact(range.payload_offset, &mut payload)?;
    envelope.trailer = checked_trailer(
        member, record, &envelope.header, range, &envelope.footer, &payload,
    )?;
    Ok((payload, envelope))
}

#[inline(never)]
pub(crate) fn read_plain(
    member: &Member,
    record: Header,
    range: CheckedRecordRange,
    max: usize,
) -> Result<KVVec<u8>> {
    read_checked_envelope(member, record, range, max).map(|(payload, _)| payload)
}
