// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Physical admission for an imported Pool, shared by every carrier.
//! Runtime owns reservation prices and dependency validation. This gate
//! prevents a second start between a validated decision and its effect;
//! it never issues an I/O or owns a request queue. All starts are try-only
//! and existing jobs can finish while callers contend for admission.
use crate::host_io::{HostIo, Lane, Offer, MAX_PORTS};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

#[derive(Debug, Default)]
pub(crate) struct Gate {
    admission: RwLock<()>,
    // Held only for priority transitions, never across I/O or callbacks.
    priority: Mutex<()>,
    publication: AtomicU64,
    file_assemblies: AtomicU64,
    forced: AtomicU64,
    refill: std::sync::OnceLock<Refill>,
}

impl Gate {
    pub(crate) fn try_retire(&self) -> Option<impl Drop + '_> {
        let idle = self.admission.try_write().ok()?;
        (self.file_assemblies.load(Ordering::Acquire) == 0
            && self.publication.load(Ordering::Acquire) & PUBLICATION_BUSY == 0).then_some(idle)
    }
}

pub struct Transactions<'a> {
    host: &'a HostIo,
    gate: &'a Gate,
}

impl<'a> Transactions<'a> {
    pub(crate) fn for_import(host: &'a HostIo) -> Self { Self { host, gate: host.gate() } }
}

pub(crate) enum Placement { Independent, Follower }

#[derive(Clone, Copy)]
enum CutPurpose { Guarded, Ordinary, PriorFile, Forced, Drain, Maintenance { refill: bool } }

impl CutPurpose {
    fn needs_barrier(self) -> bool {
        matches!(self, Self::Guarded | Self::Ordinary | Self::PriorFile | Self::Forced)
    }
}

/// A writable callback must exclude a conflicting start even before it
/// has resolved the target. It can still enter the guarded writer, so
/// reserve its provider capacity now. It cannot grant placement, issue
/// a checkpoint or take a second reservation while deciding.
#[must_use]
pub struct EditTurn(CheckpointTurn);

impl EditTurn {
    pub fn current(&self, host: &HostIo) -> bool {
        let turn = &self.0;
        turn.0.same_import(host) && turn.prepost_stamp_current()
    }

    /// Promote without opening a gap for another physical start. Only
    /// this exact registration, offer and generation can be converted.
    pub fn into_checkpoint(self, host: &HostIo) -> Option<CheckpointTurn> {
        if !self.current(host) { return None; }
        let mut turn = self.0;
        let stamp = (turn.1 & !EDIT_HELD) | CHECKPOINT_HELD;
        let _open = host.hold_registration()?;
        host.gate().publication.compare_exchange(turn.1, stamp, Ordering::AcqRel, Ordering::Acquire).ok()?;
        turn.1 = stamp;
        turn.2 = CutPurpose::Ordinary;
        Some(turn)
    }
}

// Shared between sibling datasets and block devices. A selector counts
// even while it changes executor slots. A checkpoint cannot take a cut
// through this gap and republish the same funded keys synchronously.
#[must_use]
pub struct CheckpointTurn(HostIo, u64, CutPurpose, Option<u64>, Mutex<Option<Offer>>);

impl CheckpointTurn {
    pub fn permits_follower(&self) -> bool { !matches!(self.2, CutPurpose::Drain) && self.1 & PRIOR_WRITE == 0 }

    pub fn is_maintenance(&self) -> bool { matches!(self.2, CutPurpose::Maintenance { .. }) }

    /// Only the original refill cut can acknowledge the notice it saw.
    /// A clean refusal leaves the notice pending, without rearming it.
    pub fn acknowledge_refill(&self) {
        let Some(seen) = self.3 else { return; };
        let gate = self.0.gate();
        let _priority = gate.priority.lock().unwrap();
        if self.publication_host().is_some() {
            if let Some(watch) = gate.refill.get() {
                let _ = watch.state.compare_exchange(seen, WATCHING, Ordering::AcqRel, Ordering::Acquire);
            }
        }
    }

    pub fn belongs_to(&self, host: &HostIo) -> bool {
        self.permits_follower() && self.0.same_import(host)
    }

