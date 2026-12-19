// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Select one completed overwrite or one eligible retirement under the Pool owner.

use super::{edit::{self, Staging}, Locator, MappingKey, PlacementState, Writer, FOLD_PAGES, MAX_WRITES, OVERWRITE_PAGES};
use crate::overwrite_arena::{refusal, Allocation, Inode, Result, ROOT_INODE};
use std::{collections::{BTreeMap, BTreeSet}, fs::File, os::unix::fs::FileExt, sync::Arc};
use tidefs_canonical_frame::{
    overwrite_arena::{page::Tree, root::{Root, TreeRoot}, view::{encode_name_index, encode_name_leaf, verify_name_index, verify_name_range, InodeKey, Name, NameEdge, NAME_LEAF_LIMIT, NAME_LIMIT, NAME_SPLIT}, ArenaRef, Choice, Geometry, Identity, ARENA_SLOTS, GRAIN_BYTES},
    DatasetId, FRAME_BYTES,
};

/// A short-lived offer from the last collected publication, not authority to
/// access an allocated grain. The owner must still withhold it before posting.
pub struct FreedGrain {
    #[cfg(target_os = "linux")]
    pub(super) owner: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(any(test, target_os = "linux"))]
    pub(super) grain: u64,
    #[cfg(target_os = "linux")]
    pub(super) birth: super::Birth,
    #[cfg(target_os = "linux")]
    pub(super) generation: u64,
}

#[cfg(test)]
impl FreedGrain {
    pub(in crate::overwrite_arena) fn grain(&self) -> u64 { self.grain }
}

const DRAIN_PAGES: usize = FOLD_PAGES + 1;
// Reserve the possible split without reading a namespace page on the
// owner turn. The edit uses two name pages, or three if it splits.
pub(super) const MKDIR_PAGES: usize = 2 * edit::POINT_PAGES + 4;

#[derive(Debug)]
pub enum MkdirError { Invalid, Exists, Busy, NoSpace, Unsupported, Io(crate::ImportError) }

struct Plan<'a> {
    member: &'a File,
    epoch: u64,
    sequence: &'a mut u64,
    slots: std::vec::IntoIter<u64>,
    staged: BTreeMap<u64, (ArenaRef, Box<[u8; FRAME_BYTES]>)>,
    replaced: BTreeSet<u64>,
}

impl Staging for Plan<'_> {
    type Error = crate::ImportError;

    fn read(&mut self, reference: ArenaRef, frame: &mut [u8; FRAME_BYTES]) -> Result<()> {
        if let Some((staged, bytes)) = self.staged.get(&reference.slot) {
            if *staged != reference { return Err(refusal("staged arena reference changed")); }
            frame.copy_from_slice(bytes.as_slice());
            return Ok(());
        }
        self.member.read_exact_at(frame, page_offset(reference)?)
            .map_err(|error| refusal(format!("read arena edit: {error}")))
    }

    fn allocate(&mut self) -> Result<ArenaRef> {
        let slot = self.slots.next().ok_or_else(|| refusal("arena edit exceeded its reserved pages"))?;
        let sequence = *self.sequence;
        *self.sequence = sequence.checked_add(1).ok_or_else(|| refusal("arena sequence exhausted"))?;
        Ok(ArenaRef { slot, epoch: self.epoch, sequence, digest: [0; 32] })
    }

    fn stage(&mut self, reference: ArenaRef, frame: &[u8; FRAME_BYTES]) -> Result<()> {
        self.staged.insert(reference.slot, (reference, Box::new(*frame)));
        Ok(())
    }

    fn replaced(&mut self, reference: ArenaRef) { self.replaced.insert(reference.slot); }
}

fn page_offset(reference: ArenaRef) -> Result<u64> {
    Geometry::page_offset(reference.slot).ok_or_else(|| refusal("invalid arena page address"))
}

pub(in crate::overwrite_arena) fn row<const N: usize>(fields: &[u64]) -> [u8; N] {
    let mut row = [0; N];
    for (bytes, field) in row.chunks_exact_mut(8).zip(fields) { bytes.copy_from_slice(&field.to_le_bytes()); }
    row
}

pub(in crate::overwrite_arena) fn logical_row(((InodeKey(inode, instance), logical), locator): (MappingKey, Locator)) -> [u8; 88] {
    let mut bytes = row(&[inode, instance, logical, locator.grain, locator.birth.0, locator.birth.1, GRAIN_BYTES]);
    bytes[56..].copy_from_slice(&locator.digest);
    bytes
}

pub(in crate::overwrite_arena) fn range_row(grain: u64, allocation: Allocation) -> [u8; 48] {
    let state = if allocation.death == 0 { 1 } else { 2 };
    row(&[grain, state, allocation.birth.0, allocation.birth.1, allocation.introduced, allocation.death])
}

fn retirement_row(grain: u64, allocation: Allocation) -> [u8; 32] {
    row(&[allocation.death, grain, allocation.birth.0, allocation.birth.1])
}

pub(in crate::overwrite_arena) fn inode_row(InodeKey(key, incarnation): InodeKey, inode: &Inode) -> [u8; 104] {
    let mut bytes = row(&[key, incarnation, 0, 0, inode.size, inode.data_version, inode.metadata_version,
        inode.times_ns[0] as u64, inode.times_ns[1] as u64, inode.times_ns[2] as u64,
        inode.times_ns[3] as u64, inode.subtree_revision]);
    for (word, field) in bytes[16..32].chunks_exact_mut(4).zip([inode.mode, inode.uid, inode.gid, inode.nlink]) {
        word.copy_from_slice(&field.to_le_bytes());
    }
    bytes
}

