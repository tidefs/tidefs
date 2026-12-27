// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous, borrowed CPU work for admitted host jobs. The caller owns
//! the input, output reservation and decision to use the result. No queue
//! or borrowed work survives a call. A bounded Pool-wide idle gang can
//! bridge a recurring multi-window burst. See PrimitiveBurst.v.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::worker_budget::{WorkerBudget, WorkerPermit};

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
pub(crate) struct Lane(Mutex<Demand>, std::sync::atomic::AtomicU64);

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
        let permit = budget.reserve_optional_workers(width).ok()?;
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
}

#[derive(Debug, Default)]
struct WarmState {
    idle: Option<IdleGang>,
    last_done: Option<Instant>,
    pressure: u64,
    wake_by: Option<Instant>,
    quiet_after: Option<Instant>,
    reaper: Option<JoinHandle<()>>,
    reaping: bool,
    closed: bool,
}

#[derive(Debug)]
struct IdleGang {
    executor: Executor,
    expires: Instant,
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
        let prior = if !state.reaping {
            // Prior janitor has already returned all executor custody.
            // Start the retirement path before parking any paid workers.
            let inner = Arc::clone(&self.inner);
            let Ok(reaper) = thread::Builder::new().name("tidefs-cpu-retire".into())
                .spawn(move || inner.reap()) else { return; };
            state.reaping = true;
            state.reaper.replace(reaper)
        } else { None };
        state.wake_by = Some(expires);
        state.idle = Some(IdleGang { executor, expires });
        self.inner.changed.notify_one();
        drop(state);
        if let Some(prior) = prior { let _ = prior.join(); }
    }

    fn yield_idle(&self) -> bool {
        let idle = {
            let mut state = self.inner.state.lock().unwrap();
            state.pressure = state.pressure.wrapping_add(1);
            state.last_done = None;
            state.idle.take()
        };
        let reclaimed = idle.is_some();
        // Joining, including any shutdown work, is outside the bank lock.
        drop(idle);
        reclaimed
    }
}

impl WarmInner {
    fn reap(&self) {
        let mut state = self.state.lock().unwrap();
        loop {
            if !state.closed {
                if let Some(wait) = state.wake_by.and_then(|at| at.checked_duration_since(Instant::now())) {
                    if !wait.is_zero() {
                        state = self.changed.wait_timeout(state, wait).unwrap().0;
                        continue;
                    }
                }
            }
            let Some(idle) = state.idle.take() else {
                state.reaping = false;
                return;
            };
            state.wake_by = None;
            drop(state);
            drop(idle);
            state = self.state.lock().unwrap();
        }
    }
}

impl Drop for WarmBank {
    fn drop(&mut self) {
        let (idle, reaper) = {
            let mut state = self.inner.state.lock().unwrap();
            state.closed = true;
            self.inner.changed.notify_one();
            (state.idle.take(), state.reaper.take())
        };
        drop(idle);
        if let Some(reaper) = reaper { let _ = reaper.join(); }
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
    pub(crate) fn yield_idle_batch(&self) -> bool { self.warm.yield_idle() }

    #[cfg(target_os = "linux")]
    pub(crate) fn port_refused(&self) { self.warm.port_refused(); }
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
