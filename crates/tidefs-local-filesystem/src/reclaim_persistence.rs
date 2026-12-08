// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use tidefs_pool_runtime::{FilesystemReclaimQueueUpdate, PoolRuntime};

use crate::{
    filesystem_reclaim_queue_object_key, BPlusTreeReclaimQueue, DeviceIoClass, FileSystemError,
    FilesystemObjectKeyspace, ObjectKey, ReclaimQueueEntry, Result,
};

const INDEX_MAGIC: &[u8; 8] = b"VLFSRQI1";
const ENTRY_BYTES: usize = ReclaimQueueEntry::ENCODED_SIZE;
const PAGE_ENTRIES: usize = 1024;
const INDEX_ROW_BYTES: usize = 34;
pub(crate) const INLINE_BYTES: usize = 1024 * 1024;

fn corrupt(reason: &'static str) -> FileSystemError {
    FileSystemError::CorruptState { reason }
}

fn page_key(keyspace: FilesystemObjectKeyspace, digest: &[u8]) -> ObjectKey {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"tidefs:fs-reclaim-page:v1\0");
    hasher.update(digest);
    keyspace.scope(ObjectKey::from_bytes32(*hasher.finalize().as_bytes()))
}

fn index_rows(bytes: &[u8]) -> Result<impl Iterator<Item = (usize, &[u8])>> {
    let rows = bytes
        .strip_prefix(INDEX_MAGIC)
        .ok_or_else(|| corrupt("invalid mounted reclaim index magic"))?;
    if rows.len() % INDEX_ROW_BYTES != 0 {
        return Err(corrupt("invalid mounted reclaim index length"));
    }
    let rows = rows
        .chunks_exact(INDEX_ROW_BYTES)
        .map(|row| (usize::from(u16::from_le_bytes([row[0], row[1]])), &row[2..]));
    if rows
        .clone()
        .any(|(count, _)| !(1..=PAGE_ENTRIES).contains(&count))
    {
        return Err(corrupt("invalid mounted reclaim page entry count"));
    }
    Ok(rows)
}

fn read_page(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
    count: usize,
    digest: &[u8],
) -> Result<Vec<u8>> {
    let (page, receipt) = runtime
        .pool()
        .get_with_current_receipt(DeviceIoClass::Data, page_key(keyspace, digest))?
        .ok_or_else(|| corrupt("selected mounted reclaim page is missing"))?;
    if page.len() != count * ENTRY_BYTES || receipt.payload_digest != digest {
        return Err(corrupt(
            "selected mounted reclaim page differs from its index",
        ));
    }
    Ok(page)
}

pub(crate) fn load(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
) -> Result<BPlusTreeReclaimQueue> {
    let Some(index) = runtime.filesystem_reclaim_index(keyspace.dataset_id())? else {
        return crate::load_legacy_filesystem_reclaim_queue(runtime.pool(), keyspace);
    };
    let mut rows = index_rows(&index)?;
    let mut page = Vec::<u8>::new();
    let mut offset = 0;
    let entries = std::iter::from_fn(|| {
        if offset == page.len() {
            let (count, digest) = rows.next()?;
            page = match read_page(runtime, keyspace, count, digest) {
                Ok(page) => page,
                Err(error) => return Some(Err(error)),
            };
            offset = 0;
        }
        let bytes = page[offset..offset + ENTRY_BYTES]
            .try_into()
            .expect("validated page width");
        offset += ENTRY_BYTES;
        Some(
            ReclaimQueueEntry::decode(bytes)
                .map_err(|_| corrupt("selected mounted reclaim entry is invalid")),
        )
    });
    let queue = BPlusTreeReclaimQueue::from_ordered_stream(entries, |_| {
        corrupt("selected mounted reclaim pages failed ordered decode")
    })?;
    queue
        .validate()
        .map_err(|_| corrupt("mounted filesystem reclaim queue failed B+tree validation"))?;
    Ok(queue)
}

