// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Scan the retained graph captured by the transaction that refused space.
//! No second verification path, member descriptor, foreground payload or I/O.
use super::{volume_relocate::PackMove, *};
use crate::authority_pack::PackWrite;
use crate::MemberFormat;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
        Arc, Mutex, OnceLock, TryLockError, Weak,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tidefs_background_scheduler::{
    BackgroundScheduler, BackgroundService, ServiceBudget, ServiceError, ServicePriority,
    TickReport,
};
const TARGET: u16 = 64;
const BUDGET: ServiceBudget = ServiceBudget {
    max_items: 16,
    max_bytes: 0,
    max_ms: 2,
};
const INTERVAL: Duration = Duration::from_millis(5);
type Owner = Arc<Mutex<AttachedVolume>>;
#[derive(Copy, Clone, PartialEq, Eq)]
struct Cut {
    incarnation: NonZeroU64,
    root: RootStamp,
    end: u64,
    opened: u64,
}
impl Cut {
    fn current(p: &LocalPool) -> Result<Self, Error> {
        p.member.require_writer()?;
        let root = p.member.head.ok_or(Error::NoPublishedRoot)?.0;
        Ok(Self {
            incarnation: p.member.incarnation(),
            root,
            end: p.member.next,
            opened: p.handles.pin_serial(),
        })
    }
}
pub(super) struct SlotScan {
    cut: Cut,
    retained: Arc<Retained>,
    pinned: BTreeSet<u64>,
    cursor: u64,
    slots: Vec<u64>,
    target: usize,
}
impl SlotScan {
    pub(super) fn capture(
        p: &LocalPool,
        retained: Arc<Retained>,
        target: impl Into<usize>,
    ) -> Result<Self, Error> {
        Ok(Self {
            cut: Cut::current(p)?,
            retained,
            pinned: p.handles.pinned_offsets().collect(),
            cursor: LABEL_AREA_BYTES,
            slots: Vec::new(),
            target: target.into(),
        })
    }
    pub(super) fn complete(&self) -> bool {
        self.cursor == self.cut.end || self.slots.len() == self.target
    }
    pub(super) fn advance(&mut self) {
        let s = &self.cursor;
        let retained = &self.retained;
        let pinned = &self.pinned;
        if include!("eligible.in") {
            self.slots.push(*s)
        }
        self.cursor += BLOCK;
    }
    fn step(&mut self, budget: &ServiceBudget) -> u64 {
        let start = Instant::now();
        let limit = if budget.max_items == 0 {
            BUDGET.max_items
        } else {
            BUDGET.max_items.min(budget.max_items)
        };
        let mut examined = 0;
        while !self.complete()
            && examined < limit
            && (budget.max_ms == 0 || start.elapsed() < Duration::from_millis(budget.max_ms))
        {
            self.advance();
            examined += 1;
        }
        examined
    }
    // A foreground request cannot retry after staging. Walk the ordered retained
    // addresses once, taking unpinned slots from the gaps until its full demand
    // is met or the verified prefix ends. The background walker stays budgeted.
    pub(super) fn fill_from_gaps(&mut self) {
        let occupied = self
            .retained
            .places
            .range(self.cursor..self.cut.end)
            .map(|(&s, _)| s);
        for bound in occupied.chain(std::iter::once(self.cut.end)) {
            while self.cursor < bound {
                let slot = self.cursor;
                self.cursor += BLOCK;
                if !self.pinned.contains(&slot) {
                    self.slots.push(slot);
                    if self.slots.len() == self.target {
                        return;
                    }
                }
            }
            if bound != self.cut.end {
                self.cursor = bound + BLOCK;
            }
        }
    }
    fn valid(&self, p: &LocalPool) -> Result<bool, Error> {
        let same = Cut::current(p)? == self.cut;
        let unspent = p.member.spent_at != Some(self.cut.root);
        let reusable = p.format().supports_reuse();
        Ok(include!("slot_resume.in"))
    }
    pub(super) fn install(mut self, p: &mut LocalPool) -> Result<(), Error> {
        let valid = self.valid(p)?;
        let complete = self.complete();
        if !include!("slot_install.in") {
            return Err(Error::WriterFenced);
        }
        self.slots.reverse();
        p.member.install_free_slots(self.slots)
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NodeJobAction {
    Status,
    Pause,
    Resume,
    Cancel,
    CompactOne,
    RecycleOne,
    Coalesce,
    RetireOne,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum NodeReclaimState {
    Disabled,
    #[default]
    Idle,
    Pending,
    Running,
    Complete,
    Blocked,
    Failed,
    /// Generation is the last confirmed head, not a cold recovery result.
    Fenced,
}
#[derive(Clone, Copy, Debug, Default)]
struct Progress {
    state: NodeReclaimState,
    paused: bool,
    dispatches: u64,
    slots_examined: u64,
}
pub struct NodeReclaimStatus {
    pub state: NodeReclaimState,
    pub paused: bool,
    pub dispatches: u64,
    pub slots_examined: u64,
    pub available: u64,
    pub generation: u64,
}
/// A weak reference to the actual live block writer, never an import or lease.
pub struct NodeJobControl {
    owner: Weak<Mutex<AttachedVolume>>,
    pid: u32,
}
impl NodeJobControl {
    fn with_owner<R>(
        &self,
        f: impl FnOnce(&mut AttachedVolume) -> Result<R, Error>,
    ) -> Result<R, Error> {
        if self.pid != std::process::id() {
            return Err(Error::WriterFenced);
        }
        let owner = self.owner.upgrade().ok_or(Error::WriterFenced)?;
        let mut v = owner.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => Error::MemberBusy,
            TryLockError::Poisoned(_) => Error::WriterFenced,
        })?;
        v.owner.member.require_owner()?;
        f(&mut v)
    }
    /// A snapshot is one foreground transaction, never a scanner command. A
    /// space refusal only wakes the job; no snapshot request is queued.
    pub fn capture(&self, snapshot: [u8; 16], expected: NonZeroU64) -> Result<RootStamp, Error> {
        self.with_owner(|v| {
            v.owner.member.require_writer()?;
            v.owner.capture_attached(v.id, snapshot, expected)
        })
    }
    /// Observe the published lifecycle leaf of the current attachment, not
    /// the uncheckpointed write intent or an earlier request's receipt.
    pub fn snapshot_status(
        &self,
        snapshot: [u8; 16],
    ) -> Result<(RootStamp, Option<NonZeroU64>), Error> {
        self.with_owner(|v| v.owner.held_volume_snapshot(v.id, snapshot))
    }
    pub fn apply(&self, action: NodeJobAction) -> Result<NodeReclaimStatus, Error> {
        self.apply_with_frames(action, 1)
    }
    pub fn apply_with_frames(
        &self,
        action: NodeJobAction,
        target: u8,
    ) -> Result<NodeReclaimStatus, Error> {
        self.with_owner(|v| {
            let p = &mut v.owner;
            if target == 0
                || usize::from(target) > crate::pack_header::BANK_FRAMES
                || (action == NodeJobAction::Coalesce && target < 2)
                || (action == NodeJobAction::RetireOne && p.format() != crate::MemberFormat::PackBank)
                || (target > 1
                    && (!matches!(
                        action,
                        NodeJobAction::CompactOne | NodeJobAction::RecycleOne | NodeJobAction::Coalesce
                    ) || p.format() != crate::MemberFormat::PackBank))
            {
                return Err(Error::InvalidPackTarget);
            }
            let fenced = p.member.fenced;
            if include!("job_fence.in") {
                return Err(Error::WriterFenced);
            }
            if fenced {
                let progress = p.pressure.as_ref().map(|link| link.progress).unwrap_or_default();
                return Ok(NodeReclaimStatus {
                    state: NodeReclaimState::Fenced,
                    paused: progress.paused,
                    dispatches: progress.dispatches,
                    slots_examined: progress.slots_examined,
                    available: 0,
                    generation: p.member.head.ok_or(Error::NoPublishedRoot)?.0.generation.get(),
                });
            }
            let cut = if matches!(
                action,
                NodeJobAction::CompactOne | NodeJobAction::RecycleOne | NodeJobAction::Coalesce
                    | NodeJobAction::RetireOne
            ) {
                if p.member.member.authority.is_none() {
                    return Err(Error::UnsupportedBacking);
                }
                Some(PackJob {
                    cut: Cut::current(p)?,
                    mode: match action {
                        NodeJobAction::Coalesce => PackWrite::Coalesce,
                        NodeJobAction::RetireOne => PackWrite::Retire,
                        NodeJobAction::RecycleOne => PackWrite::Recycle,
                        _ => PackWrite::Compact,
                    },
                    target,
                    metadata: None,
                })
            } else {
                None
            };
            let progress = if let Some(link) = &mut p.pressure {
                let wake = link.wake.upgrade().ok_or(Error::WriterFenced)?;
                match action {
                    NodeJobAction::CompactOne | NodeJobAction::RecycleOne | NodeJobAction::Coalesce
                    | NodeJobAction::RetireOne => {
                        if link.pending.is_some() || link.compact.is_some() {
                            return Err(Error::MemberBusy);
                        }
                        link.compact = cut;
                        link.progress.state = NodeReclaimState::Pending;
                        if !link.progress.paused {
                            let _ = wake.try_send(());
                        }
                    }
                    NodeJobAction::Status => (),
                    NodeJobAction::Pause => link.progress.paused = true,
                    NodeJobAction::Resume => {
                        link.progress.paused = false;
                        if link.pending.is_some() || link.compact.is_some() {
                            let _ = wake.try_send(());
                        }
                    }
                    NodeJobAction::Cancel => {
                        link.progress.paused = true;
                        link.pending = None;
                        link.compact = None;
                        link.last = None;
                        link.progress.state = NodeReclaimState::Idle;
                    }
                }
                link.progress
            } else if action == NodeJobAction::Status {
                Progress {
                    state: NodeReclaimState::Disabled,
                    ..Progress::default()
                }
            } else {
                return Err(Error::UnsupportedAllocationGeneration);
            };
            Ok(NodeReclaimStatus {
                state: progress.state,
                paused: progress.paused,
                dispatches: progress.dispatches,
                slots_examined: progress.slots_examined,
                available: p.member.recycled.len() as u64,
                generation: p
                    .member
                    .head
                    .ok_or(Error::NoPublishedRoot)?
                    .0
                    .generation
                    .get(),
            })
        })
    }
}
impl AttachedVolume {
    pub fn job_control(owner: &Owner) -> NodeJobControl {
        NodeJobControl {
            owner: Arc::downgrade(owner),
            pid: std::process::id(),
        }
    }
}
pub(super) struct Pressure {
    progress: Progress,
    wake: Weak<SyncSender<()>>,
    last: Option<Cut>,
    pending: Option<SlotScan>,
    compact: Option<PackJob>,
}
struct PackJob {
    cut: Cut,
    mode: PackWrite,
    target: u8,
    metadata: Option<SlotScan>,
}
impl LocalPool {
    pub(super) fn pack_metadata_scan(
        &self,
        frames: u64,
        retained: Option<Arc<Retained>>,
    ) -> Result<Option<SlotScan>, Error> {
        let Some(retained) = retained.filter(|_| self.format() == MemberFormat::PackBank) else {
            return Ok(None);
        };
        let suffix = (self.member.member.layout.backup() - self.member.next) / BLOCK;
        // A new grant replaces the old one; count the entire append deficit.
        let deficit = usize::try_from(frames.saturating_sub(suffix)).map_err(|_| Error::NoSpace)?;
        Ok(Some(SlotScan::capture(self, retained, deficit)?))
    }

