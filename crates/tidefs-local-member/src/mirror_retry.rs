// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One initial cursor and failed pack starts on an installed auxiliary map.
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
#[derive(Default)]
pub(super) struct Repairs {
    cut: Option<PackMirrorCut>,
    initial: Option<u64>,
    pending: BTreeSet<u64>,
    after: Option<u64>,
    not_before: Option<Instant>,
    delay: Duration,
}
impl Repairs {
    pub(super) fn bind(&mut self, cut: PackMirrorCut, first: Option<u64>) {
        *self = Self { cut: first.map(|_| cut), initial: first, delay: FIRST, ..Self::default() };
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
        let initial = self.repairs.initial.is_some();
        let first = self.repairs.initial.or_else(|| self.repairs.next());
        let (Some(first), Some(cut)) = (first, self.repairs.cut.clone()) else {
            return Ok(r);
        };
        let (receipt, next) = {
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
            let next = if initial { copy.next_pack_start(first, receipt.frames()) } else { None };
            (receipt, next)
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
        if initial {
            match decision {
                RetryNext::Discard => self.repairs.clear(),
                RetryNext::Rotate | RetryNext::Consume => {
                    self.repairs.initial = next;
                    if failed {
                        self.repairs.pending.insert(first);
                    }
                    if next.is_none() && !self.repairs.pending.is_empty() {
                        self.repairs.not_before = Some(Instant::now() + FIRST);
                    }
                }
            }
        } else {
            self.repairs.after = Some(first);
            match decision {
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
        }
        p.remote_retry_pending = self.repairs.len();
        r.items_consumed = count;
        let (per, overhead) = transfer_budget(true);
        r.bytes_consumed = (per * count + overhead) * BLOCK;
        r.has_more = self.repairs.initial.is_some() || p.remote_retry_pending != 0;
        Ok(r)
    }
}
