// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Shared admission for concurrent extra workers, not an executor. A failed
/// reservation leaves the caller free to run its own batch inline.
#[derive(Clone, Debug, Default)]
pub struct WorkerBudget(Option<Arc<Budget>>);

#[derive(Debug)]
struct Budget {
    cap: usize,
    active: AtomicUsize,
}

/// Keep this reservation until the admitted work has joined.
#[must_use]
pub struct WorkerPermit(Option<(Arc<Budget>, usize)>);

impl WorkerBudget {
    pub const MAX_WORKERS: u8 = 32;

    pub const fn unlimited() -> Self {
        Self(None)
    }

    pub fn new(cap: Option<u8>) -> Self {
        Self(cap.map(|cap| Arc::new(Budget {
            cap: usize::from(cap.min(Self::MAX_WORKERS)),
            active: AtomicUsize::new(0),
        })))
    }

    pub fn limit(&self, desired: usize) -> usize {
        self.0.as_ref().map_or(desired, |budget| desired.min(budget.cap))
    }

    pub fn try_reserve(&self, count: usize) -> Option<WorkerPermit> {
        let Some(budget) = &self.0 else {
            return Some(WorkerPermit(None));
        };
        budget.active.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |active| {
            active.checked_add(count).filter(|&next| next <= budget.cap)
        }).ok()?;
        Some(WorkerPermit(Some((Arc::clone(budget), count))))
    }
}

impl Drop for WorkerPermit {
    fn drop(&mut self) {
        if let Some((budget, count)) = &self.0 {
            budget.active.fetch_sub(*count, Ordering::Relaxed);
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
