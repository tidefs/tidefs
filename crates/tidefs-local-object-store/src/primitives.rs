// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Budgeted CPU work for admitted host jobs. Borrowed jobs finish before
//! the call returns; Linux owned jobs return through the source continuation.
//! Executors, node debits and retirement share one Pool bank. A bounded
//! idle gang can bridge a recurring batch. See PrimitiveBurst.v.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::worker_budget::{WorkerBudget, WorkerPermit};

#[cfg(target_os = "linux")]
pub(crate) mod owned;

#[derive(Debug, Default)]
pub(crate) struct Pools {
    warm: WarmBank,
    verify: Lane,
    checksum: Lane,
    encode: Lane,
    decode: Lane,
    pub(crate) encrypt: Lane,
    pub(crate) decrypt: Lane,
    #[cfg(any(feature = "distributed-repair", test))]
    pub(crate) generate: Lane,
    #[cfg(any(feature = "distributed-repair", test))]
    pub(crate) reconstruct: Lane,
}

#[derive(Debug, Default)]
pub(crate) struct Lane(Mutex<Demand>, Arc<std::sync::atomic::AtomicU64>);

#[derive(Debug, Default)]
struct Demand {
    active: usize,
    idle: Vec<Executor>,
    // Last useful work and dispatch cost. A cold, single serial job
    // measures its own cost rather than paying to start a thread.
    work: Duration,
    handoff: Duration,
}

#[derive(Default)]
struct Executor {
    pool: Option<rayon::ThreadPool>,
    threads: Vec<JoinHandle<()>>,
    _permit: Option<WorkerPermit>,
    started: Option<Instant>,
}

impl std::fmt::Debug for Executor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Executor").field("width", &self.threads.len()).finish()
    }
}

impl Executor {
    fn start(budget: &WorkerBudget, name: &'static str, width: usize) -> Option<Self> {
        // Even a partially built pool keeps the whole debit until join.
        Self::start_paid(name, width, budget.reserve_optional_workers(width).ok()?)
    }

    fn start_paid(name: &'static str, width: usize, permit: WorkerPermit) -> Option<Self> {
        let mut executor = Self {
            pool: None, threads: Vec::with_capacity(width),
            _permit: Some(permit), started: Some(Instant::now()),
        };
        executor.pool = Some(rayon::ThreadPoolBuilder::new()
            .num_threads(width)
            .spawn_handler(|worker| {
                let thread = thread::Builder::new()
                    .name(format!("tidefs-{name}-{}", worker.index()))
                    .spawn(move || worker.run())?;
                executor.threads.push(thread);
                Ok(())
            })
            .build().ok()?);
        Some(executor)
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        // Includes partial builds. A result, panic or stop is not a join.
        drop(self.pool.take());
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        // Only now can the permits drop.
    }
}

// Do not keep a bank of parked seats for each class. One paid idle
// executor is enough to reuse a useful gang across serial batch boundaries.
const REPEAT_GAP: Duration = Duration::from_millis(12);
const IDLE_GRACE: Duration = Duration::from_millis(4);
const MAX_WARM_AGE: Duration = Duration::from_millis(40);
const MIN_BATCH_WORK: Duration = Duration::from_micros(50);
const QUIET_AGAIN: Duration = Duration::from_millis(2);

#[derive(Debug, Default)]
struct WarmBank {
    inner: Arc<WarmInner>,
    deferrals: std::sync::atomic::AtomicU64,
    batch_uses: [std::sync::atomic::AtomicU64; 2],
}

#[derive(Debug, Default)]
struct WarmInner {
    state: Mutex<WarmState>,
    changed: Condvar,
    #[cfg(target_os = "linux")]
    results: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(target_os = "linux")]
    retained: Arc<std::sync::atomic::AtomicUsize>,
}

#[derive(Debug, Default)]
struct WarmState {
    idle: Option<IdleGang>,
    last_done: Option<Instant>,
    pressure: u64,
    wake_by: Option<Instant>,
    quiet_after: Option<Instant>,
    reaping: bool,
    #[cfg(target_os = "linux")]
    returning: usize,
    closed: bool,
    #[cfg(target_os = "linux")]
    /// Use one ordinary executor queue. Prepaid media returns have a
    /// separate ingress list only so the same controller can alternate.
    owned: std::collections::VecDeque<owned::Dispatch>,
    #[cfg(target_os = "linux")]
    prepaid: std::collections::VecDeque<owned::Dispatch>,
}

#[cfg(target_os = "linux")]
impl WarmState {
    fn jobs_waiting(&self) -> bool { !self.owned.is_empty() || !self.prepaid.is_empty() }

    fn queue(&mut self, returned: bool) -> &mut std::collections::VecDeque<owned::Dispatch> {
        if returned { &mut self.prepaid } else { &mut self.owned }
    }
}

#[derive(Debug)]
struct IdleGang {
    executor: Executor,
    expires: Instant,
}

#[cfg(target_os = "linux")]
struct OwnedGang {
    executor: Executor,
    running: Vec<owned::Running>,
    pressure: u64,
    used: bool,
    warm_until: Option<Instant>,
}

#[cfg(target_os = "linux")]
impl OwnedGang {
    fn new(executor: Executor, pressure: u64, reused: bool) -> Self {
        Self { executor, running: Vec::new(), pressure, used: reused, warm_until: None }
    }

    fn can_lend(&self, state: &WarmState, now: Instant) -> bool {
        !state.closed && self.pressure == state.pressure
            && self.executor.started.is_some_and(|born| now < born + MAX_WARM_AGE)
    }

