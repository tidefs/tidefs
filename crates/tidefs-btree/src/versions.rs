// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! In-memory forks use the ordinary B+tree's ordering, splits and readers.
//! They confer no authority over the separately persisted pages.
use super::{Arc, BPlusTree, BTreeNode, leaf_checksum};
use alloc::vec::Vec;

impl<K: Ord + Clone, V: Clone> BTreeNode<K, V> {
    pub(super) fn page(&self) -> &Self {
        match self { Self::Shared(edge) => edge, node => node }
    }

    fn edit(&mut self) -> &mut Self {
        match self { Self::Shared(edge) => Arc::make_mut(edge), node => node }
    }

    pub(super) fn share(&mut self) {
        if matches!(self, Self::Shared(_)) { return; }
        if let Self::Internal { children, .. } = self {
            for child in children { child.share(); }
        }
        let page = core::mem::replace(self, Self::Leaf(Vec::new(), [0; 32]));
        *self = Self::Shared(Arc::new(page));
    }
}

impl<K: Ord + Clone, V: Clone, const L: usize, const I: usize> BPlusTree<K, V, L, I> {
    /// Mark a newly populated or bulk-loaded root for subsequent cheap
    /// clones. Existing shared subtrees need no work. Empty roots are free.
    pub fn retain_versions(&mut self) {
        if !self.is_empty() { self.root.share(); }
    }

    /// Positive identity proof, not value equality. The caller retains
    /// the old root so its address cannot be recycled during a comparison.
    #[must_use]
    pub fn shares_version(&self, held: &Self) -> bool {
        (self.is_empty() && held.is_empty()) || matches!((&self.root, &held.root),
            (BTreeNode::Shared(a), BTreeNode::Shared(b)) if Arc::ptr_eq(a, b))
    }

    /// Remove one key without requesting whole-tree repacking. A miss must
    /// not invalidate a held root. Only siblings next to an underflow can
    /// join the changed path; a merge may propagate up to the root.
    /// Requires a balanced, versioned tree. Use the existing compacting
    /// deletion for unversioned trees (including lazy underfilled trees)
    /// and fanouts that cannot redistribute a three-child branch.
    pub fn remove_versioned(&mut self, key: &K) -> Option<V> {
        if self.is_empty() { return None; }
        if I < 3 || L < 2 || !matches!(self.root, BTreeNode::Shared(_)) {
            return self.delete(key);
        }
        if !self.contains_key(key) { return None; }
        let removed = Self::remove_present(&mut self.root, key);
        self.len -= 1;
        if self.len == 0 {
            self.clear();
        } else if let BTreeNode::Internal { children, .. } = self.root.edit() {
            if children.len() == 1 { self.root = children.pop().expect("one root child"); }
        }
        Some(removed)
    }

    fn remove_present(node: &mut BTreeNode<K, V>, key: &K) -> V {
        match node.edit() {
            BTreeNode::Leaf(entries, checksum) => {
                let slot = entries.binary_search_by(|(k, _)| k.cmp(key)).expect("located key");
                let (_, value) = entries.remove(slot);
                *checksum = leaf_checksum(entries.len());
                value
            }
            BTreeNode::Internal { keys, children, checksum } => {
                let index = keys.partition_point(|separator| separator <= key);
                let value = Self::remove_present(&mut children[index], key);
                let underfull = match children[index].page() {
                    BTreeNode::Leaf(rows, _) => rows.len() < Self::MIN_LEAF,
                    BTreeNode::Internal { children, .. } => children.len() < Self::MIN_INTERNAL,
                    BTreeNode::Shared(_) => unreachable!("nested shared page"),
                };
                if underfull && children.len() > 1 {
                    let left = index.saturating_sub(1);
                    if Self::rebalance(children, left) { children.remove(left + 1); }
                }
                Self::refresh_internal_metadata(keys, children, checksum);
                value
            }
            BTreeNode::Shared(_) => unreachable!("nested shared page"),
        }
    }

    /// Return true when the right page has been merged into the left.
    fn rebalance(siblings: &mut [BTreeNode<K, V>], left: usize) -> bool {
        let (a, b) = siblings.split_at_mut(left + 1);
        match (a[left].edit(), b[0].edit()) {
            (BTreeNode::Leaf(l, lc), BTreeNode::Leaf(r, rc)) => {
                let merged = balance(l, r, L);
                *lc = leaf_checksum(l.len());
                if !merged { *rc = leaf_checksum(r.len()); }
                merged
            }
            (BTreeNode::Internal { keys: lk, children: l, checksum: lc },
             BTreeNode::Internal { keys: rk, children: r, checksum: rc }) => {
                let merged = balance(l, r, I);
                Self::refresh_internal_metadata(lk, l, lc);
                if !merged { Self::refresh_internal_metadata(rk, r, rc); }
                merged
            }
            _ => unreachable!("siblings occupy a single level"),
        }
    }
}

fn balance<T>(left: &mut Vec<T>, right: &mut Vec<T>, limit: usize) -> bool {
    let total = left.len() + right.len();
    if total <= limit {
        left.append(right);
        return true;
    }
    let split = total / 2;
    if left.len() < split {
        left.extend(right.drain(..split - left.len()));
    } else if left.len() > split {
        right.splice(..0, left.drain(split..));
    }
    false
}
