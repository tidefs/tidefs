// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Candidates share the selected tables and hold one ordered overlay of
//! edits, including inserts and tombstones. A candidate never becomes the
//! base for a second overlay. Membership changes require a complete join.
use super::{CanonicalPoolRoot, DatasetId, DatasetRootKind, DatasetRootRef, FileReservations,
    ObjectKey, PoolRuntimeError, Result, pool_root_wire::Dataset};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub(super) struct DatasetRows<V> {
    base: Arc<BTreeMap<DatasetId, V>>,
    edits: Vec<(DatasetId, Option<V>)>,
    count: usize,
}

impl<V> From<BTreeMap<DatasetId, V>> for DatasetRows<V> {
    fn from(base: BTreeMap<DatasetId, V>) -> Self {
        Self { count: base.len(), base: Arc::new(base), edits: Vec::new() }
    }
}

impl<V> Default for DatasetRows<V> {
    fn default() -> Self { BTreeMap::new().into() }
}

impl<V> DatasetRows<V> {
    pub(super) fn len(&self) -> usize { self.count }
    pub(super) fn is_empty(&self) -> bool { self.count == 0 }
    pub(super) fn contains_key(&self, id: &DatasetId) -> bool { self.get(id).is_some() }

    pub(super) fn get(&self, id: &DatasetId) -> Option<&V> {
        match self.edits.binary_search_by_key(id, |(key, _)| *key) {
            Ok(slot) => self.edits[slot].1.as_ref(),
            Err(_) => self.base.get(id),
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&DatasetId, &V)> {
        let mut selected = self.base.iter().peekable();
        let mut edits = self.edits.iter().peekable();
        std::iter::from_fn(move || loop {
            let Some((id, _)) = edits.peek() else { return selected.next(); };
            if let Some((old, _)) = selected.peek() {
                if *old < id { return selected.next(); }
                if *old == id { selected.next(); }
            }
            let (id, value) = edits.next()?;
            if let Some(value) = value.as_ref() { return Some((id, value)); }
        })
    }

    fn shares(&self, selected: &Self) -> bool {
        Arc::ptr_eq(&self.base, &selected.base) && selected.edits.is_empty()
    }

    fn check_owners(&self, selected: Option<&Self>, catalog: &super::CatalogRootJoin) -> Result<()> {
        if selected.is_some_and(|prior| self.shares(prior)) {
            for &(id, ref row) in &self.edits {
                if row.is_some() { catalog.validate_kind(id, DatasetRootKind::Filesystem)?; }
            }
        } else {
            let mut rows = catalog.0.iter();
            for (id, _) in self.iter() {
                let (_, kind) = rows.find(|(key, _)| key >= id).filter(|(key, _)| key == id)
                    .ok_or(PoolRuntimeError::CorruptRoot("typed root has no catalog entry"))?;
                super::validate_root_kind(*id, DatasetRootKind::Filesystem, *kind)?;
            }
        }
        Ok(())
    }
}

impl<V: Copy> DatasetRows<V> {
    pub(super) fn insert(&mut self, id: DatasetId, value: V) -> Option<V> {
        let old = self.update(id, Some(value));
        if old.is_none() { self.count += 1; }
        old
    }

    pub(super) fn remove(&mut self, id: &DatasetId) -> Option<V> {
        let old = self.update(*id, None)?;
        self.count -= 1;
        Some(old)
    }

    // Cold import constructs the base directly. Every later mutation is
    // visible in its candidate overlay, even if it is uniquely owned.
    fn update(&mut self, id: DatasetId, value: Option<V>) -> Option<V> {
        match self.edits.binary_search_by_key(&id, |(key, _)| *key) {
            Ok(slot) => std::mem::replace(&mut self.edits[slot].1, value),
            Err(slot) => {
                let old = self.base.get(&id).copied();
                if value.is_some() || old.is_some() {
                    if self.edits.is_empty() { self.edits.reserve_exact(1); }
                    self.edits.insert(slot, (id, value));
                }
                old
            }
        }
    }

