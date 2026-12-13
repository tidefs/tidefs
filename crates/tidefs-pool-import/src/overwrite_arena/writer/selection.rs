// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Select one completed overwrite or one eligible retirement under the Pool owner.

use super::{edit::{self, Staging}, Locator, MappingKey, PlacementState, Writer, CONTROL_FLOOR, WRITE_PAGES};
use crate::overwrite_arena::{refusal, Allocation, Inode, Result};
use std::{collections::{BTreeMap, BTreeSet}, fs::File, os::unix::fs::FileExt};
use tidefs_canonical_frame::{
    overwrite_arena::{page::Tree, root::{Root, TreeRoot}, view::InodeKey, ArenaRef, Choice, Geometry, ARENA_SLOTS, GRAIN_BYTES},
    DatasetId, FRAME_BYTES,
};

const DRAIN_PAGES: usize = CONTROL_FLOOR - 1;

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

fn fresh_retirement(member: &File, dataset: DatasetId, root: TreeRoot, expected: &BTreeSet<u64>, ranges: &BTreeMap<u64, Allocation>) -> Result<()> {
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
            if !expected.contains(&grain) || !ranges.get(&grain).is_some_and(|&a| row == retirement_row(grain, a)) {
                return Err(refusal("selected arena retirement contradicts the admitted graph"));
            }
            count += 1;
        }
    }
    if count != expected.len() { return Err(refusal("selected arena retirement rows are incomplete")); }
    Ok(())
}

impl Writer {
    /// Recheck selected durability metadata even when no dirty grants
    /// remain. An acknowledged overwrite was already selected and sealed.
    pub fn verify_sync(&self) -> Result<()> {
        self.check_transport()?;
        let root = self.member.read_root(self.choice)
            .map_err(|error| refusal(format!("verify arena sync root: {error:?}")))?;
        if root != self.state.root { return Err(refusal("arena sync root differs from its owner")); }
        fresh_retirement(self.member.member(), root.dataset, root.retirement, &self.state.retired, &self.state.ranges)
    }

    fn prepare_plan(&mut self, pages: usize) -> Result<(Choice, Plan<'_>)> {
        self.check_transport()?;
        let old = self.member.publisher.as_ref().ok_or_else(|| refusal("no arena publisher"))?.head()
            .map_err(|error| refusal(format!("arena publication fenced: {error:?}")))?;
        if old.choice() != self.choice { return Err(refusal("arena selector differs from its owner")); }
        let observed = self.member.read_root(self.choice)
            .map_err(|error| refusal(format!("verify arena predecessor root: {error:?}")))?;
        if observed != self.state.root { return Err(refusal("arena predecessor root differs from its owner")); }
        let generation = self.choice.generation.checked_add(1).ok_or_else(|| refusal("arena generation exhausted"))?;
        let epoch = self.choice.root.epoch;
        let slots: Vec<_> = (0..ARENA_SLOTS).filter(|slot| !self.state.pages.contains_key(slot)).take(pages).collect();
        if slots.len() != pages { return Err(refusal("insufficient arena metadata credit")); }
        let choice = Choice { generation, root: ArenaRef { slot: 0, epoch, sequence: 0, digest: [0; 32] }, predecessor: old.tag() };
        Ok((choice, Plan { member: self.member.member(), epoch, sequence: &mut self.next_sequence,
            slots: slots.into_iter(), staged: BTreeMap::new(), replaced: BTreeSet::new() }))
    }

    fn install(&mut self, choice: Choice, root: Root, staged: BTreeMap<u64, (ArenaRef, Box<[u8; FRAME_BYTES]>)>, mut replaced: BTreeSet<u64>, body: Option<Locator>) -> Result<()> {
        let member = self.member.member().try_clone().map_err(|error| refusal(format!("retain arena member: {error}")))?;
        // Intermediate staged pages from successive edits in one tree cannot
        // be selected. Keep their slots reserved until the plan is complete.
        for (reference, frame) in staged.values().filter(|(r, _)| !replaced.contains(&r.slot)) {
            member.write_all_at(frame.as_slice(), page_offset(*reference)?)
                .map_err(|error| refusal(format!("stage arena publication: {error}")))?;
        }
        let geometry = self.member.geometry();
        self.member.publisher.as_mut().expect("prepared under an admitted publisher").publish(choice, |_| {
            use tidefs_local_member::overwrite_selector::Error;
            let mut observed = [0; FRAME_BYTES];
            for (reference, frame) in staged.values().filter(|(r, _)| !replaced.contains(&r.slot)) {
                member.read_exact_at(&mut observed, Geometry::page_offset(reference.slot).ok_or(Error::UnverifiedClosure)?)?;
                if observed != **frame { return Err(Error::UnverifiedClosure); }
            }
            if let Some(locator) = body {
                let mut bytes = vec![0; GRAIN_BYTES as usize];
                member.read_exact_at(&mut bytes, geometry.data_offset(locator.grain).ok_or(Error::UnverifiedClosure)?)?;
                if *blake3::hash(&bytes).as_bytes() != locator.digest { return Err(Error::UnverifiedClosure); }
            }
            Ok(())
        }).map_err(|error| refusal(format!("select arena update: {error:?}")))?;
        replaced.insert(self.choice.root.slot);
        // No read tickets can pin metadata yet. The immutable retained view
        // is the only other metadata root; shared slots remain protected.
        for &slot in &replaced {
            if !self.state.retained_slots.contains(&slot) { self.state.pages.remove(&slot); }
        }
        self.state.pages.extend(staged.into_iter().filter(|(slot, _)| !replaced.contains(slot)).map(|(slot, (r, _))| (slot, r)));
        self.choice = choice;
        self.state.root = root;
        Ok(())
    }

