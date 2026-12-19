// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded append of raw caller authority; does not replace the Pool root.
//! Select only the intent lane; the canonical Pool receipt and span do not move.
use super::{
    dirty,
    frame::Frame,
    object::MAX_RECORDS,
    publish::{self, Credit, WriteBase},
    raw_receipt_wire::{self, BlockStoreIdentity, Choice, IntentBound, WITNESS},
    pool_keys_wire, raw_span_wire,
    receipt::{read_receipt_choice, VerifiedPoolRoot},
    record_wire::{self as wire, RECORD_HEADER_LEN, RECORD_HEADER_LEN_U64},
    Member,
};
use kernel::{error::code, prelude::*};

#[derive(PartialEq, Eq)]
pub(crate) struct RawAppend {
    id: BlockStoreIdentity,
    choice: Choice,
    span: raw_span_wire::Selector,
    receipt_key: [u8; 32],
    position: u64,
    sequence: u64,
    epoch: u64,
    end: u64,
    space_end: u64,
    records: usize,
}

impl RawAppend {
    pub(crate) fn from_held(held: &VerifiedPoolRoot<'_>) -> Result<Self> {
        let write = held.write.as_ref().ok_or(code::EROFS)?;
        if held.intent_repair.is_some() || held.empty_window_header.is_some() || write.requires_inventory() {
            return Err(super::unsupported());
        }
        Ok(Self {
            id: held.id,
            choice: write.choice,
            span: write.span,
            receipt_key: held.canonical_receipt_key,
            position: write.stop,
            sequence: held.next,
            epoch: write.window_epoch,
            end: write.append_end,
            space_end: write.space_end,
            records: write.records,
        })
    }

    pub(crate) fn from_publication(base: &WriteBase) -> Self {
        Self {
            id: base.id,
            choice: base.choice,
            span: base.span,
            receipt_key: super::pool_keys_wire::placement_receipt_key(
                super::pool_keys_wire::canonical_root_key(),
            ),
            position: base.stop,
            sequence: base.next,
            epoch: base.window_epoch,
            end: base.append_end,
            space_end: base.space_end,
            records: base.records,
        }
    }

    /// Seal one deletion phase without retargeting the Pool selector.
    /// Call separately for the head and then its now-unreachable children.
    #[inline(never)]
    pub(crate) fn delete_raw(
        &mut self,
        member: &Member,
        keys: &[[u8; 32]],
        started: &mut bool,
    ) -> Result<()> {
        if keys.is_empty() || keys.contains(&self.receipt_key) {
            return Err(code::EINVAL);
        }
        let records = self
            .records
            .checked_add(keys.len())
            .filter(|&n| n <= MAX_RECORDS)
            .ok_or(code::ENOSPC)?;
        let sequence = self
            .sequence
            .checked_add(keys.len() as u64)
            .filter(|&s| s != u64::MAX)
            .ok_or(code::EOVERFLOW)?;
        let frame_bytes = wire::RECORD_OVERHEAD_BYTES as usize;
        let bytes = keys
            .len()
            .checked_mul(frame_bytes)
            .and_then(|n| n.checked_add(RECORD_HEADER_LEN))
            .ok_or(code::EOVERFLOW)?;
        self.check_append(member, bytes as u64)?;
        let mut staged = KVVec::from_elem(0, bytes, GFP_KERNEL)?;
        let mut readback = KVVec::from_elem(0, bytes, GFP_KERNEL)?;
        let mut at = self.position;
        for (i, (key, slot)) in keys
            .iter()
            .zip(staged.chunks_exact_mut(frame_bytes))
            .enumerate()
        {
            let frame = Frame::delete(at, self.sequence + i as u64, self.epoch, *key)?;
            frame.copy(slot)?;
            at = frame.range.end_offset;
        }
        *started = true;
        synchronize(member, self.position, &staged, &mut readback)?;
        self.position = at;
        self.sequence = sequence;
        self.records = records;
        Ok(())
    }

    fn check_append(&self, member: &Member, bytes: u64) -> Result<()> {
        if self
            .position
            .checked_add(bytes)
            .is_none_or(|end| end > self.end)
            || bytes
                > raw_span_wire::data_append_credit(
                    member
                        .byte_len()
                        .saturating_sub(raw_receipt_wire::DATA_START),
                    self.space_end.saturating_sub(self.position),
                )
        {
            return Err(code::ENOSPC);
        }
        if read_receipt_choice(member, self.id, true)? != self.choice {
            return Err(dirty());
        }
        let mut stop = [0; RECORD_HEADER_LEN];
        member.read_exact(self.position, &mut stop)?;
        if stop != [0; RECORD_HEADER_LEN] {
            return Err(dirty());
        }
        Ok(())
    }

    pub(crate) fn quote_rollover(member: &Member, member_end: u64, need: Credit) -> Result<Credit> {
        let capacity = |bytes: u64| bytes.saturating_sub(raw_receipt_wire::DATA_START);
        let reserve = |bytes| u64::MAX - raw_span_wire::data_append_credit(capacity(bytes), u64::MAX);
        // The shared rollover planner measures usable member geometry;
        // ordinary range writes include the trailing label in the reserve.
        let extra = reserve(member.byte_len()).checked_sub(reserve(member_end)).ok_or_else(dirty)?;
        let bytes = need.bytes.checked_add(extra).ok_or(code::EOVERFLOW)?;
        Ok(Credit { records: need.records, bytes })
    }

