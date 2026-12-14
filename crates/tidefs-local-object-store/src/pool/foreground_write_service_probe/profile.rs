// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable grouped-write measurements. Samples live only on the dispatch
//! or service worker thread that owns the measured operation.
use std::{cell::RefCell, time::Instant};

#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Stage {
    Ingress,
    Capture,
    SealInput,
    SendInput,
    WorkerRead,
    Codec,
    SealOutput,
    SendOutput,
    Collect,
    Verify,
    Recheck,
    Admit,
    Materialize,
    Predecessor,
    Barrier,
    CommitPrepare,
    CommitPublish,
    RootSelect,
    CarrierSync,
    BaseLayout,
    Allocation,
    PatchWrite,
    ImmutableBatch,
    MemberAppend,
    MemberTail,
    MemberBarrier,
    MemberReadback,
    SideState,
    Install,
    FinalizeBuffer,
}

const STAGES: usize = Stage::FinalizeBuffer as usize + 1;

#[derive(Default)]
pub struct Sample {
    pub nanos: [u64; STAGES],
    pub calls: [u64; STAGES],
}

thread_local! {
    static CURRENT: RefCell<Option<Sample>> = const { RefCell::new(None) };
}

pub fn start() {
    CURRENT.with_borrow_mut(|current| *current = Some(Sample::default()));
}

pub fn take() -> Option<Sample> {
    CURRENT.with_borrow_mut(Option::take)
}

// Keep member subspans inside the file-data batch. Root publication
// can use the same Pool methods, but it has a separate timing span.
thread_local! {
    static IN_IMMUTABLE_BATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct BatchScope(bool);

impl Drop for BatchScope {
    fn drop(&mut self) {
        IN_IMMUTABLE_BATCH.set(self.0);
    }
}

pub fn measure<T>(stage: Stage, operation: impl FnOnce() -> T) -> T {
    let member = matches!(
        stage,
        Stage::MemberAppend | Stage::MemberTail | Stage::MemberBarrier | Stage::MemberReadback
    );
    if member && !IN_IMMUTABLE_BATCH.get() {
        return operation();
    }
    let started = CURRENT
        .with_borrow(|current| current.is_some())
        .then(Instant::now);
    let _batch = if matches!(stage, Stage::ImmutableBatch) && started.is_some() {
        Some(BatchScope(IN_IMMUTABLE_BATCH.replace(true)))
    } else {
        None
    };
    let result = operation();
    if let Some(started) = started {
        let elapsed = started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        CURRENT.with_borrow_mut(|current| {
            if let Some(sample) = current {
                sample.nanos[stage as usize] = sample.nanos[stage as usize].saturating_add(elapsed);
                sample.calls[stage as usize] += 1;
            }
        });
    }
    result
}
