// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Strict projection of the existing placement receipt onto one held member.
use super::{placement_receipt_wire::{self, ReceiptCursor}, pool_keys_wire, replay_seal_wire::Seal};

pub(crate) const SINGLETON_V3_BYTES: usize = placement_receipt_wire::wire_size(1) as usize;

pub(crate) const MAX_ROOT_BYTES: usize = 1024 * 1024;

pub(crate) struct RootAuthority {
    pub(crate) len: u64,
    pub(crate) generation: u64,
    pub(crate) digest: [u8; 32],
}

// The full receipt, including replay seal, must authorize exactly one
// replica in the epoch of the held export. No index hint can replace the
// full persistent GUID. This reader does not interpret the Pool root yet.
#[inline(never)]
pub(crate) fn decode(
    raw: &[u8],
    key: [u8; 32],
    device: [u8; 16],
    epoch: u64,
    reserved: u64,
) -> Option<RootAuthority> {
    let mut cursor = ReceiptCursor::new(raw);
    let p = cursor.prefix()?;
    if p.key != key
        || p.epoch != epoch
        || p.generation == 0
        || p.generation > reserved
        || p.domain > 3
        || p.policy != [0, 1, 0]
        || p.width != 1
        || p.shard_len != 0
    {
        return None;
    }
    let t = cursor.target()?;
    if t.index != 0 || t.guid != device || t.shard != 0 || t.role != 0 || t.digest != p.digest {
        return None;
    }
    let r = cursor.replay()?;
    let (object_id, placement_key) = pool_keys_wire::placement_key_pair(key);
    let device_id = u64::from_le_bytes(device[..8].try_into().ok()?);
    let failure_domain = cursor.replay_domain()?;
    let persisted = cursor.array::<32>()?;
    if !cursor.is_finished() {
        return None;
    }
    let mut seal = Seal::new();
    seal.prefix(
        [object_id, placement_key, p.payload_len, r.per_target_bytes, epoch, r.seed],
        &[0, 1], p.domain, r.separates, 1,
    );
    seal.target(0, 0, 0, device_id, failure_domain);
    (seal.finish() == persisted).then_some(RootAuthority {
        len: p.payload_len,
        generation: p.generation,
        digest: p.digest,
    })
}