fn fresh_retirement(member: &File, dataset: DatasetId, root: TreeRoot, expected: &BTreeMap<u64, Allocation>) -> Result<()> {
    let mut frame = [0; FRAME_BYTES];
    let mut count = 0;
    let mut stack = vec![root.expected(dataset, Tree::Retirement)];
    let mut reads = 0;
    while let Some(page) = stack.pop() {
        reads += 1;
        if reads > 9 { return Err(refusal("selected arena retirement exceeds verification budget")); }
        member.read_exact_at(&mut frame, page_offset(page.reference)?)
            .map_err(|error| refusal(format!("read selected arena retirement: {error}")))?;
        let source = page.verify(&frame).map_err(|error| refusal(format!("verify selected arena retirement: {error:?}")))?;
        stack.extend(source.children());
        for row in source.leaves() {
            let grain = u64::from_le_bytes(row[8..16].try_into().expect("retirement row width"));
            if !expected.get(&grain).is_some_and(|&a| row == retirement_row(grain, a)) {
                return Err(refusal("selected arena retirement contradicts the admitted graph"));
            }
            count += 1;
        }
    }
    if count != expected.len() { return Err(refusal("selected arena retirement rows are incomplete")); }
    Ok(())
}

#[must_use = "execute and collect this unique Pool publication"]
pub struct Publication {
    permit: Permit,
    publisher: tidefs_local_member::overwrite_selector::Publisher,
    member: File,
    _custody: File,
    identity: Identity,
    geometry: Geometry,
    predecessor: Choice,
    root: Root,
    retired: BTreeMap<u64, Allocation>,
    sequence: u64,
    slots: Vec<u64>,
    edit: Mutation,
}

// A lost completion must not leave the owner indefinitely authorizing work
// from a predecessor whose selector may already have changed.
struct Permit {
    owner: std::sync::Arc<std::sync::atomic::AtomicBool>,
    collected: bool,
}

impl Drop for Permit {
    fn drop(&mut self) {
        if !self.collected { self.owner.store(true, std::sync::atomic::Ordering::Release); }
    }
}

enum Mutation {
    Cut { mkdir: Option<Arc<Mkdir>>, writes: [Option<Overwrite>; MAX_WRITES] },
    Retire { grain: u64, allocation: Allocation },
}

pub(super) struct Mkdir {
    key: InodeKey,
    child: Inode,
    before: [u8; 104],
    parent: Inode,
}

struct Overwrite {
    index: usize,
    mapping: MappingKey,
    old: Locator,
    placed: Locator,
    before: Allocation,
    old_inode: [u8; 104],
    inode: Inode,
    fold: Option<(u64, Allocation)>,
}

impl Overwrite {
    fn edit_pages(&self) -> usize {
        OVERWRITE_PAGES - 1 + self.fold.map_or(0, |_| FOLD_PAGES)
    }

    fn stage(&self, plan: &mut Plan<'_>, root: &mut Root, generation: u64) -> Result<()> {
        let Self { mapping, old, placed, before, old_inode, inode, fold, .. } = self;
        let stage_error = |error| refusal(format!("stage arena publication: {error}"));
        // Remove before inserting, so even repeated edits fit the funded
        // retirement tree. Each fold names a different predecessor grain.
        if let Some((grain, allocation)) = *fold {
            stage_retirement(plan, root, grain, allocation)?;
        }
        let after = Allocation { death: generation, ..*before };
        let allocated = Allocation { birth: placed.birth, introduced: generation, death: 0 };
        root.inode = edit::change(plan, root.inode, root.dataset, Tree::Inode, Some(old_inode), &inode_row(mapping.0, inode)).map_err(stage_error)?;
        root.logical = edit::change(plan, root.logical, root.dataset, Tree::LogicalGrain, Some(&logical_row((*mapping, *old))), &logical_row((*mapping, *placed))).map_err(stage_error)?;
        let previous = range_row(old.grain, *before);
        let retired = range_row(old.grain, after);
        let inserted = range_row(placed.grain, allocated);
        root.physical = if root.physical.level == 0 {
            edit::replace_and_insert_physical_leaf(plan, root.physical, root.dataset, &previous, &retired, &inserted)
        } else {
            edit::change(plan, root.physical, root.dataset, Tree::PhysicalGrain, Some(&previous), &retired)
                .and_then(|next| edit::change(plan, next, root.dataset, Tree::PhysicalGrain, None, &inserted))
        }.map_err(stage_error)?;
        root.retirement = edit::change(plan, root.retirement, root.dataset, Tree::Retirement, None, &retirement_row(old.grain, after)).map_err(stage_error)?;
        Ok(())
    }
}

struct Selected {
    choice: Choice,
    root: Root,
    pages: BTreeMap<u64, (ArenaRef, Box<[u8; FRAME_BYTES]>)>,
    replaced: BTreeSet<u64>,
}

#[must_use = "collect this result before acknowledging or reusing storage"]
pub struct Published {
    work: Publication,
    result: Result<Selected>,
}

impl Publication {
    /// The control executor receives the only selector writer. It never
    /// owns live admission, read pins, or permission to issue placements.
    pub fn run(mut self) -> Published {
        let result = self.select();
        Published { work: self, result }
    }

