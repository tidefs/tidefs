// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Durable namespace moves, replacement, and live alias edits.
use super::{
    directory_edit::{self, Key},
    envelope::{self, metadata_key, u64_at},
    fold::{alloc, push, replace_edge, set64, successor, verify_prepared_graph},
    namespace::{read_edge, u32_at, CTIME_OFFSET, DIR, FILE, MTIME_OFFSET, SYMLINK},
    unlink::{self, Retirement},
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

const FIXED: usize = 6;
const CROSS_FIXED: usize = FIXED + 2;
const ROW: usize = wire::MANIFEST_ROW_BYTES;

pub(super) struct Rename<'a> {
    pub(super) parent: u64,
    pub(super) destination: u64,
    pub(super) child: u64,
    pub(super) victim: u64,
    pub(super) edit: NameEdit<'a>,
    pub(super) stamp: i64,
}

#[derive(Clone, Copy)]
pub(super) enum NameEdit<'a> {
    Move { from: &'a [u8], to: &'a [u8] },
    Swap { from: &'a [u8], to: &'a [u8] },
    Insert(&'a [u8]),
    Remove(&'a [u8]),
}

pub(super) fn valid(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != b"."
        && name != b".."
        && !name.contains(&0)
        && !name.contains(&b'/')
        && core::str::from_utf8(name).is_ok()
}

struct Targets<'a> {
    cross: bool,
    from: Option<&'a [u8]>,
    to: Option<&'a [u8]>,
    link_delta: i64,
    kind: u32,
    victim: Victim,
    exchanged_kind: Option<u32>,
    id: [u8; 16],
    generation: u64,
    tx: u64,
    keys: [Key; 7],
    victim_key: Option<Key>,
    source_table: Option<Key>,
    other_table: Option<Key>,
}

struct Rows {
    sb: KVVec<u8>,
    manifest: KVVec<u8>,
    parent: Option<(usize, KVVec<u8>)>,
    source: Option<(usize, KVVec<u8>)>,
    destination: Option<(usize, KVVec<u8>)>,
    linked_victim: Option<(usize, KVVec<u8>)>,
    directory: Option<directory_edit::Edit>,
    new_directory: Option<directory_edit::Edit>,
    moved_table: Option<(KVVec<u8>, Key)>,
    swapped_table: Option<(KVVec<u8>, Key)>,
}

