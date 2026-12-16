// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::collections::BTreeSet;

use tidefs_pool_runtime::filesystem_reclaim_index::{
    MAGIC as INDEX_MAGIC, MAX_PAGE_ENTRIES as PAGE_ENTRIES, page_key, rows as index_rows,
};
use tidefs_pool_runtime::{FilesystemReclaimQueueUpdate, PoolRuntime};

use crate::{
    filesystem_reclaim_queue_object_key, BPlusTreeReclaimQueue, DeviceIoClass, FileSystemError,
    FilesystemObjectKeyspace, ObjectKey, ReclaimQueueEntry, Result,
};

const ENTRY_BYTES: usize = ReclaimQueueEntry::ENCODED_SIZE;
pub(crate) const INLINE_BYTES: usize = 1024 * 1024;

fn corrupt(reason: &'static str) -> FileSystemError {
    FileSystemError::CorruptState { reason }
}

fn decode_entry(bytes: &[u8]) -> Result<ReclaimQueueEntry> {
    ReclaimQueueEntry::decode(bytes.try_into().expect("validated page width"))
        .map_err(|_| corrupt("selected mounted reclaim entry is invalid"))
}

fn read_page(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
    count: usize,
    digest: &[u8; 32],
) -> Result<Vec<u8>> {
    let (page, receipt) = runtime
        .pool()
        .get_with_current_receipt(DeviceIoClass::Data, page_key(keyspace.dataset_id(), digest))?
        .ok_or_else(|| corrupt("selected mounted reclaim page is missing"))?;
    if page.len() != count * ENTRY_BYTES || receipt.payload_digest != *digest {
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
        let entry = decode_entry(&page[offset..offset + ENTRY_BYTES]);
        offset += ENTRY_BYTES;
        Some(entry)
    });
    let queue = BPlusTreeReclaimQueue::from_ordered_stream(entries, |_| {
        corrupt("selected mounted reclaim pages failed ordered decode")
    })?;
    queue
        .validate()
        .map_err(|_| corrupt("mounted filesystem reclaim queue failed B+tree validation"))?;
    Ok(queue)
}

fn visit_indexed_pages(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
    index: &[u8],
    mut visit: impl FnMut(ObjectKey),
) -> Result<()> {
    for (count, digest) in index_rows(index)? {
        read_page(runtime, keyspace, count, digest)?;
        visit(page_key(keyspace.dataset_id(), digest));
    }
    Ok(())
}

/// Verify the same queue recovery would read, without constructing its tree.
/// For a paged queue, keep only one page and the last key across page edges.
pub(crate) fn check_selected_queue(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
) -> Result<()> {
    let Some(index) = runtime.filesystem_reclaim_index(keyspace.dataset_id())? else {
        let key = keyspace.scope(filesystem_reclaim_queue_object_key());
        if let Some((bytes, _)) = runtime.pool().get_with_current_receipt(DeviceIoClass::Data, key)? {
            crate::validate_legacy_reclaim_queue_bytes(&bytes)?;
        }
        return Ok(());
    };
    let mut previous = None;
    for (count, digest) in index_rows(&index)? {
        let page = read_page(runtime, keyspace, count, digest)?;
        for bytes in page.chunks_exact(ENTRY_BYTES) {
            let key = decode_entry(bytes)?.object_key;
            if previous.is_some_and(|last| last >= key) {
                return Err(corrupt("selected mounted reclaim keys are not strictly ordered"));
            }
            previous = Some(key);
        }
    }
    Ok(())
}

