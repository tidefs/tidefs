// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded copy-on-write insertion and replacement. The Pool's reserved
//! metadata allocator supplies positions, in child-before-parent order.

use tidefs_canonical_frame::{
    overwrite_arena::{page::{child_slot, ExpectedPage, Key, Tree, SLOT_LIMIT}, root::TreeRoot, ArenaRef},
    DatasetId, FRAME_BYTES,
};

pub const POINT_PAGES: usize = 9;

pub trait Staging {
    type Error;

    fn read(&mut self, reference: ArenaRef, frame: &mut [u8; FRAME_BYTES]) -> Result<(), Self::Error>;
    fn allocate(&mut self) -> Result<ArenaRef, Self::Error>;
    fn stage(&mut self, reference: ArenaRef, frame: &[u8; FRAME_BYTES]) -> Result<(), Self::Error>;
    fn replaced(&mut self, reference: ArenaRef);
}

#[derive(Debug)]
pub enum Error<E> {
    Storage(E),
    Page(tidefs_canonical_frame::overwrite_arena::page::PageError),
    Conflict,
    Bound,
}

impl<E: core::fmt::Display> core::fmt::Display for Error<E> {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Storage(error) => error.fmt(out),
            Self::Page(error) => write!(out, "arena page: {error:?}"),
            Self::Conflict => out.write_str("predecessor row differs"),
            Self::Bound => out.write_str("arena point edit exceeds its bound"),
        }
    }
}

/// Require an exact predecessor row, or require absence for an insertion.
/// Neither a successful plan nor an error releases the caller's held slots.
pub fn change<S: Staging>(
    staging: &mut S, root: TreeRoot, dataset: DatasetId, tree: Tree,
    previous: Option<&[u8]>, replacement: &[u8],
) -> Result<TreeRoot, Error<S::Error>> {
    let key = tree.row_key(replacement).ok_or(Error::Conflict)?;
    if previous.is_some_and(|row| tree.row_key(row) != Some(key)) { return Err(Error::Conflict); }
    let mut edit = Edit { staging, previous, replacement, key, spent: 0 };
    let expected = root.expected(dataset, tree);
    let (left, right) = edit.change_page(expected)?;
    edit.finish_root(expected, left, right)
}

/// The physical leaf can check a replacement and insertion against the
/// same predecessor. Any split uses the ordinary leaf packing rules.
pub fn replace_and_insert_physical_leaf<S: Staging>(
    staging: &mut S, root: TreeRoot, dataset: DatasetId,
    previous: &[u8], replacement: &[u8], inserted: &[u8],
) -> Result<TreeRoot, Error<S::Error>> {
    if root.level != 0 { return Err(Error::Conflict); }
    let tree = Tree::PhysicalGrain;
    let key = tree.row_key(previous).ok_or(Error::Conflict)?;
    let new_key = tree.row_key(inserted).ok_or(Error::Conflict)?;
    if tree.row_key(replacement) != Some(key) || key == new_key { return Err(Error::Conflict); }
    let expected = root.expected(dataset, tree);
    let mut frame = [0; FRAME_BYTES];
    staging.read(expected.reference, &mut frame).map_err(Error::Storage)?;
    let page = expected.verify(&frame).map_err(Error::Page)?;
    let mut rows: Vec<_> = page.leaves().collect();
    let find = |row: &&[u8]| tree.row_key(row).expect("verified row width");
    let old = rows.binary_search_by_key(&key, find).map_err(|_| Error::Conflict)?;
    if rows[old] != previous { return Err(Error::Conflict); }
    let new = rows.binary_search_by_key(&new_key, find).err().ok_or(Error::Conflict)?;
    rows[old] = replacement;
    rows.insert(new, inserted);
    staging.replaced(expected.reference);
    let mut edit = Edit { staging, previous: Some(previous), replacement, key, spent: 0 };
    let (left, right) = edit.pack_leaf(expected, &rows)?;
    edit.finish_root(expected, left, right)
}

