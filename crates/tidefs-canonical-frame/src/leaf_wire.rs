// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Structural checks for bounded format-1 metadata leaves and their edges.
//! Callers must verify the frame before interpreting a leaf and must check
//! the referenced physical placement against the member's active profile.
use super::wire::{FrameKey, FrameRef, Kind, MAX_PAYLOAD};
use core::num::NonZeroU64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeafError {
    InvalidLeaf,
    ProfileLimit,
}

pub(crate) const HEADER: usize = 24;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tree {
    Catalog = 1,
    Free = 2,
    Lifecycle = 3,
    Volume = 4,
    FsRoot = 5,
    Names = 6,
    Inodes = 7,
    VolumeSnapshots = 8,
    VolumeIndex = 9,
    FilesystemBinding = 10, // retired unbounded voter profile
    FilesystemWindowBinding = 11,
}
impl Tree {
    pub const fn stride(self) -> usize {
        match self {
            Self::Catalog => 96,
            Self::Free | Self::Lifecycle => 16,
            Self::Volume | Self::VolumeIndex | Self::Inodes => 72,
            Self::Names => 272,
            Self::FsRoot => 128,
            Self::VolumeSnapshots => 112,
            Self::FilesystemBinding | Self::FilesystemWindowBinding => 176,
        }
    }
    pub const fn limit(self) -> usize {
        (MAX_PAYLOAD - HEADER) / self.stride()
    }
    pub fn header(self, count: usize) -> Result<[u8; HEADER], LeafError> {
        if count > self.limit() {
            return Err(LeafError::ProfileLimit);
        }
        let mut h = [0; HEADER];
        h[..8].copy_from_slice(b"TIDELEAF");
        h[8..10].copy_from_slice(&1u16.to_le_bytes());
        h[10..12].copy_from_slice(&(self as u16).to_le_bytes()); // level/flags zero: ordinary leaf
        h[16..18].copy_from_slice(&(count as u16).to_le_bytes());
        h[18..20].copy_from_slice(&(self.stride() as u16).to_le_bytes());
        Ok(h)
    }
    pub fn rows(self, bytes: &[u8]) -> Result<core::slice::ChunksExact<'_, u8>, LeafError> {
        let header = bytes.get(..HEADER).ok_or(LeafError::InvalidLeaf)?;
        let n = u16::from_le_bytes(header[16..18].try_into().unwrap()) as usize;
        if header != self.header(n)? || bytes.len() != HEADER + n * self.stride() {
            return Err(LeafError::InvalidLeaf);
        }
        Ok(bytes[HEADER..].chunks_exact(self.stride()))
    }
}

/// The one canonical append-only free-leaf encoder. An exhausted member
/// encodes an empty leaf, not a row with a zero length.
pub fn append_suffix(start: u64, end: u64, out: &mut [u8; HEADER + 16]) -> Option<&[u8]> {
    let len = super::member_label::append_suffix_len(start, end)?;
    out[..HEADER].copy_from_slice(&Tree::Free.header(usize::from(len != 0)).ok()?);
    if len == 0 {
        return Some(&out[..HEADER]);
    }
    out[HEADER..HEADER + 8].copy_from_slice(&start.to_le_bytes());
    out[HEADER + 8..].copy_from_slice(&len.to_le_bytes());
    Some(out)
}
pub const APPEND_SUFFIX_BYTES: usize = HEADER + 16;

pub fn u64_at(row: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(row[i..i + 8].try_into().unwrap())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Edge {
    pub offset: u64,
    pub allocation_generation: NonZeroU64,
    pub frame: FrameRef,
}

/// Encode the placement independently of the leaf carrying it. Callers must
/// validate the edge against a trusted graph or an allocated write grant.
pub fn encode_ref(edge: &Edge) -> [u8; 64] {
    let mut row = [0; 64];
    row[..8].copy_from_slice(&edge.offset.to_le_bytes());
    row[8..16].copy_from_slice(&edge.allocation_generation.get().to_le_bytes());
    row[16..24].copy_from_slice(&edge.frame.key.version.to_le_bytes());
    row[24..28].copy_from_slice(&edge.frame.payload_len.to_le_bytes());
    row[28..32].copy_from_slice(&kind_code(edge.frame.key.kind).to_le_bytes());
    row[32..].copy_from_slice(&edge.frame.digest);
    row
}

pub fn decode_ref(
    bytes: &[u8],
    parent_revision: u64,
    key: impl FnOnce(NonZeroU64) -> FrameKey,
    is_external: impl FnOnce(u64, &FrameKey) -> bool,
) -> Result<Edge, LeafError> {
    let r: &[u8; 64] = bytes.try_into().map_err(|_| LeafError::InvalidLeaf)?;
    let offset = u64_at(r, 0);
    let revision = NonZeroU64::new(u64_at(r, 16)).ok_or(LeafError::InvalidLeaf)?;
    let allocation_generation = NonZeroU64::new(u64_at(r, 8)).ok_or(LeafError::InvalidLeaf)?;
    let key = key(revision);
    let len = u32::from_le_bytes(r[24..28].try_into().unwrap());
    let allocation_ok = if is_external(offset, &key) {
        (revision.get()..=parent_revision).contains(&allocation_generation.get())
    } else {
        allocation_generation == NonZeroU64::MIN || allocation_generation == revision
    };
    if revision.get() > parent_revision
        || len > MAX_PAYLOAD as u32
        || !allocation_ok
        || r[28..32] != kind_code(key.kind).to_le_bytes()
    {
        return Err(LeafError::InvalidLeaf);
    }
    Ok(Edge {
        offset,
        allocation_generation,
        frame: FrameRef {
            key,
            payload_len: len,
            digest: r[32..64].try_into().unwrap(),
        },
    })
}

pub const fn kind_code(kind: Kind) -> u32 {
    match kind {
        Kind::Data => 1,
        Kind::Metadata => 2,
    }
}