    /// Do not turn a single short job into custody of an otherwise idle
    /// borrowed gang. Count only waiting work that can use its seats now.
    fn can_fill<'a>(gangs: &[Self], width: usize, first: &'a owned::Dispatch,
        queue: impl Iterator<Item = &'a owned::Dispatch>) -> bool {
        let mut active = [0; 4];
        let kind = |name| match name { "verify" => 0, "decode" => 1, "encode" => 2, _ => 3 };
        for job in gangs.iter().flat_map(|gang| &gang.running) {
            active[kind(job.name)] += job.seats;
        }
        let mut ready = 0;
        for job in std::iter::once(first).chain(queue) {
            let count = &mut active[kind(job.name)];
            if job.waiting() && !job.abandoned() && job.can_run(*count) {
                if ready == 0 && job.width(*count) >= width { return true; }
                *count += 1;
                ready += 1;
                if ready == width { return true; }
            }
        }
        false
    }

    fn occupied(&self) -> usize { self.running.iter().map(|job| job.seats).sum() }

    fn seats_for(&self, work: &owned::Dispatch, active: usize) -> usize {
        work.seats_in(self.executor.threads.len(), self.occupied(), active)
    }

    fn start(&mut self, work: owned::Dispatch, inner: &Arc<WarmInner>, active: usize) {
        let seats = self.seats_for(&work, active);
        assert!(seats != 0, "start requires a runnable seat");
        self.running.push(work.start(&self.executor, inner, seats));
    }

    fn collect(&mut self, state: &mut WarmState) -> bool {
        let pressure = self.pressure;
        let born = self.executor.started;
        let used = &mut self.used;
        let warm_until = &mut self.warm_until;
        let mut returned = false;
        self.running.retain(|job| {
            let Some((start, end)) = job.take_finished() else { return true; };
            returned = true;
            if pressure == state.pressure && end.saturating_duration_since(start) >= MIN_BATCH_WORK {
                let previous = state.last_done;
                state.last_done = Some(previous.map_or(end, |old| old.max(end)));
                if let Some(expires) = born.and_then(|born| reuse_expiry(born, start, end, previous, *used)) {
                    *warm_until = Some((*warm_until).map_or(expires, |old| old.max(expires)));
                }
            }
            *used = true;
            false
        });
        returned
    }
}

fn reuse_expiry(born: Instant, entry: Instant, finished: Instant,
                previous: Option<Instant>, reused: bool) -> Option<Instant> {
    let recurring = reused || previous.is_some_and(|old| entry.saturating_duration_since(old) <= REPEAT_GAP);
    let hard = born + MAX_WARM_AGE;
    (recurring && finished.saturating_duration_since(entry) >= MIN_BATCH_WORK && finished < hard)
        .then(|| hard.min(finished + IDLE_GRACE))
}

