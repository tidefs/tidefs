// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Insert one empty inode into an inline parent in the ordinary named filesystem.
use super::{
    directory,
    envelope::{self, metadata_key, u16_at, u64_at},
    fold::{alloc, append_row, push, replace_edge, set64, successor, verify_prepared_graph},
    namespace::{read_edge, u32_at, CTIME_OFFSET, MAX_INODES, MTIME_OFFSET},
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Directory,
    Regular,
}

impl Kind {
    fn mode_type(self) -> u32 {
        match self {
            Self::Directory => 0o040000,
            Self::Regular => 0o100000,
        }
    }

    fn wire_kind(self) -> u32 {
        match self {
            Self::Directory => DIR,
            Self::Regular => FILE,
        }
    }

    fn link_count(self) -> u32 {
        match self {
            Self::Directory => 2,
            Self::Regular => 1,
        }
    }

    fn child_rows(self) -> u64 {
        match self {
            Self::Directory => 2,
            Self::Regular => 1,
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
    pub(super) mode: u32,
    pub(super) uid: u32,
    pub(super) gid: u32,
    pub(super) stamp: i64,
}

fn add_bitmap(old: &[u8], child: u64, next: u64, count: u64, generation: u64) -> Result<KVVec<u8>> {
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

type Key = [u8; 32];

// Keep all nonmutated page rows. The changed leaf's one row, when present,
// follows its directory header in the canonical userspace manifest order.
fn directory_rows<'a>(
    root: &'a [u8],
    manifest: &[u8],
    objects: &crate::ordinary::object::Objects<'_>,
    page: &'a mut Option<(Key, KVVec<u8>)>,
    id: [u8; 16],
    tx: u64,
) -> Result<&'a [u8]> {
    let body = root.get(36..).ok_or_else(dirty)?;
    match u16_at(root, 10)? {
        wire::DIRECTORY_INLINE => Ok(body),
        wire::DIRECTORY_INDEXED => {
            let key: Key = body.try_into().map_err(|_| dirty())?;
            let edge = manifest[wire::MANIFEST_HEADER..]
                .chunks_exact(wire::MANIFEST_ROW_BYTES)
                .find(|row| row[0] == 8 && row[4..36] == key)
                .ok_or_else(dirty)?;
            *page = Some((key, read_edge(objects, edge, wire::DIRECTORY_PAGE_MAX)?));
            directory::single_leaf(
                &page.as_ref().ok_or_else(dirty)?.1,
                key,
                id,
                u64_at(root, 12)?,
                u64_at(root, 28)?,
                tx,
            )
        }
        _ => Err(dirty()),
    }
}

fn insert_entry(old: &[u8], r: &Create<'_>, child: u64, gen: u64) -> Result<KVVec<u8>> {
    let mut tail = old;
    while !tail.is_empty() {
        let (name, rest) = directory::name(tail)?;
        match name.cmp(r.name) {
            core::cmp::Ordering::Less => tail = rest.get(20..).ok_or_else(dirty)?,
            core::cmp::Ordering::Equal => return Err(code::EEXIST),
            core::cmp::Ordering::Greater => break,
        }
    }
    let offset = old.len() - tail.len();
    let mut out = alloc(&old[..offset])?;
    out.extend_from_slice(&(r.name.len() as u32).to_le_bytes(), GFP_KERNEL)?;
    out.extend_from_slice(r.name, GFP_KERNEL)?;
    out.extend_from_slice(
        &wire::directory_entry_fields(child, gen, r.kind.wire_kind()),
        GFP_KERNEL,
    )?;
    out.extend_from_slice(tail, GFP_KERNEL)?;
    Ok(out)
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
    before: Option<u64>,
) -> Result<KVVec<NewObject>> {
    if r.name.is_empty()
        || r.name.len() > 255
        || r.name == b"."
        || r.name == b".."
        || r.name.contains(&0)
        || r.name.contains(&b'/')
        || r.mode & !0o177777 != 0
        || r.mode & 0o170000 != r.kind.mode_type()
        || r.uid == u32::MAX
        || r.gid == u32::MAX
    {
        return Err(code::EINVAL);
    }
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
    if r.kind == Kind::Regular && !vacant(metadata_key(id, &wire::content_name(child, generation)))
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
            .all(|(i, k)| (i == 3 && r.kind == Kind::Regular) || vacant(k))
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
    let sb = add_bitmap(&state.superblock, child, next, count, generation)?;
    let mut parent_inode = None;
    let mut parent_directory = None;
    let mut leaf_change = None;
    let mut has_superblock = false;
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
            2 if parent_inode.is_none() => {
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
            3 if parent_directory.is_none() => {
                let old = read_edge(&objects, row, wire::DIRECTORY_PAGE_MAX)?;
                if u64_at(&old, 12)? == r.parent {
                    let mut old_page = None;
                    let old_rows = directory_rows(
                        &old,
                        &state.manifest,
                        &objects,
                        &mut old_page,
                        id,
                        selected.transaction,
                    )?;
                    let rows = insert_entry(old_rows, r, child, generation)?;
                    let count = u64_at(&old, 28)?.checked_add(1).ok_or(code::ENOSPC)?;
                    let prior = old_page.map(|(key, _)| key);
                    let indexed = prior.is_some() || rows.len() > wire::DIRECTORY_INLINE_MAX;
                    let mut bytes = alloc(&wire::directory_header(
                        if indexed {
                            wire::DIRECTORY_INDEXED
                        } else {
                            wire::DIRECTORY_INLINE
                        },
                        r.parent,
                        generation,
                        count,
                    ))?;
                    if indexed {
                        let (key, page) = directory::stage_leaf(id, r.parent, tx, count, &rows)?;
                        if !vacant(key) {
                            return Err(dirty());
                        }
                        bytes.extend_from_slice(&key, GFP_KERNEL)?;
                        leaf_change = Some((i + 1, prior, key, page));
                    } else {
                        bytes.extend_from_slice(&rows, GFP_KERNEL)?;
                    }
                    replace_edge(row, pdir, &bytes);
                    parent_directory = Some(bytes);
                }
            }
            6 => return Err(unsupported()),
            _ => (),
        }
    }
    if !has_superblock {
        return Err(dirty());
    }
    let mut graph = KVVec::new();
    if let Some((i, prior, key, page)) = leaf_change {
        let start = wire::MANIFEST_HEADER + i * wire::MANIFEST_ROW_BYTES;
        let mut next = alloc(&manifest[..start])?;
        append_row(&mut next, 8, key, &page)?;
        let mut tail = &manifest[start..];
        if let Some(old) = prior {
            let edge = tail.get(..wire::MANIFEST_ROW_BYTES).ok_or_else(dirty)?;
            if edge[0] != 8 || edge[4..36] != old {
                return Err(dirty());
            }
            tail = &tail[wire::MANIFEST_ROW_BYTES..];
        } else {
            nrows = nrows.checked_add(1).ok_or(code::ENOSPC)?;
            set64(&mut next, 28, nrows);
        }
        next.extend_from_slice(tail, GFP_KERNEL)?;
        manifest = next;
        // Prepend the optional leaf. Every original object stays at its
        // old distance from the selector, including the parent directory.
        push(&mut graph, page, key)?;
    }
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
    // The highest inode ID follows the old inode/content/directory rows
    // but precedes extent maps and the superblock in the shared manifest.
    let at = manifest[wire::MANIFEST_HEADER..]
        .chunks_exact(wire::MANIFEST_ROW_BYTES)
        .position(|row| matches!(row[0], 1 | 7))
        .ok_or_else(dirty)?
        * wire::MANIFEST_ROW_BYTES
        + wire::MANIFEST_HEADER;
    let mut ordered = alloc(&manifest[..at])?;
    append_row(&mut ordered, 2, cino, &child_inode)?;
    if let Some(bytes) = &child_dir {
        append_row(&mut ordered, 3, cdir, bytes)?;
    }
    ordered.extend_from_slice(&manifest[at..], GFP_KERNEL)?;
    let manifest = ordered;
    if manifest.len() > wire::MANIFEST_INLINE_BYTES {
        return Err(unsupported());
    }
    let signed = successor(tx, generation, &sb, &manifest, key)?;
    let digest = *blake3::hash(&signed).as_bytes();
    let root_key = volume_keys_wire::semantic(&id, 1, generation, &digest, name_key);
    push(&mut graph, parent_inode.ok_or_else(dirty)?, pino)?;
    push(&mut graph, child_inode, cino)?;
    push(&mut graph, parent_directory.ok_or_else(dirty)?, pdir)?;
    if let Some(bytes) = child_dir {
        push(&mut graph, bytes, cdir)?;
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
    for edge in rows.chunks_exact(wire::MANIFEST_ROW_BYTES) {
        let k: [u8; 32] = edge[4..36].try_into().map_err(|_| dirty())?;
        if edge[0] == 3 && held.index.sequence(k) == Some(index) {
            if table.is_some() {
                return Err(dirty());
            }
            table = Some(read_edge(&objects, edge, wire::DIRECTORY_PAGE_MAX)?);
        }
    }
    let table = table.ok_or_else(dirty)?;
    let parent = u64_at(&table, 12)?;
    let pages = usize::from(u16_at(&table, 10)? == wire::DIRECTORY_INDEXED);
    let mut leaf = None;
    let mut tail = directory_rows(
        &table,
        &manifest,
        &objects,
        &mut leaf,
        id,
        requested.transaction,
    )?;
    let first = suffix.checked_sub(2 * pages as u64).ok_or_else(dirty)?;
    let mut name = None;
    while !tail.is_empty() {
        let (entry, rest) = directory::name(tail)?;
        if u64_at(rest, 0)? == child {
            if name.is_some() {
                return Err(dirty());
            }
            name = Some(entry);
        }
        tail = rest.get(20..).ok_or_else(dirty)?;
    }
    let request = Create {
        kind,
        parent,
        name: name.ok_or_else(dirty)?,
        mode: u32_at(&inode, 32)?,
        uid: u32_at(&inode, 36)?,
        gid: u32_at(&inode, 40)?,
        stamp: u64_at(&inode, 104)? as i64,
    };
    let graph = plan(held, reference, selected, state, &request, key, Some(first))?;
    if graph.len() != kind.object_count() + pages {
        return Err(dirty());
    }
    verify_prepared_graph(held, row, reference, &graph)?;
    prepared.seal(held, started)
}