pub(crate) fn protect_pages(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
    keys: &mut std::collections::BTreeSet<ObjectKey>,
) -> Result<()> {
    if let Some(index) = runtime.filesystem_reclaim_index(keyspace.dataset_id())? {
        for (count, digest) in index_rows(&index)? {
            read_page(runtime, keyspace, count, digest)?;
            keys.insert(page_key(keyspace, digest));
        }
    } else {
        keys.insert(keyspace.scope(filesystem_reclaim_queue_object_key()));
    }
    Ok(())
}

pub(crate) enum PendingQueue {
    Inline(ObjectKey, Vec<u8>),
    Paged {
        index: Vec<u8>,
        pages: Vec<(ObjectKey, Vec<u8>)>,
    },
}

impl PendingQueue {
    pub(crate) fn persist(
        &self,
        runtime: &mut PoolRuntime,
        keyspace: FilesystemObjectKeyspace,
    ) -> Result<()> {
        match self {
            Self::Inline(key, bytes) => {
                runtime
                    .pool_mut()
                    .put_with_receipt(DeviceIoClass::Data, *key, bytes)?;
            }
            Self::Paged { index, pages } => {
                runtime.publish_filesystem_reclaim_queue(FilesystemReclaimQueueUpdate {
                    dataset_id: keyspace.dataset_id(),
                    index,
                    pages,
                })?;
            }
        }
        Ok(())
    }
}

pub(crate) fn pending(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
    queue: &BPlusTreeReclaimQueue,
) -> Result<Option<PendingQueue>> {
    let current = runtime.filesystem_reclaim_index(keyspace.dataset_id())?;
    if current.is_none() {
        if queue.encoded_len() <= INLINE_BYTES {
            return Ok(crate::pending_legacy_filesystem_reclaim_queue(
                runtime.pool(),
                keyspace,
                queue,
            )?
            .map(|(key, bytes)| PendingQueue::Inline(key, bytes)));
        }
        // Validate legacy authority before replacing it with the first index.
        crate::load_legacy_filesystem_reclaim_queue(runtime.pool(), keyspace)?;
    }
    encode_paged(runtime, keyspace, queue, current.as_deref())
}