    pub(super) fn reserve_block_write(
        &mut self,
        frames: u64,
        retained: Option<Arc<Retained>>,
    ) -> Result<(), Error> {
        let result = self.reserve(frames);
        let (Err(Error::NoSpace), Some(retained)) = (&result, retained) else {
            return result;
        };
        // A grant replaces the old list, so cover the full append deficit,
        // not just the deficit left after counting existing recycled slots.
        let suffix = (self.member.member.layout.backup() - self.member.next) / BLOCK;
        let needed = frames.saturating_sub(suffix);
        if matches!(
            self.format(),
            MemberFormat::Reclaimable | MemberFormat::Replayable
        ) && self.pressure.as_ref().is_some_and(|p| !p.progress.paused)
        {
            let target = usize::try_from(needed).map_err(|_| Error::NoSpace)?;
            let mut scan = SlotScan::capture(self, retained, target)?;
            if scan.valid(self)? {
                scan.fill_from_gaps();
                let examined = (scan.cursor - LABEL_AREA_BYTES) / BLOCK;
                let progress = &mut self.pressure.as_mut().expect("same owner lock").progress;
                progress.slots_examined = progress.slots_examined.saturating_add(examined);
                if scan.slots.len() == target {
                    scan.install(self)?;
                    let link = self.pressure.as_mut().expect("same owner lock");
                    link.pending = None;
                    link.progress.state = NodeReclaimState::Complete;
                    return self.reserve(frames);
                }
            }
            self.request_reclaim(scan.retained)?;
        } else {
            self.request_reclaim(retained)?;
        }
        result
    }

