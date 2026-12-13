// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One opt-in auxiliary copy. Stage source frames on the foreground owner,
//! then release it for all destination writes, syncs and full readback.
use crate::{AttachedVolume, Error, BLOCK};
use std::{
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tidefs_background_scheduler::{
    BackgroundScheduler, BackgroundService, ServiceBudget, ServiceError, ServicePriority,
    TickReport,
};
const INTERVAL: Duration = Duration::from_millis(25);
const IDLE_INTERVAL: Duration = Duration::from_millis(250);
use crate::{pool::InstalledPrefix, PackDirectory, PackId, PackTarget, RootStamp, VolumePackPlan};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Weak,
};
#[path = "mirror_retry.rs"]
mod mirror_retry;
use mirror_retry::Repairs;
#[derive(Default, Debug, Clone)]
pub struct PackProgress {
    pub recovered_pack: bool,
    pub recovery_refusal: Option<String>,
    pub verified_frames: u64,
    pub sealed_packs: u64,
    pub remote_verified_bytes: u64,
    pub remote_failures: u64,
    pub remote_retries: u64,
    pub remote_retry_pending: usize,
    pub remote_last_error: Option<String>,
    pub retired_packs: u64,
    /// Logical size of unlinked packs, not freed quota (an open inode can still be charged).
    pub retired_bytes: u64,
    pub refused_retirements: u64,
    /// The follow worker cannot continue retiring packs after it loses custody.
    pub retirement_stopped: bool,
    pub retirement_sync_failures: u64,
    pub retirement_header_failures: u64,
    pub readonly_unlink_refusals: u64,
    pub retirement_sync_last_error: Option<String>,
    pub quota_bypasses: u64,
    pub space_bypasses: u64,
    pub readonly_bypasses: u64,
    pub anonymous_io_failures: u64,
    pub link_sync_failures: u64,
    pub link_readback_failures: u64,
    pub detach_retirement_error: Option<String>,
    pub stale_passes: u64,
    pub installed: bool,
    pub error: Option<String>,
}
pub struct PackWorker {
    started: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    progress: Arc<Mutex<PackProgress>>,
    thread: Option<JoinHandle<()>>,
    follow_custody: Option<(Weak<Mutex<AttachedVolume>>, Arc<PackDirectory>)>,
    pid: u32,
}
impl PackWorker {
    pub fn activate(&self) {
        if self.pid == std::process::id() {
            self.started.store(true, Ordering::Release);
            if let Some(thread) = &self.thread {
                thread.thread().unpark();
            }
        }
    }

