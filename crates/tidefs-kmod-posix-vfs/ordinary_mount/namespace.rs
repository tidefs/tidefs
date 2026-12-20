// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Verify the ordinary named filesystem's selected namespace before exposing it.
use super::{
    content::{self, File, Manifest},
    directory::{self, Pages},
    envelope::{u16_at, u64_at},
};
use crate::{
    ordinary::{dirty, object::Objects, record_wire, unsupported},
    root_authentication_wire as wire,
};
use kernel::{
    error::code,
    prelude::*,
    rbtree::{RBTree, RBTreeNode},
    sync::Arc,
};

const ROOT: u64 = 1;
pub(super) const DIR: u32 = 1;
pub(super) const FILE: u32 = 2;
pub(super) const SYMLINK: u32 = 3;
pub(super) const SYMLINK_MAX: u64 = 4095;
pub(super) const MAX_INODES: u64 = 65536;
const MAX_EDGES: usize = 262144;
const MAX_INODE_BYTES: usize = 128 * 1024;

// The signed v1 inode stores these as little-endian i64 nanoseconds.
pub(super) const MTIME_OFFSET: usize = 88;
pub(super) const CTIME_OFFSET: usize = 96;

pub(super) struct Namespace(RBTree<u64, Inode>, usize);

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Attr {
    mode: u32,
    uid: u32,
    gid: u32,
    links: u32,
    size: u64,
    blocks: u64,
    times: [i64; 4],
}

impl Attr {
    pub(super) fn size(&self) -> u64 {
        self.size
    }

    pub(super) fn links(&self) -> u32 {
        self.links
    }

    pub(super) fn detach(&mut self, changed: i64) {
        self.links = 0;
        self.times[2] = changed.max(self.times[2].saturating_add(1));
    }

    pub(super) fn matches_set_times(
        mut self, expected: &Self, atime: Option<i64>, mtime: Option<i64>, ctime: i64,
    ) -> bool {
        self.times[0] = atime.unwrap_or(self.times[0]);
        self.times[1] = mtime.unwrap_or(self.times[1]);
        self.times[2] = ctime;
        self == *expected
    }

    pub(super) fn matches_truncate(mut self, next: &Self, eof: u64, blocks: u64, timestamp: i64) -> bool {
        self.size = eof;
        self.blocks = blocks;
        self.times[1] = timestamp;
        self.times[2] = timestamp;
        self == *next
    }

    pub(super) fn permit_detached_write(&self) -> Result<()> {
        if self.mode & 0o6000 != 0 {
            return Err(unsupported());
        }
        Ok(())
    }

    pub(super) fn set_detached_size(&mut self, eof: u64, stamp: u64) {
        self.set_append(eof, stamp.max(self.times[1].max(self.times[2]).max(0) as u64));
    }

    pub(super) fn set_append(&mut self, eof: u64, timestamp: u64) {
        self.size = eof;
        self.blocks = eof.div_ceil(512); // dense file, chunk size is a multiple of 512
        self.set_write_times(timestamp);
    }

    pub(super) fn set_write_times(&mut self, timestamp: u64) {
        self.times[1] = timestamp as i64;
        self.times[2] = timestamp as i64;
    }
}

struct Inode {
    attr: Attr,
    data_version: u64,
    birth: u64,
    file: Option<Arc<File>>,
    link_target: Option<KVVec<u8>>,
    kind: u32,
    size: u64,
    version: u64,
    links: u32,
    incoming: u64,
    dir_parent: u64,
    edges: Option<KVVec<Edge>>,
    seen: bool,
    inode_row: Option<usize>,
    directory_row: Option<usize>,
}

pub(super) struct Edge {
    pub(super) target: u64,
    pub(super) kind: u32,
    pub(super) name_len: u8,
    pub(super) name: [u8; 255],
}