#[inline(never)]
pub(super) fn plan(
    held: &VerifiedPoolRoot<'_>,
    reference: Dataset,
    selected: &wire::Commit,
    state: &envelope::Verified,
    r: &Rename<'_>,
    key: &[u8; 32],
    before: Option<u64>,
    checkpoint: Option<(&write::CheckpointFile<'_>, u64)>,
) -> Result<KVVec<NewObject>> {
    // Do not retain key-selection or graph-assembly temporaries while
    // reading indexed pages through the kernel's block I/O stack.
    let targets = targets(held, reference, selected, state, r, before, checkpoint)?;
    let mut rows = KBox::new(Rows {
        sb: alloc(&state.superblock)?,
        manifest: alloc(&state.manifest[..wire::MANIFEST_HEADER])?,
        parent: None,
        source: None,
        destination: None,
        linked_victim: None,
        directory: None,
        new_directory: None,
        moved_table: None,
        swapped_table: None,
    }, GFP_KERNEL)?;
    read_rows(held, selected, state, r, before, &targets, &mut rows)?;
    stage(held, selected, r, key, checkpoint, &targets, rows)
}

fn vacant(held: &VerifiedPoolRoot<'_>, before: Option<u64>, k: Key) -> bool {
    [k, pool_keys_wire::placement_receipt_key(k)]
        .into_iter()
        .all(|key| match before {
            Some(first) => !held.index.contains_before(key, first),
            None => !held.index.contains(key),
        })
}

#[inline(never)]
fn targets<'a>(
    held: &VerifiedPoolRoot<'_>,
    reference: Dataset,
    selected: &wire::Commit,
    state: &envelope::Verified,
    r: &Rename<'a>,
    before: Option<u64>,
    checkpoint: Option<(&write::CheckpointFile<'_>, u64)>,
) -> Result<KBox<Targets<'a>>> {
    let cross = r.parent != r.destination;
    let exchange = matches!(r.edit, NameEdit::Swap { .. });
    let (from, to, link_delta) = match r.edit {
        NameEdit::Move { from, to } | NameEdit::Swap { from, to } => (Some(from), Some(to), 0),
        NameEdit::Insert(name) => (None, Some(name), 1),
        NameEdit::Remove(name) => (Some(name), None, -1),
    };
    if from.is_some_and(|name| !valid(name)) || to.is_some_and(|name| !valid(name))
        || (!cross && from == to) || r.parent == r.child || r.destination == r.child
        || (link_delta != 0 && (cross || r.victim != 0)) || r.child == 0
    {
        return Err(code::EINVAL);
    }
    if checkpoint.is_some_and(|(file, _)| link_delta != -1 || file.inode != r.child) {
        return Err(unsupported());
    }
    if let Some(from) = from {
        if state.namespace.lookup(r.parent, from)? != r.child {
            return Err(code::ENOENT);
        }
    } else {
        state.namespace.check_directory_edge_budget()?;
    }
    if exchange && r.victim == 0 {
        return Err(code::ENOENT);
    }
    if r.victim == r.child || r.victim == r.parent || r.victim == r.destination {
        return Err(unsupported());
    }
    if let Some(to) = to {
        if state.namespace.lookup(r.destination, to)? != r.victim {
            return Err(if r.victim == 0 { code::EEXIST } else { dirty() });
        }
    }
    let kind = state.namespace.inode_kind(r.child)?;
    let (victim, exchanged_kind) = if exchange {
        let other = state.namespace.inode_kind(r.victim)?;
        if !matches!(kind, DIR | FILE | SYMLINK) || !matches!(other, DIR | FILE | SYMLINK) {
            return Err(unsupported());
        }
        if kind == DIR {
            state.namespace.check_directory_move(r.child, r.parent, r.destination)?;
        }
        if other == DIR {
            state.namespace.check_directory_move(r.victim, r.destination, r.parent)?;
        }
        (Victim::Vacant, Some(other)) // no inode is displaced by an exchange
    } else {
        let shape = victim_shape(&state.namespace, r.victim)?;
        match (kind, shape) {
            (DIR, Victim::Vacant | Victim::EmptyDirectory) if link_delta == 0 => {
                state.namespace.check_directory_move(r.child, r.parent, r.destination)?;
            }
            (FILE, Victim::Vacant | Victim::File(_)) => (),
            _ => return Err(unsupported()),
        }
        (shape, None)
    };
    let pool = pool_root_wire::Root::decode(&held.bytes).map_err(|_| dirty())?;
    let generation = write::target_generation(selected, state.namespace.max_data_version())?;
    if !state.inline
        || !pool.reclaim_cursors.is_empty()
        || pool.datasets().any(|d| d.kind == 3)
        || generation != reference.generation.checked_add(1).ok_or(code::EOVERFLOW)?
    {
        return Err(unsupported());
    }
    let id = reference.id;
    let keep_victim = exchange || victim.file_links() > 1;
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
    let vacant = |k| vacant(held, before, k);
    let mut chosen = None;
    for _ in 0..SLOTS {
        let keys = [
            metadata_key(id, &wire::inode_name(tx, r.parent)),
            metadata_key(id, &wire::inode_name(tx, r.child)),
            metadata_key(id, &wire::directory_name(tx, r.parent)),
            metadata_key(id, &wire::superblock_name(tx)),
            metadata_key(id, &wire::manifest_name(tx)),
            metadata_key(id, &wire::inode_name(tx, r.destination)),
            metadata_key(id, &wire::directory_name(tx, r.destination)),
        ];
        let victim_key = keep_victim.then(|| metadata_key(id, &wire::inode_name(tx, r.victim)));
        let source_table = (kind == DIR).then(|| metadata_key(id, &wire::directory_name(tx, r.child)));
        let other_table = (exchanged_kind == Some(DIR)).then(|| metadata_key(id, &wire::directory_name(tx, r.victim)));
        if keys[..if cross { 7 } else { 5 }].iter().copied().all(vacant)
            && victim_key.is_none_or(vacant) && source_table.is_none_or(vacant) && other_table.is_none_or(vacant)
        {
            chosen = Some((keys, victim_key, source_table, other_table));
            break;
        }
        tx = tx.checked_add(SLOTS).ok_or(code::EOVERFLOW)?;
    }
    let (keys, victim_key, source_table, other_table) = chosen.ok_or(code::ENOSPC)?;
    Ok(KBox::new(Targets {
        cross, from, to, link_delta, kind, victim, exchanged_kind, id, generation, tx,
        keys, victim_key, source_table, other_table,
    }, GFP_KERNEL)?)
}

