// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{Executor, WarmInner};
use crate::worker_budget::{ComputeBudget, OptionalWorkerRefusal, WorkerPermit};
use rustix::event::{eventfd, EventfdFlags};
use rustix::io::{self as fd_io, Errno};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The existing primitive lane that owns this computation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComputeKind { Verify, Decode, Encode, Checksum }

#[must_use]
pub enum ComputeOutcome<T> { Inline(T), Pending(Computation<T>) }

/// One result of an admitted compute unit. Dropping this handle abandons
/// interest only; the worker keeps its captures and computes to terminal.
#[must_use = "keep the continuation to collect its computation"]
pub struct Computation<T> {
    completion: Arc<Completion<T>>,
}

struct Completion<T> {
    wake: OwnedFd,
    state: Mutex<Option<io::Result<T>>>,
    _slot: Option<ResultSlot>,
    abandoned: Arc<AtomicBool>,
}

/// Cap retained completion fds too, not just running and starting jobs.
/// Bytes and source-lane custody still belong to the caller's owned work.
pub(super) struct ResultSlot(Arc<AtomicUsize>, Option<(Arc<AtomicUsize>, usize)>);

impl ResultSlot {
    pub(super) fn take(count: &Arc<AtomicUsize>, cap: usize) -> Option<Self> {
        count.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < cap).then(|| n + 1)).ok()?;
        Some(Self(Arc::clone(count), None))
    }

    pub(super) fn charge(mut self, ledger: &Arc<AtomicUsize>, bytes: usize, cap: usize) -> Option<Self> {
        ledger.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(bytes).filter(|&n| n <= cap)).ok()?;
        self.1 = Some((Arc::clone(ledger), bytes));
        Some(self)
    }
}

impl Drop for ResultSlot {
    fn drop(&mut self) {
        if let Some((bytes, count)) = &self.1 { bytes.fetch_sub(*count, Ordering::AcqRel); }
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl<T> Computation<T> {
    pub(super) fn new(slot: ResultSlot) -> io::Result<Self> {
        let wake = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?;
        Ok(Self::with_wake(wake, Some(slot)))
    }

    // A prepaid read continuation can supply its pre-issued descriptor.
    // Its closure retains the original port or separate image charge.
    pub(super) fn with_wake(wake: OwnedFd, slot: Option<ResultSlot>) -> Self {
        Self { completion: Arc::new(Completion {
            wake, state: Mutex::new(None), _slot: slot,
            abandoned: Arc::new(AtomicBool::new(false)),
        }) }
    }

    pub fn readiness(&self) -> BorrowedFd<'_> { self.completion.wake.as_fd() }

    /// Consume the exact terminal value or error once. Pending and already
    /// collected return `Ok(None)`. Neither case joins an executor.
    pub fn poll(&mut self) -> io::Result<Option<T>> {
        let mut state = match self.completion.state.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => return Err(io::Error::other("compute completion poisoned")),
        };
        let Some(value) = state.take() else { return Ok(None); };
        let mut wake = [0u8; 8];
        while fd_io::read(&self.completion.wake, &mut wake[..]) == Err(Errno::INTR) {}
        value.map(Some)
    }

    pub(super) fn dispatch<J: FnOnce() -> T + Send + 'static>(
        &self, name: &'static str, grant: Grant, parallel_limit: usize, dispatches: Arc<AtomicU64>, work: J,
    ) -> Dispatch where T: Send + 'static {
        self.dispatch_windows(name, grant, parallel_limit, 1, dispatches, move |_| work())
    }

    pub(super) fn dispatch_windows<J: FnOnce(usize) -> T + Send + 'static>(
        &self, name: &'static str, grant: Grant, parallel_limit: usize, demand: usize,
        dispatches: Arc<AtomicU64>, work: J,
    ) -> Dispatch where T: Send + 'static {
        let completion = Arc::clone(&self.completion);
        let abandoned = Arc::clone(&completion.abandoned);
        Dispatch { name, grant, parallel_limit, demand: demand.max(1), abandoned, dispatches, run: Box::new(move |seats| {
            let result = match catch_unwind(AssertUnwindSafe(move || match seats {
                n if n > 0 => Ok(work(n)),
                _ => {
                    drop(work);
                    Err(io::Error::other("primitive executor could not start"))
                }
            })) {
                Ok(result) => result,
                Err(payload) => {
                    discard_panic(payload);
                    Err(io::Error::other("primitive computation panicked"))
                }
            };
            completion.return_once(result);
        }) }
    }
}