pub(super) fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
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
    let birth = u64_at(bytes, 20)?;
    let kind = u32_at(bytes, 28)?;
    let links = u32_at(bytes, 44)?;
    let modes = u32_at(bytes, 32)?;
    if n == 0 || birth == 0 || kind == 0 || kind > 8 {
        return Err(dirty());
    }
    if !matches!(kind, DIR | FILE | SYMLINK)
        || links == 0
        || u16_at(bytes, 10)? != 0
        || u32_at(bytes, 48)? != 0
    {
        return Err(unsupported());
    }
    let file_type = match kind {
        DIR => 0o040000,
        FILE => 0o100000,
        SYMLINK => 0o120000,
        _ => return Err(unsupported()),
    };
    if modes & !0o177777 != 0
        || modes & 0o170000 != file_type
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
    let uid = u32_at(bytes, 36)?;
    let gid = u32_at(bytes, 40)?;
    if n > usize::MAX as u64 || uid == u32::MAX || gid == u32::MAX {
        return Err(unsupported());
    }
    let size = u64_at(bytes, 52)?;
    Ok((
        n,
        Inode {
            attr: Attr {
                mode: modes,
                uid,
                gid,
                links,
                size,
                blocks: 0,
                times: [
                    u64_at(bytes, 80)? as i64,
                    u64_at(bytes, MTIME_OFFSET)? as i64,
                    u64_at(bytes, CTIME_OFFSET)? as i64,
                    u64_at(bytes, 104)? as i64,
                ],
            },
            kind,
            data_version: u64_at(bytes, 60)?,
            birth,
            file: None,
            link_target: None,
            size,
            version: u64_at(bytes, 68)?,
            links,
            incoming: 0,
            dir_parent: 0,
            edges: None,
            seen: false,
            inode_row: None,
            directory_row: None,
        },
    ))
}

fn insert_inode(
    inodes: &mut RBTree<u64, Inode>,
    bitmap: &[u8],
    root: &wire::Commit,
    bytes: &[u8],
    row: Option<usize>,
    previous: &mut Option<u64>,
) -> Result<()> {
    let (n, mut inode) = inode_frame(bytes)?;
    if !allocated(bitmap, n)
        || n >= root.next_inode
        || inodes.get(&n).is_some()
        || (row.is_none()
            && (inode.kind != FILE
                || inode.size != 0
                || previous.is_some_and(|p| p.checked_add(1) != Some(n))))
    {
        return Err(dirty());
    }
    inode.inode_row = row;
    inodes.insert(RBTreeNode::new(n, inode, GFP_KERNEL)?);
    *previous = Some(n);
    Ok(())
}

fn inode_object(
    inodes: &mut RBTree<u64, Inode>,
    bitmap: &[u8],
    root: &wire::Commit,
    mut bytes: &[u8],
    row: usize,
) -> Result<()> {
    let mut previous = None;
    if !bytes.starts_with(&wire::INODE_PAGE_MAGIC) {
        return insert_inode(inodes, bitmap, root, bytes, Some(row), &mut previous);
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
        insert_inode(inodes, bitmap, root, row, None, &mut previous)?;
        bytes = rest;
    }
    if !bytes.is_empty() {
        return Err(dirty());
    }
    Ok(())
}

#[inline(never)]
fn load_directory(
    inodes: &mut RBTree<u64, Inode>,
    pages: &mut Pages<'_, '_>,
    bytes: &[u8],
    edge_count: &mut usize,
    row: usize,
) -> Result<()> {
    use wire::*;
    if !bytes.starts_with(&DIRECTORY_MAGIC) || u16_at(bytes, 8)? != FILESYSTEM_FORMAT_VERSION {
        return Err(dirty());
    }
    let layout = u16_at(bytes, 10)?;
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
    *edge_count = edge_count
        .checked_add(count)
        .filter(|&n| n <= MAX_EDGES)
        .ok_or_else(unsupported)?;
    let tail = &bytes[36..];
    let edges = match layout {
        DIRECTORY_INLINE => directory::inline(tail, count)?,
        DIRECTORY_INDEXED => pages.load(owner, tail.try_into().map_err(|_| dirty())?, count)?,
        _ => return Err(dirty()),
    };
    let mut child_dirs: u32 = 0;
    for edge in edges.iter() {
        let child = inodes.get_mut(&edge.target).ok_or_else(dirty)?;
        if child.kind != edge.kind || edge.target == ROOT {
            return Err(dirty());
        }
        child.incoming += 1;
        if edge.kind == DIR {
            if child.incoming != 1 {
                return Err(dirty());
            }
            child.dir_parent = owner;
            child_dirs += 1;
        }
    }
    let parent = inodes.get_mut(&owner).ok_or_else(dirty)?;
    if parent.links != child_dirs + 2 {
        return Err(dirty());
    }
    parent.edges = Some(edges);
    parent.directory_row = Some(row);
    Ok(())
}

