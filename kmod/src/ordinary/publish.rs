// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Publish a prepared singleton graph under its selected ordinary Pool root.
use super::{
    dirty,
    frame::Frame,
    object::{Index, Objects, MAX_RECORDS},
    placement,
    placement_receipt_wire::{Prefix, ReceiptEncoder, Replay, ReplayTarget, Target},
    pool_keys_wire,
    pool_root_wire::{self, Dataset},
    raw_receipt_wire::{self, BlockStoreIdentity, Choice, WITNESS},
    raw_span_wire,
    receipt::{read_plain, read_selected_receipt, selected_receipt_birth, VerifiedPoolRoot, WriteCursor},
    record_wire as wire,
    replay_seal_wire,
    unsupported, Member,
};
use crate::blake3;
use kernel::{alloc::KBox, error::code, prelude::*};

#[derive(Clone, Copy)]
pub(crate) struct ObjectRef {
    pub(crate) key: [u8; 32],
    pub(crate) digest: [u8; 32],
}

pub(crate) struct NewObject {
    pub(crate) reference: ObjectRef,
    pub(crate) bytes: KVVec<u8>,
}

pub(crate) struct WriteBase {
    pub(crate) id: BlockStoreIdentity,
    pub(crate) placement_epoch: u64,
    pub(crate) window_epoch: u64,
    pub(crate) span: raw_span_wire::Selector,
    pub(crate) stop: u64,
    pub(crate) append_end: u64,
    pub(crate) member_end: u64,
    pub(crate) space_end: u64,
    pub(crate) next: u64,
    pub(crate) records: usize,
    pub(crate) choice: Choice,
    pub(crate) reference: Dataset,
    pub(crate) row: usize,
    pub(crate) frontier: usize,
    pub(crate) pool_root: KVVec<u8>,
    pub(crate) index: Index,
    pub(crate) reserved: u64,
    // Volatile within exclusive custody. On admission, skip every value
    // covered by the last authenticated on-media high-water mark.
    pub(crate) last_used_generation: u64,
}

impl WriteBase {
    /// Capture the exact row already resolved against the selected catalog.
    pub(crate) fn from_held(
        mut held: KBox<VerifiedPoolRoot<'_>>,
        row: usize,
        reference: Dataset,
    ) -> Result<Self> {
        if held.intent_repair.is_some() || held.empty_window_header.is_some() {
            return Err(dirty());
        }
        let write = held.write.as_ref().ok_or(code::EROFS)?;
        let last_used_generation = write.last_used_generation;
        if last_used_generation > held.reserved {
            return Err(dirty());
        }
        if write.choice.intent.is_some_and(|intent| intent.dataset != reference.id) {
            return Err(unsupported());
        }
        let root = pool_root_wire::Root::decode(&held.bytes).map_err(|_| dirty())?;
        let (row, frontier) = root
            .singleton_dataset_offsets(row, reference.kind)
            .ok_or_else(unsupported)?;
        if held.bytes[row..row + Dataset::LEN] != reference.encode() {
            return Err(dirty());
        }
        Ok(Self {
            id: held.id,
            placement_epoch: held.epoch,
            window_epoch: write.window_epoch,
            span: write.span,
            stop: write.stop,
            append_end: write.append_end,
            member_end: held.end,
            space_end: write.space_end,
            next: held.next,
            records: write.records,
            choice: write.choice,
            reference,
            row,
            frontier,
            pool_root: core::mem::take(&mut held.bytes),
            index: core::mem::replace(&mut held.index, Index::new()),
            reserved: held.reserved,
            last_used_generation,
        })
    }

    pub(crate) fn objects<'a>(&'a self, member: &'a Member) -> Objects<'a> {
        Objects {
            index: &self.index,
            intent: self.choice.intent.as_ref(),
            member,
            end: self.member_end,
            canonical_receipt_key: pool_keys_wire::placement_receipt_key(
                pool_keys_wire::canonical_root_key(),
            ),
            device: self.id.device_guid,
            epoch: self.placement_epoch,
            reserved: self.reserved,
        }
    }