impl WarmBank {
    fn allow(&self, busy: bool, now: Instant) -> bool {
        let mut state = self.inner.state.lock().unwrap();
        if busy {
            self.pause(&mut state, now);
        }
        let allowed = !busy && state.quiet_after.is_none_or(|after| now >= after);
        if !allowed { self.deferrals.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
        allowed
    }

    fn pause(&self, state: &mut WarmState, now: Instant) {
        let resume = now + QUIET_AGAIN;
        state.quiet_after = Some(state.quiet_after.map_or(resume, |prior| prior.max(resume)));
        state.pressure = state.pressure.wrapping_add(1);
        state.last_done = None;
        if let Some(idle) = state.idle.as_mut() {
            idle.expires = now;
            state.wake_by = Some(now);
            self.inner.changed.notify_one();
        }
    }

    #[cfg(target_os = "linux")]
    fn port_refused(&self) {
        if let Ok(mut state) = self.inner.state.try_lock() {
            self.pause(&mut state, Instant::now());
        }
    }

    fn record_batch(&self, warm: bool) {
        self.batch_uses[if warm { 1 } else { 0 }].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn take(&self, width: usize) -> (Option<Executor>, u64) {
        let (idle, pressure) = {
            let mut state = self.inner.state.lock().unwrap();
            // An incompatible gang can still be useful to another caller;
            // actual pressure can ask it to retire rather than queue work.
            let idle = if state.idle.as_ref().is_some_and(|idle| {
                idle.expires <= Instant::now() || idle.executor.threads.len() == width
            }) { state.idle.take() } else { None };
            (idle, state.pressure)
        };
        let reuse = idle.filter(|idle| idle.expires > Instant::now())
            .map(|idle| idle.executor);
        (reuse, pressure)
    }

    fn complete(&self, executor: Executor, pressure: u64, entry: Instant,
                reused: bool, busy: bool) {
        let mut state = self.inner.state.lock().unwrap();
        let finished = Instant::now();
        if state.closed || state.pressure != pressure || busy || state.quiet_after.is_some_and(|after| finished < after) {
            return;
        }
        if finished.saturating_duration_since(entry) < MIN_BATCH_WORK { return; }
        let previous = state.last_done.replace(finished);
        if state.idle.is_some() { return; }
        let Some(expires) = executor.started.and_then(|born| {
            reuse_expiry(born, entry, finished, previous, reused)
        }) else { return; };
        if !self.start_reaper(&mut state) { return; }
        state.wake_by = Some(expires);
        state.idle = Some(IdleGang { executor, expires });
        self.inner.changed.notify_one();
    }

    fn start_reaper(&self, state: &mut WarmState) -> bool {
        if state.reaping { return true; }
        let inner = Arc::clone(&self.inner);
        let Ok(reaper) = thread::Builder::new().name("tidefs-cpu-retire".into())
            .spawn(move || inner.reap()) else { return false; };
        state.reaping = true;
        // A previous controller has already returned all executor custody.
        // The controller owns its inner bank and joins the workers itself.
        drop(reaper);
        true
    }

    fn yield_idle(&self) -> bool {
        let idle = {
            let mut state = self.inner.state.lock().unwrap();
            state.pressure = state.pressure.wrapping_add(1);
            state.last_done = None;
            self.inner.changed.notify_one();
            state.idle.take()
        };
        let reclaimed = idle.is_some();
        // Joining, including any shutdown work, is outside the bank lock.
        drop(idle);
        reclaimed
    }
}

impl WarmInner {
    fn reap(self: &Arc<Self>) {
        #[cfg(target_os = "linux")]
        let mut gangs = Vec::<OwnedGang>::new();
        #[cfg(target_os = "linux")]
        let mut scanned = [0; 2];
        #[cfg(target_os = "linux")]
        let mut prefer_return = true;
        let mut state = self.state.lock().unwrap();
        loop {
            #[cfg(target_os = "linux")]
            {
                for gang in &mut gangs {
                    if gang.collect(&mut state) { scanned = [0; 2]; }
                }
                let now = Instant::now();
                // Release old or pressured gangs before attempting to buy
                // another seat. Never join a gang with a submitted job.
                if let Some(old) = gangs.iter().position(|gang| gang.running.is_empty() && !gang.can_lend(&state, now)) {
                    let gang = gangs.swap_remove(old);
                    drop(state);
                    drop(gang);
                    state = self.state.lock().unwrap();
                    scanned = [0; 2];
                    continue;
                }
                let next = [prefer_return, !prefer_return].into_iter().find(|&returned| {
                    scanned[returned as usize] < state.queue(returned).len()
                });
                if let Some(returned) = next {
                    let index = &mut scanned[returned as usize];
                    let mut job = state.queue(returned).remove(*index).expect("queued primitive");
                    let active = gangs.iter().flat_map(|gang| &gang.running)
                        .filter(|running| running.name == job.name).map(|running| running.seats).sum();
                    if job.abandoned() {
                        drop(state);
                        job.decline();
                        state = self.state.lock().unwrap();
                        scanned = [0; 2];
                        continue;
                    }
                    if !job.can_run(active) {
                        state.queue(returned).insert(*index, job);
                        *index += 1;
                        continue;
                    }
                    let idle_team = if job.waiting() && !state.closed {
                        state.idle.as_ref().filter(|idle| idle.expires > now)
                            .map_or(0, |idle| job.seats_in(idle.executor.threads.len(), 0, active))
                    } else { 0 };
                    if job.waiting() {
                        if let Some(gang) = gangs.iter_mut().filter(|gang| gang.can_lend(&state, now))
                            .filter(|gang| gang.seats_for(&job, active) >= idle_team.max(1))
                            .max_by_key(|gang| (gang.seats_for(&job, active), !gang.running.is_empty()))
                        {
                            drop(state);
                            gang.start(job, self, active);
                            prefer_return = !returned;
                            state = self.state.lock().unwrap();
                            scanned = [0; 2];
                            continue;
                        }
                    }
                    let pressure = state.pressure;
                    // An idle borrowed gang can run independent owned jobs
                    // at its paid width; the controller owns it exclusively
                    // until it is once again completely idle.
                    let idle = if job.waiting() && !state.closed && state.idle.as_ref().is_some_and(|idle| {
                        idle.expires > now && (idle_team > 1 || OwnedGang::can_fill(&gangs, idle.executor.threads.len(), &job, state.owned.iter().chain(&state.prepaid)))
                    }) {
                        state.wake_by = None;
                        state.idle.take()
                    } else { None };
                    drop(state);
                    if let Some(idle) = idle {
                        let mut gang = OwnedGang::new(idle.executor, pressure, true);
                        gang.start(job, self, active);
                        prefer_return = !returned;
                        gangs.push(gang);
                    } else if !job.claim(active) {
                        state = self.state.lock().unwrap();
                        // A wider idle gang can itself exhaust optional
                        // credit. Use its paid seat before parking again.
                        if !state.closed && state.idle.as_ref().is_some_and(|idle| idle.expires > Instant::now()) {
                            let idle = state.idle.take().expect("live idle gang");
                            state.wake_by = None;
                            let mut gang = OwnedGang::new(idle.executor, state.pressure, true);
                            drop(state);
                            gang.start(job, self, active);
                            prefer_return = !returned;
                            gangs.push(gang);
                            state = self.state.lock().unwrap();
                            scanned = [0; 2];
                            continue;
                        }
                        // Keep the original age and demand on a refusal.
                        state.queue(returned).insert(*index, job);
                        *index += 1;
                        continue;
                    } else if let Some(executor) = job.activate() {
                        let mut gang = OwnedGang::new(executor, pressure, false);
                        gang.start(job, self, active);
                        prefer_return = !returned;
                        gangs.push(gang);
                    } else {
                        job.decline();
                    }
                    state = self.state.lock().unwrap();
                    scanned = [0; 2];
                    continue;
                }
                if let Some(empty) = gangs.iter().position(|gang| gang.running.is_empty()) {
                    let gang = gangs.swap_remove(empty);
                    if state.idle.is_none() && !state.jobs_waiting()
                        && state.quiet_after.is_none_or(|after| now >= after)
                    {
                        if let Some(expires) = gang.warm_until.filter(|&expires| now < expires) {
                            state.wake_by = Some(expires);
                            state.idle = Some(IdleGang { executor: gang.executor, expires });
                            continue;
                        }
                    }
                    drop(state);
                    drop(gang);
                    state = self.state.lock().unwrap();
                    scanned = [0; 2];
                    continue;
                }
                if state.jobs_waiting() {
                    if let Some(idle) = state.idle.take() {
                        state.wake_by = None;
                        drop(state);
                        drop(idle);
                        state = self.state.lock().unwrap();
                    } else {
                        // Cross-process flock release has no local event.
                        // Sleep while bounded work waits for a new grant.
                        state = self.changed.wait_timeout(state, QUIET_AGAIN).unwrap().0;
                    }
                    scanned = [0; 2];
                    continue;
                }
            }
            if state.idle.is_some() {
                if !state.closed {
                    if let Some(wait) = state.wake_by.and_then(|at| at.checked_duration_since(Instant::now())) {
                        if !wait.is_zero() {
                            state = self.changed.wait_timeout(state, wait).unwrap().0;
                            continue;
                        }
                    }
                }
                let idle = state.idle.take();
                state.wake_by = None;
                drop(state);
                drop(idle);
                state = self.state.lock().unwrap();
                continue;
            }
            #[cfg(target_os = "linux")]
            if !gangs.is_empty() {
                state = self.changed.wait(state).unwrap();
                continue;
            }
            #[cfg(target_os = "linux")]
            if state.returning != 0 {
                state = self.changed.wait(state).unwrap();
                continue;
            }
            state.reaping = false;
            return;
        }
    }
}

/// One pending return already covered by its physical port. Do not
/// occupy a worker, wait for a worker or ask ingress for queue capacity.
#[cfg(target_os = "linux")]
pub(crate) type VerifySeat = ReturnSeat;

#[cfg(target_os = "linux")]
pub(crate) struct ReturnSeat {
    bank: Arc<WarmInner>,
    wake: Option<std::os::fd::OwnedFd>,
    slot: Option<owned::ResultSlot>,
    kind: owned::ComputeKind,
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for ReturnSeat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReturnSeat").finish_non_exhaustive()
    }
}

#[cfg(target_os = "linux")]
impl Drop for ReturnSeat {
    fn drop(&mut self) {
        if self.wake.is_none() { return; }
        let mut state = self.bank.state.lock().unwrap_or_else(|poison| poison.into_inner());
        state.returning -= 1;
        if state.returning == 0 { self.bank.changed.notify_one(); }
    }
}

#[cfg(target_os = "linux")]
impl Pools {
    pub(crate) fn prepare_verify(&self) -> std::io::Result<VerifySeat> {
        self.prepare_return(owned::ComputeKind::Verify, None)
    }