    /// Check the exact original pre-post ticket. A posted job uses its
    /// custody, never the spent ticket, to continue. Maintenance uses only
    /// the stamp; a carrier drain has its own check.
    pub fn publication_host(&self) -> Option<&HostIo> {
        if !self.prepost_stamp_current() { return None; }
        if self.2.needs_barrier() && self.4.lock().ok()?.is_none() { return None; }
        Some(&self.0)
    }

    fn prepost_stamp_current(&self) -> bool {
        if matches!(self.2, CutPurpose::Drain) { return false; }
        let expected = self.1 | u64::from(!self.permits_follower());
        !self.0.lost() && self.0.gate().publication.load(Ordering::Acquire) == expected
    }

    /// A guarded fallback cannot discover provider loss from a send. Check
    /// its unused offer before it enters the serial publisher.
    pub fn guarded_publication_current(&self) -> bool {
        self.2.needs_barrier() && self.permits_follower()
            && self.prepost_stamp_current()
            && self.4.lock().is_ok_and(|slot| slot.as_ref().is_some_and(Offer::check_idle_barrier))
    }

    /// One offer from the import whose stamp authorizes this publication.
    /// A shape refusal before encoding leaves the offer on its ticket.
    pub(crate) fn take_barrier(&self) -> Option<Offer> {
        self.4.lock().ok()?.take()
    }

    /// A read-only dependency check used this ticket's original port.
    /// A different import or a released prior file cannot lend it back.
    pub(super) fn restore_checked_barrier(&mut self, offer: Offer) -> bool {
        if !self.prepost_stamp_current() || !self.2.needs_barrier() || !offer.reserved_by(&self.0) {
            return false;
        }
        let Ok(slot) = self.4.get_mut() else { return false; };
        if slot.is_some() { return false; }
        *slot = Some(offer);
        true
    }

    /// Transfer *this* turn to a posting, not whichever checkpoint some
    /// other clone of the registration happens to be holding. A delayed
    /// issue cannot attach to a later incarnation or a different cut.
    pub(crate) fn claim_checkpoint(&self) -> Option<CheckpointCustody> {
        if !self.2.needs_barrier() { return None; }
        self.publication_host()?;
        let _open = self.0.hold_registration()?;
        let expected = self.1 | u64::from(!self.permits_follower());
        self.0.gate().publication.compare_exchange(expected, expected | CHECKPOINT_WORK,
            Ordering::AcqRel, Ordering::Acquire).ok()?;
        Some(CheckpointCustody { host: self.0.clone(), stamp: self.1, exposed: false })
    }

}

pub(crate) struct InstallTurn(HostIo);
// WORK keeps ordinary installs excluded even if the caller drops HELD
// too early. At most one unselectable range may coexist, either charged
// before the cut or issued from its sealed successor's residual credit.
// A volume cut across a prior file WRITE never takes a second follower.
pub(crate) struct CheckpointCustody { host: HostIo, stamp: u64, exposed: bool }

const CHECKPOINT_HELD: u64 = 1 << 63;
const CHECKPOINT_WORK: u64 = 1 << 62;
const CHECKPOINT_SEALED: u64 = 1 << 61;
const CHECKPOINT_FLAGS: u64 = CHECKPOINT_HELD | CHECKPOINT_WORK;
const INSTALL_MASK: u64 = 0xff;
const FOLLOWER_UNIT: u64 = INSTALL_MASK + 1;
const FOLLOWER_MASK: u64 = 3 * FOLLOWER_UNIT;
const PRIOR_WRITE: u64 = 4 * FOLLOWER_UNIT;
// Only the granted stamp excludes edits and a maintenance start. A
// waiting closer holds no second counter and cannot starve the refill.
const CARRIER_DRAIN: u64 = 2 * PRIOR_WRITE;
const EDIT_HELD: u64 = 2 * CARRIER_DRAIN;
const CHECKPOINT_INCREMENT: u64 = 2 * EDIT_HELD;
const ACTIVITY: u64 = INSTALL_MASK | FOLLOWER_MASK;
const PUBLICATION_BUSY: u64 = EDIT_HELD | CHECKPOINT_FLAGS | CHECKPOINT_SEALED | PRIOR_WRITE | CARRIER_DRAIN | ACTIVITY;

// A pressure notice reserves one opportunity for the existing management
// loop. It is not a new job queue or permission to write a member. The
// guard is owned only by that loop; shutdown disarms it before draining.
pub type RefillWake = Arc<(std::sync::Mutex<()>, std::sync::Condvar)>;
#[derive(Debug)]
struct Refill {
    // Absolute end of the short drain preference, relative to this
    // registration. Never freeze admission behind a stopped manager.
    state: AtomicU64,
    start: std::time::Instant,
    wake: RefillWake,
}
const OFF: u64 = 0;
const WATCHING: u64 = 1;
const DEFERRED: u64 = 2;
const DRAIN_MICROS: u64 = 5_000;

impl Refill {
    fn now(&self) -> u64 { self.start.elapsed().as_micros() as u64 }
}

/// Keep the same import closed to new placement and selection until the
/// guarded close has returned. This is not a transferable posting ticket.
#[must_use]
pub struct CarrierDrain(CheckpointTurn);

impl CarrierDrain {
    pub fn current(&self, host: &HostIo) -> bool {
        let CheckpointTurn(owner, stamp, ..) = &self.0;
        owner.same_import(host) && !owner.lost()
            && owner.gate().publication.load(Ordering::Acquire) == *stamp
    }
}

impl<'a> Transactions<'a> {
    /// One bounded file graph per WRITE port plus the protected prefix.
    /// A frame brought in to reconstruct a partial overwrite belongs to
    /// this working set, not to the unrelated reader's return space.
    pub fn reserve_file_assembly(&self) -> Option<FileAssembly> {
        let _open = self.host.hold_registration()?;
        let _admit = self.gate.admission.try_read().ok()?;
        let limit = 1 + self.host.write_capacity();
        self.gate.file_assemblies.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < limit).then_some(n + 1)
        }).ok()?;
        Some(FileAssembly { host: self.host.clone(), waiting: false })
    }

    pub fn maintenance_paused(&self) -> bool {
        self.gate.publication.load(Ordering::Acquire) & CARRIER_DRAIN != 0
    }
}

