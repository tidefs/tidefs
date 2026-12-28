// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One version of snapshot membership and the transaction floor it protects.
//! Neither a rollback image nor an ordinary write duplicates the name table.
use super::{FileSystemError, Result, SnapshotRecord, snapshot::snapshot_record_retains_data};
use std::{collections::BTreeMap, ops::Deref, sync::Arc};

type Names = BTreeMap<Vec<u8>, SnapshotRecord>;

#[derive(Clone, Debug, Default)]
struct Table {
    names: Names,
    retained: BTreeMap<u64, usize>,
    // Invalidation lives with membership, not on a mounted adapter. A
    // copy-on-write edit clears the witness even when Arc is unique.
    checked: Checked,
}

#[derive(Debug)]
struct CheckedMembership {
    bindings: tidefs_pool_runtime::SnapshotBindings,
    selected: tidefs_pool_runtime::DatasetRootRef,
    offered: tidefs_pool_runtime::DatasetRootRef,
}

#[derive(Debug, Default)]
struct Checked(std::sync::Mutex<Option<CheckedMembership>>);

impl Clone for Checked {
    fn clone(&self) -> Self { Self::default() }
}

impl PartialEq for Table {
    fn eq(&self, other: &Self) -> bool { self.names == other.names && self.retained == other.retained }
}
impl Eq for Table {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Snapshots(Arc<Table>);

fn held(record: &SnapshotRecord) -> Option<u64> {
    snapshot_record_retains_data(record).then_some(record.root.transaction_id)
}

fn replace_charge(index: &mut BTreeMap<u64, usize>, before: Option<u64>, next: Option<u64>) {
    if before == next { return; }
    if let Some(tx) = before {
        let count = index.get_mut(&tx).expect("retaining snapshot name");
        *count -= 1;
        if *count == 0 { index.remove(&tx); }
    }
    if let Some(tx) = next { *index.entry(tx).or_default() += 1; }
}

// Deliberately no DerefMut: neither imported roots nor a hold edit may
// change a retained transaction behind the rollback version's back.
impl Deref for Snapshots {
    type Target = Names;
    fn deref(&self) -> &Names { &self.0.names }
}

impl Snapshots {
    fn edit(&mut self) -> &mut Table {
        let table = Arc::make_mut(&mut self.0);
        table.checked = Checked::default();
        table
    }

    /// Offer only the exact root produced from this table. It cannot confer
    /// authority until the runtime selects those exact immutable bytes.
    pub(crate) fn stage_inherited_successor(&self, runtime: &tidefs_pool_runtime::PoolRuntime,
        offered: tidefs_pool_runtime::DatasetRootRef) -> bool {
        let Some(selected) = runtime.dataset_root(offered.dataset_id) else { return false; };
        let Ok(mut stamp) = self.0.checked.0.lock() else { return false; };
        let Some(checked) = stamp.as_mut() else { return false; };
        if !checked.bindings.same_selection(runtime, offered.dataset_id)
            || (checked.selected != selected && checked.offered != selected)
        {
            return false;
        }
        checked.selected = selected;
        checked.offered = offered;
        true
    }

    pub(crate) fn remember_bindings(&self, bindings: tidefs_pool_runtime::SnapshotBindings,
        selected: tidefs_pool_runtime::DatasetRootRef, offered: tidefs_pool_runtime::DatasetRootRef) {
        if let Ok(mut stamp) = self.0.checked.0.lock() {
            *stamp = Some(CheckedMembership { bindings, selected, offered });
        }
    }

    pub(crate) fn retains_data(&self) -> bool { !self.0.retained.is_empty() }

    pub(crate) fn transaction_floor(&self, generation: u64) -> Result<u64> {
        let Some((&tx, _)) = self.0.retained.last_key_value() else { return Ok(generation); };
        tx.checked_add(1).map(|next| generation.max(next)).ok_or(FileSystemError::CorruptState {
            reason: "mounted transaction id space is exhausted by retained snapshot roots",
        })
    }

    pub(crate) fn insert(&mut self, name: Vec<u8>, record: SnapshotRecord) -> Option<SnapshotRecord> {
        let next = held(&record);
        let table = self.edit();
        let prior = table.names.insert(name, record);
        replace_charge(&mut table.retained, prior.as_ref().and_then(held), next);
        prior
    }

    pub(crate) fn remove(&mut self, name: &[u8]) -> Option<SnapshotRecord> {
        let table = self.edit();
        let prior = table.names.remove(name)?;
        replace_charge(&mut table.retained, held(&prior), None);
        Some(prior)
    }

    pub(crate) fn release_stale_exports(&mut self) {
        for record in self.edit().names.values_mut() {
            if record.hold_tag.as_deref() == Some("export") {
                record.hold_count = record.hold_count.saturating_sub(1);
                record.hold_tag = None;
            }
        }
    }

    #[cfg(feature = "replication-io")]
    pub(crate) fn rebind(&mut self, mut visit: impl FnMut(&mut SnapshotRecord) -> Result<()>) -> Result<()> {
        let Table { names, retained, .. } = self.edit();
        for record in names.values_mut() {
            let before = held(record);
            let result = visit(record);
            replace_charge(retained, before, held(record));
            result?;
        }
        Ok(())
    }
}

#[test]
fn last_alias_removes_only_its_transaction() {
    let mut index = BTreeMap::new();
    replace_charge(&mut index, None, Some(41));
    replace_charge(&mut index, None, Some(59));
    replace_charge(&mut index, None, Some(59));
    replace_charge(&mut index, Some(59), None);
    assert_eq!(index.last_key_value(), Some((&59, &1)));
    replace_charge(&mut index, Some(59), Some(41));
    assert_eq!(index.last_key_value(), Some((&41, &2)));
}
