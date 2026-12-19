// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Exact namespace index, name leaves, and retained-view descriptors.
use super::{root::{decode_reference, write_reference, TreeRoot}, u64_at, ArenaRef};
use crate::{DatasetId, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES};

pub const NAME_LEAF_LIMIT: usize = 14;
pub const NAME_SPLIT: usize = NAME_LEAF_LIMIT / 2;
pub const NAME_INDEX_LIMIT: usize = 12;
pub const NAME_LIMIT: usize = NAME_INDEX_LIMIT * NAME_SPLIT;
const NAME_BYTES: usize = 280;
const NAME_HEADER: usize = 24;
const NAMESPACE_BYTES: usize = NAME_HEADER + NAME_LEAF_LIMIT * NAME_BYTES;
const EDGE_BYTES: usize = 256 + 56;
const NAME_INDEX_BYTES: usize = NAME_HEADER + NAME_INDEX_LIMIT * EDGE_BYTES;
const VIEW_BYTES: usize = 216;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Frame(crate::FrameError),
    Descriptor,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct InodeKey(pub u64, pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Name<'a> {
    pub inode: InodeKey,
    pub name: &'a [u8],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NameEdge<'a> {
    pub first: &'a [u8],
    pub leaf: ArenaRef,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetainedView {
    pub namespace: ArenaRef,
    pub inode: TreeRoot,
    pub logical: TreeRoot,
}

fn key(dataset: DatasetId, reference: ArenaRef, object: &[u8; 16]) -> FrameKey {
    FrameKey { kind: Kind::Metadata, object: ObjectId(*object), version: reference.epoch,
        ordinal: reference.slot, dataset }
}

fn verify<'a>(key: FrameKey, reference: ArenaRef, len: usize, frame: &'a [u8; FRAME_BYTES]) -> Result<&'a [u8], Error> {
    crate::verify(&FrameRef { key, payload_len: len as u32, digest: reference.digest }, frame).map_err(Error::Frame)
}

const NAME_INDEX: &[u8; 16] = b"TIDE:ARENA:NIDX\0";
const NAMESPACE: &[u8; 16] = b"TIDE:ARENA:NAME\0";
const VIEW: &[u8; 16] = b"TIDE:ARENA:VIEW\0";

fn checked_names(payload: &[u8], reference: ArenaRef) -> Result<impl ExactSizeIterator<Item = Name<'_>> + DoubleEndedIterator + Clone, Error> {
    let count = u64_at(payload, 16);
    if u64_at(payload, 0) != reference.sequence || payload[8..16] != *b"TIDARNS1"
        || count == 0 || count > NAME_LEAF_LIMIT as u64
    {
        return Err(Error::Descriptor);
    }
    let end = NAME_HEADER + count as usize * NAME_BYTES;
    if payload[end..].iter().any(|&b| b != 0) { return Err(Error::Descriptor); }
    let slots = payload[NAME_HEADER..end].chunks_exact(NAME_BYTES);
    let mut previous: Option<&[u8]> = None;
    for row in slots.clone() {
        let len = row[16] as usize;
        let name = &row[17..17 + len];
        if u64_at(row, 0) < 2 || u64_at(row, 8) == 0 || name.is_empty()
            || name == b"." || name == b".." || name.iter().any(|&b| b == 0 || b == b'/')
            || row[17 + len..].iter().any(|&b| b != 0) || previous.is_some_and(|p| p >= name)
        {
            return Err(Error::Descriptor);
        }
        previous = Some(name);
    }
    Ok(slots.map(|row| Name { inode: InodeKey(u64_at(row, 0), u64_at(row, 8)), name: &row[17..17 + row[16] as usize] }))
}

pub fn verify_name_leaf(dataset: DatasetId, reference: ArenaRef, frame: &[u8; FRAME_BYTES]) -> Result<impl ExactSizeIterator<Item = Name<'_>> + DoubleEndedIterator + Clone, Error> {
    checked_names(verify(key(dataset, reference, NAMESPACE), reference, NAMESPACE_BYTES, frame)?, reference)
}