    /// Select a successful transfer. Only this operation can make the new
    /// body reachable and the old body eligible for a later retirement.
    pub fn select_overwrite(&mut self, mapping: MappingKey, placed: Locator, changed_ns: i64) -> Result<()> {
        let index = self.pending.iter().position(|entry| entry.as_ref().is_some_and(|entry|
            entry.grant.mapping == mapping && entry.grant.birth == placed.birth && entry.grant.grain == placed.grain
            && matches!(entry.state, PlacementState::Placed(digest) if digest == placed.digest)))
            .ok_or_else(|| refusal("arena sync does not match a completed placement"))?;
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
        let mut root = self.state.root;
        fresh_retirement(self.member.member(), root.dataset, root.retirement, &self.state.retired, &self.state.ranges)?;
        let identity = self.member.identity();
        let geometry = self.member.geometry();
        let (mut choice, mut plan) = self.prepare_plan(WRITE_PAGES)?;
        let after = Allocation { death: choice.generation, ..before };
        let allocated = Allocation { birth: placed.birth, introduced: choice.generation, death: 0 };
        let stage_error = |error| refusal(format!("stage arena overwrite: {error}"));
        root.inode = edit::change(&mut plan, root.inode, root.dataset, Tree::Inode, Some(&old_inode), &inode_row(mapping.0, &inode)).map_err(stage_error)?;
        root.logical = edit::change(&mut plan, root.logical, root.dataset, Tree::LogicalGrain, Some(&logical_row((mapping, grant.predecessor))), &logical_row((mapping, placed))).map_err(stage_error)?;
        root.physical = edit::change(&mut plan, root.physical, root.dataset, Tree::PhysicalGrain, Some(&range_row(grant.predecessor.grain, before)), &range_row(grant.predecessor.grain, after)).map_err(stage_error)?;
        root.physical = edit::change(&mut plan, root.physical, root.dataset, Tree::PhysicalGrain, Some(&row::<48>(&[placed.grain])), &range_row(placed.grain, allocated)).map_err(stage_error)?;
        root.retirement = edit::change(&mut plan, root.retirement, root.dataset, Tree::Retirement, None, &retirement_row(grant.predecessor.grain, after)).map_err(stage_error)?;
        stage_root(&mut plan, &mut choice, identity, geometry, root)?;
        let Plan { staged, replaced, .. } = plan;
        self.install(choice, root, staged, replaced, Some(placed))?;
        self.pending[index] = None;
        self.state.live.inodes.insert(mapping.0, inode);
        self.state.live.mappings.insert(mapping, placed);
        self.state.ranges.insert(grant.predecessor.grain, after);
        self.state.ranges.insert(placed.grain, allocated);
        self.state.retired.insert(grant.predecessor.grain);
        Ok(())
    }

    /// Select one free transition before returning its exact grain to the
    /// allocator. A live READ ticket protects the same birth until collection.
    pub fn select_retirement(&mut self) -> Result<Option<u64>> {
        let Some((grain, retired)) = self.state.retired.iter().find_map(|&grain| {
            let range = self.state.ranges.get(&grain)?;
            (!self.state.retained.as_ref().is_some_and(|view| range.covers(view.generation))
                && !self.reads.iter().flatten().any(|pin| pin.locator.grain == grain && pin.locator.birth == range.birth))
                .then_some((grain, *range))
        }) else { return Ok(None); };
        let outstanding = self.pending.iter().flatten().count();
        if ARENA_SLOTS as usize - self.state.pages.len() < outstanding * WRITE_PAGES + CONTROL_FLOOR { return Ok(None); }
        let mut root = self.state.root;
        fresh_retirement(self.member.member(), root.dataset, root.retirement, &self.state.retired, &self.state.ranges)?;
        let identity = self.member.identity();
        let geometry = self.member.geometry();
        let (mut choice, mut plan) = self.prepare_plan(DRAIN_PAGES)?;
        let stage_error = |error| refusal(format!("stage arena retirement: {error}"));
        root.retirement = edit::remove(&mut plan, root.retirement, root.dataset, Tree::Retirement, &retirement_row(grain, retired)).map_err(stage_error)?;
        root.physical = edit::change(&mut plan, root.physical, root.dataset, Tree::PhysicalGrain, Some(&range_row(grain, retired)), &row::<48>(&[grain])).map_err(stage_error)?;
        stage_root(&mut plan, &mut choice, identity, geometry, root)?;
        let Plan { staged, replaced, .. } = plan;
        self.install(choice, root, staged, replaced, None)?;
        self.state.retired.remove(&grain);
        self.state.ranges.remove(&grain);
        self.free.insert(grain);
        Ok(Some(grain))
    }
}

fn stage_root(plan: &mut Plan<'_>, choice: &mut Choice, identity: tidefs_canonical_frame::overwrite_arena::Identity, geometry: Geometry, root: Root) -> Result<()> {
    let mut frame = [0; FRAME_BYTES];
    choice.root = plan.allocate()?;
    choice.root = root.encode(identity, geometry, *choice, &mut frame).map_err(|error| refusal(format!("encode arena root: {error:?}")))?;
    plan.stage(choice.root, &frame)
}