    pub(super) fn request_reclaim(&mut self, retained: Arc<Retained>) -> Result<(), Error> {
        let cut = Cut::current(self)?;
        let Some(link) = &self.pressure else {
            return Ok(());
        };
        if link.last == Some(cut) || self.member.spent_at == Some(cut.root) {
            return Ok(());
        }
        let Some(wake) = link.wake.upgrade() else {
            return Ok(());
        };
        let scan = SlotScan::capture(self, retained, TARGET)?;
        let link = self.pressure.as_mut().expect("same owner lock");
        link.progress.state = NodeReclaimState::Pending;
        link.last = Some(cut);
        link.pending = Some(scan);
        // Mailbox contains only a wake; replacing stale work cannot drop a wake
        // for its successor. A full mailbox already has an outstanding wake.
        if !link.progress.paused {
            let _ = wake.try_send(());
        }
        Ok(())
    }
}
#[derive(Clone)]
enum Serving {
    Volume(Weak<Mutex<AttachedVolume>>),
    Namespace(Weak<Mutex<AttachedNamespace>>),
}
// Hold only the serving attachment, and never wait behind a foreground call.
fn try_owner<A, T>(
    w: &Weak<Mutex<A>>,
    op: impl FnOnce(&mut A) -> Result<T, Error>,
) -> Result<Option<T>, Error> {
    let Some(owner) = w.upgrade() else {
        return Ok(None);
    };
    let mut v = owner.try_lock().map_err(|e| match e {
        TryLockError::WouldBlock => Error::MemberBusy,
        TryLockError::Poisoned(_) => Error::WriterFenced,
    })?;
    op(&mut v).map(Some)
}
struct Service {
    owner: Serving,
    active: bool,
}
impl BackgroundService for Service {
    fn name(&self) -> &'static str {
        match &self.owner {
            Serving::Volume(_) => "canonical-volume-frame-reclaim",
            Serving::Namespace(_) => "canonical-namespace-frame-reclaim",
        }
    }
    fn priority(&self) -> ServicePriority {
        ServicePriority::LatencySensitive
    }
    fn has_work(&self) -> bool {
        self.active
    }
    fn tick(&mut self, b: &ServiceBudget) -> Result<TickReport, ServiceError> {
        let step = |p: &mut LocalPool| Self::scan(p, b);
        let result = match &self.owner {
            Serving::Volume(w) => try_owner(w, |v| {
                let Some(link) = &mut v.owner.pressure else {
                    return Ok(TickReport::default());
                };
                if !link.progress.paused {
                    if let Some(job) = link.compact.take() {
                        return Ok(Self::pack(v, job, b));
                    }
                }
                step(&mut v.owner)
            }),
            Serving::Namespace(w) => try_owner(w, |n| step(n.writer_pool()?)),
        };
        let r = match result {
            Ok(Some(r)) => r,
            Ok(None) => TickReport::default(),
            Err(Error::MemberBusy) => TickReport {
                has_more: true,
                ..TickReport::default()
            },
            Err(_) => {
                self.active = false;
                return Err(ServiceError::Stopped {
                    service: self.name(),
                });
            }
        };
        self.active = r.has_more;
        Ok(r)
    }
}
impl Service {
    fn pack(v: &mut AttachedVolume, mut job: PackJob, budget: &ServiceBudget) -> TickReport {
        let mut examined = 0;
        let result = (|| {
            if let Some(mut scan) = job.metadata.take() {
                // A foreground edit or a prior spend invalidates this exact grant.
                let valid = scan.valid(&v.owner)?;
                if !valid {
                    return Ok(PackMove::Blocked);
                }
                if !scan.complete() {
                    examined = scan.step(budget);
                    return Ok(PackMove::NeedsMetadata(scan));
                }
                let full = scan.slots.len() == scan.target;
                if !include!("pack_metadata_grant.in") {
                    return Ok(PackMove::Blocked);
                }
                scan.install(&mut v.owner)?;
                // This job now owns the exact current grant. A concurrently
                // requested pressure walk must not supersede it or its status.
                let link = v.owner.pressure.as_mut().expect("same owner");
                if link.pending.take().is_some() {
                    link.last = None;
                }
            }
            v.move_pack(job.cut.root, job.mode, job.target)
        })();
        let link = v.owner.pressure.as_mut().expect("same owner");
        link.progress.dispatches = link.progress.dispatches.saturating_add(1);
        link.progress.slots_examined = link.progress.slots_examined.saturating_add(examined);
        let processed = u64::from(matches!(result, Ok(PackMove::Complete)));
        let errors = u64::from(result.is_err());
        link.progress.state = match result {
            Ok(PackMove::NeedsMetadata(scan)) => {
                job.metadata = Some(scan);
                link.compact = Some(job);
                NodeReclaimState::Running
            }
            Ok(PackMove::Complete) => {
                // Pending pressure work must not replace the completed job
                // observation. A move also invalidated it by changing the cut.
                link.pending = None;
                link.last = None;
                NodeReclaimState::Complete
            }
            Ok(PackMove::Blocked) => NodeReclaimState::Blocked,
            Err(_) => NodeReclaimState::Failed,
        };
        TickReport {
            items_consumed: examined.max(1),
            processed,
            errors,
            has_more: link.compact.is_some() || link.pending.is_some(),
            ..Default::default()
        }
    }

