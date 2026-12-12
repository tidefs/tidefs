// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Verify the ordinary named filesystem's selected namespace before exposing it.
use super::envelope::{metadata_key, u16_at, u64_at};
use crate::{
    ordinary::{dirty, object::Objects, record_wire, unsupported},
    root_authentication_wire as wire,
};
use kernel::{
    prelude::*,
    rbtree::{RBTree, RBTreeNode},
};

const ROOT: u64 = 1;
const DIR: u32 = 1;
const FILE: u32 = 2;
const MAX_INODES: u64 = 65536;
const MAX_EDGES: usize = 262144;
const MAX_INODE_BYTES: usize = 128 * 1024;

struct Inode {
    kind: u32,
    size: u64,
    version: u64,
    links: u32,
    incoming: u64,
    edges: Option<KVVec<Edge>>,
    seen: bool,
}

struct Edge {
    target: u64,
    kind: u32,
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    let part = bytes.get(at..at + 4).ok_or_else(dirty)?;
    Ok(u32::from_le_bytes(part.try_into().map_err(|_| dirty())?))
}

fn allocated(bitmap: &[u8], n: u64) -> bool {
    n.checked_sub(1)
        .and_then(|bit| usize::try_from(bit / 8).ok())
        .and_then(|byte| bitmap.get(byte))
        .is_some_and(|byte| byte & (1 << ((n - 1) % 8)) != 0)
}

fn inode_frame(bytes: &[u8]) -> Result<(u64, Inode)> {
    if !bytes.starts_with(&wire::INODE_MAGIC)
        || u16_at(bytes, 8)? != wire::FILESYSTEM_FORMAT_VERSION
    {
        return Err(dirty());
    }
    let n = u64_at(bytes, 12)?;
    let kind = u32_at(bytes, 28)?;
    let links = u32_at(bytes, 44)?;
    let modes = u32_at(bytes, 32)?;
    if n == 0 || u64_at(bytes, 20)? == 0 || kind == 0 || kind > 8 {
        return Err(dirty());
    }
    if !matches!(kind, DIR | FILE)
        || links == 0
        || u16_at(bytes, 10)? != 0
        || u32_at(bytes, 48)? != 0
    {
        return Err(unsupported());
    }
    if modes & !0o177777 != 0
        || modes & 0o170000 != (if kind == DIR { 0o040000 } else { 0o100000 })
        || u32_at(bytes, 76)? != 0
    {
        return Err(dirty());
    }
    // Refuse rather than scrub or ignore ACLs, security xattrs, and special nodes.
    if bytes.get(112..116) != Some(b"XATB") || u16_at(bytes, 116)? != 0 {
        return Err(unsupported());
    }
    if bytes.len() != 144 || bytes[118..128] != [0; 10] {
        return Err(dirty());
    }
    Ok((
        n,
        Inode {
            kind,
            size: u64_at(bytes, 52)?,
            version: u64_at(bytes, 68)?,
            links,
            incoming: 0,
            edges: None,
            seen: false,
        },
    ))
}

fn insert_inode(
    inodes: &mut RBTree<u64, Inode>,
    bitmap: &[u8],
    root: &wire::Commit,
    bytes: &[u8],
    packed: bool,
    previous: &mut Option<u64>,
) -> Result<()> {
    let (n, inode) = inode_frame(bytes)?;
    if !allocated(bitmap, n)
        || n >= root.next_inode
        || inodes.get(&n).is_some()
        || (packed
            && (inode.kind != FILE
                || inode.size != 0
                || previous.is_some_and(|p| p.checked_add(1) != Some(n))))
    {
        return Err(dirty());
    }
    inodes.insert(RBTreeNode::new(n, inode, GFP_KERNEL)?);
    *previous = Some(n);
    Ok(())
}

fn inode_object(
    inodes: &mut RBTree<u64, Inode>,
    bitmap: &[u8],
    root: &wire::Commit,
    mut bytes: &[u8],
) -> Result<()> {
    let mut previous = None;
    if !bytes.starts_with(&wire::INODE_PAGE_MAGIC) {
        return insert_inode(inodes, bitmap, root, bytes, false, &mut previous);
    }
    let count = u64_at(bytes, 8)?;
    if !(2..=wire::INODE_PAGE_COUNT_MAX as u64).contains(&count)
        || bytes.len() > wire::INODE_PAGE_MAX
    {
        return Err(dirty());
    }
    bytes = &bytes[16..];
    for _ in 0..count {
        let len = u32_at(bytes, 0)? as usize;
        let (row, rest) = bytes[4..].split_at_checked(len).ok_or_else(dirty)?;
        insert_inode(inodes, bitmap, root, row, true, &mut previous)?;
        bytes = rest;
    }
    if !bytes.is_empty() {
        return Err(dirty());
    }
    Ok(())
}

