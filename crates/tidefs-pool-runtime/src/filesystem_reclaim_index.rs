// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! The canonical Pool selects this index; the filesystem owns page contents.

use super::{DatasetId, ObjectKey, PoolRuntimeError, Result, filesystem_object_key};

pub const MAGIC: &[u8; 8] = b"VLFSRQI1";
pub const MAX_PAGE_ENTRIES: usize = 1024;
const ROW_BYTES: usize = 34;

/// Encoded index size for a bounded page count, before reading its body.
pub fn encoded_len(page_count: usize) -> Option<usize> {
    MAGIC.len().checked_add(page_count.checked_mul(ROW_BYTES)?)
}

pub fn page_key(id: DatasetId, digest: &[u8; 32]) -> ObjectKey {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"tidefs:fs-reclaim-page:v1\0");
    hasher.update(digest);
    filesystem_object_key(id, ObjectKey::from_bytes32(*hasher.finalize().as_bytes()))
}

pub fn rows(bytes: &[u8]) -> Result<impl Iterator<Item = (usize, &[u8; 32])>> {
    let rows = bytes
        .strip_prefix(MAGIC)
        .ok_or(PoolRuntimeError::CorruptRoot(
            "invalid mounted reclaim index magic",
        ))?;
    if rows.len() % ROW_BYTES != 0 {
        return Err(PoolRuntimeError::CorruptRoot(
            "invalid mounted reclaim index length",
        ));
    }
    let rows = rows.chunks_exact(ROW_BYTES).map(|row| {
        (
            usize::from(u16::from_le_bytes([row[0], row[1]])),
            <&[u8; 32]>::try_from(&row[2..]).expect("exact index row width"),
        )
    });
    if rows
        .clone()
        .any(|(count, _)| !(1..=MAX_PAGE_ENTRIES).contains(&count))
    {
        return Err(PoolRuntimeError::CorruptRoot(
            "invalid mounted reclaim page entry count",
        ));
    }
    Ok(rows)
}

pub const ROUTED_MAGIC: &[u8; 8] = b"VLFSRQB2";

pub struct BasePage<'a> {
    pub prefix: Option<u8>,
    pub count: usize,
    pub digest: &'a [u8; 32],
}

/// The selected object authenticates every route. The reader of a page
/// must still verify that all decoded keys belong to that route.
pub fn base_pages(bytes: &[u8]) -> Result<Vec<BasePage<'_>>> {
    if let Some(body) = bytes.strip_prefix(ROUTED_MAGIC) {
        let width = ROW_BYTES + 1;
        let invalid = PoolRuntimeError::CorruptRoot("invalid routed reclaim base");
        if body.len() % width != 0 || body.len() / width > MAX_DEBT_BASE_PAGES {
            return Err(invalid);
        }
        let mut pages = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut previous = None;
        for row in body.chunks_exact(width) {
            let prefix = row[0];
            let count = u16::from_le_bytes([row[1], row[2]]) as usize;
            let digest: &[u8; 32] = row[3..].try_into().expect("fixed routed page reference width");
            if previous.is_some_and(|p| p > prefix) || !(1..=MAX_PAGE_ENTRIES).contains(&count) || !seen.insert(digest) {
                return Err(invalid);
            }
            previous = Some(prefix);
            pages.push(BasePage { prefix: Some(prefix), count, digest });
        }
        return Ok(pages);
    }
    let rows = rows(bytes)?;
    if rows.size_hint().0 > MAX_DEBT_BASE_PAGES {
        return Err(PoolRuntimeError::CorruptRoot("selected reclaim base exceeds its page bound"));
    }
    Ok(rows.map(|(count, digest)| BasePage { prefix: None, count, digest }).collect())
}

/// Experimental selected envelope. The canonical root names this object in
/// the same slot as a flat index; the two layouts are mutually exclusive.
pub const DEBT_MAGIC: &[u8; 8] = b"VLFSRQD2";
pub const MAX_DEBT_ROWS: usize = 64;
pub const MAX_DEBT_BASE_PAGES: usize = 64;

pub struct DebtIndex<'a> {
    pub base: &'a [u8; 32],
    // Each batch contains entries in commit order, not key order.
    pub frozen: Option<(usize, &'a [u8; 32])>,
    pub active: Option<(usize, &'a [u8; 32])>,
}

pub fn empty_debt_index(base: [u8; 32]) -> [u8; 8 + 32 + 2 * ROW_BYTES] {
    let mut bytes = [0; 8 + 32 + 2 * ROW_BYTES];
    bytes[..8].copy_from_slice(DEBT_MAGIC);
    bytes[8..40].copy_from_slice(&base);
    bytes
}

pub(super) fn with_active_batch(index: &[u8], count: usize, digest: &[u8; 32]) -> Result<Vec<u8>> {
    debt_index(index)?;
    if !(1..=MAX_DEBT_ROWS).contains(&count) || *digest == [0; 32] {
        return Err(PoolRuntimeError::CorruptRoot("invalid active reclaim debt batch"));
    }
    let mut next = index.to_vec();
    next[74..76].copy_from_slice(&(count as u16).to_le_bytes());
    next[76..].copy_from_slice(digest);
    Ok(next)
}

pub(super) fn freeze_active_batch(index: &[u8]) -> Result<Option<Vec<u8>>> {
    let debt = debt_index(index)?;
    if debt.frozen.is_some() || debt.active.is_none() {
        return Ok(None);
    }
    let mut next = index.to_vec();
    next.copy_within(74..108, 40);
    next[74..].fill(0);
    Ok(Some(next))
}

pub(super) fn with_folded_base(index: &[u8], base: &[u8; 32]) -> Result<Vec<u8>> {
    debt_index(index)?;
    let mut next = index.to_vec();
    next[8..40].copy_from_slice(base);
    next[40..74].fill(0);
    Ok(next)
}

pub fn debt_index(bytes: &[u8]) -> Result<DebtIndex<'_>> {
    const LEN: usize = 8 + 32 + 2 * ROW_BYTES;
    fn batch(bytes: &[u8]) -> Result<Option<(usize, &[u8; 32])>> {
        let count = u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
        let digest: &[u8; 32] = bytes[2..].try_into().expect("fixed batch reference width");
        match (count, *digest == [0; 32]) {
            (0, true) => Ok(None),
            (1..=MAX_DEBT_ROWS, false) => Ok(Some((count, digest))),
            _ => Err(PoolRuntimeError::CorruptRoot("invalid selected reclaim debt batch")),
        }
    }
    if bytes.len() != LEN || !bytes.starts_with(DEBT_MAGIC) {
        return Err(PoolRuntimeError::CorruptRoot("invalid selected reclaim debt envelope"));
    }
    let base = bytes[8..40].try_into().expect("fixed base reference width");
    Ok(DebtIndex { base, frozen: batch(&bytes[40..74])?, active: batch(&bytes[74..])? })
}

/// Batch keys cannot alias flat pages, even if they contain identical rows.
/// Both slots use this domain so freeze can move a reference unchanged.
pub fn debt_batch_key(id: DatasetId, digest: &[u8; 32]) -> ObjectKey {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"tidefs:fs-reclaim-debt:v2\0");
    hasher.update(digest);
    filesystem_object_key(id, ObjectKey::from_bytes32(*hasher.finalize().as_bytes()))
}