#[inline(never)]
fn read_rows(
    held: &VerifiedPoolRoot<'_>,
    selected: &wire::Commit,
    state: &envelope::Verified,
    r: &Rename<'_>,
    before: Option<u64>,
    t: &Targets<'_>,
    out: &mut Rows,
) -> Result<()> {
    let Targets { cross, from, to, link_delta, kind, victim, exchanged_kind, id,
        generation, tx, source_table, other_table, .. } = *t;
    let dkey = &t.keys[2];
    let ndkey = &t.keys[6];
    let vacant = |k| vacant(held, before, k);
    let objects = held.objects();
    let drop_victim_table = matches!(victim, Victim::EmptyDirectory);
    let mut retirement = (victim.file_links() == 1)
        .then(|| Retirement::new(held, id, r.victim, state))
        .transpose()?;
    let mut rows = &state.manifest[wire::MANIFEST_HEADER..];
    let other_table_row = other_table.map(|_| state.namespace.directory_row(r.victim)).transpose()?;
    let source_table_row = source_table.map(|_| state.namespace.directory_row(r.child)).transpose()?;
    let mut sb_index = None;
    let mut removed = false;
    let victim_table_row = drop_victim_table.then(|| state.namespace.directory_row(r.victim)).transpose()?;
    let mut removed_table = false;
    let inode_rows = [Some(state.namespace.inode_row(r.parent)?), Some(state.namespace.inode_row(r.child)?),
        cross.then(|| state.namespace.inode_row(r.destination)).transpose()?,
        (r.victim != 0).then(|| state.namespace.inode_row(r.victim)).transpose()?];
    let directory_rows = [Some(state.namespace.directory_row(r.parent)?),
        cross.then(|| state.namespace.directory_row(r.destination)).transpose()?];
    while !rows.is_empty() {
        let i = (state.manifest.len() - wire::MANIFEST_HEADER - rows.len()) / ROW;
        let (row, rest) = rows.split_at(ROW);
        rows = rest;
        let at = out.manifest.len();
        if let Some(retirement) = retirement.as_mut() {
            if retirement.drop_edge(&objects, row, id, selected.transaction)? {
                continue;
            }
        }
        match row[0] {
            1 => sb_index = Some(at),
            2 if inode_rows.contains(&Some(i)) => {
                let bytes = read_edge(&objects, row, 128 * 1024)?;
                if bytes.starts_with(&wire::INODE_MAGIC) {
                    match u64_at(&bytes, 12)? {
                        n if n == r.parent => out.parent = Some((at, bytes)),
                        n if cross && n == r.destination => out.destination = Some((at, bytes)),
                        n if n == r.child => out.source = Some((at, bytes)),
                        n if n == r.victim => {
                            if t.victim_key.is_some() {
                                out.linked_victim = Some((at, bytes));
                            } else {
                                if removed || u32_at(&bytes, 28)? != kind {
                                    return Err(dirty());
                                }
                                removed = true;
                                continue;
                            }
                        }
                        _ => (),
                    }
                }
            }
            3 if victim_table_row == Some(i) => {
                let bytes = read_edge(&objects, row, wire::DIRECTORY_PAGE_MAX)?;
                unlink::check_empty_directory_table(&bytes, r.victim)?;
                removed_table = true;
                continue;
            }
            3 if source_table_row == Some(i) || other_table_row == Some(i) => {
                let (owner, key, slot) = if source_table_row == Some(i) {
                    (r.child, source_table, &mut out.moved_table)
                } else {
                    (r.victim, other_table, &mut out.swapped_table)
                };
                let mut bytes = read_edge(&objects, row, wire::DIRECTORY_PAGE_MAX)?;
                if u64_at(&bytes, 12)? != owner {
                    return Err(dirty());
                }
                // The inode and directory header share one metadata version.
                // Retain every child entry and every indexed page unchanged.
                set64(&mut bytes, 20, generation);
                let key = key.ok_or_else(dirty)?;
                let mut edge = *<&[u8; ROW]>::try_from(row).map_err(|_| dirty())?;
                replace_edge(&mut edge, key, &bytes);
                out.manifest.extend_from_slice(&edge, GFP_KERNEL)?;
                *slot = Some((bytes, key));
                continue;
            }
            3 if directory_rows.contains(&Some(i)) => {
                let old = read_edge(&objects, row, wire::DIRECTORY_PAGE_MAX)?;
                let owner = u64_at(&old, 12)?;
                if owner == r.parent || (cross && owner == r.destination) {
                    let prior = directory_edit::page_edges(rows);
                    let (slot, key, edit) = if owner != r.parent || link_delta > 0 {
                        let (slot, key) = if link_delta > 0 {
                            (&mut out.directory, dkey)
                        } else {
                            (&mut out.new_directory, ndkey)
                        };
                        (slot, key, directory_edit::insert(
                            &old, prior, &objects, id, selected.transaction,
                            tx, generation, to.ok_or_else(dirty)?, r.child, kind, r.victim, vacant,
                        )?)
                    } else if let Some(other_kind) = exchanged_kind.filter(|_| cross) {
                        (&mut out.directory, dkey, directory_edit::insert(
                            &old, prior, &objects, id, selected.transaction,
                            tx, generation, from.ok_or_else(dirty)?, r.victim, other_kind, r.child, vacant,
                        )?)
                    } else if cross || link_delta < 0 {
                        (&mut out.directory, dkey, directory_edit::unlink(
                            &old, prior, &objects, id, selected.transaction,
                            tx, generation, from.ok_or_else(dirty)?, r.child, vacant,
                        )?)
                    } else {
                        (&mut out.directory, dkey, directory_edit::rename(
                            &old, prior, &objects, id, selected.transaction,
                            tx, generation, from.ok_or_else(dirty)?, to.ok_or_else(dirty)?,
                            r.child, kind, r.victim, exchanged_kind, vacant,
                        )?)
                    };
                    let mut edge = *<&[u8; ROW]>::try_from(row).map_err(|_| dirty())?;
                    replace_edge(&mut edge, *key, &edit.root);
                    out.manifest.extend_from_slice(&edge, GFP_KERNEL)?;
                    out.manifest.extend_from_slice(&edit.edges, GFP_KERNEL)?;
                    rows = &rows[prior.len()..];
                    if slot.replace(edit).is_some() {
                        return Err(dirty());
                    }
                    continue;
                }
            }
            6 => return Err(unsupported()),
            _ => (),
        }
        out.manifest.extend_from_slice(row, GFP_KERNEL)?;
    }
    if removed != victim.retired() || removed_table != drop_victim_table {
        return Err(unsupported()); // a packed victim is outside this lane
    }
    if let Some(retirement) = retirement {
        retirement.remove_inode(&mut out.sb, selected.inode_count)?;
    } else if drop_victim_table {
        unlink::clear_inode(&mut out.sb, r.victim, selected.inode_count, 0)?;
    }
    set64(&mut out.sb, 20, generation);
    let at = sb_index.ok_or_else(dirty)?;
    replace_edge(&mut out.manifest[at..at + ROW], t.keys[3], &out.sb);
    Ok(())
}

