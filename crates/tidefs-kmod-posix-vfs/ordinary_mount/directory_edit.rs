// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Copy-on-write edits to a counted directory tree in canonical postorder.
use super::{
    directory::{name, page_key, HEADER},
    envelope::{u16_at, u64_at},
    fold::{alloc, append_row, push},
    namespace::read_edge,
    wire,
};
use crate::ordinary::{dirty, object::Objects, publish::NewObject, unsupported};
use core::ops::Range;
use kernel::{error::code, prelude::*};

pub(super) type Key = [u8; 32];
const ROW: usize = wire::MANIFEST_ROW_BYTES;

pub(super) fn page_edges(rows: &[u8]) -> &[u8] {
    &rows[..rows.chunks_exact(ROW).take_while(|r| r[0] == 8).count() * ROW]
}

fn edge_key(row: &[u8]) -> Result<Key> {
    row.get(4..36)
        .ok_or_else(dirty)?
        .try_into()
        .map_err(|_| dirty())
}

fn lookup_row(mut rows: &[u8], child: u64, birth: Option<u64>) -> Result<Option<&[u8]>> {
    let mut found = None;
    while !rows.is_empty() {
        let (entry, rest) = name(rows)?;
        let edge_birth = u64_at(rest, 8)?;
        if u64_at(rest, 0)? == child
            && birth.is_none_or(|b| edge_birth == b)
            && found.replace(entry).is_some()
        {
            return Err(dirty());
        }
        rows = rest.get(20..).ok_or_else(dirty)?;
    }
    Ok(found)
}

fn insert_entry(old: &[u8], entry: &[u8], added: &[u8]) -> Result<KVVec<u8>> {
    let mut tail = old;
    while !tail.is_empty() {
        let (at, rest) = name(tail)?;
        match at.cmp(entry) {
            core::cmp::Ordering::Less => tail = rest.get(20..).ok_or_else(dirty)?,
            core::cmp::Ordering::Equal => return Err(code::EEXIST),
            core::cmp::Ordering::Greater => break,
        }
    }
    let mut rows = alloc(&old[..old.len() - tail.len()])?;
    rows.extend_from_slice(added, GFP_KERNEL)?;
    rows.extend_from_slice(tail, GFP_KERNEL)?;
    Ok(rows)
}

fn remove_entry(old: &[u8], entry: &[u8], source: u64) -> Result<KVVec<u8>> {
    let mut tail = old;
    while !tail.is_empty() {
        let (at, rest) = name(tail)?;
        let next = rest.get(20..).ok_or_else(dirty)?;
        if at == entry && u64_at(rest, 0)? == source {
            let mut rows = alloc(&old[..old.len() - tail.len()])?;
            rows.extend_from_slice(next, GFP_KERNEL)?;
            return Ok(rows);
        }
        tail = next;
    }
    Err(dirty())
}

struct Header {
    key: Key,
    birth: u64,
    height: u8,
    rank: u64,
}

fn inspect(page: &[u8], edge: &[u8], id: [u8; 16], owner: u64, tx: u64) -> Result<Header> {
    let key = edge_key(edge)?;
    if !page.starts_with(&wire::DIRECTORY_PAGE_MAGIC)
        || u64_at(page, 8)? != owner
        || page_key(page, id) != key
    {
        return Err(dirty());
    }
    let birth = u64_at(page, 16)?;
    let height = *page.get(24).ok_or_else(dirty)?;
    let rank = u64_at(page, 25)?;
    if !(1..=tx).contains(&birth)
        || !(1..=wire::DIRECTORY_MAX_HEIGHT).contains(&height)
        || rank == 0
    {
        return Err(dirty());
    }
    Ok(Header {
        key,
        birth,
        height,
        rank,
    })
}

struct Retained {
    key: Key,
    bytes: Range<usize>,
    birth: u64,
}

struct Node {
    old: Option<Retained>,
    children: Option<(usize, usize)>,
    rank: u64,
    height: u8,
    first: usize,
    leaf: Option<KVVec<u8>>,
}

struct Tree {
    nodes: KVVec<Node>,
    names: KVVec<KVVec<u8>>,
}

