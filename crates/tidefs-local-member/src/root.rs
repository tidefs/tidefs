// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Format 1 single-member root descriptors. No mirror voting.
mod binding;
mod header;
mod held;
mod references;
mod repair;
pub(super) use repair::RepairActivity;
pub(super) fn permit(selected: Record, checked: &[Record]) -> RepairPermit {
    repair::permit(selected, checked)
}
mod scan;
mod sector;
// Preserve the decision tree emitted from the checked mirror policy.
#[allow(clippy::collapsible_else_if)]
mod selection;
mod writer;
use super::{
    Error, FramePlacement, FreshMember, Layout, MemberIdentity, MemberReader, BLOCK, VIRGIN,
};
use binding::bind_valid;
pub(super) use binding::walk;
use sector::{decode, encode, CHECKSUM};
use std::{fs::File, num::NonZeroU64, os::unix::fs::FileExt};
use tidefs_canonical_frame::{DatasetId, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES};
use writer::Effect;

type Sector = [u8; FRAME_BYTES];
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PoolTree {
    Catalog,
    Allocator,
    Lifecycle,
}
const ROLES: [PoolTree; 3] = [PoolTree::Catalog, PoolTree::Allocator, PoolTree::Lifecycle];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RootSet {
    pub catalog: FramePlacement,
    pub allocator: FramePlacement,
    pub lifecycle: FramePlacement,
}
impl RootSet {
    fn wire_rows(self) -> [references::Row; 3] {
        self.refs().map(|p| references::Row {
            addr: p.offset,
            revision: p.frame.key.version,
            payload: p.frame.payload_len,
            digest: p.frame.digest,
        })
    }

