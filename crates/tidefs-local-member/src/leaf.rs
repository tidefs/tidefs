// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded format-1 metadata leaves; all lengths checked before slicing a row.
use super::{Error, FramePlacement, MemberIdentity, VIRGIN};
use std::num::NonZeroU64;
use tidefs_canonical_frame::{FrameKey, FrameRef, Kind, MAX_PAYLOAD};

const HEADER: usize = 24;
#[derive(Clone, Copy)]
pub(super) enum Tree {
    FileChunks = 16,
    Catalog = 1,
    Free = 2,
    Lifecycle = 3,
    Volume = 4,
    FsRoot = 5,
    Names = 6,
    Inodes = 7,
}
impl Tree {
    pub const fn stride(self) -> usize {
        match self {
            Self::Catalog => 96,
            Self::FileChunks => 64,
            Self::Free | Self::Lifecycle => 16,
            Self::Volume | Self::Inodes => 72,
            Self::Names => 272,
            Self::FsRoot => 128,
        }
    }
    pub const fn limit(self) -> usize {
        (MAX_PAYLOAD - HEADER) / self.stride()
    }
    fn header(self, count: usize) -> Result<[u8; HEADER], Error> {
        if count > self.limit() {
            return Err(Error::ProfileLimit);
        }
        let mut h = [0; HEADER];
        h[..8].copy_from_slice(b"TIDELEAF");
        h[8..10].copy_from_slice(&1u16.to_le_bytes());
        h[10..12].copy_from_slice(&(self as u16).to_le_bytes()); // level/flags zero: ordinary leaf
        h[16..18].copy_from_slice(&(count as u16).to_le_bytes());
        h[18..20].copy_from_slice(&(self.stride() as u16).to_le_bytes());
        Ok(h)
    }
    pub fn encode(self, rows: &[u8]) -> Result<Vec<u8>, Error> {
        if rows.len() % self.stride() != 0 {
            return Err(Error::InvalidLeaf);
        }
        let mut out = self.header(rows.len() / self.stride())?.to_vec();
        out.extend_from_slice(rows);
        Ok(out)
    }
    pub fn rows(self, bytes: &[u8]) -> Result<std::slice::ChunksExact<'_, u8>, Error> {
        let header = bytes.get(..HEADER).ok_or(Error::InvalidLeaf)?;
        let n = u16::from_le_bytes(header[16..18].try_into().unwrap()) as usize;
        if header != self.header(n)? || bytes.len() != HEADER + n * self.stride() {
            return Err(Error::InvalidLeaf);
        }
        Ok(bytes[HEADER..].chunks_exact(self.stride()))
    }
}

pub(super) fn u64_at(row: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(row[i..i + 8].try_into().unwrap())
}
// Caller supplies the type, dataset/object and ordinal from the parent edge.
pub(super) fn decode_ref(
    bytes: &[u8],
    id: MemberIdentity,
    parent_revision: u64,
    key: impl FnOnce(NonZeroU64) -> FrameKey,
) -> Result<FramePlacement, Error> {
    decode_ref_since(bytes, id, NonZeroU64::MIN, parent_revision, key)
}
// File objects use their birth generation as the lower bound. Generic
// metadata edges only require a nonzero revision no later than their parent.
pub(super) fn decode_ref_since(
    bytes: &[u8],
    id: MemberIdentity,
    birth: NonZeroU64,
    parent_revision: u64,
    key: impl FnOnce(NonZeroU64) -> FrameKey,
) -> Result<FramePlacement, Error> {
    let r: &[u8; 64] = bytes.try_into().map_err(|_| Error::InvalidLeaf)?;
    let revision = NonZeroU64::new(u64_at(r, 16)).ok_or(Error::InvalidLeaf)?;
    let key = key(revision);
    let len = u32::from_le_bytes(r[24..28].try_into().unwrap());
    if len > MAX_PAYLOAD as u32
        || u64_at(r, 8) != VIRGIN.get()
        || r[28..32] != kind_code(key.kind).to_le_bytes()
    {
        return Err(Error::InvalidLeaf);
    }
    include!("file_revision.inc")?;
    Ok(FramePlacement {
        identity: id,
        offset: u64_at(r, 0),
        allocation_generation: VIRGIN,
        frame: FrameRef {
            key,
            payload_len: len,
            digest: r[32..64].try_into().unwrap(),
        },
    })
}
fn kind_code(kind: Kind) -> u32 {
    match kind {
        Kind::Data => 1,
        Kind::Metadata => 2,
    }
}
pub(super) fn push_ref(bytes: &mut Vec<u8>, p: &FramePlacement) {
    bytes.extend_from_slice(&p.offset.to_le_bytes());
    bytes.extend_from_slice(&p.allocation_generation.get().to_le_bytes());
    bytes.extend_from_slice(&p.frame.key.version.to_le_bytes());
    bytes.extend_from_slice(&p.frame.payload_len.to_le_bytes());
    bytes.extend_from_slice(&kind_code(p.frame.key.kind).to_le_bytes());
    bytes.extend_from_slice(&p.frame.digest);
}
