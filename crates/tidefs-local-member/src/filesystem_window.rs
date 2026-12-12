// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Mirrored write credit for an enrolled filesystem voter.
use super::{Error, FilesystemBinding, MemberReader, BLOCK, FRAME_BYTES};
use std::os::unix::fs::FileExt;
use tidefs_canonical_frame::member_label::LABEL_AREA_BYTES;

// First sector after the two root slots. Bound to the enrolled lifecycle leaf.
// Replayable local members use this position for redo instead.
const OFFSET: u64 = 3 * BLOCK;
const _: () = assert!(OFFSET + BLOCK <= LABEL_AREA_BYTES);
const CREDIT: u64 = 32 * BLOCK;

/// Absolute first-success credit for a freshly enrolled append-only voter.
/// Two interruptions can each strand a window and a takeover allocator.
/// If only one edit fits, its second interruption is an exact retry:
/// one window plus two attempts of one allocator and the edit each.
pub(super) fn two_cut_offer(free: u64) -> u64 {
    const WINDOW: u64 = CREDIT / BLOCK;
    let general = free.saturating_sub(2 * (WINDOW + 1));
    let single = free.saturating_sub(WINDOW + 2) / 2;
    // All supported edits cost five or six frames. Never let a second
    // successful edit use the cheaper same-edit retry bound.
    general.max(single.min(6))
}

pub(super) struct Window {
    scope: [u8; 32],
    limits: [Option<u64>; 2],
    // Only the pending owner uses this. It never changes the durable seals.
    takeover_start: u64,
    // Absolute cap for an append-only takeover or the whole current edit.
    refill_end: u64,
}

fn scope(member: &MemberReader, binding: FilesystemBinding) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("TideFS enrolled filesystem append window scope v1");
    h.update(&member.identity.pool);
    h.update(&member.identity.member);
    h.update(&member.layout.size.to_le_bytes());
    h.update(&binding.dataset.0);
    h.update(&binding.slot.to_le_bytes());
    h.update(&binding.seed);
    h.update(&binding.journal);
    *h.finalize().as_bytes()
}

fn offsets(member: &MemberReader) -> [u64; 2] {
    [OFFSET, member.layout.backup() + OFFSET]
}

fn encode(scope: [u8; 32], limit: u64) -> [u8; FRAME_BYTES] {
    let mut sector = [0; FRAME_BYTES];
    sector[..8].copy_from_slice(b"TIDEWIN1");
    sector[8..40].copy_from_slice(&scope);
    sector[40..48].copy_from_slice(&limit.to_le_bytes());
    let digest_at = FRAME_BYTES - 32;
    let digest = blake3::hash(&sector[..digest_at]);
    sector[digest_at..].copy_from_slice(digest.as_bytes());
    sector
}

fn decode(sector: &[u8; FRAME_BYTES], scope: [u8; 32], end: u64) -> Result<Option<u64>, Error> {
    let (body, digest) = sector.split_at(FRAME_BYTES - 32);
    if digest != blake3::hash(body).as_bytes() {
        return Ok(None);
    }
    let limit = u64::from_le_bytes(sector[40..48].try_into().unwrap());
    if !(LABEL_AREA_BYTES..=end).contains(&limit)
        || limit % BLOCK != 0
        || sector != &encode(scope, limit)
    {
        return Err(Error::InvalidAllocation);
    }
    Ok(Some(limit))
}

impl Window {
    pub(super) fn initialize(
        member: &MemberReader,
        binding: FilesystemBinding,
        base: u64,
    ) -> Result<(), Error> {
        // This runs only after a legacy scan on an unbound member, before
        // publication of the lifecycle leaf that requires this exact seal.
        Self {
            scope: scope(member, binding),
            limits: [None; 2],
            takeover_start: base,
            refill_end: u64::MAX,
        }
        .seal(member, base)
    }

    pub(super) fn read(
        member: &MemberReader,
        binding: FilesystemBinding,
        frontier: u64,
    ) -> Result<Self, Error> {
        let scope = scope(member, binding);
        let mut limits = [None; 2];
        let mut sector = [0; FRAME_BYTES];
        for (i, offset) in offsets(member).into_iter().enumerate() {
            member.file.read_exact_at(&mut sector, offset)?;
            limits[i] = decode(&sector, scope, member.layout.backup())?;
        }
        let takeover_start = limits
            .into_iter()
            .flatten()
            .max()
            .filter(|&limit| limit >= frontier)
            .ok_or(Error::InvalidAllocation)?;
        Ok(Self {
            scope,
            limits,
            takeover_start,
            refill_end: u64::MAX,
        })
    }

    pub(super) fn cold_start(&self) -> u64 {
        self.takeover_start
    }

    pub(super) fn resume_completed(&mut self, frontier: u64) {
        if self.limits[0] == self.limits[1] {
            self.takeover_start = frontier;
        }
    }

    pub(super) fn plan_takeover(&mut self, frontier: u64, frames: u64) -> Result<(), Error> {
        if self.takeover_start > frontier {
            // Exactly one allocator and the pending edit. Another cut here
            // must not strand a normal batch of speculative write credit.
            self.refill_end = frames
                .checked_add(1)
                .and_then(|n| n.checked_mul(BLOCK))
                .and_then(|n| self.takeover_start.checked_add(n))
                .ok_or(Error::InvalidAllocation)?;
        }
        Ok(())
    }

    pub(super) fn begin_edit(&mut self, frontier: u64) {
        // A refill may occur several frames into this batch. The credit
        // it has already spent is also at risk until root selection.
        self.refill_end = frontier.saturating_add(CREDIT);
    }

    pub(super) fn admit(&mut self, member: &MemberReader, offset: u64) -> Result<(), Error> {
        if self.limits[0] != self.limits[1] || self.limits[0].is_none_or(|limit| offset >= limit) {
            let end = member.layout.backup().min(self.refill_end);
            // A refill must never move either seal backward, even when
            // takeover could resume inside the previous reservation.
            if self
                .limits
                .into_iter()
                .flatten()
                .any(|limit| offset < limit)
                || offset >= end
                || offset % BLOCK != 0
            {
                return Err(Error::InvalidAllocation);
            }
            self.seal(member, offset.saturating_add(CREDIT).min(end))?;
        }
        Ok(())
    }

    fn seal(&mut self, member: &MemberReader, limit: u64) -> Result<(), Error> {
        let sector = encode(self.scope, limit);
        let mut seen = [0; FRAME_BYTES];
        let slots = offsets(member);
        // Never overwrite the greatest surviving limit until another copy
        // of the new one has been synced and read back.
        let first = usize::from(self.limits[0] >= self.limits[1]);
        for offset in [slots[first], slots[1 - first]] {
            member.file.write_all_at(&sector, offset)?;
            member.file.sync_all()?;
            member.file.read_exact_at(&mut seen, offset)?;
            if seen != sector {
                return Err(Error::ReadbackMismatch);
            }
        }
        self.limits = [Some(limit); 2];
        Ok(())
    }
}