    pub(crate) fn prepare_decode_return(&self, cap: usize) -> std::io::Result<ReturnSeat> {
        let (limit, _) = owned_admission_limits(owned::ComputeKind::Decode, cap);
        let slot = owned::ResultSlot::take(&self.warm.inner.results, limit)
            .ok_or(std::io::ErrorKind::WouldBlock)?;
        self.prepare_return(owned::ComputeKind::Decode, Some(slot))
    }

    fn prepare_return(&self, kind: owned::ComputeKind, slot: Option<owned::ResultSlot>)
        -> std::io::Result<ReturnSeat>
    {
        use rustix::event::{eventfd, EventfdFlags};
        let wake = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?;
        let bank = &self.warm.inner;
        let mut state = bank.state.lock().map_err(|_| std::io::Error::other("compute bank poisoned"))?;
        if state.closed || !self.warm.start_reaper(&mut state) {
            return Err(std::io::Error::other("return controller unavailable"));
        }
        state.returning += 1;
        Ok(ReturnSeat { bank: Arc::clone(bank), wake: Some(wake), slot, kind })
    }

    pub(crate) fn schedule_return<T, J>(&self, budget: crate::worker_budget::ComputeBudget,
        mut seat: ReturnSeat, work: J) -> std::io::Result<owned::Computation<T>>
    where T: Send + 'static, J: FnOnce() -> T + Send + 'static,
    {
        if !Arc::ptr_eq(&seat.bank, &self.warm.inner) { return Err(std::io::Error::other("foreign compute return bank")); }
        let (lane, name) = self.compute_lane(seat.kind);
        let mut state = seat.bank.state.lock().map_err(|_| std::io::Error::other("compute bank poisoned"))?;
        // Prepayment keeps this exact controller live. Move its promise
        // to the queue under the same lock, without another admission.
        debug_assert!(state.reaping && !state.closed);
        let result = owned::Computation::with_wake(seat.wake.take().expect("single return"), seat.slot.take());
        state.prepaid.push_back(result.dispatch(name, owned::Grant::Waiting(budget), usize::MAX,
            Arc::clone(&lane.1), work));
        state.returning -= 1;
        seat.bank.changed.notify_one();
        Ok(result)
    }

    fn compute_lane(&self, kind: owned::ComputeKind) -> (&Lane, &'static str) {
        match kind {
            owned::ComputeKind::Verify => (&self.verify, "verify"),
            owned::ComputeKind::Decode => (&self.decode, "decode"),
            owned::ComputeKind::Encode => (&self.encode, "encode"),
            owned::ComputeKind::Checksum => (&self.checksum, "checksum"),
        }
    }
}

impl Drop for WarmBank {
    fn drop(&mut self) {
        let mut state = self.inner.state.lock().unwrap();
        // The last Pool clone can be in an owned primitive job. Only the
        // controller may join it, and that controller owns its custody.
        state.closed = true;
        self.inner.changed.notify_one();
    }
}

struct Turn<'a> {
    lane: &'a Lane,
    executor: Option<Executor>,
    reused: bool,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut state = self.lane.0.lock().unwrap();
        state.active -= 1;
        if state.active == 0 {
            let retiring = std::mem::take(&mut state.idle);
            drop(state);
            drop(retiring);
        } else if state.idle.len() >= state.active {
            // Demand is falling. Do not retain more spare workers than
            // there are callers left to use them.
            drop(state);
        } else if let Some(executor) = self.executor.take() {
            state.idle.push(executor);
        }
        // The last caller also joins its own executor outside the gate.
    }
}

