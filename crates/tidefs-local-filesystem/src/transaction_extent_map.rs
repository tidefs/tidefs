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
use crate::extent_map_group_wire as group;
use crate::object_keys::FilesystemObjectKeyspace;
use crate::types::{InodeRecord, TransactionManifestEntry};
use crate::Result;

const MAGIC: [u8; 8] = *b"VFSEMAP1";
const HEADER_BYTES: usize = MAGIC.len() + 16;
const DOMAIN: &[u8] = b"tidefs:filesystem:immutable-extent-map:v1";

#[cfg(test)]
pub(crate) fn encode(inode: InodeId, birth: u64, map: &ExtentMap) -> Result<Vec<u8>> {
    Ok(encode_storage(inode, birth, map)?.root)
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
    Ok(((inode, birth), decode_body(&bytes[HEADER_BYTES..])?))
}

fn decode_body(body: &[u8]) -> Result<ExtentMap> {
    let mut cursor = Cursor::new(body);
    let map = ExtentMap::deserialize(&mut cursor).map_err(|_| FileSystemError::CorruptState {
        reason: "transaction extent map did not decode",
    })?;
    if cursor.position() != body.len() as u64 {
        return Err(FileSystemError::CorruptState {
            reason: "transaction extent map has trailing bytes",
        });
    }
    Ok(map)
}

// A large allocator map has two growing streams (ID/refcount records and
// extent records). Page them independently so an appended ID cannot shift
// every immutable extent page. Both concatenate to the ordinary VXMP body.
const PAGE: usize = 8192;
const INLINE: usize = 2 * PAGE;
const PAGED: &[u8; 8] = b"VFSEMIDX";
const LEAF: &[u8; 8] = b"VFSEMPAG";
const LEAF_HEADER: usize = 24;

fn corrupt() -> FileSystemError {
    FileSystemError::CorruptState {
        reason: "inconsistent immutable extent map pages",
    }
}

pub(crate) struct EncodedMap {
    pub root: Vec<u8>,
    pub pages: Vec<Vec<u8>>,
}

pub(crate) fn encode_storage(inode: InodeId, birth: u64, map: &ExtentMap) -> Result<EncodedMap> {
    let mut body = Vec::new();
    map.serialize_tracking(&mut body).map_err(|_| corrupt())?;
    let split = body.len();
    map.inner().serialize(&mut body).map_err(|_| corrupt())?;
    let mut root = Vec::new();
    root.extend_from_slice(if body.len() <= INLINE { &MAGIC } else { PAGED });
    root.extend_from_slice(&inode.get().to_le_bytes());
    root.extend_from_slice(&birth.to_le_bytes());
    if body.len() <= INLINE {
        root.extend_from_slice(&body);
        return Ok(EncodedMap {
            root,
            pages: Vec::new(),
        });
    }
    root.extend_from_slice(&(split as u64).to_le_bytes());
    root.extend_from_slice(&(body.len() as u64).to_le_bytes());
    root.extend_from_slice(blake3::hash(&body).as_bytes());
    let pages = [&body[..split], &body[split..]]
        .into_iter()
        .enumerate()
        .flat_map(|(stream, bytes)| {
            bytes
                .chunks(PAGE)
                .enumerate()
                .map(move |(n, chunk)| (2 * n + stream, chunk))
        })
        .map(|(slot, chunk)| {
            let mut bytes = Vec::with_capacity(LEAF_HEADER + chunk.len());
            bytes.extend_from_slice(LEAF);
            bytes.extend_from_slice(&inode.get().to_le_bytes());
            bytes.extend_from_slice(&(slot as u64).to_le_bytes());
            bytes.extend_from_slice(chunk);
            bytes
        })
        .collect();
    Ok(EncodedMap { root, pages })
}

/// The physical receipt covers this whole page. Members keep the original
/// per-file encoding and birth; the containing page does not issue births.
#[cfg(test)]
pub(crate) fn encode_group(members: &[&[u8]]) -> Result<Vec<u8>> {
    let mut bytes = group::MAGIC.to_vec();
    let count = u16::try_from(members.len()).map_err(|_| corrupt())?;
    bytes.extend_from_slice(&count.to_le_bytes());
    for &member in members {
        if member.len() + 2 > group::MAX_BYTES - bytes.len() {
            return Err(corrupt());
        }
        bytes.extend_from_slice(&(member.len() as u16).to_le_bytes());
        bytes.extend_from_slice(member);
    }
    visit_group(&bytes, |_, _, _, _| Ok(()))?;
    Ok(bytes)
}