    fn scan(p: &mut LocalPool, b: &ServiceBudget) -> Result<TickReport, Error> {
        let mut r = TickReport::default();
        let Some(link) = &mut p.pressure else {
            return Ok(r);
        };
        if link.progress.paused {
            return Ok(r);
        }
        if p.intent.is_some() {
            // The acknowledged batch owns its prepared checkpoint credits.
            // A background scan may not replace its append deficit grant.
            r.has_more = link.pending.is_some();
            return Ok(r);
        }
        let Some(mut j) = link.pending.take() else {
            return Ok(r);
        };
        link.progress.dispatches = link.progress.dispatches.saturating_add(1);
        match j.valid(p) {
            Ok(true) => (),
            Ok(false) => {
                p.pressure.as_mut().unwrap().progress.state = NodeReclaimState::Idle;
                return Ok(r);
            }
            Err(_) => {
                p.pressure.as_mut().unwrap().progress.state = NodeReclaimState::Failed;
                return Err(Error::WriterFenced);
            }
        }
        r.items_consumed = j.step(b);
        r.processed = r.items_consumed;
        let progress = &mut p.pressure.as_mut().unwrap().progress;
        progress.slots_examined = progress.slots_examined.saturating_add(r.items_consumed);
        progress.state = NodeReclaimState::Running;
        if j.complete() {
            if j.install(p).is_err() {
                p.pressure.as_mut().unwrap().progress.state = NodeReclaimState::Failed;
                return Err(Error::WriterFenced);
            }
            p.pressure.as_mut().unwrap().progress.state = if p.member.recycled.is_empty() {
                NodeReclaimState::Blocked
            } else {
                NodeReclaimState::Complete
            };
        } else {
            p.pressure.as_mut().unwrap().pending = Some(j);

            r.has_more = true;
        }
        Ok(r)
    }
}
/// Lifetime of the pressure job. Drop cancels and joins; the worker never waits
/// for the foreground mutex while being joined. No thread for append-only members.
pub struct ReclaimWorker {
    wake: Option<Arc<SyncSender<()>>>,
    owner: Arc<OnceLock<Serving>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    pid: u32,
}
impl ReclaimWorker {
    fn arm(&self, p: &mut LocalPool) {
        p.pressure = Some(Pressure {
            wake: Arc::downgrade(self.wake.as_ref().unwrap()),
            progress: Progress::default(),
            last: None,
            pending: None,
            compact: None,
        });
    }
    fn bind(&self, owner: Serving) {
        assert!(self.owner.set(owner).is_ok());
    }
    fn reserve() -> Result<Self, Error> {
        let (tx, rx) = mpsc::sync_channel(1);
        let owner: Arc<OnceLock<Serving>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let binding = owner.clone();
        let end = stop.clone();
        let h = thread::Builder::new()
            .name("tidefs-slot-reclaim".into())
            .spawn(move || {
                while rx.recv().is_ok() && !end.load(Ordering::Acquire) {
                    let Some(w) = binding.get() else { break };
                    let mut scheduler = BackgroundScheduler::new(BUDGET);
                    scheduler.register(Box::new(Service {
                        owner: w.clone(),
                        active: true,
                    }));
                    while !end.load(Ordering::Acquire) && scheduler.any_work_pending() {
                        scheduler.run_cycle();
                        if scheduler.any_work_pending() {
                            thread::park_timeout(INTERVAL)
                        }
                    }
                }
            })?;
        Ok(Self {
            wake: Some(Arc::new(tx)),
            owner,
            stop,
            handle: Some(h),
            pid: std::process::id(),
        })
    }
}
impl Drop for ReclaimWorker {
    fn drop(&mut self) {
        if self.pid == std::process::id() {
            self.stop.store(true, Ordering::Release);
            self.wake.take();
            if let Some(h) = self.handle.take() {
                h.thread().unpark();
                let _ = h.join();
            }
        }
    }
}
impl AttachedVolume {
    /// Reserve the worker before repair/takeover. Bind it only after the actual
    /// writer and its new root are confirmed. Does not open another member.
    pub fn open_scheduled<S>(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        expectation: impl Into<RootExpectation>,
        admit: impl FnOnce(u64) -> Result<S, Error>,
    ) -> Result<(Owner, S, Option<ReclaimWorker>), Error> {
        Self::open_scheduled_reserved(path, identity, id, expectation, admit, Ok)
    }
    pub fn open_scheduled_reserved<S, T>(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        expectation: impl Into<RootExpectation>,
        admit: impl FnOnce(u64) -> Result<S, Error>,
        reserve: impl FnOnce(S) -> Result<T, Error>,
    ) -> Result<(Owner, T, Option<ReclaimWorker>), Error> {
        Self::open_scheduled_with_pack(path, identity, id, expectation.into(), None, admit, reserve)
    }
    /// A named pack is accepted only with an operator-pinned root. The same
    /// locked descriptions flow through graph admission, takeover and all I/O.
    pub fn open_scheduled_with_pack<S, T>(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        expectation: RootExpectation,
        pack: Option<&Path>,
        admit: impl FnOnce(u64) -> Result<S, Error>,
        reserve: impl FnOnce(S) -> Result<T, Error>,
    ) -> Result<(Owner, T, Option<ReclaimWorker>), Error> {
        let named = pack.is_some();
        let pinned = expectation.expected_digest.is_some();
        if !include!("pack_takeover.in") {
            return Err(Error::RootDigestMismatch);
        }
        Self::schedule_using(
            MemberReader::open_writer_synced(path, identity, pack)?,
            id,
            expectation,
            |_| Ok(()),
            admit,
            reserve,
            JoinedMember::new,
        )
    }
    pub fn open_scheduled_reserved_with_file_port<S, T>(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        root: RootStamp,
        port: Box<dyn crate::FileJoinPort>,
        admit: impl FnOnce(u64) -> Result<S, Error>,
        reserve: impl FnOnce(S) -> Result<T, Error>,
    ) -> Result<(Owner, T, Option<ReclaimWorker>), Error> {
        Self::schedule_using(
            MemberReader::open_exclusive_synced(path, identity)?,
            id,
            root.generation.get(),
            |stamp| root.confirm_exact(stamp),
            admit,
            reserve,
            |w| JoinedMember::with_port(w, port),
        )
    }
    fn schedule_using<S, T>(
        member: MemberReader,
        id: DatasetId,
        expectation: impl Into<RootExpectation>,
        check_root: impl FnOnce(RootStamp) -> Result<(), Error>,
        admit: impl FnOnce(u64) -> Result<S, Error>,
        reserve: impl FnOnce(S) -> Result<T, Error>,
        join: impl FnOnce(crate::FreshMember) -> Result<JoinedMember, Error>,
    ) -> Result<(Owner, T, Option<ReclaimWorker>), Error> {
        let (mut v, (geometry, worker)) = Self::open_using(
            member,
            id,
            expectation,
            check_root,
            |n, f| Ok((admit(n)?, f)),
            |(g, f): (S, MemberFormat)| {
                let worker = f
                    .supports_reuse()
                    .then(ReclaimWorker::reserve)
                    .transpose()?;
                Ok((reserve(g)?, worker))
            },
            join,
        )?;
        if let Some(w) = &worker {
            w.arm(&mut v.owner);
        }
        let owner = Arc::new(Mutex::new(v));
        if let Some(w) = &worker {
            w.bind(Serving::Volume(Arc::downgrade(&owner)));
        }
        Ok((owner, geometry, worker))
    }
}

