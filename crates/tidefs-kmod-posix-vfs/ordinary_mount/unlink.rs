// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Remove the final link and its exclusive content edges in one publication.
use super::{
    directory_edit::{self, Key},
    envelope::{self, metadata_key, u64_at},
    fold::{alloc, extent_key, push, replace_edge, set64, successor, verify_prepared_graph},
    growth_map::Map,
    namespace::{read_edge, u32_at, CTIME_OFFSET, MTIME_OFFSET, SYMLINK},
    rename, wire, write,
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
use kernel::{
    error::code,
    prelude::*,
    rbtree::{RBTree, RBTreeNode},
};

const FIXED: usize = 5;
const ROW: usize = wire::MANIFEST_ROW_BYTES;

pub(super) struct Unlink<'a> {
    pub(super) parent: u64,
    pub(super) child: u64,
    pub(super) directory: bool,
    pub(super) name: &'a [u8],
    pub(super) stamp: i64,
}

fn dropped_content(
    held: &VerifiedPoolRoot<'_>,
    id: [u8; 16],
    inode: u64,
    version: u64,
    size: u64,
    manifest: &[u8],
) -> Result<RBTree<Key, u16>> {
    let mut keys = RBTree::new();
    let key = metadata_key(id, &wire::content_name(inode, version));
    let selected = manifest[wire::MANIFEST_HEADER..]
        .chunks_exact(ROW)
        .find(|row| row[0] == 4 && row[4..36] == key);
    let Some(row) = selected else {
        return if size == 0 { Ok(keys) } else { Err(dirty()) };
    };
    let layout = read_edge(&held.objects(), row, 1024 * 1024)?;
    if u64_at(&layout, 12)? != inode
        || u64_at(&layout, 20)? != version
        || u64_at(&layout, 28)? != size
    {
        return Err(dirty());
    }
    keys.insert(RBTreeNode::new(key, 4, GFP_KERNEL)?);
    if !layout.starts_with(&wire::CONTENT_MAGIC) {
        // Namespace admission already verified this layout and every selected
        // chunk. Exclude exactly the non-hole versioned keys it names.
        for row in layout.get(52..).ok_or_else(dirty)?.chunks_exact(40) {
            let index = u64_at(row, 0)?;
            let version = u64_at(row, 8)?;
            if version != 0 {
                let k = metadata_key(id, &wire::chunk_name(inode, version, index));
                keys.insert(RBTreeNode::new(k, 5, GFP_KERNEL)?);
            }
        }
    }
    Ok(keys)
}

// A last-link retirement removes only the admitted file's owned edges.
// Publication never retires the underlying raw records here.
pub(super) struct Retirement<'a> {
    inode: u64,
    file: Option<&'a super::content::File>,
    size: u64,
    keys: RBTree<Key, u16>,
    dropped: usize,
    has_map: bool,
    accounted: u64,
}

enum RetiredEdge {
    Keep,
    Drop,
    Replace(KVVec<u8>),
}

impl<'a> Retirement<'a> {
    #[inline(never)]
    pub(super) fn new(
        held: &VerifiedPoolRoot<'_>,
        id: [u8; 16],
        inode: u64,
        state: &'a envelope::Verified,
    ) -> Result<Self> {
        let (attr, version, file) = state.namespace.unlink_base(inode)?;
        Ok(Self {
            inode,
            file: Some(file),
            size: attr.size(),
            keys: dropped_content(held, id, inode, version, attr.size(), &state.manifest)?,
            dropped: 0,
            has_map: false,
            accounted: 0,
        })
    }

    fn symlink(
        held: &VerifiedPoolRoot<'_>, id: [u8; 16], inode: u64, state: &'a envelope::Verified,
    ) -> Result<Self> {
        let (attr, version, _) = state.namespace.unlink_symlink_base(inode)?;
        let size = attr.size();
        Ok(Self {
            inode,
            file: None,
            size,
            keys: dropped_content(held, id, inode, version, size, &state.manifest)?,
            dropped: 0,
            has_map: false,
            accounted: size,
        })
    }

    #[inline(never)]
    pub(super) fn drop_edge(
        &mut self,
        objects: &crate::ordinary::object::Objects<'_>,
        edge: &[u8],
        id: [u8; 16],
        tx: u64,
    ) -> Result<bool> {
        match self.edit_edge(objects, edge, id, tx, false)? {
            RetiredEdge::Keep => Ok(false),
            RetiredEdge::Drop => Ok(true),
            RetiredEdge::Replace(_) => Err(unsupported()),
        }
    }