#[inline(never)]
fn stage(
    held: &VerifiedPoolRoot<'_>,
    selected: &wire::Commit,
    r: &Rename<'_>,
    key: &[u8; 32],
    checkpoint: Option<(&write::CheckpointFile<'_>, u64)>,
    t: &Targets<'_>,
    out: KBox<Rows>,
) -> Result<KVVec<NewObject>> {
    let Targets { cross, link_delta, kind, victim, exchanged_kind, id, generation, tx,
        keys: [pkey, ikey, dkey, skey, mkey, npkey, ndkey], victim_key, source_table,
        other_table, .. } = *t;
    let exchange = exchanged_kind.is_some();
    let victim_links = victim.file_links();
    let drop_victim_table = matches!(victim, Victim::EmptyDirectory);
    let Rows { sb, mut manifest, parent, source, mut destination, linked_victim,
        directory, new_directory, moved_table, swapped_table } = KBox::into_inner(out);
    let objects = held.objects();
    let (parent_idx, mut parent) = parent.ok_or_else(unsupported)?;
    let (source_idx, mut source) = source.ok_or_else(unsupported)?;
    let links = u32_at(&source, 44)?;
    if u32_at(&parent, 28)? != DIR || u32_at(&source, 28)? != kind || links == 0
        || source_table.is_some() != moved_table.is_some()
        || other_table.is_some() != swapped_table.is_some()
    {
        return Err(unsupported());
    }
    if link_delta != 0 {
        let count = if link_delta > 0 {
            links.checked_add(1).ok_or(code::EMLINK)?
        } else {
            links.checked_sub(1).filter(|&n| n > 0).ok_or_else(unsupported)?
        };
        source[44..48].copy_from_slice(&count.to_le_bytes());
    }
    if let Some((file, _)) = checkpoint {
        // Install the data version and mtime before calculating unlink ctime.
        super::fold::set_file_version(&mut source, file, generation)?;
    }
    let mut changed = r.stamp
        .max((u64_at(&parent, MTIME_OFFSET)? as i64).saturating_add(1))
        .max((u64_at(&parent, CTIME_OFFSET)? as i64).saturating_add(1))
        .max((u64_at(&source, CTIME_OFFSET)? as i64).saturating_add(1));
    if cross {
        let (_, target) = destination.as_ref().ok_or_else(unsupported)?;
        if u32_at(target, 28)? != DIR {
            return Err(unsupported());
        }
        changed = changed
            .max((u64_at(target, MTIME_OFFSET)? as i64).saturating_add(1))
            .max((u64_at(target, CTIME_OFFSET)? as i64).saturating_add(1));
    }
    let linked_victim = if let Some(key) = victim_key {
        let (at, mut bytes) = linked_victim.ok_or_else(unsupported)?;
        let links = u32_at(&bytes, 44)?;
        if links == 0 || u32_at(&bytes, 28)? != exchanged_kind.unwrap_or(FILE) {
            return Err(dirty());
        }
        if !exchange {
            if links != victim_links {
                return Err(dirty());
            }
            bytes[44..48].copy_from_slice(&(victim_links - 1).to_le_bytes());
        }
        changed = changed.max((u64_at(&bytes, CTIME_OFFSET)? as i64).saturating_add(1));
        Some((at, bytes, key))
    } else {
        None
    };
    let changed = changed as u64;
    let mut update = |at, bytes: &mut [u8], k, delta| -> Result<()> {
        let rev = u64_at(bytes, 136)?.checked_add(1).ok_or(code::EOVERFLOW)?;
        set64(bytes, 68, generation);
        set64(bytes, 136, rev);
        set64(bytes, CTIME_OFFSET, changed);
        if let Some(delta) = delta {
            set64(bytes, 60, generation);
            set64(bytes, MTIME_OFFSET, changed);
            let count = u64_at(bytes, 52)?.checked_add_signed(delta).ok_or_else(dirty)?;
            set64(bytes, 52, count);
        }
        replace_edge(&mut manifest[at..at + ROW], k, bytes);
        Ok(())
    };
    if let Some(other_kind) = exchanged_kind {
        if let Some((_, target)) = destination.as_mut() {
            let delta = i32::from(other_kind == DIR) - i32::from(kind == DIR);
            let adjust = |bytes: &mut [u8], delta| -> Result<()> {
                let links = u32_at(bytes, 44)?.checked_add_signed(delta)
                    .filter(|&n| n >= 2).ok_or(code::EMLINK)?;
                bytes[44..48].copy_from_slice(&links.to_le_bytes());
                Ok(())
            };
            adjust(&mut parent, delta)?;
            adjust(target, -delta)?;
        }
    } else if kind == DIR {
        if cross || drop_victim_table {
            let left = u32_at(&parent, 44)?.checked_sub(1).filter(|&n| n >= 2).ok_or_else(dirty)?;
            parent[44..48].copy_from_slice(&left.to_le_bytes());
        }
        // A receiving parent gains a directory only when its name was vacant.
        if let Some((_, target)) = destination.as_mut().filter(|_| !drop_victim_table) {
            let right = u32_at(target, 44)?.checked_add(1).ok_or(code::EMLINK)?;
            target[44..48].copy_from_slice(&right.to_le_bytes());
        }
    }
    let entries = if exchange { 0 } else if cross || r.victim != 0 { -1 } else { link_delta };
    update(parent_idx, &mut parent, pkey, Some(entries))?;
    update(source_idx, &mut source, ikey, None)?;
    if let Some((at, target)) = destination.as_mut() {
        update(*at, target, npkey, Some(i64::from(!exchange && r.victim == 0)))?;
    }
    let linked_victim = linked_victim.map(|(at, mut bytes, key)| {
        update(at, &mut bytes, key, None)?;
        Ok::<_, Error>((bytes, key))
    }).transpose()?;
    let edit = directory.ok_or_else(dirty)?;
    if manifest.len() > wire::MANIFEST_INLINE_BYTES {
        return Err(unsupported());
    }
    let count = ((manifest.len() - wire::MANIFEST_HEADER) / ROW) as u64;
    for (at, v) in [(12, tx), (20, generation), (28, count)] {
        set64(&mut manifest, at, v);
    }
    let content = checkpoint.map(|(file, birth)| {
        super::fold::content_edit(&objects, selected, id, &sb, &mut manifest, file, tx, generation, birth)
    }).transpose()?;
    let coverage = checkpoint.map_or([0; 32], |(file, _)| file.intent_coverage);
    let signed = successor(tx, generation, &sb, &manifest, coverage, key)?;
    let root_key = signed_root_key(id, generation, &signed);
    let mut graph = if let Some(content) = content {
        let mut graph = KVVec::new();
        for object in content { graph.push(object, GFP_KERNEL)?; }
        for page in edit.pages { graph.push(page, GFP_KERNEL)?; }
        graph
    } else {
        edit.pages
    };
    let new_root = if cross {
        let new_edit = new_directory.ok_or_else(dirty)?;
        for page in new_edit.pages {
            graph.push(page, GFP_KERNEL)?;
        }
        Some(new_edit.root)
    } else {
        None
    };
    // Keep the existing parent/source/table suffix so recovery can locate
    // the move before it knows whether the victim is still linked.
    if let Some((bytes, key)) = moved_table {
        push(&mut graph, bytes, key)?;
    }
    if let Some((bytes, key)) = swapped_table {
        push(&mut graph, bytes, key)?;
    }
    if exchange {
        // Both parents, then two consecutive moved inode records. The typed
        // suffix identifies an exchange without introducing an on-disk tag.
        push(&mut graph, parent, pkey)?;
        push(&mut graph, edit.root, dkey)?;
        if let Some((_, target)) = destination {
            push(&mut graph, target, npkey)?;
            push(&mut graph, new_root.ok_or_else(dirty)?, ndkey)?;
        }
        let (bytes, key) = linked_victim.ok_or_else(dirty)?;
        push(&mut graph, source, ikey)?;
        push(&mut graph, bytes, key)?;
    } else {
        if let Some((bytes, key)) = linked_victim {
            push(&mut graph, bytes, key)?;
        }
        for (bytes, k) in [(parent, pkey), (source, ikey), (edit.root, dkey)] {
            push(&mut graph, bytes, k)?;
        }
        if let Some((_, target)) = destination {
            push(&mut graph, target, npkey)?;
            push(&mut graph, new_root.ok_or_else(dirty)?, ndkey)?;
        }
    }
    for (bytes, k) in [(sb, skey), (manifest, mkey), (signed, root_key)] {
        push(&mut graph, bytes, k)?;
    }
    Ok(graph)
}

// The hasher's temporary state must not share the directory planning frame.
#[inline(never)]
fn signed_root_key(id: [u8; 16], generation: u64, signed: &[u8]) -> Key {
    let digest = *blake3::hash(signed).as_bytes();
    volume_keys_wire::semantic(&id, 1, generation, &digest, name_key)
}

#[derive(Clone, Copy)]
enum Victim {
    Vacant,
    File(u32),
    EmptyDirectory,
}

impl Victim {
    fn file_links(self) -> u32 {
        match self { Self::File(links) => links, _ => 0 }
    }

    fn retired(self) -> bool {
        matches!(self, Self::File(1) | Self::EmptyDirectory)
    }
}

fn victim_shape(namespace: &super::namespace::Namespace, victim: u64) -> Result<Victim> {
    if victim == 0 {
        return Ok(Victim::Vacant);
    }
    match namespace.inode_kind(victim)? {
        DIR => {
            namespace.remove_empty_dir(victim)?;
            Ok(Victim::EmptyDirectory)
        }
        FILE => match namespace.attr(victim)?.links() {
            0 => Err(dirty()),
            links => Ok(Victim::File(links)),
        },
        _ => Err(unsupported()),
    }
}

// The predecessor decides if the victim is retired. Only a surviving regular
// file adds a victim inode to the prepared prefix. Replanning checks the
// complete successor, including removal of an empty directory's table.
fn recover_victim(
    held: &VerifiedPoolRoot<'_>,
    id: [u8; 16],
    old: &wire::Commit,
    new: &wire::Commit,
    state: &envelope::Verified,
    victim: u64,
) -> Result<usize> {
    let shape = victim_shape(&state.namespace, victim)?;
    let count = old.inode_count.checked_sub(u64::from(shape.retired())).ok_or_else(dirty)?;
    if new.inode_count != count
        || (shape.retired()
            && unlink::cleared_inode(held, id, new.transaction, &state.superblock)? != victim)
    {
        return Err(dirty());
    }
    Ok(usize::from(shape.file_links() > 1))
}

// Compare bindings, not inodes: a parent can contain several names for
// the same child. For a same-parent move, skip the identified new name.
#[inline(never)]
fn removed_binding<'a>(
    held: &VerifiedPoolRoot<'_>,
    namespace: &'a super::namespace::Namespace,
    id: [u8; 16],
    tx: u64,
    table: &[u8],
    edges: &[u8],
    child: u64,
    added: Option<&[u8]>,
) -> Result<(&'a [u8], usize)> {
    let parent = u64_at(table, 12)?;
    let mut aliases = KVVec::new();
    for i in 0.. {
        let Some((target, _, entry)) = namespace.dirent(parent, i)? else { break };
        if target == child {
            aliases.push((entry, false), GFP_KERNEL)?;
        }
    }
    directory_edit::prepared_removal(table, edges, &held.objects(), id, tx, child, added, &mut aliases)
}