    /// Re-enter admission without scanning historical records. Only a native
    /// mount that still owns the same member may pass a confirmed successor.
    /// Nothing but the publisher may have advanced this frontier since then.
    #[inline(never)]
    pub(crate) fn recycle<'a>(
        self,
        member: &'a Member,
        pool: &str,
    ) -> Result<KBox<VerifiedPoolRoot<'a>>> {
        self.check_frontier(member, pool)?;
        let verified = KBox::new_uninit(GFP_KERNEL)?;
        Ok(verified.write(VerifiedPoolRoot {
            member,
            id: self.id,
            epoch: self.placement_epoch,
            index: self.index,
            intent: self.choice.intent,
            end: self.member_end,
            canonical_receipt_key: pool_keys_wire::placement_receipt_key(
                pool_keys_wire::canonical_root_key(),
            ),
            reserved: self.reserved,
            next: self.next,
            bytes: self.pool_root,
            write: Some(WriteCursor {
                choice: self.choice,
                window_epoch: self.window_epoch,
                span: self.span,
                stop: self.stop,
                append_end: self.append_end,
                space_end: self.space_end,
                records: self.records,
                last_used_generation: self.last_used_generation,
            }),
            empty_window_header: None,
            abandoned_overwrite_stop: None,
            prepared: None,
            intent_repair: None,
            split_inventory: None,
        }))
    }

    #[inline(never)]
    fn check_frontier(&self, member: &Member, pool: &str) -> Result<()> {
        if member.clean_identity(pool)? != (self.id, self.placement_epoch, self.member_end) {
            return Err(dirty());
        }
        let expected = self.span.encode(self.id);
        let mut observed = [0; raw_span_wire::SELECTOR_LEN];
        for at in [
            raw_receipt_wire::SPAN_SELECTOR,
            raw_receipt_wire::SPAN_SELECTOR + raw_receipt_wire::ALIGN,
        ] {
            member.read_exact(at, &mut observed)?;
            if observed != expected {
                return Err(dirty());
            }
        }
        if self.span != raw_span_wire::Selector::GENESIS {
            let mut chain = raw_span_wire::Chain::new(self.id, self.span, None, self.member_end);
            loop {
                let offset = chain.descriptor_offset().map_err(|_| dirty())?.ok_or_else(dirty)?;
                let mut descriptor = [0; raw_span_wire::DESCRIPTOR_LEN];
                member.read_exact(offset, &mut descriptor)?;
                match chain.step(&descriptor).map_err(|_| dirty())? {
                    raw_span_wire::Step::Delta { .. } => continue,
                    raw_span_wire::Step::Inventory { start, end, epoch, .. }
                        if epoch == self.window_epoch && end == self.space_end
                            && (start..end).contains(&self.stop) => break,
                    _ => return Err(dirty()),
                }
            }
        }
        for slot in 0..raw_receipt_wire::OFFSETS.len() {
            verify_copy(member, slot, self.id, self.choice)?;
        }
        zero_tail(member, self.stop)?;
        self.check_receipt_and_reservation(member)
    }

    #[inline(never)]
    fn check_receipt_and_reservation(&self, member: &Member) -> Result<()> {
        let root_key = pool_keys_wire::canonical_root_key();
        let key = pool_keys_wire::placement_receipt_key(root_key);
        let birth = self.choice.receipt.ok_or_else(dirty)?;
        let (receipt, range) = self
            .index
            .current(member, self.stop, key, key)?
            .ok_or_else(dirty)?;
        if range.end_offset != self.stop || birth.sequence.checked_add(1) != Some(self.next) {
            return Err(dirty());
        }
        let (body, at) = read_selected_receipt(member, birth, key, receipt, range)?;
        let (marker, location) = self
            .index
            .current(
                member,
                self.stop,
                key,
                pool_keys_wire::generation_high_water_key(),
            )?
            .ok_or_else(dirty)?;
        let encoded = read_plain(member, marker, location, 64)?;
        if pool_keys_wire::decode_generation_high_water(encoded.as_slice())
            != Some((self.id.pool_guid, self.reserved))
        {
            return Err(dirty());
        }
        let authority = placement::decode(
            &body,
            root_key,
            self.id.device_guid,
            self.placement_epoch,
            self.reserved,
        )
        .ok_or_else(dirty)?;
        // If a confirmed owner retains unused credit, the exact selecting
        // receipt must end that used range. A cold cursor may instead already
        // equal the durable ceiling, including its deliberately skipped tail.
        if self.last_used_generation > self.reserved
            || (self.last_used_generation < self.reserved
                && authority.generation != self.last_used_generation)
        {
            return Err(dirty());
        }
        let (root, range) = self
            .index
            .current(member, self.stop, key, root_key)?
            .ok_or_else(dirty)?;
        if root.sequence.checked_add(1) != Some(birth.sequence)
            || range.end_offset.checked_add(wire::RECORD_HEADER_LEN_U64) != Some(at)
            || root.payload_len != authority.len
        {
            return Err(dirty());
        }
        let raw = read_plain(member, root, range, placement::MAX_ROOT_BYTES)?;
        if raw.as_slice() != self.pool_root.as_slice()
            || *blake3::hash(&raw).as_bytes() != authority.digest
        {
            return Err(dirty());
        }
        Ok(())
    }

    /// First new object receives this placement generation. Later objects
    /// add their zero-based index. Only the publisher can burn that range.
    pub(crate) fn first_placement_generation(&self) -> Result<u64> {
        self.last_used_generation
            .checked_add(1)
            .ok_or(code::EOVERFLOW)
    }
}