pub fn encode_name_leaf(dataset: DatasetId, reference: ArenaRef, names: &[Name<'_>], frame: &mut [u8; FRAME_BYTES]) -> Result<ArenaRef, Error> {
    if names.len() > NAME_LEAF_LIMIT { return Err(Error::Descriptor); }
    let mut payload = [0; NAMESPACE_BYTES];
    payload[..8].copy_from_slice(&reference.sequence.to_le_bytes());
    payload[8..16].copy_from_slice(b"TIDARNS1");
    payload[16..24].copy_from_slice(&(names.len() as u64).to_le_bytes());
    for (name, row) in names.iter().zip(payload[NAME_HEADER..].chunks_exact_mut(NAME_BYTES)) {
        let len = u8::try_from(name.name.len()).map_err(|_| Error::Descriptor)?;
        row[..8].copy_from_slice(&name.inode.0.to_le_bytes());
        row[8..16].copy_from_slice(&name.inode.1.to_le_bytes());
        row[16] = len;
        row[17..17 + name.name.len()].copy_from_slice(name.name);
    }
    let _ = checked_names(&payload, reference)?;
    let encoded = crate::encode_into(key(dataset, reference, NAMESPACE), &payload, frame).map_err(Error::Frame)?;
    Ok(ArenaRef { digest: encoded.digest, ..reference })
}

fn checked_index(payload: &[u8], parent: ArenaRef) -> Result<impl ExactSizeIterator<Item = NameEdge<'_>>, Error> {
    let count = u64_at(payload, 16);
    if u64_at(payload, 0) != parent.sequence || payload[8..16] != *b"TIDARIX1"
        || count == 0 || count > NAME_INDEX_LIMIT as u64
    { return Err(Error::Descriptor); }
    let end = NAME_HEADER + count as usize * EDGE_BYTES;
    if payload[end..].iter().any(|&b| b != 0) { return Err(Error::Descriptor); }
    let rows = payload[NAME_HEADER..end].chunks_exact(EDGE_BYTES);
    let decode = |row: &'_ [u8]| decode_reference(&row[256..]);
    let mut previous = None;
    let mut slots = [0; NAME_INDEX_LIMIT];
    for (i, row) in rows.clone().enumerate() {
        let len = row[0] as usize;
        let first = &row[1..1 + len];
        let leaf = decode(row);
        if crate::namespace_wire::valid_name(first).is_err()
            || row[1 + len..256].iter().any(|&b| b != 0)
            || previous.is_some_and(|p| p >= first)
            || !leaf.precedes(parent) || slots[..i].contains(&leaf.slot)
        { return Err(Error::Descriptor); }
        previous = Some(first);
        slots[i] = leaf.slot;
    }
    Ok(rows.map(move |row| NameEdge { first: &row[1..1 + row[0] as usize], leaf: decode(row) }))
}

pub fn verify_name_index(dataset: DatasetId, reference: ArenaRef, frame: &[u8; FRAME_BYTES])
    -> Result<impl ExactSizeIterator<Item = NameEdge<'_>>, Error> {
    checked_index(verify(key(dataset, reference, NAME_INDEX), reference, NAME_INDEX_BYTES, frame)?, reference)
}

pub fn encode_name_index(dataset: DatasetId, reference: ArenaRef, edges: &[NameEdge<'_>], frame: &mut [u8; FRAME_BYTES]) -> Result<ArenaRef, Error> {
    if edges.len() > NAME_INDEX_LIMIT { return Err(Error::Descriptor); }
    let mut payload = [0; NAME_INDEX_BYTES];
    payload[..8].copy_from_slice(&reference.sequence.to_le_bytes());
    payload[8..16].copy_from_slice(b"TIDARIX1");
    payload[16..24].copy_from_slice(&(edges.len() as u64).to_le_bytes());
    for (edge, row) in edges.iter().zip(payload[NAME_HEADER..].chunks_exact_mut(EDGE_BYTES)) {
        row[0] = u8::try_from(edge.first.len()).map_err(|_| Error::Descriptor)?;
        row[1..1 + edge.first.len()].copy_from_slice(edge.first);
        write_reference(&mut row[256..], edge.leaf);
    }
    let _ = checked_index(&payload, reference)?;
    let encoded = crate::encode_into(key(dataset, reference, NAME_INDEX), &payload, frame).map_err(Error::Frame)?;
    Ok(ArenaRef { digest: encoded.digest, ..reference })
}

/// The exact index key is the leaf's first name, not merely a hint.
pub fn verify_name_range<'a>(dataset: DatasetId, edge: NameEdge<'_>, upper: Option<&[u8]>, multiple: bool, frame: &'a [u8; FRAME_BYTES])
    -> Result<impl ExactSizeIterator<Item = Name<'a>> + DoubleEndedIterator + Clone, Error> {
    let names = verify_name_leaf(dataset, edge.leaf, frame)?;
    if multiple && names.len() < NAME_SPLIT { return Err(Error::Descriptor); }
    if names.clone().next().is_none_or(|first| first.name != edge.first)
        || names.clone().next_back().is_some_and(|last| upper.is_some_and(|u| last.name >= u))
    { return Err(Error::Descriptor); }
    Ok(names)
}

