// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Format 1 single-member root descriptors. No mirror voting.
use super::{Error, FramePlacement, FreshMember, Layout, MemberIdentity, MemberReader, BLOCK};
use std::{fs::File, num::NonZeroU64, os::unix::fs::FileExt};
use tidefs_canonical_frame::root_history::{self, ChainError, PairError};
use tidefs_canonical_frame::root_wire::{self, slot_offset, Decoded, Descriptor, Reference, CHECKSUM};
#[cfg(test)]
use tidefs_canonical_frame::DatasetId;
use tidefs_canonical_frame::{FrameRef, FRAME_BYTES, MAX_PAYLOAD};

#[path = "root_redo.rs"]
mod redo;
pub(super) use redo::{read_repair, Seal, MAX_ROWS as REDO_MAX_ROWS};

type Sector = [u8; FRAME_BYTES];
type RootSide = [u8; 2 * FRAME_BYTES];

pub use tidefs_canonical_frame::root_wire::PoolTree;
use tidefs_canonical_frame::root_wire::ROLES;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RootSet {
    pub catalog: FramePlacement,
    pub allocator: FramePlacement,
    pub lifecycle: FramePlacement,
}
impl RootSet {
    pub(super) fn refs(self) -> [FramePlacement; 3] {
        [self.catalog, self.allocator, self.lifecycle]
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RootStamp {
    pub generation: NonZeroU64,
    pub digest: [u8; 32],
}
impl RootStamp {
    // Clocked namespace and block attachment require the same *whole* stamp.
    pub(super) fn confirm_exact(self, selected: Self) -> Result<(), Error> {
        if self == selected {
            Ok(())
        } else {
            Err(Error::RootStampMismatch)
        }
    }
}
/// Operator expectation for the selected member tip. The digest confirms the
/// recovered root; it never chooses an older slot with a matching digest.
#[derive(Clone, Copy, Debug, Default)]
pub struct RootExpectation {
    pub minimum_generation: u64,
    pub expected_digest: Option<[u8; 32]>,
}
impl From<u64> for RootExpectation {
    fn from(minimum_generation: u64) -> Self {
        Self {
            minimum_generation,
            expected_digest: None,
        }
    }
}
impl RootExpectation {
    pub(super) fn confirm(self, selected: RootStamp) -> Result<(), Error> {
        if include!("expected_root.inc") {
            Ok(())
        } else {
            Err(Error::RootDigestMismatch)
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecoveredRoot {
    pub stamp: RootStamp,
    pub roots: RootSet,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Record {
    root: RecoveredRoot,
    parent: [u8; 32],
}
impl Record {
    fn generation(&self) -> NonZeroU64 {
        self.root.stamp.generation
    }

    fn linked(&self, next: &Self) -> bool {
        root_history::linked(
            self.generation(),
            next.generation(),
            &self.root.stamp.digest,
            &next.parent,
            || follows(self.root.roots, next.root.roots, next.generation()),
        )
    }

    fn confirm_successor(self, b: Self) -> Result<(), Error> {
        if self.linked(&b) {
            Ok(())
        } else {
            Err(Error::BrokenRootLink {
                previous: self.generation(),
                current: b.generation(),
            })
        }
    }
}
type Slot = root_history::Slot<Record>;
type RetainedPair = root_history::RetainedPair<Record>;

#[derive(Clone, Copy)]
struct Rotation {
    primary: NonZeroU64,
    backup: NonZeroU64,
}
trait RepairAssessment {
    fn assess_repair(&self, plan: Result<u8, Rotation>) -> Result<u8, Rotation>;
}

impl RepairAssessment for RetainedPair {
    // Once a rotation is seen, no later pair can make an in-place repair admissible.
    fn assess_repair(&self, plan: Result<u8, Rotation>) -> Result<u8, Rotation> {
        include!("repair_status.inc")
    }
}

/// Observation of one descriptor copy. A damaged checksum supplies no usable generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RootCopy {
    Blank,
    Damaged,
    Valid(NonZeroU64),
}
impl std::fmt::Display for RootCopy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Blank => f.write_str("blank"),
            Self::Damaged => f.write_str("damaged"),
            Self::Valid(g) => write!(f, "generation {g}"),
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RootPair {
    pub primary: RootCopy,
    pub backup: RootCopy,
}
#[path = "rotation_guard.rs"]
mod rotation_guard;
pub(super) fn may_rotate(tip: NonZeroU64, pairs: &[RootPair; 2]) -> bool {
    let primary_generation = |pair: &RootPair| match pair.primary {
        RootCopy::Valid(n) => n.get(),
        RootCopy::Blank | RootCopy::Damaged => 0,
    };
    rotation_guard::guard(tip.get(), primary_generation(&pairs[0]), primary_generation(&pairs[1]))
}
fn observation(slot: Slot) -> RootCopy {
    match slot {
        Slot::Blank => RootCopy::Blank,
        Slot::Damaged => RootCopy::Damaged,
        Slot::Valid(r) => RootCopy::Valid(r.generation()),
    }
}
pub(super) struct RetainedRoots {
    repair_plan: Result<u8, Rotation>,
    tip: Record,
    // An agreeing pair contains two independently decoded, identical records.
    mirrors: [Option<Record>; 2],
    pub roots: Vec<RecoveredRoot>,
    pub pairs: [RootPair; 2],
    redo: Option<redo::Scan>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum WitnessGoal {
    TakeoverTip,
    PredecessorPrimary,
    RepairMissing,
}
impl RetainedRoots {
    pub(super) fn incomplete_repair(&self, confirmed: usize, cause: Error) -> Error {
        Error::RepairUnconfirmed {
            inspected: self.tip.root.stamp,
            confirmed,
            cause: Box::new(cause),
        }
    }
    pub(super) fn missing_copies(&self) -> Option<u8> {
        self.repair_plan.ok()
    }
    // A zero count requires every used pair to mirror the full record, not
    // just the generation printed by status.
    pub(super) fn check_repair(&self, before: &Self) -> Result<(), Error> {
        if self.roots == before.roots && self.missing_copies() == Some(0) {
            Ok(())
        } else {
            Err(Error::ReadbackMismatch)
        }
    }
    // A mirror is set only for two equal, independently decoded records.
    fn mirrored(&self, root: &RecoveredRoot) -> bool {
        self.mirrors[(root.stamp.generation.get() % 2) as usize].map(|r| r.root) == Some(*root)
    }
    pub(super) fn held_tip(&self, held: RecoveredRoot) -> Result<(), Error> {
        if include!("held_tip.inc") {
            Ok(())
        } else {
            Err(Error::AmbiguousRoots)
        }
    }
    pub(super) fn held_chain(&self, held: RecoveredRoot) -> Result<(), Error> {
        self.held_tip(held)?;
        // Scan roots are ordered oldest first, ending in self.tip. Genesis has no prior.
        if include!("held_priors.inc") {
            Ok(())
        } else {
            Err(Error::AmbiguousRoots)
        }
    }
    pub(super) fn check_takeover(&self, before: &Self, next: RecoveredRoot) -> Result<(), Error> {
        let prior = before.tip;
        let g = prior.root.stamp.generation;
        if g.checked_add(1) != Some(next.stamp.generation) {
            return Err(Error::InvalidRoot);
        }
        let successor = Record {
            root: next,
            parent: prior.root.stamp.digest,
        };
        let old_pair = self.mirrors[(g.get() % 2) as usize];
        let new_pair = self.mirrors[(next.stamp.generation.get() % 2) as usize];
        if include!("takeover_pairs.inc") {
            Ok(())
        } else {
            Err(Error::AmbiguousRoots)
        }
    }
}
fn le_u64(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
fn check_refs(
    id: MemberIdentity,
    layout: Layout,
    generation: NonZeroU64,
    roots: RootSet,
) -> Result<(), Error> {
    for (role, p) in ROLES.into_iter().zip(roots.refs()) {
        let version = NonZeroU64::new(p.frame.key.version).ok_or(Error::InvalidRoot)?;
        if p.identity != id
            || !layout.contains_frame(p.offset)
            || !layout.accepts(&p)
            || version > generation
            || p.frame.key != role.key(id.pool, version)
            || p.frame.payload_len > MAX_PAYLOAD as u32
        {
            return Err(Error::InvalidRoot);
        }
    }
    let [a, b, c] = roots.refs().map(|p| p.offset);
    if a == b || a == c || b == c {
        return Err(Error::InvalidRoot);
    }
    Ok(())
}

// A revision may retain/relocate unchanged contents; it cannot rebind the same
// immutable tree identity to different bytes or revive an old tree as a new edit.
fn follows(old: RootSet, new: RootSet, generation: NonZeroU64) -> bool {
    root_history::trees_follow(
        old.refs().map(|p| p.frame),
        new.refs().map(|p| p.frame),
        generation,
    )
}

fn descriptor_hash(s: &[u8]) -> [u8; 32] {
    *blake3::hash(s).as_bytes()
}

fn encode(id: MemberIdentity, generation: NonZeroU64, parent: [u8; 32], roots: RootSet) -> Sector {
    let refs = roots.refs().map(|p| Reference {
        offset: p.offset,
        allocation_generation: p.allocation_generation,
        version: NonZeroU64::new(p.frame.key.version).expect("publication checked references"),
        payload_len: p.frame.payload_len,
        digest: p.frame.digest,
    });
    let mut sector = [0; FRAME_BYTES];
    root_wire::encode_into(
        id,
        Descriptor { generation, parent, refs },
        &mut sector,
        descriptor_hash,
    );
    sector
}

fn decode(s: &Sector, id: MemberIdentity, layout: Layout, parity: u64) -> Result<Slot, Error> {
    let (descriptor, digest) =
        match root_wire::decode(s, id, parity, descriptor_hash).map_err(|_| Error::InvalidRoot)? {
            Decoded::Blank => return Ok(Slot::Blank),
            Decoded::BadChecksum => return Ok(Slot::Damaged),
            Decoded::Present { descriptor, digest } => (descriptor, digest),
        };
    Ok(Slot::Valid(record_from_descriptor(
        id, layout, descriptor, digest,
    )?))
}

fn record_from_descriptor(
    id: MemberIdentity,
    layout: Layout,
    descriptor: Descriptor,
    digest: [u8; 32],
) -> Result<Record, Error> {
    let Descriptor {
        generation,
        parent,
        refs,
    } = descriptor;
    let placement = |role: PoolTree, r: Reference| FramePlacement {
        identity: id,
        offset: r.offset,
        allocation_generation: r.allocation_generation,
        frame: FrameRef {
            key: role.key(id.pool, r.version),
            payload_len: r.payload_len,
            digest: r.digest,
        },
    };
    let roots = RootSet {
        catalog: placement(ROLES[0], refs[0]),
        allocator: placement(ROLES[1], refs[1]),
        lifecycle: placement(ROLES[2], refs[2]),
    };
    check_refs(id, layout, generation, roots)?;
    Ok(Record {
        root: RecoveredRoot {
            stamp: RootStamp { generation, digest },
            roots,
        },
        parent,
    })
}

fn store_copy(file: &File, offset: u64, bytes: &Sector) -> Result<(), Error> {
    file.write_all_at(bytes, offset)?;
    file.sync_all()?;
    let mut check = [0; FRAME_BYTES];
    file.read_exact_at(&mut check, offset)?;
    if check != *bytes {
        return Err(Error::RootReadback { offset });
    }
    Ok(())
}

impl FreshMember {
    /// Publish three already-stable metadata frames. The caller owns validation
    /// of their tree-specific contents and the durability of any children.
    pub fn publish_root(&mut self, roots: RootSet) -> Result<RootStamp, Error> {
        if self.member.layout.format == super::MemberFormat::Replayable {
            let seal = self.draft_root(roots)?;
            self.fenced = true;
            for p in roots.refs() {
                self.member.verify_frame(&p)?;
            }
            seal.write(&self.member)?;
            self.head = Some((seal.stamp(), roots));
            self.fenced = false;
            return Ok(seal.stamp());
        }
        self.publish_using(roots, store_copy)
    }
    pub(super) fn draft_root(&self, roots: RootSet) -> Result<Seal, Error> {
        self.require_writer()?;
        let (generation, parent) = match self.head {
            None => (NonZeroU64::MIN, [0; 32]),
            Some((prior, prior_roots)) => {
                let g = prior
                    .generation
                    .checked_add(1)
                    .ok_or(Error::RootGenerationExhausted)?;
                if !follows(prior_roots, roots, g) {
                    return Err(Error::InvalidRoot);
                }
                (g, prior.digest)
            }
        };
        check_refs(self.member.identity, self.member.layout, generation, roots)?;
        if roots.refs().iter().any(|p| p.offset >= self.next) {
            return Err(Error::InvalidRoot);
        }
        Ok(Seal {
            bytes: encode(self.member.identity, generation, parent, roots),
        })
    }
    fn publish_using(
        &mut self,
        roots: RootSet,
        mut store: impl FnMut(&File, u64, &Sector) -> Result<(), Error>,
    ) -> Result<RootStamp, Error> {
        self.require_writer()?;
        let seal = self.draft_root(roots)?;
        let generation = seal.stamp().generation;
        self.fenced = true;
        for p in roots.refs() {
            self.member.read_frame(&p)?;
        }
        let bytes = seal.bytes;
        let offset = slot_offset(generation.get());
        let backup = self.member.layout.backup() + offset;
        let stamp = RootStamp {
            generation,
            digest: bytes[CHECKSUM..].try_into().unwrap(),
        };
        let confirm = |offset, backup| {
            store(&self.member.file, offset, &bytes).map_err(|cause| Error::RootCopyUnconfirmed {
                generation,
                backup,
                cause: Box::new(cause),
            })
        };
        root_wire::confirm_pair(backup, offset, confirm)?;
        self.head = Some((stamp, roots));
        self.fenced = false;
        Ok(stamp)
    }
}

impl MemberReader {
    /// Called only after graph verification and dataset / capacity admission,
    /// with the exclusive lock still held. Repair the tip first, then protect
    /// the predecessor's primary before rotating its backup. No generation
    /// or graph is invented by either copy.
    pub(super) fn prepare_takeover(&self, scan: &RetainedRoots) -> Result<(), Error> {
        if let Some(redo) = &scan.redo {
            return redo.prepare(self);
        }
        let mut roots = scan.roots.iter().rev();
        let tip = roots.next().ok_or(Error::NoPublishedRoot)?;
        self.ensure_witnesses(*tip, scan, WitnessGoal::TakeoverTip)?;
        if let Some(prior) = roots.next() {
            self.ensure_witnesses(*prior, scan, WitnessGoal::PredecessorPrimary)?;
        }
        Ok(())
    }
    pub(super) fn repair_missing(&self, scan: &RetainedRoots) -> Result<usize, Error> {
        if let Some(redo) = &scan.redo {
            return redo.repair(self);
        }
        // Preflight every parity before writing either one. Two valid unequal
        // records may describe interrupted publication; neither is damage.
        let count = scan
            .repair_plan
            .map_err(|r| Error::RootRotationInProgress {
                primary: r.primary,
                backup: r.backup,
            })?;
        let mut confirmed = 0;
        for &root in scan.roots.iter().rev() {
            if scan.mirrors[(root.stamp.generation.get() % 2) as usize].is_none() {
                self.ensure_witnesses(root, scan, WitnessGoal::RepairMissing)
                    .map_err(|e| scan.incomplete_repair(confirmed, e))?;
                // The destination was synced and reread and its source rechecked.
                confirmed += 1;
            }
        }
        debug_assert_eq!(confirmed, usize::from(count));
        Ok(confirmed)
    }
    fn ensure_witnesses(
        &self,
        root: RecoveredRoot,
        scan: &RetainedRoots,
        goal: WitnessGoal,
    ) -> Result<(), Error> {
        let g = root.stamp.generation.get();
        let parity = g % 2;
        let rel = slot_offset(g);
        let offsets = [rel, self.layout.backup() + rel];
        let pair = scan.pairs[parity as usize];
        let expected = [pair.primary, pair.backup];
        let mut copies = [[0; FRAME_BYTES]; 2];
        let mut exact = [false; 2];
        for (i, &offset) in offsets.iter().enumerate() {
            self.file.read_exact_at(&mut copies[i], offset)?;
            let slot = decode(&copies[i], self.identity, self.layout, parity)?;
            if observation(slot) != expected[i] {
                return Err(Error::AmbiguousRoots);
            }
            if let Slot::Valid(r) = slot {
                exact[i] = r.root == root;
                // A backup-first publication can leave its two-behind primary
                // beside the newer backup. Only the exact previously verified
                // record may be overwritten, and only while repairing the tip.
                if !exact[i]
                    && (goal != WitnessGoal::TakeoverTip
                        || i != 0
                        || r.root.stamp.generation.get().checked_add(2) != Some(g)
                        || !scan.roots.contains(&r.root))
                {
                    return Err(Error::AmbiguousRoots);
                }
            }
        }
        let (dst, src) = match exact {
            [true, true] => return Ok(()),
            [true, false] if goal == WitnessGoal::PredecessorPrimary => return Ok(()),
            [false, true] => (0, 1),
            [true, false] => (1, 0),
            [false, false] => return Err(Error::AmbiguousRoots),
        };
        store_copy(&self.file, offsets[dst], &copies[src])?;
        // store_copy synced and read back the destination. Check the original
        // witness still matches before authorizing a backup-slot write.
        let mut observed = [0; FRAME_BYTES];
        self.file.read_exact_at(&mut observed, offsets[src])?;
        if observed != copies[src] {
            return Err(Error::RootReadback {
                offset: offsets[src],
            });
        }
        Ok(())
    }

    /// Requires a quiescent, exclusively held member file. Select and verify
    /// the three direct root frames without rewriting media. `minimum` is an
    /// optional external freshness floor (0 if unknown), not an on-media hint.
    pub fn recover_root(&self, minimum: u64) -> Result<RecoveredRoot, Error> {
        let roots = self.retained_roots(minimum)?;
        let tip = roots.roots.last().ok_or(Error::NoPublishedRoot)?;
        for p in tip.roots.refs() {
            self.read_frame(&p)?;
        }
        Ok(*tip)
    }

    pub(super) fn retained_roots(&self, minimum: u64) -> Result<RetainedRoots, Error> {
        if self.layout.format == super::MemberFormat::Replayable {
            return redo::scan(self, minimum);
        }
        let mut primary = [0; 2 * FRAME_BYTES];
        let mut backup = [0; 2 * FRAME_BYTES];
        let combined = self.read_root_sides(&mut primary, &mut backup);
        self.scan_append_roots(minimum, combined.then_some((&primary, &backup)))
    }

    pub(super) fn confirm_live_pack_tip(&self, held: RecoveredRoot) -> Result<(), Error> {
        let minimum = held.stamp.generation.get();
        if self.layout.format != super::MemberFormat::AppendOnly {
            return self.retained_roots(minimum)?.held_tip(held);
        }
        let mut primary = [0; 2 * FRAME_BYTES];
        let mut backup = [0; 2 * FRAME_BYTES];
        let combined = self.read_root_sides(&mut primary, &mut backup);
        if combined && primary == backup {
            let decode_at = |parity: usize| {
                let slot = parity * FRAME_BYTES;
                decode(
                    primary[slot..slot + FRAME_BYTES].try_into().unwrap(),
                    self.identity,
                    self.layout,
                    parity as u64,
                )
            };
            if let (Ok(Slot::Valid(even)), Ok(Slot::Valid(odd))) = (decode_at(0), decode_at(1)) {
                // Both parity pairs are mirrors. These are all the retained
                // candidates, in generation order, just as in the full scan.
                let records = if even.generation() < odd.generation() {
                    [even, odd]
                } else {
                    [odd, even]
                };
                if matches!(select_root_chain(&records, minimum), Ok(tip) if tip.root == held) {
                    return Ok(());
                }
            }
        }
        // Keep the scanner's failure semantics without rereading a complete
        // observation or trusting an incomplete side.
        self.scan_append_roots(minimum, combined.then_some((&primary, &backup)))?
            .held_tip(held)
    }

    fn read_root_sides(&self, primary: &mut RootSide, backup: &mut RootSide) -> bool {
        // The two parity slots on each side are adjacent. A short read or I/O
        // error must still go through the original exact, pair-ordered path.
        const _: () = assert!(slot_offset(1) == slot_offset(0) + BLOCK);
        matches!(self.file.read_at(primary, slot_offset(0)), Ok(n) if n == primary.len())
            && matches!(
                self.file.read_at(backup, self.layout.backup() + slot_offset(0)),
                Ok(n) if n == backup.len()
            )
    }

    fn scan_append_roots(
        &self,
        minimum: u64,
        sides: Option<(&RootSide, &RootSide)>,
    ) -> Result<RetainedRoots, Error> {
        let mut records = Vec::with_capacity(4);
        let mut mirrors = [None; 2];
        let mut repair_plan = Ok(0);
        let mut pairs = [RootPair {
            primary: RootCopy::Blank,
            backup: RootCopy::Blank,
        }; 2];
        for (index, pair) in pairs.iter_mut().enumerate() {
            let parity = index as u64;
            let rel = slot_offset(parity);
            let decode_sector = |bytes: &Sector| decode(bytes, self.identity, self.layout, parity);
            let load = |offset| {
                let mut s = [0; FRAME_BYTES];
                self.file.read_exact_at(&mut s, offset)?;
                decode_sector(&s)
            };
            let (primary, backup) = if let Some((primary_side, backup_side)) = sides {
                let sector = index * FRAME_BYTES..(index + 1) * FRAME_BYTES;
                (
                    decode_sector(primary_side[sector.clone()].try_into().unwrap())?,
                    decode_sector(backup_side[sector].try_into().unwrap())?,
                )
            } else {
                (load(rel)?, load(self.layout.backup() + rel)?)
            };
            *pair = RootPair {
                primary: observation(primary),
                backup: observation(backup),
            };
            let retained = root_history::retain_pair(primary, backup, Record::generation)
                .map_err(|error| match error {
                    PairError::Conflict => Error::AmbiguousRoots,
                    PairError::NoWitness => Error::UnwitnessedRootPair {
                        odd: index == 1,
                        observed: *pair,
                    },
                })?;
            repair_plan = retained.assess_repair(repair_plan);
            match retained {
                RetainedPair::Unused => (),
                RetainedPair::Single(r) => records.push(r),
                RetainedPair::Mirror(r) => {
                    mirrors[index] = Some(r);
                    records.push(r);
                }
                RetainedPair::Rotation(a, b) => records.extend([a, b]),
            }
        }
        records.sort_by_key(|r| r.root.stamp.generation);
        let tip = *select_root_chain(&records, minimum)?;
        Ok(RetainedRoots {
            repair_plan,
            tip,
            mirrors,
            roots: records.into_iter().map(|r| r.root).collect(),
            pairs,
            redo: None,
        })
    }
}

fn select_root_chain(records: &[Record], minimum: u64) -> Result<&Record, Error> {
    root_history::select_chain(records, minimum, Record::generation, Record::linked)
        .map_err(|error| match error {
            ChainError::Unpublished => Error::NoPublishedRoot,
            ChainError::Ambiguous => Error::AmbiguousRoots,
            ChainError::Broken(previous, current) => Error::BrokenRootLink {
                previous,
                current,
            },
            ChainError::BelowFloor => Error::RootBelowFloor,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_pack_tip_matches_full_scan_for_fresh_pairs_and_damage() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity { pool: [1; 16], member: [2; 16] };
        let vol = DatasetId([3; 16]);
        let size = 2 * crate::LABEL_AREA_BYTES + 32 * BLOCK;
        let mut pool = crate::LocalPool::create_new(&path, id, size).unwrap();
        pool.create_volume(vol, 8192).unwrap();
        pool.write_volume(vol, 0, b"accepted").unwrap();
        drop(pool);

        let reader = MemberReader::open(&path, id).unwrap();
        let held = reader.recover_root(0).unwrap();
        assert!(reader.confirm_live_pack_tip(held).is_ok());

        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let primary = slot_offset(held.stamp.generation.get() % 2);
        let backup = size - crate::LABEL_AREA_BYTES + primary;
        let mut sector = [0; FRAME_BYTES];
        reader.file.read_exact_at(&mut sector, backup).unwrap();
        sector[CHECKSUM] ^= 1;
        file.write_all_at(&sector, backup).unwrap();
        assert!(matches!(reader.confirm_live_pack_tip(held), Err(Error::AmbiguousRoots)));
        file.write_all_at(&sector, primary).unwrap();
        assert!(matches!(
            reader.confirm_live_pack_tip(held),
            Err(Error::UnwitnessedRootPair { observed: RootPair { primary: RootCopy::Damaged, backup: RootCopy::Damaged }, .. })
        ));
    }

    #[test]
    fn one_barrier_for_both_descriptor_overwrites_permits_unrecoverable_cuts() {
        use crate::LocalPool;
        use tidefs_canonical_frame::DatasetId;

        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [1; 16],
            member: [2; 16],
        };
        let vol = DatasetId([3; 16]);
        let size = 2 * crate::LABEL_AREA_BYTES + 32 * BLOCK;
        let mut pool = LocalPool::create_reclaimable(&path, id, size).unwrap();
        pool.create_volume(vol, 8192).unwrap();
        let previous = pool.write_volume(vol, 0, b"accepted").unwrap();
        assert_eq!(previous.generation.get(), 3);
        let prior_image = std::fs::read(&path).unwrap();
        let attempted = pool.write_volume(vol, 0, b"proposed").unwrap();
        drop(pool);
        let complete = MemberReader::open(&path, id).unwrap();
        assert_eq!(complete.recover_pool(3).unwrap().stamp(), attempted);
        drop(complete);

        let primary = slot_offset(attempted.generation.get());
        let backup = size - crate::LABEL_AREA_BYTES + primary;
        let raw = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let p = primary as usize;
        let b = backup as usize;
        let width = FRAME_BYTES;
        // Materialize a primary-only crash image with the real old backup.
        // The new frames are all stable, so a failed scan cannot be blamed
        // on missing data. The opposite parity still holds the accepted tip.
        raw.write_all_at(&prior_image[b..b + width], backup)
            .unwrap();
        raw.sync_all().unwrap();
        let reader = MemberReader::open(&path, id).unwrap();
        assert!(matches!(reader.recover_pool(3), Err(Error::AmbiguousRoots)));
        drop(reader);

        // Each overwrite can independently tear before a shared barrier.
        // Start from the old copy, damage only its checksum, and keep the
        // full layout, valid accepted tip, and all frames the same.
        for (off, start) in [(primary, p), (backup, b)] {
            let mut torn = prior_image[start..start + width].to_vec();
            torn[CHECKSUM] ^= 1;
            raw.write_all_at(&torn, off).unwrap();
        }
        raw.sync_all().unwrap();
        let reader = MemberReader::open(&path, id).unwrap();
        assert!(matches!(
            reader.recover_pool(3),
            Err(Error::UnwitnessedRootPair {
                odd: false,
                observed: RootPair {
                    primary: RootCopy::Damaged,
                    backup: RootCopy::Damaged
                }
            })
        ));

        // The same backup tear with the old primary still intact (the
        // ordered protocol's first cut) recovers the acknowledged bytes.
        drop(reader);
        raw.write_all_at(&prior_image[p..p + width], primary)
            .unwrap();
        raw.sync_all().unwrap();
        let reader = MemberReader::open(&path, id).unwrap();
        let view = reader.recover_pool(3).unwrap();
        assert_eq!(view.stamp(), previous);
        assert_eq!(view.read_volume(vol, 0, 8).unwrap(), b"accepted");
    }

    #[test]
    fn a_lost_copy_confirmation_fences_the_writer_without_concealing_its_errno() {
        let t = tempfile::tempdir().unwrap();
        let id = MemberIdentity {
            pool: [1; 16],
            member: [2; 16],
        };
        let size = 2 * crate::LABEL_AREA_BYTES + 16 * BLOCK;
        let primary = 2 * BLOCK;
        let backup = size - crate::LABEL_AREA_BYTES + primary;
        for (lose, expected) in [(backup, &[backup][..]), (primary, &[backup, primary][..])] {
            let path = t.path().join(lose.to_string());
            let mut w = FreshMember::create_new(&path, id, size).unwrap();
            let mut stage = |role: PoolTree| {
                w.persist_frame(role.key(id.pool, NonZeroU64::MIN), b"content")
                    .unwrap()
            };
            let set = RootSet {
                catalog: stage(PoolTree::Catalog),
                allocator: stage(PoolTree::Allocator),
                lifecycle: stage(PoolTree::Lifecycle),
            };
            let mut offsets = Vec::new();
            let error = w
                .publish_using(set, |f, offset, b| {
                    offsets.push(offset);
                    store_copy(f, offset, b)?;
                    if offset == lose {
                        return Err(std::io::Error::from_raw_os_error(libc::EIO).into());
                    }
                    Ok(())
                })
                .unwrap_err();
            assert!(
                matches!(&error, Error::RootCopyUnconfirmed { generation, backup: first, cause }
                if *generation == NonZeroU64::MIN && *first == (lose == backup) && matches!(**cause, Error::Io(_)))
            );
            assert_eq!(error.into_io().raw_os_error(), Some(libc::EIO));
            assert_eq!(offsets, expected);
            assert!(w.head.is_none());
            assert!(matches!(w.publish_root(set), Err(Error::WriterFenced)));
            assert!(matches!(
                w.persist_frame(set.catalog.frame.key, b"retry"),
                Err(Error::WriterFenced)
            ));
            drop(w);
            let reader = MemberReader::open(&path, id).unwrap();
            assert_eq!(reader.recover_root(1).unwrap().roots, set);
        }
    }
}