#[inline(never)]
fn receipt(
    id: BlockStoreIdentity,
    epoch: u64,
    generation: u64,
    object: ObjectRef,
    size: usize,
) -> [u8; super::placement::SINGLETON_V3_BYTES] {
    let (object_id, placement_key) = pool_keys_wire::placement_key_pair(object.key);
    let device = u64::from_le_bytes(id.device_guid[..8].try_into().unwrap());
    let scalars = [
        object_id,
        placement_key,
        size as u64,
        size as u64,
        epoch,
        epoch,
    ];
    let policy = [0, 1]; // Mirror(1), same device-level singleton planner decision.
    let seal = replay_seal_wire::singleton(scalars, policy, 0, true, device, device);
    let mut out = [0; super::placement::SINGLETON_V3_BYTES];
    let mut cursor = 0;
    let mut encoder = ReceiptEncoder(|bytes: &[u8]| {
        out[cursor..cursor + bytes.len()].copy_from_slice(bytes);
        cursor += bytes.len();
    });
    encoder.prefix(Prefix {
        replay: true,
        key: object.key,
        epoch,
        generation,
        domain: 0,
        policy: [0, 1, 0],
        payload_len: size as u64,
        shard_len: 0,
        digest: object.digest,
        width: 1,
    });
    encoder.target(Target {
        index: 0,
        guid: id.device_guid,
        shard: 0,
        role: 0,
        digest: object.digest,
    });
    encoder.replay(Replay {
        scalars,
        policy: &policy,
        domain: 0,
        separates: true,
        width: 1,
    });
    encoder.replay_target(ReplayTarget {
        slot: 0,
        shard: 0,
        role: 0,
        device,
        domain: device,
    });
    encoder.seal(&seal);
    debug_assert_eq!(cursor, out.len());
    out
}

pub(crate) fn verify_copy(
    member: &Member,
    slot: usize,
    id: BlockStoreIdentity,
    choice: Choice,
) -> Result<()> {
    let mut observed = [0; raw_receipt_wire::LEN];
    member.read_exact(raw_receipt_wire::OFFSETS[slot], &mut observed)?;
    if Choice::decode(observed, id) != Some(choice) {
        return Err(dirty());
    }
    Ok(())
}

