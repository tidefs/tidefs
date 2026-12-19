// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Verify the selected metadata closure before recovering arena space.

use super::overwrite_arena::{Allocation, Birth, Inode, Locator, MappingKey, RecoveredState, RetainedState, ViewState};
use std::{collections::{BTreeMap, BTreeSet}, fs::File, os::unix::fs::FileExt};
use tidefs_canonical_frame::{
    overwrite_arena::{
        page::{ExpectedPage, Tree}, root::{Root, TreeRoot},
        view::{verify_name_index, verify_name_range, InodeKey, RetainedView, NAME_LIMIT},
        ArenaRef, Choice, Geometry, GRAIN_BYTES,
    },
    DatasetId, FRAME_BYTES,
};

const RETIREMENT_LIMIT: usize = 128;

#[derive(Debug)]
pub(super) enum Error {
    Device(std::io::Error),
    Corrupt(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Device(error) => error.fmt(out),
            Self::Corrupt(reason) => out.write_str(reason),
        }
    }
}

type Result<T> = std::result::Result<T, Error>;

fn u64_at(row: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(row[offset..offset+8].try_into().unwrap())
}

struct ObservedPage {
    reference: ArenaRef,
    frame: Box<[u8; FRAME_BYTES]>,
}

struct Walk<'a> {
    member: &'a File,
    root_slot: u64,
    frames: BTreeMap<u64, ObservedPage>,
    births: BTreeSet<Birth>,
    dataset: DatasetId,
    retained_slots: Option<BTreeSet<u64>>,
}