    #[inline(never)]
    fn edit_edge(
        &mut self,
        objects: &crate::ordinary::object::Objects<'_>,
        edge: &[u8],
        id: [u8; 16],
        tx: u64,
        allow_grouped: bool,
    ) -> Result<RetiredEdge> {
        let key: Key = edge[4..36].try_into().map_err(|_| dirty())?;
        if matches!(edge[0], 4 | 5) && self.keys.get(&key) == Some(&u16::from(edge[0])) {
            self.dropped += 1;
            return Ok(RetiredEdge::Drop);
        }
        if edge[0] != 7 {
            return Ok(RetiredEdge::Keep);
        }
        let bytes = read_edge(objects, edge, super::growth_map::MAX_BYTES)?;
        use crate::extent_map_group_wire as group;
        if bytes.starts_with(group::MAGIC) {
            if key != extent_key(id, &bytes) {
                return Err(dirty());
            }
            let mut found = false;
            group::visit(&bytes, dirty, |member| {
                if member.birth > tx {
                    return Err(dirty());
                }
                if member.inode == self.inode {
                    if !allow_grouped {
                        return Err(unsupported());
                    }
                    self.account_map(Map::read(member.bytes, tx)?)?;
                    found = true;
                }
                Ok(())
            })?;
            if !found {
                return Ok(RetiredEdge::Keep);
            }
            let after = match group::removal(&bytes, self.inode).ok_or_else(dirty)? {
                group::Removal::Standalone(body) => alloc(body)?,
                group::Removal::Group { count, prefix, suffix } => {
                    let mut page = alloc(group::MAGIC)?;
                    for part in [&count[..], prefix, suffix] {
                        page.extend_from_slice(part, GFP_KERNEL)?;
                    }
                    page
                }
            };
            return Ok(RetiredEdge::Replace(after));
        }
        if u64_at(&bytes, 8)? != self.inode {
            return Ok(RetiredEdge::Keep);
        }
        if key != extent_key(id, &bytes) {
            return Err(unsupported());
        }
        self.account_map(Map::read(&bytes, tx)?)?;
        Ok(RetiredEdge::Drop)
    }

    fn account_map(&mut self, map: Map<'_>) -> Result<()> {
        // The admitted dense symlink already accounts for exactly its target
        // length and has no separate extent ownership map. Refuse an
        // unexpected map rather than either retaining it or debiting twice.
        let file = self.file.ok_or_else(unsupported)?;
        if self.has_map || map.count != file.len() {
            return Err(unsupported());
        }
        for (n, extent) in file.iter().enumerate() {
            let entry = map.entry(n);
            let payload = extent.resident()?;
            let len = payload.len() as u64;
            if u64_at(entry, 0)? != extent.start
                || u64_at(entry, 8)? != len
                || entry[26..58] != *blake3::hash(payload).as_bytes()
            {
                return Err(unsupported());
            }
            self.accounted = self.accounted.checked_add(len).ok_or(code::EOVERFLOW)?;
        }
        self.has_map = true;
        Ok(())
    }

    pub(super) fn remove_inode(self, sb: &mut [u8], count: u64) -> Result<()> {
        if self.keys.iter().count() != self.dropped
            || (self.file.is_some() && !self.has_map && self.size != 0)
        {
            return Err(unsupported());
        }
        clear_inode(sb, self.inode, count, self.accounted)
    }
}

/// Reuse must refer to the current exact pair, and both records must
/// predate the selected source page. A late claim cannot lend authority.
fn stage_replacement(
    held: &VerifiedPoolRoot<'_>, source: Key, key: Key, bytes: &[u8], before: Option<u64>,
) -> Result<bool> {
    use crate::extent_map_group_wire::{placement, Placement};
    let keys = [key, pool_keys_wire::placement_receipt_key(key)];
    let occupied = keys.map(|key| match before {
        Some(first) => held.index.contains_before(key, first),
        None => held.index.contains(key),
    });
    let records = || keys.map(|key| held.index.sequence(key));
    let prior_page = || held.index.sequence(pool_keys_wire::placement_receipt_key(source));
    let decision = if occupied == [false, false] {
        placement(occupied, [None; 2], None, before)
    } else {
        placement(occupied, records(), prior_page(), before)
    };
    match decision.ok_or_else(dirty)? {
        Placement::Stage => Ok(true),
        Placement::CheckExisting => {
            let prior = held.objects().read_receipted(key, bytes.len())?;
            if prior.as_slice() != bytes {
                return Err(dirty());
            }
            Ok(false)
        }
    }
}

