// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::collections::{btree_map::Entry, BTreeMap};

/// Lookup references for one attachment. A reset discards the counts, not the namespace.
/// Construct a new session only after fencing the previous attachment and its queues.
/// Counts do not grant permission to access an inode or to delete it.
pub struct LookupSession(pub(super) Option<Ledger>);

pub(super) struct Ledger {
    limit: usize,
    rows: BTreeMap<u64, u64>,
}

impl LookupSession {
    pub fn new(max_nodes: usize) -> Self {
        Self(Some(Ledger::new(max_nodes)))
    }

    /// Account for one positive entry before making the reply visible. If publication
    /// becomes uncertain, reset rather than roll back a possibly observed grant.
    pub fn grant_lookup(&mut self, id: u64) -> Result<()> {
        self.0.as_mut().ok_or_else(closed)?.grant(id)
    }

    pub fn reset(&mut self) {
        self.0 = None;
    }
}

pub(super) fn closed() -> io::Error {
    invalid("lookup session closed")
}

impl Ledger {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            rows: BTreeMap::new(),
        }
    }
    #[cfg(feature = "canonical-lookup")]
    pub(super) fn count(&self, id: u64) -> u64 {
        self.rows.get(&id).copied().unwrap_or(0)
    }
    pub(super) fn grant(&mut self, id: u64) -> Result<()> {
        let slots = self.rows.len();
        let limit = self.limit;
        let entry = self.rows.entry(id);
        let old = match &entry {
            Entry::Occupied(e) => *e.get(),
            Entry::Vacant(_) => 0,
        };
        let next = include!("lookup-grant.inc").ok_or_else(|| invalid("lookup grant refused"))?;
        *entry.or_insert(0) = next;
        Ok(())
    }

    /// The canonical writer allocates fresh generation-based inode IDs. Refuse
    /// a full lookup table before creating the name; do not charge on failure.
    #[cfg(feature = "canonical-lookup")]
    pub(super) fn with_new_lookup<T>(
        &mut self,
        create: impl FnOnce(&Self) -> std::result::Result<(std::num::NonZeroU64, T), i32>,
    ) -> std::result::Result<(u64, T), i32> {
        if self.rows.len() >= self.limit {
            return Err(12);
        }
        let (id, body) = create(self)?;
        let Entry::Vacant(slot) = self.rows.entry(id.get()) else {
            return Err(5);
        };
        slot.insert(1);
        Ok((id.get(), body))
    }
    /// LINK needs an existing lookup and capacity for its entry reply. Reserve
    /// on the already allocated row before letting storage change anything.
    /// A failed operation does not consume credit. The mutable borrow excludes
    /// FORGET between the capacity check and the infallible increment.
    #[cfg(feature = "canonical-lookup")]
    pub(super) fn with_extra_lookup<T>(
        &mut self,
        id: u64,
        op: impl FnOnce() -> std::result::Result<T, i32>,
    ) -> std::result::Result<T, i32> {
        let slots = self.rows.len();
        let limit = self.limit;
        let row = self.rows.get_mut(&id).ok_or(116)?;
        let old = *row;
        include!("link-credit.inc")
    }

    pub(super) fn forget(&mut self, id: u64, n: u64) -> Result<()> {
        let Entry::Occupied(mut entry) = self.rows.entry(id) else {
            return Err(invalid("no lookup for this node"));
        };
        let old = *entry.get();
        let next = include!("lookup-debit.inc").ok_or_else(|| invalid("lookup debit refused"))?;
        if next == 0 {
            entry.remove();
        } else {
            entry.insert(next);
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "canonical-lookup"))]
mod extra_lookup_tests {
    use super::*;
    #[test]
    fn credit_failure_never_calls_storage() {
        let mut l = Ledger::new(1);
        assert_eq!(
            l.with_extra_lookup::<()>(7, || panic!("unknown source")),
            Err(116)
        );
        l.rows.insert(7, u64::MAX);
        assert_eq!(
            l.with_extra_lookup::<()>(7, || panic!("saturated source")),
            Err(12)
        );
        assert_eq!(l.count(7), u64::MAX);
    }
}
