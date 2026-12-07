// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RetiredKind {
    Filesystem,
    Volume,
}
impl RetiredKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Filesystem => "filesystem",
            Self::Volume => "volume",
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Retirement {
    pub kind: RetiredKind,
    pub generation: NonZeroU64,
    /// Both sides of the isolated retirement were present in this scan.
    pub transition_observed: bool,
}
impl Retirement {
    pub(super) fn refusal(self, dataset: DatasetId) -> Error {
        Error::UnsupportedRetirementRecord {
            dataset,
            kind: self.kind.name(),
            generation: self.generation.get(),
        }
    }
    fn matches(self, prior: &Dataset) -> bool {
        matches!(
            (self.kind, prior),
            (RetiredKind::Filesystem, Dataset::Filesystem(_))
                | (RetiredKind::Volume, Dataset::Volume(_))
        )
    }
    pub(super) fn decode(tag: u64, row: &[u8], revision: u64) -> Result<Self, Error> {
        let kind = match tag {
            3 => RetiredKind::Filesystem,
            4 => RetiredKind::Volume,
            _ => return Err(Error::InvalidLeaf),
        };
        let generation = u64_at(row, 24);
        if !include!("retirement_record.inc") {
            return Err(Error::InvalidLeaf);
        }
        Ok(Self {
            kind,
            generation: NonZeroU64::new(generation).ok_or(Error::InvalidLeaf)?,
            transition_observed: false,
        })
    }
}
pub(super) type Retirements = BTreeMap<[u8; 16], Retirement>;

/// Owned observations, not a file handle or a grant to attach or write.
pub struct PoolInventory {
    pub stamp: RootStamp,
    pub pairs: [crate::RootPair; 2],
    pub missing_root_copies: Option<u8>,
    pub member_bytes: u64,
    pub remaining_append_bytes: u64,
    pub recovery: Option<AppendRecovery>,
    pub filesystem_snapshots: Vec<(DatasetId, [u8; 16], NonZeroU64)>,
    pub volume_snapshots: Vec<(DatasetId, [u8; 16], NonZeroU64, u64)>,
    pub datasets: Vec<(DatasetId, DatasetInventory)>,
    pub retired: Vec<(DatasetId, Retirement)>,
}
impl MemberReader {
    // Keep this projection private: the live catalog alone is not sufficient
    // to re-encode mixed catalogs for writers or block range verification.
    pub(super) fn read_verified_catalog(
        &self,
        expectation: RootExpectation,
    ) -> Result<(PoolView<'_>, Retirements), Error> {
        self.inspect_catalog(expectation, CatalogUse::VerifyRetirements)
            .map(|(_, view, records)| (view, records))
    }
    pub fn inspect_inventory(
        &self,
        expectation: RootExpectation,
        check_append_space: bool,
    ) -> Result<PoolInventory, Error> {
        let (view, records) = self.read_verified_catalog(expectation)?;
        Ok(PoolInventory {
            stamp: view.stamp(),
            pairs: view.root_pairs(),
            missing_root_copies: view.missing_root_copies(),
            member_bytes: view.member_bytes(),
            remaining_append_bytes: view.remaining_append_bytes(),
            recovery: check_append_space
                .then(|| view.inspect_append_recovery())
                .transpose()?,
            filesystem_snapshots: view.filesystem_snapshots().collect(),
            volume_snapshots: view.volume_snapshots().collect(),
            datasets: view.dataset_inventory().collect(),
            retired: records
                .into_iter()
                .map(|(id, r)| (DatasetId(id), r))
                .collect(),
        })
    }
}
// Canonical live rows consist of ID, tag, capacity and immutable manifest
// reference. The walker has already checked all referenced bytes.
fn same_live(a: &Dataset, b: &Dataset) -> bool {
    match (a, b) {
        (Dataset::Volume(x), Dataset::Volume(y)) => {
            x.capacity == y.capacity && x.manifest == y.manifest
        }
        (Dataset::Filesystem(x), Dataset::Filesystem(y)) => x.manifest == y.manifest,
        _ => false,
    }
}

