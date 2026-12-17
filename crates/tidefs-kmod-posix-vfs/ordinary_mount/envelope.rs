// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Verify the dependencies of a selected, already authenticated filesystem root.
use crate::{
    blake3,
    ordinary::{
        dirty, object::Objects, pool_keys_wire::scope_filesystem_key, record_wire, unsupported,
    },
    root_authentication_wire as wire,
};
use kernel::{
    prelude::*,
    rbtree::{RBTree, RBTreeNode},
};

// A reader budget, not an on-disk limit. Refuse rather than allocate from an
// unconstrained length in the root or page marker.
const MAX_LOGICAL_BYTES: usize = 8 * 1024 * 1024;
const MAX_SUPERBLOCK_BYTES: usize = 1024 * 1024;

pub(super) fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    let part = bytes.get(at..at + 2).ok_or_else(dirty)?;
    Ok(u16::from_le_bytes(part.try_into().map_err(|_| dirty())?))
}

pub(super) fn u64_at(bytes: &[u8], at: usize) -> Result<u64> {
    let part = bytes.get(at..at + 8).ok_or_else(dirty)?;
    Ok(u64::from_le_bytes(part.try_into().map_err(|_| dirty())?))
}

#[inline(never)]
pub(super) fn matches_digest(
    domain: &[u8],
    bytes: &[u8],
    digest: &[u8; 32],
    checksum: u64,
) -> bool {
    if record_wire::checksum64(bytes) != checksum {
        return false;
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
    hasher.finalize().as_bytes() == digest
}

pub(super) fn metadata_key(id: [u8; 16], name: &[u8]) -> [u8; 32] {
    scope_filesystem_key(id, record_wire::name_key(name))
}

#[inline(never)]
pub(super) fn verify_superblock(
    bytes: &[u8],
    root: &wire::Commit,
    auth: &wire::Authentication,
) -> Result<()> {
    if !matches_digest(
        wire::ROOT_AUTHENTICATION_SUPERBLOCK_DOMAIN,
        bytes,
        &auth.superblock_digest,
        root.superblock_checksum,
    ) || !bytes.starts_with(&wire::SUPERBLOCK_MAGIC)
        || u16_at(bytes, 8)? != wire::FILESYSTEM_FORMAT_VERSION
        || u16_at(bytes, 10)? != 0
        || u64_at(bytes, 12)? != root.next_inode
        || u64_at(bytes, 20)? != root.generation
        || u64_at(bytes, 28)? != root.inode_count
    {
        return Err(dirty());
    }
    let words = usize::try_from(u64_at(bytes, 36)?).map_err(|_| dirty())?;
    let at = words
        .checked_mul(8)
        .and_then(|n| n.checked_add(44))
        .ok_or_else(dirty)?;
    if bytes.len().checked_sub(at) != Some(12 + 8 * 8)
        || !bytes[at..].starts_with(&wire::FORMAT_VERSION_EXTENSION_MAGIC_BYTES)
    {
        return Err(dirty());
    }
    let min = u16_at(bytes, at + 8)?;
    let max = u16_at(bytes, at + 10)?;
    if min == 0 || max < min {
        return Err(dirty());
    }
    if max > wire::FILESYSTEM_FORMAT_VERSION {
        return Err(unsupported());
    }
    Ok(())
}

#[inline(never)]
fn reassemble(
    objects: &Objects<'_>,
    id: [u8; 16],
    root: &wire::Commit,
    stored: KVVec<u8>,
    logical_len: usize,
) -> Result<KVVec<u8>> {
    use wire::*;
    if !stored.starts_with(MANIFEST_PAGE_MAGIC) {
        if logical_len > MANIFEST_INLINE_BYTES || stored.len() != logical_len {
            return Err(dirty());
        }
        return Ok(stored);
    }
    if logical_len <= MANIFEST_INLINE_BYTES || u64_at(&stored, 8)? != logical_len as u64 {
        return Err(dirty());
    }
    let refs = stored.get(MANIFEST_MARKER_HEADER..).ok_or_else(dirty)?;
    let count = refs.len() / MANIFEST_REF_BYTES;
    if refs.len() % MANIFEST_REF_BYTES != 0
        || count < logical_len.div_ceil(MANIFEST_MAX_PAGE)
        || count > logical_len.div_ceil(MANIFEST_MIN_PAGE)
    {
        return Err(dirty());
    }
    let mut seen = RBTree::new();
    let mut logical = KVVec::new();
    for (i, entry) in refs.chunks_exact(MANIFEST_REF_BYTES).enumerate() {
        let tx = u64_at(entry, 0)?;
        let index = u64_at(entry, 8)?;
        if tx == 0 || tx > root.transaction || seen.get(&(tx, index)).is_some() {
            return Err(dirty());
        }
        seen.insert(RBTreeNode::new((tx, index), (), GFP_KERNEL)?);
        let manifest_key = metadata_key(id, &manifest_name(tx));
        let page = objects.read_receipted(
            record_wire::name_key(&page_name(&manifest_key, index)),
            MANIFEST_MAX_PAGE,
        )?;
        let header = if i == 0 { MANIFEST_HEADER } else { 0 };
        let remain = logical_len - logical.len();
        if page.len() < header + MANIFEST_ROW_BYTES
            || (page.len() - header) % MANIFEST_ROW_BYTES != 0
            || if i + 1 == count {
                page.len() != remain
            } else {
                page.len() < MANIFEST_MIN_PAGE || page.len() >= remain
            }
        {
            return Err(dirty());
        }
        logical.extend_from_slice(page.as_slice(), GFP_KERNEL)?;
    }
    Ok(logical)
}

#[inline(never)]
pub(super) fn verify_manifest(
    bytes: &[u8],
    root: &wire::Commit,
    auth: &wire::Authentication,
    superblock_key: [u8; 32],
) -> Result<super::content::Manifest> {
    if !matches_digest(
        wire::ROOT_AUTHENTICATION_MANIFEST_DOMAIN,
        bytes,
        &auth.manifest_digest,
        root.manifest_checksum,
    ) || !bytes.starts_with(&wire::TRANSACTION_MANIFEST_MAGIC)
        || u16_at(bytes, 8)? != wire::FILESYSTEM_FORMAT_VERSION
        || u16_at(bytes, 10)? != 0
        || u64_at(bytes, 12)? != root.transaction
        || u64_at(bytes, 20)? != root.generation
        || u64_at(bytes, 28)? != root.manifest_entries
    {
        return Err(dirty());
    }
    let mut seen = RBTree::new();
    for row in bytes[wire::MANIFEST_HEADER..].chunks_exact(wire::MANIFEST_ROW_BYTES) {
        let role = u16_at(row, 0)?;
        let key: [u8; 32] = row[4..36].try_into().map_err(|_| dirty())?;
        if !(1..=8).contains(&role)
            || u16_at(row, 2)? != 0
            || seen.get(&key).is_some()
            || (role == 1
                && (key != superblock_key || u64_at(row, 36)? != root.superblock_checksum))
            || (role != 1 && key == superblock_key && !matches!(role, 4 | 5))
        {
            return Err(dirty());
        }
        seen.insert(RBTreeNode::new(key, (role, u64_at(row, 36)?), GFP_KERNEL)?);
    }
    Ok(seen)
}

pub(super) struct Verified {
    pub(super) namespace: super::namespace::Namespace,
    pub(super) superblock: KVVec<u8>,
    pub(super) manifest: KVVec<u8>,
    pub(super) inline: bool,
}

#[inline(never)]
pub(super) fn verify(
    objects: &Objects<'_>,
    id: [u8; 16],
    root: &wire::Commit,
    auth: &wire::Authentication,
    resident: Option<&super::namespace::Namespace>,
    stream_chunks: bool,
) -> Result<Verified> {
    let metadata_start = stream_chunks.then(|| super::namespace::qa_sample(objects));
    let logical_len = usize::try_from(root.manifest_entries)
        .ok()
        .and_then(|n| n.checked_mul(wire::MANIFEST_ROW_BYTES))
        .and_then(|n| n.checked_add(wire::MANIFEST_HEADER))
        .filter(|&n| n <= MAX_LOGICAL_BYTES)
        .ok_or_else(unsupported)?;
    let superblock_key = metadata_key(id, &wire::superblock_name(root.transaction));
    let superblock = objects.read_receipted(superblock_key, MAX_SUPERBLOCK_BYTES)?;
    verify_superblock(superblock.as_slice(), root, auth)?;
    let stored_key = metadata_key(id, &wire::manifest_name(root.transaction));
    let stored = objects.read_receipted(stored_key, wire::MANIFEST_INLINE_BYTES)?;
    let inline = !stored.starts_with(wire::MANIFEST_PAGE_MAGIC);
    let logical = reassemble(objects, id, root, stored, logical_len)?;
    let entries = verify_manifest(logical.as_slice(), root, auth, superblock_key)?;
    let metadata_end = stream_chunks.then(|| super::namespace::qa_sample(objects));
    let namespace =
        super::namespace::load(objects, id, root, &superblock, &logical, &entries, resident, stream_chunks)?;
    if let Some((start, end)) = metadata_start.zip(metadata_end) {
        super::namespace::qa_phase("super-manifest", start, end);
    }
    Ok(Verified {
        namespace,
        superblock,
        manifest: logical,
        inline,
    })
}
