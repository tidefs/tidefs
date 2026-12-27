// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only verification of the selected receipt and clean append suffix.
//! No repair or selector rewrite. A newer unselected canonical record
//! cannot shadow the exact root paired with the selected receipt.

use super::{
    blake3, checkpoint, dirty,
    object::{Index, Objects, MAX_RECORDS},
    placement, pool_keys_wire,
    raw_inventory_wire::Row,
    raw_receipt_wire::{self, BlockStoreIdentity, Choice, IntentRepair, ReceiptBirth},
    raw_span_wire,
    record_wire::{
        self, CheckedRecordRange, Header, RecordKind, INTEGRITY_TRAILER_V2_LEN, RECORD_FOOTER_LEN,
        RECORD_FORMAT_VERSION, RECORD_HEADER_LEN, RECORD_HEADER_LEN_U64,
    },
    unsupported, Member,
};
use kernel::{alloc::KBox, error::code, prelude::*};

const MAX_RECEIPT_BYTES: usize = 64 * 1024;

pub(crate) fn corrupt(at: u64, reason: &str) -> Error {
    pr_err!("ordinary member: {} at {}\n", reason, at);
    dirty()
}

/// Reserve private scratch before deriving the same birth used by Store.
#[inline(never)]
pub(crate) fn selected_receipt_birth(
    sequence: u64, parent: u64, roster_prepared: bool, payload: &[u8],
) -> Result<ReceiptBirth> {
    let mut scratch = KBox::<[[u32; 8]; blake3::STREAM_FRONTIER_DEPTH]>::zeroed(GFP_KERNEL)?;
    let mut hash = blake3::new_derive_key_with_scratch(raw_receipt_wire::RECEIPT_BIRTH_CONTEXT, &mut scratch);
    raw_receipt_wire::receipt_birth_transcript(|bytes| { hash.update(bytes); }, sequence, parent, roster_prepared, payload);
    Ok(ReceiptBirth { sequence, digest: *hash.finalize().as_bytes() })
}

// The two exact transcripts fork the unchanged, pending first block.
// Reserving the frontier must succeed before producing either digest.
#[inline(never)]
pub(crate) fn production_digests(
    record: Header,
    header: &[u8; RECORD_HEADER_LEN],
    payload: &[u8],
    footer: &[u8; RECORD_FOOTER_LEN],
) -> Result<([u8; 32], [u8; 32])> {
    const PUT: blake3::FixedDeriveContext =
        blake3::FixedDeriveContext::new(record_wire::DOMAIN_CONTEXT_PUT_RECORD);
    const DELETE: blake3::FixedDeriveContext =
        blake3::FixedDeriveContext::new(record_wire::DOMAIN_CONTEXT_DELETE_RECORD);
    let context = match record.kind {
        RecordKind::Put => PUT,
        RecordKind::Delete | RecordKind::Retire => DELETE,
    };
    let mut scratch = KBox::<[[u32; 8]; blake3::STREAM_FRONTIER_DEPTH]>::zeroed(GFP_KERNEL)?;
    let mut hasher = context.start(&mut scratch);
    record_wire::integrity_prefix(|bytes| hasher.update(bytes), record);
    let body = {
        // The wire prefix is 60 bytes. Fail instead of using a fork if a
        // future format no longer fits in the pending first block.
        let mut fork = hasher.fork_pending_first_block().ok_or_else(unsupported)?;
        fork.update(payload);
        *fork.finalize().as_bytes()
    };
    record_wire::integrity_record_suffix(|bytes| hasher.update(bytes), &body, header, payload, footer);
    Ok((body, *hasher.finalize().as_bytes()))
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
    let at = range.integrity_trailer_offset.ok_or(dirty())?;
    let mut trailer = [0; INTEGRITY_TRAILER_V2_LEN];
    member.read_exact(at, &mut trailer)?;
    verify_trailer(record, header, range, footer, payload, &trailer)
}

#[inline(never)]
fn verify_trailer(
    record: Header,
    header: &[u8; RECORD_HEADER_LEN],
    range: CheckedRecordRange,
    footer: &[u8; RECORD_FOOTER_LEN],
    payload: &[u8],
    bytes: &[u8; INTEGRITY_TRAILER_V2_LEN],
) -> Result<()> {
    const CHECKSUM: blake3::FixedDeriveContext =
        blake3::FixedDeriveContext::new(record_wire::PAYLOAD_CHECKSUM_CONTEXT);
    let material = CHECKSUM.material(payload);
    let checksum = u64::from_le_bytes(material[..8].try_into().map_err(|_| dirty())?);
    if checksum != record.payload_checksum {
        return Err(corrupt(range.payload_offset, "payload checksum mismatch"));
    }
    let at = range.integrity_trailer_offset.ok_or(dirty())?;
    let trailer = record_wire::decode_trailer(bytes)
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
    let (body, full) = production_digests(record, header, payload, footer)?;
    if body != trailer.payload_digest {
        return Err(corrupt(at + 16, "payload digest mismatch"));
    }
    if full != trailer.record_digest {
        return Err(corrupt(at + 48, "record digest mismatch"));
    }
    Ok(())
}

pub(crate) fn read_receipt_choice(
    member: &Member,
    id: BlockStoreIdentity,
    write: bool,
) -> Result<Choice> {
    let copies = selector_copies(member, id)?;
    Ok(*selected_choices(&copies, write)?.0)
}

