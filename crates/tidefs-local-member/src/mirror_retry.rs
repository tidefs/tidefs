// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Only failed pack starts on one installed auxiliary map. No durable
//! authority, remote listing or retained pack pins between attempts.
use super::*;
use crate::pool::PackMirrorCut;
use std::{collections::BTreeSet, ops::Bound::{Excluded, Unbounded}};
const FIRST: Duration = Duration::from_millis(250);
const MAX: Duration = Duration::from_secs(30);
#[derive(Default)]
pub(super) struct Repairs {
    cut: Option<PackMirrorCut>,
    pending: BTreeSet<u64>,
    after: Option<u64>,
    not_before: Option<Instant>,
    delay: Duration,
}
impl Repairs {
    pub(super) fn remember(&mut self, first: u64) {
        self.pending.insert(first);
    }
    pub(super) fn bind(&mut self, cut: PackMirrorCut) {
        if !self.pending.is_empty() {
            self.cut = Some(cut);
            self.delay = FIRST;
            self.not_before = Some(Instant::now() + FIRST);
        }
    }
    pub(super) fn len(&self) -> usize {
        self.pending.len()
    }
    fn next(&self) -> Option<u64> {
        self.after.and_then(|after| self.pending.range((Excluded(after), Unbounded)).next())
            .or_else(|| self.pending.first()).copied()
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
        let (Some(first), Some(cut)) = (self.repairs.next(), self.repairs.cut.clone()) else {
            return Ok(r);
        };
        let receipt = {
            let o = shared.lock().map_err(|_| Error::WriterFenced)?;
            let copy = cut.installed(&o)?;
            let current = copy.is_some();
            let count = match copy {
                Some(copy) => copy.retry_width(first)?,
                None => 0,
            };
            let due = self.repairs.not_before.is_none_or(|t| Instant::now() >= t);
            let stopped = self.stop.load(Ordering::Acquire);
            if !include!("mirror_retry.in") {
                if !current {
                    self.repairs.clear();
                    self.progress.lock().map_err(|_| Error::WriterFenced)?.remote_retry_pending = 0;
                }
                r.has_more = current && !stopped;
                return Ok(r);
            }
            copy.ok_or(Error::StalePackCopy)?.retry_receipt(first)?
        };
        // Only this attempt owns pins. A later publication cannot revoke an
        // already-issued conditional PUT but prevents any more for its old cut.
        let count = receipt.frames() as u64;
        let result = receipt.mirror(
            &self.store, self.mirror.as_ref().ok_or(Error::InvalidPack)?, &self.stop,
        );
        if self.stop.load(Ordering::Acquire) {
            return Err(Error::WriterFenced);
        }
        let o = shared.lock().map_err(|_| Error::WriterFenced)?;
        let mut p = self.progress.lock().map_err(|_| Error::WriterFenced)?;
        observed(&mut p, &result, true);
        let stopped = self.stop.load(Ordering::Acquire);
        let current = cut.installed(&o)?.is_some();
        let failed = result.is_err();
        self.repairs.after = Some(first);
        match include!("mirror_settle.in") {
            RetryNext::Discard => self.repairs.clear(),
            RetryNext::Rotate => {
                self.repairs.delay = (self.repairs.delay * 2).min(MAX);
                self.repairs.not_before = Some(Instant::now() + self.repairs.delay)
            }
            RetryNext::Consume => {
                self.repairs.pending.remove(&first);
                self.repairs.delay = FIRST;
                self.repairs.not_before = None;
            }
        }
        p.remote_retry_pending = self.repairs.len();
        r.items_consumed = count;
        let (per, overhead) = transfer_budget(true);
        r.bytes_consumed = (per * count + overhead) * BLOCK;
        r.has_more = p.remote_retry_pending != 0;
        Ok(r)
    }
}
