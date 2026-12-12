// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Flatten only the directory pages named by the authenticated transaction.
use super::{
    content::Manifest,
    envelope::u64_at,
    namespace::{u32_at, Edge},
};
use crate::{
    blake3,
    ordinary::{
        dirty, object::Objects, pool_root_wire::scope_filesystem_key, record_wire::checksum64,
    },
    root_authentication_wire as wire,
};
use kernel::{
    prelude::*,
    rbtree::{RBTree, RBTreeNode},
};

const HEADER: usize = 33;
type Key = [u8; 32];

pub(super) fn name(bytes: &[u8]) -> Result<(&[u8], &[u8])> {
    let len = u32_at(bytes, 0)? as usize;
    let (name, rest) = bytes[4..].split_at_checked(len).ok_or_else(dirty)?;
    if len == 0
        || len > 255
        || name == b"."
        || name == b".."
        || name.contains(&0)
        || name.contains(&b'/')
    {
        return Err(dirty());
    }
    Ok((name, rest))
}

fn leaf(out: &mut KVVec<Edge>, mut rows: &[u8], count: usize, limit: usize) -> Result<()> {
    if rows.len() > limit || count > rows.len() / 25 {
        return Err(dirty());
    }
    for _ in 0..count {
        let (entry_name, rest) = name(rows)?;
        if out.last().is_some_and(|p| p.name() >= entry_name) {
            return Err(dirty());
        }
        let target = u64_at(rest, 0)?;
        // The serialized generation is the edge birth, not the current
        // inode metadata version (which may have changed without a rename).
        let _edge_birth = u64_at(rest, 8)?;
        let kind = u32_at(rest, 16)?;
        let mut stored = [0; 255];
        stored[..entry_name.len()].copy_from_slice(entry_name);
        out.push(
            Edge {
                target,
                kind,
                name_len: entry_name.len() as u8,
                name: stored,
            },
            GFP_KERNEL,
        )?;
        rows = &rest[20..];
    }
    if !rows.is_empty() {
        return Err(dirty());
    }
    Ok(())
}

pub(super) fn inline(rows: &[u8], count: usize) -> Result<KVVec<Edge>> {
    let mut result = KVVec::new();
    leaf(&mut result, rows, count, wire::DIRECTORY_INLINE_MAX)?;
    Ok(result)
}

struct Shape {
    start: usize,
    rank: usize,
    height: u8,
}

enum Work {
    Enter {
        key: Key,
        max_height: u8,
        max_birth: u64,
    },
    Join {
        rank: usize,
        height: u8,
        pivot: KVVec<u8>,
    },
}

pub(super) struct Pages<'a, 'member> {
    objects: &'a Objects<'member>,
    entries: &'a Manifest,
    id: [u8; 16],
    tx: u64,
    seen: RBTree<Key, ()>,
    count: usize,
}

#[inline(never)]
fn page_key(bytes: &[u8], id: [u8; 16]) -> Key {
    let mut hash = blake3::Hasher::new();
    hash.update(wire::DIRECTORY_PAGE_DOMAIN);
    hash.update(bytes);
    scope_filesystem_key(id, *hash.finalize().as_bytes())
}

// The mutations currently support one indexed leaf, not a branch. The
// selected predecessor has already passed Pages::load and its manifest.
pub(super) fn single_leaf<'a>(
    page: &'a [u8],
    key: Key,
    id: [u8; 16],
    owner: u64,
    count: u64,
    tx: u64,
) -> Result<&'a [u8]> {
    if !page.starts_with(&wire::DIRECTORY_PAGE_MAGIC)
        || u64_at(page, 8)? != owner
        || !(1..=tx).contains(&u64_at(page, 16)?)
        || u64_at(page, 25)? != count
        || page_key(page, id) != key
    {
        return Err(dirty());
    }
    if page[24] != 1 {
        return Err(crate::ordinary::unsupported());
    }
    page.get(HEADER..)
        .filter(|rows| rows.len() <= wire::DIRECTORY_LEAF_MAX)
        .ok_or_else(dirty)
}

pub(super) fn stage_leaf(
    id: [u8; 16],
    owner: u64,
    tx: u64,
    count: u64,
    rows: &[u8],
) -> Result<(Key, KVVec<u8>)> {
    if rows.len() > wire::DIRECTORY_LEAF_MAX {
        return Err(crate::ordinary::unsupported());
    }
    let mut page = super::fold::alloc(&wire::DIRECTORY_PAGE_MAGIC)?;
    page.extend_from_slice(&owner.to_le_bytes(), GFP_KERNEL)?;
    page.extend_from_slice(&tx.to_le_bytes(), GFP_KERNEL)?;
    page.push(1, GFP_KERNEL)?;
    page.extend_from_slice(&count.to_le_bytes(), GFP_KERNEL)?;
    page.extend_from_slice(rows, GFP_KERNEL)?;
    Ok((page_key(&page, id), page))
}