#[inline(never)]
fn selector_copies(member: &Member, id: BlockStoreIdentity) -> Result<KBox<[Option<Choice>; 3]>> {
    let mut copies = KBox::new([None; 3], GFP_KERNEL)?;
    let mut raw = KBox::<[u8; raw_receipt_wire::LEN]>::zeroed(GFP_KERNEL)?;
    for (offset, copy) in raw_receipt_wire::OFFSETS.into_iter().zip(copies.iter_mut()) {
        member.read_exact(offset, &mut raw[..])?;
        *copy = Choice::decode(*raw, id);
    }
    Ok(copies)
}

#[inline(never)]
fn selected_choices(
    copies: &[Option<Choice>; 3], write: bool,
) -> Result<(&Choice, Option<&Choice>)> {
    let choice = raw_receipt_wire::select(copies)
        .map_err(|_| corrupt(raw_receipt_wire::OFFSETS[0], "no consistent receipt choice"))?;
    if write && !copies.iter().all(|copy| copy.as_ref() == Some(choice)) {
        return Err(unsupported());
    }
    let prepared = copies[raw_receipt_wire::WITNESS].as_ref().filter(|w| {
        copies[..2].iter().all(|copy| copy.as_ref() == Some(choice))
            && w.receipt.is_some() && w.receipt != choice.receipt
            && w.intent == choice.intent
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
    fn decode(copies: &[Option<Choice>; 3]) -> Option<Self> {
        let next = copies[raw_receipt_wire::WITNESS]?;
        let first = copies[next.first_normal()]?;
        let old = copies[next.first_normal() ^ 1]?;
        old.receipt?;
        next.receipt?;
        if old.receipt == next.receipt {
            return None;
        }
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
        if *selector_copies(member, held.id)? != self.copies.expected() {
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
        if *selector_copies(member, held.id)? != [Some(self.copies.next); 3] {
            return Err(dirty());
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum FilesystemIntentRepair {
    Witnessed(IntentRepair),
    MissingWitness,
}

pub(super) struct SplitInventory {
    copies: [[u8; raw_span_wire::SELECTOR_LEN]; 2],
    winner: usize,
    choice: Choice,
    stop: u64,
    stop_header: [u8; RECORD_HEADER_LEN],
}

// Authority and inventory come from the same held member and selected
// birth. Keep them together; a dataset decoder must not reopen by path or
// combine this root with the index of another selection.
pub(crate) struct VerifiedPoolRoot<'a> {
    pub(crate) member: &'a Member,
    pub(crate) id: BlockStoreIdentity,
    pub(crate) epoch: u64,
    pub(crate) index: Index,
    pub(crate) intent: Option<raw_receipt_wire::IntentBound>,
    pub(crate) end: u64,
    pub(crate) canonical_receipt_key: [u8; 32],
    pub(crate) reserved: u64,
    pub(crate) next: u64,
    pub(crate) bytes: KVVec<u8>,
    pub(crate) write: Option<WriteCursor>,
    // Exact bytes at the first header of a selected empty inventory window.
    // Used only to install a stop after authenticated filesystem admission.
    pub(crate) empty_window_header: Option<[u8; RECORD_HEADER_LEN]>,
    pub(super) abandoned_overwrite_stop: Option<u64>,
    pub(crate) prepared: Option<PreparedRoot>,
    pub(crate) intent_repair: Option<FilesystemIntentRepair>,
    pub(super) split_inventory: Option<KBox<SplitInventory>>,
}

impl VerifiedPoolRoot<'_> {
    pub(crate) fn has_split_inventory(&self) -> bool {
        self.split_inventory.is_some()
    }

    /// The exclusive writer authenticates its named graph before calling.
    /// No append cursor exists yet, and repair never writes the replay tail.
    #[inline(never)]
    pub(crate) fn repair_split_inventory(&self, started: &mut bool) -> Result<()> {
        let repair = self.split_inventory.as_ref().ok_or_else(dirty)?;
        let member = self.member;
        let mate = repair.winner ^ 1;
        let offset = |slot| raw_receipt_wire::SPAN_SELECTOR + slot as u64 * raw_receipt_wire::ALIGN;
        let mut read = [0; raw_span_wire::SELECTOR_LEN];
        if self.write.is_some() || self.intent.is_some() || self.prepared.is_some()
            || self.intent_repair.is_some() || self.empty_window_header.is_some()
        {
            return Err(dirty());
        }
        for at in raw_receipt_wire::OFFSETS {
            member.evict_readback(at, raw_receipt_wire::LEN)?;
        }
        if *selector_copies(member, self.id)? != [Some(repair.choice); 3] {
            return Err(dirty());
        }
        member.evict_readback(repair.stop, RECORD_HEADER_LEN)?;
        let mut stop = [0; RECORD_HEADER_LEN];
        member.read_exact(repair.stop, &mut stop)?;
        if stop != repair.stop_header { return Err(dirty()); }
        for (i, copy) in repair.copies.iter().enumerate() {
            member.evict_readback(offset(i), read.len())?;
            member.read_exact(offset(i), &mut read)?;
            if read != *copy { return Err(dirty()); }
        }
        let next = repair.copies[repair.winner];
        *started = true;
        member.commit_sector(offset(mate), &next)?;
        for i in [mate, repair.winner] {
            member.evict_readback(offset(i), read.len())?;
            member.read_exact(offset(i), &mut read)?;
            if read != next { return Err(dirty()); }
        }
        Ok(())
    }

    /// Read-only admission can only quote capacity; it has no reusable
    /// writer credit and must estimate from the cold durable ceiling.
    pub(crate) fn first_placement_generation(&self) -> Result<u64> {
        let last = self.write.as_ref().map_or(self.reserved, |w| w.last_used_generation);
        if last > self.reserved {
            return Err(dirty());
        }
        last.checked_add(1).ok_or(code::EOVERFLOW)
    }

    /// Call after the filesystem has authenticated its entire selected view.
    /// The one surviving selecting normal is never overwritten by repair.
    #[inline(never)]
    pub(crate) fn repair_intent_choice(&mut self, started: &mut bool) -> Result<()> {
        let Some(repair) = self.intent_repair.as_ref() else { return Ok(()); };
        if self.prepared.is_some() {
            return Err(dirty());
        }
        let FilesystemIntentRepair::Witnessed(repair) = repair else {
            self.restore_missing_witness(started)?;
            self.intent_repair = None;
            return Ok(());
        };
        if *selector_copies(self.member, self.id)? != repair.expected() {
            return Err(dirty());
        }
        if let Some(stop) = self.abandoned_overwrite_stop {
            let cursor = self.write.as_ref().ok_or(code::EROFS)?;
            if repair.rewrite_slot != raw_receipt_wire::WITNESS || cursor.stop != stop {
                return Err(dirty());
            }
            // A durable zero header makes the old cursor safe to reuse.
            // Until then a surviving witness lets the repair retry.
            *started = true;
            self.member.write_exact(stop, &[0; RECORD_HEADER_LEN])?;
            self.member.sync()?;
            self.member.evict_readback(stop, RECORD_HEADER_LEN)?;
            super::publish::zero_tail(self.member, stop)?;
        }
        *started = true;
        let bytes = repair.selected.encode(self.id);
        self.member.write_exact(raw_receipt_wire::OFFSETS[repair.rewrite_slot], &bytes)?;
        self.member.sync()?;
        if *selector_copies(self.member, self.id)? != [Some(repair.selected); 3] {
            return Err(dirty());
        }
        self.intent_repair = None;
        self.abandoned_overwrite_stop = None;
        Ok(())
    }

    #[inline(never)]
    fn restore_missing_witness(&self, started: &mut bool) -> Result<()> {
        let cursor = self.write.as_ref().ok_or(code::EROFS)?;
        let bound = cursor.choice.intent.as_ref().ok_or_else(dirty)?;
        if self.abandoned_overwrite_stop.is_some() || cursor.stop != bound.end
            || *selector_copies(self.member, self.id)? != [Some(cursor.choice), Some(cursor.choice), None]
        {
            return Err(dirty());
        }
        // Unlike the witnessed suffix repair, do not manufacture a stop.
        // Full replay already found it; reread it from the exclusive member.
        self.member.evict_readback(cursor.stop, RECORD_HEADER_LEN)?;
        super::publish::zero_tail(self.member, cursor.stop)?;
        let at = raw_receipt_wire::OFFSETS[raw_receipt_wire::WITNESS];
        let bytes = cursor.choice.encode(self.id);
        *started = true;
        self.member.write_exact(at, &bytes)?;
        self.member.sync()?;
        self.member.evict_readback(at, bytes.len())?;
        if *selector_copies(self.member, self.id)? != [Some(cursor.choice); 3] {
            return Err(dirty());
        }
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn initialize_empty_window(&mut self, started: &mut bool) -> Result<()> {
        let Some(expected) = self.empty_window_header else { return Ok(()); };
        let cursor = self.write.as_ref().ok_or(code::EROFS)?;
        if cursor.choice.intent.is_some() || self.prepared.is_some() || self.intent_repair.is_some()
            || *selector_copies(self.member, self.id)? != [Some(cursor.choice); 3]
        {
            return Err(dirty());
        }
        let span = cursor.span.encode(self.id);
        let mut copy = [0; raw_span_wire::SELECTOR_LEN];
        for at in [raw_receipt_wire::SPAN_SELECTOR, raw_receipt_wire::SPAN_SELECTOR + raw_receipt_wire::ALIGN] {
            self.member.read_exact(at, &mut copy)?;
            if copy != span { return Err(dirty()); }
        }
        let mut actual = [0; RECORD_HEADER_LEN];
        self.member.read_exact(cursor.stop, &mut actual)?;
        if actual != expected { return Err(dirty()); }
        *started = true;
        self.member.write_exact(cursor.stop, &[0; RECORD_HEADER_LEN])?;
        self.member.sync()?;
        super::publish::zero_tail(self.member, cursor.stop)?;
        self.empty_window_header = None;
        Ok(())
    }

    pub(crate) fn objects(&self) -> Objects<'_> {
        Objects {
            index: &self.index,
            intent: self.intent.as_ref(),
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
    // Cold admission burns the entire durable reservation. Only warm
    // admission under the same claim may carry a lower verified value.
    pub(super) last_used_generation: u64,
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
    if selected_receipt_birth(
        record.sequence, parent, record.raw_receipt_prepared, payload.as_slice(),
    )? != birth
    {
        return Err(corrupt(
            range.payload_offset,
            "selected receipt birth digest mismatch",
        ));
    }
    Ok((payload, range.payload_offset))
}

#[inline(never)]
pub(super) fn read_inventory_put(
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
) -> Result<KBox<VerifiedPoolRoot<'a>>> {
    admit(member, pool, write, false, false)
}

/// Native block attach admits a split detached delta for exact mate repair
/// only after the volume graph has been verified under its exclusive claim.
#[allow(dead_code)] // The filesystem carrier has its own admission policy.
pub(crate) fn admit_volume_writer<'a>(member: &'a Member, pool: &str) -> Result<KBox<VerifiedPoolRoot<'a>>> {
    admit(member, pool, true, false, true)
}

/// A writable filesystem import may hold an exact prepared candidate, but
/// it cannot append until the dataset-specific mount completes recovery.
pub(crate) fn admit_filesystem_writer<'a>(
    member: &'a Member,
    pool: &str,
) -> Result<KBox<VerifiedPoolRoot<'a>>> {
    admit(member, pool, true, true, false)
}

/// A new native filesystem owner may hold a positively identified split
/// empty inventory, but does not get its writable cursor until named repair.
#[allow(dead_code)] // Not a native block admission mode.
pub(crate) fn admit_filesystem_open<'a>(
    member: &'a Member,
    pool: &str,
) -> Result<KBox<VerifiedPoolRoot<'a>>> {
    admit(member, pool, true, true, true)
}