    pub(super) fn refs(self) -> [FramePlacement; 3] {
        [self.catalog, self.allocator, self.lifecycle]
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RootStamp {
    pub generation: NonZeroU64,
    pub digest: [u8; 32],
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecoveredRoot {
    pub stamp: RootStamp,
    pub roots: RootSet,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct Record {
    pub(super) root: RecoveredRoot,
    pub(super) parent: [u8; 32],
}
pub(super) struct RepairPermit {
    pub(super) selected: Record,
    old_primary: Option<Record>,
    pub(super) previous: Option<Record>,
}
#[derive(Clone, Copy)]
enum Slot {
    Blank,
    Damaged,
    Valid(Record),
}

/// Observation of one descriptor copy. A damaged checksum supplies no usable generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RootCopy {
    Blank,
    Damaged,
    Valid(NonZeroU64),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RootPair {
    pub primary: RootCopy,
    pub backup: RootCopy,
}
impl Slot {
    fn observation(self) -> RootCopy {
        match self {
            Self::Blank => RootCopy::Blank,
            Self::Damaged => RootCopy::Damaged,
            Self::Valid(r) => RootCopy::Valid(r.root.stamp.generation),
        }
    }
}
pub(super) struct RetainedRoots {
    pub records: Vec<Record>,
    pub pairs: [RootPair; 2],
    mirrors: [Option<Record>; 2],
}
fn configuration(id: MemberIdentity) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(b"TideFS single-member topology v1\0");
    hash.update(&id.pool);
    hash.update(&id.member);
    *hash.finalize().as_bytes()
}

fn slot_offsets(layout: Layout, generation: u64) -> [u64; 2] {
    include!("root/offsets.inc")
}

fn check_refs(
    id: MemberIdentity,
    layout: Layout,
    generation: NonZeroU64,
    roots: RootSet,
) -> Result<(), Error> {
    if !references::allowed(&roots.wire_rows(), layout.backup(), generation.get()) {
        return Err(Error::InvalidRoot);
    }
    for (role, p) in ROLES.into_iter().zip(roots.refs()) {
        let revision = NonZeroU64::new(p.frame.key.version).ok_or(Error::InvalidRoot)?;
        if p.identity != id
            || p.allocation_generation != VIRGIN
            || p.frame.key != role.key(id.pool, revision)
        {
            return Err(Error::InvalidRoot);
        }
    }
    Ok(())
}

// A revision may retain/relocate unchanged contents; it cannot rebind the same
// immutable tree identity to different bytes or revive an old tree as a new edit.
fn follows(old: RootSet, new: RootSet, generation: NonZeroU64) -> bool {
    old.refs()
        .into_iter()
        .zip(new.refs())
        .all(|(a, b)| b.frame.key.version == generation.get() || a.frame == b.frame)
}

fn sector_io(file: &File, offset: u64, bytes: &Sector, op: Effect) -> Result<(), Error> {
    match op {
        Effect::Write => file.write_all_at(bytes, offset)?,
        Effect::Flush => file.sync_all()?,
        Effect::Readback => {
            let mut check = [0; FRAME_BYTES];
            file.read_exact_at(&mut check, offset)?;
            if check != *bytes {
                return Err(Error::RootReadback { offset });
            }
        }
    }
    Ok(())
}

impl FreshMember {
    /// Publish three already-stable metadata frames. The caller owns validation
    /// of their tree-specific contents and the durability of any children.
    pub fn publish_root(&mut self, roots: RootSet) -> Result<RootStamp, Error> {
        self.publish_using(roots, sector_io)
    }
    #[cfg(test)]
    pub(super) fn publish_with_damage(
        &mut self,
        roots: RootSet,
        at: u64,
    ) -> Result<RootStamp, Error> {
        self.publish_using(roots, |f, off, b, op| {
            sector_io(f, off, b, op)?;
            if off < crate::LABEL_AREA_BYTES && op == Effect::Write {
                f.write_all_at(b"!", at)?;
            }
            Ok(())
        })
    }
    fn publish_using(
        &mut self,
        roots: RootSet,
        mut perform: impl FnMut(&File, u64, &Sector, Effect) -> Result<(), Error>,
    ) -> Result<RootStamp, Error> {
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
        self.fenced = true;
        for p in roots.refs() {
            self.member.read_frame(&p)?;
        }
        let bytes = encode(self.member.identity, generation, parent, roots);
        let [primary, backup] = slot_offsets(self.member.layout, generation.get());
        writer::publish(primary, backup, |pos, op| {
            perform(&self.member.file, pos, &bytes, op)
        })?;
        let stamp = RootStamp {
            generation,
            digest: bytes[CHECKSUM..].try_into().unwrap(),
        };
        self.head = Some((stamp, roots));
        self.fenced = false;
        Ok(stamp)
    }
}

impl MemberReader {
    /// Before recycling the opposite parity, establish two durable witnesses
    /// for the selected tip. Never write the only good witness to repair itself.
    pub(super) fn stabilize_selected(&self, permit: RepairPermit) -> Result<RepairActivity, Error> {
        self.stabilize_using(permit, sector_io)
    }
    fn stabilize_using(
        &self,
        permit: RepairPermit,
        mut io: impl FnMut(&File, u64, &Sector, Effect) -> Result<(), Error>,
    ) -> Result<RepairActivity, Error> {
        let tip = self.ensure_witnesses(&permit, false, &mut io)?;
        if let Some(selected) = permit.previous {
            // Rotation starts at the predecessor's backup. Make sure a torn
            // write there cannot erase its last usable copy. The predecessor
            // has no permission to overwrite another valid older primary.
            let prior = RepairPermit {
                selected,
                old_primary: None,
                previous: None,
            };
            let repaired = self.ensure_witnesses(&prior, true, &mut io)?;
            return Ok(tip.and_prior(repaired));
        }
        Ok(tip)
    }
    fn ensure_witnesses(
        &self,
        permit: &RepairPermit,
        primary_only: bool,
        io: &mut impl FnMut(&File, u64, &Sector, Effect) -> Result<(), Error>,
    ) -> Result<RepairActivity, Error> {
        let generation = permit.selected.root.stamp.generation.get();
        let offsets = slot_offsets(self.layout, generation);
        let mut copies = [[0; FRAME_BYTES]; 2];
        let mut slots = [Slot::Blank; 2];
        for (i, p) in offsets.iter().enumerate() {
            self.file.read_exact_at(&mut copies[i], *p)?;
            slots[i] = decode(&copies[i], self.identity, self.layout, generation % 2)?;
        }
        if let Some((dst, src)) = repair::choose(permit, slots[0], slots[1], primary_only)? {
            return repair::restore(offsets[dst], offsets[src], |p, op| {
                io(&self.file, p, &copies[src], op)
            });
        }
        Ok(RepairActivity::NONE)
    }

    /// Requires a quiescent, exclusively held member file. Select and verify
    /// the three direct root frames without rewriting media. `minimum` is an
    /// optional external freshness floor (0 if unknown), not an on-media hint.
    pub fn recover_root(&self, minimum: u64) -> Result<RecoveredRoot, Error> {
        let roots = self.retained_roots(minimum)?;
        let tip = roots.records.last().ok_or(Error::NoPublishedRoot)?.root;
        for p in tip.roots.refs() {
            self.read_frame(&p)?;
        }
        Ok(tip)
    }

    pub(super) fn retained_roots(&self, minimum: u64) -> Result<RetainedRoots, Error> {
        let mut records = Vec::with_capacity(4);
        let mut mirrors = [None; 2];
        let mut pairs = [RootPair {
            primary: RootCopy::Blank,
            backup: RootCopy::Blank,
        }; 2];
        for (index, pair) in pairs.iter_mut().enumerate() {
            let parity = index as u64;
            let [primary_offset, backup_offset] = slot_offsets(self.layout, parity);
            let load = |offset| {
                let mut s = [0; FRAME_BYTES];
                self.file.read_exact_at(&mut s, offset)?;
                decode(&s, self.identity, self.layout, parity)
            };
            let primary = load(primary_offset)?;
            let backup = load(backup_offset)?;
            // RootCopy only records the generation. The ownership check needs
            // agreement of the complete records observed by this same scan.
            mirrors[index] = match (primary, backup) {
                (Slot::Valid(a), Slot::Valid(b)) if a == b => Some(a),
                _ => None,
            };
            *pair = RootPair {
                primary: primary.observation(),
                backup: backup.observation(),
            };
            for r in selection::retain_pair(primary, backup)?
                .into_iter()
                .flatten()
            {
                scan::insert(&mut records, r);
            }
        }
        scan::admit(&records, minimum)?;
        Ok(RetainedRoots {
            records,
            pairs,
            mirrors,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_that_damages_its_source_never_returns_an_owner() {
        use crate::LocalPool;
        let t = tempfile::tempdir().unwrap();
        let id = MemberIdentity {
            pool: [7; 16],
            member: [9; 16],
        };
        let vol = DatasetId([4; 16]);
        let size = 2 * crate::LABEL_AREA_BYTES + BLOCK * 28;
        for (src_is_backup, stale) in [(true, true), (false, false)] {
            let path = t
                .path()
                .join(if src_is_backup { "backup" } else { "primary" });
            let mut p = LocalPool::create_new(&path, id, size).unwrap();
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            let primary = 2 * BLOCK;
            let backup = size - crate::LABEL_AREA_BYTES + primary;
            let mut old = [0; FRAME_BYTES];
            file.read_exact_at(&mut old, primary).unwrap();
            p.create_volume(vol, 8192).unwrap();
            let tip = p.write_volume(vol, 0, b"selected").unwrap();
            assert_eq!(tip.generation.get(), 3);
            drop(p);
            let (src, dst) = if src_is_backup {
                (backup, primary)
            } else {
                (primary, backup)
            };
            file.write_all_at(if stale { &old } else { &[0; FRAME_BYTES] }, dst)
                .unwrap();
            file.sync_all().unwrap();
            let before = std::fs::read(&path).unwrap();
            let failed = LocalPool::import_with_repair(&path, id, 3, |member, selected| {
                member.stabilize_using(selected, |f, off, b, op| {
                    sector_io(f, off, b, op)?;
                    if op == Effect::Write {
                        assert_eq!(off, dst);
                        f.write_all_at(b"!", src)?;
                    }
                    Ok(())
                })
            });
            assert!(matches!(failed,Err(Error::RootReadback {offset}) if offset==src));
            // No first-free update and no new takeover generation; the only
            // changes are the two sectors involved in the attempted repair.
            let after = std::fs::read(&path).unwrap();
            let mut expected = before.clone();
            expected[dst as usize..dst as usize + FRAME_BYTES]
                .copy_from_slice(&before[src as usize..src as usize + FRAME_BYTES]);
            expected[src as usize] = b'!';
            assert!(expected == after);
            let reader = MemberReader::open(&path, id).unwrap();
            let v = reader.recover_pool(3).unwrap();
            assert_eq!(v.stamp(), tip);
            assert_eq!(v.read_volume(vol, 0, 8).unwrap(), b"selected");
            drop(v);
            drop(reader);
            // A new exclusive import repairs from the opposite surviving copy.
            drop(LocalPool::import(&path, id, 3).unwrap());
            let reader = MemberReader::open(&path, id).unwrap();
            let v = reader.recover_pool(4).unwrap();
            assert_eq!(v.stamp().generation.get(), 4);
            assert_eq!(v.read_volume(vol, 0, 8).unwrap(), b"selected");
        }
    }

    #[test]
    fn generation_distance_cannot_authorize_an_unverified_old_primary() {
        use crate::LocalPool;
        let dir = tempfile::tempdir().unwrap();
        let id = MemberIdentity {
            pool: [7; 16],
            member: [9; 16],
        };
        let vol = DatasetId([4; 16]);
        let size = 2 * crate::LABEL_AREA_BYTES + BLOCK * 40;
        for retained in [true, false] {
            let path = dir
                .path()
                .join(if retained { "swapped" } else { "appeared" });
            let mut p = LocalPool::create_new(&path, id, size).unwrap();
            let old = p.create_volume(vol, 8192).unwrap();
            assert_eq!(old.generation.get(), 2);
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            let mut old_bytes = [0; FRAME_BYTES];
            f.read_exact_at(&mut old_bytes, BLOCK).unwrap();
            p.write_volume(vol, 0, b"before").unwrap();
            let tip = p.write_volume(vol, 0, b"latest").unwrap();
            assert_eq!(tip.generation.get(), 4);
            drop(p);
            // Make the backup the sole gen-4 witness. Either the accepted
            // chain includes the authentic gen-2 primary, or it does not.
            f.write_all_at(
                if retained {
                    &old_bytes
                } else {
                    &[0; FRAME_BYTES]
                },
                BLOCK,
            )
            .unwrap();
            f.sync_all().unwrap();
            let mut evidence = None;
            let result = LocalPool::import_with_repair(&path, id, 4, |m, k| {
                assert_eq!(k.selected.root.stamp, tip);
                assert_eq!(k.old_primary.map(|r| r.root.stamp), retained.then_some(old));
                let other = if let Some(r) = k.old_primary {
                    encode(id, old.generation, [0xee; 32], r.root.roots)
                } else {
                    old_bytes
                };
                m.file.write_all_at(&other, BLOCK)?;
                m.file.sync_all()?;
                assert!(
                    matches!(decode(&other,id,m.layout,0)?,Slot::Valid(r) if r.root.stamp.generation==old.generation)
                );
                evidence = Some(std::fs::read(&path)?);
                m.stabilize_selected(k)
            });
            assert!(matches!(result, Err(Error::AmbiguousRoots)));
            assert!(std::fs::read(&path).unwrap() == evidence.unwrap());
            // With the exact ancestor present for a fresh scan, repair may
            // proceed; denying all valid old primaries is not a solution.
            f.write_all_at(&old_bytes, BLOCK).unwrap();
            f.sync_all().unwrap();
            drop(LocalPool::import(&path, id, 4).unwrap());
            let reader = MemberReader::open(&path, id).unwrap();
            let v = reader.recover_pool(5).unwrap();
            assert_eq!(v.stamp().generation.get(), 5);
            assert_eq!(v.read_volume(vol, 0, 6).unwrap(), b"latest");
        }
    }

    #[test]
    fn an_authentic_conflicting_peer_is_not_overwritten_during_takeover() {
        use crate::LocalPool;
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [9; 16],
        };
        let size = 2 * crate::LABEL_AREA_BYTES + BLOCK * 16;
        let mut p = LocalPool::create_new(&path, id, size).unwrap();
        p.create_volume(DatasetId([4; 16]), 8192).unwrap();
        drop(p);
        let backup = size - crate::LABEL_AREA_BYTES + BLOCK;
        let mut changed = None;
        let takeover = LocalPool::import_with_repair(&path, id, 2, |m, r| {
            // A separately checksummed same-generation descriptor with a
            // different parent appears after recovery. One matching copy
            // must not give the new writer permission to erase this evidence.
            let conflict = encode(
                id,
                r.selected.root.stamp.generation,
                [0xee; 32],
                r.selected.root.roots,
            );
            m.file.write_all_at(&conflict, backup)?;
            m.file.sync_all()?;
            changed = Some(std::fs::read(&path)?);
            m.stabilize_selected(r)
        });
        assert!(matches!(takeover, Err(Error::AmbiguousRoots)));
        assert!(std::fs::read(&path).unwrap() == changed.unwrap());
        let m = MemberReader::open(&path, id).unwrap();
        assert!(matches!(m.recover_pool(2), Err(Error::AmbiguousRoots)));
    }

    #[test]
    fn a_completed_label_write_that_damages_the_graph_or_parent_never_grants_ownership() {
        use crate::{LocalPool, LABEL_AREA_BYTES};
        use tidefs_canonical_frame::FrameError;
        let t = tempfile::tempdir().unwrap();
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let vol = DatasetId([3; 16]);
        let size = 2 * LABEL_AREA_BYTES + 48 * BLOCK;
        for damage_parent in [false, true] {
            let path = t.path().join(if damage_parent { "label" } else { "graph" });
            let mut p = LocalPool::create_new(&path, id, size).unwrap();
            p.create_volume(vol, 8192).unwrap();
            let marker = b"unique-takeover-receipt-payload";
            let tip = p.write_volume(vol, 0, marker).unwrap();
            drop(p);
            let g = tip.generation.get();
            let before = std::fs::read(&path).unwrap();
            let damage = if damage_parent {
                slot_offsets(Layout::new(size).unwrap(), g)[0]
            } else {
                let mut hits = before
                    .windows(marker.len())
                    .enumerate()
                    .filter(|(_, b)| *b == marker);
                let pos = hits.next().unwrap().0;
                assert!(hits.next().is_none());
                pos as u64
            };
            let primary = slot_offsets(Layout::new(size).unwrap(), g + 1)[0];
            let result = LocalPool::import_with_publication(&path, id, g, |w, refs| {
                w.publish_using(refs, |f, off, b, op| {
                    sector_io(f, off, b, op)?;
                    if off == primary && op == Effect::Write {
                        f.write_all_at(b"!", damage)?;
                    }
                    Ok(())
                })
            });
            assert!(
                result.is_err(),
                "label writes acknowledged without a usable final member"
            );
            if damage_parent {
                assert!(matches!(result, Err(Error::AmbiguousRoots)));
            } else {
                assert!(matches!(
                    result,
                    Err(Error::Frame(FrameError::DigestMismatch))
                ));
            }
            // Refusal is not rollback: both new labels made it to the file.
            let r = MemberReader::open(&path, id).unwrap();
            let visible = r.recover_root(g + 1).unwrap();
            assert_eq!(visible.stamp.generation.get(), g + 1);
            if damage_parent {
                assert_eq!(
                    r.recover_pool(g + 1)
                        .unwrap()
                        .read_volume(vol, 0, marker.len())
                        .unwrap(),
                    marker
                );
            } else {
                assert!(matches!(
                    r.recover_pool(g + 1),
                    Err(Error::Frame(FrameError::DigestMismatch))
                ));
            }
            drop(r);
            if !damage_parent {
                let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                f.write_all_at(&before[damage as usize..damage as usize + 1], damage)
                    .unwrap();
                f.sync_all().unwrap();
            }
            let mut writer = LocalPool::import(&path, id, g + 1).unwrap();
            assert_eq!(writer.view().unwrap().stamp().generation.get(), g + 2);
            assert_eq!(
                writer
                    .view()
                    .unwrap()
                    .read_volume(vol, 0, marker.len())
                    .unwrap(),
                marker
            );
        }
    }

    #[test]
    fn uncertain_publication_stops_at_each_effect_and_fences_the_writer() {
        for fault in 0..7 {
            check_publication_fault(fault);
        }
    }

    fn check_publication_fault(fault: usize) {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [1; 16],
            member: [4; 16],
        };
        let size = 2 * crate::LABEL_AREA_BYTES + 4 * BLOCK;
        let mut w = FreshMember::create_new(&path, id, size).unwrap();
        let mut stage = |tree: PoolTree| {
            w.persist_frame(tree.key(id.pool, NonZeroU64::MIN), b"content")
                .unwrap()
        };
        let set = RootSet {
            catalog: stage(PoolTree::Catalog),
            allocator: stage(PoolTree::Allocator),
            lifecycle: stage(PoolTree::Lifecycle),
        };
        w.publish_root(set).unwrap();
        let base = w.publish_root(set).unwrap();
        let primary = 2 * BLOCK; // generation 3 reuses the odd sectors
        let backup = size - crate::LABEL_AREA_BYTES + primary;
        let mut before = [0; FRAME_BYTES];
        w.member.file.read_exact_at(&mut before, primary).unwrap();
        use Effect::*;
        let schedule = [
            (backup, Write),
            (backup, Flush),
            (backup, Readback),
            (primary, Write),
            (primary, Flush),
            (primary, Readback),
            (backup, Readback),
        ];
        let mut seen = Vec::new();
        let result = w.publish_using(set, |f, pos, bytes, op| {
            seen.push((pos, op));
            if (fault == 2 && seen.len() == 3) || (fault == 6 && seen.len() == 4) {
                // The primary write can damage the already confirmed backup.
                // No injected error: let the real readback notice the mismatch.
                f.write_all_at(b"!", backup)?;
            }
            sector_io(f, pos, bytes, op)?;
            if seen.len() == fault + 1 && fault != 2 && fault != 6 {
                return Err(std::io::Error::other("lost operation receipt").into());
            }
            Ok(())
        });
        if fault == 2 || fault == 6 {
            assert!(matches!(result, Err(Error::RootReadback {offset}) if offset == backup));
        } else {
            assert!(matches!(result, Err(Error::Io(_))));
        }
        assert_eq!(seen, schedule[..=fault]);
        assert_eq!(w.head.unwrap().0, base); // no success published to this caller
        if fault < 3 {
            let mut after = [0; FRAME_BYTES];
            w.member.file.read_exact_at(&mut after, primary).unwrap();
            assert_eq!(before, after);
        }
        assert!(matches!(w.publish_root(set), Err(Error::WriterFenced)));
        assert!(matches!(
            w.persist_frame(set.catalog.frame.key, b"retry"),
            Err(Error::WriterFenced)
        ));
        drop(w);
        let reader = MemberReader::open(&path, id).unwrap();
        let recovered = reader.recover_root(base.generation.get()).unwrap();
        assert_eq!(recovered.roots, set);
        // This is a process reopen, not power loss: complete but unacknowledged
        // bytes remain visible, except where we deliberately damaged the backup.
        assert_eq!(
            recovered.stamp.generation.get(),
            if fault == 2 { 2 } else { 3 }
        );
    }
}
