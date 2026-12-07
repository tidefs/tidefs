// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded format-1 metadata leaves; all lengths checked before slicing a row.
use super::{Error, FramePlacement, MemberIdentity};
use std::num::NonZeroU64;
use tidefs_canonical_frame::leaf_wire::{self, kind_code, LeafError};
pub(super) use tidefs_canonical_frame::leaf_wire::{u64_at, Tree};
use tidefs_canonical_frame::FrameKey;

impl From<LeafError> for Error {
    fn from(error: LeafError) -> Self {
        match error {
            LeafError::InvalidLeaf => Self::InvalidLeaf,
            LeafError::ProfileLimit => Self::ProfileLimit,
        }
    }
}
pub(super) trait EncodeLeaf {
    fn encode(self, rows: &[u8]) -> Result<Vec<u8>, Error>;
}
impl EncodeLeaf for Tree {
    fn encode(self, rows: &[u8]) -> Result<Vec<u8>, Error> {
        if rows.len() % self.stride() != 0 {
            return Err(Error::InvalidLeaf);
        }
        let mut out = self.header(rows.len() / self.stride())?.to_vec();
        out.extend_from_slice(rows);
        Ok(out)
    }
}

pub(super) fn decode_ref(
    bytes: &[u8],
    id: MemberIdentity,
    parent_revision: u64,
    key: impl FnOnce(NonZeroU64) -> FrameKey,
) -> Result<FramePlacement, Error> {
    decode_using(bytes, id, parent_revision, key, None)
}
pub(super) fn decode_using(
    bytes: &[u8],
    id: MemberIdentity,
    parent_revision: u64,
    key: impl FnOnce(NonZeroU64) -> FrameKey,
    volume_layout: Option<super::Layout>,
) -> Result<FramePlacement, Error> {
    let edge = leaf_wire::decode_ref(bytes, parent_revision, key, |offset, key| {
        volume_layout.is_some_and(|layout| layout.external_key(offset, key))
    })?;
    Ok(FramePlacement {
        identity: id,
        offset: edge.offset,
        allocation_generation: edge.allocation_generation,
        frame: edge.frame,
    })
}
pub(super) fn push_ref(bytes: &mut Vec<u8>, p: &FramePlacement) {
    bytes.extend_from_slice(&p.offset.to_le_bytes());
    bytes.extend_from_slice(&p.allocation_generation.get().to_le_bytes());
    bytes.extend_from_slice(&p.frame.key.version.to_le_bytes());
    bytes.extend_from_slice(&p.frame.payload_len.to_le_bytes());
    bytes.extend_from_slice(&kind_code(p.frame.key.kind).to_le_bytes());
    bytes.extend_from_slice(&p.frame.digest);
}