fn clear_inode(sb: &mut [u8], inode: u64, count: u64, accounted: u64) -> Result<()> {
    let tail = sb.len().checked_sub(76).ok_or_else(dirty)?;
    if sb[tail + 28..tail + 60] != [0; 32] || sb[tail + 68..] != [0; 8] {
        return Err(unsupported());
    }
    let bit = inode.checked_sub(1).ok_or_else(dirty)?;
    let byte = sb[44..tail].get_mut((bit / 8) as usize).ok_or_else(dirty)?;
    *byte &= !(1 << (bit % 8));
    for at in [tail + 12, tail + 20] {
        let used = u64_at(sb, at)?
            .checked_sub(accounted)
            .ok_or_else(unsupported)?;
        set64(sb, at, used);
    }
    set64(sb, 28, count.checked_sub(1).ok_or_else(dirty)?);
    Ok(())
}

#[inline(never)]
pub(super) fn plan(
    held: &VerifiedPoolRoot<'_>,
    reference: Dataset,
    selected: &wire::Commit,
    state: &envelope::Verified,
    r: &Unlink<'_>,
    secret: &[u8; 32],
    before: Option<u64>,
) -> Result<KVVec<NewObject>> {
    if !rename::valid(r.name) || r.child <= 1 || r.parent == r.child {
        return Err(code::EINVAL);
    }
    if state.namespace.lookup(r.parent, r.name)? != r.child {
        return Err(code::ENOENT);
    }
    let child_kind = state.namespace.inode_kind(r.child)?;
    let mut retirement = if r.directory {
        state.namespace.remove_empty_dir(r.child)?;
        None
    } else if child_kind == SYMLINK {
        Some(Retirement::symlink(held, reference.id, r.child, state)?)
    } else {
        Some(Retirement::new(held, reference.id, r.child, state)?)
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
    let mut chosen = None;
    for _ in 0..SLOTS {
        let keys = [
            metadata_key(id, &wire::inode_name(tx, r.parent)),
            metadata_key(id, &wire::directory_name(tx, r.parent)),
            metadata_key(id, &wire::superblock_name(tx)),
            metadata_key(id, &wire::manifest_name(tx)),
        ];
        if keys.iter().copied().all(vacant) {
            chosen = Some(keys);
            break;
        }
        tx = tx.checked_add(SLOTS).ok_or(code::EOVERFLOW)?;
    }
    let [pkey, dkey, skey, mkey] = chosen.ok_or(code::ENOSPC)?;
    let objects = held.objects();
    let mut removed = false;
    let mut child_table = false;
    let mut parent = None;
    let mut directory = None;
    let mut sb_index = None;
    let mut replacement = None;
    let mut manifest = alloc(&state.manifest[..wire::MANIFEST_HEADER])?;
    let mut rows = &state.manifest[wire::MANIFEST_HEADER..];
    let inode_rows = [state.namespace.inode_row(r.child)?, state.namespace.inode_row(r.parent)?];
    let directory_rows = [Some(state.namespace.directory_row(r.parent)?),
        r.directory.then(|| state.namespace.directory_row(r.child)).transpose()?];
    while !rows.is_empty() {
        let i = (state.manifest.len() - wire::MANIFEST_HEADER - rows.len()) / ROW;
        let (row, rest) = rows.split_at(ROW);
        rows = rest;
        if let Some(retirement) = retirement.as_mut() {
            match retirement.edit_edge(&objects, row, id, selected.transaction, true)? {
                RetiredEdge::Keep => (),
                RetiredEdge::Drop => continue,
                RetiredEdge::Replace(bytes) => {
                    let source = row[4..36].try_into().map_err(|_| dirty())?;
                    let key = extent_key(id, &bytes);
                    let mut edge = *<&[u8; ROW]>::try_from(row).map_err(|_| dirty())?;
                    replace_edge(&mut edge, key, &bytes);
                    manifest.extend_from_slice(&edge, GFP_KERNEL)?;
                    if stage_replacement(held, source, key, &bytes, before)? {
                        replacement = Some((key, bytes));
                    }
                    continue;
                }
            }
        }
        match row[0] {
            1 => {
                sb_index = Some(manifest.len());
            }
            2 if inode_rows.contains(&i) => {
                let mut bytes = read_edge(&objects, row, 128 * 1024)?;
                if bytes.starts_with(&wire::INODE_MAGIC) {
                    let n = u64_at(&bytes, 12)?;
                    if n == r.child {
                        if removed || u32_at(&bytes, 28)? != child_kind {
                            return Err(dirty());
                        }
                        removed = true;
                        continue;
                    }
                    if n == r.parent {
                        if u32_at(&bytes, 28)? != 1 || parent.is_some() {
                            return Err(dirty());
                        }
                        let changed = r
                            .stamp
                            .max((u64_at(&bytes, MTIME_OFFSET)? as i64).saturating_add(1))
                            .max((u64_at(&bytes, CTIME_OFFSET)? as i64).saturating_add(1));
                        let rev = u64_at(&bytes, 136)?.checked_add(1).ok_or(code::EOVERFLOW)?;
                        let count = u64_at(&bytes, 52)?.checked_sub(1).ok_or_else(dirty)?;
                        if r.directory {
                            let links = u32_at(&bytes, 44)?
                                .checked_sub(1)
                                .filter(|&n| n >= 2)
                                .ok_or_else(dirty)?;
                            bytes[44..48].copy_from_slice(&links.to_le_bytes());
                        }
                        for (at, v) in [
                            (52, count),
                            (60, generation),
                            (68, generation),
                            (MTIME_OFFSET, changed as u64),
                            (CTIME_OFFSET, changed as u64),
                            (136, rev),
                        ] {
                            set64(&mut bytes, at, v);
                        }
                        let mut edge = *<&[u8; ROW]>::try_from(row).map_err(|_| dirty())?;
                        replace_edge(&mut edge, pkey, &bytes);
                        manifest.extend_from_slice(&edge, GFP_KERNEL)?;
                        parent = Some(bytes);
                        continue;
                    }
                }
            }
            3 if directory_rows.contains(&Some(i)) => {
                let old = read_edge(&objects, row, wire::DIRECTORY_PAGE_MAX)?;
                let owner = u64_at(&old, 12)?;
                if r.directory && owner == r.child {
                    if old.len() != 36
                        || u64_at(&old, 28)? != 0
                        || super::envelope::u16_at(&old, 10)? != wire::DIRECTORY_INLINE
                    {
                        return Err(dirty());
                    }
                    child_table = true;
                    continue;
                }
                if directory.is_none() && owner == r.parent {
                    let prior = directory_edit::page_edges(rows);
                    let edit = directory_edit::unlink(
                        &old,
                        prior,
                        &objects,
                        id,
                        selected.transaction,
                        tx,
                        generation,
                        r.name,
                        r.child,
                        vacant,
                    )?;
                    let mut edge = *<&[u8; ROW]>::try_from(row).map_err(|_| dirty())?;
                    replace_edge(&mut edge, dkey, &edit.root);
                    manifest.extend_from_slice(&edge, GFP_KERNEL)?;
                    manifest.extend_from_slice(&edit.edges, GFP_KERNEL)?;
                    rows = &rows[prior.len()..];
                    directory = Some(edit);
                    continue;
                }
            }
            6 => return Err(unsupported()), // external attributes
            _ => (),
        }
        manifest.extend_from_slice(row, GFP_KERNEL)?;
    }
    if !removed || r.directory != child_table {
        return Err(unsupported());
    }
    let parent = parent.ok_or_else(dirty)?;
    let dir = directory.ok_or_else(dirty)?;
    let sb_index = sb_index.ok_or_else(dirty)?;
    let mut sb = alloc(&state.superblock)?;
    match retirement {
        Some(retirement) => retirement.remove_inode(&mut sb, selected.inode_count)?,
        None => clear_inode(&mut sb, r.child, selected.inode_count, 0)?,
    }
    set64(&mut sb, 20, generation);
    replace_edge(&mut manifest[sb_index..sb_index + ROW], skey, &sb);
    let count = ((manifest.len() - wire::MANIFEST_HEADER) / ROW) as u64;
    for (at, v) in [(12, tx), (20, generation), (28, count)] {
        set64(&mut manifest, at, v);
    }
    let signed = successor(tx, generation, &sb, &manifest, [0; 32], secret)?;
    let digest = *blake3::hash(&signed).as_bytes();
    let mut graph = if let Some((key, bytes)) = replacement {
        let mut graph = KVVec::new();
        push(&mut graph, bytes, key)?;
        for page in dir.pages {
            graph.push(page, GFP_KERNEL)?;
        }
        graph
    } else {
        dir.pages
    };
    for (bytes, key) in [
        (parent, pkey),
        (dir.root, dkey),
        (sb, skey),
        (manifest, mkey),
        (
            signed,
            volume_keys_wire::semantic(&id, 1, generation, &digest, name_key),
        ),
    ] {
        push(&mut graph, bytes, key)?;
    }
    Ok(graph)
}

pub(super) fn cleared_inode(
    held: &VerifiedPoolRoot<'_>,
    id: [u8; 16],
    tx: u64,
    previous: &[u8],
) -> Result<u64> {
    let objects = held.objects();
    let sb =
        objects.read_receipted(metadata_key(id, &wire::superblock_name(tx)), previous.len())?;
    let tail = sb.len().checked_sub(76).ok_or_else(dirty)?;
    if sb.len() != previous.len() {
        return Err(dirty());
    }
    let mut child = None;
    for (i, (&before, &after)) in previous[44..tail].iter().zip(&sb[44..tail]).enumerate() {
        let change = before ^ after;
        if change != 0
            && (change.count_ones() != 1
                || after & change != 0
                || child
                    .replace((i as u64) * 8 + u64::from(change.trailing_zeros()) + 1)
                    .is_some())
        {
            return Err(dirty());
        }
    }
    child.ok_or_else(dirty)
}

#[inline(never)]
pub(super) fn recover(
    held: &VerifiedPoolRoot<'_>,
    row: usize,
    reference: Dataset,
    old: &wire::Commit,
    new: &wire::Commit,
    state: &envelope::Verified,
    secret: &[u8; 32],
    started: &mut bool,
) -> Result<()> {
    let prepared = held.prepared.as_ref().ok_or_else(dirty)?;
    let suffix = prepared
        .sequence
        .checked_sub(2 * FIXED as u64)
        .ok_or_else(dirty)?;
    let id = reference.id;
    let objects = held.objects();
    let child = cleared_inode(held, id, new.transaction, &state.superblock)?;
    let manifest = objects.read_receipted(
        metadata_key(id, &wire::manifest_name(new.transaction)),
        wire::MANIFEST_INLINE_BYTES,
    )?;
    let rows = manifest.get(wire::MANIFEST_HEADER..).ok_or_else(dirty)?;
    if rows.len() % ROW != 0 {
        return Err(dirty());
    }
    let mut parent = None;
    let mut first = suffix;
    // A replacement extent can precede the new table pages and fixed
    // suffix. This walk only locates a candidate; replan below checks bytes.
    let mut suffix_table = false;
    for (i, edge) in rows.chunks_exact(ROW).enumerate() {
        let k: Key = edge[4..36].try_into().map_err(|_| dirty())?;
        match (edge[0], held.index.sequence(k)) {
            (2, Some(seq)) if seq == suffix => {
                let inode = read_edge(&objects, edge, 144)?;
                parent = Some((u64_at(&inode, 12)?, u64_at(&inode, CTIME_OFFSET)? as i64));
            }
            (3, Some(seq)) if seq == suffix + 2 => {
                suffix_table = true;
                for page in directory_edit::page_edges(&rows[(i + 1) * ROW..]).chunks_exact(ROW) {
                    let k: Key = page[4..36].try_into().map_err(|_| dirty())?;
                    let seq = held.index.sequence(k).ok_or_else(dirty)?;
                    let payload = read_edge(&objects, page, wire::DIRECTORY_PAGE_MAX)?;
                    if u64_at(&payload, 16)? == new.transaction {
                        first = first.min(seq);
                    }
                }
            }
            _ => (),
        }
    }
    // At most one map object is newly staged. A reused object cannot
    // occupy this position because it must predate the selected page.
    if let Some(prefix) = first.checked_sub(2) {
        for edge in rows.chunks_exact(ROW).filter(|edge| edge[0] == 7) {
            let key: Key = edge[4..36].try_into().map_err(|_| dirty())?;
            if held.index.sequence(key) == Some(prefix)
                && !state.manifest[wire::MANIFEST_HEADER..].chunks_exact(ROW)
                    .any(|prior| prior[0] == 7 && prior[4..36] == key)
            {
                first = prefix;
                break;
            }
        }
    }
    let (parent, stamp) = parent.ok_or_else(dirty)?;
    if !suffix_table {
        return Err(dirty());
    }
    let mut name = None;
    for i in 0.. {
        let Some((id, kind, entry)) = state.namespace.dirent(parent, i)? else {
            break;
        };
        if id == child && name.replace((entry, kind)).is_some() {
            return Err(dirty());
        }
    }
    let (name, kind) = name.ok_or_else(dirty)?;
    let r = Unlink {
        parent,
        child,
        directory: kind == 1,
        name,
        stamp,
    };
    let graph = plan(held, reference, old, state, &r, secret, Some(first))?;
    if prepared.sequence.checked_sub(2 * graph.len() as u64) != Some(first) {
        return Err(dirty());
    }
    verify_prepared_graph(held, row, reference, &graph)?;
    prepared.seal(held, started)
}
