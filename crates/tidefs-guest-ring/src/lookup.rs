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
