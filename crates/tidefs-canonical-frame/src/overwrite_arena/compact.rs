// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable compact checkpoint wire and replay. No production label, import,
//! or writer calls this format. An exact selector must name the first read.

use super::{
    root::{decode_reference as read_reference, write_reference},
    ArenaRef, Choice, Identity,
};
use crate::{DatasetId, FRAME_BYTES};

pub const MAX_GRAINS: usize = 256;
pub const CHECKPOINT_PAGES: usize = 4;
pub const DELTAS: usize = 7;
pub const BANK_PAGES: usize = CHECKPOINT_PAGES + DELTAS;
pub const VIEW_SLOT: u64 = (2 * BANK_PAGES) as u64;
const HEADER: usize = 128;
const PART: usize = FRAME_BYTES - HEADER;
const HEAD: &[u8; 8] = b"TIDECPC1";
const LEAF: &[u8; 8] = b"TIDECPP1";
const DELTA: &[u8; 8] = b"TIDECPD1";
const VIEW: &[u8; 8] = b"TIDECPV1";

pub type Frame = [u8; FRAME_BYTES];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Envelope,
    Reference,
    Graph,
    Edit,
}

type Result<T> = core::result::Result<T, Error>;

#[derive(Clone, Copy)]
pub struct Format {
    identity: Identity,
    dataset: DatasetId,
    grains: usize,
}

/// The fixture has fixed mappings alpha:0, alpha:1, beta:0, in that order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Locator {
    pub grain: u64,
    pub epoch: u64,
    pub sequence: u64,
    pub digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Allocation {
    pub epoch: u64,
    pub sequence: u64,
    pub introduced: u64,
    pub death: u64,
}

