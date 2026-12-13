// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Private fold for the bounded, prefix-paged reclaim base. A routed
//! index permits charging touched pages before reading them.

use super::filesystem_reclaim_index::{
    self as index, MAGIC, MAX_DEBT_BASE_PAGES, MAX_PAGE_ENTRIES, ROUTED_MAGIC, debt_batch_key, debt_index, page_key,
};
use super::{
    DeviceIoClass, ObjectKey, PendingPayload, PoolRuntime, PoolRuntimeError, ROOT_DATASET_ID, Result,
    filesystem_reclaim_index_key,
};
use std::{collections::{BTreeMap, BTreeSet}, sync::Arc};
use tidefs_types_reclaim_queue_core::{ObjectKey as RowKey, ReclaimQueueEntry as Row};

const WIDTH: usize = Row::ENCODED_SIZE;

/// Logical base-page work only. This does not price envelope, batch, or
/// index reads, member framing, or placement receipts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReclaimFoldPageCredit {
    pub reads: usize,
    pub payload_bytes: usize,
}

#[derive(Debug)]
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
    pub fn prepare_reclaim_fold(&self, generation: u64, predecessor: [u8; 32], credit: &mut ReclaimFoldPageCredit) -> Result<Option<PreparedReclaimFold>> {
        let birth = self.frozen_debt_birth.unwrap_or(generation);
        let Some(envelope) = self.verified_reclaim_predecessor(generation, predecessor)? else { return Ok(None); };
        let debt = debt_index(&envelope)?;
        let Some((count, frozen)) = debt.frozen else { return Ok(None); };
        let bytes = self.read_fold_batch(count, frozen)?;
        let mut touched = BTreeMap::<u8, BTreeMap<RowKey, Row>>::new();
        for row in decode_rows(&bytes) {
            touched.entry(row?.object_key.0[0]).or_default();
        }
        let (_, base) = self.filesystem_reclaim_base(ROOT_DATASET_ID, *debt.base)?;
        let refs = index::base_pages(&base)?;
        let routed = base.starts_with(ROUTED_MAGIC);
        let mut cost = ReclaimFoldPageCredit { reads: 0, payload_bytes: 0 };
        for page in &refs {
            if page.prefix.is_none_or(|prefix| touched.contains_key(&prefix)) {
                cost.reads += 1;
                cost.payload_bytes += page.count * WIDTH;
            }
        }
        if cost.reads > credit.reads || cost.payload_bytes > credit.payload_bytes { return Ok(None); }
        credit.reads -= cost.reads;
        credit.payload_bytes -= cost.payload_bytes;
        let mut inherited = BTreeMap::<u8, Vec<(usize, [u8; 32])>>::new();
        let mut known = BTreeSet::new();
        let mut last = None;
        for index::BasePage { prefix, count, digest } in refs {
            if !known.insert(*digest) { return Err(corrupt("duplicate reclaim fold page")); }
            if let Some(p) = prefix.filter(|prefix| !touched.contains_key(prefix)) {
                inherited.entry(p).or_default().push((count, *digest));
                continue;
            }
            let page = self.read_fold_object(page_key(ROOT_DATASET_ID, digest), count, digest)?;
            let prefix = prefix.unwrap_or(page[0]);
            for row in checked_rows(&page, prefix, &mut last)? {
                if let Some(bucket) = touched.get_mut(&prefix) { bucket.insert(row.object_key, row); }
            }
            if !touched.contains_key(&prefix) { inherited.entry(prefix).or_default().push((count, *digest)); }
        }
        for row in decode_rows(&bytes) {
            let row = row?;
            touched.get_mut(&row.object_key.0[0]).expect("frozen routes collected").insert(row.object_key, row);
        }
        let mut next = if routed { ROUTED_MAGIC } else { MAGIC }.to_vec();
        let mut pages = Vec::new();
        for prefix in 0..=u8::MAX {
            if let Some(bucket) = touched.remove(&prefix) {
                let rows = bucket.into_values().collect::<Vec<_>>();
                for chunk in rows.chunks(MAX_PAGE_ENTRIES) {
                    let page = chunk.iter().flat_map(|row| row.encode()).collect::<Vec<u8>>();
                    let digest = *blake3::hash(&page).as_bytes();
                    write_reference(&mut next, routed.then_some(prefix), chunk.len(), &digest);
                    if !known.contains(&digest) { pages.push((page_key(ROOT_DATASET_ID, &digest), page)); }
                }
            } else if let Some(refs) = inherited.remove(&prefix) {
                for (count, digest) in refs { write_reference(&mut next, routed.then_some(prefix), count, &digest); }
            }
        }
        let width = if routed { 35 } else { 34 };
        if (next.len() - MAGIC.len()) / width > MAX_DEBT_BASE_PAGES { return Ok(None); }
        Ok(Some(PreparedReclaimFold { owner: Arc::clone(&self.pending_payload), birth, base: *debt.base,
            frozen: (count, *frozen), index: next, pages }))
    }

    /// Logical base-page work consumed by the prepare credit does not grant
    /// permission to append. Installation has its own protected member quote.
    pub fn install_reclaim_fold(&mut self, fold: &PreparedReclaimFold) -> Result<bool> {
        // After reopen there is no volatile freeze birth. Scope the new
        // preparation to this owner and the exact still-selected generation.
        if !Arc::ptr_eq(&fold.owner, &self.pending_payload)
            || self.frozen_debt_birth.unwrap_or(self.generation()) != fold.birth
        {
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

    pub(super) fn route_verified_flat_base(&self, flat: &[u8]) -> Result<Vec<u8>> {
        let mut index = ROUTED_MAGIC.to_vec();
        let mut last = None;
        let refs = index::base_pages(flat)?;
        for index::BasePage { prefix, count, digest } in refs {
            if prefix.is_some() { return Err(corrupt("expected flat reclaim base")); }
            let page = self.read_fold_object(page_key(ROOT_DATASET_ID, digest), count, digest)?;
            checked_rows(&page, page[0], &mut last)?;
            write_reference(&mut index, Some(page[0]), count, digest);
        }
        Ok(index)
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

fn checked_rows(page: &[u8], prefix: u8, last: &mut Option<RowKey>) -> Result<Vec<Row>> {
    let mut verified = Vec::with_capacity(page.len() / WIDTH);
    for row in decode_rows(page) {
        let row = row?;
        if row.object_key.0[0] != prefix || last.is_some_and(|key| key >= row.object_key) {
            return Err(corrupt("reclaim fold base is not ordered within its prefixes"));
        }
        *last = Some(row.object_key);
        verified.push(row);
    }
    Ok(verified)
}

fn write_reference(index: &mut Vec<u8>, prefix: Option<u8>, count: usize, digest: &[u8; 32]) {
    index.extend(prefix);
    index.extend_from_slice(&(count as u16).to_le_bytes());
    index.extend_from_slice(digest);
}
