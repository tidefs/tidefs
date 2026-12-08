// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Immutable filesystem extent-map payloads. Pool receipt and manifest checks
//! are performed by the caller before an object can authorize allocator state.

use std::collections::BTreeMap;
use std::io::Cursor;

use tidefs_extent_map::ExtentMap;
use tidefs_local_object_store::ObjectKey;
use tidefs_types_vfs_core::InodeId;

use crate::encoding::Decoder;
use crate::error::FileSystemError;
use crate::object_keys::FilesystemObjectKeyspace;
use crate::types::InodeRecord;
use crate::Result;

const MAGIC: [u8; 8] = *b"VFSEMAP1";
const HEADER_BYTES: usize = MAGIC.len() + 16;
const DOMAIN: &[u8] = b"tidefs:filesystem:immutable-extent-map:v1";

pub(crate) fn encode(inode: InodeId, birth: u64, map: &ExtentMap) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&MAGIC);
    bytes.extend_from_slice(&inode.get().to_le_bytes());
    bytes.extend_from_slice(&birth.to_le_bytes());
    map.serialize(&mut bytes)
        .map_err(|_| FileSystemError::CorruptState {
            reason: "extent map serialization failed",
        })?;
    Ok(bytes)
}

/// Retarget the exact same serialized body if it must be staged at a new birth.
pub(crate) fn set_birth(bytes: &mut [u8], birth: u64) {
    bytes[MAGIC.len() + 8..HEADER_BYTES].copy_from_slice(&birth.to_le_bytes());
}

/// The authenticated manifest commits to this digest through its object key.
/// Neither a checksum collision nor caller-provided dirty tracking can make a
/// different extent map match the predecessor reference.
pub(crate) fn object_key(keyspace: FilesystemObjectKeyspace, bytes: &[u8]) -> ObjectKey {
    let mut hasher = blake3::Hasher::new();
    hasher.update(DOMAIN);
    hasher.update(bytes);
    keyspace.scope(ObjectKey::from_bytes32(*hasher.finalize().as_bytes()))
}

pub(crate) fn decode(bytes: &[u8]) -> Result<((InodeId, u64), ExtentMap)> {
    let mut decoder = Decoder::new("immutable transaction extent map", bytes);
    decoder.expect_magic(MAGIC)?;
    let inode = InodeId::new(decoder.read_u64()?);
    let birth = decoder.read_u64()?;
    if inode.get() == 0 || birth == 0 {
        return Err(FileSystemError::CorruptState {
            reason: "immutable extent map has zero owner or birth",
        });
    }
    let body = &bytes[HEADER_BYTES..];
    let mut cursor = Cursor::new(body);
    let map = ExtentMap::deserialize(&mut cursor).map_err(|_| FileSystemError::CorruptState {
        reason: "transaction extent map did not decode",
    })?;
    if cursor.position() != body.len() as u64 {
        return Err(FileSystemError::CorruptState {
            reason: "transaction extent map has trailing bytes",
        });
    }
    Ok(((inode, birth), map))
}

fn verify_binding(
    inode_birth: (InodeId, u64),
    transaction: u64,
    keyspace: FilesystemObjectKeyspace,
    key: ObjectKey,
    bytes: &[u8],
) -> Result<()> {
    if inode_birth.1 > transaction || object_key(keyspace, bytes) != key {
        return Err(FileSystemError::CorruptState {
            reason: "immutable extent map does not match its key or is newer than its root",
        });
    }
    Ok(())
}

/// Resolve an authenticated reference against the containing root's inode set.
pub(crate) fn decode_owned(
    bytes: &[u8],
    key: ObjectKey,
    transaction: u64,
    keyspace: FilesystemObjectKeyspace,
    inodes: &BTreeMap<InodeId, InodeRecord>,
) -> Result<(InodeId, u64, ExtentMap)> {
    let ((inode_id, birth), map) = decode(bytes)?;
    verify_binding((inode_id, birth), transaction, keyspace, key, bytes)?;
    let inode = inodes.get(&inode_id).ok_or(FileSystemError::CorruptState {
        reason: "transaction extent-map key does not match a committed inode",
    })?;
    if !inode.is_file_like() {
        return Err(FileSystemError::CorruptState {
            reason: "transaction extent map belongs to a non-file inode",
        });
    }
    Ok((inode_id, birth, map))
}
