// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/// May this request touch guest memory or finish? The caller holds the queue
/// state stable across the actual effect. Phase 2 serves; phase 3 drains.
/// The counters come from the binding, not from a guest descriptor.
pub fn allows_ticket(
    phase: u8,
    epoch: u64,
    serial: u64,
    head: u16,
    ticket_epoch: u64,
    ticket_serial: u64,
    ticket_head: u16,
) -> bool {
    if phase != 2 && phase != 3 {
        return false;
    }
    if epoch != ticket_epoch || serial != ticket_serial {
        return false;
    }
    head == ticket_head
}
