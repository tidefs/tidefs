// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::collections::{btree_map::Entry, BTreeMap};

pub(super) enum Event {
    EntryReply,
    Forget(u64),
}

// A saturated count stays present until this attachment is discarded. An
// absent key represents zero; plain READDIR results do not charge a reference.
pub(super) fn account(table: &mut BTreeMap<u64, u64>, ino: u64, event: Event) {
    let slot = table.entry(ino);
    let current = match &slot {
        Entry::Vacant(_) => 0,
        Entry::Occupied(e) => *e.get(),
    };
    let next = include!("lookup_update.inc");
    match (slot, next) {
        (Entry::Occupied(e), 0) => {
            e.remove();
        }
        (Entry::Occupied(mut e), n) => {
            *e.get_mut() = n;
        }
        (Entry::Vacant(e), n) if n != 0 => {
            e.insert(n);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{account, BTreeMap, Event::*};
    #[test]
    fn finite_counts_drain_but_a_saturated_inode_never_disappears() {
        let mut table = BTreeMap::from([(8, u64::MAX - 1)]);
        account(&mut table, 8, EntryReply);
        account(&mut table, 8, EntryReply);
        account(&mut table, 9, EntryReply);
        account(&mut table, 9, EntryReply);
        account(&mut table, 8, Forget(u64::MAX));
        account(&mut table, 9, Forget(1));
        assert_eq!(table.get(&9), Some(&1));
        account(&mut table, 9, Forget(1));
        account(&mut table, 10, Forget(0));
        assert_eq!(table, BTreeMap::from([(8, u64::MAX)]));
    }
}
