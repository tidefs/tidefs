// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Checked Store record preparation for the held ordinary member.
use super::{
    dirty,
    ordinary_receipt::{production_payload_digest, production_record_digest, read_plain},
    placement_receipt_wire::{Prefix, ReceiptEncoder, Replay, ReplayTarget, Target},
    pool_keys_wire, raw_receipt_wire,
    raw_receipt_wire::{BlockStoreIdentity, Choice},
    record_wire::{self as wire, CheckedRecordRange, Header, RecordKind, Trailer},
    replay_seal_wire::Seal,
    volume_map_wire::Reference,
    Member,
};
use kernel::{
    error::code,
    prelude::*,
    rbtree::{RBTree, RBTreeNode},
};

pub(super) struct Frame<'a> {
    pub(super) at: u64,
    pub(super) header: Header,
    pub(super) range: CheckedRecordRange,
    pub(super) payload: &'a [u8],
}

impl<'a> Frame<'a> {
    pub(super) fn put(
        at: u64,
        sequence: u64,
        epoch: u64,
        key: [u8; 32],
        parent: Option<u64>,
        payload: &'a [u8],
    ) -> Result<Self> {
        let header = Header {
            format_version: wire::RECORD_FORMAT_VERSION,
            raw_window_epoch: epoch,
            raw_receipt_parent: parent,
            raw_receipt_prepared: parent.is_some(),
            kind: RecordKind::Put,
            sequence,
            key,
            payload_len: payload.len() as u64,
            payload_checksum: wire::checksum64(payload),
            compression_algorithm: 0,
        };
        let range = wire::checked_record_range(header.format_version, header.payload_len, at)
            .ok_or(code::ENOSPC)?;
        Ok(Self {
            at,
            header,
            range,
            payload,
        })
    }

    #[inline(never)]
    pub(super) fn copy(&self, out: &mut [u8]) -> Result<()> {
        let mut header = [0; wire::RECORD_HEADER_LEN];
        wire::encode_header(&mut header, self.header);
        let footer = wire::encode_footer(self.header);
        let body = production_payload_digest(self.header, self.payload);
        let full = production_record_digest(self.header, body, &header, self.payload, &footer);
        let trailer = wire::encode_trailer(&Trailer {
            format_version: self.header.format_version,
            digest_suite: wire::INTEGRITY_TRAILER_V2_DIGEST_SUITE_ID,
            payload_digest: body,
            record_digest: full,
            shard_count: 0,
            shard_index: 0,
            ec_k: 0,
            ec_m: 0,
        });
        if self.range.end_offset - self.at != out.len() as u64 {
            return Err(code::EINVAL);
        }
        let (h, tail) = out.split_at_mut(header.len());
        let (p, tail) = tail.split_at_mut(self.payload.len());
        let (f, t) = tail.split_at_mut(footer.len());
        h.copy_from_slice(&header);
        p.copy_from_slice(self.payload);
        f.copy_from_slice(&footer);
        t.copy_from_slice(&trailer);
        Ok(())
    }

    #[inline(never)]
    pub(super) fn verify(&self, member: &Member, canonical_receipt_key: [u8; 32]) -> Result<()> {
        let mut actual = [0; wire::RECORD_HEADER_LEN];
        let mut expected = [0; wire::RECORD_HEADER_LEN];
        wire::encode_header(&mut expected, self.header);
        member.read_exact(self.at, &mut actual)?;
        if actual != expected {
            return Err(dirty());
        }
        let header =
            wire::decode_header(&actual, || Some(canonical_receipt_key)).map_err(|_| dirty())?;
        let observed = read_plain(member, header, self.range, self.payload.len())?;
        if observed.as_slice() != self.payload {
            return Err(dirty());
        }
        Ok(())
    }
}

#[inline(never)]
pub(super) fn receipt(
    id: BlockStoreIdentity,
    epoch: u64,
    generation: u64,
    object: Reference,
    size: usize,
) -> [u8; super::ordinary_root::SINGLETON_V3_BYTES] {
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
    let mut seal = Seal::new();
    seal.prefix(scalars, &policy, 0, true, 1);
    seal.target(0, 0, 0, device, device);
    let mut out = [0; super::ordinary_root::SINGLETON_V3_BYTES];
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
    encoder.seal(&seal.finish());
    debug_assert_eq!(cursor, out.len());
    out
}

