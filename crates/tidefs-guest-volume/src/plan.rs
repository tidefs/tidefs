// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
pub enum Action {
    Read(u64, u32),
    Id,
    Empty,
    IoError,
    Unsupported,
}

pub(crate) fn plan(
    kind: u32,
    sector: u64,
    input: u64,
    output: u64,
    capacity: u64,
    flush: bool,
) -> Action {
    include!("readonly-plan.inc")
}