impl Allocation {
    fn covers(self, generation: u64, locator: Locator) -> bool {
        self.epoch == locator.epoch
            && self.sequence == locator.sequence
            && self.introduced <= generation
            && (self.death == 0 || generation < self.death)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Inode {
    // This fixture advances data, metadata and subtree versions together.
    pub version: u64,
    pub changed_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Retained {
    pub generation: u64,
    pub mappings: [Locator; 3],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct State {
    pub view: ArenaRef,
    pub inodes: [Inode; 2],
    pub mappings: [Locator; 3],
    pub allocations: [Allocation; MAX_GRAINS],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Replace {
    pub old: Locator,
    pub new: Locator,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Edit {
    pub first: u64,
    pub old_inode: Inode,
    pub changed_ns: u64,
    pub replace: [Option<Replace>; 2],
    // Only retirements present before the edit may be reclaimed.
    pub reclaim: [Option<Locator>; 2],
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    super::u64_at(bytes, offset)
}
fn put(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}
fn read_locator(bytes: &[u8]) -> Locator {
    Locator {
        grain: u64_at(bytes, 0),
        epoch: u64_at(bytes, 8),
        sequence: u64_at(bytes, 16),
        digest: bytes[24..56].try_into().unwrap(),
    }
}
fn write_locator(bytes: &mut [u8], locator: Locator) {
    put(bytes, 0, locator.grain);
    put(bytes, 8, locator.epoch);
    put(bytes, 16, locator.sequence);
    bytes[24..56].copy_from_slice(&locator.digest);
}

fn digest(frame: &Frame) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(b"TIDEFS:disposable-compact-frame:v1\0");
    hash.update(frame);
    *hash.finalize().as_bytes()
}

fn index(slot: u64) -> Result<usize> {
    if slot >= VIEW_SLOT {
        return Err(Error::Reference);
    }
    let n = slot as usize % BANK_PAGES;
    if (1..CHECKPOINT_PAGES).contains(&n) {
        return Err(Error::Reference);
    }
    Ok(if n == 0 { 0 } else { n - CHECKPOINT_PAGES + 1 })
}

impl Format {
    pub fn new(identity: Identity, dataset: DatasetId, grains: usize) -> Result<Self> {
        if identity.pool == [0; 16]
            || identity.member == [0; 16]
            || dataset.0 == [0; 16]
            || !(3..=MAX_GRAINS).contains(&grains)
        {
            return Err(Error::Envelope);
        }
        Ok(Self {
            identity,
            dataset,
            grains,
        })
    }

    /// Separate selector authentication from every existing arena image.
    pub fn selector_key(self, key: &[u8; 32]) -> [u8; 32] {
        *blake3::keyed_hash(key, b"TIDEFS:disposable-compact-selector:v1\0").as_bytes()
    }

    fn write(
        self,
        kind: &[u8; 8],
        generation: u64,
        reference: ArenaRef,
        body: &[u8],
        frame: &mut Frame,
    ) -> ArenaRef {
        frame.fill(0);
        frame[..8].copy_from_slice(kind);
        frame[8..24].copy_from_slice(&self.identity.pool);
        frame[24..40].copy_from_slice(&self.identity.member);
        frame[40..56].copy_from_slice(&self.dataset.0);
        put(frame, 56, reference.slot);
        put(frame, 64, reference.epoch);
        put(frame, 72, reference.sequence);
        put(frame, 80, generation);
        put(frame, 88, self.grains as u64);
        put(frame, 96, body.len() as u64);
        frame[HEADER..HEADER + body.len()].copy_from_slice(body);
        ArenaRef {
            digest: digest(frame),
            ..reference
        }
    }

    fn read<'a>(
        self,
        kind: &[u8; 8],
        reference: ArenaRef,
        generation: u64,
        frame: &'a Frame,
    ) -> Result<&'a [u8]> {
        let len = u64_at(frame, 96);
        if &frame[..8] != kind
            || frame[8..24] != self.identity.pool
            || frame[24..40] != self.identity.member
            || frame[40..56] != self.dataset.0
            || u64_at(frame, 56) != reference.slot
            || u64_at(frame, 64) != reference.epoch
            || u64_at(frame, 72) != reference.sequence
            || u64_at(frame, 80) != generation
            || u64_at(frame, 88) != self.grains as u64
            || len > PART as u64
            || frame[104..HEADER].iter().any(|&b| b != 0)
            || frame[HEADER + len as usize..].iter().any(|&b| b != 0)
            || digest(frame) != reference.digest
        {
            return Err(Error::Envelope);
        }
        Ok(&frame[HEADER..HEADER + len as usize])
    }

    pub fn encode_view(
        self,
        view: Retained,
        reference: ArenaRef,
        frame: &mut Frame,
    ) -> Result<ArenaRef> {
        if reference.slot != VIEW_SLOT
            || view.generation == 0
            || reference.epoch == 0
            || reference.epoch > view.generation
            || reference.sequence == 0
        {
            return Err(Error::Reference);
        }
        let mut bytes = [0; 168];
        for (row, loc) in bytes.chunks_exact_mut(56).zip(view.mappings) {
            write_locator(row, loc);
        }
        Ok(self.write(VIEW, view.generation, reference, &bytes, frame))
    }

    fn decode_view(self, reference: ArenaRef, frame: &Frame) -> Result<Retained> {
        let generation = u64_at(frame, 80);
        let body = self.read(VIEW, reference, generation, frame)?;
        if body.len() != 168 || generation == 0 || reference.epoch > generation {
            return Err(Error::Graph);
        }
        Ok(Retained {
            generation,
            mappings: core::array::from_fn(|i| read_locator(&body[i * 56..])),
        })
    }

    fn validate(
        self,
        state: &State,
        view: Retained,
        generation: u64,
        authority: ArenaRef,
    ) -> Result<()> {
        if authority.epoch == 0
            || authority.epoch > generation
            || state.view.slot != VIEW_SLOT
            || !state.view.precedes(authority)
            || view.generation >= generation
            || state.allocations[self.grains..]
                .iter()
                .any(|r| *r != Allocation::default())
            || state
                .inodes
                .iter()
                .any(|inode| inode.version == 0 || inode.version > generation)
        {
            return Err(Error::Graph);
        }
        for (locs, at) in [
            (state.mappings, generation),
            (view.mappings, view.generation),
        ] {
            for (i, loc) in locs.into_iter().enumerate() {
                if loc.grain >= self.grains as u64
                    || loc.epoch == 0
                    || loc.sequence == 0
                    || !state.allocations[loc.grain as usize].covers(at, loc)
                    || locs[..i].iter().any(|other| other.grain == loc.grain)
                {
                    return Err(Error::Graph);
                }
            }
        }
        let mut births = [(0, 0); MAX_GRAINS];
        let mut used = 0;
        for (grain, row) in state.allocations[..self.grains].iter().copied().enumerate() {
            if row == Allocation::default() {
                continue;
            }
            if row.epoch == 0
                || row.sequence == 0
                || row.epoch > row.introduced
                || row.introduced > generation
                || (row.epoch, row.sequence) == (state.view.epoch, state.view.sequence)
                || (row.epoch, row.sequence) >= (authority.epoch, authority.sequence)
                || (row.death != 0 && (row.death <= row.introduced || row.death > generation))
                || (row.death == 0 && !state.mappings.iter().any(|m| m.grain == grain as u64))
                || (row.introduced <= view.generation
                    && (row.death == 0 || row.death > view.generation)
                    && !view.mappings.iter().any(|m| m.grain == grain as u64))
            {
                return Err(Error::Graph);
            }
            births[used] = (row.epoch, row.sequence);
            used += 1;
        }
        births[..used].sort_unstable();
        if births[..used].windows(2).any(|p| p[0] == p[1]) {
            return Err(Error::Graph);
        }
        for i in 0..3 {
            for j in 0..3 {
                if state.mappings[i].grain == view.mappings[j].grain
                    && (i != j || state.mappings[i] != view.mappings[j])
                {
                    return Err(Error::Graph);
                }
            }
        }
        Ok(())
    }
}

const STATE_FIXED: usize = 2 * 16 + 3 * 56;
const STATE_CAP: usize = STATE_FIXED + MAX_GRAINS * 32;
const CHECKPOINT_LINKS: usize = 4 * 56;
const EDIT_BYTES: usize = 56 + 8 + 16 + 8 + 8 + 2 * 112 + 8 + 2 * 56;
const _: () = assert!(CHECKPOINT_LINKS + STATE_CAP.div_ceil(CHECKPOINT_PAGES) <= PART);

impl Format {
    fn bounds(self, page: usize) -> core::ops::Range<usize> {
        let len = STATE_FIXED + self.grains * 32;
        page * len / CHECKPOINT_PAGES..(page + 1) * len / CHECKPOINT_PAGES
    }

    pub fn encode_checkpoint(
        self,
        choice: Choice,
        state: &State,
        view: Retained,
    ) -> Result<[Frame; CHECKPOINT_PAGES]> {
        self.validate(state, view, choice.generation, choice.root)?;
        self.serialize_checkpoint(choice, state)
    }

    /// Check the edit and encode its new checkpoint in one operation. Only
    /// the state returned by `apply` for this exact choice reaches the
    /// serializer. Callers with an arbitrary state use `encode_checkpoint`.
    pub fn fold_edit(
        self,
        choice: Choice,
        previous: ArenaRef,
        before: &State,
        view: Retained,
        edit: Edit,
    ) -> Result<(State, [Frame; CHECKPOINT_PAGES])> {
        let state = self.apply(choice, previous, before, view, edit)?;
        let frames = self.serialize_checkpoint(choice, &state)?;
        Ok((state, frames))
    }

    /// Fold two ordered, disjoint edits into one checkpoint in the other
    /// bank. Each tuple names an exclusive birth ceiling reserved for that
    /// edit at admission. Neither edit has its own selectable generation.
    pub fn fold_pair(
        self,
        choice: Choice,
        previous: ArenaRef,
        before: &State,
        view: Retained,
        [(first_end, first), (second_end, second)]: [(u64, Edit); 2],
    ) -> Result<(State, [Frame; CHECKPOINT_PAGES])> {
        let root = choice.root;
        let bank = BANK_PAGES as u64;
        if index(root.slot)? != 0
            || root.slot / bank == previous.slot / bank
            || root.epoch != previous.epoch
            || (first.first == 2) == (second.first == 2)
            || !(previous.sequence < first_end && first_end < second_end)
            || second_end != root.sequence
        {
            return Err(Error::Edit);
        }
        index(previous.slot)?;
        let older = choice.generation.checked_sub(1).ok_or(Error::Edit)?;
        self.validate(before, view, older, previous)?;
        let mut after = before.clone();
        self.apply_edit(
            choice,
            (previous.sequence, first_end),
            before,
            &mut after,
            view,
            first,
        )?;
        self.apply_edit(choice, (first_end, second_end), before, &mut after, view, second)?;
        self.validate(&after, view, choice.generation, root)?;
        let frames = self.serialize_checkpoint(choice, &after)?;
        Ok((after, frames))
    }

    fn serialize_checkpoint(
        self,
        choice: Choice,
        state: &State,
    ) -> Result<[Frame; CHECKPOINT_PAGES]> {
        let root = choice.root;
        if index(root.slot)? != 0 {
            return Err(Error::Reference);
        }
        let mut bytes = [0; STATE_CAP];
        for (row, inode) in bytes[..32].chunks_exact_mut(16).zip(state.inodes) {
            put(row, 0, inode.version);
            put(row, 8, inode.changed_ns);
        }
        for (row, loc) in bytes[32..STATE_FIXED]
            .chunks_exact_mut(56)
            .zip(state.mappings)
        {
            write_locator(row, loc);
        }
        for (row, allocation) in bytes[STATE_FIXED..]
            .chunks_exact_mut(32)
            .zip(state.allocations)
        {
            put(row, 0, allocation.epoch);
            put(row, 8, allocation.sequence);
            put(row, 16, allocation.introduced);
            put(row, 24, allocation.death);
        }
        let mut frames = [[0; FRAME_BYTES]; CHECKPOINT_PAGES];
        let first = self.bounds(0);
        let mut head = [0; PART];
        write_reference(&mut head, state.view);
        for (page, frame) in frames.iter_mut().enumerate().skip(1) {
            let part = ArenaRef {
                slot: root.slot + page as u64,
                ..root
            };
            let part = self.write(
                LEAF,
                choice.generation,
                part,
                &bytes[self.bounds(page)],
                frame,
            );
            write_reference(&mut head[page * 56..], part);
        }
        head[CHECKPOINT_LINKS..CHECKPOINT_LINKS + first.len()].copy_from_slice(&bytes[first]);
        self.write(
            HEAD,
            choice.generation,
            root,
            &head[..CHECKPOINT_LINKS + self.bounds(0).len()],
            &mut frames[0],
        );
        Ok(frames)
    }

    /// Use the same digest in the setup fixture and the selecting record.
    pub fn reference(self, location: ArenaRef, frame: &Frame) -> ArenaRef {
        ArenaRef {
            digest: digest(frame),
            ..location
        }
    }

    fn read_checkpoint<E: From<Error>>(
        self,
        root: ArenaRef,
        generation: u64,
        head: &Frame,
        read: &mut impl FnMut(u64) -> core::result::Result<Frame, E>,
    ) -> core::result::Result<(State, Retained), E> {
        let head = self.read(HEAD, root, generation, head)?;
        let first = self.bounds(0);
        if head.len() != CHECKPOINT_LINKS + first.len() {
            return Err(Error::Envelope.into());
        }
        let view = read_reference(head);
        if view.slot != VIEW_SLOT {
            return Err(Error::Reference.into());
        }
        let mut pack = [0; STATE_CAP];
        pack[first].copy_from_slice(&head[CHECKPOINT_LINKS..]);
        for page in 1..CHECKPOINT_PAGES {
            let part = read_reference(&head[page * 56..]);
            if part.slot != root.slot + page as u64
                || part.epoch != root.epoch
                || part.sequence != root.sequence
            {
                return Err(Error::Reference.into());
            }
            let frame = read(part.slot)?;
            let bytes = self.read(LEAF, part, generation, &frame)?;
            let range = self.bounds(page);
            if bytes.len() != range.len() {
                return Err(Error::Envelope.into());
            }
            pack[range].copy_from_slice(bytes);
        }
        let state = State {
            view,
            inodes: core::array::from_fn(|i| Inode {
                version: u64_at(&pack, i * 16),
                changed_ns: u64_at(&pack, i * 16 + 8),
            }),
            mappings: core::array::from_fn(|i| read_locator(&pack[32 + i * 56..])),
            allocations: core::array::from_fn(|i| {
                let offset = STATE_FIXED + i * 32;
                Allocation {
                    epoch: u64_at(&pack, offset),
                    sequence: u64_at(&pack, offset + 8),
                    introduced: u64_at(&pack, offset + 16),
                    death: u64_at(&pack, offset + 24),
                }
            }),
        };
        let retained = self.decode_view(view, &read(view.slot)?)?;
        self.validate(&state, retained, generation, root)?;
        Ok((state, retained))
    }

    fn preceding(self, previous: ArenaRef, next: ArenaRef) -> Result<()> {
        let offset = index(next.slot)?;
        let stride = if offset == 1 {
            CHECKPOINT_PAGES as u64
        } else {
            1
        };
        if offset == 0
            || next.slot.checked_sub(stride) != Some(previous.slot)
            || next.epoch != previous.epoch
            || next.sequence <= previous.sequence
        {
            return Err(Error::Reference);
        }
        Ok(())
    }

    pub fn encode_delta(
        self,
        choice: Choice,
        previous: ArenaRef,
        edit: Edit,
        frame: &mut Frame,
    ) -> Result<ArenaRef> {
        self.preceding(previous, choice.root)?;
        let [Some(first), second] = edit.replace else {
            return Err(Error::Edit);
        };
        if edit.reclaim[0].is_none() && edit.reclaim[1].is_some() {
            return Err(Error::Edit);
        }
        let mut body = [0; EDIT_BYTES];
        write_reference(&mut body, previous);
        put(&mut body, 56, edit.first);
        put(&mut body, 64, edit.old_inode.version);
        put(&mut body, 72, edit.old_inode.changed_ns);
        put(&mut body, 80, edit.changed_ns);
        put(&mut body, 88, 1 + u64::from(second.is_some()));
        for (i, pair) in [Some(first), second]
            .into_iter()
            .enumerate()
            .filter_map(|(i, pair)| pair.map(|p| (i, p)))
        {
            write_locator(&mut body[96 + i * 112..], pair.old);
            write_locator(&mut body[152 + i * 112..], pair.new);
        }
        put(&mut body, 320, edit.reclaim.iter().flatten().count() as u64);
        for (i, loc) in edit.reclaim.into_iter().flatten().enumerate() {
            write_locator(&mut body[328 + i * 56..], loc);
        }
        Ok(self.write(DELTA, choice.generation, choice.root, &body, frame))
    }

    fn read_delta(
        self,
        reference: ArenaRef,
        generation: u64,
        frame: &Frame,
    ) -> Result<(ArenaRef, Edit)> {
        let body = self.read(DELTA, reference, generation, frame)?;
        if body.len() != EDIT_BYTES {
            return Err(Error::Envelope);
        }
        let previous = read_reference(body);
        self.preceding(previous, reference)?;
        let (width, reclaim) = (u64_at(body, 88), u64_at(body, 320));
        if !(1..=2).contains(&width)
            || reclaim > 2
            || body[96 + width as usize * 112..320].iter().any(|&b| b != 0)
            || body[328 + reclaim as usize * 56..].iter().any(|&b| b != 0)
        {
            return Err(Error::Edit);
        }
        Ok((
            previous,
            Edit {
                first: u64_at(body, 56),
                old_inode: Inode {
                    version: u64_at(body, 64),
                    changed_ns: u64_at(body, 72),
                },
                changed_ns: u64_at(body, 80),
                replace: core::array::from_fn(|i| {
                    (i < width as usize).then(|| Replace {
                        old: read_locator(&body[96 + i * 112..]),
                        new: read_locator(&body[152 + i * 112..]),
                    })
                }),
                reclaim: core::array::from_fn(|i| {
                    (i < reclaim as usize).then(|| read_locator(&body[328 + i * 56..]))
                }),
            },
        ))
    }

    /// Materialize an edit against the exact predecessor. Prove provider
    /// and pin clearance at live admission; those facts are not on disk.
    pub fn apply(
        self,
        choice: Choice,
        previous: ArenaRef,
        before: &State,
        view: Retained,
        edit: Edit,
    ) -> Result<State> {
        let older = choice.generation.checked_sub(1).ok_or(Error::Edit)?;
        self.validate(before, view, older, previous)?;
        self.apply_verified(choice, previous, before, view, edit)
    }

    fn apply_verified(
        self,
        choice: Choice,
        previous: ArenaRef,
        before: &State,
        view: Retained,
        edit: Edit,
    ) -> Result<State> {
        let mut after = before.clone();
        if choice.root.epoch != previous.epoch || choice.root.sequence <= previous.sequence {
            return Err(Error::Edit);
        }
        self.apply_edit(
            choice,
            (previous.sequence, choice.root.sequence),
            before,
            &mut after,
            view,
            edit,
        )?;
        self.validate(&after, view, choice.generation, choice.root)?;
        Ok(after)
    }

    fn apply_edit(
        self,
        choice: Choice,
        (birth_floor, birth_ceiling): (u64, u64),
        before: &State,
        after: &mut State,
        view: Retained,
        edit: Edit,
    ) -> Result<()> {
        let [Some(first), second] = edit.replace else {
            return Err(Error::Edit);
        };
        if edit.first >= 3 || (second.is_some() && edit.first != 0) {
            return Err(Error::Edit);
        }
        let start = edit.first as usize;
        let inode = usize::from(start == 2);
        if before.inodes[inode] != edit.old_inode {
            return Err(Error::Edit);
        }
        for (i, pair) in [Some(first), second].into_iter().flatten().enumerate() {
            let new = pair.new;
            if before.mappings[start + i] != pair.old
                || pair.old.grain >= self.grains as u64
                || new.grain >= self.grains as u64
                || new.epoch != choice.root.epoch
                || new.sequence <= birth_floor
                || new.sequence >= birth_ceiling
                || before.allocations[new.grain as usize] != Allocation::default()
                || after.allocations[new.grain as usize] != Allocation::default()
            {
                return Err(Error::Edit);
            }
            after.allocations[pair.old.grain as usize].death = choice.generation;
            after.allocations[new.grain as usize] = Allocation {
                epoch: new.epoch,
                sequence: new.sequence,
                introduced: choice.generation,
                death: 0,
            };
            after.mappings[start + i] = new;
        }
        for loc in edit.reclaim.into_iter().flatten() {
            if loc.grain >= self.grains as u64 || loc.digest != [0; 32] {
                return Err(Error::Edit);
            }
            let (old, pending) = (
                before.allocations[loc.grain as usize],
                &mut after.allocations[loc.grain as usize],
            );
            if (old.epoch, old.sequence) != (loc.epoch, loc.sequence)
                || old.death == 0
                || old != *pending
                || old.covers(view.generation, loc)
            {
                return Err(Error::Edit);
            }
            *pending = Allocation::default();
        }
        after.inodes[inode] = Inode {
            version: edit.old_inode.version.checked_add(1).ok_or(Error::Edit)?,
            changed_ns: edit.changed_ns,
        };
        Ok(())
    }

    /// Read only the winning checkpoint and its exact, contiguous prefix.
    /// A failed read is terminal. Callers must verify final payloads.
    pub fn replay<E: From<Error>>(
        self,
        choice: Choice,
        mut read: impl FnMut(u64) -> core::result::Result<Frame, E>,
    ) -> core::result::Result<(State, Retained), E> {
        let depth = index(choice.root.slot)?;
        let mut tail = [None; DELTAS];
        let mut tip = choice.root;
        let mut generation = choice.generation;
        for slot in tail[..depth].iter_mut().rev() {
            let (previous, edit) = self.read_delta(tip, generation, &read(tip.slot)?)?;
            *slot = Some((
                Choice {
                    generation,
                    root: tip,
                    predecessor: [0; 32],
                },
                previous,
                edit,
            ));
            generation = generation.checked_sub(1).ok_or(Error::Graph)?;
            tip = previous;
        }
        let (mut state, retained) =
            self.read_checkpoint(tip, generation, &read(tip.slot)?, &mut read)?;
        for (choice, previous, edit) in tail.into_iter().flatten() {
            state = self.apply_verified(choice, previous, &state, retained, edit)?;
        }
        Ok((state, retained))
    }
}

#[cfg(test)]
#[path = "checkpoint_group_tests.rs"]
mod checkpoint_group_tests;