impl Walk<'_> {
    fn fetch(&mut self, reference: ArenaRef, parent: ArenaRef) -> Result<&[u8; FRAME_BYTES]> {
        if reference.slot == self.root_slot || !reference.precedes(parent) {
            return Err(Error::Corrupt("arena page aliases the selected root or does not precede its parent"));
        }
        use std::collections::btree_map::Entry;
        let observed = match self.frames.entry(reference.slot) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                if !self.births.insert((reference.epoch, reference.sequence)) {
                    return Err(Error::Corrupt("duplicate metadata birth"));
                }
                let mut frame = Box::new([0; FRAME_BYTES]);
                let offset = Geometry::page_offset(reference.slot).ok_or(Error::Corrupt("invalid arena slot"))?;
                self.member.read_exact_at(&mut *frame, offset).map_err(Error::Device)?;
                entry.insert(ObservedPage { reference, frame })
            }
        };
        if reference != observed.reference { return Err(Error::Corrupt("arena slot aliases another reference")); }
        if let Some(slots) = &mut self.retained_slots { slots.insert(reference.slot); }
        Ok(&observed.frame)
    }

    fn tree(&mut self, root: TreeRoot, tree: Tree, parent: ArenaRef, mut leaf: impl FnMut(ArenaRef, &[u8]) -> Result<()>) -> Result<()> {
        let mut stack = vec![(root.expected(self.dataset, tree), parent)];
        let mut visited = BTreeSet::new();
        while let Some((expected, parent)) = stack.pop() {
            if !visited.insert(expected.reference.slot) {
                return Err(Error::Corrupt("tree repeats a physical slot"));
            }
            let frame = self.fetch(expected.reference, parent)?;
            let page = expected.verify(frame).map_err(|_| Error::Corrupt("selected arena tree page failed verification"))?;
            let start = stack.len();
            stack.extend(page.children().map(|child: ExpectedPage| (child, expected.reference)));
            stack[start..].reverse();
            for row in page.leaves() { leaf(expected.reference, row)?; }
        }
        Ok(())
    }

    fn files(
        &mut self, namespace: ArenaRef, inode: TreeRoot, logical: TreeRoot, parent: ArenaRef,
        geometry: Geometry,
    ) -> Result<ViewState> {
        let dataset = self.dataset;
        let index = *self.fetch(namespace, parent)?;
        let edges: Vec<_> = verify_name_index(dataset, namespace, &index)
            .map_err(|_| Error::Corrupt("invalid arena name index"))?.collect();
        let mut names = BTreeMap::new();
        let mut numbers = BTreeSet::new();
        for (i, &edge) in edges.iter().enumerate() {
            let frame = self.fetch(edge.leaf, namespace)?;
            for entry in verify_name_range(dataset, edge, edges.get(i + 1).map(|e| e.first), edges.len() > 1, frame)
                .map_err(|_| Error::Corrupt("invalid arena name leaf or range"))? {
                if names.len() == NAME_LIMIT || !numbers.insert(entry.inode.0) {
                    return Err(Error::Corrupt("arena namespace capacity or inode alias"));
                }
                names.insert(entry.inode, entry.name.to_vec());
            }
        }
        let mut inodes = BTreeMap::new();
        let mut root_inode = None;
        let mut directories = 0;
        self.tree(inode, Tree::Inode, parent, |_, row| {
            let key = InodeKey(u64_at(row, 0), u64_at(row, 8));
            let mode = u32::from_le_bytes(row[16..20].try_into().unwrap());
            let nlink = u32::from_le_bytes(row[28..32].try_into().unwrap());
            let bytes = u64_at(row, 32);
            let is_root = key == super::overwrite_arena::ROOT_INODE;
            let kind = mode & !0o7777;
            let name = if is_root {
                Vec::new()
            } else {
                names.remove(&key).ok_or(Error::Corrupt("arena inode has no namespace entry"))?
            };
            let valid = match (is_root, kind) {
                (true, 0o040000) => bytes == 0 && nlink >= 2 && mode & 0o7000 == 0,
                (false, 0o040000) => {
                    directories += 1;
                    bytes == 0 && nlink == 2 && mode & 0o7000 == 0
                }
                (false, 0o100000) => nlink == 1 && bytes != 0 && bytes % GRAIN_BYTES == 0
                    && bytes / GRAIN_BYTES <= geometry.grains(),
                _ => false,
            };
            if !valid || row[96..104] != [0; 8] {
                return Err(Error::Corrupt("invalid arena inode"));
            }
            let inode = Inode { name, mode, size: bytes,
                uid: u32::from_le_bytes(row[20..24].try_into().unwrap()),
                gid: u32::from_le_bytes(row[24..28].try_into().unwrap()), nlink,
                data_version: u64_at(row, 40), metadata_version: u64_at(row, 48),
                times_ns: [56, 64, 72, 80].map(|offset| u64_at(row, offset) as i64),
                subtree_revision: u64_at(row, 88),
            };
            if is_root { root_inode = Some(inode); }
            else { inodes.insert(key, (0, inode)); }
            Ok(())
        })?;
        if !names.is_empty() { return Err(Error::Corrupt("namespace inode missing")); }
        if root_inode.as_ref().map_or(2, |inode| inode.nlink) != 2 + directories {
            return Err(Error::Corrupt("root directory link count differs from namespace"));
        }
        let mut mappings = BTreeMap::new();
        self.tree(logical, Tree::LogicalGrain, parent, |page, row| {
            let key = InodeKey(u64_at(row, 0), u64_at(row, 8));
            let logical = u64_at(row, 16);
            let physical = u64_at(row, 24);
            let birth = (u64_at(row, 32), u64_at(row, 40));
            let len = u32::from_le_bytes(row[48..52].try_into().unwrap());
            let Some((next, inode)) = inodes.get_mut(&key) else {
                return Err(Error::Corrupt("logical grain has no matching inode"));
            };
            if logical != *next || logical >= inode.size / GRAIN_BYTES || physical >= geometry.grains()
                || birth >= (page.epoch, page.sequence)
                || u64::from(len) != GRAIN_BYTES || row[52..56] != [0; 4]
            { return Err(Error::Corrupt("invalid initialized logical grain")); }
            *next += 1;
            mappings.insert((key, logical), Locator { grain: physical,
                birth, digest: row[56..88].try_into().unwrap() });
            Ok(())
        })?;
        if inodes.values().any(|(next, inode)| *next != inode.size / GRAIN_BYTES) { return Err(Error::Corrupt("initialized file is sparse")); }
        Ok(ViewState { root_inode, inodes: inodes.into_iter().map(|(key, (_, inode))| (key, inode)).collect(), mappings })
    }
}

fn check_mappings(
    generation: u64, mappings: &BTreeMap<MappingKey, Locator>, ranges: &BTreeMap<u64, Allocation>,
    owners: &mut BTreeMap<(u64, Birth), (MappingKey, [u8; 32])>,
) -> Result<()> {
    for (&key, locator) in mappings {
        if !ranges.get(&locator.grain).is_some_and(|r| r.birth == locator.birth && r.covers(generation)) {
            return Err(Error::Corrupt("mapping is not covered by the exact physical birth"));
        }
        let reference = (key, locator.digest);
        if *owners.entry((locator.grain, locator.birth)).or_insert(reference) != reference {
            return Err(Error::Corrupt("physical allocation has conflicting logical owners"));
        }
    }
    Ok(())
}