struct ReceiptSelection {
    choice: Choice,
    prepared: Option<Choice>,
    repair: Option<PreparedCopies>,
    intent_repair: Option<FilesystemIntentRepair>,
    witnessed_suffix: Option<raw_receipt_wire::WitnessedSuffix>,
    settled: bool,
}

// Decode and reconcile the same three copies before the replay frame is live.
#[inline(never)]
fn classify_receipt(
    member: &Member, id: BlockStoreIdentity, write: bool, allow_prepared: bool,
) -> Result<KBox<ReceiptSelection>> {
    let copies = selector_copies(member, id)?;
    if allow_prepared {
        if let Some(repair) = classify_repair(&copies)? {
            return Ok(repair);
        }
    }
    let (choice, prepared) = selected_choices(&copies, write)?;
    let mut selected = receipt_selection(&copies, choice, prepared, None, None)?;
    if !write && prepared.is_none() {
        selected.witnessed_suffix = raw_receipt_wire::witnessed_suffix(&copies);
    }
    Ok(selected)
}

// Read-only admission has no repair scratch. Keep each writable repair
// classifier out of the replay and ordinary selector frames as well.
#[inline(never)]
fn classify_repair(copies: &[Option<Choice>; 3]) -> Result<Option<KBox<ReceiptSelection>>> {
    if let Some(repair) = PreparedCopies::decode(copies) {
        return receipt_selection(copies, &repair.old, Some(&repair.next), Some(&repair), None)
            .map(Some);
    }
    if let Some(repair) = IntentRepair::decode(copies) {
        let mut selected = receipt_selection(copies, &repair.selected, None, None,
            Some(FilesystemIntentRepair::Witnessed(repair)))?;
        // The same exact roster authorizes both the bounded replay and the
        // later repair. The mounted filesystem still authenticates the old
        // root before it may clear this witness or publish a replacement.
        selected.witnessed_suffix = raw_receipt_wire::witnessed_suffix(copies);
        return Ok(Some(selected));
    }
    if let [Some(a), Some(b), None] = copies {
        if a == b && a.intent.as_ref().zip(a.receipt.as_ref())
            .is_some_and(|(bound, birth)| birth.sequence < bound.head_sequence)
        {
            return receipt_selection(copies, a, None, None, Some(FilesystemIntentRepair::MissingWitness))
                .map(Some);
        }
    }
    Ok(None)
}