fn visit_group(
    bytes: &[u8],
    mut visit: impl FnMut(InodeId, u64, ExtentMap, &[u8]) -> Result<()>,
) -> Result<()> {
    group::visit(bytes, corrupt, |member| {
        let (identity, map) = decode(member.bytes)?;
        let (inode, birth) = (InodeId::new(member.inode), member.birth);
        if identity != (inode, birth) || encode_storage(inode, birth, &map)?.root != member.bytes {
            return Err(corrupt());
        }
        visit(inode, birth, map, member.bytes)
    })
}

fn field(bytes: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(
        bytes
            .get(at..at + 8)
            .ok_or_else(corrupt)?
            .try_into()
            .unwrap(),
    ))
}

fn descriptor(bytes: &[u8]) -> Result<(usize, usize)> {
    if bytes.len() != 72 {
        return Err(corrupt());
    }
    let split = usize::try_from(field(bytes, 24)?).map_err(|_| corrupt())?;
    let len = usize::try_from(field(bytes, 32)?).map_err(|_| corrupt())?;
    if len <= INLINE || split == 0 || split >= len {
        return Err(corrupt());
    }
    Ok((split, len))
}

#[cfg(feature = "replication-io")]
pub(crate) fn validate_record(bytes: &[u8]) -> Result<()> {
    if bytes.starts_with(group::MAGIC) {
        visit_group(bytes, |_, _, _, _| Ok(()))?;
    } else if bytes.starts_with(LEAF) {
        if !(LEAF_HEADER + 1..=LEAF_HEADER + PAGE).contains(&bytes.len()) || field(bytes, 8)? == 0 {
            return Err(corrupt());
        }
    } else if bytes.starts_with(PAGED) {
        descriptor(bytes)?;
        if field(bytes, 8)? == 0 || field(bytes, 16)? == 0 {
            return Err(corrupt());
        }
    } else {
        decode(bytes)?;
    }
    Ok(())
}

/// Project only grouped edges while materializing a selected manifest.
/// Each member key commits to its exact standalone bytes, including its birth.
#[derive(Clone, Debug)]
pub(crate) struct SelectedGroup {
    pub(crate) edge: TransactionManifestEntry,
    pub(crate) members: Vec<(InodeId, ObjectKey)>,
}

#[derive(Default)]
pub(crate) struct LoadedMaps {
    pub(crate) maps: BTreeMap<InodeId, ExtentMap>,
    pub(crate) births: BTreeMap<InodeId, u64>,
    pub(crate) groups: Vec<SelectedGroup>,
}