impl Lane {
    fn enter(&self, budget: &WorkerBudget, name: &'static str, width: usize) -> Turn<'_> {
        let mut state = self.0.lock().unwrap();
        state.active += 1;
        let cached = state.idle.iter().position(|e| e.threads.len() == width);
        let executor = cached.map(|index| state.idle.swap_remove(index));
        // A stripe exposes independent windows. Other primitives need
        // overlapping demand and useful work well above the handoff cost.
        let threshold = Duration::from_micros(50).max(state.handoff.saturating_mul(4));
        let grow = width > 1 || (state.active > 1 && state.work >= threshold);
        // Do not put an already idle worker back into circulation below the
        // low watermark, even if another caller returned it just now.
        let retire = width == 1 && state.work < retain_threshold(state.handoff);
        drop(state);
        let reused = executor.is_some();
        let mut turn = Turn { lane: self, executor, reused };
        if retire || (grow || reused) && !budget.primitives().is_some_and(|pools| {
            pools.warm.allow(budget.primitive_pressure(), Instant::now())
        }) {
            drop(turn.executor.take());
        } else if grow && turn.executor.is_none() {
            turn.executor = Executor::start(budget, name, width);
        }
        turn
    }

    pub(crate) fn run<T: Send>(&self, budget: &WorkerBudget, name: &'static str,
        job: impl FnOnce() -> T + Send) -> T {
        // An existing Rayon batch already has a CPU admission and runnable
        // peers. Do not start a second pool or make that executor help a
        // different job while the caller owns a borrowed buffer.
        if rayon::current_thread_index().is_some() {
            return job();
        }
        let mut turn = self.enter(budget, name, 1);
        let start = Instant::now();
        let Some(pool) = turn.executor.as_ref().and_then(|e| e.pool.as_ref()) else {
            let result = job();
            let work = start.elapsed();
            let mut state = self.0.lock().unwrap();
            state.work = blend(state.work, work);
            return result;
        };
        self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (result, work) = pool.install(move || {
            let began = Instant::now();
            (job(), began.elapsed())
        });
        let handoff = start.elapsed().saturating_sub(work);
        let mut state = self.0.lock().unwrap();
        state.work = blend(state.work, work);
        // Never feed startup/ramp-up into the steady reuse decision. Retain
        // a cold executor only while another caller can use it; then the
        // borrowed job pays an actual warm sample on its next dispatch.
        if turn.reused { state.handoff = blend(state.handoff, handoff); }
        if state.work < retain_threshold(state.handoff) || budget.primitive_should_retire() {
            drop(state);
            drop(turn.executor.take());
        }
        result
    }

    fn take_batch<'a>(&self, budget: &'a WorkerBudget, width: usize)
        -> Option<(&'a WarmBank, Executor, u64, bool)> {
        if !batch_width(budget, width) { return None; }
        let warm = &budget.primitives()?.warm;
        if !warm.allow(budget.primitive_pressure(), Instant::now()) { return None; }
        let (cached, pressure) = warm.take(width);
        let reused = cached.is_some();
        let executor = match cached {
            Some(gang) => gang,
            None => Executor::start(budget, "primitive", width)?,
        };
        // A smaller or different admission may have retired an idle gang
        // while reserving this one. Do not mask that pressure at return.
        Some((warm, executor, pressure, reused))
    }

    #[cfg(any(feature = "distributed-repair", test))]
    pub(crate) fn stripe<T>(&self, budget: &WorkerBudget, _name: &'static str, width: usize,
        job: impl FnOnce(Option<&rayon::ThreadPool>) -> T) -> T {
        let Some((warm, executor, pressure, reused)) = self.take_batch(budget, width) else {
            return job(None);
        };
        warm.record_batch(reused);
        self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let started = Instant::now();
        let result = job(executor.pool.as_ref());
        warm.complete(executor, pressure, started, reused, budget.primitive_should_retire());
        result
    }

    fn windows<T: Send>(&self, budget: &WorkerBudget, width: usize,
        job: impl FnOnce() -> T + Send) -> Option<T> {
        let (warm, executor, pressure, reused) = self.take_batch(budget, width)?;
        let pool = executor.pool.as_ref()?;
        warm.record_batch(reused);
        self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let started = Instant::now();
        let result = pool.install(job);
        warm.complete(executor, pressure, started, reused, budget.primitive_should_retire());
        Some(result)
    }
}

