// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Shared admission for concurrent extra workers, not an executor. A failed
/// reservation leaves the caller free to run its own batch inline.
#[derive(Clone, Debug, Default)]
pub struct WorkerBudget {
    pool: Option<Arc<Budget>>,
    // This field is for a host-only consumer with no Pool identity.
    #[cfg(target_os = "linux")]
    node: Option<Arc<node::SlotSet>>,
}

#[cfg(target_os = "linux")]
mod node;
#[cfg(target_os = "linux")]
pub use crate::primitives::owned::{Computation, ComputeKind, ComputeOutcome};

/// One pre-issued decoder completion for a hosted read. The caller must
/// already own the compressed-frame debit and the decoded output space.
#[cfg(target_os = "linux")]
#[must_use]
pub struct DecodeReturn(Option<crate::primitives::ReturnSeat>);

#[derive(Debug)]
struct Budget {
    #[cfg(target_os = "linux")]
    scrub_verified: AtomicUsize,
    #[cfg(target_os = "linux")]
    host: std::sync::OnceLock<HostBinding>,
    cap: usize,
    active: Arc<AtomicUsize>,
    #[cfg(target_os = "linux")]
    ports: Arc<AtomicUsize>,
    ordinary: Arc<AtomicUsize>,
    #[cfg(target_os = "linux")]
    foreground: [AtomicUsize; 3],
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
enum HostBinding {
    Absent,
    Broken(std::io::Error),
    Bound {
        node: Arc<node::SlotSet>,
        primitives: Option<Box<crate::primitives::Pools>>,
    },
}

#[cfg(target_os = "linux")]
impl HostBinding {
    fn new(opened: std::io::Result<Option<node::SlotSet>>, cap: usize) -> Self {
        match opened {
            Ok(None) => Self::Absent,
            Err(error) => Self::Broken(error),
            Ok(Some(node)) => Self::Bound {
                primitives: (cap.min(node.len()) >= 2)
                    .then(|| Box::new(crate::primitives::Pools::default())),
                node: Arc::new(node),
            },
        }
    }
}

impl Budget {
    fn try_debit(ledger: &Arc<AtomicUsize>, count: usize, cap: usize) -> Option<(Arc<AtomicUsize>, usize)> {
        ledger.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |active| {
            active.checked_add(count).filter(|&next| next <= cap)
        }).ok()?;
        Some((Arc::clone(ledger), count))
    }

    fn try_reserve(&self, count: usize, cap: usize) -> Option<(Arc<AtomicUsize>, usize)> {
        Self::try_debit(&self.active, count, cap)
    }
}

/// The first admission check that refused an optional worker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OptionalWorkerRefusal {
    /// Both Pool and Linux host limits must be configured and usable.
    Unconfigured,
    /// The Pool cannot admit another optional worker and keep headroom.
    PoolCredit,
    /// No eligible host slot could be acquired.
    HostCredit,
}

/// Keep this reservation until the admitted work has joined.
#[must_use]
pub struct WorkerPermit {
    // A cached executor must not keep the Pool that owns its cache alive.
    pool: Option<(Arc<AtomicUsize>, usize)>,
    ordinary: Option<Arc<AtomicUsize>>,
    #[cfg(target_os = "linux")]
    node: Option<(Arc<node::SlotSet>, u32)>,
}

