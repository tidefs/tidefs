// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Only the failed receipts of one local pack map; no remote object listing,
//! new sealing, persisted retry authority, or references to a foreground FD.
use super::*;
use crate::PackReceipt;
use std::collections::VecDeque;
const FIRST: Duration = Duration::from_millis(250);
const MAX: Duration = Duration::from_secs(30);
// PackTarget also caps the frame count in each retained receipt.
const MAX_QUEUED_RETRIES: usize = 8;
#[derive(Default)]
pub(super) struct Repairs {
    queue: VecDeque<PackReceipt>,
    not_before: Option<Instant>,
    delay: Duration,
}
impl Repairs {
    pub(super) fn has_room(&self) -> bool {
        self.queue.len() < MAX_QUEUED_RETRIES
    }
    pub(super) fn enqueue(&mut self, receipt: PackReceipt) {
        debug_assert!(self.has_room());
        if self.queue.is_empty() {
            self.delay = FIRST;
            self.not_before = Some(Instant::now() + FIRST)
        }
        self.queue.push_back(receipt)
    }
    pub(super) fn clear(&mut self) {
        *self = Self::default()
    }
}
pub(super) fn observed(p: &mut PackProgress, result: &Result<u64, Error>, retry: bool) {
    if retry {
        p.remote_retries = p.remote_retries.saturating_add(1);
    }
    match result {
        Ok(n) => {
            p.remote_verified_bytes = p.remote_verified_bytes.saturating_add(*n);
        }
        Err(e) => {
            p.remote_failures = p.remote_failures.saturating_add(1);
            p.remote_last_error = Some(e.to_string())
        }
    }
}
enum RetryNext {
    Discard,
    Rotate,
    Consume,
}
impl CopyService {
    pub(super) fn retry_one(
        &mut self,
        shared: &Mutex<AttachedVolume>,
        limit: usize,
    ) -> Result<TickReport, Error> {
        let mut r = TickReport::default();
        let Some(receipt) = self.repairs.queue.front() else {
            return Ok(r);
        };
        let count = receipt.frames();
        {
            let o = shared.lock().map_err(|_| Error::WriterFenced)?;
            let current = receipt.installed_on(&o)?;
            if !current {
                self.repairs.clear();
                return Ok(r);
            }
            let due = self.repairs.not_before.is_none_or(|t| Instant::now() >= t);
            let stopped = self.stop.load(Ordering::Acquire);
            if !include!("mirror_retry.in") {
                r.has_more = !stopped;
                return Ok(r);
            }
        }
        // Retry exactly the initially verified object from its pinned source. A
        // later publication cannot revoke an already-issued conditional PUT.
        let receipt = self.repairs.queue.pop_front().ok_or(Error::StalePackCopy)?;
        let result = receipt.mirror(&self.store, self.mirror.as_ref().ok_or(Error::InvalidPack)?);
        let o = shared.lock().map_err(|_| Error::WriterFenced)?;
        let mut p = self.progress.lock().map_err(|_| Error::WriterFenced)?;
        observed(&mut p, &result, true);
        let stopped = self.stop.load(Ordering::Acquire);
        let current = receipt.installed_on(&o)?;
        let failed = result.is_err();
        match include!("mirror_settle.in") {
            RetryNext::Discard => self.repairs.clear(),
            RetryNext::Rotate => {
                self.repairs.queue.push_back(receipt);
                self.repairs.delay = (self.repairs.delay * 2).min(MAX);
                self.repairs.not_before = Some(Instant::now() + self.repairs.delay)
            }
            RetryNext::Consume => {
                self.repairs.delay = FIRST;
                self.repairs.not_before = None;
            }
        }
        r.items_consumed = count as u64;
        let (per, overhead) = transfer_budget(true);
        r.bytes_consumed = (per * count as u64 + overhead) * BLOCK;
        r.has_more = !self.repairs.queue.is_empty();
        Ok(r)
    }
}