    fn select(&mut self) -> Result<Selected> {
        let old = self.publisher.head().map_err(|error| refusal(format!("arena publication fenced: {error:?}")))?;
        if old.choice() != self.predecessor { return Err(refusal("arena selector differs from its owner")); }
        let member = &self.member;
        let geometry = self.geometry;
        let mut root = self.root;
        let mut frame = [0; FRAME_BYTES];
        member.read_exact_at(&mut frame, page_offset(self.predecessor.root)?)
            .map_err(|error| refusal(format!("read arena predecessor root: {error}")))?;
        if Root::verify(self.identity, geometry, self.predecessor, &frame).ok() != Some(root) {
            return Err(refusal("verify arena predecessor root"));
        }
        fresh_retirement(member, root.dataset, root.retirement, &self.retired)?;
        let generation = self.predecessor.generation.checked_add(1).ok_or_else(|| refusal("arena generation exhausted"))?;
        let epoch = self.predecessor.root.epoch;
        let mut choice = Choice { generation, root: ArenaRef { slot: 0, epoch, sequence: 0, digest: [0; 32] }, predecessor: old.tag() };
        let mut plan = Plan { member, epoch, sequence: &mut self.sequence,
            slots: std::mem::take(&mut self.slots).into_iter(), staged: BTreeMap::new(), replaced: BTreeSet::new() };
        let stage_error = |error| refusal(format!("stage arena publication: {error}"));
        let mut bodies = [None; MAX_WRITES];
        match &self.edit {
            Mutation::Cut { mkdir, writes } => {
                if let Some(edit) = mkdir {
                    root.namespace = stage_name(&mut plan, root.dataset, root.namespace,
                        Name { inode: edit.key, name: &edit.child.name })?;
                    root.inode = edit::change(&mut plan, root.inode, root.dataset, Tree::Inode,
                        Some(&edit.before), &inode_row(ROOT_INODE, &edit.parent)).map_err(stage_error)?;
                    root.inode = edit::change(&mut plan, root.inode, root.dataset, Tree::Inode,
                        None, &inode_row(edit.key, &edit.child)).map_err(stage_error)?;
                }
                for (body, write) in bodies.iter_mut().zip(writes) {
                    if let Some(write) = write {
                        write.stage(&mut plan, &mut root, generation)?;
                        *body = Some(write.placed);
                    }
                }
            }
            Mutation::Retire { grain, allocation } => stage_retirement(&mut plan, &mut root, *grain, *allocation)?,
        }
        stage_root(&mut plan, &mut choice, self.identity, geometry, root)?;
        let Plan { staged, mut replaced, .. } = plan;
        // Intermediate staged pages from successive edits in one tree cannot
        // be selected. Keep their slots reserved until the plan is complete.
        for (reference, frame) in staged.values().filter(|(r, _)| !replaced.contains(&r.slot)) {
            member.write_all_at(frame.as_slice(), page_offset(*reference)?)
                .map_err(|error| refusal(format!("stage arena publication: {error}")))?;
        }
        self.publisher.publish(choice, |_| {
            use tidefs_local_member::overwrite_selector::Error;
            let mut observed = [0; FRAME_BYTES];
            for (reference, frame) in staged.values().filter(|(r, _)| !replaced.contains(&r.slot)) {
                member.read_exact_at(&mut observed, Geometry::page_offset(reference.slot).ok_or(Error::UnverifiedClosure)?)?;
                if observed != **frame { return Err(Error::UnverifiedClosure); }
            }
            let mut bodies = bodies.into_iter().flatten();
            if let Some(first) = bodies.next() {
                let mut bytes = vec![0; GRAIN_BYTES as usize];
                for locator in std::iter::once(first).chain(bodies) {
                    member.read_exact_at(&mut bytes, geometry.data_offset(locator.grain).ok_or(Error::UnverifiedClosure)?)?;
                    if *blake3::hash(&bytes).as_bytes() != locator.digest { return Err(Error::UnverifiedClosure); }
                }
            }
            Ok(())
        }).map_err(|error| refusal(format!("select arena update: {error:?}")))?;
        replaced.insert(self.predecessor.root.slot);
        Ok(Selected { choice, root, pages: staged, replaced })
    }
}

impl Writer {
    /// Recheck selected durability metadata even when no dirty grants
    /// remain. An acknowledged overwrite was already selected and sealed.
    pub fn verify_sync(&self) -> Result<()> {
        self.check_transport()?;
        if self.pending_mkdir.is_some() { return Err(refusal("arena mkdir is not selected")); }
        self.publisher_head()?;
        let root = self.member.read_root(self.choice)
            .map_err(|error| refusal(format!("verify arena sync root: {error:?}")))?;
        if root != self.state.root { return Err(refusal("arena sync root differs from its owner")); }
        fresh_retirement(self.member.member(), root.dataset, root.retirement, &self.retirement_rows())
    }

    fn retirement_rows(&self) -> BTreeMap<u64, Allocation> {
        self.state.retired.iter().map(|&grain| (grain, self.state.ranges[&grain])).collect()
    }

    fn begin_publication(&mut self, pages: usize, edit: Mutation) -> Result<Publication> {
        self.check_transport()?;
        let old = self.publisher_head()?;
        if old.choice() != self.choice { return Err(refusal("arena selector differs from its owner")); }
        let slots: Vec<_> = (0..ARENA_SLOTS).filter(|slot| !self.state.pages.contains_key(slot)).take(pages).collect();
        if slots.len() != pages { return Err(refusal("insufficient arena metadata credit")); }
        let retired = self.retirement_rows();
        let member = self.member.member().try_clone().map_err(|error| refusal(format!("retain arena member: {error}")))?;
        let custody = self.member.retain_member_io()?;
        // Metadata and foreground births share a single sequence. Reserve
        // the complete interval before admitting a disjoint data transfer.
        let sequence = self.next_sequence;
        self.next_sequence = sequence.checked_add(pages as u64).ok_or_else(|| refusal("arena sequence exhausted"))?;
        let publisher = self.member.publisher.take().expect("checked publisher head");
        Ok(Publication { permit: Permit { owner: self.owner.clone(), collected: false }, publisher, member, _custody: custody,
            identity: self.member.identity(), geometry: self.member.geometry(), predecessor: self.choice,
            root: self.state.root, retired, sequence, slots, edit,
        })
    }