impl WorkerBudget {
    /// One point per verified hosted observation, not per receipt leg.
    #[cfg(target_os = "linux")]
    pub(crate) fn observe_host_scrub(&self) {
        if let Some(pool) = &self.pool {
            pool.scrub_verified.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[cfg(target_os = "linux")]
    pub fn hosted_scrub_observations(&self) -> Option<usize> {
        self.pool.as_ref().map(|pool| pool.scrub_verified.load(Ordering::Relaxed))
    }

    pub const MAX_WORKERS: u8 = 32;

    #[cfg(target_os = "linux")]
    const HOST_SLOTS: &'static str = "/run/tidefs/worker-slots";

    pub const fn unlimited() -> Self {
        Self {
            pool: None,
            #[cfg(target_os = "linux")]
            node: None,
        }
    }

    pub fn new(cap: Option<u8>) -> Self {
        let pool = cap.map(|cap| Arc::new(Budget {
            cap: usize::from(cap.min(Self::MAX_WORKERS)),
            #[cfg(target_os = "linux")]
            scrub_verified: AtomicUsize::new(0),
            #[cfg(target_os = "linux")]
            host: std::sync::OnceLock::new(),
            active: Arc::new(AtomicUsize::new(0)),
            #[cfg(target_os = "linux")]
            ports: Arc::new(AtomicUsize::new(0)),
            ordinary: Arc::new(AtomicUsize::new(0)),
            #[cfg(target_os = "linux")]
            foreground: std::array::from_fn(|_| AtomicUsize::new(0)),
        }));
        Self { pool, ..Self::unlimited() }
    }

    /// Construct once at import startup, before publishing any clones.
    /// A valid explicit host policy always wins, including a zero limit.
    /// Absent policy uses the same private slots as the host I/O provider.
    /// A broken policy or unavailable roster never enables extra workers.
    pub fn for_mounted(cap: Option<u8>) -> Self {
        #[cfg(target_os = "linux")]
        {
            let cpus = std::thread::available_parallelism().map_or(1, usize::from);
            let automatic = cpus.saturating_sub(1).min(usize::from(Self::MAX_WORKERS));
            let roster = node::SlotSet::open(std::path::Path::new(Self::HOST_SLOTS)).and_then(|policy| {
                match policy {
                    Some(node) => Ok(node),
                    None => node::SlotSet::automatic(crate::host_io::worker_directory()?, automatic),
                }
            });
            let node = match roster {
                Ok(node) => node,
                Err(error) => {
                    eprintln!("worker admission: {error}; disabling additional workers");
                    return Self::new(Some(0));
                }
            };
            let limit = cap.map_or(cpus, usize::from).min(node.len());
            let budget = Self::new(Some(limit as u8));
            if let Some(pool) = &budget.pool {
                pool.host.get_or_init(|| HostBinding::new(Ok(Some(node)), limit));
            }
            budget
        }
        #[cfg(not(target_os = "linux"))]
        Self::new(cap)
    }

    /// Join the configured host roster before the first worker debit.
    /// Every existing Pool clone sees the same attachment and demand.
    #[cfg(target_os = "linux")]
    pub fn with_host_slots(self) -> Self {
        match self.attach_host_slots(std::path::Path::new(Self::HOST_SLOTS)) {
            Ok(budget) => budget,
            Err(error) => {
                eprintln!("worker admission: {}: {error}; using inline work", Self::HOST_SLOTS);
                // Pool clones already see Broken. A host-only consumer
                // has no Pool identity in which to record the failure.
                if self.pool.is_some() { self } else { Self::new(Some(0)) }
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn attach_host_slots(&self, directory: &std::path::Path) -> std::io::Result<Self> {
        if let Some(pool) = &self.pool {
            let host = pool.host.get_or_init(|| HostBinding::new(node::SlotSet::open(directory), pool.cap));
            if let HostBinding::Broken(error) = host {
                return Err(std::io::Error::other(error.to_string()));
            }
            return Ok(self.clone());
        }
        let mut attached = self.clone();
        if attached.node.is_none() {
            attached.node = node::SlotSet::open(directory)?.map(Arc::new);
        }
        Ok(attached)
    }

    #[cfg(all(target_os = "linux", test))]
    pub(crate) fn with_node_slots(self, directory: &std::path::Path) -> std::io::Result<Self> {
        self.attach_host_slots(directory)
    }

    #[cfg(target_os = "linux")]
    fn host_binding(&self) -> Option<&HostBinding> { self.pool.as_ref()?.host.get() }

    #[cfg(target_os = "linux")]
    fn node(&self) -> Option<&Arc<node::SlotSet>> {
        match self.host_binding() {
            Some(HostBinding::Bound { node, .. }) => Some(node),
            _ => self.node.as_ref(),
        }
    }

    pub fn limit(&self, desired: usize) -> usize {
        let capped = self.pool.as_ref().map_or(desired, |pool| desired.min(pool.cap));
        #[cfg(target_os = "linux")]
        if matches!(self.host_binding(), Some(HostBinding::Broken(_))) { return 0; }
        #[cfg(target_os = "linux")]
        if let Some(node) = self.node() {
            return capped.min(node.len());
        }
        capped
    }

    pub fn try_reserve(&self, count: usize) -> Option<WorkerPermit> {
        if let Some(permit) = self.try_reserve_once(count) { return Some(permit); }
        if count == 0 || count > self.limit(count) || !self.yield_idle_batch() { return None; }
        self.try_reserve_once(count)
    }

    pub(crate) fn ordinary_workers(&self) -> usize {
        self.pool.as_ref().map_or(0, |pool| pool.ordinary.load(Ordering::Acquire))
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn host_foreground_posted(&self, lane: usize) {
        if let Some(pool) = &self.pool { pool.foreground[lane].fetch_add(1, Ordering::Release); }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn host_foreground_settled(&self, lane: usize) {
        if let Some(pool) = &self.pool { pool.foreground[lane].fetch_sub(1, Ordering::Release); }
    }

    // A snapshot, not an admission credit. The separate atomic samples
    // need not represent a single instant across all three lanes.
    pub(crate) fn posted_foreground(&self) -> [usize; 3] {
        #[cfg(target_os = "linux")]
        if let Some(pool) = &self.pool {
            return std::array::from_fn(|lane| pool.foreground[lane].load(Ordering::Acquire));
        }
        [0; 3]
    }

    pub(crate) fn primitive_pressure(&self) -> bool {
        let posted = self.posted_foreground().into_iter().sum::<usize>();
        posted >= 2 || (posted != 0 && self.ordinary_workers() != 0)
    }

    pub(crate) fn primitive_should_retire(&self) -> bool {
        self.ordinary_workers() != 0 || self.primitive_pressure()
    }

    fn yield_idle_batch(&self) -> bool {
        // Never join an executor from work inside a Rayon scheduler.
        rayon::current_thread_index().is_none()
            && self.primitives().is_some_and(|pools| pools.yield_idle_batch())
    }

    /// One extra port of a mounted Pool. This is a submission credit, not
    /// permission to run on the node. The host provider separately pays for
    /// *execution*, including concurrent first ports of distinct imports.
    /// Never wait for a primitive gang to terminate in the dispatch loop.
    #[cfg(target_os = "linux")]
    pub(crate) fn try_reserve_port(&self) -> Option<WorkerPermit> {
        let cap = self.limit(usize::from(Self::MAX_WORKERS));
        if cap == 0 { return None; }
        let mut permit = WorkerPermit { pool: None, ordinary: None, node: None };
        if let Some(pool) = &self.pool {
            // A port is never a worker grant. Bound distinct live
            // submissions at the effective Pool/node width nevertheless.
            let Some(debit) = Budget::try_debit(&pool.ports, 1, cap) else {
                // The live I/O submitter never joins a CPU worker.
                if let Some(pools) = self.primitives() { pools.port_refused(); }
                return None;
            };
            permit.pool = Some(debit);
            pool.ordinary.fetch_add(1, Ordering::Release);
            permit.ordinary = Some(Arc::clone(&pool.ordinary));
        }
        Some(permit)
    }

    fn try_reserve_once(&self, count: usize) -> Option<WorkerPermit> {
        #[cfg(target_os = "linux")]
        if count != 0 && matches!(self.host_binding(), Some(HostBinding::Broken(_))) { return None; }
        let mut permit = WorkerPermit {
            pool: None,
            ordinary: None,
            #[cfg(target_os = "linux")]
            node: None,
        };
        if let Some(pool) = &self.pool {
            permit.pool = Some(pool.try_reserve(count, pool.cap)?);
        }
        #[cfg(target_os = "linux")]
        if let Some(node) = self.node() {
            permit.node = Some((Arc::clone(node), node.try_reserve(count)?));
        }
        if let Some(pool) = &self.pool {
            pool.ordinary.fetch_add(count, Ordering::Release);
            permit.ordinary = Some(Arc::clone(&pool.ordinary));
        }
        Some(permit)
    }

    /// Admit one optional worker without consuming the last Pool slot or
    /// the last slot of the configured Linux host roster. Both limits must
    /// exist. On refusal, defer rather than run inline. Keep the permit
    /// until the work has terminated and been collected.
    pub fn try_reserve_optional(&self) -> Option<WorkerPermit> {
        self.reserve_optional().ok()
    }

    /// Attempt the same reservation, preserving the refusing scope for status.
    pub fn reserve_optional(&self) -> Result<WorkerPermit, OptionalWorkerRefusal> {
        self.reserve_optional_workers(1)
    }

    /// Static ceiling; acquisition still requires both live debits.
    pub(crate) fn optional_width(&self, desired: usize) -> usize {
        if self.primitives().is_none() { return 0; }
        desired.min(self.limit(usize::from(Self::MAX_WORKERS)).saturating_sub(1))
    }

    /// One Pool debit and one host mask for the whole gang. No partial spawn.
    pub(crate) fn reserve_optional_workers(&self, count: usize) -> Result<WorkerPermit, OptionalWorkerRefusal> {
        let result = self.reserve_optional_once(count);
        if matches!(&result, Err(OptionalWorkerRefusal::PoolCredit | OptionalWorkerRefusal::HostCredit))
            && count != 0 && self.optional_width(count) == count && self.yield_idle_batch()
        {
            return self.reserve_optional_once(count);
        }
        result
    }

    pub(crate) fn reserve_optional_once(&self, count: usize) -> Result<WorkerPermit, OptionalWorkerRefusal> {
        #[cfg(target_os = "linux")]
        {
            use OptionalWorkerRefusal::{HostCredit, PoolCredit, Unconfigured};
            let pool = self.pool.as_ref().ok_or(Unconfigured)?;
            let node = self.node().ok_or(Unconfigured)?;
            if count == 0 { return Err(PoolCredit); }
            let cap = pool.cap.checked_sub(1).ok_or(PoolCredit)?;
            let mut permit = WorkerPermit {
                pool: Some(pool.try_reserve(count, cap).ok_or(PoolCredit)?),
                ordinary: None,
                node: None,
            };
            permit.node = Some((Arc::clone(node), node.try_reserve_optional(count).ok_or(HostCredit)?));
            Ok(permit)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = count;
            Err(OptionalWorkerRefusal::Unconfigured)
        }
    }
}

/// A queued unit does not retain the imported budget just to acquire a
/// future worker. The used worker permit keeps its own ledgers through join.
#[cfg(target_os = "linux")]
pub(crate) struct ComputeBudget(std::sync::Weak<Budget>);

#[cfg(target_os = "linux")]
impl ComputeBudget {
    pub(crate) fn reserve(&self, width: usize) -> Result<WorkerPermit, OptionalWorkerRefusal> {
        let pool = self.0.upgrade().ok_or(OptionalWorkerRefusal::Unconfigured)?;
        WorkerBudget { pool: Some(pool), node: None }.reserve_optional_once(width)
    }
}

impl WorkerBudget {
    /// Try to dispatch one bounded, owned unit through this mounted Pool's
    /// existing primitive bank. Below the shared small-work threshold, from a
    /// Rayon worker, or without live Pool and node headroom, return the
    /// untouched closure. Only pre-admission refusal allows inline execution.
    ///
    /// `bytes` describes work size for dispatch, not a byte grant. The closure
    /// must own any existing lane, input, and workspace charges; returned data
    /// retains any charges it still needs. The bank separately bounds work in
    /// flight by worker grants and pending results by the Pool's worker ceiling.
    /// After acceptance, even cancellation cannot retract the computation.
    #[cfg(target_os = "linux")]
    pub fn try_compute<T: Send + 'static, J: FnOnce() -> T + Send + 'static>(
        &self, kind: ComputeKind, bytes: usize, work: J,
    ) -> Result<Computation<T>, J> {
        let Some(pools) = self.primitives() else { return Err(work); };
        pools.try_compute(self, kind, bytes, work)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn prepare_verify(&self, bytes: usize) -> std::io::Result<Option<crate::primitives::VerifySeat>> {
        if bytes < crate::primitives::MIN_BYTES { return Ok(None); }
        self.primitives().map(|bank| bank.prepare_verify()).transpose()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn verify_return<T: Send + 'static, J: FnOnce() -> T + Send + 'static>(
        &self, seat: Option<crate::primitives::VerifySeat>, bytes: usize, work: J,
    ) -> std::io::Result<ComputeOutcome<T>> {
        // If collecting inside an already-paid worker, don't queue a job
        // that could await that same seat. This is decided at collection,
        // not at media post, which may run on a different carrier.
        if rayon::current_thread_index().is_some() {
            drop(seat);
            return Ok(ComputeOutcome::Inline(work()));
        }
        let Some(seat) = seat else {
            if bytes >= crate::primitives::MIN_BYTES && self.primitives().is_some() {
                return Err(std::io::Error::other("large frame returned without a verification seat"));
            }
            return Ok(ComputeOutcome::Inline(work()));
        };
        self.schedule_return(seat, work)
    }

    /// Admit a possible decode before lending a member descriptor. A serial
    /// policy or small decode retains the existing inline decision. The
    /// frame and decoded bytes are paid separately by the hosted read.
    #[cfg(target_os = "linux")]
    pub fn prepare_decode_return(&self, bytes: usize) -> std::io::Result<DecodeReturn> {
        if bytes < crate::primitives::MIN_BYTES || rayon::current_thread_index().is_some() {
            return Ok(DecodeReturn(None));
        }
        let Some(pools) = self.primitives() else { return Ok(DecodeReturn(None)); };
        let cap = self.limit(usize::from(Self::MAX_WORKERS));
        pools.prepare_decode_return(cap).map(|seat| DecodeReturn(Some(seat)))
    }

    #[cfg(target_os = "linux")]
    pub fn decode_return<T: Send + 'static, J: FnOnce() -> T + Send + 'static>(
        &self, return_slot: DecodeReturn, work: J,
    ) -> std::io::Result<ComputeOutcome<T>> {
        match return_slot.0 {
            Some(seat) => self.schedule_return(seat, work),
            None => Ok(ComputeOutcome::Inline(work())),
        }
    }

    #[cfg(target_os = "linux")]
    fn schedule_return<T: Send + 'static, J: FnOnce() -> T + Send + 'static>(
        &self, seat: crate::primitives::ReturnSeat, work: J,
    ) -> std::io::Result<ComputeOutcome<T>> {
        let pools = self.primitives().ok_or_else(|| std::io::Error::other("lost compute bank"))?;
        let pool = self.pool.as_ref().expect("return from a mounted budget");
        pools.schedule_return(ComputeBudget(Arc::downgrade(pool)), seat, work).map(ComputeOutcome::Pending)
    }

    /// Schedule one bounded continuation. Only small units, a serial Pool
    /// policy, or an already admitted Rayon worker execute inline. A queued
    /// unit owns its captures; `resident_bytes` includes input and output
    /// at their peak, in addition to the original lane's authority/charges.
    /// `parallel_limit` limits running owned units of this kind in the Pool.
    #[cfg(target_os = "linux")]
    pub fn schedule_compute<T: Send + 'static, J: FnOnce() -> T + Send + 'static>(
        &self, kind: ComputeKind, bytes: usize, resident_bytes: usize, parallel_limit: usize, work: J,
    ) -> std::io::Result<ComputeOutcome<T>> {
        self.schedule_team(kind, bytes, resident_bytes, parallel_limit, 1, move |_| work())
    }

    /// Run one immutable assembly. `work` receives the number of seats
    /// exclusively assigned to it, including the caller. It must join any
    /// independent windows in that same executor before returning.
    #[cfg(target_os = "linux")]
    pub fn schedule_encoding<T: Send + 'static, J: FnOnce(usize) -> T + Send + 'static>(
        &self, bytes: usize, resident_bytes: usize, parallel_limit: usize, width: usize, work: J,
    ) -> std::io::Result<ComputeOutcome<T>> {
        self.schedule_team(ComputeKind::Encode, bytes, resident_bytes, parallel_limit,
            self.optional_width(width.min(parallel_limit)).max(1), work)
    }

    #[cfg(target_os = "linux")]
    fn schedule_team<T: Send + 'static, J: FnOnce(usize) -> T + Send + 'static>(
        &self, kind: ComputeKind, bytes: usize, resident_bytes: usize, parallel_limit: usize,
        demand: usize, work: J,
    ) -> std::io::Result<ComputeOutcome<T>> {
        if bytes < crate::primitives::MIN_BYTES || parallel_limit == 0 || rayon::current_thread_index().is_some() {
            return Ok(ComputeOutcome::Inline(work(1)));
        }
        let Some(pools) = self.primitives() else {
            // No primitive bank is created under a serial or unconfigured
            // policy. This is not a worker or controller startup failure.
            return Ok(ComputeOutcome::Inline(work(1)));
        };
        let pool = self.pool.as_ref().expect("mounted budget has a Pool");
        let cap = self.limit(usize::from(Self::MAX_WORKERS));
        pools.schedule_compute(ComputeBudget(Arc::downgrade(pool)), kind, resident_bytes, parallel_limit, cap, demand, work)
            .map(ComputeOutcome::Pending)
    }

    // All process-local callers of this Pool use the same primitive lanes.
    // A permit from another Pool or roster cannot back a handoff.
    pub(crate) fn primitives(&self) -> Option<&crate::primitives::Pools> {
        #[cfg(target_os = "linux")]
        {
            match self.host_binding()? {
                HostBinding::Bound { primitives, .. } => primitives.as_deref(),
                _ => None,
            }
        }
        #[cfg(not(target_os = "linux"))]
        None
    }
}

impl Drop for WorkerPermit {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some((node, mask)) = &self.node {
            node.release(*mask);
        }
        if let Some((pool, count)) = &self.pool {
            if let Some(ordinary) = &self.ordinary {
                ordinary.fetch_sub(*count, Ordering::Release);
            }
            pool.fetch_sub(*count, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_is_shared_until_join_and_a_distinct_pool_is_independent() {
        let owner = WorkerBudget::new(Some(3));
        let child = owner.clone();
        let other_pool = WorkerBudget::new(Some(3));
        let read = child.try_reserve(2).unwrap();
        assert!(owner.try_reserve(2).is_none());
        assert!(other_pool.try_reserve(2).is_some());
        let parity = owner.try_reserve(1).unwrap();
        assert!(child.try_reserve(1).is_none());
        drop(read);
        assert!(owner.try_reserve(2).is_some());
        drop(parity);
        assert!(owner.try_reserve(3).is_some());
        assert!(WorkerBudget::new(Some(0)).try_reserve(2).is_none());
        assert!(WorkerBudget::default().try_reserve(4).is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn posted_base_ports_report_shared_demand_without_spending_pool_credit() {
        let budget = WorkerBudget::new(Some(2));
        let sibling = budget.clone();
        assert_eq!(budget.posted_foreground(), [0; 3]);
        sibling.host_foreground_posted(2); // WRITE_INPUT port zero.
        assert!(!budget.primitive_pressure());
        budget.host_foreground_posted(0); // READ port zero on the same Pool.
        assert_eq!(sibling.posted_foreground(), [1, 0, 1]);
        assert!(sibling.primitive_pressure());
        let ordinary = budget.try_reserve(2).expect("posted observations are not debits");
        sibling.host_foreground_settled(2);
        assert!(budget.primitive_pressure());
        budget.host_foreground_settled(0);
        assert!(!sibling.primitive_pressure());
        drop(ordinary);
        assert_eq!(sibling.posted_foreground(), [0; 3]);
    }

    #[test]
    fn optional_worker_requires_a_configured_host() {
        assert!(WorkerBudget::new(Some(2)).try_reserve_optional().is_none());
        assert!(WorkerBudget::unlimited().try_reserve_optional().is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires Linux root-owned automatic worker directory"]
    fn automatic_slots_share_the_last_slot_across_cpu_views() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let wide = super::node::SlotSet::automatic(root.path(), 5).unwrap();
        let narrow = super::node::SlotSet::automatic(root.path(), 2).unwrap();
        let paid = wide.try_reserve_optional(4).unwrap();
        assert_eq!(narrow.try_reserve_optional(1), None);
        let foreground = narrow.try_reserve(1).unwrap();
        assert_eq!(wide.try_reserve(1), None);
        narrow.release(foreground);
        wide.release(paid);
        assert!(narrow.try_reserve(2).is_some());
        assert!(!root.path().join("limit").exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires root to create a trusted Linux host-slot policy"]
    fn optional_worker_reserves_headroom_across_processes() {
        use std::{fs, process::Command};

        let dir = tempfile::tempdir().unwrap();
        let roster = |count: u8| {
            let path = dir.path().join(count.to_string());
            fs::create_dir(&path).unwrap();
            fs::write(path.join("limit"), count.to_string()).unwrap();
            for slot in 0..count {
                fs::File::create(path.join(format!("slot-{slot}"))).unwrap();
            }
            path
        };
        let restricted = roster(2);
        let owner = WorkerBudget::new(Some(4)).with_node_slots(&restricted).unwrap();
        // The extra submission ledger caps sockets at the effective
        // width (two), without charging execution or taking node locks.
        let submit = owner.try_reserve_port().unwrap();
        let all_node_slots = owner.try_reserve(2).unwrap();
        let last_submit = owner.try_reserve_port().unwrap();
        assert!(owner.try_reserve_port().is_none());
        drop((all_node_slots, submit, last_submit));
        let optional = owner.try_reserve_optional().unwrap();
        let probe = |expected| {
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "worker_budget::tests::optional_worker_process_probe"])
                .env("TIDEFS_TEST_OPTIONAL_WORKER_ROSTER", &restricted)
                .env("TIDEFS_TEST_OPTIONAL_WORKER_EXPECTED", expected)
                .status().unwrap();
            assert!(status.success());
        };
        probe("blocked");
        drop(optional);
        probe("admitted");
        assert!(owner.try_reserve(2).is_some());

        // The Pool refuses the last slot even when more optional host
        // slots exist. Clones contend for the same atomic counter.
        let roomy = roster(3);
        let owner = WorkerBudget::new(Some(2)).with_node_slots(&roomy).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let (a, b) = std::thread::scope(|scope| {
            let clone = owner.clone();
            let gate = &barrier;
            let a = scope.spawn(move || {
                gate.wait();
                clone.try_reserve_optional()
            });
            barrier.wait();
            let b = owner.try_reserve_optional();
            (a.join().unwrap(), b)
        });
        assert_ne!(a.is_some(), b.is_some());
        let foreground = owner.try_reserve(1).unwrap();
        assert!(owner.try_reserve(1).is_none());
        drop((a, b));
        // Foreground using the first Pool slot still denies optional work.
        assert!(owner.try_reserve_optional().is_none());
        drop(foreground);
        assert!(owner.try_reserve_optional().is_some());

        for cap in [None, Some(0), Some(1)] {
            let budget = WorkerBudget::new(cap).with_node_slots(&roomy).unwrap();
            assert!(budget.try_reserve_optional().is_none());
        }
        for count in [0, 1] {
            let budget = WorkerBudget::new(Some(4)).with_node_slots(&roster(count)).unwrap();
            assert!(budget.try_reserve_optional().is_none());
            assert_eq!(budget.limit(4), usize::from(count));
            assert_eq!(budget.try_reserve(1).is_some(), count == 1);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "subprocess for optional_worker_reserves_headroom_across_processes"]
    fn optional_worker_process_probe() {
        let Ok(roster) = std::env::var("TIDEFS_TEST_OPTIONAL_WORKER_ROSTER") else { return };
        let budget = WorkerBudget::new(Some(2)).with_node_slots(roster.as_ref()).unwrap();
        let optional = budget.try_reserve_optional();
        match std::env::var("TIDEFS_TEST_OPTIONAL_WORKER_EXPECTED").as_deref() {
            Ok("blocked") => {
                assert!(optional.is_none());
                // A failed host acquisition returns its Pool debit.
                assert_eq!(budget.pool.as_ref().unwrap().active.load(Ordering::Relaxed), 0);
            }
            Ok("admitted") => assert!(optional.is_some()),
            _ => panic!("missing probe expectation"),
        }
        let foreground = budget.try_reserve(1).expect("foreground-only host slot");
        assert!(budget.try_reserve(1).is_none());
        drop(foreground);
        drop(optional);
    }
}