#[inline(never)]
fn receipt_selection(
    copies: &[Option<Choice>; 3], choice: &Choice, prepared: Option<&Choice>,
    repair: Option<&PreparedCopies>, intent_repair: Option<FilesystemIntentRepair>,
) -> Result<KBox<ReceiptSelection>> {
    let settled = copies.iter().all(|copy| copy.as_ref() == Some(choice));
    let result = KBox::new_uninit(GFP_KERNEL)?;
    Ok(result.write(ReceiptSelection {
        choice: *choice,
        prepared: prepared.copied(),
        repair: repair.copied(),
        intent_repair,
        witnessed_suffix: None,
        settled,
    }))
}

struct Replay {
    records: usize,
    stop: u64,
    abandoned_overwrite_stop: Option<u64>,
    empty_window_header: Option<[u8; RECORD_HEADER_LEN]>,
    next: u64,
    found: Option<(KVVec<u8>, u64)>,
    paired_append: Option<(Header, CheckedRecordRange)>,
    prepared_append: Option<(Header, CheckedRecordRange)>,
}

#[inline(never)]
fn scan_replay(
    member: &Member, scan: &checkpoint::Scan, index: &mut Index,
    birth: ReceiptBirth, prepared_birth: Option<ReceiptBirth>,
    root_key: [u8; 32], key: [u8; 32], intent: Option<&raw_receipt_wire::IntentBound>,
    scan_limit: u64, write: bool, discard: Option<(raw_receipt_wire::WitnessedSuffix, u64, bool)>,
    read_only_split_base: bool,
) -> Result<KBox<Replay>> {
    let intent_key = if let Some(bound) = intent {
        let span = scan.selection;
        if !bound.fits_span(span.generation, &span.tip.digest, scan.start, scan.end, scan.next) {
            return Err(corrupt(scan.start, "selected intent does not belong to the active raw span"));
        }
        Some(pool_keys_wire::ordinary_intent_head_key(bound.dataset))
    } else {
        None
    };
    let mut confirmed_head = None;
    let mut records = scan.rows;
    let mut active_stop = None;
    let mut empty_window_header = None;
    let mut sequence = scan.next;
    let mut found = None;
    let mut header = [0; RECORD_HEADER_LEN];
    let mut footer = [0; RECORD_FOOTER_LEN];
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
            if (sealed && at == end) || (!sealed && discard.is_some_and(|(_, stop, _)| stop == at)) {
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
            let decoded = record_wire::decode_header(&header, || Some(key));
            if !sealed && scan.epoch != 0 && (scan.settled || scan.metadata.len() > 1) && at == scan.start
                && scan.receipt.is_some() && intent.is_none() && prepared_birth.is_none()
                && decoded.as_ref().map_or(true, |r| r.raw_window_epoch != scan.epoch)
            {
                // Userspace can select a reusable inventory without clearing
                // all stale bytes. Its verified inventory supplies the receipt
                // and exact next sequence. Never skip a current-epoch record,
                // a record in a sealed run, or any byte required by an intent.
                empty_window_header = Some(header);
                break;
            }
            if read_only_split_base && !sealed && at == scan.start
                && record_wire::observed_window_epoch(&header) != scan.epoch
            {
                // The linked full choice has crossed only its first
                // selecting write. It cannot have acknowledged an append
                // in the new epoch. Keep even a damaged current-epoch
                // header on the ordinary fail-closed path.
                empty_window_header = Some(header);
                break;
            }
            if records == MAX_RECORDS {
                return Err(unsupported());
            }
            records += 1;
            let record = decoded.map_err(|_| corrupt(at, "invalid header before raw terminator"))?;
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
            if let Some(bound) = intent.filter(|bound| !sealed && at < bound.end) {
                if range.end_offset > bound.end {
                    return Err(corrupt(at, "raw record crosses selected intent end"));
                }
                if range.end_offset == bound.end {
                    if record.kind != RecordKind::Put || Some(record.key) != intent_key
                        || record.sequence != bound.head_sequence || record.payload_len != 8
                    {
                        return Err(corrupt(at, "wrong frame at selected intent end"));
                    }
                    confirmed_head = Some(checked_intent_count(member, record, range)?);
                }
            }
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
    if let Some(bound) = intent {
        let count = confirmed_head.ok_or_else(|| corrupt(at, "raw stream stopped before selected intent end"))?;
        let width = verify_intent_prefix(member, index, key, scan.start, bound, count)?;
        if discard.is_some_and(|(suffix, stop, writable)| at != stop || !suffix.accepts_width(width, writable)) {
            return Err(corrupt(at, "staged suffix does not follow the verified intent width"));
        }
        if write && width == raw_receipt_wire::APPEND_INTENT_ENTRY_BYTES {
            return Err(unsupported());
        }
    }
    let abandoned_overwrite_stop = discard.and_then(|(_, stop, writable)| writable.then_some(stop));
    let result = KBox::new_uninit(GFP_KERNEL)?;
    Ok(result.write(Replay { records, stop: at, abandoned_overwrite_stop, empty_window_header, next: sequence,
        found, paired_append, prepared_append }))
}

#[inline(never)]
fn admit<'a>(
    member: &'a Member,
    pool: &str,
    write: bool,
    allow_prepared: bool,
    allow_split: bool,
) -> Result<KBox<VerifiedPoolRoot<'a>>> {
    let (id, epoch, limit) = member.clean_identity(pool)?;
    let selected = classify_receipt(member, id, write, allow_prepared)?;
    let mut index = Index::new();
    let (scan, mut replay) = replay_selected(member, id, limit, write, allow_split, allow_prepared, &selected, &mut index)?;
    verify_selected_root(
        member, id, epoch, limit, write, allow_prepared, &selected, &scan, &mut replay, index,
    )
}