// The two inode records immediately before the common commit tail are
// distinct from the ordinary move and growth suffixes. The receipt sequence
// only identifies the request; it does not authorize either binding.
#[inline(never)]
fn recover_exchange(
    held: &VerifiedPoolRoot<'_>, row: usize, reference: Dataset, old: &wire::Commit,
    new: &wire::Commit, state: &envelope::Verified, key: &[u8; 32],
    started: &mut bool, rows: &[u8],
) -> Result<bool> {
    const SAME: usize = FIXED + 1;
    const CROSS: usize = CROSS_FIXED + 1;
    let prepared = held.prepared.as_ref().ok_or_else(dirty)?;
    let Some(suffix) = prepared.sequence.checked_sub(2 * CROSS as u64) else {
        return Ok(false);
    };
    let mut slots = [None; 6];
    for (i, edge) in rows.chunks_exact(ROW).enumerate() {
        let k: Key = edge[4..36].try_into().map_err(|_| dirty())?;
        let Some(delta) = held.index.sequence(k).and_then(|n| n.checked_sub(suffix)) else {
            continue;
        };
        if matches!((delta, edge[0]), (0 | 4 | 8 | 10, 2) | (2 | 6, 3)) {
            if slots[(delta / 2) as usize].replace((edge, (i + 1) * ROW, k)).is_some() {
                return Err(dirty());
            }
        }
    }
    let [left, ltable, Some((_, _, right_key)), Some(right_table),
        Some((source, _, source_key)), Some((other, _, other_key))] = slots else {
        return Ok(false);
    };
    let id = reference.id;
    let objects = held.objects();
    let source = read_edge(&objects, source, 144)?;
    let other = read_edge(&objects, other, 144)?;
    let child = u64_at(&source, 12)?;
    let victim = u64_at(&other, 12)?;
    let stamp = u64_at(&source, CTIME_OFFSET)?;
    if child == victim || stamp != u64_at(&other, CTIME_OFFSET)?
        || new.inode_count != old.inode_count || new.next_inode != old.next_inode
        || source_key != metadata_key(id, &wire::inode_name(new.transaction, child))
        || other_key != metadata_key(id, &wire::inode_name(new.transaction, victim))
    {
        return Err(dirty());
    }
    let cross = left.is_some();
    let (a_edge, a_at, a_key) = if let Some((_, _, left_key)) = left {
        let table = ltable.ok_or_else(dirty)?;
        (table.0, table.1, left_key)
    } else {
        (right_table.0, right_table.1, right_key)
    };
    let a = read_edge(&objects, a_edge, wire::DIRECTORY_PAGE_MAX)?;
    let parent = u64_at(&a, 12)?;
    let b;
    let (target, b_at, destination) = if cross {
        b = read_edge(&objects, right_table.0, wire::DIRECTORY_PAGE_MAX)?;
        let destination = u64_at(&b, 12)?;
        if parent == destination {
            return Err(dirty());
        }
        (b.as_slice(), right_table.1, destination)
    } else {
        (a.as_slice(), a_at, parent)
    };
    if a_key != metadata_key(id, &wire::inode_name(new.transaction, parent))
        || right_key != metadata_key(id, &wire::inode_name(new.transaction, destination))
    {
        return Err(dirty());
    }
    let (from, a_pages) = directory_edit::prepared_entry(
        &a, directory_edit::page_edges(&rows[a_at..]), &objects, id, new.transaction,
        victim, Some(new.generation),
    )?;
    let (to, b_pages) = directory_edit::prepared_entry(
        target, directory_edit::page_edges(&rows[b_at..]), &objects, id, new.transaction,
        child, Some(new.generation),
    )?;
    let mut count = if cross { CROSS + a_pages + b_pages } else { SAME + a_pages };
    count += usize::from(state.namespace.inode_kind(child)? == DIR)
        + usize::from(state.namespace.inode_kind(victim)? == DIR);
    let first = prepared.sequence.checked_sub(2 * count as u64).ok_or_else(dirty)?;
    let request = Rename {
        parent, destination, child, victim, edit: NameEdit::Swap { from: &from, to: &to },
        stamp: stamp as i64,
    };
    let graph = plan(held, reference, old, state, &request, key, Some(first), None)?;
    if graph.len() != count {
        return Err(dirty());
    }
    verify_prepared_graph(held, row, reference, &graph)?;
    prepared.seal(held, started)?;
    Ok(true)
}

