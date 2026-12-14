// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Shared admission for concurrent extra workers, not an executor. A failed
/// reservation leaves the caller free to run its own batch inline.
#[derive(Clone, Debug, Default)]
pub struct WorkerBudget {
    pool: Option<Arc<Budget>>,
    #[cfg(target_os = "linux")]
    node: Option<Arc<node::SlotSet>>,
}

#[cfg(target_os = "linux")]
mod node;

#[derive(Debug)]
struct Budget {
    cap: usize,
    active: AtomicUsize,
}

impl Budget {
    fn try_reserve(self: &Arc<Self>, count: usize, cap: usize) -> Option<(Arc<Self>, usize)> {
        self.active.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |active| {
            active.checked_add(count).filter(|&next| next <= cap)
        }).ok()?;
        Some((Arc::clone(self), count))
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
    pool: Option<(Arc<Budget>, usize)>,
    #[cfg(target_os = "linux")]
    node: Option<(Arc<node::SlotSet>, u32)>,
}

impl WorkerBudget {
    pub const MAX_WORKERS: u8 = 32;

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
            active: AtomicUsize::new(0),
        }));
        Self { pool, ..Self::unlimited() }
    }

    /// Join the fixed host slot set if an administrator has configured it.
    /// A broken configured set must not be treated as an unlimited budget.
    #[cfg(target_os = "linux")]
    pub fn with_host_slots(self) -> Self {
        match self.with_node_slots(std::path::Path::new("/run/tidefs/worker-slots")) {
            Ok(budget) => budget,
            Err(error) => {
                eprintln!("worker admission: /run/tidefs/worker-slots: {error}; using inline work");
                Self::new(Some(0))
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn with_node_slots(mut self, directory: &std::path::Path) -> std::io::Result<Self> {
        self.node = node::SlotSet::open(directory)?.map(Arc::new);
        Ok(self)
    }

    pub fn limit(&self, desired: usize) -> usize {
        let capped = self.pool.as_ref().map_or(desired, |pool| desired.min(pool.cap));
        #[cfg(target_os = "linux")]
        if let Some(node) = &self.node {
            return capped.min(node.len());
        }
        capped
    }

    pub fn try_reserve(&self, count: usize) -> Option<WorkerPermit> {
        let mut permit = WorkerPermit {
            pool: None,
            #[cfg(target_os = "linux")]
            node: None,
        };
        if let Some(pool) = &self.pool {
            permit.pool = Some(pool.try_reserve(count, pool.cap)?);
        }
        #[cfg(target_os = "linux")]
        if let Some(node) = &self.node {
            permit.node = Some((Arc::clone(node), node.try_reserve(count)?));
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
        #[cfg(target_os = "linux")]
        {
            use OptionalWorkerRefusal::{HostCredit, PoolCredit, Unconfigured};
            let pool = self.pool.as_ref().ok_or(Unconfigured)?;
            let node = self.node.as_ref().ok_or(Unconfigured)?;
            let cap = pool.cap.checked_sub(1).ok_or(PoolCredit)?;
            let mut permit = WorkerPermit {
                pool: Some(pool.try_reserve(1, cap).ok_or(PoolCredit)?),
                node: None,
            };
            permit.node = Some((Arc::clone(node), node.try_reserve_optional().ok_or(HostCredit)?));
            Ok(permit)
        }
        #[cfg(not(target_os = "linux"))]
        Err(OptionalWorkerRefusal::Unconfigured)
    }
}

impl Drop for WorkerPermit {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some((node, mask)) = &self.node {
            node.release(*mask);
        }
        if let Some((pool, count)) = &self.pool {
            pool.active.fetch_sub(*count, Ordering::Relaxed);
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

    #[test]
    fn optional_worker_requires_a_configured_host() {
        assert!(WorkerBudget::new(Some(2)).try_reserve_optional().is_none());
        assert!(WorkerBudget::unlimited().try_reserve_optional().is_none());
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
