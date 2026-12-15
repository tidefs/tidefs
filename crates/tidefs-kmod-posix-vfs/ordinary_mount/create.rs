// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Add an inode and its dependencies to the ordinary named filesystem.
use super::{
    content,
    directory_edit::{self, Key},
    envelope::{self, metadata_key, u16_at, u64_at},
    fold::{alloc, append_row, push, replace_edge, set64, successor, verify_prepared_graph},
    namespace::{read_edge, u32_at, CTIME_OFFSET, MAX_INODES, MTIME_OFFSET, SYMLINK_MAX},
    wire, write,
};
use crate::{
    blake3,
    ordinary::{
        dirty, pool_keys_wire,
        pool_root_wire::{self, Dataset},
        publish::NewObject,
        receipt::VerifiedPoolRoot,
        record_wire::name_key,
        unsupported,
    },
    volume_keys_wire,
};
use kernel::{error::code, prelude::*};

const DIR: u32 = 1;
const FILE: u32 = 2;
const SYMLINK: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Directory,
    Regular,
    Symlink,
}

impl Kind {
    fn mode_type(self) -> u32 {
        match self {
            Self::Directory => 0o040000,
            Self::Regular => 0o100000,
            Self::Symlink => 0o120000,
        }
    }

    fn wire_kind(self) -> u32 {
        match self {
            Self::Directory => DIR,
            Self::Regular => FILE,
            Self::Symlink => SYMLINK,
        }
    }

    fn link_count(self) -> u32 {
        match self {
            Self::Directory => 2,
            Self::Regular | Self::Symlink => 1,
        }
    }

    fn child_rows(self) -> u64 {
        match self {
            Self::Directory => 2,
            Self::Regular => 1,
            Self::Symlink => 3,
        }
    }

    pub(super) fn from_mode(mode: u32) -> Result<Self> {
        match mode & 0o170000 {
            0o040000 => Ok(Self::Directory),
            0o100000 => Ok(Self::Regular),
            0o120000 => Ok(Self::Symlink),
            _ => Err(unsupported()),
        }
    }

    fn object_count(self) -> usize {
        5 + self.child_rows() as usize
    }
}
const PARENT_DIR_INDEX: u64 = 2;

pub(super) struct Create<'a> {
    pub(super) kind: Kind,
    pub(super) parent: u64,
    pub(super) name: &'a [u8],
    pub(super) target: &'a [u8],
    pub(super) mode: u32,
    pub(super) uid: u32,
    pub(super) gid: u32,
    pub(super) stamp: i64,
}

fn add_bitmap(old: &[u8], child: u64, next: u64, count: u64, generation: u64, size: u64) -> Result<KVVec<u8>> {
    let words = u64_at(old, 36)? as usize;
    let new_words = next.div_ceil(64) as usize;
    if words > new_words || new_words > (MAX_INODES as usize).div_ceil(64) + 1 {
        return Err(unsupported());
    }
    let old_end = 44 + 8 * words;
    let new_end = 44 + 8 * new_words;
    // No snapshot pins, byte reservations, orphan bytes or hard/soft quota.
    if old.len() != old_end + 76
        || old[old_end + 28..old_end + 60] != [0; 32]
        || old[old_end + 68..old_end + 76] != [0; 8]
    {
        return Err(unsupported());
    }
    let mut sb = KVVec::from_elem(0, new_end + 76, GFP_KERNEL)?;
    sb[..old_end].copy_from_slice(&old[..old_end]);
    sb[new_end..].copy_from_slice(&old[old_end..]);
    for offset in [new_end + 12, new_end + 20] {
        let total = u64_at(&sb, offset)?.checked_add(size).ok_or(code::EOVERFLOW)?;
        set64(&mut sb, offset, total);
    }
    let bit = (child - 1) as usize;
    let byte = &mut sb[44 + bit / 8];
    if *byte & (1 << (bit % 8)) != 0 {
        return Err(dirty());
    }
    *byte |= 1 << (bit % 8);
    for (offset, field) in [
        (12, next),
        (20, generation),
        (28, count),
        (36, new_words as u64),
    ] {
        set64(&mut sb, offset, field);
    }
    Ok(sb)
}