// Keep the receipt reconciliation, replay, and root verification frames
// disjoint. Both native carriers enter this path from bounded kernel stacks.
#[inline(never)]
fn replay_selected(
    member: &Member,
    id: BlockStoreIdentity,
    limit: u64,
    write: bool,
    allow_split: bool,
    allow_prepared: bool,
    selected: &ReceiptSelection,
    index: &mut Index,
) -> Result<(checkpoint::Scan, KBox<Replay>)> {
    let choice = &selected.choice;
    let prepared_birth = selected.prepared.and_then(|candidate| candidate.receipt);
    let birth = choice
        .receipt
        .ok_or_else(|| corrupt(raw_receipt_wire::OFFSETS[0], "no selected receipt birth"))?;
    let root_key = pool_keys_wire::canonical_root_key();
    let key = pool_keys_wire::placement_receipt_key(root_key);
    let scan = checkpoint::select(
        member,
        limit,
        id,
        key,
        birth.sequence,
        !write || selected.settled || matches!(selected.intent_repair, Some(FilesystemIntentRepair::Witnessed(_))),
        Some(&mut *index),
        None,
    )?;
    if write && !scan.settled && (!allow_split || !selected.settled || choice.intent.is_some()
        || selected.prepared.is_some() || selected.intent_repair.is_some()
        || scan.epoch == 0 || !scan.sealed.is_empty()
        || (scan.metadata.len() <= 1 && (!allow_prepared || scan.receipt.is_none() || scan.paired_root.is_none())))
    {
        return Err(unsupported());
    }
    let scan_limit = scan.end.min(scan.start.saturating_add(2 * raw_span_wire::TARGET));
    let discard = selected.witnessed_suffix.and_then(|suffix| {
        Some((suffix, suffix.provisional_stop(scan_limit, write)?, write))
    });
    let read_only_split_base = !write && scan.linked_first_full_copy && !scan.settled
        && scan.sealed.is_empty() && scan.epoch == scan.selection.generation
        && scan.receipt.is_some() && scan.paired_root.is_some() && selected.settled
        && choice.intent.is_none() && selected.prepared.is_none() && selected.intent_repair.is_none()
        && selected.witnessed_suffix.is_none();
    let replay = scan_replay(member, &scan, index, birth, prepared_birth,
        root_key, key, choice.intent.as_ref(), scan_limit, write, discard, read_only_split_base)?;
    Ok((scan, replay))
}