/// Remove an exact row, rebalancing at most one sibling per level.
pub fn remove<S: Staging>(
    staging: &mut S, root: TreeRoot, dataset: DatasetId, tree: Tree, previous: &[u8],
) -> Result<TreeRoot, Error<S::Error>> {
    let key = tree.row_key(previous).ok_or(Error::Conflict)?;
    let mut edit = Edit { staging, previous: Some(previous), replacement: &[], key, spent: 0 };
    let expected = root.expected(dataset, tree);
    let mut rows = edit.remove_row(expected)?;
    if expected.level > 0 && rows.count() == 1 {
        let child = rows.children.pop().expect("one remaining child");
        debug_assert!(child.is_root);
        return Ok(TreeRoot { reference: child.reference, level: child.level });
    }
    let root = edit.write(expected, &rows.into_bytes())?;
    Ok(TreeRoot { reference: root.reference, level: root.level })
}

struct Rows {
    children: Vec<ExpectedPage>,
    leaves: Vec<Vec<u8>>,
}

impl Rows {
    fn count(&self) -> usize { self.children.len() + self.leaves.len() }

    fn into_bytes(self) -> Vec<u8> {
        if self.children.is_empty() { return self.leaves.concat(); }
        self.children.into_iter().map(child_slot).collect::<Vec<_>>().concat()
    }
}

struct Edit<'a, S> {
    staging: &'a mut S,
    previous: Option<&'a [u8]>,
    replacement: &'a [u8],
    key: Key,
    spent: usize,
}