pub(super) fn verify(member: &File, geometry: Geometry, choice: Choice, root: Root) -> Result<RecoveredState> {
    let mut walk = Walk { member, root_slot: choice.root.slot, frames: BTreeMap::new(),
        births: BTreeSet::from([(choice.root.epoch, choice.root.sequence)]), dataset: root.dataset, retained_slots: None };
    let mut ranges = BTreeMap::new();
    let mut data_births = BTreeSet::new();
    let mut next_grain = 0;
    walk.tree(root.physical, Tree::PhysicalGrain, choice.root, |_, row| {
        let grain = u64_at(row, 0);
        if grain != next_grain || grain >= geometry.grains() { return Err(Error::Corrupt("physical range grid is incomplete")); }
        next_grain += 1;
        let state = u64_at(row, 8);
        if state == 0 && row[16..] == [0; 32] { return Ok(()); }
        let birth = (u64_at(row, 16), u64_at(row, 24));
        let introduced = u64_at(row, 32);
        let death = u64_at(row, 40);
        if birth.0 == 0 || birth.1 == 0 || birth >= (choice.root.epoch, choice.root.sequence)
            || introduced < birth.0 || introduced > choice.generation
            || !matches!((state, death), (1, 0) | (2, 1..))
            || (death != 0 && !(introduced < death && death <= choice.generation))
            || !data_births.insert(birth)
        {
            return Err(Error::Corrupt("invalid physical allocation lifetime"));
        }
        ranges.insert(grain, Allocation { birth, introduced, death });
        Ok(())
    })?;
    if next_grain != geometry.grains() { return Err(Error::Corrupt("physical range grid is incomplete")); }
    let mut retired = BTreeSet::new();
    walk.tree(root.retirement, Tree::Retirement, choice.root, |_, row| {
        let at = u64_at(row, 0);
        let grain = u64_at(row, 8);
        let birth = (u64_at(row, 16), u64_at(row, 24));
        if retired.len() >= RETIREMENT_LIMIT || !ranges.get(&grain).is_some_and(|r|
            r.death != 0 && r.death == at && r.birth == birth) || !retired.insert(grain)
        { return Err(Error::Corrupt("retirement record differs from selected lifetime")); }
        Ok(())
    })?;
    let mut owners = BTreeMap::new();
    let live = walk.files(root.namespace, root.inode, root.logical, choice.root, geometry)?;
    check_mappings(choice.generation, &live.mappings, &ranges, &mut owners)?;
    if ranges.iter().any(|(&grain, r)| if r.death == 0 {
        !owners.contains_key(&(grain, r.birth))
    } else { !retired.contains(&grain) }) {
        return Err(Error::Corrupt("physical allocation is missing its live or retirement record"));
    }
    let mut observed = None;
    walk.tree(root.retained, Tree::Retained, choice.root, |parent, row| {
        if observed.is_some() { return Err(Error::Corrupt("first arena carrier supports one retained view")); }
        observed = Some((parent, u64_at(row, 0), u64_at(row, 8), ArenaRef {
            slot: u64_at(row, 16), epoch: u64_at(row, 24), sequence: u64_at(row, 32),
            digest: row[40..72].try_into().unwrap(),
        }));
        Ok(())
    })?;
    let retained = if let Some((parent, id, generation, reference)) = observed {
        if id == 0 || generation == 0 || generation >= choice.generation {
            return Err(Error::Corrupt("retained view generation is not a predecessor"));
        }
        let dataset = walk.dataset;
        let view = RetainedView::verify(dataset, reference, id, generation, walk.fetch(reference, parent)?)
            .map_err(|_| Error::Corrupt("retained view descriptor failed verification"))?;
        walk.retained_slots = Some(BTreeSet::new());
        let files = walk.files(view.namespace, view.inode, view.logical, reference, geometry)?;
        let retained: BTreeSet<_> = files.mappings.values().map(|locator| locator.grain).collect();
        if ranges.iter().any(|(grain, r)| r.covers(generation) && !retained.contains(grain)) {
            return Err(Error::Corrupt("retained mapping omits a protected physical birth"));
        }
        check_mappings(generation, &files.mappings, &ranges, &mut owners)?;
        Some(RetainedState { id, generation, files })
    } else { None };
    if walk.births.iter().any(|birth| data_births.contains(birth)) {
        return Err(Error::Corrupt("metadata and data share an allocation birth"));
    }
    let pages = std::iter::once((choice.root.slot, choice.root)).chain(walk.frames.into_iter().map(|(slot, p)| (slot, p.reference))).collect();
    Ok(RecoveredState { root, pages, ranges, retired, live, retained,
        retained_slots: walk.retained_slots.unwrap_or_default(),
    })
}
