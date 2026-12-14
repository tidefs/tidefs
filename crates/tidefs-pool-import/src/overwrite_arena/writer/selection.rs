// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Select one completed overwrite or one eligible retirement under the Pool owner.

use super::{edit::{self, Staging}, Locator, MappingKey, Writer, CONTROL_FLOOR, FOLD_PAGES, OUTSTANDING, OVERWRITE_PAGES, RETIREMENT_LIMIT, WRITE_PAGES};
use crate::overwrite_arena::{refusal, Allocation, Inode, Result};
use std::{collections::{BTreeMap, BTreeSet}, fs::File, os::unix::fs::FileExt};
use tidefs_canonical_frame::{
    overwrite_arena::{page::Tree, root::{Root, TreeRoot}, view::InodeKey, ArenaRef, Choice, Geometry, Identity, ARENA_SLOTS, GRAIN_BYTES},
    DatasetId, FRAME_BYTES,
};

const DRAIN_PAGES: usize = FOLD_PAGES + 1;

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
    for (word, field) in bytes[16..32].chunks_exact_mut(4).zip([inode.mode, inode.uid, inode.gid, 1]) {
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

struct Overwrite {
    index: usize,
    mapping: MappingKey,
    old: Locator,
    placed: Locator,
    before: Allocation,
}

struct WriteEdit {
    grains: [Option<Overwrite>; OUTSTANDING],
    old_inode: [u8; 104],
    inode: Inode,
    folds: [Option<(u64, Allocation)>; OUTSTANDING],
}

enum Mutation {
    Write(Box<WriteEdit>),
    Retire { grain: u64, allocation: Allocation },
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
        #[cfg(target_os = "linux")]
        self.trace(b'U');
        let result = self.select();
        #[cfg(target_os = "linux")]
        self.trace(b'V');
        Published { work: self, result }
    }

    #[cfg(target_os = "linux")]
    fn trace(&self, phase: u8) {
        use crate::overwrite_arena::phase_trace::{mark, stamp};
        if let Mutation::Write(edit) = &self.edit {
            let t = stamp();
            for grain in edit.grains.iter().flatten() { mark(t, phase, self.identity.pool, grain.placed.birth); }
        }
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
        let mut bodies = [None; OUTSTANDING];
        match &self.edit {
            Mutation::Write(edit) => {
                // Consume old rows first; intermediate trees must fit too.
                for &(grain, allocation) in edit.folds.iter().flatten() {
                    stage_retirement(&mut plan, &mut root, grain, allocation)?;
                }
                let key = edit.grains[0].as_ref().expect("funded write").mapping.0;
                root.inode = edit::change(&mut plan, root.inode, root.dataset, Tree::Inode,
                    Some(&edit.old_inode), &inode_row(key, &edit.inode)).map_err(stage_error)?;
                for (body, Overwrite { mapping, old, placed, before, .. }) in bodies.iter_mut().zip(edit.grains.iter().flatten()) {
                    let after = Allocation { death: generation, ..*before };
                    let allocated = Allocation { birth: placed.birth, introduced: generation, death: 0 };
                    root.logical = edit::change(&mut plan, root.logical, root.dataset, Tree::LogicalGrain, Some(&logical_row((*mapping, *old))), &logical_row((*mapping, *placed))).map_err(stage_error)?;
                    root.physical = edit::change(&mut plan, root.physical, root.dataset, Tree::PhysicalGrain, Some(&range_row(old.grain, *before)), &range_row(old.grain, after)).map_err(stage_error)?;
                    root.physical = edit::change(&mut plan, root.physical, root.dataset, Tree::PhysicalGrain, Some(&row::<48>(&[placed.grain])), &range_row(placed.grain, allocated)).map_err(stage_error)?;
                    root.retirement = edit::change(&mut plan, root.retirement, root.dataset, Tree::Retirement, None, &retirement_row(old.grain, after)).map_err(stage_error)?;
                    *body = Some(*placed);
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
            if bodies[0].is_some() {
                let mut bytes = vec![0; GRAIN_BYTES as usize];
                for locator in bodies.into_iter().flatten() {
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

    /// Transfer the single publisher with a bounded exact overwrite edit.
    pub fn begin_overwrite(&mut self, mapping: MappingKey, placed: Locator, changed_ns: i64) -> Result<Publication> {
        self.begin_write(mapping, &[placed], changed_ns)
    }

    /// Select both receipts of one adjacent same-inode request, never a prefix.
    pub fn begin_pair(&mut self, start: MappingKey, placed: [Locator; 2], changed_ns: i64) -> Result<Publication> {
        self.begin_write(start, &placed, changed_ns)
    }

    fn begin_write(&mut self, start: MappingKey, placed: &[Locator], changed_ns: i64) -> Result<Publication> {
        let count = placed.len();
        let mut grains = [None, None];
        let mut changed_ns = changed_ns;
        let mut pair_birth = None;
        for (i, &placed) in placed.iter().enumerate() {
            let mapping = (start.0, start.1.checked_add(i as u64).ok_or_else(|| refusal("arena ordinal exhausted"))?);
            let index = self.pending.iter().position(|entry| entry.as_ref().is_some_and(|entry|
                entry.grant.pair == (count == 2) && entry.grant.mapping == mapping && entry.locator() == Some(placed)))
                .ok_or_else(|| refusal("arena sync does not match a completed placement"))?;
            let reservation = self.pending[index].as_ref().expect("matched reservation");
            let grant = reservation.grant;
            if count == 2 {
                if let Some((epoch, serial)) = pair_birth {
                    if (epoch, serial + 1) != grant.birth { return Err(refusal("arena placement pair differs")); }
                }
                pair_birth = Some(grant.birth);
            }
            changed_ns = reservation.visible_at().unwrap_or(changed_ns);
            if self.state.live.mappings.get(&mapping) != Some(&grant.predecessor) || self.state.ranges.contains_key(&placed.grain) {
                return Err(refusal("arena overwrite predecessor or range changed"));
            }
            let before = *self.state.ranges.get(&grant.predecessor.grain)
                .ok_or_else(|| refusal("arena overwrite predecessor allocation missing"))?;
            grains[i] = Some(Overwrite { index, mapping, old: grant.predecessor, placed, before });
        }
        let inode = self.state.live.inodes.get(&start.0).ok_or_else(|| refusal("arena overwrite inode missing"))?;
        let old_inode = inode_row(start.0, inode);
        let mut inode = inode.clone();
        inode.data_version = inode.data_version.checked_add(1).ok_or_else(|| refusal("arena inode version exhausted"))?;
        inode.metadata_version = inode.metadata_version.checked_add(1).ok_or_else(|| refusal("arena inode version exhausted"))?;
        inode.subtree_revision = inode.subtree_revision.checked_add(1).ok_or_else(|| refusal("arena inode revision exhausted"))?;
        inode.times_ns[1] = changed_ns;
        inode.times_ns[2] = changed_ns;
        let pressure = self.free.len() < self.write_limit || self.state.retired.len() + self.write_limit >= RETIREMENT_LIMIT;
        let mut folds = [None, None];
        if pressure {
            for (slot, retired) in folds[..count].iter_mut().zip(self.eligible_retirements()) { *slot = Some(retired); }
        }
        let pages = OVERWRITE_PAGES + (count - 1) * 4 * edit::POINT_PAGES + folds.iter().flatten().count() * FOLD_PAGES;
        self.begin_publication(pages, Mutation::Write(Box::new(WriteEdit { grains, old_inode, inode, folds })))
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
        let Some((grain, retired)) = self.eligible_retirements().next() else { return Ok(None); };
        let outstanding = self.pending.iter().flatten().count();
        if ARENA_SLOTS as usize - self.state.pages.len() < outstanding * WRITE_PAGES + CONTROL_FLOOR { return Ok(None); }
        self.begin_publication(DRAIN_PAGES, Mutation::Retire { grain, allocation: retired }).map(Some)
    }

    /// A successful control completion is the only transition that can
    /// install a new head or return replaced metadata and retired grains.
    pub fn finish_publication(&mut self, done: Published) -> Result<Option<u64>> {
        let Publication { mut permit, publisher, predecessor, edit, _custody, .. } = done.work;
        if !std::sync::Arc::ptr_eq(&self.owner, &permit.owner) || self.member.publisher.is_some()
            || self.choice != predecessor
        { return Err(refusal("arena publication result does not belong to this transition")); }
        self.member.publisher = Some(publisher);
        permit.collected = true;
        let selected = done.result?;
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
            Mutation::Write(edit) => {
                let key = edit.grains[0].as_ref().expect("funded write").mapping.0;
                self.state.live.inodes.insert(key, edit.inode);
                for Overwrite { index, mapping, old, placed, before } in edit.grains.into_iter().flatten() {
                    self.pending[index] = None;
                    self.state.live.mappings.insert(mapping, placed);
                    self.state.ranges.insert(old.grain, Allocation { death: generation, ..before });
                    self.state.ranges.insert(placed.grain, Allocation { birth: placed.birth, introduced: generation, death: 0 });
                    self.state.retired.insert(old.grain);
                }
                for (grain, _) in edit.folds.into_iter().flatten() { self.release_retirement(grain); }
                Ok(edit.folds[0].map(|(grain, _)| grain))
            }
            Mutation::Retire { grain, .. } => {
                self.release_retirement(grain);
                Ok(Some(grain))
            }
        }
    }

    fn release_retirement(&mut self, grain: u64) {
        self.state.retired.remove(&grain);
        self.state.ranges.remove(&grain);
        self.free.insert(grain);
    }

    #[cfg(test)]
    pub fn select_overwrite(&mut self, mapping: MappingKey, placed: Locator, changed_ns: i64) -> Result<()> {
        let done = self.begin_overwrite(mapping, placed, changed_ns)?.run();
        self.finish_publication(done).map(|_| ())
    }

    #[cfg(test)]
    pub fn select_retirement(&mut self) -> Result<Option<u64>> {
        let Some(work) = self.begin_retirement()? else { return Ok(None); };
        self.finish_publication(work.run())
    }
}

fn stage_retirement(plan: &mut Plan<'_>, root: &mut Root, grain: u64, allocation: Allocation) -> Result<()> {
    let error = |error| refusal(format!("stage arena retirement: {error}"));
    root.retirement = edit::remove(plan, root.retirement, root.dataset, Tree::Retirement, &retirement_row(grain, allocation)).map_err(error)?;
    root.physical = edit::change(plan, root.physical, root.dataset, Tree::PhysicalGrain,
        Some(&range_row(grain, allocation)), &row::<48>(&[grain])).map_err(error)?;
    Ok(())
}

fn stage_root(plan: &mut Plan<'_>, choice: &mut Choice, identity: tidefs_canonical_frame::overwrite_arena::Identity, geometry: Geometry, root: Root) -> Result<()> {
    let mut frame = [0; FRAME_BYTES];
    choice.root = plan.allocate()?;
    choice.root = root.encode(identity, geometry, *choice, &mut frame).map_err(|error| refusal(format!("encode arena root: {error:?}")))?;
    plan.stage(choice.root, &frame)
}