fn load_directory(
    inodes: &mut RBTree<u64, Inode>,
    bytes: &[u8],
    edge_count: &mut usize,
) -> Result<()> {
    use wire::*;
    if !bytes.starts_with(&DIRECTORY_MAGIC) || u16_at(bytes, 8)? != FILESYSTEM_FORMAT_VERSION {
        return Err(dirty());
    }
    let layout = u16_at(bytes, 10)?;
    if layout == DIRECTORY_INDEXED {
        return Err(unsupported());
    }
    if layout != DIRECTORY_INLINE {
        return Err(dirty());
    }
    let owner = u64_at(bytes, 12)?;
    let version = u64_at(bytes, 20)?;
    let count = usize::try_from(u64_at(bytes, 28)?).map_err(|_| dirty())?;
    let parent = inodes.get(&owner).ok_or_else(dirty)?;
    if parent.kind != DIR
        || parent.version != version
        || parent.size != count as u64
        || parent.edges.is_some()
    {
        return Err(dirty());
    }
    let mut rows = &bytes[36..];
    if rows.len() > DIRECTORY_INLINE_MAX || count > rows.len() / 25 {
        return Err(dirty());
    }
    *edge_count = edge_count
        .checked_add(count)
        .filter(|&n| n <= MAX_EDGES)
        .ok_or_else(unsupported)?;
    let mut edges = KVVec::new();
    let mut child_dirs: u32 = 0;
    let mut previous: &[u8] = &[];
    for _ in 0..count {
        let len = u32_at(rows, 0)? as usize;
        let (name, rest) = rows[4..].split_at_checked(len).ok_or_else(dirty)?;
        if name <= previous
            || len > 255
            || name == b"."
            || name == b".."
            || name.contains(&0)
            || name.contains(&b'/')
        {
            return Err(dirty());
        }
        previous = name;
        let target = u64_at(rest, 0)?;
        // The serialized generation is the edge birth. Recovered userspace
        // compares identity and kind, not current inode metadata generation.
        let _edge_birth = u64_at(rest, 8)?;
        let kind = u32_at(rest, 16)?;
        let child = inodes.get_mut(&target).ok_or_else(dirty)?;
        if child.kind != kind || target == ROOT {
            return Err(dirty());
        }
        child.incoming += 1;
        if kind == DIR {
            if child.incoming != 1 {
                return Err(dirty());
            }
            child_dirs += 1;
        }
        edges.push(Edge { target, kind }, GFP_KERNEL)?;
        rows = &rest[20..];
    }
    let parent = inodes.get_mut(&owner).ok_or_else(dirty)?;
    if !rows.is_empty() || parent.links != child_dirs + 2 {
        return Err(dirty());
    }
    parent.edges = Some(edges);
    Ok(())
}

fn validate_graph(inodes: &mut RBTree<u64, Inode>, count: u64) -> Result<()> {
    for (&id, inode) in inodes.iter() {
        if match inode.kind {
            DIR => inode.edges.is_none() || inode.incoming != u64::from(id != ROOT),
            FILE => inode.incoming != u64::from(inode.links) || inode.edges.is_some(),
            _ => true,
        } {
            return Err(dirty());
        }
    }
    if inodes.get(&ROOT).is_none_or(|i| i.kind != DIR) {
        return Err(dirty());
    }
    let mut todo = KVVec::new();
    todo.push(ROOT, GFP_KERNEL)?;
    let mut reached = 0;
    while let Some(n) = todo.pop() {
        let inode = inodes.get_mut(&n).ok_or_else(dirty)?;
        if inode.seen {
            continue;
        }
        inode.seen = true;
        reached += 1;
        if let Some(edges) = &inode.edges {
            for edge in edges.iter() {
                debug_assert!(matches!(edge.kind, DIR | FILE));
                todo.push(edge.target, GFP_KERNEL)?;
            }
        }
    }
    if reached != count {
        return Err(dirty());
    }
    Ok(())
}

#[inline(never)]
fn read_edge(objects: &Objects<'_>, row: &[u8], max: usize) -> Result<KVVec<u8>> {
    let key = row[4..36].try_into().map_err(|_| dirty())?;
    let bytes = objects.read_receipted(key, max)?;
    if record_wire::checksum64(&bytes) != u64_at(row, 36)? {
        return Err(dirty());
    }
    Ok(bytes)
}

#[inline(never)]
pub(super) fn load(
    objects: &Objects<'_>,
    id: [u8; 16],
    root: &wire::Commit,
    superblock: &[u8],
    manifest: &[u8],
) -> Result<()> {
    if let Some(head) = objects.read_raw_optional(metadata_key(id, wire::INTENT_HEAD_NAME), 8)? {
        if head.len() != 8 {
            return Err(dirty());
        }
        if u64_at(&head, 0)? != 0 {
            return Err(unsupported());
        }
    }
    if root.inode_count > MAX_INODES {
        return Err(unsupported());
    }
    let bitmap_end = superblock.len().checked_sub(12 + 64).ok_or_else(dirty)?;
    let bitmap = superblock.get(44..bitmap_end).ok_or_else(dirty)?;
    let count: u64 = bitmap.iter().map(|byte| u64::from(byte.count_ones())).sum();
    if count != root.inode_count {
        return Err(dirty());
    }
    let rows = manifest[wire::MANIFEST_HEADER..].chunks_exact(wire::MANIFEST_ROW_BYTES);
    let mut inodes = RBTree::new();
    for row in rows.clone().filter(|row| row[0] == 2) {
        let bytes = read_edge(objects, row, MAX_INODE_BYTES)?;
        inode_object(&mut inodes, bitmap, root, &bytes)?;
    }
    if inodes.iter().count() as u64 != count {
        return Err(dirty());
    }
    let mut edge_count = 0;
    for row in rows {
        match row[0] {
            3 => load_directory(
                &mut inodes,
                &read_edge(objects, row, 4096)?,
                &mut edge_count,
            )?,
            8 => return Err(unsupported()),
            _ => (),
        }
    }
    validate_graph(&mut inodes, count)
}
