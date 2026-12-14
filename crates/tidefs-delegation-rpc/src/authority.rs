// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Dataset projection of the committed pool log. This is the deterministic apply
//! side, not a way of deciding which entries have committed. Replay all entries
//! (including unrelated slots) before serving. Never instantiate an empty table
//! on leader change or infer a committed slot from the receipt of a peer RPC.
use crate::{Access, BoundView, GrantOffer, PendingRecall, QualifiedReturn, Recall, Scope};
use rustls::pki_types::CertificateDer;
use std::num::NonZeroU64 as Nz;

mod attempt;
mod log_record;
pub mod pairing;
mod withdraw;
use attempt::LastAttempt;
pub use attempt::QueuePlan;

/// Maximum outstanding reservations in a dataset.
pub const MAX_HOLDERS: usize = 128;
const RELEASE_RECEIPTS: usize = 128;
const MAX_LEAF: usize = 16 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LogPosition {
    pub index: Nz,
    pub term: Nz,
    pub config: Nz,
}

/// Ordered source and sink, captured from one applied reservation table. This
/// is planning evidence; each participant must still pin its exact live grant.
#[derive(Clone)]
pub struct ReadPair {
    members: [(GrantOffer, CertificateDer<'static>); 2],
}
impl ReadPair {
    pub fn source(&self) -> &(GrantOffer, CertificateDer<'static>) {
        &self.members[0]
    }
    pub fn sink(&self) -> &(GrantOffer, CertificateDer<'static>) {
        &self.members[1]
    }
}
/// Supplied by trusted enrollment, not extracted from an offer or return packet.
#[derive(Clone, PartialEq, Eq)]
pub struct EnrolledHolder {
    pub scope: Scope,
    pub leaf: CertificateDer<'static>,
}
/// Independent retention permissions for one managed read grant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CacheTiers {
    #[default]
    None,
    Ram,
    Disk,
    Both,
}
impl CacheTiers {
    pub const fn new(ram: bool, disk: bool) -> Self {
        match (ram, disk) {
            (false, false) => Self::None,
            (true, false) => Self::Ram,
            (false, true) => Self::Disk,
            (true, true) => Self::Both,
        }
    }
    pub const fn ram(self) -> bool { matches!(self, Self::Ram | Self::Both) }
    pub const fn disk(self) -> bool { matches!(self, Self::Disk | Self::Both) }
    pub const fn allows(self, granted: Self) -> bool {
        (!granted.ram() || self.ram()) && (!granted.disk() || self.disk())
    }
}
#[derive(Clone)]
enum Action {
    Try(EnrolledHolder, Access, Nz, CacheTiers),
    Queue(EnrolledHolder, Nz),
    Withdraw(EnrolledHolder, Nz),
    Retire(EnrolledHolder),
    EnterMaintenance(u64),
    ResumeMaintenance(Nz),
    Read(EnrolledHolder),
    Wait(EnrolledHolder),
    Cancel(Nz),
    Activate(Nz),
    Recall { scope: Scope, grant: Nz },
    Release(PendingRecall),
    SurrenderDisk(EnrolledHolder, Nz),
}
/// An immutable proposal. Retransmit this same value, not a new acquire request.
/// Local planning commands compare `base`; returns match a pending recall.
/// Remote try-acquire compares a scoped sequence in the committed attempt ledger.
#[derive(Clone)]
pub struct ReservationCommand {
    pool: [u8; 16],
    dataset: [u8; 16],
    base: u64,
    action: Action,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum WriteStatus {
    Written,
    Closed,
    WrongRoot,
    Conflict,
    /// A committed filesystem decision that changed no member state.
    NoSpace,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WriteOutcome {
    pub index: Nz,
    pub root: [u8; 32],
    pub count: u32,
    pub status: WriteStatus,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Decision {
    Write(WriteOutcome),
    NoChange,
    Offered(GrantOffer),
    Waiting(Nz),
    Cancelled,
    Recalling,
    Released,
    HolderRetired(Nz),
    Busy,
    Stale,
    /// A queued attempt issued this serial. This is not a grant offer.
    Issued(Nz),
    MaintenanceHeld(Nz),
    MaintenanceResumed(Nz),
    /// A read grant with one retained peer RAM allowance.
    OfferedCached(GrantOffer),
    OfferedDisk(GrantOffer),
    OfferedBoth(GrantOffer),
    DiskSurrendered(Nz),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApplyError {
    OutOfOrder,
    WrongDataset,
    ChangedReadRoot,
    InvalidEnrollment,
    InvalidRecord,
}
struct Row {
    offer: GrantOffer,
    client: EnrolledHolder,
    closing: Option<LogPosition>,
    cached: bool,
    disk: bool,
    disk_surrendered: Option<Nz>,
}
/// A scoped poll or voluntary close can observe an open row, return its current
/// recall, or propose a recall that must commit before it can be delivered.
pub enum SelfClose {
    NoRecall,
    Pending(PendingRecall),
    Propose(ReservationCommand),
}
/// Diagnostic identity only. Not an offer, a permit, or a fence receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlockingGrant {
    pub holder: [u8; 16],
    pub incarnation: Nz,
    pub serial: Nz,
    pub mode: Access,
    pub recall_requested: bool,
}
/// One applied reservation snapshot for diagnostics; an empty list grants no access.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WriterWait {
    pub applied_index: Nz,
    pub blockers: Vec<BlockingGrant>,
}
/// A compare-and-set revision is the last resume index (zero at genesis).
/// A hold ID is the index of the transition that closed acquisition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MaintenanceState {
    pub revision: u64,
    pub hold: Option<Nz>,
}
pub struct Reservations {
    pool: [u8; 16],
    dataset: [u8; 16],
    pos: Option<LogPosition>,
    rows: Vec<Row>,
    waiting: Option<(Nz, EnrolledHolder)>,
    last_serial: u64,
    releases: std::collections::VecDeque<(PendingRecall, Nz)>,
    attempts: Vec<LastAttempt>,
    retired: Vec<(EnrolledHolder, Nz)>,
    maintenance: MaintenanceState,
    last_resumed_hold: Option<Nz>,
    cache_slots: Option<u8>,
    disk_slots: Option<u8>,
}
impl Reservations {
    pub fn from_genesis(pool: [u8; 16], dataset: [u8; 16]) -> Self {
        Self::with_peer_cache_slots(pool, dataset, None)
    }