impl<'a, 'member> Pages<'a, 'member> {
    pub(super) fn new(
        objects: &'a Objects<'member>,
        entries: &'a Manifest,
        id: [u8; 16],
        tx: u64,
    ) -> Self {
        Self {
            objects,
            entries,
            id,
            tx,
            seen: RBTree::new(),
            count: 0,
        }
    }

    #[inline(never)]
    fn read(&mut self, key: Key) -> Result<KVVec<u8>> {
        let &(8, expected) = self.entries.get(&key).ok_or_else(dirty)? else {
            return Err(dirty());
        };
        if self.seen.get(&key).is_some() {
            return Err(dirty());
        }
        let bytes = self.objects.read_receipted(key, wire::DIRECTORY_PAGE_MAX)?;
        if checksum64(&bytes) != expected || page_key(&bytes, self.id) != key {
            return Err(dirty());
        }
        self.seen.insert(RBTreeNode::new(key, (), GFP_KERNEL)?);
        self.count += 1;
        Ok(bytes)
    }

    // Explicit fallible heap worklist: neither on-disk height nor the
    // digest provider can make a recursive kernel stack grow with the tree.
    #[inline(never)]
    pub(super) fn load(&mut self, owner: u64, key: Key, count: usize) -> Result<KVVec<Edge>> {
        let mut todo = KVVec::new();
        let mut done: KVVec<Shape> = KVVec::new();
        let mut edges = KVVec::new();
        todo.push(
            Work::Enter {
                key,
                max_height: wire::DIRECTORY_MAX_HEIGHT,
                max_birth: self.tx,
            },
            GFP_KERNEL,
        )?;
        let mut row_bytes = 0usize;
        while let Some(step) = todo.pop() {
            match step {
                Work::Enter {
                    key,
                    max_height,
                    max_birth,
                } => {
                    let page = self.read(key)?;
                    if !page.starts_with(&wire::DIRECTORY_PAGE_MAGIC) || u64_at(&page, 8)? != owner
                    {
                        return Err(dirty());
                    }
                    let birth = u64_at(&page, 16)?;
                    let height = *page.get(24).ok_or_else(dirty)?;
                    let rank = usize::try_from(u64_at(&page, 25)?).map_err(|_| dirty())?;
                    if birth == 0
                        || birth > max_birth
                        || height == 0
                        || height > max_height
                        || rank == 0
                        || count
                            .checked_sub(edges.len())
                            .is_none_or(|left| rank > left)
                    {
                        return Err(dirty());
                    }
                    let body = &page[HEADER..];
                    if height == 1 {
                        let start = edges.len();
                        leaf(&mut edges, body, rank, wire::DIRECTORY_LEAF_MAX)?;
                        row_bytes = row_bytes.checked_add(body.len()).ok_or_else(dirty)?;
                        done.push(
                            Shape {
                                start,
                                rank,
                                height,
                            },
                            GFP_KERNEL,
                        )?;
                    } else {
                        let (pivot, keys) = name(body)?;
                        let _: &[u8; 64] = keys.try_into().map_err(|_| dirty())?;
                        let left: Key = keys[..32].try_into().map_err(|_| dirty())?;
                        let right: Key = keys[32..].try_into().map_err(|_| dirty())?;
                        if left == right {
                            return Err(dirty());
                        }
                        let mut saved = KVVec::new();
                        saved.extend_from_slice(pivot, GFP_KERNEL)?;
                        todo.push(
                            Work::Join {
                                rank,
                                height,
                                pivot: saved,
                            },
                            GFP_KERNEL,
                        )?;
                        for key in [right, left] {
                            todo.push(
                                Work::Enter {
                                    key,
                                    max_height: height - 1,
                                    max_birth: birth,
                                },
                                GFP_KERNEL,
                            )?;
                        }
                    }
                }
                Work::Join {
                    rank,
                    height,
                    pivot,
                } => {
                    let right = done.pop().ok_or_else(dirty)?;
                    let left = done.pop().ok_or_else(dirty)?;
                    if left.rank.checked_add(right.rank) != Some(rank)
                        || left.height.abs_diff(right.height) > 1
                        || height != 1 + left.height.max(right.height)
                        || left.start.checked_add(left.rank) != Some(right.start)
                        || edges
                            .get(right.start)
                            .is_none_or(|edge| edge.name() != pivot.as_slice())
                    {
                        return Err(dirty());
                    }
                    // leaf() already enforces globally increasing names,
                    // including the boundary between the two child ranges.
                    done.push(
                        Shape {
                            start: left.start,
                            rank,
                            height,
                        },
                        GFP_KERNEL,
                    )?;
                }
            }
        }
        if done.len() != 1
            || edges.len() != count
            || done[0].rank != count
            || row_bytes <= wire::DIRECTORY_INLINE_RETURN
        {
            return Err(dirty());
        }
        Ok(edges)
    }

    pub(super) fn finish(self) -> Result<()> {
        if self.count
            != self
                .entries
                .iter()
                .filter(|(_, (role, _))| *role == 8)
                .count()
        {
            return Err(dirty());
        }
        Ok(())
    }
}