pub(crate) fn write_copy(member: &Member, slot: usize, id: BlockStoreIdentity, choice: Choice) -> Result<()> {
    member.write_exact(raw_receipt_wire::OFFSETS[slot], &choice.encode(id))
}

/// First round is already durable: the consumer verified the exact staged
/// frames (if any) and the raw witness. Join the unchanged normals and
/// publish one successor. A started failure always requires new admission.
#[inline(never)]
pub(crate) fn settle_witness(
    member: &Member,
    id: BlockStoreIdentity,
    predecessor: Choice,
    successor: Choice,
) -> Result<()> {
    for slot in 0..WITNESS {
        verify_copy(member, slot, id, predecessor)?;
    }
    verify_copy(member, WITNESS, id, successor)?;
    let first = successor.first_normal();
    write_copy(member, first, id, successor)?;
    write_copy(member, first ^ 1, id, successor)?;
    member.sync()?;
    for slot in 0..raw_receipt_wire::OFFSETS.len() {
        verify_copy(member, slot, id, successor)?;
    }
    Ok(())
}

/// Drop only the exact prefix certified by the already selected and
/// authenticated filesystem graph. Never retarget the Pool receipt here.
#[inline(never)]
pub(crate) fn clear_folded_intent(
    member: &Member, id: BlockStoreIdentity, choice: &mut Choice,
    dataset: [u8; 16], coverage: [u8; 32], started: &mut bool,
) -> Result<()> {
    let next = choice.after_intent_fold(dataset, coverage).ok_or_else(dirty)?;
    for slot in 0..raw_receipt_wire::OFFSETS.len() {
        verify_copy(member, slot, id, *choice)?;
    }
    *started = true;
    write_copy(member, WITNESS, id, next)?;
    member.sync()?;
    settle_witness(member, id, *choice, next)?;
    *choice = next;
    Ok(())
}

pub(crate) fn zero_tail(member: &Member, at: u64) -> Result<()> {
    let mut raw = [0; wire::RECORD_HEADER_LEN];
    member.read_exact(at, &mut raw)?;
    if raw != [0; wire::RECORD_HEADER_LEN] {
        return Err(dirty());
    }
    Ok(())
}

fn at_least_credit(base: &WriteBase, at: u64, end: u64) -> bool {
    end <= base.append_end
        && end.saturating_sub(at)
            <= raw_span_wire::data_append_credit(
                base.member_end.saturating_sub(raw_receipt_wire::DATA_START),
                base.space_end.saturating_sub(at),
            )
}

/// Exact staging quote; includes the Pool root, its receipt, any reservation
/// refill, and the zero stop. The same bytes must fit after rollover.
#[derive(Clone, Copy)]
pub(crate) struct Credit {
    pub(crate) records: usize,
    pub(crate) bytes: u64,
}
impl Credit {
    fn graph_framing(pool_root_bytes: usize, n: usize, refill: bool) -> Result<Self> {
        let receipts = n.checked_add(1).ok_or(code::EOVERFLOW)?;
        let records = receipts.checked_mul(2)
            .and_then(|n| n.checked_add(usize::from(refill))).ok_or(code::EOVERFLOW)?;
        let bytes = (records as u64).checked_mul(wire::RECORD_OVERHEAD_BYTES)
            .and_then(|n| n.checked_add(wire::RECORD_HEADER_LEN_U64))
            .and_then(|n| n.checked_add((receipts as u64).checked_mul(super::placement::SINGLETON_V3_BYTES as u64)?))
            .and_then(|n| n.checked_add(pool_root_bytes as u64))
            .and_then(|n| n.checked_add(if refill {
                pool_keys_wire::encode_generation_high_water([0; 16], 0).len() as u64
            } else { 0 }))
            .ok_or(code::EOVERFLOW)?;
        Ok(Self { records, bytes })
    }