    /// Select one empty root child and only the exact, already collected writes.
    pub fn begin_mkdir(&mut self, name: &[u8], mode: u32, uid: u32, gid: u32, now: i64,
        ready: &[Option<(MappingKey, Locator, i64)>])
        -> std::result::Result<(InodeKey, Publication), MkdirError> {
        let edit = self.make_mkdir(name, mode, uid, gid, now)?;
        let key = edit.key;
        let work = self.begin_cut(Some(Arc::new(edit)), ready).map_err(MkdirError::Io)?;
        Ok((key, work))
    }

    /// Fund the exact edit without changing the selected namespace. Reads of
    /// the namespace stay on this overlay until the matching cut is collected.
    pub fn reserve_mkdir(&mut self, name: &[u8], mode: u32, uid: u32, gid: u32, now: i64)
        -> std::result::Result<InodeKey, MkdirError> {
        let edit = self.make_mkdir(name, mode, uid, gid, now)?;
        let key = edit.key;
        self.pending_mkdir = Some(Arc::new(edit));
        Ok(key)
    }

    pub fn visible_mkdir(&self) -> Option<(InodeKey, &Inode, &Inode)> {
        self.pending_mkdir.as_ref().map(|edit| (edit.key, &edit.child, &edit.parent))
    }

    fn make_mkdir(&self, name: &[u8], mode: u32, uid: u32, gid: u32, now: i64)
        -> std::result::Result<Mkdir, MkdirError> {
        use MkdirError::*;
        if name.is_empty() || name.len() > u8::MAX as usize || name == b"." || name == b".."
            || name.iter().any(|&byte| matches!(byte, 0 | b'/')) {
            return Err(Invalid);
        }
        if self.publication_in_flight() { return Err(Busy); }
        self.check_transport().map_err(Io)?;
        let live = &self.state.live;
        let old_parent = live.root_inode.as_ref().ok_or(Unsupported)?;
        if self.pending_mkdir.as_ref().is_some_and(|edit| edit.child.name == name)
            || live.inodes.values().any(|inode| inode.name == name) { return Err(Exists); }
        if self.pending_mkdir.is_some() { return Err(Busy); }
        if live.inodes.len() >= NAME_LIMIT || !self.preserves_held_writes(MKDIR_PAGES) {
            return Err(NoSpace);
        }
        // No unlink or rename in this carrier. Increasing inode numbers
        // keep directory iteration cookies stable across an append.
        let ino = live.inodes.last_key_value().map_or(1, |(key, _)| key.0)
            .checked_add(1).ok_or(NoSpace)?;
        let key = InodeKey(ino, 1);
        let child = Inode { name: name.into(), mode: 0o040000 | (mode & 0o777), size: 0, uid, gid,
            nlink: 2, data_version: 1, metadata_version: 1, times_ns: [now; 4], subtree_revision: 1 };
        let before = inode_row(ROOT_INODE, old_parent);
        let mut parent = old_parent.clone();
        parent.nlink += 1;
        parent.metadata_version = parent.metadata_version.checked_add(1).ok_or(NoSpace)?;
        parent.subtree_revision = parent.subtree_revision.checked_add(1).ok_or(NoSpace)?;
        parent.times_ns[1] = now;
        parent.times_ns[2] = now;
        Ok(Mkdir { key, child, before, parent })
    }

    /// Transfer the single publisher with a bounded exact overwrite edit.
    pub fn begin_overwrite(&mut self, mapping: MappingKey, placed: Locator, changed_ns: i64) -> Result<Publication> {
        self.begin_overwrites(&[Some((mapping, placed, changed_ns))])
    }

    /// Transfer one finite cut of exact placed grants and any reserved mkdir.
    pub fn begin_overwrites(&mut self, ready: &[Option<(MappingKey, Locator, i64)>]) -> Result<Publication> {
        self.begin_cut(self.pending_mkdir.clone(), ready)
    }

    fn begin_cut(&mut self, mkdir: Option<Arc<Mkdir>>,
        ready: &[Option<(MappingKey, Locator, i64)>]) -> Result<Publication> {
        if ready.len() > MAX_WRITES || ready.iter().flatten().count() > self.window.limit() {
            return Err(refusal("arena cut exceeds the write window"));
        }
        let mut writes: [Option<Overwrite>; MAX_WRITES] = std::array::from_fn(|_| None);
        // A wide, mostly free member can fill its retirement tree before
        // running low on free grains. Leave a full window of row credit.
        let aim_to_fold = self.free.len() < self.window.limit() as u64
            || self.state.retired.len() >= super::RETIREMENT_LIMIT - self.window.limit();
        let mut folds = self.eligible_retirements();
        let mut pages = if mkdir.is_some() { MKDIR_PAGES } else { 1 };
        for (index, item) in ready.iter().copied().enumerate() {
            let Some((mapping, placed, changed_ns)) = item else { continue; };
            if writes.iter().flatten().any(|write| write.mapping.0 == mapping.0) {
                return Err(refusal("duplicate inode in arena write cut"));
            }
            // Return selected retirement credit only after collection.
            let fold = if aim_to_fold { folds.next() } else { None };
            let write = self.overwrite_edit(mapping, placed, changed_ns, fold)?;
            pages += write.edit_pages();
            writes[index] = Some(write);
        }
        if pages == 1 { return Err(refusal("empty arena write cut")); }
        drop(folds);
        let has_mkdir = mkdir.is_some();
        let work = self.begin_publication(pages, Mutation::Cut { mkdir, writes })?;
        self.mkdir_in_flight = has_mkdir;
        Ok(work)
    }