pub struct RefillWatch(HostIo);

impl RefillWatch {
    /// A busy writer may have outlasted the last preference. Only the
    /// manager may renew it, and only after the cooldown. Do not rely on
    /// the next successful placement to re-arm a saturated runway.
    pub fn retry_deferred(&self) {
        let _priority = self.0.gate().priority.lock().unwrap();
        let Some(watch) = self.0.gate().refill.get() else { return; };
        let _ = watch.state.compare_exchange(DEFERRED, watch.now().saturating_add(DRAIN_MICROS),
            Ordering::AcqRel, Ordering::Acquire);
    }
}

impl Drop for RefillWatch {
    fn drop(&mut self) {
        let _priority = self.0.gate().priority.lock().unwrap();
        if let Some(watch) = self.0.gate().refill.get() { watch.state.store(OFF, Ordering::Release); }
    }
}

impl<'a> Transactions<'a> {
    pub fn watch_refills(&self, wake: RefillWake) -> Option<RefillWatch> {
        self.gate.refill.set(Refill { state: WATCHING.into(), start: std::time::Instant::now(), wake }).ok()?;
        Some(RefillWatch(self.host.clone()))
    }

    /// Only the bounded drain preference holds new physical work. Once
    /// it expires the notice is still visible to the management loop.
    pub fn refill_requested(&self) -> bool {
        !self.maintenance_paused() && self.gate.refill.get().is_some_and(|watch| {
            let end = watch.state.load(Ordering::Acquire);
            end > DEFERRED && watch.now() < end
        })
    }

    pub fn refill_notified(&self) -> bool {
        self.gate.refill.get().is_some_and(|watch| watch.state.load(Ordering::Acquire) > DEFERRED)
    }

    /// Includes a deferred notice. Waiting for the manager to reprice
    /// must not extend the preference used by physical admission.
    pub fn refill_pending(&self) -> bool {
        self.gate.refill.get().is_some_and(|watch| watch.state.load(Ordering::Acquire) > WATCHING)
    }

    /// Wake the existing import manager. This grants no capacity or right
    /// to checkpoint, and does not extend an outstanding preference.
    pub fn request_refill(&self) {
        let Some(watch) = self.gate.refill.get() else { return; };
        let notify = {
            let _priority = self.gate.priority.lock().unwrap();
            watch.state.compare_exchange(WATCHING, watch.now().saturating_add(DRAIN_MICROS),
                Ordering::AcqRel, Ordering::Acquire).is_ok()
        };
        if notify {
            // Pair with the management loop's predicate test before sleep.
            let (gate, ready) = &*watch.wake;
            let _guard = gate.lock().unwrap_or_else(|poison| poison.into_inner());
            ready.notify_one();
        }
    }