impl Pools {
    #[cfg(target_os = "linux")]
    pub(crate) fn try_compute<T, J>(&self, budget: &WorkerBudget, kind: owned::ComputeKind, bytes: usize, work: J)
        -> Result<owned::Computation<T>, J>
    where T: Send + 'static, J: FnOnce() -> T + Send + 'static,
    {
        if bytes < MIN_BYTES || rayon::current_thread_index().is_some() { return Err(work); }
        let (lane, name) = self.compute_lane(kind);
        let Ok(mut state) = self.warm.inner.state.try_lock() else { return Err(work); };
        if state.closed || state.jobs_waiting() { return Err(work); }
        let Ok(mut lane_state) = lane.0.try_lock() else { return Err(work); };
        let idle = lane_state.idle.iter().position(|e| e.threads.len() == 1);
        let permit = if idle.is_none() {
            // No reclamation by joining on this path. There is no queue
            // entry unless a live optional worker debit backs it already.
            let Ok(permit) = budget.reserve_optional_once(1) else {
                self.warm.pause(&mut state, Instant::now());
                return Err(work);
            };
            Some(permit)
        } else { None };
        let Some(slot) = owned::ResultSlot::take(&self.warm.inner.results, budget.limit(usize::from(WorkerBudget::MAX_WORKERS)))
            else { return Err(work); };
        let Ok(result) = owned::Computation::new(slot) else { return Err(work); };
        if !self.warm.start_reaper(&mut state) { return Err(work); }
        let grant = match idle {
            Some(index) => owned::Grant::Idle(lane_state.idle.swap_remove(index)),
            None => owned::Grant::Paid(permit.expect("reserved primitive compute"), 1),
        };
        state.owned.push_back(result.dispatch(name, grant, usize::MAX, Arc::clone(&lane.1), work));
        self.warm.inner.changed.notify_one();
        Ok(result)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn schedule_compute<T, J>(&self, budget: crate::worker_budget::ComputeBudget,
        kind: owned::ComputeKind, bytes: usize, parallel_limit: usize, cap: usize, demand: usize, work: J,
    ) -> std::io::Result<owned::Computation<T>>
    where T: Send + 'static, J: FnOnce(usize) -> T + Send + 'static,
    {
        const MIB: usize = 1024 * 1024;
        let full = || std::io::Error::from(rustix::io::Errno::NOBUFS);
        if bytes == 0 || bytes > 4 * MIB { return Err(full()); }
        let (lane, name) = self.compute_lane(kind);
        let mut state = self.warm.inner.state.lock().map_err(|_| std::io::Error::other("compute bank poisoned"))?;
        if state.closed { return Err(std::io::Error::other("compute bank is closed")); }
        let (fd_limit, byte_limit) = owned_admission_limits(kind, cap);
        let slot = owned::ResultSlot::take(&self.warm.inner.results, fd_limit).ok_or_else(full)?;
        let slot = slot.charge(&self.warm.inner.retained, bytes, byte_limit).ok_or_else(full)?;
        let result = owned::Computation::new(slot)?;
        if !self.warm.start_reaper(&mut state) { return Err(std::io::Error::other("compute controller could not start")); }
        state.owned.push_back(result.dispatch_windows(name, owned::Grant::Waiting(budget), parallel_limit, demand,
            Arc::clone(&lane.1), work));
        self.warm.inner.changed.notify_one();
        Ok(result)
    }

    pub(crate) fn yield_idle_batch(&self) -> bool { self.warm.yield_idle() }

    #[cfg(target_os = "linux")]
    pub(crate) fn port_refused(&self) { self.warm.port_refused(); }
}

/// Ordinary closures pay both limits. A prepaid Decode shares the
/// descriptor limit; its bytes are already covered by the hosted read.
/// Verify keeps the descriptor loan funded by its physical read.
#[cfg(target_os = "linux")]
fn owned_admission_limits(kind: owned::ComputeKind, cap: usize) -> (usize, usize) {
    const MIB: usize = 1024 * 1024;
    let shared = (cap * 4).clamp(8, 32);
    match kind {
        owned::ComputeKind::Encode => (shared - 1, 5 * MIB),
        _ => (shared, 8 * MIB),
    }
}

fn batch_width(budget: &WorkerBudget, width: usize) -> bool {
    width >= 2 && budget.optional_width(width) == width && rayon::current_thread_index().is_none()
}

fn blend(previous: Duration, sample: Duration) -> Duration {
    if previous.is_zero() { return sample; }
    (previous - previous / 4).saturating_add(sample / 4)
}

fn retain_threshold(handoff: Duration) -> Duration {
    Duration::from_micros(25).max(handoff.saturating_mul(2))
}

// Cheap metadata never touches a lane. Borrowed closures finish before
// return, so neither inputs nor workspaces need a second owned copy.
pub(crate) const MIN_BYTES: usize = 64 * 1024;

/// Hash the exact supplied bytes; verification still needs an independent digest.
pub fn hash(budget: &WorkerBudget, bytes: &[u8]) -> blake3::Hash {
    checksum(budget, bytes.len(), || blake3::hash(bytes))
}

/// Compute an existing wire checksum without changing its domain or framing.
pub fn checksum<T: Send>(budget: &WorkerBudget, bytes: usize, job: impl FnOnce() -> T + Send) -> T {
    if bytes >= MIN_BYTES {
        if let Some(pools) = budget.primitives() {
            return pools.checksum.run(budget, "checksum", job);
        }
    }
    job()
}

/// Encode one content unit; bind placement and publication identity on the caller.
pub fn encode<T: Send>(budget: &WorkerBudget, bytes: usize, job: impl FnOnce() -> T + Send) -> T {
    if bytes >= MIN_BYTES {
        if let Some(pools) = budget.primitives() {
            return pools.encode.run(budget, "encode", job);
        }
    }
    job()
}

/// A complete dirty image can expose multiple independent codec windows
/// to the same lane as single-unit encoding. The caller retains ordered
/// assembly. The borrow ends at return; a warm paid gang may linger.
/// All worker work must finish in the call; do not spawn detached jobs.
pub fn encode_windows<T: Send>(budget: &WorkerBudget, width: usize,
    job: impl FnOnce() -> T + Send) -> Option<T>
{
    budget.primitives()?.encode.windows(budget, budget.optional_width(width), job)
}

/// Decode one bounded content unit. Use the expected size from the read plan.
pub fn decode<T: Send>(budget: &WorkerBudget, bytes: usize, job: impl FnOnce() -> T + Send) -> T {
    if bytes >= MIN_BYTES {
        if let Some(pools) = budget.primitives() {
            return pools.decode.run(budget, "decode", job);
        }
    }
    job()
}

/// The declared length estimates work, not trust or output authority.
/// Keep the same decoder and let each caller handle its framing errors.
pub(crate) fn decode_frame(budget: &WorkerBudget, frame: &[u8]) -> tidefs_frame::Result<Vec<u8>> {
    let size = tidefs_frame::read_frame_header(frame).map_or(frame.len(), |(_, n)| n);
    decode(budget, size, || tidefs_frame::decompress_frame(frame))
}

/// Verify a bounded set of independently selected byte strings. Never
/// called with a Pool or a member descriptor. A refused batch has not run.
/// All worker work must finish in the call; do not spawn detached Rayon jobs.
pub fn verify_windows<T: Send>(budget: &WorkerBudget, width: usize,
    job: impl FnOnce() -> T + Send) -> Option<T>
{
    if width > 8 { return None; }
    budget.primitives()?.verify.windows(budget, width, job)
}

/// Count actual shared dispatches, not configuration, inline calls or
/// estimates. No locks, clocks or records of individual operations.
impl WorkerBudget {
    #[cfg(target_os = "linux")]
    pub(crate) fn primitive_pressure_counters(&self) -> Option<[u64; 3]> {
        let warm = &self.primitives()?.warm;
        use std::sync::atomic::Ordering::Relaxed;
        Some([warm.deferrals.load(Relaxed), warm.batch_uses[0].load(Relaxed),
              warm.batch_uses[1].load(Relaxed)])
    }

