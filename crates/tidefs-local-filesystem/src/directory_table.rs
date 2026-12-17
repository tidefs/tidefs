// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Ordered namespace view. Only nodes on the edited path (and bounded nearby
//! nodes during rebalancing) may be copied while an older view is retained.
use std::sync::{Arc, Mutex};

mod disk;
pub(crate) use disk::{directory_inode, load_directory};
#[cfg(feature = "replication-io")]
pub(crate) use disk::{validate_page_record, validate_root_record};

use crate::types::NamespaceEntry;

// Body bytes: u32 name length + name + inode + generation + u32 kind.
const ROW_HEADER: usize = 24;
use crate::root_authentication_wire::{
    DIRECTORY_INLINE_MAX as INLINE_MAX, DIRECTORY_INLINE_RETURN as INLINE_RETURN,
    DIRECTORY_LEAF_MAX as LEAF_MAX,
};

fn row_bytes(row: &NamespaceEntry) -> usize {
    ROW_HEADER + row.name.len()
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DirectoryTable {
    view: View,
}

#[derive(Clone, Debug)]
enum View {
    Inline(Leaf),
    Indexed(Arc<Node>),
}

impl Default for View {
    fn default() -> Self {
        Self::Inline(Leaf::default())
    }
}

#[derive(Clone, Debug, Default)]
struct Leaf {
    seal: PageSeal,
    // A rollback or read view can hold the old leaf during an edit. Share
    // unchanged immutable rows rather than copying all their name buffers.
    rows: Vec<Arc<NamespaceEntry>>,
    bytes: usize,
}

impl Leaf {
    fn search(&self, name: &[u8]) -> Result<usize, usize> {
        self.rows
            .binary_search_by(|row| row.name.as_slice().cmp(name))
    }

    fn insert(&mut self, row: NamespaceEntry) -> Option<NamespaceEntry> {
        let at = self.search(&row.name);
        self.seal.clear();
        self.bytes += row_bytes(&row);
        let row = Arc::new(row);
        match at {
            Ok(at) => {
                let prior = std::mem::replace(&mut self.rows[at], row);
                self.bytes -= row_bytes(&prior);
                Some(Arc::unwrap_or_clone(prior))
            }
            Err(at) => {
                self.rows.insert(at, row);
                None
            }
        }
    }

    fn remove(&mut self, at: usize) -> NamespaceEntry {
        self.seal.clear();
        let row = self.rows.remove(at);
        self.bytes -= row_bytes(&row);
        Arc::unwrap_or_clone(row)
    }

    fn split(&mut self) -> Self {
        let mut bytes = 0;
        let mut at = 0;
        while bytes < self.bytes / 2 && at + 1 < self.rows.len() {
            bytes += row_bytes(&self.rows[at]);
            at += 1;
        }
        let rows = self.rows.split_off(at);
        let right = Self {
            seal: PageSeal::default(),
            rows,
            bytes: self.bytes - bytes,
        };
        self.bytes = bytes;
        right
    }
}

// A seal is a staging memo, not protection or write admission. A writer may
// reuse it only when the exact key/checksum is in its selected predecessor.
#[derive(Debug, Default)]
struct PageSeal(Mutex<Option<disk::PageBinding>>);

impl PageSeal {
    fn clear(&mut self) {
        *self.0.get_mut().unwrap() = None;
    }
}

impl Clone for PageSeal {
    fn clone(&self) -> Self {
        Self(Mutex::new(*self.0.lock().unwrap()))
    }
}

#[derive(Clone, Debug)]
enum Node {
    Leaf(Leaf),
    Branch(Branch),
}

#[derive(Clone, Debug)]
struct Branch {
    seal: PageSeal,
    left: Arc<Node>,
    right: Arc<Node>,
    // First name in right. By construction both children are nonempty.
    pivot: Vec<u8>,
    height: u8,
    count: usize,
    bytes: usize,
}

impl Node {
    fn height(&self) -> u8 {
        match self {
            Self::Leaf(_) => 1,
            Self::Branch(b) => b.height,
        }
    }

    fn count(&self) -> usize {
        match self {
            Self::Leaf(l) => l.rows.len(),
            Self::Branch(b) => b.count,
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Leaf(l) => l.bytes,
            Self::Branch(b) => b.bytes,
        }
    }

    fn first(&self) -> &[u8] {
        match self {
            Self::Leaf(l) => &l.rows[0].name,
            Self::Branch(b) => b.left.first(),
        }
    }

    fn get(&self, name: &[u8]) -> Option<&NamespaceEntry> {
        match self {
            Self::Leaf(l) => l.search(name).ok().map(|at| l.rows[at].as_ref()),
            Self::Branch(b) => {
                if name < b.pivot.as_slice() {
                    b.left.get(name)
                } else {
                    b.right.get(name)
                }
            }
        }
    }

    fn branch(left: Arc<Self>, right: Arc<Self>) -> Arc<Self> {
        Arc::new(Self::Branch(Branch {
            seal: PageSeal::default(),
            pivot: right.first().to_vec(),
            height: 1 + left.height().max(right.height()),
            count: left.count() + right.count(),
            bytes: left.bytes() + right.bytes(),
            left,
            right,
        }))
    }

    fn children(&self) -> (&Arc<Self>, &Arc<Self>) {
        let Self::Branch(b) = self else {
            unreachable!("heavy side must be a branch")
        };
        (&b.left, &b.right)
    }

    fn balance(left: Arc<Self>, right: Arc<Self>) -> Arc<Self> {
        if left.height() > right.height() + 1 {
            let (outer, inner) = left.children();
            if outer.height() >= inner.height() {
                return Self::branch(Arc::clone(outer), Self::branch(Arc::clone(inner), right));
            }
            let (mid_left, mid_right) = inner.children();
            return Self::branch(
                Self::branch(Arc::clone(outer), Arc::clone(mid_left)),
                Self::branch(Arc::clone(mid_right), right),
            );
        }
        if right.height() > left.height() + 1 {
            let (inner, outer) = right.children();
            if outer.height() >= inner.height() {
                return Self::branch(Self::branch(left, Arc::clone(inner)), Arc::clone(outer));
            }
            let (mid_left, mid_right) = inner.children();
            return Self::branch(
                Self::branch(left, Arc::clone(mid_left)),
                Self::branch(Arc::clone(mid_right), Arc::clone(outer)),
            );
        }
        Self::branch(left, right)
    }

    fn insert(node: &mut Arc<Self>, row: NamespaceEntry) -> Option<NamespaceEntry> {
        match Arc::make_mut(node) {
            Self::Leaf(leaf) => {
                let prior = leaf.insert(row);
                if leaf.bytes > LEAF_MAX {
                    let right = Arc::new(Self::Leaf(leaf.split()));
                    *node = Self::branch(Arc::clone(node), right);
                }
                prior
            }
            Self::Branch(b) => {
                let child = if row.name < b.pivot {
                    &mut b.left
                } else {
                    &mut b.right
                };
                let prior = Self::insert(child, row);
                *node = Self::balance(Arc::clone(&b.left), Arc::clone(&b.right));
                prior
            }
        }
    }

    fn remove(node: &mut Arc<Self>, name: &[u8]) -> Option<NamespaceEntry> {
        match Arc::make_mut(node) {
            Self::Leaf(l) => l.search(name).ok().map(|at| l.remove(at)),
            Self::Branch(b) => {
                let child = if name < b.pivot.as_slice() {
                    &mut b.left
                } else {
                    &mut b.right
                };
                let removed = Self::remove(child, name)?;
                *node = if b.left.count() == 0 {
                    Arc::clone(&b.right)
                } else if b.right.count() == 0 {
                    Arc::clone(&b.left)
                } else if let (Self::Leaf(left), Self::Leaf(right)) = (&*b.left, &*b.right) {
                    let bytes = left.bytes + right.bytes;
                    if bytes <= LEAF_MAX {
                        let rows = left.rows.iter().chain(&right.rows).cloned().collect();
                        Arc::new(Self::Leaf(Leaf {
                            seal: PageSeal::default(),
                            rows,
                            bytes,
                        }))
                    } else {
                        Self::branch(Arc::clone(&b.left), Arc::clone(&b.right))
                    }
                } else {
                    Self::balance(Arc::clone(&b.left), Arc::clone(&b.right))
                };
                Some(removed)
            }
        }
    }
}

impl DirectoryTable {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn insert(&mut self, name: Vec<u8>, row: NamespaceEntry) -> Option<NamespaceEntry> {
        debug_assert_eq!(name, row.name);
        match &mut self.view {
            View::Inline(leaf) => {
                let prior = leaf.insert(row);
                if leaf.bytes > INLINE_MAX {
                    self.view = View::Indexed(Arc::new(Node::Leaf(std::mem::take(leaf))));
                }
                prior
            }
            View::Indexed(root) => Node::insert(root, row),
        }
    }

    pub(crate) fn remove(&mut self, name: &[u8]) -> Option<NamespaceEntry> {
        match &mut self.view {
            View::Inline(leaf) => leaf.search(name).ok().map(|at| leaf.remove(at)),
            View::Indexed(root) => {
                let removed = Node::remove(root, name)?;
                if root.bytes() <= INLINE_RETURN {
                    let rows = Rows::at(root, 0).map(|row| Arc::new(row.clone())).collect();
                    self.view = View::Inline(Leaf {
                        seal: PageSeal::default(),
                        rows,
                        bytes: root.bytes(),
                    });
                }
                Some(removed)
            }
        }
    }

    pub(crate) fn get(&self, name: &[u8]) -> Option<&NamespaceEntry> {
        match &self.view {
            View::Inline(l) => l.search(name).ok().map(|at| l.rows[at].as_ref()),
            View::Indexed(root) => root.get(name),
        }
    }

    pub(crate) fn contains_key(&self, name: &[u8]) -> bool {
        self.get(name).is_some()
    }

    pub(crate) fn fits_inline_draft(&self) -> bool {
        matches!(&self.view, View::Inline(leaf) if leaf.bytes <= INLINE_MAX)
    }

    pub(crate) fn len(&self) -> usize {
        match &self.view {
            View::Inline(l) => l.rows.len(),
            View::Indexed(root) => root.count(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn values_from(&self, offset: usize) -> Rows<'_> {
        match &self.view {
            View::Inline(l) => Rows {
                leaf: l.rows.get(offset..).unwrap_or_default().iter(),
                next: Vec::new(),
            },
            View::Indexed(root) => Rows::at(root, offset),
        }
    }

    pub(crate) fn values(&self) -> Rows<'_> {
        self.values_from(0)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&Vec<u8>, &NamespaceEntry)> {
        self.values().map(|row| (&row.name, row))
    }
}

// Equality is logical: two views built by different edit orders may have
// different leaf boundaries or different representations in the hysteresis band.
impl PartialEq for DirectoryTable {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.values().eq(other.values())
    }
}
impl Eq for DirectoryTable {}

impl FromIterator<(Vec<u8>, NamespaceEntry)> for DirectoryTable {
    fn from_iter<I: IntoIterator<Item = (Vec<u8>, NamespaceEntry)>>(iter: I) -> Self {
        let mut result = Self::new();
        for (name, row) in iter {
            result.insert(name, row);
        }
        result
    }
}

pub(crate) struct Rows<'a> {
    leaf: std::slice::Iter<'a, Arc<NamespaceEntry>>,
    next: Vec<&'a Node>,
}