#[inline(never)]
fn verify_selected_root<'a>(
    member: &'a Member,
    id: BlockStoreIdentity,
    epoch: u64,
    limit: u64,
    write: bool,
    allow_prepared: bool,
    selected: &ReceiptSelection,
    scan: &checkpoint::Scan,
    replay: &mut Replay,
    index: Index,
) -> Result<KBox<VerifiedPoolRoot<'a>>> {
    let choice = &selected.choice;
    let birth = choice.receipt.ok_or_else(dirty)?;
    let prepared_birth = selected.prepared.and_then(|candidate| candidate.receipt);
    let root_key = pool_keys_wire::canonical_root_key();
    let key = pool_keys_wire::placement_receipt_key(root_key);
    let reservation_key = pool_keys_wire::generation_high_water_key();
    let serial = !scan.sealed.is_empty();
    let scan_limit = scan.end.min(scan.start.saturating_add(2 * raw_span_wire::TARGET));
    let at = replay.stop;
    let sequence = replay.next;
    // Refuse a live deletion journal. A fully checked removal of the
    // handoff record clears it, as in the ordinary raw Store index.
    if index.has_pending_deletions() {
        pr_info!("ordinary member: live Pool deletion journal needs recovery\n");
        return Err(unsupported());
    }
    let (receipt, receipt_at) =
        replay.found.take().ok_or_else(|| corrupt(at, "selected receipt birth absent from framed replay"))?;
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
        if write && selected.prepared.is_some() {
            return Err(unsupported());
        }
        (record, range)
    } else if record.sequence > birth.sequence {
        if write && !allow_prepared {
            return Err(unsupported());
        }
        let witnessed =
            prepared_birth
                .zip(replay.prepared_append)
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
                if !checkpoint::checkpoint_digest_matches(&bytes, &proof.digest)? {
                    return Err(corrupt(
                        range.payload_offset,
                        "prepared Pool root digest disagrees",
                    ));
                }
                pending = Some(PreparedRoot {
                    bytes,
                    sequence: record.sequence,
                    placement: proof.generation,
                    copies: selected.repair.ok_or_else(dirty)?,
                    stop: at,
                });
            }
        } else if write || !scan.settled || serial || !selected.settled {
            return Err(corrupt(range.payload_offset, "unwitnessed newer Pool root"));
        }
        // Both normal choices and the witness may still agree on the old
        // birth after an unsuccessful prepare. Only read its verified pair;
        // the newer append can neither replace it nor authorize a writer.
        let paired = match (replay.paired_append, scan.paired_root) {
            // Adjacency is evidence for an append. A selected inventory
            // already binds the exact consecutive births; a fold may have
            // independently relocated their physical frames.
            (Some(pair), None) if pair.1.end_offset.checked_add(RECORD_HEADER_LEN_U64) == Some(receipt_at) => Some(pair),
            (None, Some(row)) => Some(read_inventory_put(member, key, row)?),
            _ => None,
        };
        paired.ok_or_else(|| corrupt(receipt_at, "selected Pool root pair is missing"))?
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
    if !checkpoint::checkpoint_digest_matches(&bytes, &authority.digest)? {
        return Err(corrupt(
            range.payload_offset,
            "Pool root digest disagrees with selected receipt",
        ));
    }
    let split_inventory = if write && !scan.settled {
        let detached = scan.metadata.len() > 1;
        if pending.is_some() || (!detached && (at != scan.start || sequence != scan.next
            || replay.records != scan.rows || replay.empty_window_header.is_some()
            || record.sequence.checked_add(1) != Some(birth.sequence)
            || range.end_offset.checked_add(RECORD_HEADER_LEN_U64) != Some(receipt_at)
            || !scan.paired_root.is_some_and(|row| row.start == range.payload_offset - RECORD_HEADER_LEN_U64)))
        {
            return Err(unsupported());
        }
        Some(check_split_inventory(member, id, limit, scan, *choice, at,
            replay.empty_window_header.unwrap_or([0; RECORD_HEADER_LEN]))?)
    } else { None };
    let write = if write && pending.is_none() && split_inventory.is_none() {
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
            choice: *choice,
            window_epoch: scan.epoch,
            span: scan.selection,
            stop: at,
            append_end,
            space_end: scan.end,
            records: replay.records,
            last_used_generation: reserved,
        })
    } else {
        None
    };
    if matches!(selected.intent_repair, Some(FilesystemIntentRepair::MissingWitness))
        && (write.is_none() || replay.empty_window_header.is_some()
            || !choice.intent.as_ref().is_some_and(|bound| bound.end == replay.stop))
    {
        return Err(unsupported());
    }
    let abandoned_overwrite_stop = write.as_ref().and(replay.abandoned_overwrite_stop);
    if write.is_some() && selected.witnessed_suffix.is_some_and(|suffix| {
        suffix.provisional_stop(u64::MAX, true).is_some() && abandoned_overwrite_stop.is_none()
    }) {
        return Err(dirty());
    }
    let verified = KBox::new_uninit(GFP_KERNEL)?;
    Ok(verified.write(VerifiedPoolRoot {
        member,
        id,
        epoch,
        index,
        intent: choice.intent,
        end: limit,
        canonical_receipt_key: key,
        reserved,
        next: sequence,
        bytes,
        write,
        // The split ticket already holds the exact stop image. A later
        // settled admission can initialize the empty window if necessary.
        empty_window_header: if split_inventory.is_none() { replay.empty_window_header } else { None },
        abandoned_overwrite_stop,
        prepared: pending,
        intent_repair: selected.intent_repair,
        split_inventory,
    }))
}