    /// This is not a new low-water observation. A denied attempt gives
    /// the writers time to make progress while one retry remains owed.
    pub fn defer_refill(&self) {
        let _priority = self.gate.priority.lock().unwrap();
        if let Some(watch) = self.gate.refill.get() {
            let _ = watch.state.fetch_update(Ordering::AcqRel, Ordering::Acquire,
                // A denied reprice, including one without a pressure edge,
                // keeps a future attempt due without holding foreground work.
                |state| (state != OFF).then_some(DEFERRED));
        }
    }

    /// Only after every posted selector and disjoint body has settled.
    /// A periodic reprice needs no edge; a live raw pin can outlast the
    /// last successful installation. The owner rechecks all credit next.
    pub fn try_refill(&self) -> Option<CheckpointTurn> {
        self.cut(CutPurpose::Maintenance { refill: true })
    }

    /// No pressure watcher is required for a repair, repack or retirement.
    /// An outstanding refill preference still gets the first maintenance cut.
    pub fn try_maintenance(&self) -> Option<CheckpointTurn> {
        self.cut(CutPurpose::Maintenance { refill: false })
    }
}

/// Shared only through the synchronous VFS edit, never while waiting for
/// an input, a publication or a response. Not a grant of space or a cut.
#[must_use]
pub(crate) struct BufferedEdit<'a> {
    _guard: std::sync::RwLockReadGuard<'a, ()>,
}

impl<'a> Transactions<'a> {
    /// Rejection is possible only before `apply`. Even if the operation
    /// reports a transient errno, a caller cannot infer that it is safe to
    /// enter it again. The owner checks logical and space dependencies
    /// against existing work only after new physical starts are excluded.
    pub fn edit<T, E>(&self, exclusive: bool,
        admit: impl FnOnce(bool) -> Result<bool, E>, apply: impl FnOnce() -> T,
    ) -> Result<Option<T>, E> {
        if exclusive {
            let Some(_turn) = self.try_guarded_edit() else { return Ok(None); };
            if !admit(false)? { return Ok(None); }
            return Ok(Some(apply()));
        }
        let Some(_edit) = self.try_buffered_edit() else { return Ok(None); };
        let active = self.gate.publication.load(Ordering::Acquire) & PUBLICATION_BUSY;
        if !admit(active != 0)? { return Ok(None); }
        Ok(Some(apply()))
    }