    fn overwrite_edit(&self, mapping: MappingKey, placed: Locator, changed_ns: i64,
        fold: Option<(u64, Allocation)>) -> Result<Overwrite> {
        let index = self.placed_index(mapping, placed)?;
        let grant = self.pending[index].as_ref().expect("matched reservation").grant;
        if self.state.live.mappings.get(&mapping) != Some(&grant.predecessor) || self.state.ranges.contains_key(&placed.grain) {
            return Err(refusal("arena overwrite predecessor or range changed"));
        }
        let before = *self.state.ranges.get(&grant.predecessor.grain)
            .ok_or_else(|| refusal("arena overwrite predecessor allocation missing"))?;
        let inode = self.state.live.inodes.get(&mapping.0).ok_or_else(|| refusal("arena overwrite inode missing"))?;
        let old_inode = inode_row(mapping.0, inode);
        let mut inode = inode.clone();
        inode.data_version = inode.data_version.checked_add(1).ok_or_else(|| refusal("arena inode version exhausted"))?;
        inode.metadata_version = inode.metadata_version.checked_add(1).ok_or_else(|| refusal("arena inode version exhausted"))?;
        inode.subtree_revision = inode.subtree_revision.checked_add(1).ok_or_else(|| refusal("arena inode revision exhausted"))?;
        inode.times_ns[1] = changed_ns;
        inode.times_ns[2] = changed_ns;
        Ok(Overwrite { index, mapping, old: grant.predecessor, placed, before, old_inode, inode, fold })
    }

    fn eligible_retirements(&self) -> impl Iterator<Item = (u64, Allocation)> + '_ {
        self.state.retired.iter().filter_map(|&grain| {
            let range = self.state.ranges.get(&grain)?;
            (!self.state.retained.as_ref().is_some_and(|view| range.covers(view.generation))
                && !self.reads.iter().flatten().any(|pin| pin.locator.grain == grain && pin.locator.birth == range.birth))
                .then_some((grain, *range))
        })
    }

    /// Charge one eligible exact retirement, without yet returning its grain.
    pub fn begin_retirement(&mut self) -> Result<Option<Publication>> {
        if self.pending_mkdir.is_some() { return Ok(None); }
        let Some((grain, retired)) = self.eligible_retirements().next() else { return Ok(None); };
        if !self.preserves_held_writes(0) { return Ok(None); }
        self.begin_publication(DRAIN_PAGES, Mutation::Retire { grain, allocation: retired }).map(Some)
    }

    /// A successful control completion is the only transition that can
    /// install a new head or return replaced metadata and retired grains.
    pub fn finish_publication(&mut self, done: Published) -> Result<Option<FreedGrain>> {
        let Publication { mut permit, publisher, predecessor, edit, _custody, .. } = done.work;
        if !std::sync::Arc::ptr_eq(&self.owner, &permit.owner) || self.member.publisher.is_some()
            || self.choice != predecessor
        { return Err(refusal("arena publication result does not belong to this transition")); }
        self.member.publisher = Some(publisher);
        permit.collected = true;
        let selected = done.result.inspect_err(|_| {
            if matches!(edit, Mutation::Cut { mkdir: Some(_), .. }) || self.pending.iter().flatten()
                .any(|pending| matches!(pending.state, PlacementState::Placed { visible: true, .. })) {
                // A failed selection cannot roll back a view a reader may
                // already have consumed.

                self.owner.store(true, std::sync::atomic::Ordering::Release);
            }
        })?;
        let generation = selected.choice.generation;
        // Pins hold physical locators, not metadata nodes. Retained metadata
        // roots are independent and continue to protect their shared slots.
        for &slot in &selected.replaced {
            if !self.state.retained_slots.contains(&slot) { self.state.pages.remove(&slot); }
        }
        self.state.pages.extend(selected.pages.into_iter().filter(|(slot, _)| !selected.replaced.contains(slot))
            .map(|(slot, (r, _))| (slot, r)));
        self.choice = selected.choice;
        self.state.root = selected.root;
        match edit {
            Mutation::Cut { mkdir, writes } => {
                let mut freed = None;
                for write in writes.into_iter().flatten() {
                    freed = self.install_overwrite(write, generation).or(freed);
                }
                if let Some(mkdir) = mkdir {
                    self.mkdir_in_flight = false;
                    self.pending_mkdir = None;
                    let Mkdir { key, child, parent, .. } = Arc::into_inner(mkdir).expect("collected single mkdir");
                    self.state.live.inodes.insert(key, child);
                    self.state.live.root_inode = Some(parent);
                    return Ok(None);
                }
                Ok(freed)
            }
            Mutation::Retire { grain, .. } => {
                Ok(Some(self.release_retirement(grain)))
            }
        }
    }

    fn install_overwrite(&mut self, write: Overwrite, generation: u64) -> Option<FreedGrain> {
        let Overwrite { index, mapping, old, placed, before, inode, fold, .. } = write;
        self.pending[index] = None;
        self.state.live.inodes.insert(mapping.0, inode);
        self.state.live.mappings.insert(mapping, placed);
        self.state.ranges.insert(old.grain, Allocation { death: generation, ..before });
        self.state.ranges.insert(placed.grain, Allocation { birth: placed.birth, introduced: generation, death: 0 });
        self.state.retired.insert(old.grain);
        fold.map(|(grain, _)| self.release_retirement(grain))
    }

    fn release_retirement(&mut self, grain: u64) -> FreedGrain {
        self.state.retired.remove(&grain);
        let _allocation = self.state.ranges.remove(&grain).expect("selected retirement allocation");
        assert!(self.free.insert(grain));
        FreedGrain {
            #[cfg(any(test, target_os = "linux"))]
            grain,
            #[cfg(target_os = "linux")]
            birth: _allocation.birth,
            #[cfg(target_os = "linux")]
            generation: self.choice.generation,
            #[cfg(target_os = "linux")]
            owner: Arc::clone(&self.owner),
        }
    }

    #[cfg(test)]
    pub fn select_overwrite(&mut self, mapping: MappingKey, placed: Locator, changed_ns: i64) -> Result<()> {
        let done = self.begin_overwrite(mapping, placed, changed_ns)?.run();
        self.finish_publication(done).map(|_| ())
    }

    #[cfg(test)]
    pub fn select_retirement(&mut self) -> Result<Option<u64>> {
        let Some(work) = self.begin_retirement()? else { return Ok(None); };
        self.finish_publication(work.run()).map(|result| result.map(|freed| freed.grain))
    }
}

