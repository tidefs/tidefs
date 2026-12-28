// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A checkpoint can omit an existing version or move it, never insert a
//! new key. Empty vectors are tombstones; missing entries borrow the original
//! version list. Only a selected plan may install these edits.
use super::{is_stats_internal_key, LocalObjectStore, ObjectKey, ObjectLocation, Result,
    StoreError, StoreHistory, StoreIndex};
use std::collections::BTreeMap;
use std::ops::Range;

#[derive(Default)]
pub(super) struct Edit {
    rows: StoreHistory,
    current: BTreeMap<ObjectKey, Option<ObjectLocation>>,
    pub(super) count: usize,
}

impl Edit {
    pub(super) fn records<'a>(&'a self, key: &ObjectKey, base: &'a [ObjectLocation]) -> &'a [ObjectLocation] {
        self.rows.get(key).map_or(base, Vec::as_slice)
    }

    pub(super) fn live(&self, key: &ObjectKey, previous: ObjectLocation) -> Option<ObjectLocation> {
        self.current.get(key).copied().unwrap_or(Some(previous))
    }

    pub(super) fn retains_index(&self) -> bool { self.current.is_empty() }

    pub(super) fn contains(&self, history: &StoreHistory, key: &ObjectKey) -> bool {
        history.get(key).is_some_and(|base| !self.records(key, base).is_empty())
    }

    pub(super) fn entries<'a>(&'a self, history: &'a StoreHistory)
        -> impl Iterator<Item = (&'a ObjectKey, &'a [ObjectLocation])> + 'a
    {
        history.iter().filter_map(move |(key, base)| {
            let records = self.records(key, base);
            (!records.is_empty()).then_some((key, records))
        })
    }

    /// Run the predicate exactly once per version, including charged
    /// retirement and queue decisions. Do not copy unchanged version lists.
    pub(super) fn retain(&mut self, key: &ObjectKey, base: &[ObjectLocation],
        mut keep: impl FnMut(&ObjectLocation) -> bool) -> usize
    {
        if let Some(rows) = self.rows.get_mut(key) {
            rows.retain(keep);
            return rows.len();
        }
        let Some(first) = base.iter().position(|v| !keep(v)) else { return base.len(); };
        let mut next = base[..first].to_vec();
        next.extend(base[first + 1..].iter().filter(|v| keep(v)).copied());
        let len = next.len();
        self.rows.insert(*key, next);
        len
    }

    pub(super) fn omit(&mut self, history: &StoreHistory, index: &StoreIndex, key: ObjectKey) -> bool {
        if index.contains_key(&key) { self.current.insert(key, None); }
        if !self.contains(history, &key) { return false; }
        self.rows.insert(key, Vec::new());
        true
    }

    #[cfg(target_os = "linux")]
    pub(super) fn keeps(&self, location: ObjectLocation) -> bool {
        self.rows.get(&location.key).is_none_or(|rows| {
            rows.binary_search_by_key(&location.sequence, |row| row.sequence)
                .is_ok_and(|at| rows[at] == location)
        })
    }

    /// Omission decisions finish before movement. Enumerate only edited
    /// keys. The kept lists are subsequences of the selected histories.
    #[cfg(target_os = "linux")]
    pub(super) fn omissions(&self, history: &StoreHistory) -> Result<Vec<ObjectLocation>> {
        let mut omitted = Vec::new();
        for (key, rows) in &self.rows {
            let mut retained = rows.iter().peekable();
            let base = history.get(key).ok_or(StoreError::InvalidOptions {
                reason: "checkpoint edit lost its source history",
            })?;
            for previous in base {
                if retained.next_if_eq(&previous).is_none() { omitted.push(*previous); }
            }
            if retained.next().is_some() {
                return Err(StoreError::InvalidOptions { reason: "checkpoint changed a retained version before placement" });
            }
        }
        Ok(omitted)
    }