    pub fn finish(mut self) -> Result<PackProgress, Error> {
        self.join()?;
        self.progress()
    }
    /// Call only after a successful carrier drain. One-shot copies are output,
    /// not attachment-owned cache files. Their names remain after detach.
    pub fn finish_detached(mut self) -> Result<PackProgress, Error> {
        self.join()?;
        let mut report = self.progress()?;
        if let Some((owner, store)) = self.follow_custody.take() {
            let mut retire = || -> Result<(), Error> {
                if let Some(owner) = owner.upgrade() {
                    let copy = owner
                        .lock()
                        .map_err(|_| Error::WriterFenced)?
                        .take_pack_copy(&store);
                    drop(copy);
                }
                // Visit only candidates already queued after joining and
                // dropping the map. Stop on uncertain unlink or directory sync.
                if report.retirement_stopped {
                    return Err(Error::UnconfirmedPackRetirement);
                }
                for _ in 0..store.pending_retirements()? {
                    report.record_retirement(store.retire_one()?)?;
                }
                Ok(())
            };
            if let Err(error) = retire() {
                report.detach_retirement_error = Some(error.to_string());
            }
        }
        Ok(report)
    }
    fn join(&mut self) -> Result<(), Error> {
        if self.pid != std::process::id() {
            return Err(Error::WriterFenced);
        }
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            h.thread().unpark();
            h.join().map_err(|_| Error::WriterFenced)?;
        }
        Ok(())
    }
    pub fn progress(&self) -> Result<PackProgress, Error> {
        if self.pid != std::process::id() {
            return Err(Error::WriterFenced);
        }
        Ok(self
            .progress
            .lock()
            .map_err(|_| Error::WriterFenced)?
            .clone())
    }
}
impl PackProgress {
    fn record_retirement(&mut self, retired: crate::PackRetirement) -> Result<(), Error> {
        match retired {
            crate::PackRetirement::Unlinked { bytes } => {
                self.retired_packs += 1;
                self.retired_bytes += bytes;
            }
            crate::PackRetirement::Refused => {
                self.refused_retirements += 1;
                self.retirement_stopped = true;
                return Err(Error::UnconfirmedPackRetirement);
            }
            crate::PackRetirement::Missing => {
                self.retirement_stopped = true;
                return Err(Error::UnconfirmedPackRetirement);
            }
            crate::PackRetirement::Idle => (),
        }
        Ok(())
    }
}
impl Drop for PackWorker {
    fn drop(&mut self) {
        if self.pid == std::process::id() {
            self.stop.store(true, Ordering::Release);
            if let Some(h) = self.thread.take() {
                h.thread().unpark();
                let _ = h.join();
            }
        }
    }
}
#[cfg(target_os = "linux")]
fn respect_local_quota() -> rustix::io::Result<()> {
    use rustix::thread::{capabilities, set_capabilities, CapabilitySet};

    let current = capabilities(None)?;
    let mut restricted = current;
    restricted.effective.remove(CapabilitySet::SYS_RESOURCE);
    restricted.permitted.remove(CapabilitySet::SYS_RESOURCE);
    restricted.inheritable.remove(CapabilitySet::SYS_RESOURCE);
    if restricted != current {
        set_capabilities(None, restricted)?;
    }
    Ok(())
}

// Retry staging only after a known failure boundary. The retirement queue
// drains first; the deadline applies to the failed root, not a newer head.
struct StageRetry {
    root: RootStamp,
    not_before: Instant,
    delay: Duration,
}
impl StageRetry {
    const FIRST: Duration = Duration::from_secs(1);
    const MAX: Duration = Duration::from_secs(30);

    fn after_refusal(previous: Option<&Self>, root: RootStamp, now: Instant) -> Self {
        let delay = previous.filter(|p| p.root == root).map_or(Self::FIRST, |p| {
            (p.delay * 2).min(Self::MAX)
        });
        Self { root, not_before: now + delay, delay }
    }

    fn waits(&self, root: RootStamp, now: Instant) -> bool {
        self.root == root && now < self.not_before
    }
}

struct RetirementRetry {
    not_before: Instant,
    delay: Duration,
}
impl RetirementRetry {
    fn after_failure(previous: Option<&Self>, now: Instant) -> Self {
        let delay = previous.map_or(Duration::from_millis(250), |p| {
            (p.delay * 2).min(Duration::from_secs(30))
        });
        Self {
            not_before: now + delay,
            delay,
        }
    }
}

