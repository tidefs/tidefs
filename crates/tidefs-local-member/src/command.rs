// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous file transport only. These addresses are neither pointers nor DMA mappings.
use crate::WriteBinding;
use tidefs_canonical_frame::{Kind, FRAME_BYTES};

pub type JoinCommand = [u8; 128];
// A private, 4 KiB aligned address window per simulated transport session.
const STAGING_BASE: u64 = 0x100_0000_0000;

pub(super) fn page(command: &JoinCommand, pages: usize) -> Option<usize> {
    let address = u64::from_le_bytes(command[24..32].try_into().unwrap());
    let offset = address.checked_sub(STAGING_BASE)?;
    if offset % FRAME_BYTES as u64 != 0 {
        return None;
    }
    let page = usize::try_from(offset / FRAME_BYTES as u64).ok()?;
    (page < pages).then_some(page)
}

pub(super) fn encode(binding: &WriteBinding, page: usize) -> JoinCommand {
    let mut out = [0; 128];
    let frame = &binding.placement.frame;
    let key = &frame.key;
    // page is allocated exclusively from the bounded file transport window.
    let address = STAGING_BASE + page as u64 * FRAME_BYTES as u64;
    out[..2].copy_from_slice(&1u16.to_le_bytes());
    out[2] = 2; // Join; flags and reserved bytes stay zero
    out[8..16].copy_from_slice(&binding.session.get().to_le_bytes());
    out[16..24].copy_from_slice(&binding.operation.get().to_le_bytes());
    out[24..32].copy_from_slice(&address.to_le_bytes());
    out[32..36].copy_from_slice(&(FRAME_BYTES as u32).to_le_bytes());
    let kind: u16 = match key.kind {
        Kind::Data => 1,
        Kind::Metadata => 2,
    };
    out[36..38].copy_from_slice(&kind.to_le_bytes());
    out[38..40].copy_from_slice(&1u16.to_le_bytes());
    out[40..56].copy_from_slice(&key.object.0);
    out[56..64].copy_from_slice(&key.version.to_le_bytes());
    out[64..72].copy_from_slice(&key.ordinal.to_le_bytes());
    out[72..104].copy_from_slice(&frame.digest);
    out[104..112].copy_from_slice(&binding.ticket.get().to_le_bytes());
    out[112..120].copy_from_slice(&binding.handle.get().to_le_bytes());
    out
}