fn stage_retirement(plan: &mut Plan<'_>, root: &mut Root, grain: u64, allocation: Allocation) -> Result<()> {
    let error = |error| refusal(format!("stage arena retirement: {error}"));
    root.retirement = edit::remove(plan, root.retirement, root.dataset, Tree::Retirement, &retirement_row(grain, allocation)).map_err(error)?;
    root.physical = edit::remove(plan, root.physical, root.dataset, Tree::PhysicalGrain,
        &range_row(grain, allocation)).map_err(error)?;
    Ok(())
}

fn stage_name(plan: &mut Plan<'_>, dataset: DatasetId, index: ArenaRef, name: Name<'_>) -> Result<ArenaRef> {
    let error = |e| refusal(format!("stage arena names: {e:?}"));
    let mut index_frame = [0; FRAME_BYTES];
    plan.read(index, &mut index_frame)?;
    let mut edges: Vec<_> = verify_name_index(dataset, index, &index_frame).map_err(error)?.collect();
    let position = edges.partition_point(|edge| edge.first <= name.name).saturating_sub(1);
    let old = edges[position];
    let mut leaf_frame = [0; FRAME_BYTES];
    plan.read(old.leaf, &mut leaf_frame)?;
    let mut names: Vec<_> = verify_name_range(dataset, old, edges.get(position + 1).map(|e| e.first),
        edges.len() > 1, &leaf_frame).map_err(error)?.collect();
    let insertion = names.binary_search_by(|row| row.name.cmp(name.name)).err()
        .ok_or_else(|| refusal("arena namespace predecessor already contains name"))?;
    names.insert(insertion, name);
    let out = &mut [0; FRAME_BYTES];
    let mut stage_leaf = |rows: &[Name<'_>]| {
        let leaf = encode_name_leaf(dataset, plan.allocate()?, rows, out).map_err(error)?;
        plan.stage(leaf, out)?;
        Ok::<_, crate::ImportError>(leaf)
    };
    if names.len() > NAME_LEAF_LIMIT {
        let (left, right) = names.split_at(NAME_SPLIT);
        edges[position] = NameEdge { first: left[0].name, leaf: stage_leaf(left)? };
        edges.insert(position + 1, NameEdge { first: right[0].name, leaf: stage_leaf(right)? });
    } else {
        edges[position] = NameEdge { first: names[0].name, leaf: stage_leaf(&names)? };
    }
    let next = encode_name_index(dataset, plan.allocate()?, &edges, out).map_err(error)?;
    plan.stage(next, out)?;
    plan.replaced(old.leaf);
    plan.replaced(index);
    Ok(next)
}

