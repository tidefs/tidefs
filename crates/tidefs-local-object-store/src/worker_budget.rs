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
            pool.active.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |active| {
                active.checked_add(count).filter(|&next| next <= pool.cap)
            }).ok()?;
            permit.pool = Some((Arc::clone(pool), count));
        }
        #[cfg(target_os = "linux")]
        if let Some(node) = &self.node {
            permit.node = Some((Arc::clone(node), node.try_reserve(count)?));
        }
        Some(permit)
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
}
