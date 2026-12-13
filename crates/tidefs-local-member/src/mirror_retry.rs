// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One scan cursor and a bounded index of failures on an installed map.
//! No durable authority, remote listing or retained pins between attempts.
use super::*;
use crate::pool::PackMirrorCut;
use std::{
    collections::BTreeSet,
    ops::Bound::{Excluded, Unbounded},
    sync::TryLockError,
};
const FIRST: Duration = Duration::from_millis(250);
const MAX: Duration = Duration::from_secs(30);
const MAX_PENDING: usize = include!("mirror_pending_limit.in");

#[derive(Clone, Copy)]
struct Scan {
    next: u64,
    retry: bool,
}

#[derive(Default)]
pub(super) struct Repairs {
    cut: Option<PackMirrorCut>,
    scan: Option<Scan>,
    pending: BTreeSet<u64>,
    overflow: bool,
    after: Option<u64>,
    not_before: Option<Instant>,
    delay: Duration,
}
impl Repairs {
    pub(super) fn bind(&mut self, cut: PackMirrorCut, first: Option<u64>) {
        *self = Self {
            cut: first.map(|_| cut),
            scan: first.map(|next| Scan { next, retry: false }),
            delay: FIRST,
            ..Self::default()
        };
    }
    fn len(&self) -> usize {
        self.pending.len()
    }
    fn next(&self) -> Option<u64> {
        self.after.and_then(|after| self.pending.range((Excluded(after), Unbounded)).next())
            .or_else(|| self.pending.first()).copied()
    }
    pub(super) fn clear(&mut self) {
        *self = Self::default()
    }

    fn advance_scan(&mut self, scan: Scan, failed: bool, next: Option<u64>, head: u64, now: Instant) {
        if failed && !self.overflow {
            if self.pending.len() < MAX_PENDING {
                self.pending.insert(scan.next);
            } else {
                // Once the index is incomplete, a full pass is the only
                // work record. Never silently forget a failed pack.
                self.pending.clear();
                self.overflow = true;
            }
        }
        self.scan = next.map(|next| Scan { next, ..scan });
        if self.scan.is_some() {
            return;
        }
        if self.overflow {
            self.overflow = false;
            self.scan = Some(Scan { next: head, retry: true });
            self.not_before = Some(now + self.delay);
            self.delay = (self.delay * 2).min(MAX);
        } else {
            self.delay = FIRST;
            self.not_before = (!self.pending.is_empty()).then_some(now + FIRST);
        }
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
    pub(super) fn mirror_installed_one(
        &mut self,
        shared: &Mutex<AttachedVolume>,
        limit: usize,
    ) -> Result<TickReport, Error> {
        let mut r = TickReport::default();
        let scan = self.repairs.scan;
        let initial = scan.is_some_and(|s| !s.retry);
        let first = scan.map(|s| s.next).or_else(|| self.repairs.next());
        let (Some(first), Some(cut)) = (first, self.repairs.cut.clone()) else {
            return Ok(r);
        };
        let (receipt, next, head) = {
            let o = shared.lock().map_err(|_| Error::WriterFenced)?;
            let copy = cut.installed(&o)?;
            let current = copy.is_some();
            let count = match copy {
                Some(copy) => copy.retry_width(first)?,
                None => 0,
            };
            let due = initial || self.repairs.not_before.is_none_or(|t| Instant::now() >= t);
            let stopped = self.stop.load(Ordering::Acquire);
            if !include!("mirror_retry.in") {
                if !current {
                    self.repairs.clear();
                    self.progress.lock().map_err(|_| Error::WriterFenced)?.remote_retry_pending = 0;
                }
                r.has_more = current && !stopped;
                return Ok(r);
            }
            let copy = copy.ok_or(Error::StalePackCopy)?;
            let receipt = copy.retry_receipt(first)?;
            let next = scan.and_then(|_| copy.next_pack_start(first, receipt.frames()));
            let head = copy.first_pack_start().ok_or(Error::InvalidPack)?;
            (receipt, next, head)
        };
        // A conditional PUT may already have reached the service. Abandon
        // only our child and receipt; never undo remote state. Do not wait on
        // foreground publication while polling the pipe. Exact checks still
        // run under the owner at admission and completion.
        let check = || {
            crate::pack_s3::mirror_running(&self.stop)?;
            match shared.try_lock() {
                Ok(o) if cut.installed(&o)?.is_none() => Err(Error::StalePackCopy),
                Err(TryLockError::Poisoned(_)) => Err(Error::WriterFenced),
                _ => Ok(()),
            }
        };
        let count = receipt.frames() as u64;
        let result = receipt.mirror(
            &self.store, self.mirror.as_ref().ok_or(Error::InvalidPack)?, &check,
        );
        if self.stop.load(Ordering::Acquire) {
            return Err(Error::WriterFenced);
        }
        let o = shared.lock().map_err(|_| Error::WriterFenced)?;
        let mut p = self.progress.lock().map_err(|_| Error::WriterFenced)?;
        let stopped = self.stop.load(Ordering::Acquire);
        let current = cut.installed(&o)?.is_some();
        if current && !stopped {
            observed(&mut p, &result, !initial);
        } else if !initial && !stopped {
            p.remote_retries = p.remote_retries.saturating_add(1);
        }
        let failed = result.is_err();
        let decision = include!("mirror_settle.in");
        match (decision, scan) {
            (RetryNext::Discard, _) => self.repairs.clear(),
            (_, Some(scan)) => {
                if scan.retry && first == head {
                    p.remote_retry_scans = p.remote_retry_scans.saturating_add(1);
                }
                self.repairs.not_before = None; // one delay before a scan, not per pack
                self.repairs.advance_scan(scan, failed, next, head, Instant::now());
            }
            (RetryNext::Rotate, None) => {
                self.repairs.after = Some(first);
                self.repairs.delay = (self.repairs.delay * 2).min(MAX);
                self.repairs.not_before = Some(Instant::now() + self.repairs.delay);
            }
            (RetryNext::Consume, None) => {
                self.repairs.after = Some(first);
                self.repairs.pending.remove(&first);
                self.repairs.delay = FIRST;
                self.repairs.not_before = None;
            }
        }
        p.remote_retry_pending = self.repairs.len();
        p.remote_retry_peak = p.remote_retry_peak.max(p.remote_retry_pending);
        r.items_consumed = count;
        let (per, overhead) = transfer_budget(true);
        r.bytes_consumed = (per * count + overhead) * BLOCK;
        r.has_more = self.repairs.scan.is_some() || p.remote_retry_pending != 0;
        Ok(r)
    }
}