    pub(crate) fn range_credit(payload: usize, entry: usize, fold: Credit) -> Option<Credit> {
        let range = (payload as u64).checked_add(entry as u64)?
            .checked_add(8 + 3 * wire::RECORD_OVERHEAD_BYTES)?;
        Some(Credit { records: fold.records.checked_add(3)?, bytes: fold.bytes.checked_add(range)? })
    }

    pub(crate) fn can_move_for_range(&self, need: Credit) -> bool {
        self.choice.intent.is_none()
            && self.choice.generation.checked_add(3).is_some()
            && self.sequence.checked_add(need.records as u64).is_some_and(|n| n < u64::MAX)
    }

    pub(crate) fn fits_range(&self, member: &Member, payload: usize, entry: usize, fold: Credit) -> bool {
        let Some(need) = Self::range_credit(payload, entry, fold) else { return false; };
        let limit = raw_span_wire::data_append_credit(
            member.byte_len().saturating_sub(raw_receipt_wire::DATA_START),
            self.space_end.saturating_sub(self.position),
        ).min(self.end.saturating_sub(self.position));
        self.choice.generation.checked_add(3).is_some()
            && self.records.checked_add(need.records).is_some_and(|n| n <= MAX_RECORDS)
            && self.sequence.checked_add(need.records as u64).is_some_and(|n| n < u64::MAX)
            && need.bytes <= limit
            && self.choice.intent.is_none_or(|bound| {
                bound.end == self.position && bound.head_sequence.checked_add(1) == Some(self.sequence)
            })
    }

    /// Fund the append and the exact bounded fold before selecting anything.
    /// A failed submission fences the caller; only a settled triple advances
    /// the in-memory frontier. The same receipt birth survives publication.
    #[inline(never)]
    pub(crate) fn publish_range(
        &mut self, member: &Member, dataset: [u8; 16], base_root: [u8; 32],
        slot: u64, data: &[u8], entry: &[u8], fold: Credit, started: &mut bool,
    ) -> Result<[u8; 32]> {
        if !self.fits_range(member, data.len(), entry.len(), fold) {
            return Err(code::ENOSPC);
        }
        if slot >= raw_receipt_wire::MAX_INTENT_ROWS {
            return Err(code::EINVAL);
        }
        let seq = self.sequence;
        let head = (slot + 1).to_le_bytes();
        let a = Frame::put(self.position, seq, self.epoch,
            pool_keys_wire::ordinary_intent_data_key(dataset, slot), None, data)?;
        let b = Frame::put(a.range.end_offset, seq + 1, self.epoch,
            pool_keys_wire::ordinary_intent_entry_key(dataset, slot), None, entry)?;
        let c = Frame::put(b.range.end_offset, seq + 2, self.epoch,
            pool_keys_wire::ordinary_intent_head_key(dataset), None, &head)?;
        let end = c.range.end_offset;
        let len = (end - self.position) as usize;
        self.check_append(member, len as u64 + RECORD_HEADER_LEN_U64)?;
        let mut bytes = KVVec::from_elem(0, len + RECORD_HEADER_LEN, GFP_KERNEL)?;
        let mut readback = KVVec::from_elem(0, bytes.len(), GFP_KERNEL)?;
        for frame in [&a, &b, &c] {
            frame.copy(&mut bytes[(frame.at - self.position) as usize..(frame.range.end_offset - self.position) as usize])?;
        }
        let digest = |frame: &Frame<'_>| -> Result<[u8; 32]> {
            let start = (frame.range.integrity_trailer_offset.ok_or_else(dirty)? - self.position) as usize;
            let end = (frame.range.end_offset - self.position) as usize;
            Ok(wire::decode_trailer(bytes[start..end].try_into().map_err(|_| dirty())?)
                .map_err(|_| dirty())?.record_digest)
        };
        let prior = self.choice.intent.map_or([0; 32], |bound| bound.prefix_digest);
        let prefix_digest = raw_receipt_wire::extend_intent_prefix(prior, digest(&a)?, digest(&b)?, digest(&c)?);
        let bound = IntentBound {
            dataset, base_root, span_generation: self.span.generation, span_digest: self.span.tip.digest,
            end, head_sequence: seq + 2, prefix_digest,
        };
        let next = self.choice.with_intent(bound).ok_or_else(dirty)?;
        let expected = self.span.encode(self.id);
        let mut observed = [0; raw_span_wire::SELECTOR_LEN];
        for at in [raw_receipt_wire::SPAN_SELECTOR, raw_receipt_wire::SPAN_SELECTOR + raw_receipt_wire::ALIGN] {
            member.read_exact(at, &mut observed)?;
            if observed != expected { return Err(dirty()); }
        }
        *started = true;
        member.write_exact(self.position, &bytes)?;
        publish::write_copy(member, WITNESS, self.id, next)?;
        member.sync()?;
        member.read_exact(self.position, &mut readback)?;
        if bytes.as_slice() != readback.as_slice() { return Err(dirty()); }
        publish::settle_witness(member, self.id, self.choice, next)?;
        self.choice = next;
        self.position = end;
        self.sequence = seq + 3;
        self.records += 3;
        Ok(bound.coverage_digest())
    }
}

fn synchronize(member: &Member, at: u64, staged: &[u8], readback: &mut [u8]) -> Result<()> {
    let readback = &mut readback[..staged.len()];
    member.write_exact(at, staged)?;
    member.sync()?;
    member.read_exact(at, readback)?;
    if staged != readback {
        return Err(dirty());
    }
    Ok(())
}