    pub fn verification_configured(&self) -> bool { self.optional_width(2) == 2 }

    /// Physical stripe CPU handoffs, distinct from checksums and codecs.
    pub fn parity_dispatches(&self) -> Option<[u64; 2]> {
        #[cfg(any(feature = "distributed-repair", test))]
        {
            let pools = self.primitives()?;
            Some([&pools.generate, &pools.reconstruct]
                .map(|lane| lane.1.load(std::sync::atomic::Ordering::Relaxed)))
        }
        #[cfg(not(any(feature = "distributed-repair", test)))]
        None
    }

    pub fn primitive_dispatches(&self) -> Option<[u64; 6]> {
        let pools = self.primitives()?;
        Some([&pools.checksum, &pools.encode, &pools.decode, &pools.encrypt, &pools.decrypt, &pools.verify]
            .map(|lane| lane.1.load(std::sync::atomic::Ordering::Relaxed)))
    }
}

#[cfg(test)]
mod warm_tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires root to create a trusted Linux host-slot policy"]
    fn wrapped_pool_dispatches_both_ways_and_recovers_without_workers() {
        use crate::device::{DeviceBacking, DeviceClass, DeviceConfig, DeviceKind, IoClass};
        use crate::encrypt::{EncryptionConfig, StoreEncryptionKey};
        use crate::pool::{Pool, PoolConfig, PoolProperties};
        use crate::{CompressionConfig, ObjectKey, StoreOptions};

        let slots = tempfile::tempdir().unwrap();
        std::fs::write(slots.path().join("limit"), "6").unwrap();
        for i in 0..6 {
            std::fs::File::create(slots.path().join(format!("slot-{i}"))).unwrap();
        }
        let budget = WorkerBudget::new(Some(6)).with_node_slots(slots.path()).unwrap();
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("member.img");
        std::fs::File::create(&path).unwrap().set_len(64 << 20).unwrap();
        let config = PoolConfig {
            name: "wrapped-device".into(),
            root_path: root.path().join("metadata"),
            devices: vec![DeviceConfig {
                path: path.clone(),
                kind: DeviceKind::Block { path },
                class: DeviceClass::Data,
                media_class: Default::default(),
                backing: DeviceBacking::RegularFileDev,
                encryption: Some(EncryptionConfig::new(StoreEncryptionKey::generate())),
                compression: Some(CompressionConfig::default()),
            }],
        };
        let options = StoreOptions { worker_budget: budget.clone(), ..StoreOptions::durable() };
        let mut pool = Pool::create(config.clone(), PoolProperties::default(), &options).unwrap();
        let first = ObjectKey::from_name(b"without-credit");
        let second = ObjectKey::from_name(b"with-credit");
        // Force actual compression, leaving enough bytes for a cipher turn.
        let mut payload = vec![0; 96 * 1024];
        blake3::Hasher::new().finalize_xof().fill(&mut payload);
        payload.extend_from_within(..);

        // Hold one other caller per lane. Seed the prior work observation so
        // this control depends on neither machine speed nor a sleep race.
        let lanes = budget.primitives().unwrap();
        let turns = [&lanes.encode, &lanes.decode, &lanes.encrypt, &lanes.decrypt].map(|lane| {
            let turn = lane.enter(&budget, "test", 1);
            lane.0.lock().unwrap().work = Duration::from_millis(1);
            turn
        });
        let all = budget.try_reserve(6).unwrap();
        let before = budget.primitive_dispatches().unwrap();
        pool.put(IoClass::Data, first, &payload).unwrap();
        assert_eq!(pool.get(IoClass::Data, first).unwrap().as_ref(), Some(&payload));
        assert_eq!(budget.primitive_dispatches().unwrap(), before);
        drop(all);

        pool.put(IoClass::Data, second, &payload).unwrap();
        let wire = pool.raw_primary_store().get(second).unwrap().unwrap();
        assert!((MIN_BYTES..payload.len()).contains(&wire.len()));
        assert_eq!(pool.get(IoClass::Data, second).unwrap().as_ref(), Some(&payload));
        let after = pool.worker_budget().primitive_dispatches().unwrap();
        for index in 1..=4 {
            assert!(after[index] > before[index], "missing device dispatch: {before:?} -> {after:?}");
        }
        pool.export().unwrap();
        drop(pool);

        let mut wrong = config.clone();
        wrong.devices[0].encryption = Some(EncryptionConfig::new(StoreEncryptionKey::generate()));
        let wrong = Pool::open_read_only_existing(wrong, PoolProperties::default(), &options).unwrap();
        let prior = budget.primitive_dispatches().unwrap();
        assert!(!matches!(wrong.get(IoClass::Data, second), Ok(Some(_))));
        let refused = budget.primitive_dispatches().unwrap();
        assert!(refused[4] > prior[4], "authentication did not reach the decrypt lane");
        assert_eq!(refused[2], prior[2], "decoder ran after authentication failed");
        drop(wrong);
        drop(turns);
        assert!(budget.try_reserve(6).is_some());

        let recovered = Pool::open(config, PoolProperties::default(), &StoreOptions::durable()).unwrap();
        assert_eq!(recovered.worker_budget().primitive_dispatches(), None);
        for key in [first, second] {
            assert_eq!(recovered.get(IoClass::Data, key).unwrap().as_ref(), Some(&payload));
        }
        recovered.export().unwrap();
    }

