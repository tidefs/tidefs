// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::sync::Mutex;
use std::thread::{self, JoinHandle};

use crate::worker_budget::WorkerBudget;
use tidefs_erasure_coding::StripeConfig;

const MAX_WORKERS: usize = 8;
const SHRINK_AFTER: u8 = 8;

#[derive(Debug)]
pub(super) struct ParityWorkers {
    available: usize,
    budget: WorkerBudget,
    pool_cap: usize,
    node_cap: usize,
    lane: Mutex<Lane>,
}

#[derive(Debug, Default)]
struct Lane {
    executor: Option<rayon::ThreadPool>,
    threads: Vec<JoinHandle<()>>,
    fewer_jobs: u8,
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
        self.enforce_ceiling();
    }

    pub(super) fn set_node_cap(&mut self, cap: Option<u8>) {
        self.node_cap = cap.map_or(MAX_WORKERS, usize::from).min(MAX_WORKERS);
        self.enforce_ceiling();
    }

    fn enforce_ceiling(&mut self) {
        let cap = self.ceiling();
        let lane = self.lane.get_mut().unwrap();
        if lane.threads.len() > cap {
            lane.stop();
        }
    }

    pub(super) fn run<T>(
        &self,
        stripe: &StripeConfig,
        output_rows: usize,
        f: impl FnOnce(Option<&rayon::ThreadPool>) -> T,
    ) -> T {
        // Healthy reads never reach this method; small metadata doesn't
        // compete with eligible data stripes or trigger worker churn.
        if self.ceiling() < 2
            || stripe.shard_len < 32 * 1024
            || stripe.data_shards.saturating_mul(stripe.shard_len) < 128 * 1024
        {
            return f(None);
        }
        let windows = stripe.shard_len.div_ceil(tidefs_erasure_coding::PARITY_WINDOW_BYTES);
        let ready = windows.saturating_mul(output_rows);
        let target = ready.div_ceil(2).min(self.ceiling());
        if target < 2 {
            return f(None);
        }
        let mut lane = self.lane.lock().unwrap();
        let live = lane.threads.len();
        let shrink = live > target && lane.fewer_jobs.saturating_add(1) == SHRINK_AFTER;
        let requested = if shrink { target } else { live.max(target) };
        // A refused exact reservation rolls back before the next probe.
        // Never install a wider executor than the slots this batch owns.
        let Some((width, _permit)) = (2..=requested)
            .rev()
            .find_map(|width| self.budget.try_reserve(width).map(|permit| (width, permit)))
        else {
            return f(None);
        };
        lane.fewer_jobs = if live > target { lane.fewer_jobs + 1 } else { 0 };
        if live != width {
            lane.resize(width);
        }
        // The job joins before this lane can change size. No worker
        // acquires this gate or enters the Pool.
        f(lane.executor.as_ref())
    }
}

impl Lane {
    fn resize(&mut self, target: usize) {
        self.stop();
        let result = rayon::ThreadPoolBuilder::new()
            .num_threads(target)
            .spawn_handler(|worker| {
                self.threads.push(
                    thread::Builder::new()
                        .name(format!("tidefs-parity-{}", worker.index()))
                        .spawn(|| worker.run())?,
                );
                Ok(())
            })
            .build();
        match result {
            Ok(pool) => self.executor = Some(pool),
            Err(_) => self.stop(),
        }
    }

    fn stop(&mut self) {
        drop(self.executor.take());
        for worker in self.threads.drain(..) {
            let _ = worker.join();
        }
        self.fewer_jobs = 0;
    }
}

impl Drop for Lane {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_workers_grow_and_shrink_with_demand_and_committed_caps() {
        let mut workers = ParityWorkers { available: 8, ..ParityWorkers::default() };
        let stripe = StripeConfig { data_shards: 3, parity_shards: 2, shard_len: 43_691 };
        let count = |lane: Option<&rayon::ThreadPool>| lane.map_or(0, |p| p.current_num_threads());
        assert_eq!(workers.run(&stripe, 2, count), 2);
        workers.set_pool_cap(8);
        workers.set_node_cap(Some(4));
        assert_eq!(workers.run(&stripe, 2, count), 3);
        assert_eq!(workers.run(&stripe, 3, count), 4);
        for _ in 1..SHRINK_AFTER {
            assert_eq!(workers.run(&stripe, 1, count), 4);
        }
        assert_eq!(workers.run(&stripe, 1, count), 2);
        assert_eq!(workers.run(&stripe, 3, count), 4);
        workers.set_pool_cap(1);
        assert!(workers.lane.get_mut().unwrap().threads.is_empty());
        assert_eq!(workers.run(&stripe, 3, count), 0);
        workers.set_pool_cap(8);
        workers.set_node_cap(Some(3));
        assert_eq!(workers.run(&stripe, 3, count), 3);
    }
}