    /// Check existing activity *after* obtaining this guard. An existing
    /// cut may still finish. Exclusive physical and volume writers claim
    /// their cut and record their debit under the same Pool mutex used to
    /// check growth. No new cut can start until all checks have returned.
    pub(crate) fn try_buffered_edit(&self) -> Option<BufferedEdit<'a>> {
        let guard = self.gate.admission.try_read().ok()?;
        if self.host.lost() || self.draining()
            || self.gate.publication.load(Ordering::Acquire) & (CARRIER_DRAIN | EDIT_HELD) != 0
        { return None; }
        Some(BufferedEdit { _guard: guard })
    }

    /// One physical placement protocol. A live selector may admit one
    /// follower only when the Pool has proved the additional dependencies
    /// and the charged receipt generations cannot overlap that selector.
    pub(crate) fn begin_install(&self, placement: Placement) -> Option<InstallTurn> {
        let _open = self.host.hold_registration()?;
        let _claim = self.gate.admission.try_write().ok()?;
        let _priority = self.gate.priority.try_lock().ok()?;
        if self.draining() { return None; }
        self.gate.publication.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            let allowed = match placement {
                Placement::Independent => state & (CHECKPOINT_FLAGS | EDIT_HELD) == 0 && state & INSTALL_MASK < MAX_PORTS as u64,
                Placement::Follower => state & PUBLICATION_BUSY == CHECKPOINT_FLAGS,
            };
            allowed.then(|| state + 1)
        }).ok()?;
        Some(InstallTurn(self.host.clone()))
    }

    fn draining(&self) -> bool { self.commit_requested() || self.refill_requested() }

    /// An advisory answer for dispatchers, never permission to edit.
    pub fn quiescing(&self) -> bool {
        self.gate.publication.load(Ordering::Acquire) & PUBLICATION_BUSY != 0 || self.draining()
    }

    pub fn commit_requested(&self) -> bool { self.gate.forced.load(Ordering::Acquire) != 0 }

    pub fn try_carrier_drain(&self) -> Option<CarrierDrain> {
        self.cut(CutPurpose::Drain).map(CarrierDrain)
    }

    pub fn try_guarded_edit(&self) -> Option<EditTurn> {
        self.cut(CutPurpose::Guarded).map(EditTurn)
    }

    pub fn try_checkpoint(&self) -> Option<CheckpointTurn> { self.cut(CutPurpose::Ordinary) }

    pub(crate) fn cut_over_file(&self) -> Option<CheckpointTurn> { self.cut(CutPurpose::PriorFile) }

    fn cut(&self, purpose: CutPurpose) -> Option<CheckpointTurn> {
        let _open = self.host.hold_registration()?;
        let _claim = self.gate.admission.try_write().ok()?;
        let _priority = self.gate.priority.try_lock().ok()?;
        let notice = match purpose {
            CutPurpose::Maintenance { refill } => {
                if self.commit_requested() || self.maintenance_paused()
                    || !refill && self.refill_requested() { return None; }
                self.gate.refill.get().filter(|_| refill)
                    .map(|watch| watch.state.load(Ordering::Acquire)).filter(|&state| state > WATCHING)
            }
            CutPurpose::Drain => {
                // Do not block a sibling's refill or forced group while
                // waiting. Only a granted retirement closes new ingress.
                if self.commit_requested() { return None; }
                None
            }
            CutPurpose::Forced => { if !self.commit_requested() { return None; } None }
            _ => { if self.draining() { return None; } None }
        };
        let prior_file = matches!(purpose, CutPurpose::PriorFile);
        let flag = match purpose {
            CutPurpose::Guarded => EDIT_HELD,
            CutPurpose::PriorFile => CHECKPOINT_HELD | PRIOR_WRITE,
            CutPurpose::Drain => CHECKPOINT_HELD | CARRIER_DRAIN,
            _ => CHECKPOINT_HELD,
        };
        let prior = self.gate.publication.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            if state & PUBLICATION_BUSY != u64::from(prior_file) { return None; }
            let next = state.checked_add(CHECKPOINT_INCREMENT)?;
            (next < CHECKPOINT_SEALED).then_some(next | flag)
        }).ok()?;
        let token = ((prior + CHECKPOINT_INCREMENT) & !ACTIVITY) | flag;
        let mut turn = CheckpointTurn(self.host.clone(), token, purpose, notice, Mutex::new(None));
        // The acquired stamp fences new starts. Never reserve a port
        // while holding registration, admission or priority locks: even
        // a pre-post sequence failure can retire the entire registration.
        drop((_priority, _claim, _open));
        if purpose.needs_barrier() {
            let offer = self.host.reserve(Lane::Barrier).ok()??;
            if !offer.check_idle_barrier() { return None; }
            *turn.4.get_mut().expect("fresh checkpoint turn") = Some(offer);
            // A prior install can cease to be current across reservation.
            // No edit or receipt allocation has been authorized yet.
            turn.publication_host()?;
        }
        Some(turn)
    }

    pub(crate) fn holds_stamp(&self, stamp: u64) -> bool {
        !self.host.lost() && self.gate.publication.load(Ordering::Acquire) & !ACTIVITY == stamp
    }

    /// Only for checking exclusion. A preflight excludes other starts
    /// without providing any placement or publication authority.
    pub fn exclusive_active(&self) -> bool {
        self.gate.publication.load(Ordering::Acquire) & (EDIT_HELD | CHECKPOINT_FLAGS) != 0
    }

    pub fn checkpoint_active(&self) -> bool {
        self.gate.publication.load(Ordering::Acquire) & (CHECKPOINT_HELD | CHECKPOINT_WORK) != 0
    }

    pub fn installing(&self) -> bool {
        self.gate.publication.load(Ordering::Acquire) & INSTALL_MASK != 0
    }
}