fn encode_paged(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
    queue: &BPlusTreeReclaimQueue,
    current: Option<&[u8]>,
) -> Result<Option<PendingQueue>> {
    let current_rows = current.map(index_rows).transpose()?;
    let mut previous = std::collections::BTreeSet::new();
    if let Some(rows) = current_rows {
        // Missing or damaged predecessor authority must not be silently
        // replaced. A selected page can be reused only after strict readback.
        for (count, digest) in rows {
            read_page(runtime, keyspace, count, digest)?;
            if !previous.insert(digest) {
                return Err(corrupt("duplicate page in selected mounted reclaim index"));
            }
        }
    }
    let mut index = Vec::new();
    index.extend_from_slice(INDEX_MAGIC);
    let mut pages = Vec::new();
    let mut page = Vec::with_capacity(PAGE_ENTRIES * ENTRY_BYTES);
    let mut prefix = None;
    let mut finish = |page: &mut Vec<u8>| {
        if page.is_empty() {
            return;
        }
        let digest = blake3::hash(page);
        let count = page.len() / ENTRY_BYTES;
        index.extend_from_slice(&(count as u16).to_le_bytes());
        index.extend_from_slice(digest.as_bytes());
        if !previous.contains(digest.as_bytes().as_slice()) {
            let payload = std::mem::replace(page, Vec::with_capacity(PAGE_ENTRIES * ENTRY_BYTES));
            pages.push((page_key(keyspace, digest.as_bytes()), payload));
        } else {
            page.clear();
        }
    };
    queue.for_each_ordered(|entry| {
        // A change cannot shift page boundaries in the next key prefix. The
        // secondary count limit also applies to an arbitrarily skewed prefix.
        let next_prefix = entry.object_key.0[0];
        if prefix != Some(next_prefix) || page.len() == PAGE_ENTRIES * ENTRY_BYTES {
            finish(&mut page);
            prefix = Some(next_prefix);
        }
        page.extend_from_slice(&entry.encode());
    });
    finish(&mut page);
    Ok((current != Some(&index)).then_some(PendingQueue::Paged { index, pages }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        LocalFileSystem, ReclaimObjectKey, ReclaimQueueFamily, RecoveryPolicy,
        RootAuthenticationKey, StoreOptions,
    };

    #[test]
    fn mounted_queue_staged_pages_do_not_select_debt_and_missing_selected_page_refuses() {
        let root = tempfile::tempdir().unwrap();
        let member = root.path().join("member.img");
        std::fs::File::create(&member)
            .unwrap()
            .set_len(64 << 20)
            .unwrap();
        let open = || {
            let mut fs = LocalFileSystem::open_with_block_devices(
                root.path(),
                std::slice::from_ref(&member),
                StoreOptions::default(),
                RootAuthenticationKey::demo_key(),
            )
            .unwrap();
            fs.stop_background_scheduler();
            fs
        };
        let entry = |prefix| {
            ReclaimQueueEntry::new(
                ReclaimObjectKey([prefix; 32]),
                -1,
                ReclaimQueueFamily::Extent,
            )
        };
        let mut fs = open();
        let keyspace = fs.object_keyspace();
        let mut old = BPlusTreeReclaimQueue::new();
        old.insert(entry(1));
        old.insert(entry(2));
        let legacy = pending(&fs.store, keyspace, &old).unwrap().unwrap();
        assert!(matches!(legacy, PendingQueue::Inline(..)));
        legacy.persist(&mut fs.store, keyspace).unwrap();
        // Force migration on this small fixture without changing product thresholds.
        let first = encode_paged(&fs.store, keyspace, &old, None)
            .unwrap()
            .unwrap();
        first.persist(&mut fs.store, keyspace).unwrap();
        assert_eq!(load(&fs.store, keyspace).unwrap().entries(), old.entries());

        let mut next = old.clone();
        next.insert(entry(3));
        let staged = pending(&fs.store, keyspace, &next).unwrap().unwrap();
        let PendingQueue::Paged { index, pages } = &staged else {
            panic!("expected a paged update")
        };
        assert_eq!(index_rows(index).unwrap().count(), 3);
        assert_eq!(
            pages.len(),
            1,
            "unmodified prefix pages must not be rewritten"
        );
        let (key, bytes) = &pages[0];
        // Complete the real dependency barrier and drop the owner before it
        // publishes any new selector. This models exactly that cut, not power loss.
        fs.store
            .pool_mut()
            .prepare_canonical_root_dependencies(&[(*key, bytes)])
            .unwrap();
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);

        let mut fs = open();
        assert_eq!(load(&fs.store, keyspace).unwrap().entries(), old.entries());
        assert!(fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, *key)
            .unwrap()
            .is_some());
        staged.persist(&mut fs.store, keyspace).unwrap();
        assert_eq!(load(&fs.store, keyspace).unwrap().entries(), next.entries());
        let mut protected = std::collections::BTreeSet::new();
        protect_pages(&fs.store, keyspace, &mut protected).unwrap();
        assert_eq!(protected.len(), 3);
        assert!(protected.contains(key));

        assert!(fs.store.pool_mut().delete_unreachable_data(*key).unwrap());
        fs.store.pool_mut().sync_all().unwrap();
        let is_missing = |error| {
            matches!(
                error,
                FileSystemError::CorruptState {
                    reason: "selected mounted reclaim page is missing",
                }
            )
        };
        assert!(is_missing(load(&fs.store, keyspace).unwrap_err()));
        assert!(is_missing(
            pending(&fs.store, keyspace, &old).err().unwrap()
        ));
        assert!(is_missing(
            protect_pages(&fs.store, keyspace, &mut protected).unwrap_err()
        ));
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
    }
}