impl<'a> Rows<'a> {
    fn at(node: &'a Node, offset: usize) -> Self {
        let mut result = Self {
            leaf: [].iter(),
            next: Vec::new(),
        };
        if offset < node.count() {
            result.seek(node, offset);
        }
        result
    }

    fn seek(&mut self, mut node: &'a Node, mut offset: usize) {
        loop {
            match node {
                Node::Leaf(l) => {
                    self.leaf = l.rows[offset..].iter();
                    return;
                }
                Node::Branch(b) => {
                    let left = b.left.count();
                    if offset < left {
                        self.next.push(&b.right);
                        node = &b.left;
                    } else {
                        offset -= left;
                        node = &b.right;
                    }
                }
            }
        }
    }
}

impl<'a> Iterator for Rows<'a> {
    type Item = &'a NamespaceEntry;
    fn next(&mut self) -> Option<Self::Item> {
        if let Some(row) = self.leaf.next() {
            return Some(row.as_ref());
        }
        let node = self.next.pop()?;
        self.seek(node, 0);
        self.leaf.next().map(Arc::as_ref)
    }
}

#[cfg(test)]
impl<const N: usize> From<[(Vec<u8>, NamespaceEntry); N]> for DirectoryTable {
    fn from(rows: [(Vec<u8>, NamespaceEntry); N]) -> Self {
        rows.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use tidefs_types_vfs_core::{Generation, InodeId, NodeKind};

    fn row(i: usize) -> NamespaceEntry {
        let mut name = format!("{i:08x}").into_bytes();
        name.resize(8 + i % 248, b'x');
        NamespaceEntry {
            name,
            inode_id: InodeId::new(i as u64 + 1),
            generation: Generation::new(i as u64 + 1),
            facets: NodeKind::File.to_facets(),
            mode: 0o100644,
        }
    }

    fn check_node(node: &Node) -> (&[u8], &[u8]) {
        match node {
            Node::Leaf(l) => {
                assert!(!l.rows.is_empty());
                assert!(l.rows.windows(2).all(|p| p[0].name < p[1].name));
                assert_eq!(
                    l.bytes,
                    l.rows.iter().map(|row| row_bytes(row)).sum::<usize>()
                );
                assert!(l.bytes <= LEAF_MAX);
                (&l.rows[0].name, &l.rows.last().unwrap().name)
            }
            Node::Branch(b) => {
                assert!(b.left.height().abs_diff(b.right.height()) <= 1);
                assert_eq!(b.height, 1 + b.left.height().max(b.right.height()));
                assert_eq!(b.count, b.left.count() + b.right.count());
                assert_eq!(b.bytes, b.left.bytes() + b.right.bytes());
                let (lo, left_max) = check_node(&b.left);
                let (right_min, hi) = check_node(&b.right);
                assert!(left_max < right_min);
                assert_eq!(right_min, b.pivot);
                (lo, hi)
            }
        }
    }

    #[test]
    fn byte_limits_promote_and_demote_without_changing_order() {
        let mut dir = DirectoryTable::new();
        let input: Vec<_> = (229..238).map(row).collect();
        for (i, entry) in input.iter().enumerate() {
            assert!(dir.insert(entry.name.clone(), entry.clone()).is_none());
            assert_eq!(matches!(dir.view, View::Inline(_)), i < 3);
        }
        let peer = dir.clone();
        for (i, entry) in input.iter().enumerate().rev().take(8) {
            assert_eq!(dir.remove(&entry.name).as_ref(), Some(entry));
            assert_eq!(matches!(dir.view, View::Inline(_)), i == 1);
        }
        assert_eq!(dir.values().collect::<Vec<_>>(), vec![&input[0]]);
        assert!(peer.values().eq(&input));
    }

    #[test]
    fn retained_leaf_shares_unchanged_rows_but_not_replaced_rows() {
        let mut dir = DirectoryTable::new();
        for entry in (229..238).map(row) {
            dir.insert(entry.name.clone(), entry);
        }
        assert!(matches!(dir.view, View::Indexed(_)));
        let retained = dir.clone();
        let neighbor = row(229).name;
        let mut replacement = row(230);
        let old = replacement.clone();
        replacement.inode_id = InodeId::new(1_000);
        assert_eq!(
            dir.insert(replacement.name.clone(), replacement.clone()),
            Some(old.clone())
        );
        assert!(std::ptr::eq(
            dir.get(&neighbor).unwrap(),
            retained.get(&neighbor).unwrap()
        ));
        assert_eq!(dir.get(&old.name), Some(&replacement));
        assert_eq!(retained.get(&old.name), Some(&old));
        assert_eq!(dir.remove(&old.name), Some(replacement));
        assert_eq!(dir.get(&old.name), None);
        assert_eq!(retained.get(&old.name), Some(&old));
    }

    #[test]
    fn counted_windows_match_sorted_map_across_retained_random_edits() {
        const N: usize = 4093;
        let mut dir = DirectoryTable::new();
        let mut expected = BTreeMap::new();
        for i in (0..N).map(|i| i * 5021 % N) {
            let entry = row(i);
            assert_eq!(
                dir.insert(entry.name.clone(), entry.clone()),
                expected.insert(entry.name.clone(), entry.clone())
            );
        }
        let retained = dir.clone();
        let saved = expected.clone();
        for i in (0..N).map(|i| i * 7211 % N) {
            let mut entry = row(i);
            if i % 7 == 0 {
                entry.inode_id = InodeId::new(N as u64 + 1);
                assert_eq!(
                    dir.insert(entry.name.clone(), entry.clone()),
                    expected.insert(entry.name.clone(), entry.clone())
                );
            } else {
                assert_eq!(dir.remove(&entry.name), expected.remove(&entry.name));
                assert_eq!(dir.remove(&entry.name), None);
            }
            if i % 17 == 0 {
                if let View::Indexed(root) = &dir.view {
                    check_node(root);
                }
                assert_eq!(dir.len(), expected.len());
                assert_eq!(dir.get(&entry.name), expected.get(&entry.name));
                for rank in [0, i, expected.len().saturating_sub(33), usize::MAX] {
                    assert!(dir
                        .values_from(rank)
                        .take(128)
                        .eq(expected.values().skip(rank).take(128)));
                }
            }
        }
        assert!(dir.values().eq(expected.values()));
        assert!(retained.values().eq(saved.values()));
    }
}