// The ordinary checkpoint reader already checked the complete inventory.
// Bind its selection to the exact two images, including the direct parent,
// before returning a plan that can write only the older image's slot.
#[inline(never)]
fn check_split_inventory(
    member: &Member, id: BlockStoreIdentity, limit: u64, scan: &checkpoint::Scan,
    choice: Choice, stop: u64, stop_header: [u8; RECORD_HEADER_LEN],
) -> Result<KBox<SplitInventory>> {
    use raw_span_wire::{Chain, Selector, Step, SELECTOR_LEN};
    let base = raw_receipt_wire::SPAN_SELECTOR;
    let align = raw_receipt_wire::ALIGN;
    let mut copies = [[0; SELECTOR_LEN]; 2];
    for (i, copy) in copies.iter_mut().enumerate() {
        member.read_exact(base + i as u64 * align, copy)?;
    }
    if scan.split_copies.as_ref().is_none_or(|observed| **observed != copies) {
        return Err(dirty());
    }
    let decoded = copies.each_ref().map(|copy| Selector::decode(copy, id));
    let (next, parent) = raw_span_wire::select_pair(decoded)
        .map_err(|why| corrupt(base, why))?.ok_or_else(dirty)?;
    if next != scan.selection || decoded == [Some(next); 2] { return Err(dirty()); }
    let winner = decoded.iter().position(|copy| *copy == Some(next)).ok_or_else(dirty)?;
    let mut chain = Chain::new(id, next, parent, limit);
    let at = chain.descriptor_offset().map_err(|why| corrupt(base, why))?.ok_or_else(dirty)?;
    let mut descriptor = [0; raw_span_wire::DESCRIPTOR_LEN];
    member.read_exact(at, &mut descriptor)?;
    let valid = match chain.step(&descriptor).map_err(|why| corrupt(at, why))? {
        Step::Inventory { start, end, metadata_end, .. } => {
            parent.is_some() && next.first_copy_offset() == base + winner as u64 * align
                && start == stop && end == scan.end && scan.metadata.len() == 1
                && scan.metadata.first().is_some_and(|r| r.start == at && r.end == metadata_end)
        }
        Step::Delta { metadata_end, .. } => scan.metadata.len() > 1
            && (scan.start..scan.end).contains(&stop)
            && scan.metadata.iter().any(|r| r.start < at && r.end == metadata_end),
        Step::Sealed { .. } => false,
    };
    if !valid { return Err(dirty()); }
    Ok(KBox::new(SplitInventory { copies, winner, choice, stop, stop_header }, GFP_KERNEL)?)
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

    fn verify(&self, record: Header, range: CheckedRecordRange, payload: &[u8]) -> Result<()> {
        record_wire::decode_footer(&self.footer, record)
            .map_err(|_| corrupt(range.footer_offset, "invalid record footer"))?;
        verify_trailer(record, &self.header, range, &self.footer, payload, &self.trailer)
    }

    fn read_frame(&mut self, member: &Member, range: CheckedRecordRange) -> Result<()> {
        member.read_exact(range.payload_offset - RECORD_HEADER_LEN_U64, &mut self.header)?;
        member.read_exact(range.footer_offset, &mut self.footer)
    }

    pub(crate) fn selected_body<'a>(
        &self, member: &Member, layout: PlainFrame, workspace: &'a mut [u8],
    ) -> Result<&'a [u8]> {
        let frame = workspace.get_mut(..layout.total).ok_or(code::EIO)?;
        // A short transfer can leave an old suffix in the workspace.
        // Inspect no bytes unless the entire exact interval was filled.
        member.read_exact(layout.at, frame)?;
        if frame[..RECORD_HEADER_LEN] != self.header
            || frame[layout.end..layout.trailer] != self.footer
            || frame[layout.trailer..] != self.trailer
        {
            return Err(corrupt(layout.at + RECORD_HEADER_LEN_U64, "selected record envelope changed"));
        }
        Ok(&frame[RECORD_HEADER_LEN..layout.end])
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
    // Coalesce only a bounded frame at the already checked exact offsets.
    // A transfer error supplies no bytes; try the split reads instead. An
    // integrity error is not retried and cannot select a different object.
    if len <= 1024 {
        if let Some(frame) = read_small_frame(member, record, range, len)? {
            return Ok(frame);
        }
    }
    let mut envelope = RecordEnvelope::EMPTY;
    envelope.read_frame(member, range)?;
    let mut payload = KVVec::from_elem(0u8, len, GFP_KERNEL)?;
    member.read_exact(range.payload_offset, &mut payload)?;
    member.read_exact(range.integrity_trailer_offset.ok_or(dirty())?, &mut envelope.trailer)?;
    envelope.verify(record, range, &payload)?;
    Ok((payload, envelope))
}

#[derive(Clone, Copy)]
pub(crate) struct PlainFrame {
    at: u64,
    end: usize,
    trailer: usize,
    total: usize,
}

impl PlainFrame {
    pub(crate) fn len(self) -> usize {
        self.total
    }

    pub(crate) fn new(range: CheckedRecordRange, len: usize) -> Result<Self> {
        let at = range.payload_offset.checked_sub(RECORD_HEADER_LEN_U64).ok_or(dirty())?;
        let end = RECORD_HEADER_LEN.checked_add(len).ok_or(dirty())?;
        let trailer = end.checked_add(RECORD_FOOTER_LEN).ok_or(dirty())?;
        let total = trailer.checked_add(INTEGRITY_TRAILER_V2_LEN).ok_or(dirty())?;
        if at.checked_add(end as u64) != Some(range.payload_end_offset)
            || range.payload_end_offset != range.footer_offset
            || at.checked_add(trailer as u64) != range.integrity_trailer_offset
            || at.checked_add(total as u64) != Some(range.end_offset)
        {
            return Err(dirty());
        }
        Ok(Self { at, end, trailer, total })
    }
}