    #[cfg(test)]
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&DatasetId, &V) -> bool) {
        let removed: Vec<_> = self.iter().filter_map(|(id, row)| (!keep(id, row)).then_some(*id)).collect();
        for id in removed { self.remove(&id); }
    }

    fn can_settle(&self, selected: &Self) -> bool {
        let expected = if Arc::ptr_eq(&self.base, &selected.base) { 2 } else { 1 };
        self.edits.is_empty() || Arc::strong_count(&self.base) == expected
    }

    fn settle(&mut self) -> Result<()> {
        if self.edits.is_empty() { return Ok(()); }
        let base = Arc::get_mut(&mut self.base).ok_or(PoolRuntimeError::CorruptRoot(
            "selected dataset table still has an outstanding candidate",
        ))?;
        for (id, value) in self.edits.drain(..) {
            match value { Some(row) => { base.insert(id, row); }, None => { base.remove(&id); } }
        }
        Ok(())
    }
}

impl<V> std::ops::Index<&DatasetId> for DatasetRows<V> {
    type Output = V;
    fn index(&self, id: &DatasetId) -> &V { self.get(id).expect("selected dataset") }
}

impl<V: PartialEq> PartialEq for DatasetRows<V> {
    fn eq(&self, other: &Self) -> bool { self.iter().eq(other.iter()) }
}

impl DatasetRows<u64> {
    pub(super) fn stage_reservation(&mut self, id: DatasetId, bytes: u64) {
        if bytes == 0 { let _ = self.remove(&id); } else { let _ = self.insert(id, bytes); }
    }
}

// The checked canonical bytes ARE the selected table. Never retain a
// second tree of decoded references. The decode at a lookup touches just
// one fixed-width row. The encoder streams all unchanged runs directly.
type Wire = [u8; Dataset::LEN];

fn row_id(row: &Wire) -> DatasetId {
    DatasetId::from_bytes(row[..16].try_into().expect("fixed-width ID"))
}

fn encode(root: DatasetRootRef, reserved: u64) -> Wire {
    Dataset { id: *root.dataset_id.as_bytes(), kind: root.kind as u8,
        key: *root.object_key.as_bytes(), generation: root.semantic_generation,
        digest: root.digest, reserved }.encode()
}

fn decode(row: &Wire) -> DatasetRootRef {
    let value = Dataset::decode(row);
    DatasetRootRef { dataset_id: DatasetId::from_bytes(value.id),
        kind: DatasetRootKind::decode(value.kind).expect("previously checked root kind"),
        semantic_generation: value.generation, digest: value.digest,
        object_key: ObjectKey::from_bytes32(value.key) }
}

#[derive(Clone, Debug, Default)]
pub(super) struct RootRows {
    base: Arc<Vec<Wire>>,
    edits: Vec<(DatasetId, Option<DatasetRootRef>)>,
    count: usize,
}

impl RootRows {
    pub(super) fn recover(wire: &super::pool_root_wire::Root<'_>) -> Result<(Self, FileReservations)> {
        let mut rows = Vec::with_capacity(wire.dataset_roots.len() / Dataset::LEN);
        let mut reservations = BTreeMap::new();
        let mut total = 0u64;
        let mut ordered = true;
        // Read a typed row once; keep its exact wire after these checks.
        let stored = wire.dataset_roots.chunks_exact(Dataset::LEN);
        for (row, value) in stored.zip(wire.datasets()) {
            let id = DatasetId::from_bytes(value.id);
            let kind = DatasetRootKind::decode(value.kind)?;
            if value.reserved != 0 {
                if kind != DatasetRootKind::Filesystem {
                    return Err(PoolRuntimeError::CorruptRoot("non-filesystem holds a file reservation"));
                }
                total = total.checked_add(value.reserved)
                    .ok_or(PoolRuntimeError::CorruptRoot("filesystem reservation total overflow"))?;
                reservations.insert(id, value.reserved);
            }
            ordered &= rows.last().is_none_or(|last| row_id(last) < id);
            rows.push(row.try_into().expect("fixed-width root"));
        }
        if !ordered {
            // Legacy decoders accepted arbitrary row order, not duplicates.
            rows.sort_unstable_by_key(row_id);
            if rows.windows(2).any(|pair| row_id(&pair[0]) == row_id(&pair[1])) {
                return Err(PoolRuntimeError::CorruptRoot("duplicate dataset-root identity"));
            }
        }
        Ok((Self { count: rows.len(), base: Arc::new(rows), edits: Vec::new() },
            FileReservations { bytes: reservations.into(), total }))
    }

