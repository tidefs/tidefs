// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Physical placement of canonical replayable root redo and its envelope bound.
use super::{member_label::LABEL_AREA_BYTES, wire::FRAME_BYTES};
use core::num::NonZeroU64;

const BLOCK: u64 = FRAME_BYTES as u64;
const START_BLOCK: u64 = 3;
pub const SLOTS: u64 = include!("redo_slots.inc");
// A full 128 KiB ublk write may exceed the old 28-credit limit and
// otherwise force one storage barrier per frame through the Join path.
pub const MAX_ROWS: usize = 50;
const SLOT_BLOCKS: u64 = 1 + MAX_ROWS as u64;
pub const LABEL_END: u64 = (START_BLOCK + SLOTS * SLOT_BLOCKS) * BLOCK;
const _: () = assert!(LABEL_END <= LABEL_AREA_BYTES);

pub const fn slot_start(slot: u64) -> u64 {
    assert!(slot < SLOTS);
    (START_BLOCK + slot * SLOT_BLOCKS) * BLOCK
}

pub const fn relative(g: NonZeroU64) -> u64 {
    include!("redo_offset.inc")
}