    pub(crate) fn graph(base: &WriteBase, objects: &[NewObject]) -> Result<Self> {
        let last = base.first_placement_generation()?
            .checked_add(objects.len() as u64).ok_or(code::EOVERFLOW)?;
        let mut quote = Self::graph_framing(base.pool_root.len(), objects.len(), last > base.reserved)?;
        for object in objects {
            quote.bytes = quote.bytes.checked_add(object.bytes.len() as u64).ok_or(code::EOVERFLOW)?;
        }
        Ok(quote)
    }

    /// Intent admission cannot depend on a volatile reservation still being
    /// available after a reboot. Price a refill even if none is needed now.
    pub(crate) fn cold_fold(pool_root_bytes: usize, graph: &[NewObject]) -> Result<Self> {
        let mut quote = Self::graph_framing(pool_root_bytes, graph.len(), true)?;
        for object in graph {
            quote.bytes = quote.bytes.checked_add(object.bytes.len() as u64).ok_or(code::EOVERFLOW)?;
        }
        Ok(quote)
    }

    /// Count records that replace the last zero, not a second concurrently
    /// live terminator. All phases leave this quote's final zero in place.
    pub(crate) fn with_tombstones(self, records: usize) -> Result<Self> {
        Ok(Self {
            records: self.records.checked_add(records).ok_or(code::EOVERFLOW)?,
            bytes: self.bytes.checked_add((records as u64).checked_mul(wire::RECORD_OVERHEAD_BYTES)
                .ok_or(code::EOVERFLOW)?).ok_or(code::EOVERFLOW)?,
        })
    }
}

/// Check the graph and its placement proofs without staging writes. Intent
/// admission and publication must use the same immutable name rules.
pub(crate) fn verify_graph_vacancy(index: &Index, objects: &[NewObject]) -> Result<()> {
    let root = pool_keys_wire::canonical_root_key();
    let receipt = pool_keys_wire::placement_receipt_key(root);
    let marker = pool_keys_wire::generation_high_water_key();
    let mut seen = KVVec::new();
    for object in objects {
        let key = object.reference.key;
        for k in [key, pool_keys_wire::placement_receipt_key(key)] {
            if [root, receipt, marker].contains(&k) || seen.contains(&k) || index.contains(k) {
                return Err(code::EEXIST);
            }
            seen.push(k, GFP_KERNEL)?;
        }
    }
    Ok(())
}