#[inline(never)]
fn read_small_frame(
    member: &Member,
    record: Header,
    range: CheckedRecordRange,
    len: usize,
) -> Result<Option<(KVVec<u8>, RecordEnvelope)>> {
    let PlainFrame { at, end, trailer, total } = PlainFrame::new(range, len)?;
    let Ok(mut frame) = KVVec::from_elem(0u8, total, GFP_KERNEL) else { return Ok(None) };
    if member.read_exact(at, &mut frame).is_err() {
        return Ok(None);
    }
    let mut envelope = RecordEnvelope::EMPTY;
    envelope.header.copy_from_slice(&frame[..RECORD_HEADER_LEN]);
    envelope.footer.copy_from_slice(&frame[end..trailer]);
    envelope.trailer.copy_from_slice(&frame[trailer..]);
    envelope.verify(record, range, &frame[RECORD_HEADER_LEN..end])?;
    frame.copy_within(RECORD_HEADER_LEN..end, 0);
    frame.truncate(len);
    Ok(Some((frame, envelope)))
}

#[inline(never)]
fn checked_intent_count(member: &Member, record: Header, range: CheckedRecordRange) -> Result<u64> {
    let payload = read_plain(member, record, range, 8)?;
    let count = u64::from_le_bytes(payload.as_slice().try_into().map_err(|_| dirty())?);
    if !(1..=raw_receipt_wire::MAX_INTENT_ROWS).contains(&count) {
        return Err(corrupt(range.payload_offset, "selected intent head count is out of bounds"));
    }
    Ok(count)
}

#[inline(never)]
fn verify_intent_prefix(
    member: &Member, index: &Index, receipt: [u8; 32], start: u64,
    bound: &raw_receipt_wire::IntentBound, count: u64,
) -> Result<u64> {
    let bad = || corrupt(bound.end, "selected intent prefix identity differs");
    let first = raw_receipt_wire::intent_first_sequence(bound.head_sequence, count).ok_or_else(bad)?;
    let digest = |header, range, max| -> Result<[u8; 32]> {
        let (_, envelope) = read_checked_envelope(member, header, range, max)?;
        Ok(record_wire::decode_trailer(&envelope.trailer).map_err(|_| dirty())?.record_digest)
    };
    let mut prefix = [0; 32];
    let mut previous_end = None;
    let mut previous_entry_len = None;
    let head_key = pool_keys_wire::ordinary_intent_head_key(bound.dataset);
    for slot in 0..count {
        let (a, ar) = index.selected_intent(member, receipt, bound,
            pool_keys_wire::ordinary_intent_data_key(bound.dataset, slot))?.ok_or_else(bad)?;
        let (b, br) = index.selected_intent(member, receipt, bound,
            pool_keys_wire::ordinary_intent_entry_key(bound.dataset, slot))?.ok_or_else(bad)?;
        let sequence = first + 3 * slot;
        let at = ar.payload_offset - RECORD_HEADER_LEN_U64;
        if at < start || previous_end.is_some_and(|end| end != at)
            || ar.end_offset.checked_add(RECORD_HEADER_LEN_U64) != Some(br.payload_offset)
            || a.sequence != sequence || b.sequence != sequence + 1
            || !(1..=4096).contains(&a.payload_len)
        {
            return Err(bad());
        }
        let width = raw_receipt_wire::intent_entry_wire_width_at(slot, previous_entry_len, b.payload_len).ok_or_else(bad)?;
        let (end, c) = checked_historical_intent_head(member, receipt, br.end_offset, bound.end,
            head_key, b.raw_window_epoch, sequence + 2, slot + 1)?;
        prefix = raw_receipt_wire::extend_intent_prefix(prefix, digest(a, ar, 4096)?, digest(b, br, width)?, c);
        previous_end = Some(end);
        previous_entry_len = Some(b.payload_len);
    }
    if previous_end != Some(bound.end) || prefix != bound.prefix_digest {
        return Err(bad());
    }
    previous_entry_len.ok_or_else(bad)
}

#[inline(never)]
fn checked_historical_intent_head(
    member: &Member, receipt: [u8; 32], at: u64, end: u64, key: [u8; 32],
    epoch: u64, sequence: u64, count: u64,
) -> Result<(u64, [u8; 32])> {
    let bad = || corrupt(at, "invalid historical selected intent head");
    if at.checked_add(RECORD_HEADER_LEN_U64).is_none_or(|offset| offset > end) {
        return Err(bad());
    }
    let mut raw = [0; RECORD_HEADER_LEN];
    member.read_exact(at, &mut raw)?;
    let header = record_wire::decode_header(&raw, || Some(receipt)).map_err(|_| bad())?;
    if header.format_version != RECORD_FORMAT_VERSION || header.kind != RecordKind::Put
        || header.key != key || header.raw_window_epoch != epoch || header.sequence != sequence
        || header.payload_len != 8
    {
        return Err(bad());
    }
    let range = record_wire::checked_record_range(header.format_version, 8, at)
        .filter(|range| range.end_offset <= end).ok_or_else(bad)?;
    let (body, envelope) = read_checked_envelope(member, header, range, 8)?;
    if body.as_slice() != count.to_le_bytes() {
        return Err(bad());
    }
    let trailer = record_wire::decode_trailer(&envelope.trailer).map_err(|_| bad())?;
    Ok((range.end_offset, trailer.record_digest))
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