fn validate_graph(inodes: &mut RBTree<u64, Inode>, count: u64) -> Result<()> {
    for (&id, inode) in inodes.iter() {
        if match inode.kind {
            DIR => inode.edges.is_none() || inode.incoming != u64::from(id != ROOT),
            FILE | SYMLINK => inode.incoming != u64::from(inode.links) || inode.edges.is_some(),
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
                debug_assert!(matches!(edge.kind, DIR | FILE | SYMLINK));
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
pub(super) fn read_edge(objects: &Objects<'_>, row: &[u8], max: usize) -> Result<KVVec<u8>> {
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
    entries: &Manifest,
    resident: Option<&Namespace>,
    stream_chunks: bool,
) -> Result<Namespace> {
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
    for (i, row) in rows.clone().enumerate().filter(|(_, row)| row[0] == 2) {
        let bytes = read_edge(objects, row, MAX_INODE_BYTES)?;
        inode_object(&mut inodes, bitmap, root, &bytes, i)?;
    }
    if inodes.iter().count() as u64 != count {
        return Err(dirty());
    }
    let mut edge_count = 0;
    let mut pages = Pages::new(objects, entries, id, root.transaction);
    for (i, row) in rows.enumerate() {
        match row[0] {
            3 => load_directory(
                &mut inodes,
                &mut pages,
                &read_edge(objects, row, wire::DIRECTORY_PAGE_MAX)?,
                &mut edge_count,
                i,
            )?,
            _ => (),
        }
    }
    pages.finish()?;
    validate_graph(&mut inodes, count)?;
    let mut budget = content::RESIDENT_BUDGET;
    // Use the signed versioned keys, not a scan of arbitrary records.
    for (&inode_id, inode) in inodes.iter_mut() {
        if inode.kind == FILE {
            let file = content::load(
                objects,
                entries,
                id,
                inode_id,
                inode.data_version,
                inode.size,
                &mut budget,
                resident
                    .and_then(|ns| ns.0.get(&inode_id))
                    .and_then(|old| old.file.as_deref()),
                stream_chunks,
            )?;
            inode.attr.blocks = file
                .iter()
                .map(|x| x.len.div_ceil(512) as u64)
                .sum();
            inode.file = Some(Arc::new(file, GFP_KERNEL)?);
        } else if inode.kind == SYMLINK {
            if inode.size > SYMLINK_MAX {
                return Err(unsupported());
            }
            inode.link_target = Some(checked_link_target(objects, entries, id, inode_id, inode, &mut budget)?);
        }
    }
    Ok(Namespace(inodes, budget))
}

// Use the same signed layout and receipt-checked content as a regular file,
// but require dense bytes and retain a bounded, terminated target for lookup.
#[inline(never)]
fn checked_link_target(
    objects: &Objects<'_>, entries: &Manifest, id: [u8; 16], n: u64,
    inode: &Inode, budget: &mut usize,
) -> Result<KVVec<u8>> {
    let size = inode.size as usize; // caller has checked the Linux path bound
    if size == 0 {
        return Err(dirty());
    }
    let retained = budget.checked_sub(size + 1).ok_or_else(unsupported)?;
    let mut temporary = retained;
    let file = content::load(objects, entries, id, n, inode.data_version, inode.size, &mut temporary, None, false)?;
    let mut target = KVVec::from_elem(0, size + 1, GFP_KERNEL)?;
    let mut copied = 0usize;
    for extent in file.iter() {
        let bytes = extent.resident()?;
        let end = copied.checked_add(bytes.len()).filter(|&end| end <= size).ok_or_else(dirty)?;
        if extent.start != copied as u64 || bytes.contains(&0) {
            return Err(dirty());
        }
        target[copied..end].copy_from_slice(bytes);
        copied = end;
    }
    if copied != size {
        return Err(dirty());
    }
    *budget = retained;
    Ok(target)
}

impl Edge {
    pub(super) fn name(&self) -> &[u8] {
        &self.name[..usize::from(self.name_len)]
    }
}

impl Namespace {
    // Create uses the next inode ID, so the new dense one-chunk target
    // is admitted last. Quote both retained bytes and its staging extent.
    pub(super) fn check_new_link_budget(&self, len: usize) -> Result<()> {
        if self.1 < len + 1 + content::resident_chunk_charge(len) {
            return Err(unsupported());
        }
        Ok(())
    }

    // These are positions in the manifest used to construct this namespace.
    // No position for a single inode exists if it was admitted in a pack.
    pub(super) fn inode_row(&self, n: u64) -> Result<usize> {
        self.0.get(&n).and_then(|i| i.inode_row).ok_or_else(unsupported)
    }

    pub(super) fn directory_row(&self, n: u64) -> Result<usize> {
        self.0.get(&n).and_then(|i| i.directory_row).ok_or_else(dirty)
    }

    pub(super) fn whole_file_version(&self, n: u64, len: usize) -> Option<u64> {
        let inode = self.0.get(&n)?;
        (inode.kind == FILE && inode.size == len as u64 && inode.links != 0)
            .then_some(inode.data_version)
    }

    pub(super) fn single_checkpoint_extent(&self, n: u64) -> Result<Option<(u64, &[u8])>> {
        let inode = self.0.get(&n).ok_or_else(dirty)?;
        // Bound the existing one-chunk publication independently of the
        // 4 KiB acknowledged intent. Folding never grows the extent.
        if inode.kind != FILE || inode.links == 0 || inode.size == 0 || inode.size > wire::NATIVE_GROWTH_GRAIN {
            return Ok(None);
        }
        let file = inode.file.as_ref().ok_or_else(dirty)?;
        let [extent] = file.as_slice() else {
            return Ok(None);
        };
        let data = extent.resident()?;
        if extent.start != 0 || data.len() as u64 != inode.size {
            return Ok(None);
        }
        Ok(Some((inode.data_version, data)))
    }

    pub(super) fn size(&self, n: u64) -> Result<u64> {
        self.0.get(&n).map(|inode| inode.size).ok_or_else(dirty)
    }

    pub(super) fn growth_base(&self, n: u64, offset: u64) -> Result<(u64, &File, u64)> {
        let inode = self.0.get(&n).ok_or_else(dirty)?;
        if inode.kind != FILE
            || inode.links == 0
            || inode.size != offset
            || inode.attr.mode & 0o6000 != 0
        {
            return Err(unsupported());
        }
        let stamp = inode.attr.times[1].max(inode.attr.times[2]).max(0) as u64;
        Ok((
            inode.data_version,
            inode.file.as_deref().ok_or_else(dirty)?,
            stamp,
        ))
    }

    // Positions other than EOF are considered only for a verified all-hole file.
    // The edit planner still requires the corresponding selected empty map.
    pub(super) fn named_growth_base(&self, n: u64, offset: u64) -> Result<(u64, &File, u64)> {
        let size = self.size(n)?;
        let base = self.growth_base(n, size)?;
        if offset != size && !base.1.is_empty() {
            return Err(unsupported());
        }
        Ok(base)
    }

    /// Exact inode incarnation and dense allocated base of a selected append.
    pub(super) fn append_base(&self, n: u64, eof: u64) -> Result<(u64, u64, u64)> {
        let inode = self.0.get(&n).ok_or_else(dirty)?;
        if inode.links != 1 {
            return Err(unsupported());
        }
        let (version, file, timestamp) = self.growth_base(n, eof)?;
        let grain = wire::NATIVE_GROWTH_GRAIN;
        if file.len() as u64 != eof.div_ceil(grain) {
            return Err(unsupported());
        }
        for (i, extent) in file.iter().enumerate() {
            let start = (i as u64).checked_mul(grain).ok_or_else(dirty)?;
            if extent.start != start || extent.len as u64 != (eof - start).min(grain) {
                return Err(unsupported());
            }
        }
        Ok((inode.birth, version, timestamp))
    }

    pub(super) fn check_append_cover(&self, first: wire::AppendEntry, eof: u64, stamp: u64) -> Result<()> {
        let (birth, version, _) = self.append_base(first.inode, eof)?;
        let inode = self.0.get(&first.inode).ok_or_else(dirty)?;
        if birth != first.inode_birth || version != first.generation
            || inode.attr.times[1] != stamp as i64 || inode.attr.times[2] != stamp as i64
        {
            return Err(dirty());
        }
        Ok(())
    }

    pub(super) fn max_data_version(&self) -> u64 {
        self.0
            .iter()
            .map(|(_, inode)| inode.data_version)
            .max()
            .unwrap_or(0)
    }

    pub(super) fn overwrite_base(&self, n: u64, start: u64, len: usize) -> Result<u64> {
        let inode = self.0.get(&n).ok_or_else(dirty)?;
        // This lane allocates no new extents and cannot clear privilege bits.
        if inode.kind != FILE || inode.attr.mode & 0o6000 != 0 {
            return Err(unsupported());
        }
        match self.segment(n, start, len)? {
            (Some(_), count) if count == len => Ok(inode.data_version),
            _ => Err(unsupported()),
        }
    }

    /// A selected successor covers this old intent only when its installed
    /// inode has reached the intent generation and still contains the exact
    /// previously writable range. The selected root, not stale log payload,
    /// is then the read authority.
    pub(super) fn covers_range(
        &self,
        n: u64,
        start: u64,
        len: usize,
        generation: u64,
    ) -> Result<bool> {
        let inode = self.0.get(&n).ok_or_else(dirty)?;
        if inode.kind != FILE || inode.attr.mode & 0o6000 != 0 {
            return Err(unsupported());
        }
        match self.segment(n, start, len)? {
            (Some(_), count) if count == len => Ok(inode.data_version >= generation),
            _ => Err(unsupported()),
        }
    }

    pub(super) fn attr(&self, n: u64) -> Result<Attr> {
        self.0.get(&n).map(|inode| inode.attr).ok_or_else(dirty)
    }

    pub(super) fn lookup(&self, parent: u64, name: &[u8]) -> Result<u64> {
        let edges = self
            .0
            .get(&parent)
            .and_then(|i| i.edges.as_ref())
            .ok_or_else(dirty)?;
        Ok(edges
            .binary_search_by(|edge| edge.name().cmp(name))
            .ok()
            .map_or(0, |i| edges[i].target))
    }

    pub(super) fn check_directory_edge_budget(&self) -> Result<()> {
        let count = self
            .0
            .iter()
            .filter_map(|(_, inode)| inode.edges.as_ref())
            .map(|e| e.len())
            .sum::<usize>();
        if count >= MAX_EDGES {
            return Err(unsupported());
        }
        Ok(())
    }

    pub(super) fn dirent(&self, parent: u64, index: usize) -> Result<Option<(u64, u32, &[u8])>> {
        let edges = self
            .0
            .get(&parent)
            .and_then(|i| i.edges.as_ref())
            .ok_or_else(dirty)?;
        Ok(edges
            .get(index)
            .map(|edge| (edge.target, edge.kind, edge.name())))
    }

    /// The checked namespace gives each non-root directory one parent.
    pub(super) fn check_directory_move(&self, child: u64, parent: u64, mut target: u64) -> Result<()> {
        let source = self.0.get(&child).ok_or_else(dirty)?;
        if source.kind != DIR || child == ROOT || source.dir_parent != parent {
            return Err(dirty());
        }
        for _ in 0..MAX_INODES {
            if target == child {
                return Err(code::EINVAL);
            }
            let dir = self.0.get(&target).filter(|dir| dir.kind == DIR).ok_or_else(dirty)?;
            if target == ROOT {
                return Ok(());
            }
            target = dir.dir_parent;
        }
        Err(dirty())
    }

    pub(super) fn remove_empty_dir(&self, n: u64) -> Result<Attr> {
        let inode = self.0.get(&n).ok_or_else(dirty)?;
        if inode.kind != DIR {
            return Err(code::ENOTDIR);
        }
        if !inode.edges.as_ref().ok_or_else(dirty)?.is_empty() {
            return Err(code::ENOTEMPTY);
        }
        if n == ROOT || inode.incoming != 1 || inode.links != 2 || inode.size != 0 {
            return Err(dirty());
        }
        Ok(inode.attr)
    }

    pub(super) fn unlink_symlink_base(&self, n: u64) -> Result<(Attr, u64, &[u8])> {
        let inode = self.0.get(&n).ok_or_else(dirty)?;
        if inode.kind != SYMLINK || inode.links != 1 {
            return Err(unsupported());
        }
        Ok((inode.attr, inode.data_version, self.link_target(n)?))
    }

    pub(super) fn inode_kind(&self, n: u64) -> Result<u32> {
        self.0.get(&n).map(|inode| inode.kind).ok_or_else(dirty)
    }

    pub(super) fn truncate_base(&self, n: u64) -> Result<(Attr, u64, u64, &Arc<File>)> {
        let inode = self.0.get(&n).ok_or_else(dirty)?;
        if inode.kind != FILE || inode.links == 0 || inode.attr.mode & 0o6000 != 0 {
            return Err(unsupported());
        }
        Ok((inode.attr, inode.birth, inode.data_version, inode.file.as_ref().ok_or_else(dirty)?))
    }

    pub(super) fn unlink_base(&self, n: u64) -> Result<(Attr, u64, &Arc<File>)> {
        let inode = self.0.get(&n).ok_or_else(dirty)?;
        if inode.kind != FILE || inode.links != 1 {
            return Err(unsupported());
        }
        Ok((
            inode.attr,
            inode.data_version,
            inode.file.as_ref().ok_or_else(dirty)?,
        ))
    }

    // Return at most one authenticated extent or one hole, clipped to EOF.
    pub(super) fn segment(&self, n: u64, at: u64, limit: usize) -> Result<(Option<&[u8]>, usize)> {
        let inode = self.0.get(&n).ok_or_else(dirty)?;
        let file = inode.file.as_ref().ok_or_else(dirty)?;
        file_segment(file, inode.size, at, limit)
    }

    pub(super) fn link_target(&self, n: u64) -> Result<&[u8]> {
        self.0.get(&n).and_then(|inode| inode.link_target.as_ref())
            .map(|bytes| bytes.as_slice()).ok_or_else(dirty)
    }

    pub(super) fn select_segment(&self, n: u64, at: u64, limit: usize) -> Result<Segment<'_>> {
        let inode = self.0.get(&n).ok_or_else(dirty)?;
        let file = inode.file.as_ref().ok_or_else(dirty)?;
        Ok(select_segment(file, inode.size, at, limit))
    }
}

pub(super) enum Segment<'a> {
    Data(&'a content::Extent, usize, usize),
    Zero(usize),
}

pub(super) fn file_segment(
    file: &File,
    size: u64,
    at: u64,
    limit: usize,
) -> Result<(Option<&[u8]>, usize)> {
    match select_segment(file, size, at, limit) {
        Segment::Data(extent, offset, len) => {
            let data = extent.resident()?.get(offset..offset + len).ok_or_else(dirty)?;
            Ok((Some(data), len))
        }
        Segment::Zero(len) => Ok((None, len)),
    }
}

fn select_segment(
    file: &File,
    size: u64,
    at: u64,
    limit: usize,
) -> Segment<'_> {
    let end = size.min(at.saturating_add(limit as u64));
    if end <= at {
        return Segment::Zero(0);
    }
    let index = file.partition_point(|extent| extent.start <= at);
    if let Some(extent) = index.checked_sub(1).map(|i| &file[i]) {
        let offset = at - extent.start;
        if offset < extent.len as u64 {
            let offset = offset as usize;
            let len = (extent.len - offset).min((end - at) as usize);
            return Segment::Data(extent, offset, len);
        }
    }
    let stop = file.get(index).map_or(end, |extent| end.min(extent.start));
    Segment::Zero((stop - at) as usize)
}
