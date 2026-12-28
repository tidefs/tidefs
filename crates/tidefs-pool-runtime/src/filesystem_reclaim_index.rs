// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! The canonical Pool selects this index; the filesystem owns page contents.

use super::{DatasetId, ObjectKey, PoolRuntimeError, Result, filesystem_object_key};

pub const MAGIC: &[u8; 8] = b"VLFSRQI1";
pub const MAX_PAGE_ENTRIES: usize = 1024;
pub const ROW_BYTES: usize = 34;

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