impl<T> Drop for Computation<T> {
    fn drop(&mut self) { self.completion.abandoned.store(true, Ordering::Release); }
}

impl<T> Completion<T> {
    fn return_once(&self, value: io::Result<T>) {
        let mut state = self.state.lock().unwrap();
        *state = Some(value);
        // Both sides retain the fd. A single write to the empty eventfd
        // cannot fill it. Publish and signal under the same short lock so
        // a racing poll cannot collect a value and leave a stale wake.
        let signal = 1u64.to_ne_bytes();
        while fd_io::write(&self.wake, &signal) == Err(Errno::INTR) {}
    }
}

fn discard_panic(payload: Box<dyn std::any::Any + Send>) {
    // User panic payloads may themselves have a panicking destructor. Do
    // not unwind the controller or leave the worker's grant marked live.
    if let Err(secondary) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
        std::mem::forget(secondary);
    }
}

pub(super) enum Grant { Idle(Executor), Paid(WorkerPermit, usize), Waiting(ComputeBudget), Declined }

pub(super) struct Dispatch {
    pub(super) name: &'static str,
    grant: Grant,
    parallel_limit: usize,
    demand: usize,
    abandoned: Arc<AtomicBool>,
    dispatches: Arc<AtomicU64>,
    run: Box<dyn FnOnce(usize) + Send>,
}

impl std::fmt::Debug for Dispatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnedComputeDispatch").field("lane", &self.name).finish_non_exhaustive()
    }
}

/// A submitted job occupies its one seat or the complete paid gang
/// until it returns, including any destructor left by its consumer.
pub(super) struct Running {
    pub(super) seats: usize,
    pub(super) name: &'static str,
    finished: Arc<Mutex<Option<(std::time::Instant, std::time::Instant)>>>,
}

impl Running {
    pub(super) fn take_finished(&self) -> Option<(std::time::Instant, std::time::Instant)> {
        self.finished.lock().unwrap().take()
    }
}

impl Dispatch {
    pub(super) fn waiting(&self) -> bool { matches!(&self.grant, Grant::Waiting(_)) }

    pub(super) fn abandoned(&self) -> bool {
        self.waiting() && self.abandoned.load(Ordering::Acquire)
    }

    pub(super) fn can_run(&self, running: usize) -> bool { running < self.parallel_limit }

    pub(super) fn width(&self, running: usize) -> usize {
        self.demand.min(self.parallel_limit.saturating_sub(running))
    }

    /// Share a single seat in a busy gang, or lend the gang as an
    /// exclusive team. All slots charged to that job stay occupied until
    /// its joined windows have returned.
    pub(super) fn seats_in(&self, paid: usize, occupied: usize, running: usize) -> usize {
        let allowed = self.width(running);
        if occupied >= paid || allowed == 0 { 0 }
        else if occupied == 0 && paid <= allowed { paid }
        else { 1 }
    }

    /// Called only if no existing paid seat can take the job. Refusal is
    /// pre-effect and must not overwrite the original requested width.
    pub(super) fn claim(&mut self, running: usize) -> bool {
        let Grant::Waiting(budget) = &self.grant else { return true; };
        if self.abandoned() {
            self.grant = Grant::Declined;
            return true;
        }
        // An unavailable team must not starve a runnable single seat.
        let requested = self.width(running);
        assert!(requested != 0, "claim requires a runnable seat");
        let team = (requested > 1).then(|| budget.reserve(requested).ok()).flatten();
        if let Some(permit) = team {
            self.grant = Grant::Paid(permit, requested);
            return true;
        }
        self.grant = match budget.reserve(1) {
            Ok(permit) => Grant::Paid(permit, 1),
            Err(OptionalWorkerRefusal::Unconfigured) => Grant::Declined,
            Err(_) => return false,
        };
        true
    }

