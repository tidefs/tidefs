// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Format 1 single-member root descriptors. No mirror voting.
mod binding;
mod header;
mod references;
mod sector;
// Preserve the decision tree emitted from the checked mirror policy.
#[allow(clippy::collapsible_else_if)]
mod selection;
use super::{
    Error, FramePlacement, FreshMember, Layout, MemberIdentity, MemberReader, BLOCK, VIRGIN,
};
use binding::bind_valid;
pub(super) use binding::walk;
use sector::{decode, encode, CHECKSUM};
use std::{fs::File, num::NonZeroU64, os::unix::fs::FileExt};
use tidefs_canonical_frame::{DatasetId, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES};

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

#[derive(Clone, Copy)]
struct Record {
    root: RecoveredRoot,
    parent: [u8; 32],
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
    pub roots: Vec<RecoveredRoot>,
    pub pairs: [RootPair; 2],
}
fn configuration(id: MemberIdentity) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(b"TideFS single-member topology v1\0");
    hash.update(&id.pool);
    hash.update(&id.member);
    *hash.finalize().as_bytes()
}

fn slot_offset(generation: u64) -> u64 {
    (1 + generation % 2) * BLOCK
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
        self.publish_using(roots, store_copy)
    }
    fn publish_using(
        &mut self,
        roots: RootSet,
        mut store: impl FnMut(&File, u64, &Sector) -> Result<(), Error>,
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
        let offset = slot_offset(generation.get());
        store(
            &self.member.file,
            self.member.layout.backup() + offset,
            &bytes,
        )?;
        store(&self.member.file, offset, &bytes)?;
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
    pub(super) fn stabilize_selected(&self, root: RecoveredRoot) -> Result<(), Error> {
        let rel = slot_offset(root.stamp.generation.get());
        let offsets = [self.layout.backup() + rel, rel];
        let mut copies = [[0; FRAME_BYTES]; 2];
        let mut matches = [false; 2];
        for (i, p) in offsets.iter().enumerate() {
            self.file.read_exact_at(&mut copies[i], *p)?;
            matches[i] = matches!(decode(&copies[i],self.identity,self.layout,root.stamp.generation.get()%2)?,Slot::Valid(r) if r.root==root);
        }
        match matches {
            [true, true] => Ok(()),
            [true, false] => store_copy(&self.file, offsets[1], &copies[0]),
            [false, true] => store_copy(&self.file, offsets[0], &copies[1]),
            [false, false] => Err(Error::AmbiguousRoots),
        }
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
        let mut records = Vec::with_capacity(4);
        let mut pairs = [RootPair {
            primary: RootCopy::Blank,
            backup: RootCopy::Blank,
        }; 2];
        for (index, pair) in pairs.iter_mut().enumerate() {
            let parity = index as u64;
            let rel = slot_offset(parity);
            let load = |offset| {
                let mut s = [0; FRAME_BYTES];
                self.file.read_exact_at(&mut s, offset)?;
                decode(&s, self.identity, self.layout, parity)
            };
            let primary = load(rel)?;
            let backup = load(self.layout.backup() + rel)?;
            *pair = RootPair {
                primary: primary.observation(),
                backup: backup.observation(),
            };
            records.extend(
                selection::retain_pair(primary, backup)?
                    .into_iter()
                    .flatten(),
            );
        }
        records.sort_by_key(|r| r.root.stamp.generation);
        let tip = records.last().ok_or(Error::NoPublishedRoot)?;
        if tip.root.stamp.generation.get() < minimum {
            return Err(Error::RootBelowFloor);
        }
        if records.len() > 3 || (records.len() == 1 && tip.root.stamp.generation.get() != 1) {
            return Err(Error::AmbiguousRoots);
        }
        if !records
            .windows(2)
            .all(|pair| selection::linked(pair[0], pair[1]))
        {
            return Err(Error::AmbiguousRoots);
        }
        Ok(RetainedRoots {
            roots: records.into_iter().map(|r| r.root).collect(),
            pairs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_primary_receipt_fences_all_writes_but_the_new_root_can_survive() {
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
        let mut offsets = Vec::new();
        let result = w.publish_using(set, |f, offset, b| {
            offsets.push(offset);
            store_copy(f, offset, b)?;
            if offsets.len() == 2 {
                return Err(std::io::Error::other("lost return after primary sync").into());
            }
            Ok(())
        });
        assert!(matches!(result, Err(Error::Io(_))));
        assert_eq!(
            offsets,
            [size - crate::LABEL_AREA_BYTES + 2 * BLOCK, 2 * BLOCK]
        );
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
