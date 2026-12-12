// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use tidefs_types_vfs_core::{InodeId, NodeKind};

use crate::encoding::{decode_inode, try_encode_inode, Decoder};
use crate::error::FileSystemError;
use crate::{InodeRecord, Result};

use crate::root_authentication_wire::{
    INODE_PAGE_COUNT_MAX as MAX_INODES, INODE_PAGE_MAGIC as MAGIC, INODE_PAGE_MAX as MAX_BYTES,
};

// A packed inode has no dependent content or directory row to interleave in
// the manifest. The ordinary singleton also represents objects of this kind.
pub(crate) fn can_pack(inode: &InodeRecord) -> bool {
    inode.kind() == NodeKind::File
        && inode.is_file_like()
        && inode.size == 0
        && inode.nlink != 0
        && inode.xattrs.is_empty()
        && inode.dir_storage_kind == 0
        && inode.xattr_storage_kind == 0
}

fn next_after(previous: InodeId, current: InodeId) -> bool {
    previous.get().checked_add(1) == Some(current.get())
}

pub(crate) struct InodeObject {
    pub(crate) ids: Vec<InodeId>,
    bytes: Vec<u8>,
}

impl InodeObject {
    pub(crate) fn new(first: InodeId, bytes: &[u8]) -> Self {
        let mut framed = Vec::with_capacity(MAX_BYTES);
        framed.extend_from_slice(&MAGIC);
        framed.extend_from_slice(&0u64.to_le_bytes());
        framed.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        framed.extend_from_slice(bytes);
        Self {
            ids: vec![first],
            bytes: framed,
        }
    }

    pub(crate) fn can_append(&self, next: InodeId) -> bool {
        self.ids.len() < MAX_INODES && next_after(*self.ids.last().unwrap(), next)
    }

    pub(crate) fn append(&mut self, next: InodeId, bytes: &[u8]) -> bool {
        if !self.can_append(next) || self.bytes.len() + 4 + bytes.len() > MAX_BYTES {
            return false;
        }
        self.bytes
            .extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        self.bytes.extend_from_slice(bytes);
        self.ids.push(next);
        true
    }

    pub(crate) fn finish(&mut self) -> &[u8] {
        if self.ids.len() == 1 {
            return &self.bytes[20..];
        }
        self.bytes[8..16].copy_from_slice(&(self.ids.len() as u64).to_le_bytes());
        &self.bytes
    }
}

pub(crate) fn decode_object(bytes: &[u8]) -> Result<Vec<InodeRecord>> {
    if !bytes.starts_with(&MAGIC) {
        return decode_canonical(bytes).map(|inode| vec![inode]);
    }
    let mut decoder = Decoder::new("filesystem transaction inode page", bytes);
    decoder.expect_magic(MAGIC)?;
    let count = decoder.read_count_bounded(MAX_INODES)?;
    if bytes.len() > MAX_BYTES || count < 2 {
        return Err(invalid_page());
    }
    let mut rows = Vec::with_capacity(count);
    let mut previous = None;
    for _ in 0..count {
        let len = decoder.read_u32()? as usize;
        let inode = decode_canonical(decoder.read_bytes(len)?)?;
        if !can_pack(&inode) || previous.is_some_and(|id| !next_after(id, inode.inode_id)) {
            return Err(invalid_page());
        }
        previous = Some(inode.inode_id);
        rows.push(inode);
    }
    decoder.finish()?;
    Ok(rows)
}

fn decode_canonical(bytes: &[u8]) -> Result<InodeRecord> {
    let inode = decode_inode(bytes)?;
    if try_encode_inode(&inode)? != bytes {
        return Err(FileSystemError::CorruptState {
            reason: "transaction manifest inode object does not match loaded state",
        });
    }
    Ok(inode)
}

fn invalid_page() -> FileSystemError {
    FileSystemError::Decode {
        object: "filesystem transaction inode page",
        reason: "invalid packed inode membership or extent",
    }
}