    pub(super) fn len(&self) -> usize { self.count }
    pub(super) fn is_empty(&self) -> bool { self.count == 0 }
    pub(super) fn contains_key(&self, id: &DatasetId) -> bool { self.get(id).is_some() }

    fn previous(&self, id: &DatasetId) -> Option<DatasetRootRef> {
        self.base.binary_search_by_key(id, row_id).ok().map(|pos| decode(&self.base[pos]))
    }

    pub(super) fn get(&self, id: &DatasetId) -> Option<DatasetRootRef> {
        match self.edits.binary_search_by_key(id, |(key, _)| *key) {
            Ok(slot) => self.edits[slot].1,
            Err(_) => self.previous(id),
        }
    }

    fn update(&mut self, id: DatasetId, next: Option<DatasetRootRef>) -> Option<DatasetRootRef> {
        let old = match self.edits.binary_search_by_key(&id, |(key, _)| *key) {
            Ok(slot) => std::mem::replace(&mut self.edits[slot].1, next),
            Err(slot) => {
                let old = self.previous(&id);
                if next.is_none() && old.is_none() { return None; }
                if self.edits.is_empty() { self.edits.reserve_exact(1); }
                self.edits.insert(slot, (id, next));
                old
            }
        };
        match (old.is_some(), next.is_some()) {
            (true, false) => self.count -= 1,
            (false, true) => self.count += 1,
            _ => (),
        }
        old
    }

    pub(super) fn insert(&mut self, id: DatasetId, row: DatasetRootRef) -> Option<DatasetRootRef> {
        self.update(id, Some(row))
    }

    pub(super) fn remove(&mut self, id: &DatasetId) -> Option<DatasetRootRef> {
        self.update(*id, None)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (DatasetId, DatasetRootRef)> + '_ {
        let mut selected = self.base.iter().peekable();
        let mut edits = self.edits.iter().copied().peekable();
        std::iter::from_fn(move || loop {
            if let Some(row) = selected.peek() {
                let key = row_id(row);
                if edits.peek().is_none_or(|(id, _)| key < *id) {
                    return selected.next().map(|v| (key, decode(v)));
                }
                if edits.peek().is_some_and(|(id, _)| key == *id) { selected.next(); }
            }
            let (id, value) = edits.next()?;
            if let Some(row) = value { return Some((id, row)); }
        })
    }