fn new_inode(r: &Create<'_>, child: u64, gen: u64) -> Result<KVVec<u8>> {
    let mut inode = KVVec::from_elem(0, 144, GFP_KERNEL)?;
    inode[..8].copy_from_slice(&wire::INODE_MAGIC);
    inode[8..10].copy_from_slice(&wire::FILESYSTEM_FORMAT_VERSION.to_le_bytes());
    for (offset, field) in [
        (28, r.kind.wire_kind()),
        (32, r.mode),
        (36, r.uid),
        (40, r.gid),
        (44, r.kind.link_count()),
    ] {
        inode[offset..offset + 4].copy_from_slice(&field.to_le_bytes());
    }
    for (offset, field) in [
        (12, child),
        (20, gen),
        (52, r.target.len() as u64),
        (60, gen),
        (68, gen),
        (80, r.stamp as u64),
        (88, r.stamp as u64),
        (96, r.stamp as u64),
        (104, r.stamp as u64),
    ] {
        set64(&mut inode, offset, field);
    }
    inode[112..116].copy_from_slice(b"XATB");
    Ok(inode)
}

#[inline(never)]
pub(super) fn plan(
    held: &VerifiedPoolRoot<'_>,
    reference: Dataset,
    selected: &wire::Commit,
    state: &envelope::Verified,
    r: &Create<'_>,
    key: &[u8; 32],
    recovery: Option<(u64, u64)>,
) -> Result<KVVec<NewObject>> {
    if r.name.is_empty()
        || r.name.len() > 255
        || r.name == b"."
        || r.name == b".."
        || r.name.contains(&0)
        || r.name.contains(&b'/')
        || r.mode & !0o177777 != 0
        || r.mode & 0o170000 != r.kind.mode_type()
        || (r.kind == Kind::Symlink) == r.target.is_empty()
        || r.target.contains(&0)
        || r.uid == u32::MAX
        || r.gid == u32::MAX
    {
        return Err(code::EINVAL);
    }
    if r.target.len() as u64 > SYMLINK_MAX {
        return Err(code::ENAMETOOLONG);
    }
    let before = recovery.map(|(first, _)| first);
    // The ordinary userspace owner cannot resolve a non-UTF-8 component
    // (its inode-to-path cache uses strings). Do not publish an entry it
    // cannot look up. Native reads of admitted raw names are unchanged.
    if core::str::from_utf8(r.name).is_err() {
        return Err(unsupported());
    }
    if state.namespace.lookup(r.parent, r.name)? != 0 {
        return Err(code::EEXIST);
    }
    state.namespace.check_directory_edge_budget()?;
    if r.kind == Kind::Symlink {
        state.namespace.check_new_link_budget(r.target.len())?;
    }
    let pool = pool_root_wire::Root::decode(&held.bytes).map_err(|_| dirty())?;
    let generation = write::target_generation(selected, state.namespace.max_data_version())?;
    if !state.inline
        || !pool.reclaim_cursors.is_empty()
        || pool.datasets().any(|d| d.kind == 3)
        || generation != reference.generation.checked_add(1).ok_or(code::EOVERFLOW)?
    {
        return Err(unsupported());
    }
    let child = selected.next_inode;
    let next = child.checked_add(1).ok_or(code::ENOSPC)?;
    let count = selected.inode_count.checked_add(1).ok_or(code::ENOSPC)?;
    if !(2..=MAX_INODES).contains(&child) || count > MAX_INODES {
        return Err(code::ENOSPC);
    }
    let added = r.kind.child_rows();
    let mut nrows = selected
        .manifest_entries
        .checked_add(added)
        .ok_or(code::ENOSPC)?;
    if state.manifest.len() + added as usize * wire::MANIFEST_ROW_BYTES
        > wire::MANIFEST_INLINE_BYTES
    {
        return Err(unsupported());
    }
    let id = reference.id;
    const SLOTS: u64 = wire::FILESYSTEM_ROOT_SLOT_COUNT;
    if selected.slot != selected.transaction % SLOTS {
        return Err(dirty());
    }
    let lower = selected
        .transaction
        .checked_add(1)
        .ok_or(code::EOVERFLOW)?
        .max(generation);
    let slot = (selected.slot + 1) % SLOTS;
    let mut tx = lower
        .checked_add((slot + SLOTS - lower % SLOTS) % SLOTS)
        .ok_or(code::EOVERFLOW)?;
    let vacant = |k| {
        [k, pool_keys_wire::placement_receipt_key(k)]
            .into_iter()
            .all(|key| match before {
                Some(first) => !held.index.contains_before(key, first),
                None => !held.index.contains(key),
            })
    };
    let layout_key = metadata_key(id, &wire::content_name(child, generation));
    let chunk_key = metadata_key(id, &wire::chunk_name(child, generation, 0));
    if (r.kind != Kind::Directory && !vacant(layout_key))
        || (r.kind == Kind::Symlink && !vacant(chunk_key))
    {
        return Err(dirty());
    }
    let mut keys = None;
    for _ in 0..SLOTS {
        let names = [
            metadata_key(id, &wire::inode_name(tx, r.parent)),
            metadata_key(id, &wire::inode_name(tx, child)),
            metadata_key(id, &wire::directory_name(tx, r.parent)),
            metadata_key(id, &wire::directory_name(tx, child)),
            metadata_key(id, &wire::superblock_name(tx)),
            metadata_key(id, &wire::manifest_name(tx)),
        ];
        if names
            .iter()
            .copied()
            .enumerate()
            .all(|(i, k)| (i == 3 && r.kind != Kind::Directory) || vacant(k))
        {
            keys = Some(names);
            break;
        }
        tx = tx.checked_add(SLOTS).ok_or(code::EOVERFLOW)?;
    }
    let [pino, cino, pdir, cdir, sb_key, manifest_key] = keys.ok_or(code::ENOSPC)?;
    let mut manifest = alloc(&state.manifest)?;
    for (offset, field) in [(12, tx), (20, generation), (28, nrows)] {
        set64(&mut manifest, offset, field);
    }
    let objects = held.objects();
    let sb = add_bitmap(&state.superblock, child, next, count, generation, r.target.len() as u64)?;
    let mut parent_inode = None;
    let mut parent_directory = None;
    let mut page_change = None;
    let mut has_superblock = false;
    let inode_row = state.namespace.inode_row(r.parent)?;
    let directory_row = state.namespace.directory_row(r.parent)?;
    for (i, row) in manifest[wire::MANIFEST_HEADER..]
        .chunks_exact_mut(wire::MANIFEST_ROW_BYTES)
        .enumerate()
    {
        match row[0] {
            1 => {
                if has_superblock {
                    return Err(dirty());
                }
                replace_edge(row, sb_key, &sb);
                has_superblock = true;
            }
            2 if i == inode_row => {
                let mut bytes = read_edge(&objects, row, 128 * 1024)?;
                if bytes.starts_with(&wire::INODE_MAGIC) && u64_at(&bytes, 12)? == r.parent {
                    if bytes.len() != 144 || u32_at(&bytes, 28)? != DIR {
                        return Err(dirty());
                    }
                    if r.kind == Kind::Directory {
                        let links = u32_at(&bytes, 44)?.checked_add(1).ok_or(code::EMLINK)?;
                        bytes[44..48].copy_from_slice(&links.to_le_bytes());
                    }
                    let size = u64_at(&bytes, 52)?.checked_add(1).ok_or(code::ENOSPC)?;
                    let rev = u64_at(&bytes, 136)?.checked_add(1).ok_or(code::EOVERFLOW)?;
                    let mtime = u64_at(&bytes, MTIME_OFFSET)? as i64;
                    let ctime = u64_at(&bytes, CTIME_OFFSET)? as i64;
                    let changed = r
                        .stamp
                        .max(mtime.saturating_add(1))
                        .max(ctime.saturating_add(1)) as u64;
                    for (offset, field) in [
                        (52, size),
                        (60, generation),
                        (68, generation),
                        (MTIME_OFFSET, changed),
                        (CTIME_OFFSET, changed),
                        (136, rev),
                    ] {
                        set64(&mut bytes, offset, field);
                    }
                    replace_edge(row, pino, &bytes);
                    parent_inode = Some(bytes);
                }
            }
            3 if i == directory_row => {
                let old = read_edge(&objects, row, wire::DIRECTORY_PAGE_MAX)?;
                if u64_at(&old, 12)? == r.parent {
                    let start = wire::MANIFEST_HEADER + (i + 1) * wire::MANIFEST_ROW_BYTES;
                    let prior = directory_edit::page_edges(&state.manifest[start..]);
                    let edit = directory_edit::insert(
                        &old,
                        prior,
                        &objects,
                        id,
                        selected.transaction,
                        tx,
                        generation,
                        r.name,
                        child,
                        r.kind.wire_kind(),
                        0,
                        vacant,
                    )?;
                    replace_edge(row, pdir, &edit.root);
                    parent_directory = Some(edit.root);
                    page_change = Some((start, prior.len(), edit.edges, edit.pages));
                }
            }
            6 => return Err(unsupported()),
            _ => (),
        }
    }
    if !has_superblock {
        return Err(dirty());
    }
    let (start, removed, edges, mut graph) = page_change.ok_or_else(dirty)?;
    nrows = nrows
        .checked_sub((removed / wire::MANIFEST_ROW_BYTES) as u64)
        .and_then(|n| n.checked_add((edges.len() / wire::MANIFEST_ROW_BYTES) as u64))
        .ok_or_else(dirty)?;
    let mut next = alloc(&manifest[..start])?;
    set64(&mut next, 28, nrows);
    next.extend_from_slice(&edges, GFP_KERNEL)?;
    next.extend_from_slice(&manifest[start + removed..], GFP_KERNEL)?;
    let manifest = next;
    let child_inode = new_inode(r, child, generation)?;
    let child_dir = if r.kind == Kind::Directory {
        Some(alloc(&wire::directory_header(
            wire::DIRECTORY_INLINE,
            child,
            generation,
            0,
        ))?)
    } else {
        None
    };
    let target = if r.kind == Kind::Symlink {
        let first = match recovery {
            Some((_, birth)) => birth,
            None => held.first_placement_generation()?,
        };
        // Directory pages come first, followed by parent inode, child inode
        // and parent directory. This layout names the actual staged chunk.
        let birth = first.checked_add(graph.len() as u64 + 3).ok_or(code::EOVERFLOW)?;
        let chunk = content::raw_chunk(child, generation, 0, &[], r.target)?;
        let layout = content::link_layout(child, generation, r.target.len() as u32, &chunk, birth)?;
        Some((chunk, layout))
    } else {
        None
    };
    // The highest inode ID follows the old inode/content/directory rows
    // but precedes extent maps and the superblock in the shared manifest.
    let at = manifest[wire::MANIFEST_HEADER..]
        .chunks_exact(wire::MANIFEST_ROW_BYTES)
        .position(|row| matches!(row[0], 1 | 7))
        .ok_or_else(dirty)?
        * wire::MANIFEST_ROW_BYTES
        + wire::MANIFEST_HEADER;
    let mut ordered = alloc(&manifest[..at])?;
    // File-like content rows precede the inode in the canonical manifest.
    // This is distinct from the physical staging order below.
    if let Some((chunk, layout)) = &target {
        append_row(&mut ordered, 4, layout_key, layout)?;
        append_row(&mut ordered, 5, chunk_key, chunk)?;
    }
    append_row(&mut ordered, 2, cino, &child_inode)?;
    if let Some(bytes) = &child_dir {
        append_row(&mut ordered, 3, cdir, bytes)?;
    }
    ordered.extend_from_slice(&manifest[at..], GFP_KERNEL)?;
    let manifest = ordered;
    if manifest.len() > wire::MANIFEST_INLINE_BYTES {
        return Err(unsupported());
    }
    let signed = successor(tx, generation, &sb, &manifest, [0; 32], key)?;
    let digest = *blake3::hash(&signed).as_bytes();
    let root_key = volume_keys_wire::semantic(&id, 1, generation, &digest, name_key);
    push(&mut graph, parent_inode.ok_or_else(dirty)?, pino)?;
    push(&mut graph, child_inode, cino)?;
    push(&mut graph, parent_directory.ok_or_else(dirty)?, pdir)?;
    if let Some(bytes) = child_dir {
        push(&mut graph, bytes, cdir)?;
    }
    if let Some((chunk, layout)) = target {
        push(&mut graph, chunk, chunk_key)?;
        push(&mut graph, layout, layout_key)?;
    }
    push(&mut graph, sb, sb_key)?;
    push(&mut graph, manifest, manifest_key)?;
    push(&mut graph, signed, root_key)?;
    Ok(graph)
}