impl Tree {
    fn add(&mut self, node: Node) -> Result<usize> {
        let n = self.nodes.len();
        self.nodes.push(node, GFP_KERNEL)?;
        Ok(n)
    }

    fn first(&self, n: usize) -> &[u8] {
        &self.names[self.nodes[n].first]
    }

    fn leaf(&mut self, rows: &[u8], rank: u64, old: Option<Retained>) -> Result<usize> {
        if rows.len() > wire::DIRECTORY_LEAF_MAX || rank == 0 {
            return Err(dirty());
        }
        let first = self.names.len();
        self.names.push(alloc(name(rows)?.0)?, GFP_KERNEL)?;
        let leaf = old.is_none().then(|| alloc(rows)).transpose()?;
        self.add(Node {
            old,
            children: None,
            height: 1,
            rank,
            first,
            leaf,
        })
    }

    // Prior namespace admission already verified the full page graph. Here
    // also check its manifest order so one sealed subtree can be kept as a
    // contiguous run of exact rows without restaging any data.
    fn decode(
        &mut self,
        objects: &Objects<'_>,
        prior: &[u8],
        id: [u8; 16],
        owner: u64,
        tx: u64,
    ) -> Result<usize> {
        let mut stack = KVVec::new();
        for (i, edge) in prior.chunks_exact(ROW).enumerate() {
            let at = i * ROW;
            let page = read_edge(objects, edge, wire::DIRECTORY_PAGE_MAX)?;
            let h = inspect(&page, edge, id, owner, tx)?;
            let old = |start| {
                Some(Retained {
                    key: h.key,
                    bytes: start..at + ROW,
                    birth: h.birth,
                })
            };
            let body = &page[HEADER..];
            let next = if h.height == 1 {
                self.leaf(body, h.rank, old(at))?
            } else {
                let (pivot, keys) = name(body)?;
                let right: usize = stack.pop().ok_or_else(dirty)?;
                let left: usize = stack.pop().ok_or_else(dirty)?;
                let l = &self.nodes[left];
                let r = &self.nodes[right];
                let a = l.old.as_ref().ok_or_else(dirty)?;
                let b = r.old.as_ref().ok_or_else(dirty)?;
                if keys.len() != 64
                    || keys[..32] != a.key
                    || keys[32..] != b.key
                    || l.height.abs_diff(r.height) > 1
                    || h.height != 1 + l.height.max(r.height)
                    || l.rank.checked_add(r.rank) != Some(h.rank)
                    || pivot != self.first(right)
                    || a.birth > h.birth
                    || b.birth > h.birth
                    || a.bytes.end != b.bytes.start
                    || b.bytes.end != at
                {
                    return Err(dirty());
                }
                self.add(Node {
                    old: old(a.bytes.start),
                    children: Some((left, right)),
                    rank: h.rank,
                    height: h.height,
                    first: l.first,
                    leaf: None,
                })?
            };
            stack.push(next, GFP_KERNEL)?;
        }
        let &[root] = stack.as_slice() else {
            return Err(dirty());
        };
        Ok(root)
    }

    fn branch(&mut self, left: usize, right: usize) -> Result<usize> {
        let a = &self.nodes[left];
        let b = &self.nodes[right];
        let height = 1 + a.height.max(b.height);
        if height > wire::DIRECTORY_MAX_HEIGHT || a.height.abs_diff(b.height) > 1 {
            return Err(dirty());
        }
        self.add(Node {
            old: None,
            children: Some((left, right)),
            rank: a.rank.checked_add(b.rank).ok_or_else(dirty)?,
            height,
            first: a.first,
            leaf: None,
        })
    }

    fn balance(&mut self, left: usize, right: usize) -> Result<usize> {
        let l = &self.nodes[left];
        let r = &self.nodes[right];
        if l.height > 1 + r.height {
            let (outer, inner) = l.children.ok_or_else(dirty)?;
            if self.nodes[outer].height >= self.nodes[inner].height {
                let end = self.branch(inner, right)?;
                return self.branch(outer, end);
            }
            let (x, y) = self.nodes[inner].children.ok_or_else(dirty)?;
            let a = self.branch(outer, x)?;
            let b = self.branch(y, right)?;
            return self.branch(a, b);
        }
        if r.height > 1 + l.height {
            let (inner, outer) = r.children.ok_or_else(dirty)?;
            if self.nodes[outer].height >= self.nodes[inner].height {
                let start = self.branch(left, inner)?;
                return self.branch(start, outer);
            }
            let (x, y) = self.nodes[inner].children.ok_or_else(dirty)?;
            let a = self.branch(left, x)?;
            let b = self.branch(y, outer)?;
            return self.branch(a, b);
        }
        self.branch(left, right)
    }