impl<S: Staging> Edit<'_, S> {
    fn write(&mut self, mut expected: ExpectedPage, rows: &[u8]) -> Result<ExpectedPage, Error<S::Error>> {
        if self.spent == POINT_PAGES { return Err(Error::Bound); }
        self.spent += 1;
        let mut frame = [0; FRAME_BYTES];
        expected.reference = self.staging.allocate().map_err(Error::Storage)?;
        expected.reference = expected.encode(rows, &mut frame).map_err(Error::Page)?;
        self.staging.stage(expected.reference, &frame).map_err(Error::Storage)?;
        Ok(expected)
    }

    fn change_page(&mut self, expected: ExpectedPage) -> Result<(ExpectedPage, Option<ExpectedPage>), Error<S::Error>> {
        let mut frame = [0; FRAME_BYTES];
        self.staging.read(expected.reference, &mut frame).map_err(Error::Storage)?;
        let page = expected.verify(&frame).map_err(Error::Page)?;
        self.staging.replaced(expected.reference);
        if expected.level == 0 {
            let mut rows: Vec<_> = page.leaves().collect();
            match (rows.binary_search_by_key(&self.key, |row| expected.tree.row_key(row).expect("verified row width")), self.previous) {
                (Ok(i), Some(previous)) if rows[i] == previous => rows[i] = self.replacement,
                (Err(i), None) => rows.insert(i, self.replacement),
                _ => return Err(Error::Conflict),
            }
            return self.pack_leaf(expected, &rows);
        }
        let mut children: Vec<_> = page.children().collect();
        let index = children.partition_point(|child| child.lower <= self.key).checked_sub(1).ok_or(Error::Conflict)?;
        let (left, right) = self.change_page(children[index])?;
        children[index] = left;
        if let Some(right) = right { children.insert(index + 1, right); }
        let split_key = (children.len() > SLOT_LIMIT).then(|| children[SLOT_LIMIT / 2].lower);
        let slots: Vec<_> = children.into_iter().map(child_slot).collect();
        self.pack(expected, slots.concat(), slots[0].len(), split_key)
    }

    fn read_rows(&mut self, expected: ExpectedPage) -> Result<Rows, Error<S::Error>> {
        let mut frame = [0; FRAME_BYTES];
        self.staging.read(expected.reference, &mut frame).map_err(Error::Storage)?;
        let page = expected.verify(&frame).map_err(Error::Page)?;
        Ok(Rows { children: page.children().collect(), leaves: page.leaves().map(<[u8]>::to_vec).collect() })
    }

    fn remove_row(&mut self, expected: ExpectedPage) -> Result<Rows, Error<S::Error>> {
        let mut rows = self.read_rows(expected)?;
        self.staging.replaced(expected.reference);
        if expected.level == 0 {
            let index = rows.leaves.binary_search_by_key(&self.key, |row| {
                expected.tree.row_key(row).expect("verified row width")
            }).map_err(|_| Error::Conflict)?;
            if Some(rows.leaves[index].as_slice()) != self.previous { return Err(Error::Conflict); }
            rows.leaves.remove(index);
            return Ok(rows);
        }
        let index = rows.children.partition_point(|child| child.lower <= self.key).checked_sub(1).ok_or(Error::Conflict)?;
        let child = rows.children[index];
        let edited = self.remove_row(child)?;
        let minimum = SLOT_LIMIT / 2;
        if edited.count() >= minimum {
            rows.children[index] = self.write(child, &edited.into_bytes())?;
            return Ok(rows);
        }
        let left_index = if index == 0 { 0 } else { index - 1 };
        let left = rows.children[left_index];
        let right = rows.children[left_index + 1];
        let (mut joined, mut sibling) = if index == left_index {
            let sibling = self.read_rows(right)?;
            self.staging.replaced(right.reference);
            (edited, sibling)
        } else {
            let sibling = self.read_rows(left)?;
            self.staging.replaced(left.reference);
            (sibling, edited)
        };
        joined.children.append(&mut sibling.children);
        joined.leaves.append(&mut sibling.leaves);
        let bounds = ExpectedPage { upper: right.upper, ..left };
        if expected.is_root && rows.children.len() == 2 && joined.count() <= SLOT_LIMIT {
            // Collapse straight to a new root rather than staging a child
            // (which might become too small) and rewriting that child again.
            let merged = self.write(ExpectedPage { is_root: true, ..bounds }, &joined.into_bytes())?;
            rows.children = vec![merged];
            return Ok(rows);
        }
        let split = (joined.count() > SLOT_LIMIT).then(|| if child.level == 0 {
            child.tree.row_key(&joined.leaves[minimum]).expect("verified row width")
        } else { joined.children[minimum].lower });
        let width = if child.level == 0 { child.tree.leaf_bytes() } else { child_slot(child).len() };
        let (left, right) = self.pack(bounds, joined.into_bytes(), width, split)?;
        rows.children[left_index] = left;
        if let Some(right) = right { rows.children[left_index + 1] = right; }
        else { rows.children.remove(left_index + 1); }
        Ok(rows)
    }

    fn finish_root(&mut self, old: ExpectedPage, left: ExpectedPage, right: Option<ExpectedPage>) -> Result<TreeRoot, Error<S::Error>> {
        let root = match right {
            None => left,
            Some(right) => self.write(ExpectedPage { level: old.level + 1, ..old }, &[child_slot(left), child_slot(right)].concat())?,
        };
        Ok(TreeRoot { reference: root.reference, level: root.level })
    }

    fn pack_leaf(&mut self, expected: ExpectedPage, rows: &[&[u8]]) -> Result<(ExpectedPage, Option<ExpectedPage>), Error<S::Error>> {
        let split = (rows.len() > SLOT_LIMIT).then(|| expected.tree.row_key(rows[SLOT_LIMIT / 2]).expect("verified row width"));
        self.pack(expected, rows.concat(), expected.tree.leaf_bytes(), split)
    }

    fn pack(
        &mut self, expected: ExpectedPage, rows: Vec<u8>, width: usize, split: Option<Key>,
    ) -> Result<(ExpectedPage, Option<ExpectedPage>), Error<S::Error>> {
        let Some(middle) = split else { return self.write(expected, &rows).map(|page| (page, None)); };
        // A root split creates a higher level. Refuse before staging its
        // sibling pages when that higher level could not be represented.
        if expected.is_root && expected.level >= if expected.tree == Tree::Retirement { 1 } else { 3 } {
            return Err(Error::Bound);
        }
        let (left_rows, right_rows) = rows.split_at(width * (SLOT_LIMIT / 2));
        let left = self.write(ExpectedPage { is_root: false, upper: Some(middle), ..expected }, left_rows)?;
        let right = self.write(ExpectedPage { is_root: false, lower: middle, ..expected }, right_rows)?;
        Ok((left, Some(right)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Pages(Vec<(ArenaRef, [u8; FRAME_BYTES])>);

    impl Staging for Pages {
        type Error = ();

        fn read(&mut self, reference: ArenaRef, frame: &mut [u8; FRAME_BYTES]) -> Result<(), ()> {
            *frame = self.0.get(reference.slot as usize).filter(|(r, _)| *r == reference).ok_or(())?.1;
            Ok(())
        }

        fn allocate(&mut self) -> Result<ArenaRef, ()> {
            let slot = self.0.len() as u64;
            Ok(ArenaRef { slot, epoch: 1, sequence: slot + 1, digest: [0; 32] })
        }

        fn stage(&mut self, reference: ArenaRef, frame: &[u8; FRAME_BYTES]) -> Result<(), ()> {
            assert_eq!(reference.slot as usize, self.0.len());
            self.0.push((reference, *frame));
            Ok(())
        }

        fn replaced(&mut self, _: ArenaRef) {}
    }

    fn row(grain: usize, state: u8) -> [u8; 48] {
        let mut row = [0; 48];
        row[..8].copy_from_slice(&(grain as u64).to_le_bytes());
        row[8] = state;
        row
    }

    fn leaves(pages: &Pages, expect: ExpectedPage) -> Vec<Vec<u8>> {
        let page = expect.verify(&pages.0[expect.reference.slot as usize].1).unwrap();
        if expect.level == 0 { return page.leaves().map(<[u8]>::to_vec).collect(); }
        page.children().flat_map(|child| leaves(pages, child)).collect()
    }

    #[test]
    fn direct_physical_edit_preserves_exact_rows_and_split() {
        let dataset = DatasetId([4; 16]);
        let tree = Tree::PhysicalGrain;
        for count in [1, SLOT_LIMIT - 1, SLOT_LIMIT] {
            let mut original = Pages(Vec::new());
            let mut root = TreeRoot { reference: original.allocate().unwrap(), level: 0 };
            let mut frame = [0; FRAME_BYTES];
            let rows: Vec<_> = (0..count).map(|i| row(2 * i + 2, 1)).collect();
            root.reference = root.expected(dataset, tree).encode(&rows.concat(), &mut frame).unwrap();
            original.stage(root.reference, &frame).unwrap();
            for inserted in [1, (count | 1), 2 * count + 1] {
                let mut stock = Pages(original.0.clone());
                let mut direct = Pages(original.0.clone());
                let stock_root = change(&mut stock, root, dataset, tree, Some(&row(2, 1)), &row(2, 2)).unwrap();
                let stock_root = change(&mut stock, stock_root, dataset, tree, None, &row(inserted, 1)).unwrap();
                let direct_root = replace_and_insert_physical_leaf(&mut direct, root, dataset,
                    &row(2, 1), &row(2, 2), &row(inserted, 1)).unwrap();
                assert_eq!(stock_root.level, direct_root.level);
                assert_eq!(leaves(&stock, stock_root.expected(dataset, tree)), leaves(&direct, direct_root.expected(dataset, tree)));
                assert_eq!(stock.0.len(), direct.0.len() + 1);
            }
            for (prev, new) in [(row(2, 2), row(1, 1)), (row(2, 1), row(2, 1))] {
                assert!(matches!(replace_and_insert_physical_leaf(&mut original, root, dataset,
                    &prev, &row(2, 2), &new), Err(Error::Conflict)));
                assert_eq!(original.0.len(), 1);
            }
            if count > 1 {
                assert!(matches!(replace_and_insert_physical_leaf(&mut original, root, dataset,
                    &row(2, 1), &row(2, 2), &row(4, 1)), Err(Error::Conflict)));
                assert_eq!(original.0.len(), 1);
            }
        }
    }
}