/// Publish one immutable graph under the selected successor Pool root.
/// The final object is the new dataset root at the next dataset generation.
/// The consumer prepares its read view before media writes and installs it
/// only after success. An error after `started` requires fencing the owner.
/// On a full append window the caller can decide whether to rotate and retry.
#[inline(never)]
pub(crate) fn publish<T>(
    member: &Member,
    base: &mut WriteBase,
    objects: &[NewObject],
    started: &mut bool,
    unfunded: &mut Option<Credit>,
    prepare_consumer: impl FnOnce(&[Frame<'_>]) -> Result<T>,
) -> Result<T> {
    let root_key = pool_keys_wire::canonical_root_key();
    let receipt_key = pool_keys_wire::placement_receipt_key(root_key);
    let target = objects.last().ok_or(code::EINVAL)?.reference;
    let n = objects.len();
    let generation = base.first_placement_generation()?;
    let last = generation
        .checked_add(n as u64)
        .filter(|g| *g < u64::MAX)
        .ok_or(code::EOVERFLOW)?;
    let refill = last > base.reserved;
    let held_through = if refill {
        pool_keys_wire::generation_reservation_end(last)
    } else {
        base.reserved
    };
    // A verified high-water marker is needed only when consuming more
    // than the durable reservation. The dependency and root frames still
    // use exactly the same two publication barriers.
    let credit = Credit::graph(base, objects)?;
    let appended = credit.records;
    let end_birth = base
        .next
        .checked_add(appended as u64)
        .filter(|s| *s < u64::MAX)
        .ok_or(code::ENOSPC)?;
    verify_graph_vacancy(&base.index, objects)?;
    if base
        .records
        .checked_add(appended)
        .is_none_or(|rows| rows > MAX_RECORDS)
    {
        *unfunded = Some(credit);
        return Err(code::ENOSPC);
    }
    let marker_key = pool_keys_wire::generation_high_water_key();
    let marker_body = pool_keys_wire::encode_generation_high_water(base.id.pool_guid, held_through);
    let marker = if refill {
        Some(Frame::put(
            base.stop,
            base.next,
            base.window_epoch,
            marker_key,
            None,
            &marker_body,
        )?)
    } else {
        None
    };
    let frame_start = marker.as_ref().map_or(base.stop, |m| m.range.end_offset);
    let first = base.next + u64::from(refill);
    let canonical_birth = end_birth - 2;
    let (pool_root, reference) = next_pool_root(base, target, canonical_birth)?;
    let root = pool_root.as_slice();
    let root_ref = ObjectRef {
        key: root_key,
        digest: *blake3::hash(root).as_bytes(),
    };
    let root_receipt = receipt(
        base.id,
        base.placement_epoch,
        generation + n as u64,
        root_ref,
        root.len(),
    );
    let mut payloads = KVVec::new();
    let mut cursor = frame_start;
    let mut seq = first;
    for (i, object) in objects.iter().enumerate() {
        let key = object.reference.key;
        let receipt_key_for_object = pool_keys_wire::placement_receipt_key(key);
        let payload = object.bytes.as_slice();
        let put = Frame::put(cursor, seq, base.window_epoch, key, None, payload)?;
        cursor = put.range.end_offset;
        seq += 1;
        let wire = receipt(
            base.id,
            base.placement_epoch,
            generation + i as u64,
            object.reference,
            payload.len(),
        );
        payloads.push(wire, GFP_KERNEL)?;
        cursor = wire::checked_record_range(wire::RECORD_FORMAT_VERSION, wire.len() as u64, cursor)
            .ok_or(code::ENOSPC)?
            .end_offset;
        seq += 1;
    }
    if seq != canonical_birth {
        return Err(code::EINVAL);
    }
    let canonical = Frame::put(cursor, seq, base.window_epoch, root_key, None, root)?;
    let parent = base.choice.receipt.ok_or_else(dirty)?.sequence;
    let choose = Frame::put(
        canonical.range.end_offset,
        seq + 1,
        base.window_epoch,
        receipt_key,
        Some(parent),
        &root_receipt,
    )?;
    let successor = base
        .choice
        .successor(Some(selected_receipt_birth(
            choose.header.sequence, parent, true, &root_receipt,
        )?))
        .ok_or(code::EOVERFLOW)?;
    let stop = choose.range.end_offset;
    let end = stop
        .checked_add(wire::RECORD_HEADER_LEN_U64)
        .ok_or(code::ENOSPC)?;
    if end.checked_sub(base.stop) != Some(credit.bytes) {
        return Err(dirty());
    }
    if !at_least_credit(base, base.stop, end) {
        *unfunded = Some(credit);
        return Err(code::ENOSPC);
    }
    let len = (end - frame_start) as usize;
    let mut append = KVVec::from_elem(0, len, GFP_KERNEL)?;
    let mut observed = KVVec::from_elem(0, len, GFP_KERNEL)?;
    let mut framed = KVVec::new();
    let mut cursor = frame_start;
    let mut seq = first;
    for (object, encoded) in objects.iter().zip(payloads.iter()) {
        let put = Frame::put(
            cursor,
            seq,
            base.window_epoch,
            object.reference.key,
            None,
            object.bytes.as_slice(),
        )?;
        cursor = put.range.end_offset;
        seq += 1;
        framed.push(put, GFP_KERNEL)?;
        let receipt = Frame::put(
            cursor,
            seq,
            base.window_epoch,
            pool_keys_wire::placement_receipt_key(object.reference.key),
            None,
            encoded,
        )?;
        cursor = receipt.range.end_offset;
        seq += 1;
        framed.push(receipt, GFP_KERNEL)?;
    }
    framed.push(canonical, GFP_KERNEL)?;
    framed.push(choose, GFP_KERNEL)?;
    for frame in framed.iter() {
        frame.copy(
            &mut append[(frame.at - frame_start) as usize
                ..(frame.range.end_offset - frame_start) as usize],
        )?;
    }
    let mut staged = KVVec::new();
    if let Some(marker) = &marker {
        staged.push(Index::stage(marker.header, marker.at)?, GFP_KERNEL)?;
    }
    for frame in framed.iter() {
        staged.push(Index::stage(frame.header, frame.at)?, GFP_KERNEL)?;
    }
    let prepared = prepare_consumer(&framed)?;
    let mut reserve = [0; 64 + wire::RECORD_OVERHEAD_BYTES as usize + wire::RECORD_HEADER_LEN];
    if let Some(marker) = &marker {
        let marker_len = (marker.range.end_offset - marker.at) as usize;
        marker.copy(&mut reserve[..marker_len])?;
    }
    // Predecessor belongs to this custody and was already verified in
    // admission; confirm the exact witness and unchanged stop again.
    for slot in 0..raw_receipt_wire::OFFSETS.len() {
        verify_copy(member, slot, base.id, base.choice)?;
    }
    zero_tail(member, base.stop)?;
    *started = true;
    if let Some(marker) = &marker {
        member.write_exact(base.stop, &reserve)?;
        member.sync()?;
        marker.verify(member, receipt_key)?;
        zero_tail(member, frame_start)?;
    }
    // All receipt generations are durably burned before writing payload.
    member.write_exact(frame_start, append.as_slice())?;
    write_copy(member, WITNESS, base.id, successor)?;
    member.sync()?;
    // The staged image already contains the authenticated frames and the
    // zero stop header. Confirm all of it before either normal selector.
    member.read_exact(frame_start, observed.as_mut_slice())?;
    if observed.as_slice() != append.as_slice() {
        return Err(dirty());
    }
    settle_witness(member, base.id, base.choice, successor)?;
    drop(framed);
    for node in staged.into_iter() {
        base.index.install(node);
    }
    base.stop = stop;
    base.next = end_birth;
    base.records += appended;
    base.choice = successor;
    base.reserved = held_through;
    base.last_used_generation = last;
    base.reference = reference;
    base.pool_root = pool_root;
    Ok(prepared)
}

fn next_pool_root(
    base: &WriteBase,
    target: ObjectRef,
    frontier: u64,
) -> Result<(KVVec<u8>, Dataset)> {
    successor_root(
        &base.pool_root,
        base.row,
        base.frontier,
        base.reference,
        target,
        frontier,
    )
}

/// Construct the exact same-shape successor for publication or recovery.
pub(crate) fn successor_root(
    old: &[u8],
    row: usize,
    frontier_row: usize,
    predecessor: Dataset,
    target: ObjectRef,
    frontier: u64,
) -> Result<(KVVec<u8>, Dataset)> {
    let decoded = pool_root_wire::Root::decode(old).map_err(|_| dirty())?;
    let generation = decoded.generation.checked_add(1).ok_or(code::EOVERFLOW)?;
    let mut out = KVVec::from_elem(0, old.len(), GFP_KERNEL)?;
    out.as_mut_slice().copy_from_slice(old);
    let (body, checksum) = out.as_mut_slice().split_at_mut(old.len() - 32);
    body[10..18].copy_from_slice(&generation.to_le_bytes());
    let reference = Dataset {
        key: target.key,
        digest: target.digest,
        generation: predecessor
            .generation
            .checked_add(1)
            .ok_or(code::EOVERFLOW)?,
        ..predecessor
    };
    body[row..row + Dataset::LEN].copy_from_slice(&reference.encode());
    body[frontier_row + 16..frontier_row + 24].copy_from_slice(&frontier.to_le_bytes());
    checksum.copy_from_slice(blake3::hash(body).as_bytes());
    Ok((out, reference))
}