pub(super) fn check_successor(
    old: &PoolView<'_>,
    before: &Retirements,
    catalog: &Catalog,
    records: &mut Retirements,
    root: RecoveredRoot,
    start: u64,
) -> Result<(), Error> {
    // A prior record cannot vanish, be retyped, change age, or become live.
    for (id, prior) in before {
        let row = records.get_mut(id).ok_or(Error::InvalidRetirementHistory)?;
        if row.kind != prior.kind || row.generation != prior.generation {
            return Err(Error::InvalidRetirementHistory);
        }
        row.transition_observed = prior.transition_observed;
    }
    let mut added = records
        .iter_mut()
        .filter(|(id, _)| !before.contains_key(*id));
    if let Some((id, record)) = added.next() {
        if added.next().is_some() {
            return Err(Error::InvalidRetirementHistory);
        }
        let prior = old.catalog.get(id).ok_or(Error::InvalidRetirementHistory)?;
        let siblings_unchanged = catalog.len().checked_add(1) == Some(old.catalog.len())
            && catalog
                .iter()
                .all(|(k, v)| old.catalog.get(k).is_some_and(|p| same_live(p, v)));
        let placement = root.roots.catalog.offset == old.first_free
            && old.first_free.checked_add(BLOCK) == Some(root.roots.allocator.offset)
            && root.roots.allocator.offset.checked_add(BLOCK) == Some(start);
        if !include!("retired_inventory.inc") {
            return Err(Error::InvalidRetirementHistory);
        }
        record.transition_observed = true;
    } else {
        old.check_live_successor(catalog, root.stamp.generation)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retirement_must_be_isolated_and_a_retired_id_cannot_be_rebound() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let identity = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let mut pool =
            LocalPool::create_new(&path, identity, 2 * LABEL_AREA_BYTES + 48 * BLOCK).unwrap();
        let target = DatasetId([2; 16]);
        let sibling = DatasetId([1; 16]);
        pool.create_volume(target, BLOCK).unwrap();
        pool.create_volume(sibling, BLOCK).unwrap();
        drop(pool);
        let reader = MemberReader::open(&path, identity).unwrap();
        let old = reader.recover_pool(0).unwrap();
        // Decoded observations, not a fabricated member. The CLI test covers
        // genuine retirement publications and the read-only projection.
        let mut root = old.root;
        root.stamp.generation = root.stamp.generation.checked_add(1).unwrap();
        root.roots.catalog.offset = old.first_free;
        root.roots.allocator.offset = old.first_free + BLOCK;
        let end = old.first_free + 2 * BLOCK;
        let record = Retirement {
            kind: RetiredKind::Volume,
            generation: root.stamp.generation,
            transition_observed: false,
        };
        let before = Retirements::new();
        let mut records = Retirements::from([(target.0, record)]);
        let mut live = old.catalog.clone();
        live.remove(&target.0);
        let rejects = |old_records: &Retirements,
                       children: &Catalog,
                       new_records: &Retirements,
                       tip: RecoveredRoot,
                       start| {
            matches!(
                check_successor(
                    &old,
                    old_records,
                    children,
                    &mut new_records.clone(),
                    tip,
                    start
                ),
                Err(Error::InvalidRetirementHistory)
            )
        };
        assert!(rejects(&before, &live, &records, root, end + BLOCK));
        let mut unrelated = root;
        unrelated.roots.lifecycle.offset += BLOCK;
        assert!(rejects(&before, &live, &records, unrelated, end));
        if let Some(Dataset::Volume(v)) = live.get_mut(&sibling.0) {
            v.capacity += BLOCK;
        } else {
            unreachable!()
        }
        assert!(rejects(&before, &live, &records, root, end));
        live.insert(sibling.0, old.catalog[&sibling.0].clone());
        check_successor(&old, &before, &live, &mut records, root, end).unwrap();
        assert!(records[&target.0].transition_observed);
        assert!(rejects(
            &records,
            &old.catalog,
            &Retirements::new(),
            root,
            end
        ));
        for changed in [
            Retirement {
                kind: RetiredKind::Filesystem,
                ..record
            },
            Retirement {
                generation: old.stamp().generation,
                ..record
            },
        ] {
            assert!(rejects(
                &records,
                &live,
                &Retirements::from([(target.0, changed)]),
                root,
                end
            ));
        }
    }
}