struct CopyService {
    owner: Weak<Mutex<AttachedVolume>>,
    store: Arc<PackDirectory>,
    mirror: Option<Arc<crate::S3Mirror>>,
    repairs: Repairs,
    follow: bool,
    #[cfg(target_os = "linux")]
    recover: Option<PackId>,
    plan: Option<VolumePackPlan>,
    stage_retry: Option<StageRetry>,
    retirement_retry: Option<RetirementRetry>,
    target: PackTarget,
    stop: Arc<AtomicBool>,
    progress: Arc<Mutex<PackProgress>>,
}
// Logical frame transfer allowance, not a bound on TCP/TLS overhead. The
// mirror rereads its local header and object, uploads the file and downloads
// it once. Reserve for the full attempted operation even on early failure.
fn transfer_budget(mirror: bool) -> (u64, u64) {
    if mirror {
        (7, 7)
    } else {
        (3, 2)
    }
}
impl CopyService {
    fn step(&mut self, limit: usize) -> Result<TickReport, Error> {
        let shared = self.owner.upgrade().ok_or(Error::WriterFenced)?;
        let mut r = TickReport::default();
        if limit == 0 {
            r.has_more = true;
            return Ok(r);
        }
        #[cfg(target_os = "linux")]
        if let Some(id) = self.recover.take() {
            let plan = self.plan.take().ok_or(Error::StalePackCopy)?;
            let running = || crate::pack_s3::mirror_running(&self.stop);
            let result = plan.recover_one(id, limit, running).and_then(|checked| {
                let mut owner = shared.lock().map_err(|_| Error::WriterFenced)?;
                running()?;
                owner.install_charge_checked_pack(checked)
            });
            let mut progress = self.progress.lock().map_err(|_| Error::WriterFenced)?;
            match result {
                Ok(()) => {
                    progress.installed = true;
                    progress.recovered_pack = true;
                }
                Err(error) => progress.recovery_refusal = Some(error.to_string()),
            }
            r.items_consumed = limit as u64;
            r.bytes_consumed = (limit as u64 + 1) * BLOCK;
            r.has_more = true;
            return Ok(r);
        }
        if self.follow {
            // Inspect at most one retirement or stage one pack per tick. Do not
            // produce another candidate while the retire queue is making progress.
            if self.retirement_retry.as_ref().is_some_and(|retry| {
                Instant::now() < retry.not_before
            }) {
                return Ok(r);
            }
            let retired = match self.store.retire_one() {
                Err(error @ Error::PackRetirementSync(_)) => {
                    self.retirement_retry = Some(RetirementRetry::after_failure(
                        self.retirement_retry.as_ref(), Instant::now(),
                    ));
                    let mut p = self.progress.lock().map_err(|_| Error::WriterFenced)?;
                    p.retirement_sync_failures = p.retirement_sync_failures.saturating_add(1);
                    p.retirement_sync_last_error = Some(error.to_string());
                    r.items_consumed = 1;
                    r.bytes_consumed = BLOCK;
                    return Ok(r);
                }
                Err(Error::PackRetirementHeader(error))
                    if cfg!(target_os = "linux") && error.raw_os_error() == Some(libc::EIO) =>
                {
                    self.retirement_retry = Some(RetirementRetry::after_failure(
                        self.retirement_retry.as_ref(), Instant::now(),
                    ));
                    let mut p = self.progress.lock().map_err(|_| Error::WriterFenced)?;
                    p.retirement_header_failures = p.retirement_header_failures.saturating_add(1);
                    r.items_consumed = 1;
                    r.bytes_consumed = BLOCK;
                    return Ok(r);
                }
                Err(Error::ReadOnlyPackUnlink(_)) => {
                    self.retirement_retry = Some(RetirementRetry::after_failure(
                        self.retirement_retry.as_ref(), Instant::now(),
                    ));
                    let mut p = self.progress.lock().map_err(|_| Error::WriterFenced)?;
                    p.readonly_unlink_refusals = p.readonly_unlink_refusals.saturating_add(1);
                    r.items_consumed = 1;
                    r.bytes_consumed = BLOCK;
                    return Ok(r);
                }
                result => result?,
            };
            self.retirement_retry = None;
            if retired != crate::PackRetirement::Idle {
                self.progress
                    .lock()
                    .map_err(|_| Error::WriterFenced)?
                    .record_retirement(retired)?;
                r.items_consumed = 1;
                r.bytes_consumed = BLOCK;
                r.has_more = true;
                return Ok(r);
            }
            if self.plan.is_none() {
                let o = shared.lock().map_err(|_| Error::WriterFenced)?;
                if self.stop.load(Ordering::Acquire) {
                    return Err(Error::WriterFenced);
                }
                let current = o.pack_current_root()?;
                if self.stage_retry.as_ref().is_some_and(|retry| {
                    retry.waits(current, Instant::now())
                }) {
                    return Ok(r);
                }
                if o.packed_root() == Some(current) {
                    drop(o);
                    return self.mirror_installed_one(&shared, limit);
                }
                self.repairs.clear();
                self.progress.lock().map_err(|_| Error::WriterFenced)?.remote_retry_pending = 0;
                self.plan = Some(o.plan_pack_copy(self.store.clone())?);
            }
        }
        let plan = self.plan.as_mut().ok_or(Error::StalePackCopy)?;
        let (reuse, batch) = {
            let mut o = shared.lock().map_err(|_| Error::WriterFenced)?;
            if self.stop.load(Ordering::Acquire) {
                return Err(Error::WriterFenced);
            }
            if let Some(retry) = &self.stage_retry {
                // A new root bypasses the old deadline and fails the normal
                // plan cut check below, dropping any stale prefix.
                if retry.waits(o.pack_current_root()?, Instant::now()) {
                    return Ok(r);
                }
            }
            // Mirroring consumes the finished local plan, including any
            // whole packs verified again for this cut.
            let reuse = if self.follow {
                plan.offer_reuse(&o, self.target, limit)?
            } else {
                None
            };
            let batch = if reuse.is_none() {
                let limit = if self.follow { plan.local_stage_limit(&o, self.target, limit) } else { limit };
                plan.stage(&mut o, self.target, limit, None)?
            } else {
                None
            };
            (reuse, batch)
        };
        if let Some(reuse) = reuse {
            let count = reuse.frames() as u64;
            r.items_consumed = count;
            r.bytes_consumed = (count + 1) * BLOCK;
            r.has_more = true;
            if let Ok(receipt) = reuse.verify(&self.store) {
                let o = shared.lock().map_err(|_| Error::WriterFenced)?;
                if self.stop.load(Ordering::Acquire) {
                    return Err(Error::WriterFenced);
                }
                plan.accept(&o, receipt)?;
                r.processed = count;
            }
            // On an unusable copy, the next tick stages the member at
            // this same position. Budget the failed verification alone.
            return Ok(r);
        }
        if let Some(b) = batch {
            let count = b.len() as u64;
            let receipt = match b.seal() {
                Err(error @ (Error::ReadOnlyPackCreate(_) | Error::AnonymousPackIo(_)))
                    if self.follow =>
                {
                    let refused = plan.stamp();
                    self.stage_retry = Some(StageRetry::after_refusal(
                        self.stage_retry.as_ref(), refused, Instant::now(),
                    ));
                    // No new name or receipt exists. Keep the verified prefix
                    // and installed copy. The next attempt checks the cut.
                    let mut p = self.progress.lock().map_err(|_| Error::WriterFenced)?;
                    if matches!(error, Error::AnonymousPackIo(_)) {
                        p.anonymous_io_failures = p.anonymous_io_failures.saturating_add(1);
                    } else {
                        p.readonly_bypasses = p.readonly_bypasses.saturating_add(1);
                    }
                    p.error = Some(error.to_string());
                    r.items_consumed = count;
                    r.bytes_consumed = (3 * count + 2) * BLOCK;
                    return Ok(r);
                }
                Err(error @ (Error::LinkedPackSync(_) | Error::LinkedPackReadback(_)))
                    if cfg!(target_os = "linux") && self.follow
                        && matches!(&error, Error::LinkedPackSync(e) | Error::LinkedPackReadback(e)
                            if e.raw_os_error() == Some(libc::EIO)) =>
                {
                    let refused = plan.stamp();
                    self.stage_retry = Some(StageRetry::after_refusal(
                        self.stage_retry.as_ref(), refused, Instant::now(),
                    ));
                    // The linked inode was queued by its last pin, but never
                    // yielded a receipt. Discard this plan; the next tick
                    // must confirm retirement before staging any more packs.
                    self.plan = None;
                    let mut p = self.progress.lock().map_err(|_| Error::WriterFenced)?;
                    if matches!(&error, Error::LinkedPackSync(_)) {
                        p.link_sync_failures = p.link_sync_failures.saturating_add(1);
                    } else {
                        p.link_readback_failures = p.link_readback_failures.saturating_add(1);
                    }
                    p.error = Some(error.to_string());
                    r.items_consumed = count;
                    r.bytes_consumed = (3 * count + 2) * BLOCK;
                    r.has_more = true;
                    return Ok(r);
                }
                Err(Error::AnonymousPackCapacity(cause)) if self.follow => {
                    let refused = plan.stamp();
                    self.stage_retry = Some(StageRetry::after_refusal(
                        self.stage_retry.as_ref(), refused, Instant::now(),
                    ));
                    // A publication can advance while seal runs outside the
                    // owner lock. Only the failed cut can authorize a
                    // capacity-driven change to the installed placement.
                    let (withdrawn, old, resume, first) = {
                        let mut owner = shared.lock().map_err(|_| Error::WriterFenced)?;
                        let same_root = refused == owner.pack_current_root()?;
                        if include!("pack_capacity_cut.in") {
                            let first = if self.mirror.is_none() {
                                plan.first_prefix(&owner)?
                            } else {
                                None
                            };
                            let withdrawn = plan.withdraw_failed_pack(&mut owner, count as usize)?;
                            let prefix = if withdrawn.is_none() && self.mirror.is_none() {
                                plan.installed_prefix(&owner)?
                            } else {
                                InstalledPrefix::None
                            };
                            let old = if withdrawn.is_none() && matches!(prefix, InstalledPrefix::None)
                                && (self.mirror.is_some() || !plan.refusal_only_adds_rows(&owner, count as usize))
                            {
                                owner.take_stale_pack_after_capacity_refusal(&self.store)?
                            } else {
                                None
                            };
                            (withdrawn, old, matches!(prefix, InstalledPrefix::OnlyInstalled), first)
                        } else {
                            (None, None, false, None)
                        }
                    };
                    // Keep the accepted receipts only if their exact pins
                    // still carry the charge at the cold owner's live cut.
                    let resume = if let Some(copy) = first {
                        let check_running = || crate::pack_s3::mirror_running(&self.stop);
                        let checked = copy.check_charges(check_running)?;
                        let mut owner = shared.lock().map_err(|_| Error::WriterFenced)?;
                        check_running()?;
                        owner.install_charge_checked_pack(checked)?;
                        true
                    } else {
                        resume
                    };
                    // The failed batch kept no inode. Resume only when all
                    // accepted pins are also present in the installed copy.
                    if !resume {
                        self.plan = None;
                    }
                    self.repairs.clear();
                    // Release the owner's reference outside its lock. Only
                    // the last pin can enqueue, and the kernel still owns
                    // allocation accounting after exact retirement.
                    drop((withdrawn, old));
                    let mut p = self.progress.lock().map_err(|_| Error::WriterFenced)?;
                    if cause.raw_os_error() == Some(libc::ENOSPC) {
                        p.space_bypasses = p.space_bypasses.saturating_add(1);
                    } else {
                        p.quota_bypasses = p.quota_bypasses.saturating_add(1);
                    }
                    p.error = Some(Error::AnonymousPackCapacity(cause).to_string());
                    r.items_consumed = count;
                    r.bytes_consumed = (3 * count + 2) * BLOCK;
                    return Ok(r);
                }
                other => other?,
            };
            let mut p = self.progress.lock().map_err(|_| Error::WriterFenced)?;
            p.sealed_packs += 1;
            p.verified_frames += count;
            drop(p);
            let o = shared.lock().map_err(|_| Error::WriterFenced)?;
            if self.stop.load(Ordering::Acquire) {
                return Err(Error::WriterFenced);
            }
            plan.accept(&o, receipt)?;
            r.processed = count;
            r.items_consumed = count;
            let (per, overhead) = transfer_budget(false);
            r.bytes_consumed = (per * count + overhead) * BLOCK;
            r.has_more = true;
        } else {
            let o = shared.lock().map_err(|_| Error::WriterFenced)?;
            if self.stop.load(Ordering::Acquire) {
                return Err(Error::WriterFenced);
            }
            // One-shot copy retains its synchronous mirror report. The live
            // follow worker installs locally first, then mirrors that cut.
            if let Some(mirror) = self.mirror.as_ref().filter(|_| !self.follow) {
                if let Some(receipt) = plan.next_mirror(&o)? {
                    let count = receipt.frames() as u64;
                    if count > limit as u64 {
                        r.has_more = true;
                        return Ok(r);
                    }
                    drop(o);
                    let result = receipt.mirror(&self.store, mirror, &|| {
                        crate::pack_s3::mirror_running(&self.stop)
                    });
                    if self.stop.load(Ordering::Acquire) {
                        return Err(Error::WriterFenced);
                    }
                    let mut p = self.progress.lock().map_err(|_| Error::WriterFenced)?;
                    mirror_retry::observed(&mut p, &result, false);
                    drop(p);
                    let o = shared.lock().map_err(|_| Error::WriterFenced)?;
                    if self.stop.load(Ordering::Acquire) {
                        return Err(Error::WriterFenced);
                    }
                    plan.accept_mirror_attempt(&o, &receipt)?;
                    let (per, overhead) = transfer_budget(true);
                    r.items_consumed = count;
                    r.bytes_consumed = (per * count + overhead) * BLOCK;
                    r.has_more = true;
                    return Ok(r);
                }
            }
            let mut copy = self.plan.take().ok_or(Error::StalePackCopy)?.finish(&o)?;
            copy.set_read_mirror(self.mirror.as_ref().filter(|m| m.read_fallback).cloned());
            let follow_mirror = (self.follow && self.mirror.is_some())
                .then(|| (copy.mirror_cut(), copy.first_pack_start()));
            // The candidate keeps the pack pins. Metadata checks need not
            // hold the shared owner across I/O to the auxiliary tier.
            drop(o);
            let check_running = || crate::pack_s3::mirror_running(&self.stop);
            let checked = copy.check_charges(check_running)?;
            let mut o = shared.lock().map_err(|_| Error::WriterFenced)?;
            check_running()?;
            o.install_charge_checked_pack(checked)?;
            if let Some((cut, first)) = follow_mirror {
                self.repairs.bind(cut, first);
            }
            self.stage_retry = None;
            let mut p = self.progress.lock().map_err(|_| Error::WriterFenced)?;
            p.installed = true;
            p.remote_retry_pending = 0;
            p.error = None;
            if !self.follow {
                self.stop.store(true, Ordering::Release);
            }
            // Give pending mirror retries an active tick after installation.
            r.has_more = self.follow;
        }
        Ok(r)
    }
}
impl BackgroundService for CopyService {
    fn name(&self) -> &'static str {
        "canonical-volume-pack-copy"
    }
    fn priority(&self) -> ServicePriority {
        ServicePriority::BestEffort
    }
    fn has_work(&self) -> bool {
        !self.stop.load(Ordering::Acquire)
    }
    fn tick(&mut self, b: &ServiceBudget) -> Result<TickReport, ServiceError> {
        let mut n = self.target.frames() as u64;
        if b.max_bytes != 0 {
            let (per, overhead) = transfer_budget(self.mirror.is_some());
            n = n.min((b.max_bytes / BLOCK).saturating_sub(overhead) / per)
        }
        if b.max_items != 0 {
            n = n.min(b.max_items)
        }
        let tick = self.step(n as usize);
        if self.follow && matches!(tick, Err(Error::StalePackCopy)) {
            self.plan = None;
            self.repairs.clear();
            if let Ok(mut p) = self.progress.lock() {
                p.stale_passes += 1;
                p.remote_retry_pending = 0;
            }
            return Ok(TickReport {
                has_more: true,
                ..Default::default()
            });
        }
        // An owner-requested shutdown is not a storage failure.
        if self.stop.load(Ordering::Acquire) && matches!(tick, Err(Error::WriterFenced)) {
            return Ok(TickReport::default());
        }
        tick.map_err(|e| {
            if let Ok(mut p) = self.progress.lock() {
                p.error = Some(e.to_string())
            }
            self.stop.store(true, Ordering::Release);
            ServiceError::Internal {
                service: self.name(),
                message: "auxiliary pack copy not installed",
            }
        })
    }
}
impl PackWorker {
    /// One worker on the serialized volume already serving the export. It
    /// owns no member descriptor, root publisher or member allocation budget.
    pub fn start(
        owner: &Arc<Mutex<AttachedVolume>>,
        store: Arc<PackDirectory>,
        target: PackTarget,
        follow: bool,
    ) -> Result<Self, Error> {
        Self::start_mirrored(owner, store, target, follow, None)
    }
    pub fn start_mirrored(
        owner: &Arc<Mutex<AttachedVolume>>,
        store: Arc<PackDirectory>,
        target: PackTarget,
        follow: bool,
        mirror: Option<Arc<crate::S3Mirror>>,
    ) -> Result<Self, Error> {
        let worker = Self::prepare_mirrored(owner, store, target, follow, mirror)?;
        worker.activate();
        Ok(worker)
    }

