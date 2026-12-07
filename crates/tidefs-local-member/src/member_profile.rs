// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Identity-label bytes 8..16. The encoding is fixed; only the member's
//! allocation policy and number of external pack slots vary.
pub const MAX_SLOTS: u8 = 16;
const REUSE: u8 = 1;

pub fn encode(reuse: bool, slots: u8, redo: bool) -> [u8; 8] {
    [1, 0, slots, u8::from(reuse), u8::from(redo), 0, 0, 0]
}

/// Returns (reusable member slots, external pack slots). Fail closed on any
/// unknown bit, a superseded development label, or impossible configuration.
pub fn decode(field: [u8; 8]) -> Option<(bool, u8, bool)> {
    match field {
        [1, 0, 0, 0, 0, 0, 0, 0] => Some((false, 0, false)),
        [1, 0, slots @ 0..=MAX_SLOTS, REUSE, 0, 0, 0, 0] => Some((true, slots, false)),
        [1, 0, 0, REUSE, 1, 0, 0, 0] => Some((true, 0, true)),
        _ => None,
    }
}