    /// Configure an immutable per-dataset budget for this committed history.
    pub fn with_peer_cache_slots(pool: [u8; 16], dataset: [u8; 16], cache_slots: Option<u8>) -> Self {
        Self::with_peer_cache_limits(pool, dataset, cache_slots, None)
    }

    pub fn with_peer_cache_limits(pool: [u8; 16], dataset: [u8; 16], cache_slots: Option<u8>, disk_slots: Option<u8>) -> Self {
        Self {
            pool,
            dataset,
            pos: None,
            rows: Vec::new(),
            waiting: None,
            last_serial: 0,
            releases: Default::default(),
            attempts: Vec::new(),
            retired: Vec::new(),
            maintenance: MaintenanceState::default(),
            last_resumed_hold: None,
            cache_slots,
            disk_slots,
        }
    }
    pub fn applied_index(&self) -> Option<Nz> {
        self.pos.map(|p| p.index)
    }
    pub fn maintenance(&self) -> MaintenanceState {
        self.maintenance
    }
    /// Only the canonical block operator ingress may authorize these
    /// proposals. Apply compares the operands again under the reservation lock.
    pub fn hold_volume(&self, revision: u64) -> ReservationCommand {
        ReservationCommand { pool: self.pool, dataset: self.dataset, base: 0, action: Action::EnterMaintenance(revision) }
    }
    pub fn resume_volume(&self, hold: Nz) -> ReservationCommand {
        ReservationCommand { pool: self.pool, dataset: self.dataset, base: 0, action: Action::ResumeMaintenance(hold) }
    }
    fn enter_maintenance(&mut self, expected: u64, index: Nz) -> Decision {
        if expected != self.maintenance.revision {
            return Decision::Stale;
        }
        if let Some(hold) = self.maintenance.hold {
            return Decision::MaintenanceHeld(hold);
        }
        if !self.rows.is_empty() || self.waiting.is_some() {
            return Decision::Busy;
        }
        self.maintenance.hold = Some(index);
        Decision::MaintenanceHeld(index)
    }
    fn resume_maintenance(&mut self, exact: Nz, index: Nz) -> Decision {
        if self.maintenance.hold == Some(exact) {
            self.maintenance = MaintenanceState { revision: index.get(), hold: None };
            self.last_resumed_hold = Some(exact);
            return Decision::MaintenanceResumed(index);
        }
        if self.maintenance.hold.is_none() && self.last_resumed_hold == Some(exact) {
            return Decision::MaintenanceResumed(Nz::new(self.maintenance.revision).expect("recorded resume"));
        }
        Decision::Stale
    }
    fn cmd(&self, action: Action) -> ReservationCommand {
        ReservationCommand {
            pool: self.pool,
            dataset: self.dataset,
            base: self.pos.map_or(0, |p| p.index.get()),
            action,
        }
    }
    fn valid(&self, c: &EnrolledHolder) -> bool {
        c.scope.pool == self.pool
            && c.scope.dataset == self.dataset
            && !c.leaf.is_empty()
            && c.leaf.len() <= MAX_LEAF
    }
    pub fn acquire(
        &self,
        c: EnrolledHolder,
        mode: Access,
    ) -> Result<ReservationCommand, ApplyError> {
        if !self.valid(&c) {
            return Err(ApplyError::InvalidEnrollment);
        }
        Ok(self.cmd(match mode {
            Access::Read => Action::Read(c),
            Access::Write => Action::Wait(c),
        }))
    }
    /// Only canonical ingress that has matched the sealed enrollment may
    /// call this. No grant or ticket changes as a result of retirement.
    pub fn retire_holder(&self, c: &EnrolledHolder) -> Result<ReservationCommand, ApplyError> {
        if !self.valid(c) {
            return Err(ApplyError::InvalidEnrollment);
        }
        Ok(ReservationCommand {
            pool: self.pool,
            dataset: self.dataset,
            base: 0,
            action: Action::Retire(c.clone()),
        })
    }
    pub fn retirement_receipt(&self, c: &EnrolledHolder) -> Option<Nz> {
        self.retired.iter().find(|(owner, _)| owner == c).map(|(_, i)| *i)
    }
    fn retired_holder(&self, c: &EnrolledHolder) -> bool {
        self.retired.iter().any(|(owner, _)| owner.scope == c.scope || owner.leaf == c.leaf)
    }
    fn apply_retirement(&mut self, c: &EnrolledHolder, index: Nz) -> Decision {
        if let Some(first) = self.retirement_receipt(c) {
            return Decision::HolderRetired(first);
        }
        let matches = |owner: &EnrolledHolder| owner.scope == c.scope || owner.leaf == c.leaf;
        if self.retired_holder(c) || self.retired.len() >= MAX_HOLDERS {
            return Decision::Stale;
        }
        if self.rows.iter().any(|r| matches(&r.client))
            || self.waiting.as_ref().is_some_and(|(_, owner)| matches(owner))
        {
            return Decision::Busy;
        }
        self.retired.push((c.clone(), index));
        Decision::HolderRetired(index)
    }
    pub fn activate_writer(&self, ticket: Nz) -> ReservationCommand {
        self.cmd(Action::Activate(ticket))
    }
    pub fn cancel_writer(&self, ticket: Nz) -> ReservationCommand {
        self.cmd(Action::Cancel(ticket))
    }
    /// Caller must recheck inside committed apply (or an authority read barrier).
    pub fn open_leaf(
        &self,
        scope: Scope,
        grant: Nz,
        mode: Access,
    ) -> Option<&CertificateDer<'static>> {
        self.rows
            .iter()
            .find(|r| {
                r.offer.scope == scope
                    && r.offer.serial == grant
                    && r.closing.is_none()
                    && (mode == Access::Read || r.offer.mode == Access::Write)
            })
            .map(|r| &r.client.leaf)
    }
    /// Match the exact, still-open read-only offer under the apply lock. A
    /// writer's original view is not authoritative for immutable cache fills.
    pub fn read_leaf(&self, offer: GrantOffer) -> Option<&CertificateDer<'static>> {
        self.rows
            .iter()
            .find(|r| r.offer == offer && offer.mode == Access::Read && r.closing.is_none())
            .map(|r| &r.client.leaf)
    }
    pub fn read_pair(&self, source: GrantOffer, sink: GrantOffer) -> Option<ReadPair> {
        if source.scope.holder == sink.scope.holder
            || source.view.root_digest != sink.view.root_digest
        {
            return None;
        }
        let a = self.read_leaf(source)?;
        let b = self.read_leaf(sink)?;
        if a == b {
            return None;
        }
        Some(ReadPair {
            members: [(source, a.clone()), (sink, b.clone())],
        })
    }
    /// Includes a recalling writer so that already dispatched writes can get a
    /// committed refusal. This check is for routing, never for applying data.
    pub fn writer_leaf(&self, scope: Scope, grant: Nz) -> Option<&CertificateDer<'static>> {
        self.rows
            .iter()
            .find(|r| {
                r.offer.scope == scope && r.offer.serial == grant && r.offer.mode == Access::Write
            })
            .map(|r| &r.client.leaf)
    }
    /// Outstanding reservations include closing rows, not just holders still accepting work.
    pub fn blockers(&self) -> impl Iterator<Item = GrantOffer> + '_ {
        self.rows.iter().map(|r| r.offer)
    }
    /// No information for a foreign principal, stale ticket or completed attempt.
    pub fn writer_wait(&self, owner: &EnrolledHolder, ticket: Nz) -> Option<WriterWait> {
        if self.own_waiting_ticket(owner)? != ticket {
            return None;
        }
        self.reservation_snapshot()
    }
    /// A pending ticket is visible only to the same enrolled leaf and scope.
    pub fn own_waiting_ticket(&self, owner: &EnrolledHolder) -> Option<Nz> {
        let (ticket, enrolled) = self.waiting.as_ref()?;
        (enrolled == owner).then_some(*ticket)
    }
    /// Local applied projection only. A network caller must be authorized and
    /// pass a current leader read barrier before using it as live status.
    pub fn reservation_snapshot(&self) -> Option<WriterWait> {
        Some(WriterWait {
            applied_index: self.pos?.index,
            blockers: self
                .rows
                .iter()
                .map(|r| BlockingGrant {
                    holder: r.offer.scope.holder,
                    incarnation: r.offer.scope.incarnation,
                    serial: r.offer.serial,
                    mode: r.offer.mode,
                    recall_requested: r.closing.is_some(),
                })
                .collect(),
        })
    }
    pub fn waiting_ticket(&self) -> Option<Nz> {
        self.waiting.as_ref().map(|(ticket, _)| *ticket)
    }
    pub fn recall(&self, offer: GrantOffer) -> Result<ReservationCommand, ApplyError> {
        if (offer.scope.pool, offer.scope.dataset) != (self.pool, self.dataset) {
            return Err(ApplyError::WrongDataset);
        }
        Ok(self.cmd(Action::Recall {
            scope: offer.scope,
            grant: offer.serial,
        }))
    }
    /// A snapshot safe to take out of the apply loop during the TLS exchange.
    pub fn pending(&self, scope: Scope, grant: Nz) -> Option<PendingRecall> {
        let current = self.pos?;
        let row = self
            .rows
            .iter()
            .find(|r| r.offer.scope == scope && r.offer.serial == grant)?;
        let r = row.closing?;
        if (r.term, r.config) != (current.term, current.config) {
            return None;
        }
        Some(PendingRecall {
            recall: Recall {
                scope,
                grant,
                term: r.term,
                config: r.config,
                correlation: r.index,
            },
            holder_leaf: row.client.leaf.clone(),
        })
    }
    /// Prepare a callback only from the applied row. A closing row can no
    /// longer produce an offer, even while a new term needs a fresh recall.
    pub fn callback(&self, scope: Scope, grant: Nz) -> Option<crate::control::Delivery> {
        use crate::control::{Delivery, Message};
        let row = self
            .rows
            .iter()
            .find(|r| r.offer.scope == scope && r.offer.serial == grant)?;
        let message = if row.closing.is_some() {
            Message::Recall(self.pending(scope, grant)?.recall)
        } else {
            let pos = self.pos?;
            Message::Offer {
                grant: row.offer,
                term: pos.term,
                config: pos.config,
            }
        };
        Some(Delivery {
            message,
            holder_leaf: row.client.leaf.clone(),
        })
    }
    pub fn self_close(&self, scope: Scope, grant: Nz, leaf: &[u8]) -> Option<SelfClose> {
        self.close_plan(scope, grant, leaf, true)
    }
    /// A holder may ask to close only its own exact row. None means unknown,
    /// not a successful return. A repeated request reuses the pending round
    /// unless a newer committed term/configuration invalidated it.
    pub fn close_plan(
        &self,
        scope: Scope,
        grant: Nz,
        leaf: &[u8],
        voluntary: bool,
    ) -> Option<SelfClose> {
        let row = self.rows.iter().find(|r| {
            r.offer.scope == scope && r.offer.serial == grant && r.client.leaf.as_ref() == leaf
        })?;
        Some(if !voluntary && row.closing.is_none() {
            SelfClose::NoRecall
        } else if let Some(p) = self.pending(scope, grant) {
            SelfClose::Pending(p)
        } else {
            SelfClose::Propose(self.recall(row.offer).ok()?)
        })
    }
    /// Receipts can acknowledge only prior exact release entries. Evicting
    /// the oldest receipt can lose an acknowledgement, never revive a row.
    pub fn release_receipt(&self, p: &PendingRecall) -> Option<Nz> {
        self.releases.iter().find(|(r, _)| r == p).map(|(_, i)| *i)
    }
    pub fn propose_return(&self, evidence: &QualifiedReturn<'_>) -> Option<ReservationCommand> {
        let r = &evidence.0.recall;
        let p = self.pending(r.scope, r.grant)?;
        evidence.matches(&p).then(|| self.cmd(Action::Release(p)))
    }
    pub fn surrender_disk(&self, client: &EnrolledHolder, grant: Nz) -> Option<QueuePlan> {
        let row = self.rows.iter().find(|r| {
            r.client == *client && r.offer.serial == grant && r.offer.mode == Access::Read
        })?;
        if let Some(index) = row.disk_surrendered {
            return Some(QueuePlan::Reply(Decision::DiskSurrendered(index)));
        }
        if !row.disk || row.closing.is_some() {
            return None;
        }
        Some(QueuePlan::Propose(ReservationCommand {
            pool: self.pool,
            dataset: self.dataset,
            base: 0,
            action: Action::SurrenderDisk(client.clone(), grant),
        }))
    }

    fn apply_disk_surrender(&mut self, client: &EnrolledHolder, grant: Nz, index: Nz) -> Decision {
        let Some(row) = self.rows.iter_mut().find(|r| {
            r.client == *client && r.offer.serial == grant && r.offer.mode == Access::Read
        }) else {
            return Decision::Stale;
        };
        if let Some(index) = row.disk_surrendered {
            return Decision::DiskSurrendered(index);
        }
        if !row.disk || row.closing.is_some() {
            return Decision::Stale;
        }
        row.disk = false;
        row.disk_surrendered = Some(index);
        Decision::DiskSurrendered(index)
    }

    fn issue(&mut self, c: EnrolledHolder, mode: Access, view: BoundView, wants_cache: CacheTiers) -> Decision {
        // Every issue uses its own distinct log slot, so a valid next log index
        // implies there is still space for a new serial. Never wrap on overflow.
        let Some(serial) = self.last_serial.checked_add(1).and_then(Nz::new) else {
            return Decision::Busy;
        };
        let offer = GrantOffer {
            scope: c.scope,
            serial,
            mode,
            view,
        };
        // Recall changes access, not charge. Only the exact committed
        // release removes this row.
        let cached = wants_cache.ram() && mode == Access::Read && self.cache_slots.is_some_and(|slots| {
            let limit = usize::from(slots).min(MAX_HOLDERS);
            self.rows.iter().filter(|row| row.cached).count() < limit
        });
        let disk = wants_cache.disk() && mode == Access::Read && self.disk_slots.is_some_and(|slots| {
            self.rows.iter().filter(|row| row.disk).count() < usize::from(slots).min(MAX_HOLDERS)
        });
        self.rows.push(Row {
            offer,
            client: c,
            closing: None,
            cached,
            disk,
            disk_surrendered: None,
        });
        self.last_serial = serial.get();
        match CacheTiers::new(cached, disk) {
            CacheTiers::None => Decision::Offered(offer),
            CacheTiers::Ram => Decision::OfferedCached(offer),
            CacheTiers::Disk => Decision::OfferedDisk(offer),
            CacheTiers::Both => Decision::OfferedBoth(offer),
        }
    }
    /// Trusted pool-applier callback. `root` is this dataset's logical view at
    /// this COMMITTED index, not a caller's requested root. `None` represents
    /// a non-reservation slot. Errors indicate incompatible replay input and
    /// leave state unchanged; a decided refusal still consumes its log slot.
    pub fn apply_committed(
        &mut self,
        pos: LogPosition,
        root: [u8; 32],
        cmd: Option<&ReservationCommand>,
    ) -> Result<Decision, ApplyError> {
        let base = self.pos.map_or(0, |p| p.index.get());
        if base.checked_add(1) != Some(pos.index.get())
            || self
                .pos
                .is_some_and(|p| pos.term < p.term || pos.config < p.config)
        {
            return Err(ApplyError::OutOfOrder);
        }
        if cmd.is_some_and(|c| (c.pool, c.dataset) != (self.pool, self.dataset)) {
            return Err(ApplyError::WrongDataset);
        }
        if cmd.is_some_and(|c| !CacheTiers::new(self.cache_slots.is_some(), self.disk_slots.is_some()).allows(c.requested_tiers())) {
            return Err(ApplyError::InvalidRecord);
        }
        if self
            .rows
            .iter()
            .any(|r| r.offer.mode == Access::Read && r.offer.view.root_digest != root)
        {
            return Err(ApplyError::ChangedReadRoot);
        }
        self.pos = Some(pos);
        let view = BoundView {
            applied_index: pos.index,
            root_digest: root,
        };
        let Some(cmd) = cmd else {
            return Ok(Decision::NoChange);
        };
        // Remote try-acquire orders by its own scoped sequence, not by an
        // incidental voter-local preparation slot. Replay and admission are
        // one apply step, even for two concurrently submitted duplicates.
        if let Action::Try(c, mode, seq, wants_cache) = &cmd.action {
            return Ok(self.apply_attempt(c, *mode, *seq, view, *wants_cache));
        }
        if let Action::Queue(c, seq) = &cmd.action {
            return Ok(self.apply_queue(c, *seq, view, pos));
        }
        if let Action::Withdraw(c, seq) = &cmd.action {
            return Ok(self.apply_withdraw(c, *seq));
        }
        if let Action::SurrenderDisk(client, grant) = &cmd.action {
            return Ok(self.apply_disk_surrender(client, *grant, pos.index));
        }
        if let Action::Retire(c) = &cmd.action {
            return Ok(self.apply_retirement(c, pos.index));
        }
        match cmd.action {
            Action::EnterMaintenance(expected) => return Ok(self.enter_maintenance(expected, pos.index)),
            Action::ResumeMaintenance(hold) => return Ok(self.resume_maintenance(hold, pos.index)),
            Action::Read(_) | Action::Wait(_) | Action::Activate(_) if self.maintenance.hold.is_some() => {
                return Ok(Decision::Busy);
            }
            _ => {}
        }
        // Releases are idempotent on their entire outstanding round, including
        // leaf, term and config. Do not lose one because a different reader
        // returned while this one was in flight. All other commands are CAS.
        if cmd.base != base && !matches!(cmd.action, Action::Release(_)) {
            return Ok(Decision::Stale);
        }
        let result = match &cmd.action {
            Action::Try(..) | Action::Queue(..) | Action::Withdraw(..) | Action::Retire(_)
            | Action::EnterMaintenance(_) | Action::ResumeMaintenance(_) | Action::SurrenderDisk(..) => {
                unreachable!("handled above")
            }
            Action::Read(c) | Action::Wait(c) => {
                if self.retired_holder(c) {
                    return Ok(Decision::Stale);
                }
                // The old incarnation of a cache domain still blocks its new
                // one; do not let an active leaf represent two different scopes.
                let collides = self
                    .rows
                    .iter()
                    .any(|r| r.client.scope.holder == c.scope.holder || r.client.leaf == c.leaf);
                if self.waiting.is_some() || collides {
                    Decision::Busy
                } else if matches!(cmd.action, Action::Wait(_)) {
                    self.waiting = Some((pos.index, c.clone()));
                    Decision::Waiting(pos.index)
                } else if self.rows.len() >= MAX_HOLDERS
                    || self.rows.iter().any(|r| r.offer.mode == Access::Write)
                {
                    Decision::Busy
                } else {
                    self.issue(c.clone(), Access::Read, view, CacheTiers::None)
                }
            }
            Action::Activate(id) => match &self.waiting {
                Some((ticket, _)) if ticket == id && !self.rows.is_empty() => Decision::Busy,
                Some((ticket, c)) if ticket == id => {
                    let c = c.clone();
                    self.waiting = None;
                    let d = self.issue(c, Access::Write, view, CacheTiers::None);
                    self.resolve_ticket(*id, d);
                    d
                }
                _ => Decision::Stale,
            },
            Action::Cancel(id)
                if self
                    .waiting
                    .as_ref()
                    .is_some_and(|(ticket, _)| ticket == id) =>
            {
                self.waiting = None;
                self.resolve_ticket(*id, Decision::Cancelled);
                Decision::Cancelled
            }
            Action::Cancel(_) => Decision::Stale,
            Action::Recall { scope, grant } => match self
                .rows
                .iter_mut()
                .find(|r| r.offer.scope == *scope && r.offer.serial == *grant)
            {
                Some(r) => {
                    r.closing = Some(pos);
                    Decision::Recalling
                }
                None => Decision::Stale,
            },
            Action::Release(p) => {
                let r = &p.recall;
                if self.pending(r.scope, r.grant).as_ref() != Some(p) {
                    Decision::Stale
                } else {
                    self.rows
                        .retain(|row| row.offer.scope != r.scope || row.offer.serial != r.grant);
                    if self.releases.len() == RELEASE_RECEIPTS {
                        self.releases.pop_front();
                    }
                    self.releases.push_back((p.clone(), pos.index));
                    Decision::Released
                }
            }
        };
        Ok(result)
    }
}
