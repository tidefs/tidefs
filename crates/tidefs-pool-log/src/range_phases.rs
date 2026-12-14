// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Off-main diagnostics for the installed 128 KiB fixture. No wire fields.
use std::{sync::{Mutex, OnceLock}, time::{Duration, Instant}};

const SAMPLES: usize = 3 * 64 * 4;
pub(super) fn clock(block: u64, count: usize) -> Option<Instant> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    (count == 8 && matches!(block, 2048 | 2056 | 2064 | 2072)
        && *ENABLED.get_or_init(|| std::env::var_os("TIDEFS_TEST_RANGE_PHASES").is_some()))
        .then(Instant::now)
}
pub(super) fn ns(d: Duration) -> u64 { d.as_nanos().min(u64::MAX as u128) as u64 }
pub(super) fn elapsed(t: Option<Instant>) -> u64 { t.map_or(0, |t| ns(t.elapsed())) }

pub(super) struct Series<const N: usize>(Mutex<Option<Vec<[u64; N]>>>);
impl<const N: usize> Series<N> {
    pub(super) const fn new() -> Self { Self(Mutex::new(Some(Vec::new()))) }
    pub(super) fn record(&self, role: &str, phases: [&str; N], sample: [u64; N]) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(samples) = &mut *slot else { return; };
        if samples.is_empty() { samples.reserve_exact(SAMPLES); }
        samples.push(sample);
        if samples.len() != SAMPLES { return; }
        let samples = slot.take().unwrap();
        drop(slot);
        // One diagnostic line per process, after the last sample, not one
        // write on every request. Voter and reader use their own clocks.
        let output = phases.iter().enumerate().map(|(i, name)| {
            let mut values: Vec<_> = samples.iter().map(|s| s[i]).collect();
            values.sort_unstable();
            let sum: u128 = values.iter().map(|&v| u128::from(v)).sum();
            format!("{name}={}/{}/{}/{}", values[SAMPLES / 2 - 1],
                values[(SAMPLES * 95).div_ceil(100) - 1], values[SAMPLES - 1], sum)
        }).collect::<Vec<_>>().join(" ");
        eprintln!("CUT-RANGE-PHASE {role} {SAMPLES} {output}");
    }
}

#[derive(Default)]
pub(super) struct Check {
    pub gate: u64,
    pub raft: u64,
    pub rechecks: u64,
}
#[derive(Default)]
pub(super) struct Voter {
    pub worker: u64,
    pub barrier: u64,
    pub check: Check,
    pub executor: u64,
    pub applied_lock: u64,
    pub pool: u64,
}
#[derive(Default)]
pub(super) struct Client {
    pub connect: u64,
    pub exchange: u64,
    pub total: u64,
}
