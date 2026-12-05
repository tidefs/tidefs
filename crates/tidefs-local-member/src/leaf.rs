// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded format-1 metadata leaves; all lengths checked before slicing a row.
use super::{Error, FramePlacement, MemberIdentity, VIRGIN};
use std::num::NonZeroU64;
use tidefs_canonical_frame::{FrameKey, FrameRef, Kind, MAX_PAYLOAD};

#[path = "leaf_framing.rs"]
mod framing;
#[path = "leaf_placement.rs"]
mod placement;
pub(super) use placement::{decode_ref, push_ref};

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
}

pub(super) fn u64_at(row: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(row[i..i + 8].try_into().unwrap())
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
    let p = decode_ref(bytes, id, parent_revision, key)?;
    let revision = NonZeroU64::new(p.frame.key.version).ok_or(Error::InvalidLeaf)?;
    include!("file_revision.inc")?;
    Ok(p)
}
pub(crate) fn kind_code(kind: Kind) -> u32 {
    match kind {
        Kind::Data => 1,
        Kind::Metadata => 2,
    }
}