pub(super) fn verify_copy(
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

pub(super) fn write_copy(
    member: &mut Member,
    slot: usize,
    id: BlockStoreIdentity,
    choice: Choice,
) -> Result<()> {
    member.write_exact(raw_receipt_wire::OFFSETS[slot], &choice.encode(id))
}

use super::{
    blake3,
    ordinary_object::{Index, Object, Objects, MAX_RECORDS},
    ordinary_volume::Verified,
    ordinary_volume_admission::WriteBase,
    ordinary_write_graph::{overwrite, NewObject},
    pool_root_wire::{self, Dataset},
    raw_receipt_wire::{ReceiptBirth, WITNESS},
    raw_span_wire,
    volume_root_wire::BLOCK,
};

pub(super) fn zero_tail(member: &Member, at: u64) -> Result<()> {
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

/// Prepare and confirm one native overwrite of the selected predecessor.
/// Prepare all in-memory changes before touching media. An uncertain lower
/// result fences the export instead of installing an unconfirmed successor.
#[inline(never)]
pub(super) fn advance(
    member: &mut Member,
    base: &mut WriteBase,
    graph: &mut Verified,
    pages: &mut RBTree<u64, Object>,
    at: u64,
    data: &[u8; BLOCK as usize],
    started: &mut bool,
    window_full: &mut bool,
) -> Result<()> {
    let root_key = pool_keys_wire::canonical_root_key();
    let receipt_key = pool_keys_wire::placement_receipt_key(root_key);
    let authority = Objects {
        index: &base.index,
        member,
        end: base.member_end,
        canonical_receipt_key: receipt_key,
        device: base.id.device_guid,
        epoch: base.placement_epoch,
        reserved: base.reserved,
    };
    let edit = overwrite(
        &authority,
        &graph.volume,
        base.reference.id,
        at,
        data,
        graph.usage,
    )?;
    let objects = &edit.objects;
    let n = objects.len();
    let generation = base
        .last_used_generation
        .checked_add(1)
        .ok_or(code::EOVERFLOW)?;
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
    let appended = usize::from(refill) + 2 * n + 2;
    if base
        .records
        .checked_add(appended)
        .is_none_or(|rows| rows > MAX_RECORDS)
    {
        return Err(code::ENOSPC);
    }
    let end_birth = base
        .next
        .checked_add(appended as u64)
        .filter(|s| *s < u64::MAX)
        .ok_or(code::ENOSPC)?;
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
    let (pool_root, reference) =
        next_pool_root(base, objects.last().ok_or(code::EINVAL)?, canonical_birth)?;
    let root = pool_root.as_slice();
    let root_ref = Reference {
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
    let mut seen = KVVec::new();
    for (i, object) in objects.iter().enumerate() {
        let key = object.reference.key;
        let receipt_key_for_object = pool_keys_wire::placement_receipt_key(key);
        for k in [key, receipt_key_for_object] {
            // No shadowing an existing immutable object, a live key or any
            // authority component. This lane cannot reuse canonical objects.
            if [root_key, receipt_key, marker_key].contains(&k)
                || seen.contains(&k)
                || base.index.contains(k)
            {
                return Err(code::EEXIST);
            }
            seen.push(k, GFP_KERNEL)?;
        }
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
        .successor(Some(ReceiptBirth::from_record(
            choose.header.sequence,
            parent,
            true,
            &root_receipt,
        )))
        .ok_or(code::EOVERFLOW)?;
    let stop = choose.range.end_offset;
    let end = stop
        .checked_add(wire::RECORD_HEADER_LEN_U64)
        .ok_or(code::ENOSPC)?;
    if !at_least_credit(base, base.stop, end) {
        *window_full = true;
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
    let data_frame = framed.first().ok_or(code::EINVAL)?;
    let data_object = objects.first().ok_or(code::EINVAL)?;
    let page = RBTreeNode::new(
        at,
        Object::from_checked_frame(
            data_frame.header,
            data_frame.range,
            data_object.reference.digest,
        ),
        GFP_KERNEL,
    )?;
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
    for slot in 0..WITNESS {
        verify_copy(member, slot, base.id, base.choice)?;
    }
    verify_copy(member, WITNESS, base.id, successor)?;
    let first = successor.first_normal();
    write_copy(member, first, base.id, successor)?;
    write_copy(member, first ^ 1, base.id, successor)?;
    member.sync()?;
    for slot in 0..raw_receipt_wire::OFFSETS.len() {
        verify_copy(member, slot, base.id, successor)?;
    }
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
    graph.volume = edit.volume;
    graph.usage = edit.usage;
    drop(pages.insert(page));
    Ok(())
}

fn next_pool_root(
    base: &WriteBase,
    volume: &NewObject,
    frontier: u64,
) -> Result<(KVVec<u8>, Dataset)> {
    let old = base.pool_root.as_slice();
    let decoded = pool_root_wire::Root::decode(old).map_err(|_| dirty())?;
    let generation = decoded.generation.checked_add(1).ok_or(code::EOVERFLOW)?;
    let mut out = KVVec::from_elem(0, old.len(), GFP_KERNEL)?;
    out.as_mut_slice().copy_from_slice(old);
    let (body, checksum) = out.as_mut_slice().split_at_mut(old.len() - 32);
    body[10..18].copy_from_slice(&generation.to_le_bytes());
    let reference = Dataset {
        key: volume.reference.key,
        digest: volume.reference.digest,
        generation: base
            .reference
            .generation
            .checked_add(1)
            .ok_or(code::EOVERFLOW)?,
        ..base.reference
    };
    body[base.row..base.row + Dataset::LEN].copy_from_slice(&reference.encode());
    body[base.frontier + 16..base.frontier + 24].copy_from_slice(&frontier.to_le_bytes());
    checksum.copy_from_slice(blake3::hash(body).as_bytes());
    Ok((out, reference))
}