pub(crate) fn protect_pages(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
    keys: &mut std::collections::BTreeSet<ObjectKey>,
) -> Result<()> {
    if let Some(index) = runtime.filesystem_reclaim_index(keyspace.dataset_id())? {
        visit_indexed_pages(runtime, keyspace, &index, |key| {
            keys.insert(key);
        })?;
    } else {
        keys.insert(keyspace.scope(filesystem_reclaim_queue_object_key()));
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PendingQueue {
    Inline(ObjectKey, Vec<u8>),
    Paged {
        index: Vec<u8>,
        pages: Vec<(ObjectKey, Vec<u8>)>,
    },
}

impl PendingQueue {
    /// A coupled raw publication reports an error after its first write as
    /// uncertain. Only a clean capacity refusal can skip optional cleanup.
    pub(crate) fn refused_before_write(&self, runtime: &PoolRuntime, error: &FileSystemError) -> bool {
        matches!(self, Self::Paged { .. })
            && matches!(error, FileSystemError::PoolRuntime(
                tidefs_pool_runtime::PoolRuntimeError::Store(tidefs_local_object_store::StoreError::NoSpace)
            ))
            && runtime.can_protect_coupled_raw_root()
            && !runtime.publication_requires_reopen()
    }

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
    pending_queue(runtime, keyspace, queue, false)
}

/// A reclaim update that can be included in the selecting checkpoint. Never
/// prepare a replacement of the mutable legacy queue outside that checkpoint.
pub(crate) fn pending_checkpoint(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
    queue: &BPlusTreeReclaimQueue,
) -> Result<Option<PendingQueue>> {
    pending_queue(runtime, keyspace, queue, true)
}

fn pending_queue(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
    queue: &BPlusTreeReclaimQueue,
    checkpoint_only: bool,
) -> Result<Option<PendingQueue>> {
    let current = runtime.filesystem_reclaim_index(keyspace.dataset_id())?;
    if current.is_none() {
        if !checkpoint_only && queue.encoded_len() <= INLINE_BYTES {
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

/// Prepare ordinary checkpoint additions without copying or editing the live
/// tree. The caller holds its exclusion through the Pool selection and applies
/// these same edits only after selection succeeds.
/// Outer `None` means the exact staged encoding exceeded the work budget.
pub(crate) fn pending_checkpoint_overlay(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
    queue: &BPlusTreeReclaimQueue,
    edits: &[ReclaimQueueEntry],
    budget: usize,
) -> Result<Option<Option<PendingQueue>>> {
    debug_assert!(edits.windows(2).all(|pair| pair[0].object_key < pair[1].object_key));
    let current = runtime.filesystem_reclaim_index(keyspace.dataset_id())?;
    if current.is_none() {
        crate::load_legacy_filesystem_reclaim_queue(runtime.pool(), keyspace)?;
    }
    let previous = checked_page_digests(runtime, keyspace, current.as_deref())?;
    let Some(budget) = budget.checked_sub(std::mem::size_of_val(edits)) else {
        return Ok(None);
    };
    Ok(encode_paged_rows(keyspace, overlay_rows(queue, edits), current.as_deref(), previous, budget))
}

fn overlay_rows<'a>(
    queue: &'a BPlusTreeReclaimQueue,
    edits: &'a [ReclaimQueueEntry],
) -> impl Iterator<Item = &'a ReclaimQueueEntry> {
    let mut existing = queue.ordered_rows().peekable();
    let mut edits = edits.iter().peekable();
    std::iter::from_fn(move || {
        match (existing.peek(), edits.peek()) {
            (Some(old), Some(new)) if old.object_key < new.object_key => existing.next(),
            (Some(old), Some(new)) if old.object_key == new.object_key => {
                existing.next();
                edits.next()
            }
            (_, Some(_)) => edits.next(),
            (_, None) => existing.next(),
        }
    })
}

fn checked_page_digests(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
    current: Option<&[u8]>,
) -> Result<BTreeSet<[u8; 32]>> {
    let mut previous = BTreeSet::new();
    if let Some(index) = current {
        // Missing or damaged predecessor authority must not be silently
        // replaced. A selected page can be reused only after strict readback.
        for (count, digest) in index_rows(index)? {
            read_page(runtime, keyspace, count, digest)?;
            if !previous.insert(*digest) {
                return Err(corrupt("duplicate page in selected mounted reclaim index"));
            }
        }
    }
    Ok(previous)
}

fn encode_paged(
    runtime: &PoolRuntime,
    keyspace: FilesystemObjectKeyspace,
    queue: &BPlusTreeReclaimQueue,
    current: Option<&[u8]>,
) -> Result<Option<PendingQueue>> {
    let previous = checked_page_digests(runtime, keyspace, current)?;
    Ok(encode_paged_rows(keyspace, queue.ordered_rows(), current, previous, usize::MAX)
        .expect("an in-memory queue is smaller than the address space"))
}

#[cfg(test)]
fn encode_paged_from_checked_index(
    keyspace: FilesystemObjectKeyspace,
    queue: &BPlusTreeReclaimQueue,
    current: Option<&[u8]>,
    previous: BTreeSet<[u8; 32]>,
) -> Option<PendingQueue> {
    encode_paged_rows(keyspace, queue.ordered_rows(), current, previous, usize::MAX)
        .expect("an in-memory queue is smaller than the address space")
}

fn encode_paged_rows<'a>(
    keyspace: FilesystemObjectKeyspace,
    rows: impl Iterator<Item = &'a ReclaimQueueEntry>,
    current: Option<&[u8]>,
    previous: BTreeSet<[u8; 32]>,
    budget: usize,
) -> Option<Option<PendingQueue>> {
    let mut index = INDEX_MAGIC.to_vec();
    let mut room = budget.checked_sub(index.len())?;
    let mut pages = Vec::new();
    let mut page = Vec::new();
    let mut prefix = None;
    let mut finish = |page: &mut Vec<u8>| {
        if page.is_empty() {
            return Some(());
        }
        let digest = blake3::hash(page);
        let count = page.len() / ENTRY_BYTES;
        let rewrite = !previous.contains(digest.as_bytes());
        room = room.checked_sub(2 + digest.as_bytes().len())?;
        if rewrite {
            room = room.checked_sub(page.len())?;
        }
        index.extend_from_slice(&(count as u16).to_le_bytes());
        index.extend_from_slice(digest.as_bytes());
        if rewrite {
            pages.push((page_key(keyspace.dataset_id(), digest.as_bytes()), std::mem::take(page)));
        } else {
            page.clear();
        }
        Some(())
    };
    for entry in rows {
        // A change cannot shift page boundaries in the next key prefix. The
        // secondary count limit also applies to an arbitrarily skewed prefix.
        let next_prefix = entry.object_key.0[0];
        if prefix != Some(next_prefix) || page.len() == PAGE_ENTRIES * ENTRY_BYTES {
            finish(&mut page)?;
            prefix = Some(next_prefix);
        }
        page.extend_from_slice(&entry.encode());
    }
    finish(&mut page)?;
    Some((current != Some(&index)).then_some(PendingQueue::Paged { index, pages }))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        LocalFileSystem, ReclaimObjectKey, ReclaimQueueFamily, RecoveryPolicy,
        RootAuthenticationKey, StoreOptions,
    };

    use tidefs_local_object_store::pool::{RawDependencyReadQuote, ReplacementReadSource};
    use tidefs_pool_runtime::{FilesystemRootReplacement, ReplacementReadCredit};

    pub(crate) struct ReclaimReadWave {
        predecessor: FilesystemRootReplacement,
        index: RawDependencyReadQuote,
        index_bytes: Vec<u8>,
        keyspace: FilesystemObjectKeyspace,
        pages: Vec<([u8; 32], RawDependencyReadQuote)>,
        budget: ReplacementReadCredit,
    }

    pub(crate) struct CheckedReclaimReadWave(ReclaimReadWave);

    pub(crate) enum CheckedQueue {
        Stale,
        Current(Option<PendingQueue>),
    }

    impl ReclaimReadWave {
        pub(crate) fn read(self, source: &ReplacementReadSource) -> Result<Option<CheckedReclaimReadWave>> {
            Ok(self.verify(source, || false)?.then_some(CheckedReclaimReadWave(self)))
        }

        // Retain the capture on failure so the owner can distinguish a
        // failed current check from a late error against a retired root.
        pub(crate) fn finish(
            self, source: &ReplacementReadSource, cancelled: impl Fn() -> bool,
        ) -> FinishedReclaimReadWave {
            let result = self.verify(source, cancelled);
            FinishedReclaimReadWave { wave: self, result }
        }

        fn verify(&self, source: &ReplacementReadSource, cancelled: impl Fn() -> bool) -> Result<bool> {
            let mut budget = self.budget;
            let mut previous = None;
            for (digest, quote) in &self.pages {
                // Once admitted, the page read and receipt reread drain as a
                // unit. Check for cancellation before issuing the next pair.
                if cancelled() {
                    return Ok(false);
                }
                let Some((bytes, receipt)) = source.read_quoted_dependency(quote, &mut budget)? else {
                    return Ok(false);
                };
                if receipt.payload_digest != *digest {
                    return Err(corrupt("selected mounted reclaim page differs from its index"));
                }
                for bytes in bytes.chunks_exact(ENTRY_BYTES) {
                    let row = ReclaimQueueEntry::decode(bytes.try_into().expect("exact row width"))
                        .map_err(|_| corrupt("selected mounted reclaim entry is invalid"))?;
                    if previous.is_some_and(|key| key >= row.object_key) {
                        return Err(corrupt("selected mounted reclaim rows are not ordered"));
                    }
                    previous = Some(row.object_key);
                }
            }
            Ok(true)
        }

        fn is_current(&self, runtime: &PoolRuntime) -> bool {
            let pool = runtime.pool();
            runtime.filesystem_replacement_source(&self.predecessor).is_some()
                && pool.raw_dependency_quote_is_current(&self.index)
                && self.pages.iter().all(|(_, quote)| pool.raw_dependency_quote_is_current(quote))
        }
    }

    pub(crate) struct FinishedReclaimReadWave {
        wave: ReclaimReadWave,
        result: Result<bool>,
    }

    impl FinishedReclaimReadWave {
        pub(crate) fn collect(
            self,
            runtime: &PoolRuntime,
            queue: &BPlusTreeReclaimQueue,
        ) -> Result<CheckedQueue> {
            if !self.wave.is_current(runtime) {
                return Ok(CheckedQueue::Stale);
            }
            if !self.result? {
                return Ok(CheckedQueue::Stale);
            }
            Ok(CheckedQueue::Current(CheckedReclaimReadWave(self.wave).encode_checked(queue)))
        }
    }

    impl CheckedReclaimReadWave {
        pub(crate) fn is_current(&self, runtime: &PoolRuntime) -> bool {
            self.0.is_current(runtime)
        }

        pub(crate) fn encode(self, runtime: &PoolRuntime, queue: &BPlusTreeReclaimQueue) -> CheckedQueue {
            if !self.is_current(runtime) {
                return CheckedQueue::Stale;
            }
            CheckedQueue::Current(self.encode_checked(queue))
        }

        fn encode_checked(self, queue: &BPlusTreeReclaimQueue) -> Option<PendingQueue> {
            let Self(wave) = self;
            encode_paged_from_checked_index(
                wave.keyspace,
                queue,
                Some(&wave.index_bytes),
                wave.pages.into_iter().map(|(digest, _)| digest).collect(),
            )
        }
    }

    // Admission fixture, not a publication ticket or fallback.
    pub(crate) fn prepare_bounded_pages(
        runtime: &PoolRuntime,
        keyspace: FilesystemObjectKeyspace,
        credit: &mut ReplacementReadCredit,
        max_pages: usize,
        max_page_body: u64,
    ) -> Result<Option<ReclaimReadWave>> {
        if max_pages > 256 {
            return Ok(None);
        }
        let Some((key, digest)) = runtime.filesystem_reclaim_index_reference(keyspace.dataset_id()) else {
            return Ok(None);
        };
        let pool = runtime.pool();
        let max_index = tidefs_pool_runtime::filesystem_reclaim_index::encoded_len(max_pages).unwrap();
        let Some(index_quote) = pool.quote_raw_dependency_read(key, max_index as u64) else {
            return Ok(None);
        };
        let predecessor = runtime.capture_filesystem_root_replacement(keyspace.dataset_id())?;
        let Some((index, receipt)) = pool.read_quoted_raw_dependency(&index_quote, credit)? else {
            return Ok(None);
        };
        if receipt.payload_digest != digest {
            return Err(corrupt("selected mounted reclaim index digest differs"));
        }
        let mut plan: Vec<([u8; 32], RawDependencyReadQuote)> = Vec::new();
        let mut remaining = *credit;
        for (count, digest) in index_rows(&index)? {
            let len = (count * ENTRY_BYTES) as u64;
            if len > max_page_body {
                return Ok(None);
            }
            let Some(quote) = pool.quote_raw_dependency_read(page_key(keyspace.dataset_id(), digest), len) else {
                return Ok(None);
            };
            if quote.payload_len() != len {
                return Err(corrupt("selected mounted reclaim page differs from its index"));
            }
            if plan.iter().any(|(prior, _)| prior == digest) {
                return Err(corrupt("duplicate page in selected mounted reclaim index"));
            }
            let cost = quote.credit();
            let (Some(reads), Some(bytes)) = (remaining.reads.checked_sub(cost.reads), remaining.bytes.checked_sub(cost.bytes)) else {
                return Ok(None);
            };
            remaining = ReplacementReadCredit { reads, bytes };
            plan.push((*digest, quote));
        }
        // Charge every page before the first page read can fail.
        let budget = ReplacementReadCredit { reads: credit.reads - remaining.reads, bytes: credit.bytes - remaining.bytes };
        *credit = remaining;
        Ok(Some(ReclaimReadWave {
            predecessor,
            index: index_quote,
            index_bytes: index,
            keyspace,
            pages: plan,
            budget,
        }))
    }

    #[test]
    fn checked_reclaim_wave_encodes_the_same_update_without_owner_reads() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let mut fs = LocalFileSystem::open_with_block_devices(
            dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
        ).unwrap();
        fs.stop_background_scheduler();
        let keyspace = fs.object_keyspace();
        let entry = |prefix| {
            ReclaimQueueEntry::new(ReclaimObjectKey([prefix; 32]), -1, ReclaimQueueFamily::Extent)
        };
        let mut old = BPlusTreeReclaimQueue::new();
        for prefix in [1, 2, 3] {
            old.insert(entry(prefix));
        }
        let selected = encode_paged(&fs.store, keyspace, &old, None).unwrap().unwrap();
        selected.persist(&mut fs.store, keyspace).unwrap();
        let PendingQueue::Paged { index, .. } = selected else { panic!("selected index") };
        let mut candidate = BPlusTreeReclaimQueue::new();
        for prefix in [1, 3, 4] {
            candidate.insert(entry(prefix));
        }
        let stats = || fs.store.pool().stats();
        let before_strict = stats();
        let Some(PendingQueue::Paged { index: want_index, pages: want_pages }) =
            pending_checkpoint(&fs.store, keyspace, &candidate).unwrap()
        else { panic!("strict update") };
        let reference_reads = stats().total_read_ops - before_strict.total_read_ops;
        assert_eq!(want_pages.len(), 1);
        assert_eq!(want_pages[0].1, entry(4).encode());

        let prepare = |store: &PoolRuntime| {
            let mut credit = ReplacementReadCredit { reads: 12, bytes: 16 << 10 };
            let wave = prepare_bounded_pages(store, keyspace, &mut credit, 3, ENTRY_BYTES as u64)
                .unwrap().unwrap();
            let source = store.pool().replacement_read_source().unwrap().unwrap();
            std::thread::spawn(move || wave.read(&source)).join().unwrap().unwrap().unwrap()
        };
        let start = stats();
        let checked = prepare(&fs.store);
        let ready = stats();
        let CheckedQueue::Current(Some(PendingQueue::Paged { index: got_index, pages: got_pages })) =
            checked.encode(&fs.store, &candidate)
        else { panic!("current update") };
        assert_eq!((got_index, got_pages), (want_index, want_pages));
        assert_eq!(ready.total_read_ops - start.total_read_ops, reference_reads);
        assert_eq!(stats().total_read_ops, ready.total_read_ops);
        assert_eq!(stats().total_write_ops, start.total_write_ops);

        let checked = prepare(&fs.store);
        assert!(matches!(checked.encode(&fs.store, &old), CheckedQueue::Current(None)));
        let stale = prepare(&fs.store);
        fs.store.publish_filesystem_reclaim_queue(FilesystemReclaimQueueUpdate {
            dataset_id: keyspace.dataset_id(), index: &index, pages: &[],
        }).unwrap();
        assert!(matches!(stale.encode(&fs.store, &old), CheckedQueue::Stale));
    }

    #[test]
    fn selected_reclaim_read_quote_refuses_an_unfunded_wave() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member.img");
        std::fs::File::create(&path).unwrap().set_len(64 << 20).unwrap();
        let mut fs = LocalFileSystem::open_with_block_devices(
            dir.path(), std::slice::from_ref(&path), StoreOptions::default(), RootAuthenticationKey::demo_key(),
        ).unwrap();
        fs.stop_background_scheduler();
        let keyspace = fs.object_keyspace();
        let mut queue = BPlusTreeReclaimQueue::new();
        for prefix in [1, 2, 3] {
            queue.insert(ReclaimQueueEntry::new(ReclaimObjectKey([prefix; 32]), -1, ReclaimQueueFamily::Extent));
        }
        let selected = encode_paged(&fs.store, keyspace, &queue, None).unwrap().unwrap();
        selected.persist(&mut fs.store, keyspace).unwrap();
        let PendingQueue::Paged { index, pages } = selected else { unreachable!() };
        let pool = fs.store.pool();
        let frontier = pool.raw_member_next_records();
        let stats = || pool.stats();
        let before = stats();
        let (key, _) = fs.store.filesystem_reclaim_index_reference(keyspace.dataset_id()).unwrap();
        let index_cost = pool.quote_raw_dependency_read(key, index.len() as u64).unwrap().credit();
        let total = pages.iter().fold(index_cost, |sum, (key, data)| {
            let cost = pool.quote_raw_dependency_read(*key, data.len() as u64).unwrap().credit();
            ReplacementReadCredit { reads: sum.reads + cost.reads, bytes: sum.bytes + cost.bytes }
        });
        assert_eq!(before.total_read_ops, stats().total_read_ops);
        for (mut credit, max_pages) in [(total, 2), (ReplacementReadCredit { bytes: index_cost.bytes - 1, ..total }, 3)] {
            let original = credit;
            assert!(prepare_bounded_pages(&fs.store, keyspace, &mut credit, max_pages, ENTRY_BYTES as u64).unwrap().is_none());
            assert_eq!(credit, original);
            assert_eq!(before.total_read_ops, stats().total_read_ops);
        }
        for (mut credit, max_page_body) in [
            (ReplacementReadCredit { reads: total.reads - 1, ..total }, ENTRY_BYTES as u64),
            (ReplacementReadCredit { bytes: total.bytes - 1, ..total }, ENTRY_BYTES as u64),
            (total, ENTRY_BYTES as u64 - 1),
        ] {
            let original = credit;
            let start = stats();
            assert!(prepare_bounded_pages(&fs.store, keyspace, &mut credit, 3, max_page_body).unwrap().is_none());
            assert_eq!(credit, ReplacementReadCredit { reads: original.reads - index_cost.reads, bytes: original.bytes - index_cost.bytes });
            assert_eq!(stats().total_read_ops - start.total_read_ops, index_cost.reads);
        }
        let mut credit = total;
        let start = stats();
        let wave = prepare_bounded_pages(&fs.store, keyspace, &mut credit, 3, ENTRY_BYTES as u64).unwrap().unwrap();
        assert_eq!(credit, ReplacementReadCredit::default());
        let source = pool.replacement_read_source().unwrap().unwrap();
        let checked = std::thread::scope(|scope| scope.spawn(move || wave.read(&source)).join().unwrap())
            .unwrap().unwrap();
        assert!(checked.0.is_current(&fs.store));
        assert_eq!(stats().total_read_ops - start.total_read_ops, total.reads);
        assert_eq!(stats().total_write_ops, before.total_write_ops);
        assert_eq!(pool.raw_member_next_records(), frontier);
        assert_eq!(load(&fs.store, keyspace).unwrap().entries(), queue.entries());

        let mut credit = total;
        let wave = prepare_bounded_pages(&fs.store, keyspace, &mut credit, 3, ENTRY_BYTES as u64).unwrap().unwrap();
        let source = pool.replacement_read_source().unwrap().unwrap();
        let generation = fs.store.generation();
        let checked = std::thread::scope(|scope| {
            let (start, go) = std::sync::mpsc::sync_channel(0);
            let work = scope.spawn(move || {
                go.recv().unwrap();
                wave.read(&source)
            });
            let publish = fs.store.publish_filesystem_reclaim_queue(FilesystemReclaimQueueUpdate {
                dataset_id: keyspace.dataset_id(), index: &index, pages: &[],
            });
            start.send(()).unwrap();
            let checked = work.join().unwrap().unwrap().unwrap();
            publish.unwrap();
            checked
        });
        assert!(fs.store.generation() > generation);
        assert_eq!(load(&fs.store, keyspace).unwrap().entries(), queue.entries());
        assert!(!checked.0.is_current(&fs.store));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cancelled_reclaim_read_holds_the_import_until_collected() {
        use crate::recovery::bounded_rebake::{PreparationLane, PreparationResult};
        use std::{sync::mpsc, time::{Duration, Instant}};
        use tidefs_local_object_store::{pool::AdmittedPoolOpen, worker_budget::WorkerBudget};
        use tidefs_pool_import::{ImportError, pool_export, pool_import_owned_for_filesystem_mount};

        let timeout = Duration::from_secs(10);
        for export_at in 0..3 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("member.img");
            std::fs::File::create(&path).unwrap().set_len(64 << 20).unwrap();
            let devices = std::slice::from_ref(&path);
            let locks = dir.path().join("locks");
            let options = StoreOptions::default();
            let auth = RootAuthenticationKey::demo_key();
            let mut initial = LocalFileSystem::open_with_block_devices(dir.path(), devices, options.clone(), auth).unwrap();
            let pool_uuid = initial.pool_runtime().pool().pool_guid();
            let pool_name = initial.pool_runtime().pool().name().to_owned();
            initial.close_mounted().unwrap();
            drop(initial);
            pool_export(devices, &locks, pool_uuid, &pool_name, false).unwrap();
            let mut owner = Some(pool_import_owned_for_filesystem_mount(devices, &locks, false, None).unwrap());
            let import = owner.as_mut().unwrap();
            let pool_uuid = import.imported().config.pool_uuid;
            let record = locks.join(pool_uuid.iter().map(|b| format!("{b:02x}")).collect::<String>());
            let claim = std::fs::read(&record).unwrap();
            let pool = import.open_mounted_pool(dir.path(), &options, AdmittedPoolOpen::Writable).unwrap();
            let mut fs = LocalFileSystem::open_mounted_on_pool(
                pool, "root", options.clone(), Default::default(), auth, RecoveryPolicy::default(),
            ).unwrap();
            fs.stop_background_scheduler();
            let keyspace = fs.object_keyspace();
            let mut queue = BPlusTreeReclaimQueue::new();
            queue.insert(ReclaimQueueEntry::new(ReclaimObjectKey([1; 32]), -1, ReclaimQueueFamily::Extent));
            encode_paged(&fs.store, keyspace, &queue, None).unwrap().unwrap().persist(&mut fs.store, keyspace).unwrap();

            let mut credit = ReplacementReadCredit { reads: 6, bytes: 8 << 10 };
            let wave = prepare_bounded_pages(&fs.store, keyspace, &mut credit, 1, ENTRY_BYTES as u64).unwrap().unwrap();
            let source = fs.store.pool().replacement_read_source().unwrap().unwrap();
            let selection = fs.store.pool().raw_canonical_selection().unwrap();
            let reads = fs.store.pool().stats().total_read_ops;
            let worker_budget = WorkerBudget::new(Some(1));
            let mut lane = PreparationLane::new().unwrap();
            let (entered, wait) = mpsc::channel();
            let (release, proceed) = mpsc::channel();
            let (observed, checked) = mpsc::channel();
            assert!(lane.start_with_member_io(
                || worker_budget.try_reserve(1), Some(import.retain_member_io().unwrap()), move |_| {
                    entered.send(()).unwrap();
                    proceed.recv_timeout(timeout).unwrap();
                    let result = wave.read(&source);
                    observed.send(result.as_ref().is_ok_and(Option::is_some)).unwrap();
                    result
                },
            ));
            wait.recv_timeout(timeout).unwrap();
            lane.cancel();
            assert!(lane.try_collect().is_none());
            assert!(worker_budget.try_reserve(1).is_none());

            let refuse_export = |owner: &mut Option<tidefs_pool_import::PoolImportOwner>| {
                assert!(matches!(owner.take().unwrap().export(), Err(ImportError::MemberIoInFlight { pool_uuid: id }) if id == pool_uuid));
                assert_eq!(std::fs::read(&record).unwrap(), claim);
            };
            if export_at == 0 {
                refuse_export(&mut owner);
            }
            release.send(()).unwrap();
            assert!(checked.recv_timeout(timeout).unwrap());
            let deadline = Instant::now() + timeout;
            while !lane.is_finished() {
                assert!(Instant::now() < deadline, "worker did not return a terminal result");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(fs.store.pool().stats().total_read_ops - reads, 3);
            assert_eq!(fs.store.pool().raw_canonical_selection(), Some(selection));
            assert!(worker_budget.try_reserve(1).is_none());
            if export_at == 1 {
                refuse_export(&mut owner);
            }
            assert!(matches!(lane.try_collect(), Some(PreparationResult::Cancelled)));
            assert!(worker_budget.try_reserve(1).is_some());
            fs.close_mounted().unwrap();
            drop(fs);
            if let Some(owner) = owner {
                owner.export().unwrap();
                assert!(!record.exists());
                let mut owner = pool_import_owned_for_filesystem_mount(devices, &locks, true, None).unwrap();
                let pool = owner.open_mounted_pool(dir.path(), &options, AdmittedPoolOpen::ReadOnly).unwrap();
                let cold = LocalFileSystem::open_mounted_on_pool(
                    pool, "root", options, Default::default(), auth, RecoveryPolicy::ReadOnly,
                ).unwrap();
                assert_eq!(load(&cold.store, keyspace).unwrap().entries(), queue.entries());
                drop(cold);
                owner.export().unwrap();
            }
        }
    }

    #[test]
    fn detached_reclaim_page_wave_stops_at_the_first_damaged_record() {
        use std::{fs::OpenOptions, os::unix::fs::FileExt};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member.img");
        std::fs::File::create(&path).unwrap().set_len(64 << 20).unwrap();
        let open = |policy| {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path(), std::slice::from_ref(&path), "tidefs", Default::default(),
                StoreOptions::default(), RootAuthenticationKey::demo_key(), policy,
            ).unwrap();
            fs.stop_background_scheduler();
            fs
        };
        let mut fs = open(RecoveryPolicy::default());
        let guard = [0x31; 4096];
        let inode = fs.create_file("/guard", 0o640).unwrap().inode_id;
        fs.write_file_by_inode(inode, 0, &guard).unwrap();
        fs.sync_inode(inode).unwrap();
        let keyspace = fs.object_keyspace();
        let mut queue = BPlusTreeReclaimQueue::new();
        for prefix in [1, 2, 3] {
            queue.insert(ReclaimQueueEntry::new(ReclaimObjectKey([prefix; 32]), -1, ReclaimQueueFamily::Extent));
        }
        let selected = encode_paged(&fs.store, keyspace, &queue, None).unwrap().unwrap();
        selected.persist(&mut fs.store, keyspace).unwrap();
        let PendingQueue::Paged { pages, .. } = selected else { unreachable!() };
        assert_eq!(pages.len(), 3);

        let pool = fs.store.pool();
        let location = |key| pool.raw_primary_store().location_of(key).unwrap().payload_offset;
        let receipt_location = |key: ObjectKey| {
            let mut hash = blake3::Hasher::new_derive_key("TideFS pool placement receipt object key v1");
            hash.update(b"receipt");
            hash.update(&key.as_bytes32());
            let mut bytes = *hash.finalize().as_bytes();
            bytes[..8].copy_from_slice(b"TFSPRCPT");
            location(ObjectKey::from_bytes32(bytes))
        };
        let offsets = [location(pages[0].0), receipt_location(pages[0].0), location(pages[2].0), receipt_location(pages[2].0)];
        let disk = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let original = offsets.map(|offset| {
            let mut byte = [0];
            disk.read_exact_at(&mut byte, offset).unwrap();
            byte[0]
        });
        let frontier = pool.raw_member_next_records();
        let canonical = pool.raw_canonical_selection().unwrap();
        let writes = pool.stats().total_write_ops;
        let mut observations = Vec::new();
        for faults in [&[0][..], &[1], &[2], &[3], &[0, 3], &[1, 2]] {
            let mut credit = ReplacementReadCredit { reads: 32, bytes: 32 << 10 };
            let wave = prepare_bounded_pages(&fs.store, keyspace, &mut credit, 3, ENTRY_BYTES as u64)
                .unwrap().unwrap();
            assert_eq!(wave.budget.reads, 9);
            assert_eq!(credit.reads, 20);
            let source = pool.replacement_read_source().unwrap().unwrap();

            for &i in faults {
                disk.write_all_at(&[original[i] ^ 1], offsets[i]).unwrap();
            }
            disk.sync_data().unwrap();
            let before = pool.stats().total_read_ops;
            let owner = pending_checkpoint(&fs.store, keyspace, &queue).err().expect("damaged queue must refuse preparation");
            let middle = pool.stats().total_read_ops;
            let worker = std::thread::scope(|scope| scope.spawn(move || wave.read(&source)).join().unwrap())
                .err().expect("damaged queue cannot return a checked wave");
            let end = pool.stats().total_read_ops;
            for &i in faults {
                disk.write_all_at(&[original[i]], offsets[i]).unwrap();
            }
            disk.sync_data().unwrap();

            let owner = owner.to_string();
            let worker = worker.to_string();
            eprintln!("faults={faults:?} read_ops owner={} worker={} owner_error={owner:?} worker_error={worker:?}", middle - before, end - middle);
            if faults.len() == 1 {
                observations.push((owner, worker, middle - before, end - middle));
            } else {
                let first = &observations[faults[0]];
                assert_eq!((owner, worker, middle - before, end - middle), *first);
            }
            assert_eq!(pool.raw_member_next_records(), frontier);
            assert_eq!(pool.raw_canonical_selection(), Some(canonical));
            assert_eq!(pool.stats().total_write_ops, writes);
            assert!(!fs.store.publication_requires_reopen());
            assert_eq!(load(&fs.store, keyspace).unwrap().entries(), queue.entries());
        }
        assert!(observations[0].3 < observations[2].3);
        assert!(observations[1].3 < observations[3].3);
        drop(disk);
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);
        for policy in [RecoveryPolicy::ReadOnly, RecoveryPolicy::default()] {
            let mut cold = open(policy);
            assert_eq!(load(&cold.store, keyspace).unwrap().entries(), queue.entries());
            assert_eq!(cold.read_file("/guard").unwrap(), guard);
            cold.recovery_policy = RecoveryPolicy::ReadOnly;
        }
    }

    #[test]
    fn first_mounted_write_does_not_queue_an_implicit_empty_predecessor() {
        let root = tempfile::tempdir().unwrap();
        let member = root.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let open = |policy| {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                root.path(),
                std::slice::from_ref(&member),
                "tidefs",
                tidefs_local_object_store::pool::PoolRedundancyPolicy::default(),
                StoreOptions::default(),
                RootAuthenticationKey::demo_key(),
                policy,
            ).unwrap();
            fs.stop_background_scheduler();
            fs
        };
        let mut fs = open(RecoveryPolicy::default());
        fs.enable_idle_reclaim();
        fs.set_auto_commit(false).unwrap();
        let empty = fs.create_file("/file", 0o640).unwrap();
        let keyspace = fs.object_keyspace();
        let implicit = keyspace.content(empty.inode_id, empty.data_version);
        assert!(fs.store.pool().raw_retirement_slots_empty(implicit));
        assert_eq!(
            fs.store.pool().get_with_current_receipt(DeviceIoClass::Data, implicit).unwrap(),
            None,
        );

        fs.write_file_by_inode(empty.inode_id, 0, &[0x35; 4096]).unwrap();
        fs.sync_inode(empty.inode_id).unwrap();
        assert_eq!(fs.read_file("/file").unwrap(), vec![0x35; 4096]);
        let implicit = ReclaimObjectKey(*implicit.as_bytes());
        let first = load(&fs.store, keyspace).unwrap();
        let synthetic = first.get(&implicit);
        assert_eq!(fs.reclaim_queue.lock().unwrap().get(&implicit), synthetic);
        eprintln!("implicit predecessor selected as reclaim debt: {synthetic:?}");

        let predecessor = fs.inode(empty.inode_id).unwrap().clone();
        let predecessor = keyspace.content(predecessor.inode_id, predecessor.data_version);
        fs.create_snapshot("before-zero").unwrap();
        let empty = fs.truncate_file("/file", 0).unwrap();
        fs.sync_inode(empty.inode_id).unwrap();
        assert_eq!(fs.read_file("/file").unwrap(), Vec::<u8>::new());
        let zero = keyspace.content(empty.inode_id, empty.data_version);
        assert!(fs.store.pool().raw_retirement_slots_empty(zero));
        let predecessor = ReclaimObjectKey(*predecessor.as_bytes());
        assert!(load(&fs.store, keyspace).unwrap().get(&predecessor).is_some());
        assert_eq!(fs.extract_snapshot_file_from_open_pool("before-zero", "/file").unwrap(), vec![0x35; 4096]);
        fs.write_file_by_inode(empty.inode_id, 0, &[0x76; 4096]).unwrap();
        fs.sync_inode(empty.inode_id).unwrap();
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);

        let mut fs = open(RecoveryPolicy::ReadOnly);
        assert_eq!(fs.read_file("/file").unwrap(), vec![0x76; 4096]);
        let selected = load(&fs.store, keyspace).unwrap();
        assert_eq!(selected.get(&ReclaimObjectKey(*zero.as_bytes())), None);
        assert_eq!(fs.extract_snapshot_file_from_open_pool("before-zero", "/file").unwrap(), vec![0x35; 4096]);
        assert_eq!(synthetic, None, "no object was ever stored for the initial empty inode");
        assert_eq!(selected.get(&implicit), None);
    }

    #[test]
    fn raw_checkpoint_retires_only_superseded_reclaim_indexes_and_pages() {
        let root = tempfile::tempdir().unwrap();
        let member = root.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let open = |policy| {
            let mut filesystem = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                root.path(),
                std::slice::from_ref(&member),
                "tidefs",
                tidefs_local_object_store::pool::PoolRedundancyPolicy::default(),
                StoreOptions::default(),
                RootAuthenticationKey::demo_key(),
                policy,
            ).unwrap();
            filesystem.stop_background_scheduler();
            filesystem
        };
        let mut fs = open(RecoveryPolicy::default());
        let keyspace = fs.object_keyspace();
        let entry = |prefix| {
            ReclaimQueueEntry::new(ReclaimObjectKey([prefix; 32]), -1, ReclaimQueueFamily::Extent)
        };
        let mut old = BPlusTreeReclaimQueue::new();
        old.insert(entry(1));
        old.insert(entry(2));
        let initial = encode_paged(&fs.store, keyspace, &old, None).unwrap().unwrap();
        initial.persist(&mut fs.store, keyspace).unwrap();
        let selected_index = |runtime: &PoolRuntime| {
            runtime.filesystem_reclaim_index(keyspace.dataset_id()).unwrap().unwrap()
        };
        let first = selected_index(&fs.store);
        let pages = |index: &[u8]| {
            index_rows(index).unwrap().map(|(_, digest)| page_key(keyspace.dataset_id(), digest))
                .collect::<Vec<_>>()
        };
        let [obsolete, shared]: [ObjectKey; 2] = pages(&first).try_into().unwrap();
        let first_keys = fs.store.canonical_root_object_keys().unwrap();
        let mut next = BPlusTreeReclaimQueue::new();
        next.insert(entry(2));
        next.insert(entry(3));
        let replacement = pending(&fs.store, keyspace, &next).unwrap().unwrap();
        replacement.persist(&mut fs.store, keyspace).unwrap();
        let index = selected_index(&fs.store);
        let [retained, new]: [ObjectKey; 2] = pages(&index).try_into().unwrap();
        assert_eq!(retained, shared);
        let selected_keys = fs.store.canonical_root_object_keys().unwrap();
        let old_index: Vec<_> = first_keys.into_iter().filter(|key| !selected_keys.contains(key)).collect();
        assert_eq!(old_index.len(), 1);
        let pool = fs.store.pool_mut();
        let guard = ObjectKey::from_name(b"unrelated payload at the raw checkpoint");
        pool.put(DeviceIoClass::Data, guard, b"unchanged").unwrap();
        let scratch = vec![0x47; 3 << 20];
        let pads = (0..14).map(|i| ObjectKey::from_name([0xe5, i])).collect::<Vec<_>>();
        for &key in &pads {
            pool.put(DeviceIoClass::Data, key, &scratch).unwrap();
        }
        for &key in &pads[..10] {
            assert!(pool.delete_unreachable_data(key).unwrap());
        }
        pool.sync_all().unwrap();
        assert!(pool.has_raw_online_checkpoint_work());
        assert!(pool.get_with_current_receipt(DeviceIoClass::Data, obsolete).unwrap().is_some());
        let (bytes, acknowledged) = fs.store.checkpoint_mounted_raw_retirement(None, &[], |_, _| false).unwrap();
        assert!(bytes > 0);
        assert!(acknowledged.is_empty());
        // Bypass destructor flushes: the raw checkpoint itself must persist the result.
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);

        let cold = open(RecoveryPolicy::ReadOnly);
        assert_eq!(selected_index(&cold.store), index);
        assert_eq!(load(&cold.store, keyspace).unwrap().entries(), next.entries());
        let pool = cold.store.pool();
        for key in [obsolete, old_index[0]] {
            assert!(pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap().is_none(),
                "superseded reclaim index or page still has a current receipt: {key:?}");
            assert!(pool.raw_primary_store().version_locations_of(key).is_empty());
        }
        for key in [shared, new] {
            assert!(pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap().is_some());
        }
        assert_eq!(pool.get(DeviceIoClass::Data, guard).unwrap().as_deref(), Some(&b"unchanged"[..]));
    }

    #[test]
    fn paged_forget_validation_refusal_retains_the_exact_live_and_selected_queue() {
        check_paged_forget_failure(false);
    }

    #[test]
    fn uncertain_paged_forget_keeps_live_queue_and_fences_writes() {
        check_paged_forget_failure(true);
    }

    fn check_paged_forget_failure(uncertain: bool) {
        let root = tempfile::tempdir().unwrap();
        let member = root.path().join("member.img");
        std::fs::File::create(&member)
            .unwrap()
            .set_len(64 << 20)
            .unwrap();
        let open = |policy| {
            let mut filesystem = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                root.path(),
                std::slice::from_ref(&member),
                "tidefs",
                tidefs_local_object_store::pool::PoolRedundancyPolicy::default(),
                StoreOptions::default(),
                RootAuthenticationKey::demo_key(),
                policy,
            )
            .unwrap();
            filesystem.stop_background_scheduler();
            filesystem
        };
        let mut fs = open(RecoveryPolicy::default());
        fs.create_file("/guard", 0o640).unwrap();
        fs.write_file("/guard", 0, &[0x31; 4096]).unwrap();
        fs.sync_all().unwrap();
        let keyspace = fs.object_keyspace();
        let completed = ReclaimObjectKey([0xc3; 32]);
        let retained = ReclaimObjectKey([0xc4; 32]);
        let unrelated_page = ReclaimObjectKey([0xd1; 32]);
        let queue = fs.filesystem.reclaim_queue.clone();
        for key in [completed, retained, unrelated_page] {
            queue.lock().unwrap().insert(ReclaimQueueEntry::new(
                key,
                -1,
                ReclaimQueueFamily::Extent,
            ));
            assert!(
                fs.store
                    .pool()
                    .get_with_current_receipt(DeviceIoClass::Data, ObjectKey::from_bytes(key.0))
                    .unwrap()
                    .is_none()
            );
        }
        // Force a paged selector without altering the production size limits.
        pending_checkpoint(&fs.store, keyspace, &queue.lock().unwrap())
            .unwrap()
            .unwrap()
            .persist(&mut fs.store, keyspace)
            .unwrap();
        fs.store.pool_mut().sync_all().unwrap();
        let previous = fs
            .store
            .filesystem_reclaim_index(keyspace.dataset_id())
            .unwrap()
            .unwrap();
        assert!(index_rows(&previous).unwrap().count() >= 2);
        let exact = load(&fs.store, keyspace).unwrap().entries();
        let done = std::collections::BTreeSet::from([completed]);
        let before = fs.store.generation();
        let after: Vec<_> = exact
            .iter()
            .copied()
            .filter(|(key, _)| *key != completed)
            .collect();
        if uncertain {
            fs.store
                .fail_next_root_sync_for_test(std::io::Error::from_raw_os_error(5));
            let error = fs.forget_completed_reclaim_entries(&done, true).unwrap_err();
            match error {
                FileSystemError::PublishOutcomeUncertain {
                    source: tidefs_local_object_store::StoreError::Io { operation, source, .. },
                    ..
                } => {
                    assert_eq!(operation, "sync written canonical root");
                    assert_eq!(source.raw_os_error(), Some(5));
                }
                error => panic!("expected uncertain canonical root sync: {error:?}"),
            }
            let live = queue.lock().unwrap().entries();
            assert_eq!(live, exact);
            assert_eq!(fs.store.generation(), before);
            assert!(matches!(
                fs.fsync_all(),
                Err(FileSystemError::MutationRequiresReopen { .. })
            ));
            fs.recovery_policy = RecoveryPolicy::ReadOnly;
            drop(fs);
            let cold = open(RecoveryPolicy::ReadOnly);
            let recovered = load(&cold.store, keyspace).unwrap().entries();
            assert!(recovered == exact || recovered == after);
            assert_eq!(cold.read_file("/guard").unwrap(), &[0x31; 4096]);
            return;
        }
        let page = index_rows(&previous).unwrap().next().unwrap().1;
        let damaged = page_key(keyspace.dataset_id(), page);
        let backup = fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, damaged)
            .unwrap()
            .expect("selected page to remove")
            .0;
        assert!(
            fs.store
                .pool_mut()
                .delete_unreachable_data(damaged)
                .unwrap()
        );
        fs.store.pool_mut().sync_all().unwrap();
        let frontier = fs.store.pool().raw_member_next_records();
        let result = fs.forget_completed_reclaim_entries(&done, true);
        eprintln!(
            "forget={result:?}, fenced={} before={before} after={}",
            fs.store.publication_requires_reopen(),
            fs.store.generation()
        );
        assert!(
            matches!(
                result,
                Err(FileSystemError::CorruptState {
                    reason: "selected mounted reclaim page is missing",
                })
            ),
            "selected page loss must be reported: {result:?}"
        );
        assert_eq!(fs.store.generation(), before);
        assert_eq!(fs.store.pool().raw_member_next_records(), frontier);
        assert_eq!(
            fs.store
                .filesystem_reclaim_index(keyspace.dataset_id())
                .unwrap()
                .unwrap(),
            previous
        );
        // Restore the deliberately removed dependency for the retry and independent
        // persistent comparison. The selecting index and queue are unchanged.
        fs.store
            .pool_mut()
            .put(DeviceIoClass::Data, damaged, &backup)
            .unwrap();
        fs.store.pool_mut().sync_all().unwrap();
        assert_eq!(load(&fs.store, keyspace).unwrap().entries(), exact);
        let live = queue.lock().unwrap().entries();
        assert_eq!(live, exact);
        // The failure came before selecting the new root. A clean same-owner
        // retry must drop exactly the absent original and keep the guard.
        assert!(!fs.store.publication_requires_reopen());
        assert!(fs.forget_completed_reclaim_entries(&done, true).unwrap());
        assert_eq!(load(&fs.store, keyspace).unwrap().entries(), after);
        let live = queue.lock().unwrap().entries();
        assert_eq!(live, after);
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);
        let cold = open(RecoveryPolicy::ReadOnly);
        assert_eq!(load(&cold.store, keyspace).unwrap().entries(), after);
        assert_eq!(cold.read_file("/guard").unwrap(), &[0x31; 4096]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "inspect only a disposable inactive member supplied by the mounted cut runner"]
    fn inspect_overlay_cut_member() {
        use crate::types::TransactionManifestObjectRole::TransactionExtentMap;
        use tidefs_local_object_store::PoolRedundancyPolicy;
        use tidefs_pool_runtime::ROOT_DATASET_ID;

        let member = std::path::PathBuf::from(std::env::var_os("TIDEFS_QA_OVERLAY_MEMBER").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let name = std::env::var("TIDEFS_QA_OVERLAY_POOL").unwrap();
        let auth = RootAuthenticationKey::from_environment().unwrap();
        let runtime = PoolRuntime::open_block_devices_read_only(
            dir.path(), &[member], &name, PoolRedundancyPolicy::default(), &StoreOptions::default(),
        ).unwrap();
        let id = ROOT_DATASET_ID;
        let keyspace = FilesystemObjectKeyspace::new(id);
        let (state, root) = crate::recovery::load_canonical_committed_state(&runtime, auth).unwrap();
        let (_, manifest, _) = crate::recovery::read_pool_authenticated_transaction_manifest(
            runtime.pool(), &root, auth, keyspace,
        ).unwrap();
        let queue = load(&runtime, keyspace).unwrap();
        let index = runtime.filesystem_reclaim_index(id).unwrap().unwrap();
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let pages: Vec<_> = index_rows(&index).unwrap().map(|(count, digest)| {
            let key = page_key(id, digest);
            let bytes = read_page(&runtime, keyspace, count, digest).unwrap();
            serde_json::json!({"key": hex(key.as_bytes()),
                "receipt": format!("{:?}", runtime.pool().raw_receipt_identity(DeviceIoClass::Data, key).unwrap()),
                "offset": runtime.pool().raw_primary_store().location_of(key).unwrap().payload_offset,
                "prefix": bytes[0]})
        }).collect();
        let maps: Vec<_> = manifest.entries.iter().filter(|row| row.role == TransactionExtentMap).map(|row| {
            let key = row.object_key;
            serde_json::json!({"key": hex(key.as_bytes()),
                "receipt": format!("{:?}", runtime.pool().raw_receipt_identity(DeviceIoClass::Metadata, key).unwrap())})
        }).collect();
        let births: Vec<_> = state.last_extent_map_write_tx.iter().map(|(id, birth)| (id.get(), birth)).collect();
        println!("QA_OVERLAY_STATE {}", serde_json::json!({
            "pool": runtime.generation(), "tx": root.transaction_id,
            "root": hex(runtime.dataset_root(id).unwrap().object_key.as_bytes()),
            "index": blake3::hash(&index).to_hex().as_str(), "queue_bytes": queue.encoded_len(),
            "rows": queue.ordered_rows().map(|row| hex(&row.encode())).collect::<Vec<_>>(),
            "pages": pages, "maps": maps, "births": births,
            "groups": state.selected_extent_groups.len(),
        }));
    }

    #[test]
    fn overlay_matches_full_queue_encoding_and_checks_unedited_pages() {
        use std::{fs::OpenOptions, os::unix::fs::FileExt};

        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let mut fs = LocalFileSystem::open_with_block_devices(
            dir.path(), std::slice::from_ref(&member), StoreOptions::default(),
            RootAuthenticationKey::demo_key(),
        ).unwrap();
        fs.stop_background_scheduler();
        let keyspace = fs.object_keyspace();
        let row = |prefix, suffix: u16, delta| {
            let mut key = [prefix; 32];
            key[30..].copy_from_slice(&suffix.to_be_bytes());
            ReclaimQueueEntry::new(ReclaimObjectKey(key), delta, ReclaimQueueFamily::Extent)
        };
        let mut old = BPlusTreeReclaimQueue::new();
        for prefix in [1, 2] {
            for i in 1..=800 {
                old.insert(row(prefix, i, -1));
            }
        }
        let selected = pending_checkpoint(&fs.store, keyspace, &old).unwrap().unwrap();
        selected.persist(&mut fs.store, keyspace).unwrap();
        let PendingQueue::Paged { index: prior, pages } = selected else { panic!("expected pages") };
        let untouched = pages[1].0;
        assert!(old.encoded_len() > 64 * 1024);
        let edits = [row(1, 0, -2), row(1, 5, -3), row(3, 0, -7)];
        let mut next = old.clone();
        for entry in edits { next.insert(entry); }
        let reference = pending_checkpoint(&fs.store, keyspace, &next).unwrap().unwrap();
        let PendingQueue::Paged { index, pages } = &reference else { panic!("expected pages") };
        assert_eq!(pages.len(), 2);
        assert!(!pages.iter().any(|(key, _)| *key == untouched));
        let exact = std::mem::size_of_val(&edits) + index.len()
            + pages.iter().map(|(_, bytes)| bytes.len()).sum::<usize>();
        assert!(exact < 64 * 1024);
        let prepare = |budget| pending_checkpoint_overlay(&fs.store, keyspace, &old, &edits, budget);
        let root = fs.store.generation();
        let frontier = fs.store.pool().raw_member_next_records();
        assert_eq!(prepare(exact - 1).unwrap(), None);
        assert_eq!(prepare(exact).unwrap(), Some(Some(reference)));
        assert_eq!(fs.store.generation(), root);
        assert_eq!(fs.store.pool().raw_member_next_records(), frontier);
        assert_eq!(fs.store.filesystem_reclaim_index(keyspace.dataset_id()).unwrap(), Some(prior));
        assert_eq!(load(&fs.store, keyspace).unwrap().entries(), old.entries());

        // The overlay still freshly verifies a selected page with no edited row.
        let offset = fs.store.pool().raw_primary_store().location_of(untouched).unwrap().payload_offset;
        let disk = OpenOptions::new().read(true).write(true).open(member).unwrap();
        let mut before = [0];
        disk.read_exact_at(&mut before, offset).unwrap();
        disk.write_all_at(&[before[0] ^ 1], offset).unwrap();
        disk.sync_data().unwrap();
        assert!(prepare(exact).is_err());
        assert_eq!(fs.store.generation(), root);
        assert_eq!(fs.store.pool().raw_member_next_records(), frontier);
        disk.write_all_at(&before, offset).unwrap();
        disk.sync_data().unwrap();
        let update = prepare(exact).unwrap().unwrap().unwrap();
        update.persist(&mut fs.store, keyspace).unwrap();
        assert_eq!(load(&fs.store, keyspace).unwrap().entries(), next.entries());
    }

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