/// The prepared graph can suggest only the input to the same creation
/// planner. Its exact bytes, scope, placement and signature are then checked
/// against that plan before any normal selector can be changed.
#[inline(never)]
pub(super) fn recover(
    held: &VerifiedPoolRoot<'_>,
    row: usize,
    reference: Dataset,
    selected: &wire::Commit,
    requested: &wire::Commit,
    state: &envelope::Verified,
    key: &[u8; 32],
    started: &mut bool,
) -> Result<()> {
    let prepared = held.prepared.as_ref().ok_or_else(dirty)?;
    if requested.next_inode != selected.next_inode.checked_add(1).ok_or_else(dirty)?
        || requested.inode_count != selected.inode_count.checked_add(1).ok_or_else(dirty)?
    {
        return Err(dirty());
    }
    let objects = held.objects();
    let id = reference.id;
    let child = selected.next_inode;
    let inode = objects.read_receipted(
        metadata_key(id, &wire::inode_name(requested.transaction, child)),
        144,
    )?;
    let manifest = objects.read_receipted(
        metadata_key(id, &wire::manifest_name(requested.transaction)),
        wire::MANIFEST_INLINE_BYTES,
    )?;
    let kind = match u32_at(&inode, 28)? {
        DIR => Kind::Directory,
        FILE => Kind::Regular,
        SYMLINK => Kind::Symlink,
        _ => return Err(dirty()),
    };
    let suffix = prepared
        .sequence
        .checked_sub(2 * kind.object_count() as u64)
        .ok_or_else(dirty)?;
    let index = suffix + 2 * PARENT_DIR_INDEX;
    let rows = manifest.get(wire::MANIFEST_HEADER..).ok_or_else(dirty)?;
    if rows.len() % wire::MANIFEST_ROW_BYTES != 0 {
        return Err(dirty());
    }
    let mut table = None;
    let row_len = wire::MANIFEST_ROW_BYTES;
    for (i, edge) in rows.chunks_exact(row_len).enumerate() {
        let k: Key = edge[4..36].try_into().map_err(|_| dirty())?;
        if edge[0] == 3 && held.index.sequence(k) == Some(index) {
            if table.is_some() {
                return Err(dirty());
            }
            table = Some((
                read_edge(&objects, edge, wire::DIRECTORY_PAGE_MAX)?,
                (i + 1) * row_len,
            ));
        }
    }
    let (table, at) = table.ok_or_else(dirty)?;
    let parent = u64_at(&table, 12)?;
    let (name, pages) = directory_edit::prepared_entry(
        &table,
        directory_edit::page_edges(&rows[at..]),
        &objects,
        id,
        requested.transaction,
        child,
        None,
    )?;
    let first = suffix.checked_sub(2 * pages as u64).ok_or_else(dirty)?;
    let birth = prepared.placement.checked_sub((prepared.sequence - first) / 2)
        .filter(|&n| n > 0).ok_or_else(dirty)?;
    let chunk = if kind == Kind::Symlink {
        let key = metadata_key(id, &wire::chunk_name(child, requested.generation, 0));
        let sequence = index.checked_add(2).ok_or_else(dirty)?;
        let placement = birth.checked_add(pages as u64 + 3).ok_or_else(dirty)?;
        if held.index.sequence(key) != Some(sequence) {
            return Err(dirty());
        }
        objects.read_receipted_at(key, content::CHUNK_HEADER + SYMLINK_MAX as usize, Some(placement))?
    } else {
        KVVec::new()
    };
    let target = if kind == Kind::Symlink {
        // These bytes are only a candidate request; verify_prepared_graph
        // compares the rebuilt chunk, layout and full signed graph below.
        chunk.get(content::CHUNK_HEADER..).ok_or_else(dirty)?
    } else {
        &[]
    };
    let request = Create {
        kind,
        parent,
        name: &name,
        target,
        mode: u32_at(&inode, 32)?,
        uid: u32_at(&inode, 36)?,
        gid: u32_at(&inode, 40)?,
        stamp: u64_at(&inode, 104)? as i64,
    };
    let graph = plan(held, reference, selected, state, &request, key, Some((first, birth)))?;
    if graph.len() != kind.object_count() + pages {
        return Err(dirty());
    }
    verify_prepared_graph(held, row, reference, &graph)?;
    prepared.seal(held, started)
}