/// The caller supplies only the manifest's extent rows, read from that root's
/// receipt authority. Every leaf must belong to exactly one selected map.
pub(crate) fn load_records(
    rows: &[crate::types::TransactionManifestEntry],
    transaction: u64,
    keyspace: FilesystemObjectKeyspace,
    inodes: &BTreeMap<InodeId, InodeRecord>,
    mut read: impl FnMut(ObjectKey) -> Result<Vec<u8>>,
) -> Result<LoadedMaps> {
    use crate::types::TransactionManifestObjectRole;
    let mut roots = BTreeMap::new();
    let mut leaves = BTreeMap::new();
    let mut maps = BTreeMap::new();
    let mut births = BTreeMap::new();
    let mut groups = Vec::new();
    for row in rows
        .iter()
        .filter(|r| r.role == TransactionManifestObjectRole::TransactionExtentMap)
    {
        let bytes = read(row.object_key)?;
        if tidefs_local_object_store::checksum64(&bytes) != row.checksum
            || object_key(keyspace, &bytes) != row.object_key
        {
            return Err(corrupt());
        }
        if bytes.starts_with(group::MAGIC) {
            let mut members = Vec::new();
            visit_group(&bytes, |inode, birth, map, bytes| {
                if birth > transaction || !inodes.get(&inode).is_some_and(InodeRecord::is_file_like)
                    || maps.insert(inode, map).is_some()
                {
                    return Err(corrupt());
                }
                births.insert(inode, birth);
                members.push((inode, object_key(keyspace, bytes)));
                Ok(())
            })?;
            groups.push(SelectedGroup { edge: row.clone(), members });
            continue;
        }
        let inode = InodeId::new(field(&bytes, 8)?);
        if !inodes.get(&inode).is_some_and(InodeRecord::is_file_like) {
            return Err(corrupt());
        }
        if bytes.starts_with(LEAF) {
            if !(LEAF_HEADER + 1..=LEAF_HEADER + PAGE).contains(&bytes.len())
                || leaves.insert((inode, field(&bytes, 16)?), bytes).is_some()
            {
                return Err(corrupt());
            }
        } else if roots.insert(inode, bytes).is_some() {
            return Err(corrupt());
        }
    }
    for (inode, bytes) in roots {
        let birth = field(&bytes, 16)?;
        if birth == 0 || birth > transaction {
            return Err(corrupt());
        }
        let map = if bytes.starts_with(PAGED) {
            let (split, len) = descriptor(&bytes)?;
            let mut body = Vec::new();
            for (stream, size) in [split, len - split].into_iter().enumerate() {
                let mut slot = stream as u64;
                let mut left = size;
                while left != 0 {
                    let page = leaves.remove(&(inode, slot)).ok_or_else(corrupt)?;
                    let n = left.min(PAGE);
                    if page.len() != LEAF_HEADER + n {
                        return Err(corrupt());
                    }
                    body.extend_from_slice(&page[LEAF_HEADER..]);
                    slot += 2;
                    left -= n;
                }
            }
            if blake3::hash(&body).as_bytes() != &bytes[40..] {
                return Err(corrupt());
            }
            decode_body(&body)?
        } else {
            decode(&bytes)?.1
        };
        if maps.insert(inode, map).is_some() {
            return Err(corrupt());
        }
        births.insert(inode, birth);
    }
    if !leaves.is_empty() {
        return Err(corrupt());
    }
    Ok(LoadedMaps { maps, births, groups })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_extent_map_group_preserves_member_births_and_bytes() {
        let inode = InodeId::new(1);
        let peer = InodeId::new(2);
        let before = ExtentMap::new();
        use tidefs_types_extent_map_core::{ExtentMapEntryV2, LocatorId};
        let next = ExtentMap::from_committed_entries(&[ExtentMapEntryV2::new_data(
            4096, 4096, LocatorId(3), [7; 32], 1,
        )]).unwrap();
        let old = encode(inode, 4, &before).unwrap();
        let new = encode(inode, 6, &next).unwrap();
        let retained = encode(peer, 5, &before).unwrap();
        let members = |bytes: Vec<u8>| {
            let mut rows = Vec::new();
            visit_group(&bytes, |id, birth, map, _| {
                rows.push(encode(id, birth, &map)?);
                Ok(())
            }).unwrap();
            rows
        };
        assert_eq!(members(encode_group(&[&old, &retained]).unwrap()), [old.clone(), retained.clone()]);
        assert_eq!(members(encode_group(&[&new, &retained]).unwrap()), [new, retained]);
    }

    #[test]
    fn small_extent_map_fold_replacement_preserves_both_sides() {
        use tidefs_types_extent_map_core::{ExtentMapEntryV2, LocatorId};
        let empty = ExtentMap::new();
        let data = ExtentMap::from_committed_entries(&[ExtentMapEntryV2::new_data(
            0, 4096, LocatorId(3), [7; 32], 1,
        )]).unwrap();
        let left = encode(InodeId(1), 4, &empty).unwrap();
        let before = encode(InodeId(2), 5, &empty).unwrap();
        let after = encode(InodeId(2), 7, &data).unwrap();
        let right = encode(InodeId(3), 6, &data).unwrap();
        let page = encode_group(&[&left, &before, &right]).unwrap();
        let replacement = group::replacement(&page, 2, &after).unwrap();
        let encoded = replacement.pieces().concat();
        assert_eq!(encoded, encode_group(&[&left, &after, &right]).unwrap());
        assert_eq!(group::member(&encoded, 1).unwrap().bytes, left);
        assert_eq!(group::member(&encoded, 3).unwrap().bytes, right);
        assert_eq!(group::member(&page, 2).unwrap().birth, 5);
        assert_eq!(group::member(&encoded, 2).unwrap().birth, 7);
        assert!(group::replacement(&page, 2, &before).is_none());
        assert!(group::replacement(&page, 2, &right).is_none());
        assert!(group::replacement(&page, 4, &after).is_none());
        assert!(group::replacement(&page[..page.len() - 1], 2, &after).is_none());
    }

    #[test]
    fn small_extent_map_removal_keeps_order_bytes_and_births() {
        use group::Removal;
        let map = ExtentMap::new();
        let bodies: Vec<_> = (1..=4)
            .map(|inode| encode(InodeId::new(inode), 13 - inode, &map).unwrap())
            .collect();
        for count in 2..=bodies.len() {
            let refs: Vec<_> = bodies[..count].iter().map(Vec::as_slice).collect();
            let page = encode_group(&refs).unwrap();
            for victim in 0..count {
                let mut retained = refs.clone();
                retained.remove(victim);
                let after = group::removal(&page, victim as u64 + 1).unwrap();
                match after {
                    Removal::Standalone(bytes) => {
                        assert_eq!(retained, [bytes]);
                        assert_eq!(decode(bytes).unwrap().0.1, if victim == 0 { 11 } else { 12 });
                    }
                    Removal::Group { count, prefix, suffix } => {
                        assert_eq!(usize::from(u16::from_le_bytes(count)), retained.len());
                        let successor = [group::MAGIC.as_slice(), &count, prefix, suffix].concat();
                        assert_eq!(successor, encode_group(&retained).unwrap());
                    }
                }
            }
            assert!(group::removal(&page, 17).is_none());
            // Even removing the first member must verify the tail.
            assert!(group::removal(&page[..page.len() - 1], 1).is_none());
        }
    }

    #[test]
    fn small_extent_map_unlink_stages_or_checks_an_exact_predecessor_pair() {
        use group::{placement, Placement::*};
        let both = [true, true];
        let pair = [Some(3), Some(4)];
        let anchor = Some(8);
        assert_eq!(placement(both, pair, anchor, None), Some(CheckExisting));
        assert_eq!(placement(both, pair, anchor, Some(12)), Some(CheckExisting));
        assert_eq!(placement([false; 2], [None; 2], anchor, None), Some(Stage));
        // Both candidate records can be visible in the scanner, but were not
        // in the predecessor prefix and are not an inherited object.
        assert_eq!(placement([false; 2], [Some(12), Some(13)], anchor, Some(12)), Some(Stage));
        for (occupied, sequence, page, before) in [
            ([true, false], pair, anchor, None),
            ([false, true], pair, anchor, None),
            (both, [None, Some(4)], anchor, None),
            (both, [Some(4), Some(3)], anchor, None),
            (both, pair, None, None),
            (both, pair, Some(4), None),
            (both, pair, anchor, Some(4)),
        ] {
            assert_eq!(placement(occupied, sequence, page, before), None);
        }
    }

    #[test]
    fn small_extent_map_group_rejects_bad_membership_or_framing() {
        let map = ExtentMap::new();
        let first = encode(InodeId::new(1), 4, &map).unwrap();
        let second = encode(InodeId::new(2), 5, &map).unwrap();
        let foreign = encode(InodeId::new(17), 5, &map).unwrap();
        assert!(encode_group(&[&first, &first]).is_err());
        assert!(encode_group(&[&second, &first]).is_err());
        assert!(encode_group(&[&first, &foreign]).is_err());
        assert!(encode_group(&[&first]).is_err());
        let mut oversized_count = first.clone();
        oversized_count[59..63].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(encode_group(&[&oversized_count, &second]).is_err());
        let mut valid = encode_group(&[&first, &second]).unwrap();
        let check = |bytes: &[u8]| visit_group(bytes, |_, _, _, _| Ok(()));
        assert!(check(&valid[..valid.len() - 1]).is_err());
        valid.push(0);
        assert!(check(&valid).is_err());
    }
}