fn stage_root(plan: &mut Plan<'_>, choice: &mut Choice, identity: tidefs_canonical_frame::overwrite_arena::Identity, geometry: Geometry, root: Root) -> Result<()> {
    let mut frame = [0; FRAME_BYTES];
    choice.root = plan.allocate()?;
    choice.root = root.encode(identity, geometry, *choice, &mut frame).map_err(|error| refusal(format!("encode arena root: {error:?}")))?;
    plan.stage(choice.root, &frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{CONTROL_FLOOR, WRITE_PAGES};
    use crate::overwrite_arena::{admit, seed::create_disposable};

    #[test]
    fn split_cannot_spend_either_held_overwrite() {
        for extra in [0, 1] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("member");
            let locks = dir.path().join("locks");
            let id = Identity { pool: [1; 16], member: [2; 16] };
            let secret = [4; 32];
            create_disposable(&path, "arena-qa-grant-credit", id, DatasetId([3; 16]), &secret, 4).unwrap();
            let mut admission = Some(admit(&path, &locks, id, false).unwrap());
            let mut writer = Writer::start(&mut admission, &secret).unwrap();
            for i in 0..12 {
                let mut name = [b'a'; 255];
                name[253] = b'A' + i;
                let (_, work) = writer.begin_mkdir(&name, 0o750, 42, 43, 456, &[]).unwrap();
                writer.finish_publication(work.run()).unwrap();
            }
            let before = writer.choice;
            let preferred = writer.state.live.mappings.clone();
            let free_pages = 2 * WRITE_PAGES + CONTROL_FLOOR + MKDIR_PAGES - 1 + extra;
            // Charge synthetic non-reachable occupancy in the allocator only.
            // Both write grants and all selected media stay real.
            for slot in 0..ARENA_SLOTS {
                if writer.state.pages.len() == ARENA_SLOTS as usize - free_pages { break; }
                writer.state.pages.entry(slot).or_insert(before.root);
            }
            let mappings = [(InodeKey(2, 1), 0), (InodeKey(3, 1), 0)];
            let writes = mappings.map(|mapping| writer.reserve(mapping,
                vec![mapping.0.0 as u8; GRAIN_BYTES as usize].into()).unwrap().unwrap());
            assert!(writer.free.is_empty());
            let placed = writes.map(|write| writer.collect(write.run()).unwrap().unwrap());
            let ready = std::array::from_fn::<_, 2, _>(|i| Some((mappings[i], placed[i], 789)));
            let dir_name = [b'z'; 255];
            let edit = writer.begin_mkdir(&dir_name, 0o750, 42, 43, 789, &ready);
            assert_eq!(writer.choice, before);
            assert_eq!(writer.state.live.mappings, preferred);
            if extra == 0 {
                assert!(matches!(edit, Err(MkdirError::NoSpace)));
                assert_eq!(writer.publisher_head().unwrap().choice(), before);
                for (mapping, replacement) in mappings.into_iter().zip(placed) {
                    writer.select_overwrite(mapping, replacement, 999).unwrap();
                    assert!(writer.preserves_held_writes(0));
                }
            } else {
                let (_, work) = edit.unwrap();
                // No reclaim is eligible in this seed. Both writes use
                // their own edit credit and share the namespace root.
                assert_eq!(work.slots.len(), MKDIR_PAGES + 2 * (OVERWRITE_PAGES - 1));
                writer.finish_publication(work.run()).unwrap();
                assert_eq!(writer.choice.generation, before.generation + 1);
                assert!(writer.pending.iter().all(Option::is_none));
                assert!(writer.preserves_held_writes(0));
            }
            writer.export().unwrap();
            let member = admit(&path, &locks, id, true).unwrap();
            let state = member.inspect_metadata(&secret).unwrap().state;
            assert_eq!(state.live.inodes.values().any(|inode| inode.name == dir_name), extra == 1);
            assert_eq!(state.retained.as_ref().unwrap().files.mappings, preferred);
            for (mapping, replacement) in mappings.into_iter().zip(placed) {
                assert_eq!(state.live.mappings[&mapping], replacement);
            }
            member.export().unwrap();
        }
    }

    #[test]
    fn reserved_mkdir_credit_survives_two_body_grants() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        let locks = dir.path().join("locks");
        let id = Identity { pool: [1; 16], member: [2; 16] };
        let secret = [4; 32];
        create_disposable(&path, "arena-qa-reserved-mkdir", id, DatasetId([3; 16]), &secret, 4).unwrap();
        let mut admission = Some(admit(&path, &locks, id, false).unwrap());
        let mut writer = Writer::start(&mut admission, &secret).unwrap();
        let before = writer.choice;
        let pages = writer.state.pages.clone();
        let available = MKDIR_PAGES + CONTROL_FLOOR + 2 * WRITE_PAGES - 1;
        // Only the allocator occupancy is synthetic. The selected root,
        // member, directories, whole-grain placements and cut are real.
        for slot in 0..ARENA_SLOTS {
            if writer.state.pages.len() == ARENA_SLOTS as usize - available { break; }
            writer.state.pages.entry(slot).or_insert(before.root);
        }
        let key = writer.reserve_mkdir(b"pending", 0o750, 42, 43, 456).unwrap();
        assert_eq!(writer.visible_mkdir().unwrap().0, key);
        assert!(!writer.state.live.inodes.contains_key(&key));
        assert!(writer.verify_sync().is_err());
        let [a, b] = [(InodeKey(2, 1), 0), (InodeKey(3, 1), 0)];
        let body = || vec![0xec; GRAIN_BYTES as usize].into();
        let write_a = writer.reserve(a, body()).unwrap().unwrap();
        assert!(writer.reserve(b, body()).unwrap().is_none());
        let slot = *writer.state.pages.keys().find(|slot| !pages.contains_key(slot)).unwrap();
        writer.state.pages.remove(&slot);
        let write_b = writer.reserve(b, body()).unwrap().unwrap();
        let ready = [(a, write_a), (b, write_b)].map(|(mapping, write)| {
            Some((mapping, writer.collect(write.run()).unwrap().unwrap(), 789))
        });
        assert_eq!(writer.choice, before);
        assert!(writer.preserves_held_writes(0));
        let work = writer.begin_overwrites(&ready).unwrap();
        assert!(work.slots.iter().all(|slot| !pages.contains_key(slot)));
        assert_eq!(writer.visible_mkdir().unwrap().0, key);
        writer.finish_publication(work.run()).unwrap();
        assert!(writer.visible_mkdir().is_none());
        assert_eq!(writer.choice.generation, before.generation + 1);
        assert_eq!(writer.state.live.inodes[&key].times_ns, [456; 4]);
        writer.verify_sync().unwrap();
        writer.export().unwrap();
    }

    #[test]
    fn last_grant_in_four_body_cut_cannot_select_a_partial_view() {
        use crate::overwrite_arena::seed::create_fixture;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        let locks = dir.path().join("locks");
        let id = Identity { pool: [1; 16], member: [2; 16] };
        let secret = [4; 32];
        create_fixture(&path, "arena-qa-four-grants", id, DatasetId([3; 16]), &secret, 16, true).unwrap();
        let mut admission = Some(admit(&path, &locks, id, false).unwrap());
        let mut writer = Writer::start_with_window(&mut admission, &secret, super::super::WriteWindow::Four).unwrap();
        let old = writer.choice;
        let predecessor = writer.state.live.mappings.clone();
        let occupied = writer.state.pages.clone();
        let funded = MKDIR_PAGES + CONTROL_FLOOR + MAX_WRITES * WRITE_PAGES;
        for slot in 0..ARENA_SLOTS {
            if writer.state.pages.len() == ARENA_SLOTS as usize - funded + 1 { break; }
            writer.state.pages.entry(slot).or_insert(old.root);
        }
        let bytes = || vec![0xec; GRAIN_BYTES as usize].into();
        writer.reserve_mkdir(b"pending", 0o750, 42, 43, 456).unwrap();
        let ready = std::array::from_fn::<_, MAX_WRITES, _>(|index| {
            let mapping = (InodeKey(index as u64 + 2, 1), 0);
            if index == 3 {
                // The fourth grant would exceed metadata credit by one page.
                assert!(writer.reserve(mapping, bytes()).unwrap().is_none());
                let slot = *writer.state.pages.keys().find(|slot| !occupied.contains_key(slot)).unwrap();
                writer.state.pages.remove(&slot);
            }
            let work = writer.reserve(mapping, bytes()).unwrap().unwrap();
            let placed = writer.collect(work.run()).unwrap().unwrap();
            writer.expose_placed(mapping, placed).unwrap();
            Some((mapping, placed, 789))
        });
        assert!(writer.preserves_held_writes(0));
        assert!(writer.reserve((InodeKey(2, 1), 0), bytes()).unwrap().is_none());
        let last = ready.last().unwrap().unwrap().1;
        writer.member.member().write_all_at(&[0x72], writer.member.geometry().data_offset(last.grain).unwrap()).unwrap();
        let work = writer.begin_overwrites(&ready).unwrap();
        assert_eq!(work.slots.len(), MKDIR_PAGES + MAX_WRITES * (OVERWRITE_PAGES - 1));
        assert!(writer.finish_publication(work.run()).is_err());
        assert_eq!(writer.choice, old);
        assert!(writer.verify_sync().is_err());
        writer.export().unwrap();
        let member = admit(&path, &locks, id, true).unwrap();
        let state = member.inspect_metadata(&secret).unwrap().state;
        assert_eq!(state.live.mappings, predecessor);
        assert_eq!(state.retained.unwrap().files.mappings, predecessor);
        assert!(!state.live.inodes.values().any(|inode| inode.name == b"pending"));
        member.export().unwrap();
    }

    #[test]
    fn mkdir_uses_neither_the_control_floor_nor_retained_pages() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        let locks = dir.path().join("locks");
        let id = Identity { pool: [1; 16], member: [2; 16] };
        let dataset = DatasetId([3; 16]);
        let secret = [4; 32];
        create_disposable(&path, "arena-qa-mkdir-credit", id, dataset, &secret, 4).unwrap();
        let mut admission = Some(admit(&path, &locks, id, false).unwrap());
        let mut writer = Writer::start(&mut admission, &secret).unwrap();
        let initial = writer.choice;
        let namespace = writer.state.root.namespace;
        let pages = writer.state.pages.clone();
        let free = writer.free.clone();
        // Synthetic occupancy is reservation-only state. No fake frames
        // are reachable from the selected root, or written to the member.
        for slot in 0..ARENA_SLOTS {
            if writer.state.pages.len() == ARENA_SLOTS as usize + 1 - MKDIR_PAGES - CONTROL_FLOOR {
                break;
            }
            writer.state.pages.entry(slot).or_insert(initial.root);
        }
        assert!(matches!(writer.begin_mkdir(b"child", 0o750, 42, 43, 456, &[]), Err(MkdirError::NoSpace)));
        assert_eq!(writer.choice, initial);
        assert_eq!(writer.publisher_head().unwrap().choice(), initial);
        assert!(writer.state.live.inodes.values().all(|inode| inode.name != b"child"));
        let slot = *writer.state.pages.keys().find(|slot| !pages.contains_key(slot)).unwrap();
        writer.state.pages.remove(&slot);
        let (key, work) = writer.begin_mkdir(b"child", 0o750, 42, 43, 456, &[]).unwrap();
        assert_eq!(work.slots.len(), MKDIR_PAGES);
        assert!(work.slots.iter().all(|slot| !writer.state.pages.contains_key(slot)));
        assert_eq!(ARENA_SLOTS as usize - writer.state.pages.len() - work.slots.len(), CONTROL_FLOOR);
        assert!(writer.reserve((InodeKey(2, 1), 0), vec![0; GRAIN_BYTES as usize].into()).unwrap().is_none());
        assert_eq!(writer.choice, initial);
        assert!(writer.state.live.inodes.get(&key).is_none());
        writer.finish_publication(work.run()).unwrap();
        assert_eq!(writer.free, free);
        writer.export().unwrap();

        let member = admit(&path, &locks, id, true).unwrap();
        let state = member.inspect_metadata(&secret).unwrap().state;
        assert_ne!(state.root.namespace, namespace);
        assert!(state.retained_slots.contains(&namespace.slot));
        let child = &state.live.inodes[&key];
        assert_eq!((&child.name[..], child.mode, child.uid, child.gid, child.nlink, child.times_ns),
            (&b"child"[..], 0o040750, 42, 43, 2, [456; 4]));
        let retained = state.retained.as_ref().unwrap();
        assert_eq!(retained.files.root_inode.as_ref().unwrap().nlink, 2);
        assert_eq!(state.live.root_inode.as_ref().unwrap().nlink, 3);
        assert!(!retained.files.inodes.contains_key(&key));
        assert_eq!(retained.files.mappings, state.live.mappings);
        member.export().unwrap();
    }
}