impl AttachedNamespace {
    /// A mounted reclaimable writer shares its namespace and open-file pins with
    /// the slot scanner. Only this exclusive attachment can install a grant.
    pub fn open_scheduled(
        path: &Path,
        id: MemberIdentity,
        ds: DatasetId,
        expectation: RootExpectation,
        writable: bool,
    ) -> Result<(Arc<Mutex<Self>>, Option<ReclaimWorker>), Error> {
        let (mut ns, worker) = if writable {
            Self::open_writer(
                path,
                id,
                ds,
                expectation,
                |_| Ok(()),
                JoinedMember::new,
                |f| f.supports_reuse().then(ReclaimWorker::reserve).transpose(),
            )?
        } else {
            (Self::read_only(path, id, ds, expectation)?, None)
        };
        if let Some(w) = &worker {
            w.arm(ns.writer_pool()?);
        }
        let owner = Arc::new(Mutex::new(ns));
        if let Some(w) = &worker {
            w.bind(Serving::Namespace(Arc::downgrade(&owner)));
        }
        Ok((owner, worker))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_scan_cannot_grant_after_a_smaller_foreground_write() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let vol = DatasetId([4; 16]);
        let mut p =
            LocalPool::create_reclaimable(&path, id, 2 * LABEL_AREA_BYTES + 25 * BLOCK).unwrap();
        p.create_volume(vol, BLOCK).unwrap();
        drop(p);
        let owner = Arc::new(Mutex::new(AttachedVolume::open(&path, id, vol, 0).unwrap()));
        let (tx, rx) = mpsc::sync_channel(1);
        let tx = Arc::new(tx);
        let mut v = owner.lock().unwrap();
        v.owner.pressure = Some(Pressure {
            progress: Progress::default(),
            wake: Arc::downgrade(&tx),
            last: None,
            pending: None,
            compact: None,
        });
        for i in 1..=4 {
            v.write(0, &[i]).unwrap();
        }
        assert_eq!(v.owner.view().unwrap().remaining_append_bytes(), 3 * BLOCK);
        for _ in 0..2 {
            assert!(matches!(v.write(0, &[5]), Err(Error::NoSpace)));
        }
        rx.try_recv().unwrap();
        assert!(rx.try_recv().is_err());
        drop(v);
        let mut service = Service {
            owner: Serving::Volume(Arc::downgrade(&owner)),
            active: true,
        };
        let budget = ServiceBudget {
            max_items: 1,
            max_bytes: 0,
            max_ms: 0,
        };
        let r = service.tick(&budget).unwrap();
        assert!(r.has_more && r.items_consumed == 1);
        let mut v = owner.lock().unwrap();
        assert!(v.owner.member.recycled.is_empty());
        v.write(0, &[4]).unwrap();
        drop(v);
        let r = service.tick(&budget).unwrap();
        assert!(!r.has_more && r.items_consumed == 0);
        let mut v = owner.lock().unwrap();
        assert!(v.owner.member.recycled.is_empty());
        assert!(matches!(v.write(0, &[5]), Err(Error::NoSpace)));
        rx.try_recv().unwrap();
        drop(v);
        while service.tick(&budget).unwrap().has_more {}
        let mut v = owner.lock().unwrap();
        v.write(0, &[5]).unwrap();
        assert_eq!(v.read(0, 1).unwrap(), [5]);
    }
}
