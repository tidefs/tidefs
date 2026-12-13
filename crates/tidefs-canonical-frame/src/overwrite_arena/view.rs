// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Immutable namespace and retained view descriptors for the first carrier.
use super::{root::{decode_reference, write_reference, TreeRoot}, u64_at, ArenaRef};
use crate::{DatasetId, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES};

pub const NAME_LIMIT: usize = 14;
const NAME_BYTES: usize = 280;
const NAME_HEADER: usize = 24;
const NAMESPACE_BYTES: usize = NAME_HEADER + NAME_LIMIT * NAME_BYTES;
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

const NAMESPACE: &[u8; 16] = b"TIDE:ARENA:NAME\0";
const VIEW: &[u8; 16] = b"TIDE:ARENA:VIEW\0";

fn checked_names(payload: &[u8], reference: ArenaRef) -> Result<impl Iterator<Item = Name<'_>>, Error> {
    let count = u64_at(payload, 16);
    if u64_at(payload, 0) != reference.sequence || payload[8..16] != *b"TIDARNS1"
        || count == 0 || count > NAME_LIMIT as u64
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

pub fn verify_namespace(dataset: DatasetId, reference: ArenaRef, frame: &[u8; FRAME_BYTES]) -> Result<impl Iterator<Item = Name<'_>>, Error> {
    checked_names(verify(key(dataset, reference, NAMESPACE), reference, NAMESPACE_BYTES, frame)?, reference)
}

pub fn encode_namespace(dataset: DatasetId, reference: ArenaRef, names: &[Name<'_>], frame: &mut [u8; FRAME_BYTES]) -> Result<ArenaRef, Error> {
    if names.len() > NAME_LIMIT { return Err(Error::Descriptor); }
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