    /// Check the cut and spawn the worker, but do not touch the tier until
    /// the launcher confirms that its carrier is serving.
    pub fn prepare_mirrored(
        owner: &Arc<Mutex<AttachedVolume>>,
        store: Arc<PackDirectory>,
        target: PackTarget,
        follow: bool,
        mirror: Option<Arc<crate::S3Mirror>>,
    ) -> Result<Self, Error> {
        Self::prepare(owner, store, target, follow, mirror, None)
    }

    pub fn prepare(
        owner: &Arc<Mutex<AttachedVolume>>,
        store: Arc<PackDirectory>,
        target: PackTarget,
        follow: bool,
        mirror: Option<Arc<crate::S3Mirror>>,
        recover: Option<PackId>,
    ) -> Result<Self, Error> {
        if recover.is_some() && (!cfg!(target_os = "linux") || !follow || mirror.is_some()) {
            return Err(Error::InvalidPack);
        }
        let (per, overhead) = transfer_budget(mirror.is_some());
        let plan = owner
            .lock()
            .map_err(|_| Error::WriterFenced)?
            .plan_pack_copy(store.clone())?;
        let stop = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(PackProgress::default()));
        let follow_custody = follow.then(|| (Arc::downgrade(owner), store.clone()));
        let svc = CopyService {
            owner: Arc::downgrade(owner),
            plan: Some(plan),
            stage_retry: None,
            retirement_retry: None,
            store,
            mirror,
            repairs: Repairs::default(),
            follow,
            #[cfg(target_os = "linux")]
            recover,
            target,
            stop: stop.clone(),
            progress: progress.clone(),
        };
        let end = stop.clone();
        let started = Arc::new(AtomicBool::new(false));
        let ready = started.clone();
        let frames = target.frames() as u64;
        let h = thread::Builder::new()
            .name("tidefs-pack-copy".into())
            .spawn(move || {
                while !ready.load(Ordering::Acquire) {
                    if end.load(Ordering::Acquire) {
                        return;
                    }
                    thread::park();
                }
                // Change only this thread, before it creates any pack files.
                // Direct writes to the member and the carrier keep their
                // credentials. A failed restriction disables optional copying.
                #[cfg(target_os = "linux")]
                if let Err(e) = respect_local_quota() {
                    if let Ok(mut p) = svc.progress.lock() {
                        p.error = Some(format!("auxiliary quota credential setup: {e}"));
                    }
                    return;
                }
                let mut scheduler = BackgroundScheduler::new(ServiceBudget {
                    max_items: frames,
                    max_bytes: (per * frames + overhead) * BLOCK,
                    max_ms: 0,
                });
                scheduler.register(Box::new(svc));
                while !end.load(Ordering::Acquire) {
                    let cycle = scheduler.run_cycle();
                    if !end.load(Ordering::Acquire) {
                        // Only a successful idle tick slows polling. Pending
                        // retries, retirements and copies keep their pacing.
                        let interval = match cycle.per_service.first().map(|(_, tick)| tick.has_more) {
                            Some(false) => IDLE_INTERVAL,
                            _ => INTERVAL,
                        };
                        thread::park_timeout(interval);
                    }
                }
            })?;
        Ok(PackWorker {
            started,
            stop,
            progress,
            thread: Some(h),
            follow_custody,
            pid: std::process::id(),
        })
    }
}