    fn new_leaf(&mut self, rows: &[u8], rank: u64) -> Result<usize> {
        if rows.len() <= wire::DIRECTORY_LEAF_MAX {
            return self.leaf(rows, rank, None);
        }
        // Split on entry boundaries near the midpoint by encoded bytes.
        let (mut tail, mut count) = (rows, 0);
        while rows.len() - tail.len() < rows.len() / 2 && count + 1 < rank {
            tail = name(tail)?.1.get(20..).ok_or_else(dirty)?;
            count += 1;
        }
        let a = self.leaf(&rows[..rows.len() - tail.len()], count, None)?;
        let b = self.leaf(tail, rank - count, None)?;
        self.branch(a, b)
    }

    fn edit(
        &mut self,
        mut root: usize,
        prior: &[u8],
        objects: &Objects<'_>,
        entry: &[u8],
        change: Mutation<'_>,
    ) -> Result<Option<usize>> {
        let mut parent = KVVec::new();
        while let Some((l, r)) = self.nodes[root].children {
            let left = entry < self.first(r);
            parent.push((left, if left { r } else { l }), GFP_KERNEL)?;
            root = if left { l } else { r };
        }
        let data = &self.nodes[root];
        let read;
        let body = if let Some(old) = &data.old {
            read = read_edge(objects, &prior[old.bytes.clone()], wire::DIRECTORY_PAGE_MAX)?;
            &read[HEADER..]
        } else {
            data.leaf.as_deref().ok_or_else(dirty)?
        };
        let (rows, rank) = match change {
            Mutation::Insert(added) => (
                insert_entry(body, entry, added)?,
                data.rank.checked_add(1).ok_or_else(dirty)?,
            ),
            Mutation::Remove(source) => (
                remove_entry(body, entry, source)?,
                data.rank.checked_sub(1).ok_or_else(dirty)?,
            ),
            Mutation::Replace(victim, added) => {
                (replace_entry(body, entry, victim, added)?, data.rank)
            }
        };
        let mut next = if rows.is_empty() {
            if rank != 0 {
                return Err(dirty());
            }
            None
        } else {
            Some(self.new_leaf(&rows, rank)?)
        };
        while let Some((left, sibling)) = parent.pop() {
            next = Some(match next {
                None => sibling,
                Some(n) if left => self.balance(n, sibling)?,
                Some(n) => self.balance(sibling, n)?,
            });
        }
        Ok(next)
    }

    fn root(
        &mut self,
        old: &[u8],
        prior: &[u8],
        objects: &Objects<'_>,
        id: [u8; 16],
        owner: u64,
        base: u64,
        count: u64,
    ) -> Result<usize> {
        let at = self.decode(objects, prior, id, owner, base)?;
        let node = &self.nodes[at];
        let page = node.old.as_ref().ok_or_else(dirty)?;
        if old.get(36..) != Some(&page.key) || count != node.rank || page.bytes != (0..prior.len())
        {
            return Err(dirty());
        }
        Ok(at)
    }

    fn rows(&self, root: usize, prior: &[u8], objects: &Objects<'_>) -> Result<Option<KVVec<u8>>> {
        let mut todo = KVVec::new();
        let mut rows = KVVec::new();
        todo.push(root, GFP_KERNEL)?;
        while let Some(n) = todo.pop() {
            let node = &self.nodes[n];
            if let Some((l, r)) = node.children {
                todo.push(r, GFP_KERNEL)?;
                todo.push(l, GFP_KERNEL)?;
            } else {
                let read;
                let leaf = if let Some(old) = &node.old {
                    read = read_edge(objects, &prior[old.bytes.clone()], wire::DIRECTORY_PAGE_MAX)?;
                    &read[HEADER..]
                } else {
                    node.leaf.as_deref().ok_or_else(dirty)?
                };
                if rows.len() + leaf.len() > wire::DIRECTORY_INLINE_RETURN {
                    return Ok(None);
                }
                rows.extend_from_slice(leaf, GFP_KERNEL)?;
            }
        }
        Ok(Some(rows))
    }