impl RetainedView {
    fn validate(self, reference: ArenaRef) -> Result<(), Error> {
        let slots = [self.namespace, self.inode.reference, self.logical.reference];
        if self.inode.level > 3 || self.logical.level > 3 || slots.iter().enumerate().any(|(i, r)| {
            !r.precedes(reference) || slots[..i].iter().any(|p| p.slot == r.slot)
        }) { return Err(Error::Descriptor); }
        Ok(())
    }

    pub fn verify(dataset: DatasetId, reference: ArenaRef, id: u64, generation: u64, frame: &[u8; FRAME_BYTES]) -> Result<Self, Error> {
        let payload = verify(key(dataset, reference, VIEW), reference, VIEW_BYTES, frame)?;
        if &payload[..8] != b"TIDARVW1" || u64_at(payload, 8) != reference.sequence
            || u64_at(payload, 16) != id || u64_at(payload, 24) != generation
            || payload[146..152] != [0; 6] || payload[210..216] != [0; 6]
        { return Err(Error::Descriptor); }
        let tree = |offset| TreeRoot { reference: decode_reference(&payload[offset..offset+56]),
            level: u16::from_le_bytes(payload[offset+56..offset+58].try_into().unwrap()) };
        let view = Self { namespace: decode_reference(&payload[32..88]), inode: tree(88), logical: tree(152) };
        view.validate(reference)?;
        Ok(view)
    }

    pub fn encode(self, dataset: DatasetId, reference: ArenaRef, id: u64, generation: u64, frame: &mut [u8; FRAME_BYTES]) -> Result<ArenaRef, Error> {
        self.validate(reference)?;
        let mut payload = [0; VIEW_BYTES];
        payload[..8].copy_from_slice(b"TIDARVW1");
        payload[8..16].copy_from_slice(&reference.sequence.to_le_bytes());
        payload[16..24].copy_from_slice(&id.to_le_bytes());
        payload[24..32].copy_from_slice(&generation.to_le_bytes());
        write_reference(&mut payload[32..88], self.namespace);
        for (offset, tree) in [(88, self.inode), (152, self.logical)] {
            write_reference(&mut payload[offset..offset+56], tree.reference);
            payload[offset+56..offset+58].copy_from_slice(&tree.level.to_le_bytes());
        }
        let encoded = crate::encode_into(key(dataset, reference, VIEW), &payload, frame).map_err(Error::Frame)?;
        Ok(ArenaRef { digest: encoded.digest, ..reference })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATASET: DatasetId = DatasetId([1; 16]);

    fn reference(slot: u64) -> ArenaRef {
        ArenaRef { slot, epoch: 1, sequence: slot + 1, digest: [0; 32] }
    }

    #[test]
    fn full_byte_ranges_reject_wrong_edges_and_underfull_leaves() {
        let prefix = [0xff; 255];
        let names = [
            Name { inode: InodeKey(2, 1), name: &prefix[..254] },
            Name { inode: InodeKey(3, 1), name: &prefix },
        ];
        let mut frame = [0; FRAME_BYTES];
        let leaf = encode_name_leaf(DATASET, reference(0), &names, &mut frame).unwrap();
        let edge = NameEdge { first: names[0].name, leaf };
        assert!(verify_name_range(DATASET, edge, None, false, &frame).unwrap().eq(names));
        assert!(verify_name_range(DATASET, edge, Some(&prefix), false, &frame).is_err());
        assert!(verify_name_range(DATASET, NameEdge { first: &prefix, leaf }, None, false, &frame).is_err());
        assert!(verify_name_range(DATASET, edge, None, true, &frame).is_err());
        assert!(encode_name_index(DATASET, reference(1), &[edge, NameEdge { first: &prefix, leaf }], &mut frame).is_err());
        assert!(encode_name_index(DATASET, reference(0), &[edge], &mut frame).is_err());
    }
}
