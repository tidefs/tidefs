// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Format-1 flat namespace. Frames must be authenticated before reading any row.
//! File names are ordered bytes, not UTF-8. Hard links share one inode row.
use super::leaf_wire::{decode_ref, u64_at, Edge, LeafError, Tree};
use super::wire::{DatasetId, FrameKey, Kind, ObjectId};
use core::num::NonZeroU64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NamespaceError {
    InvalidName,
    InvalidNamespace,
    Leaf(LeafError),
}

impl From<LeafError> for NamespaceError {
    fn from(error: LeafError) -> Self {
        Self::Leaf(error)
    }
}

pub fn valid_name(name: &[u8]) -> Result<(), NamespaceError> {
    if name.is_empty()
        || name.len() > 255
        || name == b"."
        || name == b".."
        || name.contains(&0)
        || name.contains(&b'/')
    {
        Err(NamespaceError::InvalidName)
    } else {
        Ok(())
    }
}
pub fn data_key(id: DatasetId, inode: NonZeroU64, v: NonZeroU64) -> FrameKey {
    let mut obj = [0; 16];
    obj[..8].copy_from_slice(b"TIDEINO\0");
    obj[8..].copy_from_slice(&inode.get().to_le_bytes());
    FrameKey {
        dataset: id,
        object: ObjectId(obj),
        version: v.get(),
        kind: Kind::Data,
        ordinal: 0,
    }
}
pub fn meta_key(id: DatasetId, role: Tree, v: NonZeroU64) -> FrameKey {
    let mut obj = [0; 16];
    obj[..10].copy_from_slice(b"TIDE:FS:v1");
    obj[15] = role as u8;
    FrameKey {
        dataset: id,
        object: ObjectId(obj),
        version: v.get(),
        kind: Kind::Metadata,
        ordinal: 0,
    }
}
pub fn filesystem_leaves(
    id: DatasetId,
    revision: u64,
    payload: &[u8],
) -> Result<[Edge; 2], NamespaceError> {
    let mut rows = Tree::FsRoot.rows(payload)?;
    let root = rows.next().ok_or(NamespaceError::InvalidNamespace)?;
    if rows.next().is_some() {
        return Err(NamespaceError::InvalidNamespace);
    }
    Ok([
        decode_ref(
            &root[..64],
            revision,
            |v| meta_key(id, Tree::Names, v),
            |_, _| false,
        )?,
        decode_ref(
            &root[64..],
            revision,
            |v| meta_key(id, Tree::Inodes, v),
            |_, _| false,
        )?,
    ])
}
pub fn name_row(row: &[u8], revision: u64) -> Result<(&[u8], NonZeroU64), NamespaceError> {
    let row: &[u8; 272] = row
        .try_into()
        .map_err(|_| NamespaceError::InvalidNamespace)?;
    let n = u16::from_le_bytes(row[..2].try_into().unwrap()) as usize;
    if n > 255 || row[2..8].iter().chain(&row[8 + n..264]).any(|&b| b != 0) {
        return Err(NamespaceError::InvalidNamespace);
    }
    let name = &row[8..8 + n];
    valid_name(name)?;
    let inode = NonZeroU64::new(u64_at(row, 264)).ok_or(NamespaceError::InvalidNamespace)?;
    if inode.get() > revision {
        return Err(NamespaceError::InvalidNamespace);
    }
    Ok((name, inode))
}
pub fn inode_row(
    row: &[u8],
    id: DatasetId,
    revision: u64,
    previous: Option<NonZeroU64>,
) -> Result<(NonZeroU64, Edge), NamespaceError> {
    let row: &[u8; 72] = row
        .try_into()
        .map_err(|_| NamespaceError::InvalidNamespace)?;
    let inode = NonZeroU64::new(u64_at(row, 0)).ok_or(NamespaceError::InvalidNamespace)?;
    if previous.is_some_and(|p| p >= inode) {
        return Err(NamespaceError::InvalidNamespace);
    }
    let edge = decode_ref(
        &row[8..],
        revision,
        |v| data_key(id, inode, v),
        |_, _| false,
    )?;
    if inode.get() > edge.frame.key.version {
        return Err(NamespaceError::InvalidNamespace);
    }
    Ok((inode, edge))
}
/// Unique inodes named by this directory. The one-leaf format bounds this
/// set by the name count (not by the inode numbers or disk capacity).
#[derive(Default)]
pub struct Links {
    ids: [u64; Tree::Names.limit()],
    count: usize,
}
impl Links {
    pub fn record(&mut self, n: NonZeroU64) -> Result<(), NamespaceError> {
        let n = n.get();
        if !self.ids[..self.count].contains(&n) {
            *self
                .ids
                .get_mut(self.count)
                .ok_or(NamespaceError::Leaf(LeafError::ProfileLimit))? = n;
            self.count += 1;
        }
        Ok(())
    }
    pub fn consume(&mut self, n: NonZeroU64) -> Result<(), NamespaceError> {
        let i = self.ids[..self.count]
            .iter()
            .position(|&id| id == n.get())
            .ok_or(NamespaceError::InvalidNamespace)?;
        self.count -= 1;
        self.ids.swap(i, self.count);
        Ok(())
    }
    pub fn finish(self) -> Result<(), NamespaceError> {
        if self.count != 0 {
            Err(NamespaceError::InvalidNamespace)
        } else {
            Ok(())
        }
    }
}