    pub(super) fn values(&self) -> impl Iterator<Item = DatasetRootRef> + '_ {
        self.iter().map(|(_, row)| row)
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&DatasetId, &DatasetRootRef) -> bool) {
        let removed: Vec<_> = self.iter().filter_map(|(id, row)| (!keep(&id, &row)).then_some(id)).collect();
        for id in removed { self.remove(&id); }
    }

    fn shares(&self, selected: &Self) -> bool {
        Arc::ptr_eq(&self.base, &selected.base) && selected.edits.is_empty()
    }

    fn can_settle(&self, selected: &Self, prices: &FileReservations) -> bool {
        let expected = if Arc::ptr_eq(&self.base, &selected.base) { 2 } else { 1 };
        (self.edits.is_empty() && prices.bytes.edits.is_empty()) || Arc::strong_count(&self.base) == expected
    }

    /// Merge amount-only changes and semantic changes by ID. One ID
    /// produces one replacement, including when both fields change.
    fn changes<'a>(edits: &'a [(DatasetId, Option<DatasetRootRef>)], prices: &'a FileReservations)
        -> impl Iterator<Item = (DatasetId, Option<Option<DatasetRootRef>>, u64)> + 'a {
        let mut rows = edits.iter().copied().peekable();
        let mut amounts = prices.bytes.edits.iter().copied().peekable();
        std::iter::from_fn(move || {
            let id = match (rows.peek(), amounts.peek()) {
                (Some((a, _)), Some((b, _))) => *a.min(b),
                (Some((a, _)), None) => *a,
                (None, Some((b, _))) => *b,
                _ => return None,
            };
            let reserved = amounts.next_if(|(key, _)| *key == id).map_or_else(
                || prices.bytes.base.get(&id).copied().unwrap_or(0),
                |(_, amount)| amount.unwrap_or(0),
            );
            let row = rows.next_if(|(key, _)| *key == id).map(|(_, row)| row);
            Some((id, row, reserved))
        })
    }

    fn wire_change(old: Option<&Wire>, change: Option<Option<DatasetRootRef>>, reserved: u64) -> Option<Wire> {
        match change {
            Some(row) => row.map(|row| encode(row, reserved)),
            None => old.copied().map(|mut row| {
                row[Dataset::LEN - 8..].copy_from_slice(&reserved.to_le_bytes());
                row
            }),
        }
    }

    /// Check the compact wire and the sparse liability index as one
    /// authority. A deletion must not silently discard a live amount.
    fn check_prices(&self, prices: &FileReservations, selected: Option<&CanonicalPoolRoot>) -> Result<()> {
        let check = |id, amount| {
            if amount != 0 && !self.get(&id).is_some_and(|row| row.kind == DatasetRootKind::Filesystem) {
                return Err(PoolRuntimeError::CorruptRoot("filesystem reservation has no typed filesystem root"));
            }
            Ok(())
        };
        if selected.is_some_and(|prior| self.shares(&prior.dataset_roots)
            && prices.bytes.shares(&prior.file_reservations.bytes))
        {
            for (id, _, amount) in Self::changes(&self.edits, prices) { check(id, amount)?; }
        } else {
            for row in self.base.iter() {
                let expected = prices.bytes.base.get(&row_id(row)).copied().unwrap_or(0);
                let stored = u64::from_le_bytes(row[Dataset::LEN - 8..].try_into().expect("fixed-width reservation"));
                if stored != expected {
                    return Err(PoolRuntimeError::CorruptRoot("compact root and selected reservation disagree"));
                }
            }
            if prices.bytes.base.keys().any(|id| self.previous(id).is_none()) {
                return Err(PoolRuntimeError::CorruptRoot("selected reservation has no compact base row"));
            }
            let mut total = 0u64;
            for (id, amount) in prices.bytes.iter() {
                check(*id, *amount)?;
                total = total.checked_add(*amount).ok_or(PoolRuntimeError::CorruptRoot("filesystem reservation total overflow"))?;
            }
            if total != prices.total {
                return Err(PoolRuntimeError::CorruptRoot("filesystem reservation total disagrees with its rows"));
            }
        }
        Ok(())
    }

    pub(super) fn append_to(&self, out: &mut Vec<u8>, prices: &FileReservations) {
        let mut rest = self.base.as_slice();
        for (id, change, reserved) in Self::changes(&self.edits, prices) {
            let before = rest.partition_point(|row| row_id(row) < id);
            out.extend_from_slice(rest[..before].as_flattened());
            rest = &rest[before..];
            let present = rest.first().is_some_and(|row| row_id(row) == id);
            let old = if present { rest.first() } else { None };
            if let Some(wire) = Self::wire_change(old, change, reserved) {
                out.extend_from_slice(&wire);
            }
            if present { rest = &rest[1..]; }
        }
        out.extend_from_slice(rest.as_flattened());
    }

    fn settle(&mut self, prices: &FileReservations) -> Result<()> {
        if self.edits.is_empty() && prices.bytes.edits.is_empty() { return Ok(()); }
        let base = Arc::get_mut(&mut self.base).ok_or(PoolRuntimeError::CorruptRoot(
            "selected root rows still have an outstanding candidate",
        ))?;
        for (id, change, reserved) in Self::changes(&self.edits, prices) {
            let slot = base.binary_search_by_key(&id, row_id);
            let old = slot.as_ref().ok().map(|&at| &base[at]);
            match (slot, Self::wire_change(old, change, reserved)) {
                (Ok(at), Some(row)) => base[at] = row,
                (Ok(at), None) => { base.remove(at); }
                (Err(at), Some(row)) => base.insert(at, row),
                (Err(_), None) => (),
            }
        }
        self.edits.clear();
        if base.len() != self.count { return Err(PoolRuntimeError::CorruptRoot("root row count changed at settlement")); }
        Ok(())
    }
}

