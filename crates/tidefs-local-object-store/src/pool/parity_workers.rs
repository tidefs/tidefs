// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::sync::Mutex;
use std::thread;

use crate::worker_budget::WorkerBudget;
use tidefs_erasure_coding::StripeConfig;

const MAX_WORKERS: usize = 8;

#[derive(Debug)]
pub(super) struct ParityWorkers {
    available: usize,
    budget: WorkerBudget,
    pool_cap: usize,
    node_cap: usize,
    lane: Mutex<()>,
}

impl Default for ParityWorkers {
    fn default() -> Self {
        Self {
            available: thread::available_parallelism().map_or(1, usize::from),
            pool_cap: 2,
            budget: WorkerBudget::default(),
            node_cap: MAX_WORKERS,
            lane: Mutex::default(),
        }
    }
}

impl ParityWorkers {
    pub(super) fn with_budget(budget: WorkerBudget) -> Self {
        Self { budget, ..Self::default() }
    }

    fn ceiling(&self) -> usize {
        self.budget.limit(self.available.min(self.pool_cap).min(self.node_cap))
    }

    pub(super) fn set_pool_cap(&mut self, cap: u64) {
        self.pool_cap = cap.min(MAX_WORKERS as u64) as usize;
    }

    pub(super) fn set_node_cap(&mut self, cap: Option<u8>) {
        self.node_cap = cap.map_or(MAX_WORKERS, usize::from).min(MAX_WORKERS);
    }

    pub(super) fn run<T>(
        &self,
        stripe: &StripeConfig,
        output_rows: usize,
        f: impl FnOnce(Option<&rayon::ThreadPool>) -> T,
    ) -> T {
        let Some(pools) = self.budget.primitives() else { return f(None) };
        self.dispatch(&pools.generate, "parity", stripe, output_rows, f)
    }

    pub(super) fn reconstruct<T>(
        &self,
        stripe: &StripeConfig,
        output_rows: usize,
        f: impl FnOnce(Option<&rayon::ThreadPool>) -> T,
    ) -> T {
        let Some(pools) = self.budget.primitives() else { return f(None) };
        self.dispatch(&pools.reconstruct, "rebuild", stripe, output_rows, f)
    }

    fn ready_width(&self, stripe: &StripeConfig, output_rows: usize) -> usize {
        // Healthy reads never reach this method; small metadata doesn't
        // compete with eligible data stripes or trigger worker churn.
        if self.ceiling() < 2
            || stripe.shard_len < 32 * 1024
            || stripe.data_shards.saturating_mul(stripe.shard_len) < 128 * 1024
        {
            return 0;
        }
        let windows = stripe.shard_len.div_ceil(tidefs_erasure_coding::PARITY_WINDOW_BYTES);
        windows.saturating_mul(output_rows).div_ceil(2).min(self.ceiling())
    }

    fn dispatch<T>(
        &self,
        workers: &crate::primitives::Lane,
        name: &'static str,
        stripe: &StripeConfig,
        output_rows: usize,
        f: impl FnOnce(Option<&rayon::ThreadPool>) -> T,
    ) -> T {
        let target = self.budget.optional_width(self.ready_width(stripe, output_rows));
        if target < 2 { return f(None); }
        let Ok(_turn) = self.lane.try_lock() else { return f(None) };
        // This gate admits one parity gang across both directions. Nothing
        // lives between stripes, so a preceding wide request buys no slots.
        workers.stripe(&self.budget, name, target, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_width_tracks_demand_without_spawning_on_an_unconfigured_pool() {
        let mut workers = ParityWorkers { available: 8, ..ParityWorkers::default() };
        let stripe = StripeConfig { data_shards: 3, parity_shards: 2, shard_len: 43_691 };
        let count = |lane: Option<&rayon::ThreadPool>| lane.map_or(0, |p| p.current_num_threads());
        assert_eq!(workers.ready_width(&stripe, 2), 2);
        workers.set_pool_cap(8);
        workers.set_node_cap(Some(4));
        assert_eq!(workers.ready_width(&stripe, 2), 3);
        assert_eq!(workers.ready_width(&stripe, 3), 4);
        assert_eq!(workers.ready_width(&stripe, 1), 2);
        assert_eq!(workers.run(&stripe, 3, count), 0);
        assert_eq!(workers.reconstruct(&stripe, 3, count), 0);
        workers.set_pool_cap(1);
        assert_eq!(workers.ready_width(&stripe, 3), 0);
        workers.set_pool_cap(8);
        workers.set_node_cap(Some(3));
        assert_eq!(workers.ready_width(&stripe, 3), 3);
    }
}
