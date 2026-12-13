// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded append of raw caller authority; does not replace the Pool root.
//! Selectors and inventories are never retargeted here.
use super::{
    dirty,
    frame::Frame,
    object::MAX_RECORDS,
    publish::WriteBase,
    raw_receipt_wire::{self, BlockStoreIdentity, Choice},
    raw_span_wire,
    receipt::{read_receipt_choice, VerifiedPoolRoot},
    record_wire::{self as wire, RECORD_HEADER_LEN, RECORD_HEADER_LEN_U64},
    Member,
};
use kernel::{error::code, prelude::*};

pub(crate) struct RawAppend {
    id: BlockStoreIdentity,
    choice: Choice,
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
        if write.requires_inventory() {
            return Err(super::unsupported());
        }
        Ok(Self {
            id: held.id,
            choice: write.choice,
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

    /// Extend the published head by one entry. Stage both writes before
    /// issuing I/O, then seal the payload and entry before writing the head.
    /// A failed started operation fences the caller; only a fully successful
    /// append advances the cursor.
    #[inline(never)]
    pub(crate) fn publish_range(
        &mut self,
        member: &Member,
        objects: [([u8; 32], &[u8]); 3],
        started: &mut bool,
    ) -> Result<()> {
        if self.records > MAX_RECORDS - objects.len() {
            return Err(code::ENOSPC);
        }
        let [data, entry, head] = objects;
        if data.0 == entry.0
            || data.0 == head.0
            || entry.0 == head.0
            || objects.iter().any(|(key, _)| *key == self.receipt_key)
        {
            return Err(code::EINVAL);
        }
        let seq = self.sequence;
        seq.checked_add(3).ok_or(code::EOVERFLOW)?;
        let a = Frame::put(self.position, seq, self.epoch, data.0, None, data.1)?;
        let b = Frame::put(
            a.range.end_offset,
            seq + 1,
            self.epoch,
            entry.0,
            None,
            entry.1,
        )?;
        let c = Frame::put(
            b.range.end_offset,
            seq + 2,
            self.epoch,
            head.0,
            None,
            head.1,
        )?;
        let end = c
            .range
            .end_offset
            .checked_add(RECORD_HEADER_LEN_U64)
            .ok_or(code::ENOSPC)?;
        if end > self.end
            || end - self.position
                > raw_span_wire::data_append_credit(
                    member
                        .byte_len()
                        .saturating_sub(raw_receipt_wire::DATA_START),
                    self.space_end.saturating_sub(self.position),
                )
        {
            return Err(code::ENOSPC);
        }
        let left = (b.range.end_offset - self.position) as usize;
        let right = (c.range.end_offset - c.at) as usize;
        let split = (b.at - self.position) as usize;
        let mut prefix = KVVec::from_elem(0, left + RECORD_HEADER_LEN, GFP_KERNEL)?;
        let mut publication = KVVec::from_elem(0, right + RECORD_HEADER_LEN, GFP_KERNEL)?;
        let mut readback = KVVec::from_elem(0, prefix.len().max(publication.len()), GFP_KERNEL)?;
        a.copy(&mut prefix[..split])?;
        b.copy(&mut prefix[split..left])?;
        c.copy(&mut publication[..right])?;
        if read_receipt_choice(member, self.id, true)? != self.choice {
            return Err(dirty());
        }
        let mut stop = [0; wire::RECORD_HEADER_LEN];
        member.read_exact(self.position, &mut stop)?;
        if stop != [0; RECORD_HEADER_LEN] {
            return Err(dirty());
        }
        *started = true;
        synchronize(member, self.position, &prefix, &mut readback)?;
        synchronize(member, c.at, &publication, &mut readback)?;
        self.position = c.range.end_offset;
        self.sequence = seq + 3;
        self.records += 3;
        Ok(())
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