    fn stage(
        &self,
        root: usize,
        prior: &[u8],
        out: &mut Edit,
        id: [u8; 16],
        owner: u64,
        tx: u64,
        vacant: impl Fn(Key) -> bool,
    ) -> Result<Key> {
        let mut todo = KVVec::new();
        let mut done = KVVec::new();
        todo.push((root, false), GFP_KERNEL)?;
        while let Some((n, join)) = todo.pop() {
            let page = &self.nodes[n];
            if let Some(old) = &page.old {
                out.edges
                    .extend_from_slice(&prior[old.bytes.clone()], GFP_KERNEL)?;
                done.push(old.key, GFP_KERNEL)?;
                continue;
            }
            if let Some((l, r)) = page.children {
                if !join {
                    for next in [(n, true), (r, false), (l, false)] {
                        todo.push(next, GFP_KERNEL)?;
                    }
                    continue;
                }
            }
            let mut bytes = alloc(&wire::DIRECTORY_PAGE_MAGIC)?;
            bytes.extend_from_slice(&owner.to_le_bytes(), GFP_KERNEL)?;
            bytes.extend_from_slice(&tx.to_le_bytes(), GFP_KERNEL)?;
            bytes.push(page.height, GFP_KERNEL)?;
            bytes.extend_from_slice(&page.rank.to_le_bytes(), GFP_KERNEL)?;
            if let Some((_, r)) = page.children {
                let right: Key = done.pop().ok_or_else(dirty)?;
                let left: Key = done.pop().ok_or_else(dirty)?;
                let pivot = self.first(r);
                bytes.extend_from_slice(&(pivot.len() as u32).to_le_bytes(), GFP_KERNEL)?;
                bytes.extend_from_slice(pivot, GFP_KERNEL)?;
                bytes.extend_from_slice(&left, GFP_KERNEL)?;
                bytes.extend_from_slice(&right, GFP_KERNEL)?;
            } else {
                bytes.extend_from_slice(page.leaf.as_deref().ok_or_else(dirty)?, GFP_KERNEL)?;
            }
            let key = page_key(&bytes, id);
            if !vacant(key) {
                return Err(dirty());
            }
            append_row(&mut out.edges, 8, key, &bytes)?;
            push(&mut out.pages, bytes, key)?;
            done.push(key, GFP_KERNEL)?;
        }
        let &[key] = done.as_slice() else {
            return Err(dirty());
        };
        Ok(key)
    }
}

