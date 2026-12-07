// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Common v1 control header for fixed-configuration, one-call holder RPCs.
use std::num::NonZeroU64 as Nz;
pub const HEADER: usize = 84;
pub fn header(
    pool: [u8; 16],
    sender: [u8; 16],
    inc: Nz,
    round: Nz,
    kind: u16,
    len: usize,
) -> [u8; HEADER] {
    let mut h = [0; HEADER];
    h[..4].copy_from_slice(b"TDRP");
    h[4..6].copy_from_slice(&1u16.to_le_bytes());
    h[8..10].copy_from_slice(&kind.to_le_bytes());
    h[12..16].copy_from_slice(&(HEADER as u32).to_le_bytes());
    h[16..20].copy_from_slice(&(len as u32).to_le_bytes());
    h[20..36].copy_from_slice(&pool);
    h[36..52].copy_from_slice(&sender);
    h[52..60].copy_from_slice(&inc.get().to_le_bytes());
    h[60..68].copy_from_slice(&round.get().to_le_bytes());
    h[76..].copy_from_slice(&1u64.to_le_bytes());
    h
}
