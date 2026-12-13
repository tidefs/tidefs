// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Private fold for the bounded, prefix-paged reclaim base. The legacy
//! index has no routing table, so planning verifies all pages but only
//! encodes changed prefixes. Cold recovery still verifies inherited pages.

use super::filesystem_reclaim_index::{
    self as index, MAGIC, MAX_DEBT_BASE_PAGES, MAX_PAGE_ENTRIES, debt_batch_key, debt_index, page_key,
};
use super::{
    DeviceIoClass, ObjectKey, PendingPayload, PoolRuntime, PoolRuntimeError, ROOT_DATASET_ID, Result,
    filesystem_reclaim_index_key,
};
use std::{collections::{BTreeMap, BTreeSet}, sync::Arc};
use tidefs_types_reclaim_queue_core::{ObjectKey as RowKey, ReclaimQueueEntry as Row};

const WIDTH: usize = Row::ENCODED_SIZE;

pub struct PreparedReclaimFold {
    owner: Arc<PendingPayload>,
    birth: u64,
    base: [u8; 32],
    frozen: (usize, [u8; 32]),
    index: Vec<u8>,
    pages: Vec<(ObjectKey, Vec<u8>)>,
}

fn corrupt(reason: &'static str) -> PoolRuntimeError { PoolRuntimeError::CorruptRoot(reason) }

fn decode_rows(bytes: &[u8]) -> impl Iterator<Item = Result<Row>> + '_ {
    bytes.chunks_exact(WIDTH).map(|row| Row::decode(row.try_into().expect("fixed reclaim row width"))
        .map_err(|_| corrupt("invalid reclaim fold row")))
}

impl PoolRuntime {
    pub fn prepare_reclaim_fold(&self, generation: u64, predecessor: [u8; 32]) -> Result<Option<PreparedReclaimFold>> {
        let Some(birth) = self.frozen_debt_birth else { return Ok(None); };
        let Some(envelope) = self.verified_reclaim_predecessor(generation, predecessor)? else { return Ok(None); };
        let debt = debt_index(&envelope)?;
        let Some((count, frozen)) = debt.frozen else { return Ok(None); };
        let bytes = self.read_fold_batch(count, frozen)?;
        let mut touched = BTreeMap::<u8, BTreeMap<RowKey, Row>>::new();
        for row in decode_rows(&bytes) {
            touched.entry(row?.object_key.0[0]).or_default();
        }
        let (_, base) = self.filesystem_reclaim_base(ROOT_DATASET_ID, *debt.base)?;
        let refs = index::rows(&base)?;
        if index::rows(&base)?.count() > MAX_DEBT_BASE_PAGES { return Ok(None); }
        let mut inherited = BTreeMap::<u8, Vec<(usize, [u8; 32])>>::new();
        let mut known = BTreeSet::new();
        let mut last = None;
        for (count, digest) in refs {
            let page = self.read_fold_object(page_key(ROOT_DATASET_ID, digest), count, digest)?;
            let prefix = page[0];
            if !known.insert(*digest) { return Err(corrupt("duplicate reclaim fold page")); }
            for row in decode_rows(&page) {
                let row = row?;
                if row.object_key.0[0] != prefix || last.is_some_and(|key| key >= row.object_key) {
                    return Err(corrupt("reclaim fold base is not ordered within its prefixes"));
                }
                last = Some(row.object_key);
                if let Some(bucket) = touched.get_mut(&prefix) { bucket.insert(row.object_key, row); }
            }
            if !touched.contains_key(&prefix) { inherited.entry(prefix).or_default().push((count, *digest)); }
        }
        for row in decode_rows(&bytes) {
            let row = row?;
            touched.get_mut(&row.object_key.0[0]).expect("frozen routes collected").insert(row.object_key, row);
        }
        let mut next = MAGIC.to_vec();
        let mut pages = Vec::new();
        for prefix in 0..=u8::MAX {
            if let Some(bucket) = touched.remove(&prefix) {
                let rows = bucket.into_values().collect::<Vec<_>>();
                for chunk in rows.chunks(MAX_PAGE_ENTRIES) {
                    let page = chunk.iter().flat_map(|row| row.encode()).collect::<Vec<u8>>();
                    let digest = *blake3::hash(&page).as_bytes();
                    write_reference(&mut next, chunk.len(), &digest);
                    if !known.contains(&digest) { pages.push((page_key(ROOT_DATASET_ID, &digest), page)); }
                }
            } else if let Some(refs) = inherited.remove(&prefix) {
                for (count, digest) in refs { write_reference(&mut next, count, &digest); }
            }
        }
        if index::rows(&next)?.count() > MAX_DEBT_BASE_PAGES { return Ok(None); }
        Ok(Some(PreparedReclaimFold { owner: Arc::clone(&self.pending_payload), birth, base: *debt.base,
            frozen: (count, *frozen), index: next, pages }))
    }

    pub fn install_reclaim_fold(&mut self, fold: &PreparedReclaimFold) -> Result<bool> {
        if !Arc::ptr_eq(&fold.owner, &self.pending_payload) || self.frozen_debt_birth != Some(fold.birth) {
            return Ok(false);
        }
        let Some((_, current)) = self.filesystem_reclaim_index_reference(ROOT_DATASET_ID) else { return Ok(false); };
        let Some(envelope) = self.verified_reclaim_predecessor(self.generation(), current)? else { return Ok(false); };
        let debt = debt_index(&envelope)?;
        if *debt.base != fold.base || debt.frozen.map(|(count, digest)| (count, *digest)) != Some(fold.frozen) {
            return Ok(false);
        }
        self.read_fold_batch(fold.frozen.0, &fold.frozen.1)?;
        if let Some((count, digest)) = debt.active { self.read_fold_batch(count, digest)?; }
        let digest = *blake3::hash(&fold.index).as_bytes();
        let next = index::with_folded_base(&envelope, &digest)?;
        let mut dependencies = fold.pages.clone();
        if digest != fold.base { dependencies.push((filesystem_reclaim_index_key(ROOT_DATASET_ID, &digest), fold.index.clone())); }
        self.publish_reclaim_debt(&next, &dependencies)?;
        self.frozen_debt_birth = None;
        Ok(true)
    }

    fn read_fold_batch(&self, count: usize, digest: &[u8; 32]) -> Result<Vec<u8>> {
        self.read_fold_object(debt_batch_key(ROOT_DATASET_ID, digest), count, digest)
    }

    fn read_fold_object(&self, key: ObjectKey, count: usize, digest: &[u8; 32]) -> Result<Vec<u8>> {
        let (bytes, receipt) = self.pool.get_with_current_receipt(DeviceIoClass::Data, key)?
            .ok_or_else(|| corrupt("selected reclaim fold object is missing"))?;
        if receipt.payload_digest != *digest || bytes.len() != count * WIDTH {
            return Err(corrupt("selected reclaim fold object differs"));
        }
        Ok(bytes)
    }
}

fn write_reference(index: &mut Vec<u8>, count: usize, digest: &[u8; 32]) {
    index.extend_from_slice(&(count as u16).to_le_bytes());
    index.extend_from_slice(digest);
}