impl InstallTurn {
    /// Called only after the provider has accepted the disjoint batch.
    /// The original checkpoint still has the exclusive Pool authority.
    pub(crate) fn record_follower(&self, receipts: usize) -> bool {
        (1..=3).contains(&receipts) && self.0.gate().publication.fetch_update(
            Ordering::AcqRel, Ordering::Acquire, |state| {
                (state & PUBLICATION_BUSY == (CHECKPOINT_FLAGS | 1))
                    .then_some(state | (receipts as u64 * FOLLOWER_UNIT))
            },
        ).is_ok()
    }
}

impl Drop for InstallTurn {
    fn drop(&mut self) { self.0.gate().publication.fetch_sub(1, Ordering::Release); }
}

impl Drop for CheckpointTurn {
    fn drop(&mut self) {
        // Return an unused port before reopening the publication stamp.
        drop(self.4.get_mut().unwrap_or_else(|e| e.into_inner()).take());
        let _ = self.0.gate().publication.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            (state & !(CHECKPOINT_WORK | CHECKPOINT_SEALED | ACTIVITY) == self.1)
                .then_some(state & !(EDIT_HELD | CHECKPOINT_HELD | PRIOR_WRITE | CARRIER_DRAIN))
        });
    }
}

impl CheckpointCustody {
    pub(crate) fn stamp(&self) -> u64 { self.stamp }

    pub(crate) fn prior_file(&self) -> bool { self.stamp & PRIOR_WRITE != 0 }

    fn exact(&self, state: u64) -> bool {
        !self.host.lost() && state & !(ACTIVITY | CHECKPOINT_SEALED) == (self.stamp | CHECKPOINT_WORK)
            && (!self.prior_file() || state & ACTIVITY == 1)
    }

    pub(crate) fn current(&self) -> bool { self.exact(self.host.gate().publication.load(Ordering::Acquire)) }

    pub(crate) fn next_generation(&self, root: u64) -> Option<u64> {
        let state = self.host.gate().publication.load(Ordering::Acquire);
        if !self.exact(state) { return None; }
        root.checked_add(1 + ((state & FOLLOWER_MASK) / FOLLOWER_UNIT))
    }

    pub(crate) fn begin_effects(&mut self) { self.exposed = true; }

    pub(crate) fn seal_followers(&self) -> bool {
        self.host.gate().publication.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            self.exact(state).then_some(state | CHECKPOINT_SEALED)
        }).is_ok()
    }

    /// The last provider operation returned under this ticket. This is
    /// not proof of durable selection: a reported errno returns custody too.
    pub(crate) fn release_returned(mut self) { self.exposed = false; }
}

impl Drop for CheckpointCustody {
    fn drop(&mut self) {
        if self.exposed { self.host.disconnect(); }
        let _ = self.host.gate().publication.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            (state & CHECKPOINT_WORK != 0 && state & !PUBLICATION_BUSY == self.stamp & !PUBLICATION_BUSY)
                .then_some(state & !(CHECKPOINT_WORK | CHECKPOINT_SEALED | FOLLOWER_MASK))
        });
    }
}

#[must_use]
pub struct FileAssembly {
    host: HostIo,
    waiting: bool,
}

impl FileAssembly {
    pub(crate) fn host(&self) -> &HostIo { &self.host }

    /// A closed, already materialized graph may owe a forced checkpoint.
    /// Stop admitting new installers, but let original jobs collect all
    /// their barriers. Only this bounded, still-owned assembly can wait.
    pub fn request_forced_commit(&mut self) {
        if !self.waiting {
            let _priority = self.host.gate().priority.lock().unwrap();
            self.host.gate().forced.fetch_add(1, Ordering::AcqRel);
            self.waiting = true;
        }
    }

    pub fn await_forced_commit(&mut self) -> Option<CheckpointTurn> {
        if !self.waiting { return None; }
        let turn = self.host.transactions().cut(CutPurpose::Forced)?;
        self.release_wait();
        Some(turn)
    }

    fn release_wait(&mut self) {
        if self.waiting {
            let _priority = self.host.gate().priority.lock().unwrap();
            self.host.gate().forced.fetch_sub(1, Ordering::Release);
            self.waiting = false;
        }
    }
}

impl Drop for FileAssembly {
    fn drop(&mut self) {
        self.release_wait();
        self.host.gate().file_assemblies.fetch_sub(1, Ordering::Release);
    }
}