// The five consecutive typed records identify the cross-parent request,
// not its authority. An exact replan and receipt check still precede seal.
#[inline(never)]
fn recover_cross(
    held: &VerifiedPoolRoot<'_>,
    row: usize,
    reference: Dataset,
    old: &wire::Commit,
    new: &wire::Commit,
    state: &envelope::Verified,
    key: &[u8; 32],
    started: &mut bool,
    rows: &[u8],
) -> Result<bool> {
    let prepared = held.prepared.as_ref().ok_or_else(dirty)?;
    let Some(suffix) = prepared.sequence.checked_sub(2 * CROSS_FIXED as u64) else {
        return Ok(false);
    };
    let id = reference.id;
    let objects = held.objects();
    let mut slots = [None; 5];
    for (i, edge) in rows.chunks_exact(ROW).enumerate() {
        let k: Key = edge[4..36].try_into().map_err(|_| dirty())?;
        let Some(delta) = held.index.sequence(k).and_then(|n| n.checked_sub(suffix)) else {
            continue;
        };
        if matches!((delta, edge[0]), (0 | 2 | 6, 2) | (4 | 8, 3)) {
            slots[(delta / 2) as usize] = Some((edge, (i + 1) * ROW, k));
        }
    }
    let [Some((_, _, parent_key)), Some((child_edge, _, _)), Some((a_edge, a_at, _)),
         Some((_, _, destination_key)), Some((b_edge, b_at, _))] = slots else {
        return Ok(false);
    };
    let a = read_edge(&objects, a_edge, wire::DIRECTORY_PAGE_MAX)?;
    let b = read_edge(&objects, b_edge, wire::DIRECTORY_PAGE_MAX)?;
    let parent = u64_at(&a, 12)?;
    let destination = u64_at(&b, 12)?;
    if parent == destination
        || parent_key != metadata_key(id, &wire::inode_name(new.transaction, parent))
        || destination_key != metadata_key(id, &wire::inode_name(new.transaction, destination))
    {
        return Err(dirty());
    }
    let source = read_edge(&objects, child_edge, 144)?;
    let child = u64_at(&source, 12)?;
    let (to, b_pages) = directory_edit::prepared_entry(
        &b, directory_edit::page_edges(&rows[b_at..]), &objects, id, new.transaction,
        child, Some(new.generation),
    )?;
    let victim = state.namespace.lookup(destination, &to)?;
    let retained = recover_victim(held, id, old, new, state, victim)?;
    let (from, a_pages) = removed_binding(
        held, &state.namespace, id, new.transaction, &a,
        directory_edit::page_edges(&rows[a_at..]), child, None,
    )?;
    let table = usize::from(state.namespace.inode_kind(child)? == DIR);
    let prefix = a_pages + b_pages + retained + table;
    let first = suffix.checked_sub(2 * prefix as u64).ok_or_else(dirty)?;
    let r = Rename {
        parent,
        destination,
        child,
        victim,
        edit: NameEdit::Move { from, to: &to },
        stamp: u64_at(&source, CTIME_OFFSET)? as i64,
    };
    let graph = plan(held, reference, old, state, &r, key, Some(first), None)?;
    if graph.len() != CROSS_FIXED + prefix {
        return Err(dirty());
    }
    verify_prepared_graph(held, row, reference, &graph)?;
    prepared.seal(held, started)?;
    Ok(true)
}

