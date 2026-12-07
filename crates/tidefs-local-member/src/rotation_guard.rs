// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Both generation observations use zero only for an absent valid primary.
pub(super) fn guard(tip: u64, even: u64, odd: u64) -> bool {
    if tip == 0 {
        return false;
    }
    let prior = tip - 1;
    if prior == 0 {
        true
    } else if prior % 2 == 0 {
        even == prior
    } else {
        odd == prior
    }
}