    /// Origin and ordering are fixed by the inventory, not by a worker.
    pub(super) fn relocate(&mut self, history: &StoreHistory, index: &StoreIndex,
        key: ObjectKey, from: ObjectLocation, to: ObjectLocation) -> Result<()>
    {
        let base = history.get(&key)
            .ok_or(StoreError::InvalidOptions { reason: "relocation lost its indexed key" })?;
        let records = self.rows.entry(key).or_insert_with(|| base.clone());
        let previous = records.iter_mut().find(|row| **row == from)
            .ok_or(StoreError::InvalidOptions { reason: "relocation lost its indexed version" })?;
        *previous = to;
        if index.get(&key) == Some(&from) { self.current.insert(key, Some(to)); }
        Ok(())
    }

    pub(super) fn ranges(&self, history: &StoreHistory, limit: u64) -> Result<Vec<Range<u64>>> {
        self.entries(history).flat_map(|(_, records)| records).map(|row| {
            let end = row.record_offset.checked_add(LocalObjectStore::checked_record_total_len_u64(row.payload_len))
                .filter(|&end| end <= limit)
                .ok_or(StoreError::InvalidOptions { reason: "held raw record leaves member geometry" })?;
            Ok(row.record_offset..end)
        }).collect()
    }

    pub(super) fn install(self, store: &mut LocalObjectStore) {
        let mut index = store.index.write().unwrap();
        let mut history = store.history.write().unwrap();
        for (key, selected) in self.current {
            if let Some(next) = selected {
                *index.get_mut(&key).expect("relocated current record") = next;
            } else {
                let old = index.remove(&key).expect("retired current record");
                if !is_stats_internal_key(key) {
                    store.stats_live_objects -= 1;
                    store.stats_live_bytes -= old.payload_len;
                }
            }
        }
        for (key, versions) in self.rows {
            if versions.is_empty() { history.remove(&key); }
            else { *history.get_mut(&key).expect("retained history") = versions; }
        }
    }
}

/// Both internal key families use their first eight bytes verbatim. The
/// inventory uses the lexicographic byte order of the complete ObjectKey.
#[cfg(target_os = "linux")]
fn family(prefix: [u8; 8]) -> std::ops::RangeInclusive<ObjectKey> {
    let bound = |fill| {
        let mut bytes = [fill; 32];
        bytes[..8].copy_from_slice(&prefix);
        ObjectKey::from_bytes32(bytes)
    };
    bound(0)..=bound(255)
}

/// The two authority passes before this visit have already applied their
/// explicit edits. Any remaining removal must have one of these causes.
/// Pins and queue rows are exclusions only and never create candidates.
#[cfg(target_os = "linux")]
pub(super) fn visit_candidates(
    records: &super::raw_space::Selected, history: &StoreHistory, index: &StoreIndex,
    retired: &std::collections::BTreeSet<u64>, verified_ceiling: Option<ObjectLocation>,
    usage: &std::collections::BTreeSet<ObjectKey>,
    mut visit: impl FnMut(&ObjectKey, &[ObjectLocation]),
) -> Result<()> {
    let anchor = super::committed_root_key();
    let ceiling = crate::pool_receipt_generation_high_water_key();
    let anchors = [Some(anchor), verified_ceiling.map(|_| ceiling)];
    let bookkeeping = |key| super::is_dead_object_reclaim_entry_state_key(key)
        || (super::is_pool_pending_deletion_key(key) && !index.contains_key(&key));
    for prefix in [super::DEAD_OBJECT_RECLAIM_ENTRY_KEY_PREFIX, super::POOL_PENDING_DELETION_KEY_PREFIX] {
        for (key, rows) in history.range(family(prefix)) {
            if bookkeeping(*key) { visit(key, rows); }
        }
    }
    for key in anchors.iter().flatten().filter(|key| !usage.contains(*key)).chain(usage.iter()) {
        if !bookkeeping(*key) {
            if let Some(rows) = history.get(key) { visit(key, rows); }
        }
    }
    // Several old births of one key can be retired. Apply the predicate
    // once to its ordered history, including any previous sparse edits.
    let mut additional = std::collections::BTreeSet::new();
    for &birth in retired {
        let key = records.at_birth(birth)?.key;
        if !bookkeeping(key) && !anchors.contains(&Some(key)) && !usage.contains(&key) {
            additional.insert(key);
        }
    }
    for key in additional {
        let rows = history.get(&key).ok_or(StoreError::InvalidOptions { reason: "retired birth lost its history" })?;
        visit(&key, rows);
    }
    Ok(())
}
