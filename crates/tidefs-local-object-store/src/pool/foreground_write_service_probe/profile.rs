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
    PriorManifest,
    MetadataBuild,
    MetadataValidate,
    ReclaimEncode,
    RuntimePlan,
    RuntimeQuote,
    SharedRoot,
    SerialRoot,
    RootDependencyAppend,
    RootAppend,
    WitnessStage,
    WitnessSync,
    WitnessCheck,
    RootPrefixCheck,
    RootDependencyReadback,
    SelectorCheck,
    SelectorWrite,
    SelectorSync,
    SelectorReadback,
    SelectedInstall,
    Derivatives,
    ReclaimIndexRead,
    ReclaimPageSweep,
    ReclaimPageRead,
    ReclaimPageBuild,
    ReclaimAdjacent,
}

const STAGES: usize = Stage::ReclaimAdjacent as usize + 1;

/// Location-only evidence. Neither a read grant nor a verification result.
#[derive(Debug)]
pub struct ReclaimPair {
    pub payload: (u64, u64),
    pub receipt: (u64, u64),
    pub separate_reads: u64,
}

pub struct Sample {
    pub nanos: [u64; STAGES],
    pub calls: [u64; STAGES],
    pub reclaim_pairs: Option<Vec<Option<ReclaimPair>>>,
    // Selected payload bytes, then new page count, new payload bytes and index bytes.
    pub reclaim_cost: [usize; 4],
}

impl Default for Sample {
    fn default() -> Self {
        Self {
            nanos: [0; STAGES],
            calls: [0; STAGES],
            reclaim_pairs: None,
            reclaim_cost: [0; 4],
        }
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Sample>> = const { RefCell::new(None) };
}

pub fn start() {
    CURRENT.with_borrow_mut(|current| *current = Some(Sample::default()));
}

pub fn start_with_reclaim_layout() {
    CURRENT.with_borrow_mut(|current| {
        *current = Some(Sample {
            reclaim_pairs: Some(Vec::with_capacity(256)),
            ..Sample::default()
        });
    });
}

pub fn reclaim_layout_enabled() -> bool {
    CURRENT.with_borrow(|current| {
        current
            .as_ref()
            .is_some_and(|sample| sample.reclaim_pairs.is_some())
    })
}

pub fn record_reclaim_pair(pair: Option<ReclaimPair>) {
    CURRENT.with_borrow_mut(|current| {
        if let Some(pairs) = current
            .as_mut()
            .and_then(|sample| sample.reclaim_pairs.as_mut())
        {
            // Prefix only if the caller ever sees a larger legacy index.
            if pairs.len() < 256 {
                pairs.push(pair);
            }
        }
    });
}

thread_local! {
    static RECLAIM_PROBE: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

pub fn with_reclaim_probe<T>(adjacent: bool, packed: bool, run: impl FnOnce() -> T) -> T {
    struct Reset((bool, bool));
    impl Drop for Reset {
        fn drop(&mut self) {
            RECLAIM_PROBE.set(self.0);
        }
    }
    let _reset = Reset(RECLAIM_PROBE.replace((adjacent, packed)));
    run()
}

pub fn adjacent_reclaim_enabled() -> bool {
    RECLAIM_PROBE.get().0
}

pub fn packed_reclaim_enabled() -> bool {
    RECLAIM_PROBE.get().1
}

pub fn record_reclaim_cost(before: usize, new_pages: usize, new_bytes: usize, index_bytes: usize) {
    CURRENT.with_borrow_mut(|current| {
        if let Some(sample) = current.as_mut() {
            for (counter, value) in
                sample
                    .reclaim_cost
                    .iter_mut()
                    .zip([before, new_pages, new_bytes, index_bytes])
            {
                *counter += value;
            }
        }
    });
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SealCut {
    Barrier,
    Readback,
}

thread_local! {
    static SEAL_CUT: std::cell::Cell<Option<SealCut>> = const { std::cell::Cell::new(None) };
}

pub fn with_seal_cut<T>(cut: Option<SealCut>, seal: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            SEAL_CUT.set(None);
        }
    }
    assert!(SEAL_CUT.replace(cut).is_none());
    let _reset = Reset;
    seal()
}

pub(crate) fn take_seal_cut(cut: SealCut) -> bool {
    if SEAL_CUT.get() != Some(cut) {
        return false;
    }
    SEAL_CUT.set(None);
    eprintln!(
        "overwrite pair fault: member seal {cut}",
        cut = match cut {
            SealCut::Barrier => "barrier",
            SealCut::Readback => "readback",
        }
    );
    true
}

pub struct Span {
    since: Instant,
    stage: Stage,
}

impl Drop for Span {
    fn drop(&mut self) {
        let elapsed = self.since.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        CURRENT.with_borrow_mut(|current| {
            if let Some(sample) = current {
                sample.nanos[self.stage as usize] =
                    sample.nanos[self.stage as usize].saturating_add(elapsed);
                sample.calls[self.stage as usize] += 1;
            }
        });
    }
}

pub fn span(stage: Stage) -> Option<Span> {
    CURRENT
        .with_borrow(|current| current.is_some())
        .then(|| Span {
            since: Instant::now(),
            stage,
        })
}

pub fn measure<T>(stage: Stage, operation: impl FnOnce() -> T) -> T {
    let member = matches!(
        stage,
        Stage::MemberAppend | Stage::MemberTail | Stage::MemberBarrier | Stage::MemberReadback
    );
    if member && !IN_IMMUTABLE_BATCH.get() {
        return operation();
    }
    let started = span(stage);
    let _batch = if matches!(stage, Stage::ImmutableBatch) && started.is_some() {
        Some(BatchScope(IN_IMMUTABLE_BATCH.replace(true)))
    } else {
        None
    };
    operation()
}