enum Mutation<'a> {
    Insert(&'a [u8]),
    Remove(u64),
    Replace(u64, &'a [u8]),
}

pub(super) struct Edit {
    pub(super) root: KVVec<u8>,
    pub(super) edges: KVVec<u8>,
    pub(super) pages: KVVec<NewObject>,
}

// Replace the inode fields of an existing name without moving its key.
fn replace_entry(old: &[u8], entry: &[u8], victim: u64, new: &[u8]) -> Result<KVVec<u8>> {
    let mut tail = old;
    while !tail.is_empty() {
        let (at, rest) = name(tail)?;
        let next = rest.get(20..).ok_or_else(dirty)?;
        if at == entry && u64_at(rest, 0)? == victim {
            let mut rows = alloc(&old[..old.len() - tail.len()])?;
            rows.extend_from_slice(new, GFP_KERNEL)?;
            rows.extend_from_slice(next, GFP_KERNEL)?;
            return Ok(rows);
        }
        tail = next;
    }
    Err(dirty())
}

#[inline(never)]
pub(super) fn insert(
    old: &[u8],
    prior: &[u8],
    objects: &Objects<'_>,
    id: [u8; 16],
    base_tx: u64,
    tx: u64,
    generation: u64,
    entry: &[u8],
    child: u64,
    kind: u32,
    victim: u64,
    vacant: impl Fn(Key) -> bool,
) -> Result<Edit> {
    let owner = u64_at(old, 12)?;
    let count = u64_at(old, 28)?;
    let next = count.checked_add(u64::from(victim == 0)).ok_or_else(dirty)?;
    let mut added = alloc(&(entry.len() as u32).to_le_bytes())?;
    added.extend_from_slice(entry, GFP_KERNEL)?;
    added.extend_from_slice(
        &wire::directory_entry_fields(child, generation, kind),
        GFP_KERNEL,
    )?;
    let mut edit = Edit {
        root: KVVec::new(),
        edges: KVVec::new(),
        pages: KVVec::new(),
    };
    let body = old.get(36..).ok_or_else(dirty)?;
    let mut tree = Tree {
        nodes: KVVec::new(),
        names: KVVec::new(),
    };
    let root = match u16_at(old, 10)? {
        wire::DIRECTORY_INLINE if prior.is_empty() => {
            let rows = if victim == 0 {
                insert_entry(body, entry, &added)?
            } else {
                replace_entry(body, entry, victim, &added)?
            };
            if rows.len() <= wire::DIRECTORY_INLINE_MAX {
                edit.root = alloc(&wire::directory_header(
                    wire::DIRECTORY_INLINE,
                    owner,
                    generation,
                    next,
                ))?;
                edit.root.extend_from_slice(&rows, GFP_KERNEL)?;
                return Ok(edit);
            }
            tree.new_leaf(&rows, next)?
        }
        wire::DIRECTORY_INDEXED => {
            let at = tree.root(old, prior, objects, id, owner, base_tx, count)?;
            let change = if victim == 0 {
                Mutation::Insert(&added)
            } else {
                Mutation::Replace(victim, &added)
            };
            tree.edit(at, prior, objects, entry, change)?.ok_or_else(dirty)?
        }
        _ => return Err(dirty()),
    };
    let key = tree.stage(root, prior, &mut edit, id, owner, tx, vacant)?;
    edit.root = alloc(&wire::directory_header(
        wire::DIRECTORY_INDEXED,
        owner,
        generation,
        next,
    ))?;
    edit.root.extend_from_slice(&key, GFP_KERNEL)?;
    Ok(edit)
}

#[inline(never)]
pub(super) fn rename(
    old: &[u8],
    prior: &[u8],
    objects: &Objects<'_>,
    id: [u8; 16],
    base_tx: u64,
    tx: u64,
    generation: u64,
    from: &[u8],
    to: &[u8],
    child: u64,
    victim: u64,
    vacant: impl Fn(Key) -> bool,
) -> Result<Edit> {
    let owner = u64_at(old, 12)?;
    let count = u64_at(old, 28)?;
    let next = count
        .checked_sub(u64::from(victim != 0))
        .ok_or_else(dirty)?;
    let mut added = alloc(&(to.len() as u32).to_le_bytes())?;
    added.extend_from_slice(to, GFP_KERNEL)?;
    added.extend_from_slice(
        &wire::directory_entry_fields(child, generation, 2),
        GFP_KERNEL,
    )?;
    let mut edit = Edit {
        root: KVVec::new(),
        edges: KVVec::new(),
        pages: KVVec::new(),
    };
    let mut tree = Tree {
        nodes: KVVec::new(),
        names: KVVec::new(),
    };
    let root = match u16_at(old, 10)? {
        wire::DIRECTORY_INLINE if prior.is_empty() => {
            let deleted = remove_entry(old.get(36..).ok_or_else(dirty)?, from, child)?;
            let rows = if victim == 0 {
                insert_entry(&deleted, to, &added)?
            } else {
                replace_entry(&deleted, to, victim, &added)?
            };
            if rows.len() <= wire::DIRECTORY_INLINE_MAX {
                edit.root = alloc(&wire::directory_header(
                    wire::DIRECTORY_INLINE,
                    owner,
                    generation,
                    next,
                ))?;
                edit.root.extend_from_slice(&rows, GFP_KERNEL)?;
                return Ok(edit);
            }
            tree.new_leaf(&rows, next)?
        }
        wire::DIRECTORY_INDEXED => {
            let at = tree.root(old, prior, objects, id, owner, base_tx, count)?;
            let change = if victim == 0 {
                Mutation::Insert(&added)
            } else {
                Mutation::Replace(victim, &added)
            };
            let root = match tree.edit(at, prior, objects, from, Mutation::Remove(child))? {
                Some(deleted) => tree
                    .edit(deleted, prior, objects, to, change)?
                    .ok_or_else(dirty)?,
                None if victim == 0 => tree.new_leaf(&added, next)?,
                None => return Err(dirty()),
            };
            if let Some(rows) = tree.rows(root, prior, objects)? {
                edit.root = alloc(&wire::directory_header(
                    wire::DIRECTORY_INLINE,
                    owner,
                    generation,
                    next,
                ))?;
                edit.root.extend_from_slice(&rows, GFP_KERNEL)?;
                return Ok(edit);
            }
            root
        }
        _ => return Err(dirty()),
    };
    let key = tree.stage(root, prior, &mut edit, id, owner, tx, vacant)?;
    edit.root = alloc(&wire::directory_header(
        wire::DIRECTORY_INDEXED,
        owner,
        generation,
        next,
    ))?;
    edit.root.extend_from_slice(&key, GFP_KERNEL)?;
    Ok(edit)
}

#[inline(never)]
pub(super) fn unlink(
    old: &[u8],
    prior: &[u8],
    objects: &Objects<'_>,
    id: [u8; 16],
    base_tx: u64,
    tx: u64,
    generation: u64,
    from: &[u8],
    child: u64,
    vacant: impl Fn(Key) -> bool,
) -> Result<Edit> {
    let owner = u64_at(old, 12)?;
    let count = u64_at(old, 28)?;
    let next = count.checked_sub(1).ok_or_else(dirty)?;
    let mut edit = Edit {
        root: KVVec::new(),
        edges: KVVec::new(),
        pages: KVVec::new(),
    };
    let inline = wire::directory_header(wire::DIRECTORY_INLINE, owner, generation, next);
    match u16_at(old, 10)? {
        wire::DIRECTORY_INLINE if prior.is_empty() => {
            edit.root = alloc(&inline)?;
            let rows = remove_entry(old.get(36..).ok_or_else(dirty)?, from, child)?;
            edit.root.extend_from_slice(&rows, GFP_KERNEL)?;
        }
        wire::DIRECTORY_INDEXED => {
            let mut tree = Tree {
                nodes: KVVec::new(),
                names: KVVec::new(),
            };
            let at = tree.root(old, prior, objects, id, owner, base_tx, count)?;
            match tree.edit(at, prior, objects, from, Mutation::Remove(child))? {
                None if next == 0 => edit.root = alloc(&inline)?,
                Some(root) => {
                    if let Some(rows) = tree.rows(root, prior, objects)? {
                        edit.root = alloc(&inline)?;
                        edit.root.extend_from_slice(&rows, GFP_KERNEL)?;
                    } else {
                        let key = tree.stage(root, prior, &mut edit, id, owner, tx, vacant)?;
                        edit.root = alloc(&wire::directory_header(
                            wire::DIRECTORY_INDEXED,
                            owner,
                            generation,
                            next,
                        ))?;
                        edit.root.extend_from_slice(&key, GFP_KERNEL)?;
                    }
                }
                _ => return Err(dirty()),
            }
        }
        _ => return Err(dirty()),
    }
    Ok(edit)
}

pub(super) fn prepared_pages(
    root: &[u8],
    edges: &[u8],
    objects: &Objects<'_>,
    id: [u8; 16],
    tx: u64,
) -> Result<usize> {
    match u16_at(root, 10)? {
        wire::DIRECTORY_INLINE if edges.is_empty() => Ok(0),
        wire::DIRECTORY_INDEXED => {
            let owner = u64_at(root, 12)?;
            let mut count = 0;
            for edge in edges.chunks_exact(ROW) {
                let page = read_edge(objects, edge, wire::DIRECTORY_PAGE_MAX)?;
                if inspect(&page, edge, id, owner, tx)?.birth == tx {
                    count += 1;
                    if count > 4 * usize::from(wire::DIRECTORY_MAX_HEIGHT) + 3 {
                        return Err(unsupported());
                    }
                }
            }
            Ok(count)
        }
        _ => Err(dirty()),
    }
}

// Inspect candidate leaf names once. They only identify a request;
// the caller checks the exact graph after replay against the old state.
pub(super) fn prepared_removal<'a>(
    root: &[u8],
    edges: &[u8],
    objects: &Objects<'_>,
    id: [u8; 16],
    tx: u64,
    child: u64,
    aliases: &mut [(&'a [u8], bool)],
) -> Result<(&'a [u8], usize)> {
    if aliases.windows(2).any(|p| p[0].0 >= p[1].0) {
        return Err(dirty());
    }
    let mut mark = |mut rows: &[u8]| -> Result<()> {
        while !rows.is_empty() {
            let (entry, rest) = name(rows)?;
            if u64_at(rest, 0)? == child {
                let index = aliases.binary_search_by(|(old, _)| old.cmp(&entry))
                    .map_err(|_| dirty())?;
                if core::mem::replace(&mut aliases[index].1, true) {
                    return Err(dirty());
                }
            }
            rows = rest.get(20..).ok_or_else(dirty)?;
        }
        Ok(())
    };
    let body = root.get(36..).ok_or_else(dirty)?;
    let mut count = 0;
    match u16_at(root, 10)? {
        wire::DIRECTORY_INLINE if edges.is_empty() => mark(body)?,
        wire::DIRECTORY_INDEXED => {
            if edges.len() < ROW || body != edge_key(&edges[edges.len() - ROW..])? {
                return Err(dirty());
            }
            let owner = u64_at(root, 12)?;
            for edge in edges.chunks_exact(ROW) {
                let page = read_edge(objects, edge, wire::DIRECTORY_PAGE_MAX)?;
                let h = inspect(&page, edge, id, owner, tx)?;
                if h.birth == tx {
                    count += 1;
                    if count > 4 * usize::from(wire::DIRECTORY_MAX_HEIGHT) + 3 {
                        return Err(unsupported());
                    }
                }
                if h.height == 1 {
                    mark(&page[HEADER..])?;
                }
            }
        }
        _ => return Err(dirty()),
    }
    let mut absent = aliases.iter().filter(|(_, seen)| !seen);
    let &(entry, _) = absent.next().ok_or_else(dirty)?;
    if absent.next().is_some() {
        return Err(dirty());
    }
    Ok((entry, count))
}

// Recovery may derive the request only from the prepared page set. The caller
// replays insert() against the old selected root and checks the exact graph.
pub(super) fn prepared_entry(
    root: &[u8],
    edges: &[u8],
    objects: &Objects<'_>,
    id: [u8; 16],
    tx: u64,
    child: u64,
    birth: Option<u64>,
) -> Result<(KVVec<u8>, usize)> {
    let body = root.get(36..).ok_or_else(dirty)?;
    let (mut result, mut count) = (None, 0);
    match u16_at(root, 10)? {
        wire::DIRECTORY_INLINE if edges.is_empty() => {
            result = lookup_row(body, child, birth)?.map(alloc).transpose()?;
        }
        wire::DIRECTORY_INDEXED => {
            if edges.len() < ROW || body != edge_key(&edges[edges.len() - ROW..])? {
                return Err(dirty());
            }
            let owner = u64_at(root, 12)?;
            for edge in edges.chunks_exact(ROW) {
                let page = read_edge(objects, edge, wire::DIRECTORY_PAGE_MAX)?;
                let h = inspect(&page, edge, id, owner, tx)?;
                if h.birth != tx {
                    continue;
                }
                count += 1;
                if count > 4 * usize::from(wire::DIRECTORY_MAX_HEIGHT) + 3 {
                    return Err(unsupported());
                }
                if h.height == 1 {
                    if let Some(entry) = lookup_row(&page[HEADER..], child, birth)? {
                        if result.replace(alloc(entry)?).is_some() {
                            return Err(dirty());
                        }
                    }
                }
            }
        }
        _ => return Err(dirty()),
    }
    Ok((result.ok_or_else(dirty)?, count))
}