// Two new inode rows and a parent table distinguish rename from growth and
// unlink. The distinctive suffix only classifies the witness;
// it cannot authorize its publication without the exact old-state plan.
#[inline(never)]
pub(super) fn recover(
    held: &VerifiedPoolRoot<'_>,
    row: usize,
    reference: Dataset,
    old: &wire::Commit,
    new: &wire::Commit,
    state: &envelope::Verified,
    key: &[u8; 32],
    started: &mut bool,
    checkpoint: Option<&write::CheckpointFile<'_>>,
) -> Result<bool> {
    let prepared = held.prepared.as_ref().ok_or_else(dirty)?;
    let Some(suffix) = prepared.sequence.checked_sub(2 * FIXED as u64) else {
        return Ok(false);
    };
    let id = reference.id;
    let objects = held.objects();
    let manifest = objects.read_receipted(
        metadata_key(id, &wire::manifest_name(new.transaction)),
        wire::MANIFEST_INLINE_BYTES,
    )?;
    let rows = manifest.get(wire::MANIFEST_HEADER..).ok_or_else(dirty)?;
    if rows.len() % ROW != 0 {
        return Err(dirty());
    }
    if checkpoint.is_none() {
        if recover_exchange(held, row, reference, old, new, state, key, started, rows)?
            || recover_cross(held, row, reference, old, new, state, key, started, rows)?
        {
            return Ok(true);
        }
    }
    let mut table = None;
    let mut child = None;
    let mut parent_key = None;
    for (i, edge) in rows.chunks_exact(ROW).enumerate() {
        let k: Key = edge[4..36].try_into().map_err(|_| dirty())?;
        match (edge[0], held.index.sequence(k)) {
            (2, Some(seq)) if seq == suffix => parent_key = Some(k),
            (3, Some(seq)) if seq == suffix + 4 => {
                table = Some((
                    read_edge(&objects, edge, wire::DIRECTORY_PAGE_MAX)?,
                    (i + 1) * ROW,
                ));
            }
            (2, Some(seq)) if seq == suffix + 2 => child = Some(edge),
            _ => (),
        }
    }
    let Some((table, at)) = table else {
        return Ok(false);
    };
    let source = read_edge(&objects, child.ok_or_else(dirty)?, 144)?;
    let child = u64_at(&source, 12)?;
    let parent = u64_at(&table, 12)?;
    if parent_key != Some(metadata_key(id, &wire::inode_name(new.transaction, parent))) {
        return Ok(false);
    }
    let old_links = state.namespace.attr(child)?.links();
    let new_links = u32_at(&source, 44)?;
    let inserted = old_links.checked_add(1) == Some(new_links);
    let removed = new_links > 0 && new_links.checked_add(1) == Some(old_links);
    if checkpoint.is_some_and(|file| !removed || child != file.inode) {
        return Err(dirty());
    }
    let edges = directory_edit::page_edges(&rows[at..]);
    let to;
    let (edit, victim, prefix) = if removed {
        if new.inode_count != old.inode_count {
            return Err(dirty());
        }
        let (from, pages) = removed_binding(
            held, &state.namespace, id, new.transaction, &table, edges, child, None,
        )?;
        (NameEdit::Remove(from), 0, pages)
    } else {
        if !inserted && new_links != old_links {
            return Err(dirty());
        }
        let (name, pages) = directory_edit::prepared_entry(
            &table, edges, &objects, id, new.transaction, child, Some(new.generation),
        )?;
        to = name;
        let victim = state.namespace.lookup(parent, &to)?;
        if inserted && victim != 0 {
            return Err(dirty());
        }
        let retained = recover_victim(held, id, old, new, state, victim)?;
        let edit = if inserted {
            NameEdit::Insert(&to)
        } else {
            let (from, source_pages) = removed_binding(
                held, &state.namespace, id, new.transaction, &table, edges, child, Some(&to),
            )?;
            if source_pages != pages {
                return Err(dirty());
            }
            NameEdit::Move { from, to: &to }
        };
        (edit, victim, pages + retained)
    };
    let child_table = usize::from(state.namespace.inode_kind(child)? == DIR);
    let prefix = prefix + child_table + if checkpoint.is_some() { 3 } else { 0 };
    let first = suffix.checked_sub(2 * prefix as u64).ok_or_else(dirty)?;
    let checkpoint = checkpoint.map(|file| {
        let birth = prepared.placement.checked_sub((FIXED + prefix) as u64)
            .filter(|&n| n != 0).ok_or_else(dirty)?;
        Ok::<_, Error>((file, birth))
    }).transpose()?;
    let r = Rename {
        parent,
        destination: parent,
        child,
        victim,
        edit,
        stamp: u64_at(&source, CTIME_OFFSET)? as i64,
    };
    let graph = plan(held, reference, old, state, &r, key, Some(first), checkpoint)?;
    if graph.len() != FIXED + prefix {
        return Err(dirty());
    }
    verify_prepared_graph(held, row, reference, &graph)?;
    prepared.seal(held, started)?;
    Ok(true)
}