    #[test]
    fn warm_offer_needs_material_recurrence_and_cannot_extend_the_hard_expiry() {
        let born = Instant::now();
        let entry = born + Duration::from_millis(1);
        let done = entry + MIN_BATCH_WORK;
        assert_eq!(reuse_expiry(born, entry, done, None, false), None);
        assert_eq!(reuse_expiry(born, entry, entry, Some(born), false), None);
        assert_eq!(reuse_expiry(born, entry, done, Some(born), false), Some(done + IDLE_GRACE));
        let late = born + MAX_WARM_AGE - Duration::from_millis(1);
        assert_eq!(reuse_expiry(born, late - MIN_BATCH_WORK, late, None, true), Some(born + MAX_WARM_AGE));
        assert_eq!(reuse_expiry(born, late, born + MAX_WARM_AGE, None, true), None);
    }

    #[test]
    fn primitive_admission_waits_for_a_short_quiet_interval() {
        let warm = WarmBank::default();
        let now = Instant::now();
        assert!(warm.allow(false, now));
        assert!(!warm.allow(true, now));
        assert!(!warm.allow(false, now + QUIET_AGAIN / 2));
        assert!(warm.allow(false, now + QUIET_AGAIN));
        assert_eq!(warm.deferrals.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires root to create a trusted Linux host-slot policy"]
    fn posted_base_load_defers_verify_then_the_same_budget_can_dispatch() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("limit"), "3").unwrap();
        for i in 0..3 {
            std::fs::File::create(directory.path().join(format!("slot-{i}"))).unwrap();
        }
        let budget = WorkerBudget::new(Some(3)).with_node_slots(directory.path()).unwrap();
        let sibling = budget.clone();
        sibling.host_foreground_posted(2);
        sibling.host_foreground_posted(0);
        assert_eq!(verify_windows(&budget, 2, || panic!("refused work must not run")), None::<usize>);
        assert_eq!(budget.primitive_dispatches().unwrap()[5], 0);
        sibling.host_foreground_settled(0);
        sibling.host_foreground_settled(2);
        let warm = &budget.primitives().unwrap().warm;
        // Expire the deadline without making the fixture depend on timer or scheduler precision.
        warm.inner.state.lock().unwrap().quiet_after = Some(Instant::now());
        assert_eq!(verify_windows(&budget, 2, || rayon::current_num_threads()), Some(2));
        assert_eq!(budget.primitive_dispatches().unwrap()[5], 1);
        assert_eq!(budget.primitive_pressure_counters(), Some([1, 1, 0]));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires root to create a trusted Linux host-slot policy"]
    fn prepaid_decode_returns_under_completion_pressure_after_node_seats_free() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("limit"), "3").unwrap();
        for i in 0..3 {
            std::fs::File::create(directory.path().join(format!("slot-{i}"))).unwrap();
        }
        let budget = WorkerBudget::new(Some(3)).with_node_slots(directory.path()).unwrap();
        let blocked = budget.try_reserve(3).unwrap();
        let completion = budget.prepare_decode_return(MIN_BYTES).unwrap();
        let results = &budget.primitives().unwrap().warm.inner.results;
        let (limit, _) = owned_admission_limits(owned::ComputeKind::Decode, 3);
        let ordinary: Vec<_> = std::iter::from_fn(|| owned::ResultSlot::take(results, limit)).collect();
        assert_eq!(ordinary.len(), limit - 1);
        assert!(matches!(budget.prepare_decode_return(MIN_BYTES), Err(error)
            if error.kind() == std::io::ErrorKind::WouldBlock));

        let frame = Box::new([0x6a; 32]);
        let owned::ComputeOutcome::Pending(mut task) = budget.decode_return(completion, move || frame).unwrap()
            else { panic!("a saturated node must not run decode inline"); };
        assert!(task.poll().unwrap().is_none());
        drop(blocked);
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(decoded) = task.poll().unwrap() {
                assert_eq!(*decoded, [0x6a; 32]);
                break;
            }
            assert!(Instant::now() < until, "prepaid decode did not run");
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(ordinary.len(), limit - 1, "normal capacity was not returned to admit decode");
        drop(task);
        loop {
            match budget.prepare_decode_return(MIN_BYTES) {
                Ok(_) => break,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => (),
                Err(error) => panic!("could not reuse the decode completion: {error}"),
            }
            assert!(Instant::now() < until, "decode completion credit leaked");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires root to create a trusted Linux host-slot policy"]
    fn regular_admission_reclaims_a_paid_idle_gang_and_a_clone_can_reuse_it() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("limit"), "3").unwrap();
        for i in 0..3 {
            std::fs::File::create(directory.path().join(format!("slot-{i}"))).unwrap();
        }
        let budget = WorkerBudget::new(Some(3)).with_node_slots(directory.path()).unwrap();
        let sibling = budget.clone();
        let warm = &budget.primitives().unwrap().warm;
        let expires = Instant::now() + Duration::from_secs(30);
        let executor = Executor::start(&budget, "primitive-test", 2).unwrap();
        let identities = |executor: &Executor| executor.threads.iter()
            .map(|thread| thread.thread().id()).collect::<Vec<_>>();
        let original = identities(&executor);
        // Supply fixed state so the check does not race a real expiry.
        warm.inner.state.lock().unwrap().idle = Some(IdleGang { executor, expires });
        let sibling_warm = &sibling.primitives().unwrap().warm;
        let (executor, _) = sibling_warm.take(2);
        let executor = executor.unwrap();
        assert_eq!(identities(&executor), original);
        warm.inner.state.lock().unwrap().idle = Some(IdleGang { executor, expires });
        let foreground = sibling.try_reserve(3).expect("yield and then admit all slots");
        assert_eq!(budget.ordinary_workers(), 3);
        assert!(warm.inner.state.lock().unwrap().idle.is_none());
        drop(foreground);
        assert_eq!(budget.ordinary_workers(), 0);
    }
}