impl PartialEq for RootRows {
    fn eq(&self, other: &Self) -> bool { self.iter().eq(other.iter()) }
}

impl CanonicalPoolRoot {
    /// Called only on a checked canonical transition, before folding the
    /// edits into the selected base. Never compare the base pointer alone:
    /// the in-place fold intentionally keeps it across generations.
    pub(super) fn preserves_snapshot_bindings(&self, selected: &Self) -> bool {
        let rows = &self.dataset_roots;
        Arc::ptr_eq(&self.catalog.value, &selected.catalog.value)
            && rows.shares(&selected.dataset_roots)
            && rows.edits.iter().all(|(id, replacement)| {
                replacement.as_ref().is_some_and(|row| row.kind != DatasetRootKind::Snapshot
                    && rows.previous(id).is_some_and(|old| old.kind == row.kind))
            })
    }

    pub(super) fn validate_bindings(&self, selected: Option<&Self>) -> Result<()> {
        let catalog = self.catalog.checked()?;
        let table = &self.dataset_roots;
        let same_catalog = selected.filter(|old| Arc::ptr_eq(&self.catalog.value, &old.catalog.value));
        if let Some(old) = selected.filter(|_| same_catalog.is_none()) {
            self.check_incarnations(old)?;
        }
        if same_catalog.is_some_and(|old| table.shares(&old.dataset_roots))
            && table.edits.iter().all(|(id, row)| row.is_some() && table.previous(id).is_some())
        {
            for (id, reference) in &table.edits {
                let reference = reference.as_ref().expect("replacement");
                if *id != reference.dataset_id {
                    return Err(PoolRuntimeError::CorruptRoot("dataset-root table key differs from record identity"));
                }
                catalog.validate_kind(*id, reference.kind)?;
            }
        } else {
            catalog.validate_roots(table.iter())?;
        }
        table.check_prices(&self.file_reservations, selected)?;
        self.filesystem_reclaim_indexes.check_owners(same_catalog.map(|r| &r.filesystem_reclaim_indexes), catalog)
    }

    fn check_incarnations(&self, old: &Self) -> Result<()> {
        fn births(catalog: &super::RootCatalog) -> Vec<(DatasetId, DatasetRootKind, u64)> {
            let mut rows: Vec<_> = catalog.list_all().into_iter()
                .map(|(_, id, kind, birth, _, _)| (id, DatasetRootKind::from_dataset_type(kind), birth))
                .collect();
            rows.sort_unstable_by_key(|row| row.0);
            rows
        }
        let mut previous = births(&old.catalog).into_iter().peekable();
        for (id, kind, birth) in births(&self.catalog) {
            while previous.peek().is_some_and(|(key, _, _)| *key < id) { previous.next(); }
            let Some((_, prior_kind, prior_birth)) = previous.next_if(|(key, _, _)| *key == id) else { continue; };
            super::validate_root_kind(id, prior_kind, kind)?;
            if prior_birth == birth { continue; }
            // Reconciled snapshots may change this stamp only together
            // with a new typed snapshot reference. Filesystem and volume
            // replacements never inherit a different incarnation.
            if !self.dataset_roots.get(&id).is_some_and(|row|
                row.kind == DatasetRootKind::Snapshot && old.dataset_roots.get(&id) != Some(row))
            {
                return Err(PoolRuntimeError::CorruptRoot("staged catalog reuses a selected dataset incarnation"));
            }
        }
        Ok(())
    }