    pub(super) fn activate(&mut self) -> Option<Executor> {
        match std::mem::replace(&mut self.grant, Grant::Declined) {
            Grant::Idle(executor) => Some(executor),
            Grant::Paid(permit, width) => Executor::start_paid("compute", width, permit),
            Grant::Declined => None,
            Grant::Waiting(_) => unreachable!("queued work has no execution grant"),
        }
    }

    pub(super) fn decline(self) {
        // Dropping captures can run user destructors; keep the controller
        // intact and publish exactly one terminal error on failure to start.
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| (self.run)(0))) {
            discard_panic(payload);
        }
    }

    pub(super) fn start(self, executor: &Executor, inner: &Arc<WarmInner>, seats: usize) -> Running {
        let Self { name, dispatches, run, .. } = self;
        let finished = Arc::new(Mutex::new(None));
        let job = Running { name, seats, finished: Arc::clone(&finished) };
        let inner = Arc::clone(inner);
        executor.pool.as_ref().expect("funded primitive executor").spawn(move || {
            let start = std::time::Instant::now();
            dispatches.fetch_add(1, Ordering::Relaxed);
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| run(seats))) {
                // Cancellation can leave the result's destructor on this
                // worker. Even a bad destructor must not strand the seat.
                discard_panic(payload);
            }
            let end = std::time::Instant::now();
            // Publish under the same bank mutex used with the condvar, so
            // the controller never misses an available seat or retirement.
            let _state = inner.state.lock().unwrap();
            *finished.lock().unwrap() = Some((start, end));
            inner.changed.notify_one();
        });
        job
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker_budget::WorkerBudget;
    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    use std::time::{Duration, Instant};

    fn take<T>(compute: &mut Computation<T>) -> io::Result<T> {
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(value) = compute.poll()? { return Ok(value); }
            assert!(Instant::now() < until, "no terminal compute result");
            let fd = compute.readiness();
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            poll(&mut fds, Some(&Timespec { tv_sec: 0, tv_nsec: 10_000_000 })).unwrap();
        }
    }

    #[test]
    fn terminal_result_is_collected_once() {
        let count = Arc::new(AtomicUsize::new(0));
        let mut compute = Computation::new(ResultSlot::take(&count, 1).unwrap()).unwrap();
        assert_eq!(compute.poll().unwrap(), None);
        compute.completion.return_once(Ok(7));
        assert_eq!(take(&mut compute).unwrap(), 7);
        assert_eq!(compute.poll().unwrap(), None);
        let fd = compute.readiness();
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        assert_eq!(poll(&mut fds, Some(&Timespec { tv_sec: 0, tv_nsec: 0 })).unwrap(), 0);
        drop(compute);
        assert_eq!(count.load(Ordering::Acquire), 0);
    }

    #[test]
    #[ignore = "requires root to create a trusted Linux host-slot policy"]
    fn prepaid_return_runs_with_all_ordinary_slots_and_bytes_held() {
        use std::os::fd::AsRawFd;
        use super::super::MIN_BYTES;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("limit"), "2").unwrap();
        for index in 0..2 {
            std::fs::File::create(dir.path().join(format!("slot-{index}"))).unwrap();
        }
        let budget = WorkerBudget::new(Some(2)).with_node_slots(dir.path()).unwrap();
        let blocker = budget.reserve_optional().unwrap();
        let seat = budget.prepare_verify(MIN_BYTES).unwrap().expect("before media post");
        let original_fd = seat.wake.as_ref().unwrap().as_raw_fd();
        let mut ordinary = Vec::new();
        for _ in 0..8 {
            let ComputeOutcome::Pending(job) = budget.schedule_compute(ComputeKind::Decode, MIN_BYTES, 1024 * 1024, 1, || 1)
                .unwrap() else { panic!("expected a queued decoder"); };
            ordinary.push(job);
        }
        let full = budget.schedule_compute(ComputeKind::Verify, MIN_BYTES, MIN_BYTES, 1, || 0);
        assert!(matches!(full, Err(err) if err.raw_os_error() == Some(Errno::NOBUFS.raw_os_error())));
        let ComputeOutcome::Pending(mut checked) = budget.verify_return(Some(seat), MIN_BYTES, || 7)
            .unwrap() else { panic!("a prepaid return must not retry or inline"); };
        assert_eq!(checked.readiness().as_raw_fd(), original_fd);
        assert_eq!(checked.poll().unwrap(), None, "no optional execution seat yet");
        drop(blocker);
        assert_eq!(take(&mut checked).unwrap(), 7);
        assert_eq!(checked.poll().unwrap(), None);
        let still_full = budget.schedule_compute(ComputeKind::Decode, MIN_BYTES, MIN_BYTES, 1, || 0);
        assert!(matches!(still_full, Err(err) if err.raw_os_error() == Some(Errno::NOBUFS.raw_os_error())));
        drop(ordinary);
    }

    #[test]
    fn gang_width_is_bounded_by_live_lane_credit_and_occupancy() {
        let count = Arc::new(AtomicUsize::new(0));
        let compute = Computation::new(ResultSlot::take(&count, 1).unwrap()).unwrap();
        let job = compute.dispatch_windows("encode", Grant::Declined, 3, 3,
            Arc::new(AtomicU64::new(0)), |seats| seats);
        assert_eq!(job.seats_in(3, 0, 3), 0);
        assert_eq!(job.seats_in(3, 0, 2), 1);
        assert_eq!(job.seats_in(3, 1, 0), 1);
        assert_eq!(job.seats_in(4, 0, 0), 1);
        assert_eq!(job.seats_in(3, 0, 0), 3);
    }

    #[test]
    #[ignore = "requires root to create a trusted Linux host-slot policy"]
    fn complete_encoder_owns_warm_team_until_its_single_return() {
        use super::super::{IdleGang, MIN_BYTES};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("limit"), "3").unwrap();
        for index in 0..3 {
            std::fs::File::create(dir.path().join(format!("slot-{index}"))).unwrap();
        }
        let budget = WorkerBudget::new(Some(3)).with_node_slots(dir.path()).unwrap();
        let pools = budget.primitives().unwrap();
        let mut executor = Executor::start(&budget, "encoder-team-regression", 2).unwrap();
        let ids: Vec<_> = executor.threads.iter().map(|thread| thread.thread().id()).collect();
        // Prepay the entire optional capacity before submitting the job.
        let expires = Instant::now() + Duration::from_secs(3);
        executor.started = Some(expires);
        {
            let mut state = pools.warm.inner.state.lock().unwrap();
            state.idle = Some(IdleGang { executor, expires });
            state.wake_by = Some(expires);
        }
        let (entered, observe) = std::sync::mpsc::channel();
        let (release, parked) = std::sync::mpsc::channel();
        let ComputeOutcome::Pending(mut first) = budget.schedule_encoding(MIN_BYTES, MIN_BYTES, 2, 2, move |seats| {
            entered.send((seats, rayon::current_num_threads(), std::thread::current().id())).unwrap();
            parked.recv().unwrap();
            seats
        }).unwrap() else { panic!("expected a scheduled encoder team"); };
        let (seats, width, worker) = observe.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!((seats, width), (2, 2));
        assert!(ids.contains(&worker), "the paid warm gang was not reused");
        let ComputeOutcome::Pending(mut next) = budget.schedule_encoding(MIN_BYTES, MIN_BYTES, 2, 2, |seats| seats)
            .unwrap() else { panic!("expected a queued encoder"); };
        assert_eq!(next.poll().unwrap(), None);
        release.send(()).unwrap();
        assert_eq!(take(&mut first).unwrap(), 2);
        assert_eq!(first.poll().unwrap(), None);
        assert_eq!(take(&mut next).unwrap(), 2);
        assert_eq!(next.poll().unwrap(), None);
    }

    #[test]
    #[ignore = "requires root to create a trusted Linux host-slot policy"]
    fn owned_queue_reuses_borrowed_seats_and_skips_a_capped_kind() {
        use super::super::{IdleGang, MIN_BYTES};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("limit"), "3").unwrap();
        for index in 0..3 {
            std::fs::File::create(dir.path().join(format!("slot-{index}"))).unwrap();
        }
        let budget = WorkerBudget::new(Some(3)).with_node_slots(dir.path()).unwrap();
        let pools = budget.primitives().unwrap();
        let mut executor = Executor::start(&budget, "seat-regression", 2).unwrap();
        let ids: Vec<_> = executor.threads.iter().map(|thread| thread.thread().id()).collect();
        // Hold the existing gang stable across test synchronization. The
        // real age/pressure policy is independent of this seat fixture.
        let expires = Instant::now() + Duration::from_secs(3);
        executor.started = Some(expires);
        {
            let mut state = pools.warm.inner.state.lock().unwrap();
            state.idle = Some(IdleGang { executor, expires });
            state.wake_by = Some(expires);
            // Make the first runnable set visible at once, as when a
            // borrowed gang returns into an existing owned backlog.
            state.reaping = true;
        }
        let (entered, observe) = std::sync::mpsc::channel();
        let (release, parked) = std::sync::mpsc::channel();
        let ComputeOutcome::Pending(mut first) = budget.schedule_compute(ComputeKind::Encode, MIN_BYTES, MIN_BYTES, 1, move || {
            let id = std::thread::current().id();
            entered.send(id).unwrap();
            parked.recv().unwrap();
            id
        }).unwrap() else { panic!("expected a scheduled encoder"); };
        let identity = || std::thread::current().id();
        let ComputeOutcome::Pending(mut later) = budget.schedule_compute(ComputeKind::Encode, MIN_BYTES, MIN_BYTES, 1, identity)
            .unwrap() else { panic!("expected queued encoder"); };
        let ComputeOutcome::Pending(mut verify) = budget.schedule_compute(ComputeKind::Verify, MIN_BYTES, MIN_BYTES, 2, identity)
            .unwrap() else { panic!("expected a queued verifier"); };
        {
            let mut state = pools.warm.inner.state.lock().unwrap();
            state.reaping = false;
            assert!(pools.warm.start_reaper(&mut state));
        }
        let id = observe.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(ids.contains(&id));
        let verifying = take(&mut verify).unwrap();
        assert_ne!(id, verifying, "Verify made progress before Encode returned");
        assert!(ids.contains(&verifying));
        assert_eq!(later.poll().unwrap(), None, "Encode cap still applies within the gang");
        release.send(()).unwrap();
        assert_eq!(take(&mut first).unwrap(), id);
        assert!(ids.contains(&take(&mut later).unwrap()), "reuse the paid gang after terminal");
    }

    #[test]
    #[ignore = "requires root to create a trusted Linux host-slot policy"]
    fn dropped_consumer_keeps_real_node_debit_and_base_slot() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("limit"), "2").unwrap();
        for index in 0..2 {
            std::fs::File::create(dir.path().join(format!("slot-{index}"))).unwrap();
        }
        let budget = || WorkerBudget::new(Some(2)).with_node_slots(dir.path()).unwrap();
        let owner = budget();
        let peer = budget();
        let (entered, wait) = std::sync::mpsc::channel();
        let (release, parked) = std::sync::mpsc::channel();
        let compute = owner.try_compute(ComputeKind::Verify, super::super::MIN_BYTES, move || {
            entered.send(()).unwrap();
            parked.recv().unwrap();
        }).ok().expect("funded verification");
        wait.recv_timeout(Duration::from_secs(3)).unwrap();
        drop(compute);
        drop(owner);
        assert!(peer.reserve_optional().is_err());
        assert!(peer.try_reserve(1).is_some());
        release.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        while peer.reserve_optional().is_err() {
            assert!(Instant::now() < until, "joined worker did not return the node debit");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
