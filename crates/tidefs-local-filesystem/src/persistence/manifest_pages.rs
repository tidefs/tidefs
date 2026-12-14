// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use tidefs_local_object_store::ObjectKey;

use crate::error::FileSystemError;
use crate::object_keys::FilesystemObjectKeyspace;
use crate::Result;

// The root and send/receive still authenticate exactly the logical VLFSPLAN
// bytes. Only the local storage representation uses a page directory.
use crate::root_authentication_wire::{
    page_name, MANIFEST_HEADER as LOGICAL_HEADER, MANIFEST_INLINE_BYTES as INLINE_BYTES,
    MANIFEST_MARKER_HEADER as MARKER_HEADER, MANIFEST_MAX_PAGE as MAX_PAGE,
    MANIFEST_MIN_PAGE as MIN_PAGE, MANIFEST_PAGE_MAGIC as MAGIC, MANIFEST_REF_BYTES as REF_BYTES,
    MANIFEST_ROW_BYTES as ROW_BYTES,
};

pub(crate) fn requires_pages(entries: u64) -> bool {
    entries > ((INLINE_BYTES - LOGICAL_HEADER) / ROW_BYTES) as u64
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct PageRef {
    tx: u64,
    index: u64,
}

impl PageRef {
    pub(super) fn key(self, keyspace: FilesystemObjectKeyspace) -> ObjectKey {
        ObjectKey::from_name(page_name(
            keyspace.transaction_manifest(self.tx).as_bytes(),
            self.index,
        ))
    }
}

fn split(logical: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut start = 0;
    std::iter::from_fn(move || {
        let remaining = logical.get(start..).filter(|tail| !tail.is_empty())?;
        let header = if start == 0 { LOGICAL_HEADER } else { 0 };
        let first = (MIN_PAGE - header).div_ceil(ROW_BYTES);
        let last = (MAX_PAGE - header) / ROW_BYTES;
        // Cut before a row with a stable key. The minimum keeps the index
        // bounded; the maximum refuses unbounded runs even for adversarial
        // keys. On otherwise uniform keys the 11-bit anchor needs about
        // 88 KiB beyond the minimum. The first page contains the logical
        // transaction header, so every commit rewrites it.
        let end = (first..last)
            .map(|row| header + row * ROW_BYTES)
            .take_while(|&offset| offset + ROW_BYTES <= remaining.len())
            .find(|&offset| {
                // The encoded ObjectKey starts four bytes into each row.
                let a = remaining[offset + 4];
                let b = remaining[offset + 5];
                a == 0 && b & 7 == 0
            })
            .unwrap_or_else(|| remaining.len().min(header + last * ROW_BYTES));
        start += end;
        Some(&remaining[..end])
    })
}

// Page identity lookup deliberately uses a row prefix only as a candidate
// hint. Reuse always compares the entire page, under the authority of the
// exact predecessor manifest bytes validated by the caller.
#[derive(Default)]
pub(super) struct VerifiedPages {
    bytes: Vec<u8>,
    ranges: BTreeMap<PageRef, Range<usize>>,
    starting_rows: BTreeMap<[u8; ROW_BYTES], PageRef>,
}

impl VerifiedPages {
    pub(super) fn from_authenticated(bytes: Vec<u8>, pages: Vec<(PageRef, Range<usize>)>) -> Self {
        if pages.is_empty() {
            return Self::default();
        }
        let mut ranges = BTreeMap::new();
        let mut starting_rows = BTreeMap::new();
        for (key, range) in pages {
            if range.start != 0 {
                let first = bytes[range.start..range.start + ROW_BYTES]
                    .try_into()
                    .expect("verified page starts with a whole row");
                starting_rows.insert(first, key);
            }
            ranges.insert(key, range);
        }
        Self {
            bytes,
            ranges,
            starting_rows,
        }
    }

    pub(super) fn get(&self, key: PageRef) -> Option<&[u8]> {
        self.ranges
            .get(&key)
            .map(|range| &self.bytes[range.clone()])
    }

    // A non-first page has no header. Its row ordinals refer to the
    // authenticated predecessor, not to the location in the new manifest.
    pub(super) fn row_range(&self, key: PageRef) -> Option<Range<usize>> {
        let range = self.ranges.get(&key)?;
        (range.start >= LOGICAL_HEADER).then(|| row_range(range.clone()))
    }

    fn matching(&self, chunk: &[u8]) -> Option<PageRef> {
        let first: &[u8; ROW_BYTES] = chunk.get(..ROW_BYTES)?.try_into().ok()?;
        let key = *self.starting_rows.get(first)?;
        (self.get(key)? == chunk).then_some(key)
    }
}

pub(super) fn write(
    keyspace: FilesystemObjectKeyspace,
    transaction_id: u64,
    bytes: &[u8],
    prior: Option<&VerifiedPages>,
    mut put: impl FnMut(ObjectKey, &[u8]) -> Result<()>,
) -> Result<()> {
    let manifest_key = keyspace.transaction_manifest(transaction_id);
    if bytes.len() <= INLINE_BYTES {
        return put(manifest_key, bytes);
    }
    let mut marker = Vec::new();
    marker.extend_from_slice(MAGIC);
    marker.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    for (index, page) in split(bytes).enumerate() {
        let key = if let Some(key) = prior
            .filter(|_| index != 0)
            .and_then(|prior| prior.matching(page))
        {
            key
        } else {
            let reference = PageRef {
                tx: transaction_id,
                index: index as u64,
            };
            put(reference.key(keyspace), page)?;
            reference
        };
        marker.extend_from_slice(&key.tx.to_le_bytes());
        marker.extend_from_slice(&key.index.to_le_bytes());
    }
    put(manifest_key, &marker)
}

pub(super) fn page_refs(
    marker: &[u8],
    transaction_id: u64,
    expected_entries: Option<u64>,
) -> Result<Option<(usize, Vec<PageRef>)>> {
    if !marker.starts_with(MAGIC) {
        if expected_entries.is_some_and(requires_pages) {
            return Err(invalid_marker());
        }
        return Ok(None);
    }
    let length: [u8; 8] = marker
        .get(8..MARKER_HEADER)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(invalid_marker)?;
    let len = usize::try_from(u64::from_le_bytes(length)).map_err(|_| invalid_marker())?;
    let refs = &marker[MARKER_HEADER..];
    let count = refs.len() / REF_BYTES;
    if len <= INLINE_BYTES
        || (len - LOGICAL_HEADER) % ROW_BYTES != 0
        || expected_entries
            .is_some_and(|count| count != ((len - LOGICAL_HEADER) / ROW_BYTES) as u64)
        || refs.len() % REF_BYTES != 0
        || count < len.div_ceil(MAX_PAGE)
        || count > len.div_ceil(MIN_PAGE)
    {
        return Err(invalid_marker());
    }
    let mut seen = BTreeSet::new();
    let mut keys = Vec::with_capacity(count);
    for raw in refs.chunks_exact(REF_BYTES) {
        let key = PageRef {
            tx: u64::from_le_bytes(raw[..8].try_into().unwrap()),
            index: u64::from_le_bytes(raw[8..].try_into().unwrap()),
        };
        if key.tx == 0 || key.tx > transaction_id || !seen.insert(key) {
            return Err(invalid_marker());
        }
        keys.push(key);
    }
    Ok(Some((len, keys)))
}

fn invalid_marker() -> FileSystemError {
    FileSystemError::CorruptState {
        reason: "invalid filesystem transaction manifest page marker",
    }
}

// Only called with a range admitted by visit_pages or from its authenticated
// predecessor. The first span includes the fixed logical header.
pub(super) fn row_range(bytes: Range<usize>) -> Range<usize> {
    bytes.start.saturating_sub(LOGICAL_HEADER) / ROW_BYTES
        ..(bytes.end - LOGICAL_HEADER) / ROW_BYTES
}

pub(crate) fn check_page_length(
    remaining: usize,
    first: bool,
    last: bool,
    length: usize,
) -> Result<()> {
    let header = if first { LOGICAL_HEADER } else { 0 };
    if length < header + ROW_BYTES
        || length > MAX_PAGE
        || (length - header) % ROW_BYTES != 0
        || if last {
            length != remaining
        } else {
            length < MIN_PAGE || length >= remaining
        }
    {
        return Err(FileSystemError::CorruptState {
            reason: "filesystem transaction manifest page has wrong length",
        });
    }
    Ok(())
}

/// Visit the exact bounded spans in stored order, with no copy required.
/// The caller binds the logical bytes to the authenticated root.
pub(super) fn visit_pages<B: AsRef<[u8]>>(
    stored: &[u8],
    transaction_id: u64,
    expected_entries: Option<u64>,
    mut read_page: impl FnMut(PageRef) -> Result<Option<B>>,
    mut visit: impl FnMut(PageRef, Range<usize>, &[u8]) -> Result<()>,
) -> Result<bool> {
    let Some((len, keys)) = page_refs(stored, transaction_id, expected_entries)? else {
        return Ok(false);
    };
    let count = keys.len();
    let mut offset = 0;
    for (index, key) in keys.into_iter().enumerate() {
        let page = read_page(key)?.ok_or(FileSystemError::CorruptState {
            reason: "filesystem transaction manifest page is missing",
        })?;
        let page = page.as_ref();
        check_page_length(len - offset, index == 0, index + 1 == count, page.len())?;
        let end = offset + page.len();
        visit(key, offset..end, page)?;
        offset = end;
    }
    Ok(true)
}

/// Reassemble on cold reads. Do not allocate a body from the marker alone.
pub(super) fn read(
    stored: Vec<u8>,
    transaction_id: u64,
    expected_entries: Option<u64>,
    read_page: impl FnMut(PageRef) -> Result<Option<Vec<u8>>>,
    mut visited: impl FnMut(PageRef, Range<usize>),
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if visit_pages(&stored, transaction_id, expected_entries, read_page, |key, range, page| {
        visited(key, range);
        bytes.extend_from_slice(page);
        Ok(())
    })? {
        Ok(bytes)
    } else {
        Ok(stored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paged_threshold_reuses_exact_unchanged_rows() {
        let keyspace = FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID);
        let last_inline = (INLINE_BYTES - LOGICAL_HEADER) / ROW_BYTES;
        let rows = last_inline + 1;
        let manifest_len = LOGICAL_HEADER + rows * ROW_BYTES;
        assert!(!requires_pages(last_inline as u64));
        assert!(requires_pages(rows as u64));
        let mut logical = vec![0x42; manifest_len];
        // Force stable anchors about 90 KiB apart. All other row keys
        // have a nonzero prefix and cannot match the anchor rule.
        for row in 0..rows {
            let start = LOGICAL_HEADER + row * ROW_BYTES + 6;
            logical[start..start + 8].copy_from_slice(&(row as u64).to_le_bytes());
        }
        for row in (2048..rows).step_by(2048) {
            let start = LOGICAL_HEADER + row * ROW_BYTES + 4;
            logical[start..start + 2].fill(0);
        }
        let mut prior = BTreeMap::new();
        write(keyspace, 1, &logical, None, |key, bytes| {
            prior.insert(key, bytes.to_vec());
            Ok(())
        })
        .unwrap();
        let mut ranges = Vec::new();
        let loaded = read(
            prior[&keyspace.transaction_manifest(1)].clone(),
            1,
            Some(rows as u64),
            |page| Ok(prior.get(&page.key(keyspace)).cloned()),
            |page, range| ranges.push((page, range)),
        )
        .unwrap();
        assert_eq!(loaded, logical);
        assert!(ranges.len() >= 4);
        let verified = VerifiedPages::from_authenticated(loaded, ranges);
        logical[8] ^= 1;
        let mut successor = BTreeMap::new();
        write(keyspace, 2, &logical, Some(&verified), |key, bytes| {
            assert!(bytes.len() <= MAX_PAGE);
            successor.insert(key, bytes.to_vec());
            Ok(())
        })
        .unwrap();
        let marker = successor[&keyspace.transaction_manifest(2)].clone();
        let (len, refs) = page_refs(&marker, 2, Some(rows as u64)).unwrap().unwrap();
        assert_eq!(len, logical.len());
        assert_eq!(successor.len(), 2, "new header page and directory only");
        assert!(refs[1..].iter().all(|page| page.tx == 1));
        let reopened = read(
            marker,
            2,
            Some(rows as u64),
            |page| {
                let key = page.key(keyspace);
                Ok(successor.get(&key).or_else(|| prior.get(&key)).cloned())
            },
            |_, _| {},
        )
        .unwrap();
        assert_eq!(reopened, logical);
    }
}
