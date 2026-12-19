// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! The selector supplies the expected identity, birth and digest of this
//! root. Each embedded tree reference selects a specific framed page.

use super::{page::{ExpectedPage, Tree}, u64_at, ArenaRef, Choice, Geometry, Identity, ARENA_SLOTS};
use crate::{DatasetId, FrameError, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES};

const HEADER: usize = 104;
const REF_BYTES: usize = 56;
const TREE_BYTES: usize = 64;
const PAYLOAD: usize = HEADER + REF_BYTES + 5 * TREE_BYTES;
const TREE_ORDER: [Tree; 5] = [Tree::Inode, Tree::LogicalGrain, Tree::PhysicalGrain, Tree::Retirement, Tree::Retained];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TreeRoot {
    pub reference: ArenaRef,
    pub level: u16,
}

impl TreeRoot {
    pub fn expected(self, dataset: DatasetId, tree: Tree) -> ExpectedPage {
        ExpectedPage {
            reference: self.reference,
            dataset,
            tree,
            level: self.level,
            lower: [0; 32],
            upper: None,
            is_root: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Root {
    pub dataset: DatasetId,
    pub namespace: ArenaRef,
    pub inode: TreeRoot,
    pub logical: TreeRoot,
    pub physical: TreeRoot,
    pub retirement: TreeRoot,
    pub retained: TreeRoot,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Authentication(FrameError),
    Descriptor,
    Reference,
}

fn frame_key(identity: Identity, root: ArenaRef) -> FrameKey {
    FrameKey {
        kind: Kind::Metadata,
        object: ObjectId(*b"TIDE:ARENA:ROOT\0"),
        version: root.epoch,
        ordinal: root.slot,
        dataset: DatasetId(identity.pool),
    }
}

pub(super) fn decode_reference(bytes: &[u8]) -> ArenaRef {
    ArenaRef {
        slot: u64_at(bytes, 0), epoch: u64_at(bytes, 8), sequence: u64_at(bytes, 16),
        digest: bytes[24..56].try_into().unwrap(),
    }
}

pub(super) fn write_reference(bytes: &mut [u8], reference: ArenaRef) {
    bytes[..8].copy_from_slice(&reference.slot.to_le_bytes());
    bytes[8..16].copy_from_slice(&reference.epoch.to_le_bytes());
    bytes[16..24].copy_from_slice(&reference.sequence.to_le_bytes());
    bytes[24..56].copy_from_slice(&reference.digest);
}

impl Root {
    pub fn trees(self) -> impl Iterator<Item = (Tree, TreeRoot)> {
        TREE_ORDER.into_iter().zip([self.inode, self.logical, self.physical, self.retirement, self.retained])
    }

    fn validate(self, choice: Choice) -> Result<(), Error> {
        if self.dataset.0 == [0; 16] || choice.root.slot >= ARENA_SLOTS
            || choice.root.epoch == 0 || choice.root.epoch > choice.generation
        {
            return Err(Error::Descriptor);
        }
        let mut slots = [0; 7];
        slots[0] = choice.root.slot;
        let references = core::iter::once(self.namespace).chain(self.trees().map(|(_, root)| root.reference));
        for (index, reference) in references.enumerate() {
            if reference.slot >= ARENA_SLOTS || reference.epoch == 0
                || reference.epoch > choice.root.epoch || reference.sequence == 0
                || (reference.epoch == choice.root.epoch && reference.sequence >= choice.root.sequence)
                || slots[..=index].contains(&reference.slot)
            {
                return Err(Error::Reference);
            }
            slots[index + 1] = reference.slot;
        }
        if self.trees().any(|(tree, root)| root.level > if tree == Tree::Retirement { 1 } else { 3 }) {
            return Err(Error::Reference);
        }
        Ok(())
    }

    pub fn encode(self, identity: Identity, geometry: Geometry, choice: Choice, frame: &mut [u8; FRAME_BYTES]) -> Result<ArenaRef, Error> {
        self.validate(choice)?;
        let mut payload = [0; PAYLOAD];
        payload[..8].copy_from_slice(b"TIDAROT2");
        payload[8..24].copy_from_slice(&identity.member);
        payload[24..40].copy_from_slice(&self.dataset.0);
        payload[40..48].copy_from_slice(&choice.generation.to_le_bytes());
        payload[48..56].copy_from_slice(&choice.root.sequence.to_le_bytes());
        payload[56..64].copy_from_slice(&geometry.grains().to_le_bytes());
        payload[64..96].copy_from_slice(&choice.predecessor);
        payload[96..104].copy_from_slice(&geometry.member_bytes().to_le_bytes());
        write_reference(&mut payload[HEADER..HEADER + REF_BYTES], self.namespace);
        for (bytes, (_, root)) in payload[HEADER + REF_BYTES..].chunks_exact_mut(TREE_BYTES).zip(self.trees()) {
            write_reference(bytes, root.reference);
            bytes[56..58].copy_from_slice(&root.level.to_le_bytes());
        }
        let framed = crate::encode_into(frame_key(identity, choice.root), &payload, frame).map_err(Error::Authentication)?;
        Ok(ArenaRef { digest: framed.digest, ..choice.root })
    }

    pub fn verify(identity: Identity, geometry: Geometry, choice: Choice, frame: &[u8; FRAME_BYTES]) -> Result<Self, Error> {
        let payload = crate::verify(&FrameRef {
            key: frame_key(identity, choice.root), payload_len: PAYLOAD as u32, digest: choice.root.digest,
        }, frame).map_err(Error::Authentication)?;
        if &payload[..8] != b"TIDAROT2" || payload[8..24] != identity.member
            || u64_at(payload, 40) != choice.generation || u64_at(payload, 48) != choice.root.sequence
            || u64_at(payload, 56) != geometry.grains() || payload[64..96] != choice.predecessor
            || u64_at(payload, 96) != geometry.member_bytes()
        {
            return Err(Error::Descriptor);
        }
        let mut trees = payload[HEADER + REF_BYTES..].chunks_exact(TREE_BYTES).map(|bytes| {
            if bytes[58..64] != [0; 6] { return Err(Error::Descriptor); }
            Ok(TreeRoot { reference: decode_reference(bytes), level: u16::from_le_bytes(bytes[56..58].try_into().unwrap()) })
        });
        let root = Self {
            dataset: DatasetId(payload[24..40].try_into().unwrap()),
            namespace: decode_reference(&payload[HEADER..HEADER + REF_BYTES]),
            inode: trees.next().unwrap()?, logical: trees.next().unwrap()?, physical: trees.next().unwrap()?,
            retirement: trees.next().unwrap()?, retained: trees.next().unwrap()?,
        };
        root.validate(choice)?;
        Ok(root)
    }
}