    pub(super) fn can_settle(&self, selected: &Self) -> bool {
        self.dataset_roots.can_settle(&selected.dataset_roots, &self.file_reservations)
            && self.filesystem_reclaim_indexes.can_settle(&selected.filesystem_reclaim_indexes)
            && self.file_reservations.bytes.can_settle(&selected.file_reservations.bytes)
    }

    /// Run only after verified publication and dropping the old root.
    pub(super) fn settle(&mut self) -> Result<()> {
        // Preflight all mutated bases before folding any of them. A
        // retained old root may not leave only half the prices installed.
        let unique = |strong, weak| strong == 1 && weak == 0;
        let roots_staged = !self.dataset_roots.edits.is_empty() || !self.file_reservations.bytes.edits.is_empty();
        let reclaim = &self.filesystem_reclaim_indexes;
        let prices = &self.file_reservations.bytes;
        if (roots_staged && !unique(Arc::strong_count(&self.dataset_roots.base), Arc::weak_count(&self.dataset_roots.base)))
            || (!reclaim.edits.is_empty() && !unique(Arc::strong_count(&reclaim.base), Arc::weak_count(&reclaim.base)))
            || (!prices.edits.is_empty() && !unique(Arc::strong_count(&prices.base), Arc::weak_count(&prices.base)))
        {
            return Err(PoolRuntimeError::CorruptRoot("canonical table still has an outstanding candidate"));
        }
        self.dataset_roots.settle(&self.file_reservations)?;
        self.filesystem_reclaim_indexes.settle()?;
        self.file_reservations.bytes.settle()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(n: u8, generation: u64) -> DatasetRootRef {
        DatasetRootRef {
            dataset_id: DatasetId::from_bytes([n; 16]), kind: DatasetRootKind::Filesystem,
            semantic_generation: generation, object_key: ObjectKey::from_bytes32([n ^ 0x55; 32]),
            digest: [n ^ 0xaa; 32],
        }
    }

    // Independent full encoder: always rebuild every row in map order.
    fn full(rows: &BTreeMap<DatasetId, (DatasetRootRef, u64)>) -> Vec<u8> {
        let mut bytes = Vec::new();
        for (id, (root, reserved)) in rows {
            bytes.extend_from_slice(id.as_bytes());
            bytes.push(root.kind as u8);
            bytes.extend_from_slice(&root.semantic_generation.to_le_bytes());
            bytes.extend_from_slice(root.object_key.as_bytes());
            bytes.extend_from_slice(&root.digest);
            bytes.extend_from_slice(&reserved.to_le_bytes());
        }
        bytes
    }

    fn fixture() -> (RootRows, FileReservations, BTreeMap<DatasetId, (DatasetRootRef, u64)>) {
        let first = reference(2, 1);
        let last = reference(7, 2);
        let rows = BTreeMap::from([(first.dataset_id, (first, 11)), (last.dataset_id, (last, 0))]);
        let compact = full(&rows).chunks_exact(Dataset::LEN)
            .map(|wire| wire.try_into().unwrap()).collect();
        (RootRows { base: Arc::new(compact), edits: Vec::new(), count: 2 },
         FileReservations { bytes: BTreeMap::from([(first.dataset_id, 11)]).into(), total: 11 }, rows)
    }

    #[test]
    fn splice_and_settle_match_an_independent_complete_encoder() {
        for operations in [vec![0], vec![1], vec![2], vec![3], vec![3, 0, 1, 2, 4]] {
            let (old, old_prices, mut expected) = fixture();
            let old_wire = full(&expected);
            let mut rows = old.clone();
            let mut prices = old_prices.clone();
            for operation in operations {
                match operation {
                    0 => {
                        let row = reference(3, 5);
                        rows.insert(row.dataset_id, row);
                        prices.set(row.dataset_id, 29).unwrap();
                        expected.insert(row.dataset_id, (row, 29));
                    }
                    1 => {
                        let row = reference(7, 9);
                        rows.insert(row.dataset_id, row);
                        expected.get_mut(&row.dataset_id).unwrap().0 = row;
                    }
                    2 => {
                        let id = reference(2, 1).dataset_id;
                        rows.remove(&id);
                        prices.set(id, 0).unwrap();
                        expected.remove(&id);
                    }
                    3 => {
                        let id = reference(7, 2).dataset_id;
                        prices.set(id, 43).unwrap();
                        expected.get_mut(&id).unwrap().1 = 43;
                    }
                    _ => {
                        let id = reference(3, 5).dataset_id;
                        prices.set(id, 0).unwrap();
                        expected.get_mut(&id).unwrap().1 = 0;
                    }
                }
            }
            let mut spliced = Vec::new();
            rows.check_prices(&prices, None).unwrap();
            rows.append_to(&mut spliced, &prices);
            assert_eq!(spliced, full(&expected));
            assert_eq!(old.base.as_slice().as_flattened(), old_wire.as_slice());
            assert!(rows.settle(&prices).is_err(), "cannot fold while the predecessor is held");
            drop((old, old_prices));
            rows.settle(&prices).unwrap();
            prices.bytes.settle().unwrap();
            rows.check_prices(&prices, None).unwrap();
            assert_eq!(rows.base.as_slice().as_flattened(), spliced.as_slice());
        }
    }

    #[test]
    fn legacy_import_orders_rows_and_refuses_duplicate_identities() {
        let (_, _, expected) = fixture();
        let sorted = full(&expected);
        let (first, last) = sorted.split_at(Dataset::LEN);
        let payload = |left: &[u8], right: &[u8]| {
            let mut bytes = b"TFSPOOL1".to_vec();
            bytes.extend_from_slice(&2u16.to_le_bytes());
            bytes.extend_from_slice(&1u64.to_le_bytes());
            for count in [0u32, 0, 2, 0, 0] { bytes.extend_from_slice(&count.to_le_bytes()); }
            bytes.push(0);
            bytes.extend_from_slice(left);
            bytes.extend_from_slice(right);
            let checksum = super::super::blake3::hash(&bytes);
            bytes.extend_from_slice(checksum.as_bytes());
            bytes
        };
        let reversed = payload(last, first);
        let wire = super::super::pool_root_wire::Root::decode(&reversed).unwrap();
        let (rows, prices) = RootRows::recover(&wire).unwrap();
        rows.check_prices(&prices, None).unwrap();
        assert_eq!(rows.base.as_slice().as_flattened(), sorted.as_slice());
        let duplicate = payload(first, first);
        let wire = super::super::pool_root_wire::Root::decode(&duplicate).unwrap();
        assert!(RootRows::recover(&wire).is_err());
    }

    #[test]
    fn stale_price_or_deleted_owner_cannot_silently_disappear_from_wire() {
        let (mut rows, prices, _) = fixture();
        let id = reference(2, 1).dataset_id;
        let wrong = FileReservations { bytes: BTreeMap::from([(id, 12)]).into(), total: 12 };
        assert!(rows.check_prices(&wrong, None).is_err());
        rows.remove(&id);
        assert!(rows.check_prices(&prices, None).is_err());
    }

    #[test]
    fn membership_change_keeps_untouched_rows_in_the_same_base() {
        let removed = DatasetId::from_bytes([1; 16]);
        let kept = DatasetId::from_bytes([2; 16]);
        let old = DatasetRows::from(BTreeMap::from([(removed, 10u64), (kept, 20)]));
        let mut next = old.clone();
        next.retain(|id, _| *id != removed);
        assert!(next.shares(&old));
        assert!(std::ptr::eq(next.get(&kept).unwrap(), old.get(&kept).unwrap()));
        assert_eq!(next.len(), 1);
        assert_eq!(next.edits, vec![(removed, None)]);
        let alias = old.clone();
        assert!(!next.can_settle(&old));
        drop(alias);
        assert!(next.can_settle(&old));
        drop(old);
        next.settle().unwrap();
        assert_eq!(next.iter().map(|(id, v)| (*id, *v)).collect::<Vec<_>>(), vec![(kept, 20)]);
    }
}
