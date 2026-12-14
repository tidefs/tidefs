// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Enrollment-bound acquisition. The explicit queued-write operation can
//! recall conflicting rows but cannot release them. Try-acquire never queues.
use super::{
    wire::{HEADER, bad, body, header, n, nz, send, server_id},
    *,
};
use crate::block_learner::{MAX_DESCRIPTOR, MAX_LEAF};
use crate::block_replacement::{MAX_REPLACEMENT, Replacement, SavedBlockRoute};
use tidefs_delegation_rpc::{
    Access, BoundView, GrantOffer, Holder, Scope,
    authority::{CacheTiers, Decision, EnrolledHolder, MaintenanceState, QueuePlan},
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
#[path = "wait_status.rs"]
mod wait_status;
pub use wait_status::VolumeReservations;
const CALL: u16 = 0x0305;
const REPLY: u16 = 0x0306;
const DOMAIN_OFFSET: usize = 41;
const REQUEST: usize = DOMAIN_OFFSET + 32;
const ROSTER_REQUEST: usize = REQUEST + 32; // expected sealed block admission roster
const RESULT: usize = 81;
const RETIRE: u8 = 9;
const MAINT_STATUS: u8 = 10;
const MAINT_ENTER: u8 = 11;
const MAINT_RESUME: u8 = 12;
const LEARNER_ADMIT: u8 = 13;
const LEARNER_CONFIRM: u8 = 14;
const REPLACEMENT: u8 = 15;
const PUBLISHED_ROUTE: u8 = 16;
const CACHED_READ: u8 = 17;
const CACHED_OFFER: u8 = 7;
const DISK_READ: u8 = 18;
const BOTH_READ: u8 = 19;
const DISK_OFFER: u8 = 8;
const BOTH_OFFER: u8 = 9;
const SURRENDER_DISK: u8 = 20;
const DISK_SURRENDERED: u8 = 11;

fn charged_offer(code: u8) -> CacheTiers {
    match code {
        CACHED_OFFER => CacheTiers::Ram,
        DISK_OFFER => CacheTiers::Disk,
        BOTH_OFFER => CacheTiers::Both,
        _ => CacheTiers::None,
    }
}
const LEARNER_REPLY: usize = 32 + LearnerFrontier::LEN;
const MAX_ADMISSION: usize = 2 + MAX_DESCRIPTOR + MAX_LEAF;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LearnerAdmission {
    Admitted(Nz),
    Occupied,
}


#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaintenanceOp {
    Status,
    Enter(u64),
    Resume(Nz),
}
/// Replacement phase applied by a voter after a fresh quorum check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplacementStatus {
    Original,
    Prepared { intent: Nz, retired: u64 },
    Joint { intent: Nz, retired: u64 },
    Committed { intent: Nz, retired: u64 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaintenanceReply {
    Status(Nz, MaintenanceState, ReplacementStatus),
    Held(Nz),
    Resumed(Nz),
    Busy,
    Stale,
}
pub(super) fn operator_scope(d: &Domain) -> Scope {
    // Not a holder identity. Authentication uses the enrolled operator key and a live TLS leaf.
    Scope { pool: d.pool, dataset: d.dataset, holder: [0; 16], incarnation: Nz::MIN }
}
#[derive(Clone)]
pub struct Enrollment {
    pub holder: EnrolledHolder,
    pub maximum: Access,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TryGrant {
    Granted(GrantOffer),
    Busy,
    Stale,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Retirement {
    Retired(Nz),
    Busy,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueueResult {
    Granted(GrantOffer),
    Waiting(Nz),
    Busy,
    Stale,
    Cancelled,
    /// Historical serial only, never installed in the holder gate.
    Issued(Nz),
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Try(Access, CacheTiers),
    Queue,
    Cancel,
    Withdraw,
}
impl Op {
    fn byte(self) -> u8 {
        match self {
            Self::Try(Access::Read, CacheTiers::None) => 1,
            Self::Try(Access::Read, CacheTiers::Ram) => CACHED_READ,
            Self::Try(Access::Read, CacheTiers::Disk) => DISK_READ,
            Self::Try(Access::Read, CacheTiers::Both) => BOTH_READ,
            Self::Try(Access::Write, _) => 2,
            Self::Queue => 3,
            Self::Cancel => 4,
            Self::Withdraw => 5,
        }
    }
    fn requested(self) -> CacheTiers {
        match self { Self::Try(Access::Read, tiers) => tiers, _ => CacheTiers::None }
    }
    fn mode(self) -> Access {
        if matches!(self, Self::Try(Access::Read, _)) {
            Access::Read
        } else {
            Access::Write
        }
    }
}
fn reissued_ticket_call(opcode: u8, len: usize) -> bool {
    len == ROSTER_REQUEST && (opcode == wait_status::VOLUME_QUERY || opcode == Op::Cancel.byte())
}

fn digest(h: &[u8; HEADER], b: &[u8]) -> [u8; 32] {
    let mut d = blake3::Hasher::new();
    d.update(b"TIDEFS:TRY-GRANT:v1\0");
    d.update(h);
    d.update(b);
    *d.finalize().as_bytes()
}
impl Server {
    /// Fixed filesystem carrier enrollment; block enrollment comes from its sealed roster.
    pub fn with_enrollment(mut self, rows: Vec<Enrollment>) -> io::Result<Self> {
        if !self.domain.filesystem || rows.len() > 128
            || rows.iter().enumerate().any(|(i, r)| {
                let h = &r.holder;
                h.scope.pool != self.domain.pool
                    || h.scope.dataset != self.domain.dataset
                    || h.leaf.is_empty()
                    || h.leaf.len() > 16 * 1024
                    || h.leaf == self.service_leaf
                    || rows[..i]
                        .iter()
                        .any(|o| o.holder.leaf == h.leaf || o.holder.scope.holder == h.scope.holder)
            })
        {
            return Err(denied());
        }
        self.enrollment = rows;
        Ok(self)
    }
    pub(super) async fn acquire(
        &self,
        s: &mut (impl AsyncRead + AsyncWrite + Unpin),
        leaf: &CertificateDer<'static>,
        is_operator: bool,
        direct: bool,
        v: &Voter,
    ) -> io::Result<()> {
        let e = self
            .enrollment
            .iter()
            .find(|e| &e.holder.leaf == leaf);
        let mut h = [0; HEADER];
        s.read_exact(&mut h).await?;
        let scope = if is_operator {
            operator_scope(&self.domain)
        } else if let Some(e) = e {
            e.holder.scope
        } else if direct && self.domain.canonical_volume() {
            // A reissue claims its original scope. The operation allowlist
            // below still requires the live leaf to match that enrollment.
            Scope {
                pool: self.domain.pool,
                dataset: self.domain.dataset,
                holder: h[36..52].try_into().unwrap(),
                incarnation: nz(&h, 52)?,
            }
        } else {
            return Err(denied());
        };
        let round = nz(&h, 60)?;
        let len = u32::from_le_bytes(h[16..20].try_into().unwrap()) as usize;
        if len != REQUEST && len != ROSTER_REQUEST
            && !(is_operator && (ROSTER_REQUEST + 1..=ROSTER_REQUEST + MAX_REPLACEMENT.max(MAX_ADMISSION)).contains(&len))
        {
            return Err(bad());
        }
        if h != header(
            scope.pool,
            scope.holder,
            scope.incarnation,
            round,
            CALL,
            len,
        ) {
            return Err(denied());
        }
        let b = body(s, len).await?;
        if b[..16] != scope.dataset
            || n(&b, 16) != self.id
            || nz(&b, 24)? != self.inc
            || b[DOMAIN_OFFSET..REQUEST] != self.domain.wire_root()
        {
            return Err(bad());
        }
        let e = if !is_operator && e.is_none() {
            let original = self.reissued_block_holder(scope, leaf).ok_or_else(denied)?;
            // A reissued writer may inspect or cancel its original ticket.
            // The same scope, sealed roster and barrier checks still run below.
            // Route discovery remains available to both holder roles.
            if b[40] != PUBLISHED_ROUTE
                && !(original.maximum == Access::Write && reissued_ticket_call(b[40], len))
            {
                return Err(denied());
            }
            Some(original)
        } else {
            e
        };
        let hash = digest(&h, &b);
        if b[40] == PUBLISHED_ROUTE {
            if len != ROSTER_REQUEST || n(&b, 32) != 0 || v.block_genesis_seal() != Some(b[REQUEST..].try_into().unwrap()) {
                return Err(denied());
            }
            // Discovery is historical, not a read barrier and never a grant.
            // Even a follower may return its immutable committed successor.
            let mut reply = hash.to_vec();
            if let Some((_, plan)) = v.published_replacement() { reply.extend(plan.encode()); }
            return send(s, &header(scope.pool, server_id(self.id), self.inc, round, REPLY, reply.len()), &reply).await;
        }
        if !v.holds_service()
            && (!is_operator || !matches!(b[40], REPLACEMENT | MAINT_STATUS | MAINT_RESUME)) {
            return Err(denied());
        }
        if b[40] == REPLACEMENT {
            if !is_operator || len <= ROSTER_REQUEST || n(&b, 32) != 0 {
                return Err(denied());
            }
            let membership = self.block_membership.as_ref().ok_or_else(denied)?;
            let seal = b[REQUEST..ROSTER_REQUEST].try_into().unwrap();
            if self.roster != Some(seal) { return Err(denied()); }
            let plan = Replacement::decode(&b[ROSTER_REQUEST..])?;
            let mut reply = hash.to_vec();
            let index = v.replace_block_voter(seal, plan, &membership.net,
                &membership.roster, membership.roots.clone()).await?;
            reply.extend(index.map_or(0, Nz::get).to_le_bytes());
            return send(s, &header(scope.pool, server_id(self.id), self.inc, round, REPLY, reply.len()), &reply).await;
        }
        if matches!(b[40], LEARNER_ADMIT | LEARNER_CONFIRM) {
            if !is_operator || len < ROSTER_REQUEST {
                return Err(denied());
            }
            let membership = self.block_membership.as_ref().ok_or_else(denied)?;
            let seal = b[REQUEST..ROSTER_REQUEST].try_into().unwrap();
            let mut reply = [0; LEARNER_REPLY];
            reply[..32].copy_from_slice(&hash);
            let result = if b[40] == LEARNER_ADMIT && n(&b, 32) == 0 {
                let extra = &b[ROSTER_REQUEST..];
                let size = u16::from_le_bytes(extra.get(..2).ok_or_else(bad)?.try_into().unwrap()) as usize;
                if size > MAX_DESCRIPTOR {
                    return Err(bad());
                }
                let (descriptor, leaf) = extra[2..].split_at_checked(size).ok_or_else(bad)?;
                let candidate = BlockLearner::decode(descriptor)?;
                // The public DER is evidence for admission, never WAL data.
                let verified = BlockLearner::verified(candidate.addr, candidate.name.clone(),
                    &CertificateDer::from(leaf), &membership.roster, membership.roots.clone())?;
                if verified != candidate {
                    return Err(denied());
                }
                if let Some(index) = v.admit_block_learner(seal, candidate).await? {
                    reply[32..40].copy_from_slice(&index.get().to_le_bytes());
                }
                &reply[..40]
            } else if b[40] == LEARNER_CONFIRM && len == ROSTER_REQUEST {
                let hold = nz(&b, 32)?;
                if let Some(frontier) = v.confirm_block_learner(seal, hold, &membership.net).await? {
                    reply[32..].copy_from_slice(&frontier.encode());
                }
                &reply[..]
            } else {
                return Err(bad());
            };
            return send(s, &header(scope.pool, server_id(self.id), self.inc, round, REPLY, result.len()), result).await;
        }
        if matches!(b[40], MAINT_STATUS | MAINT_ENTER | MAINT_RESUME) {
            if !is_operator || len != ROSTER_REQUEST || !self.domain.canonical_volume() {
                return Err(denied());
            }
            let operand = n(&b, 32);
            let op = match b[40] {
                MAINT_STATUS if operand == 0 => MaintenanceOp::Status,
                MAINT_ENTER => MaintenanceOp::Enter(operand),
                MAINT_RESUME => MaintenanceOp::Resume(nz(&b, 32)?),
                _ => return Err(bad()),
            };
            let decision = v.volume_maintenance(b[REQUEST..].try_into().unwrap(), op).await?;
            let mut reply = [0; RESULT];
            reply[..32].copy_from_slice(&hash);
            let (kind, index) = match decision {
                MaintenanceReply::Status(index, state, replacement) => {
                    use ReplacementStatus::*;
                    let (phase, intent, retired) = match replacement {
                        Original => (0, 0, 0),
                        Prepared { intent, retired } => (1, intent.get(), retired),
                        Joint { intent, retired } => (2, intent.get(), retired),
                        Committed { intent, retired } => (3, intent.get(), retired),
                    };
                    reply[57] = phase;
                    reply[58] = retired as u8;
                    reply[59..67].copy_from_slice(&intent.to_le_bytes());
                    reply[41..49].copy_from_slice(&state.revision.to_le_bytes());
                    reply[49..57].copy_from_slice(&state.hold.map_or(0, Nz::get).to_le_bytes());
                    (8, index.get())
                }
                MaintenanceReply::Held(index) => (9, index.get()),
                MaintenanceReply::Resumed(index) => (10, index.get()),
                MaintenanceReply::Busy => (2, 0),
                MaintenanceReply::Stale => (3, 0),
            };
            reply[32] = kind;
            reply[33..41].copy_from_slice(&index.to_le_bytes());
            return send(s, &header(scope.pool, server_id(self.id), self.inc, round, REPLY, RESULT), &reply).await;
        }
        let seq = nz(&b, 32)?;
        let filesystem_status = b[40] == wait_status::FILESYSTEM_BUSY_QUERY;
        let volume_status = b[40] == wait_status::VOLUME_QUERY;
        let retire = b[40] == RETIRE;
        if volume_status || retire {
            if len != ROSTER_REQUEST || !self.domain.canonical_volume() || seq != Nz::MIN {
                return Err(denied());
            }
        } else if b[40] == Op::Cancel.byte() && len == ROSTER_REQUEST {
            if !self.domain.canonical_volume()
                || v.block_genesis_seal() != Some(b[REQUEST..].try_into().unwrap())
            {
                return Err(denied());
            }
        } else if len != REQUEST {
            return Err(bad());
        }
        if b[40] == SURRENDER_DISK {
            if is_operator || self.domain.peer_disk_slots.is_none()
                || !self.domain.canonical_volume() || v.block_genesis_seal().is_none()
            {
                return Err(denied());
            }
            let client = &e.as_ref().ok_or_else(denied)?.holder;
            v.barrier().await?;
            let (decision, _proposed) = match v.inspect(|table| table.surrender_disk(client, seq)) {
                Some(QueuePlan::Reply(d)) => (d, false),
                Some(QueuePlan::Propose(cmd)) => (v.propose(&cmd).await?.1, true),
                None => (Decision::Stale, false),
            };
            let mut reply = [0; RESULT];
            reply[..32].copy_from_slice(&hash);
            reply[32] = match decision {
                Decision::DiskSurrendered(index) => {
                    #[cfg(feature = "fixture-disk-surrender-reply")]
                    if disk_surrender_reply_fault(self.id, seq, index, _proposed) {
                        return Err(io::ErrorKind::ConnectionAborted.into());
                    }
                    reply[33..41].copy_from_slice(&index.get().to_le_bytes());
                    DISK_SURRENDERED
                }
                Decision::Stale => 3,
                _ => return Err(bad()),
            };
            return send(s, &header(scope.pool, server_id(self.id), self.inc, round, REPLY, RESULT), &reply).await;
        }
        if retire {
            let c = &e.ok_or_else(denied)?.holder;
            let decision = v.retire_block_holder(c, b[REQUEST..].try_into().unwrap()).await?;
            let mut reply = [0; RESULT];
            reply[..32].copy_from_slice(&hash);
            reply[32] = match decision {
                Decision::HolderRetired(index) => {
                    reply[33..41].copy_from_slice(&index.get().to_le_bytes());
                    7
                }
                Decision::Busy => 2,
                _ => return Err(denied()),
            };
            return send(s, &header(scope.pool, server_id(self.id), self.inc, round, REPLY, RESULT), &reply).await;
        }
        if wait_status::query(b[40]) {
            let reply = if volume_status {
                let writer = if is_operator {
                    None
                } else {
                    Some(&e.filter(|e| e.maximum == Access::Write).ok_or_else(denied)?.holder)
                };
                v.volume_reservation_status(b[REQUEST..].try_into().unwrap(), writer)
                    .await?.encode(hash)
            } else {
                let e = e.ok_or_else(denied)?;
                if e.maximum != Access::Write || (filesystem_status && !self.domain.filesystem) {
                    return Err(denied());
                }
                v.barrier().await?;
                let snapshot = v.inspect(|t| {
                    if filesystem_status {
                        t.busy_writer_reservations(&e.holder, seq)
                    } else {
                        t.writer_wait(&e.holder, seq)
                    }
                });
                wait_status::encode(hash, snapshot.as_ref())
            };
            return send(
                s,
                &header(
                    scope.pool,
                    server_id(self.id),
                    self.inc,
                    round,
                    wait_status::REPLY,
                    reply.len(),
                ),
                &reply,
            )
            .await;
        }
        let e = e.ok_or_else(denied)?;
        let c = &e.holder;
        let op = match b[40] {
            1 => Op::Try(Access::Read, CacheTiers::None),
            CACHED_READ if self.domain.peer_cache_slots.is_some() => Op::Try(Access::Read, CacheTiers::Ram),
            DISK_READ if self.domain.peer_disk_slots.is_some() => Op::Try(Access::Read, CacheTiers::Disk),
            BOTH_READ if self.domain.peer_cache_slots.is_some() && self.domain.peer_disk_slots.is_some() =>
                Op::Try(Access::Read, CacheTiers::Both),
            2 if e.maximum == Access::Write => Op::Try(Access::Write, CacheTiers::None),
            3 if e.maximum == Access::Write => Op::Queue,
            4 if e.maximum == Access::Write => Op::Cancel,
            5 if e.maximum == Access::Write => Op::Withdraw,
            _ => return Err(denied()),
        };
        v.barrier().await?;
        let plan = |t: &tidefs_delegation_rpc::authority::Reservations| -> io::Result<QueuePlan> {
            Ok(match op {
                Op::Try(m, cache) => match t.prior_attempt_with_tiers(c, m, seq, cache) {
                    Some(d) => QueuePlan::Reply(d),
                    None => {
                        QueuePlan::Propose(t.try_acquire_with_tiers(c.clone(), m, seq, cache).map_err(|_| denied())?)
                    }
                },
                Op::Queue => t.queue_writer(c, seq).map_err(|_| denied())?,
                Op::Cancel => t.cancel_queued(c, seq),
                Op::Withdraw => t.withdraw_queue(c, seq).map_err(|_| denied())?,
            })
        };
        let d = match v.inspect(plan)? {
            QueuePlan::Reply(d) => d,
            QueuePlan::Propose(cmd) => match v.propose(&cmd).await?.1 {
                // Activation and cancellation use the applied-slot CAS. An unrelated
                // committed entry can race the proposal without deciding the attempt.
                Decision::Stale => match v.inspect(plan)? {
                    QueuePlan::Reply(d) => d,
                    QueuePlan::Propose(_) => return Err(io::ErrorKind::WouldBlock.into()),
                },
                d => d,
            },
        };
        let mut reply = [0; RESULT];
        reply[..32].copy_from_slice(&hash);
        let code = match d {
            Decision::OfferedCached(_) => CACHED_OFFER,
            Decision::OfferedDisk(_) => DISK_OFFER,
            Decision::OfferedBoth(_) => BOTH_OFFER,
            _ => 1,
        };
        reply[32] = match d {
            Decision::Offered(o) | Decision::OfferedCached(o) | Decision::OfferedDisk(o) | Decision::OfferedBoth(o)
                if o.scope == scope
                    && o.mode == op.mode()
                    && !matches!(op, Op::Cancel | Op::Withdraw)
                    && op.requested().allows(charged_offer(code)) =>
            {
                reply[33..41].copy_from_slice(&o.serial.get().to_le_bytes());
                reply[41..49].copy_from_slice(&o.view.applied_index.get().to_le_bytes());
                reply[49..].copy_from_slice(&o.view.root_digest);
                code
            }
            Decision::Waiting(t) if op == Op::Queue => {
                reply[33..41].copy_from_slice(&t.get().to_le_bytes());
                4
            }
            Decision::Cancelled if matches!(op, Op::Cancel | Op::Withdraw) => 5,
            Decision::Issued(g) if op == Op::Withdraw => {
                reply[33..41].copy_from_slice(&g.get().to_le_bytes());
                6
            }
            Decision::Busy => 2,
            Decision::Stale => 3,
            _ => return Err(bad()),
        };
        send(
            s,
            &header(
                scope.pool,
                server_id(self.id),
                self.inc,
                round,
                REPLY,
                RESULT,
            ),
            &reply,
        )
        .await
    }
}
impl Client {
    /// Retire the exact enrolled identity, without creating a holder or
    /// exchanging a grant. A transport error does not decide the outcome.
    pub async fn retire_block_holder(
        &self, id: u64, scope: tidefs_delegation_rpc::Scope, roster: [u8; 32],
    ) -> io::Result<Retirement> {
        if !self.domain.canonical_volume()
            || (scope.pool, scope.dataset) != (self.domain.pool, self.domain.dataset)
        {
            return Err(bad());
        }
        let b = self.acquire_exchange(id, scope, RETIRE, Nz::MIN.get(), Some(roster)).await?;
        match b[32] {
            7 if b[41..].iter().all(|&x| x == 0) => Ok(Retirement::Retired(nz(&b, 33)?)),
            2 if b[33..].iter().all(|&x| x == 0) => Ok(Retirement::Busy),
            _ => Err(bad()),
        }
    }
    pub async fn volume_maintenance(
        &self, id: u64, roster: [u8; 32], op: MaintenanceOp,
    ) -> io::Result<MaintenanceReply> {
        if !self.domain.canonical_volume() {
            return Err(bad());
        }
        let (opcode, operand) = match op {
            MaintenanceOp::Status => (MAINT_STATUS, 0),
            MaintenanceOp::Enter(revision) => (MAINT_ENTER, revision),
            MaintenanceOp::Resume(hold) => (MAINT_RESUME, hold.get()),
        };
        let b = self.acquire_exchange(id, operator_scope(&self.domain), opcode, operand, Some(roster)).await?;
        Ok(match (op, b[32]) {
            (MaintenanceOp::Status, 8) if b[67..].iter().all(|&x| x == 0) => {
                let index = nz(&b, 33)?;
                let revision = n(&b, 41);
                let hold = Nz::new(n(&b, 49));
                if revision > index.get() || hold.is_some_and(|h| h.get() <= revision || h > index) {
                    return Err(bad());
                }
                let retired = u64::from(b[58]);
                let replacement = match (b[57], retired, n(&b, 59)) {
                    (0, 0, 0) => ReplacementStatus::Original,
                    (phase @ 1..=3, 1..=3, intent) => {
                        let intent = Nz::new(intent).filter(|i| *i <= index).ok_or_else(bad)?;
                        if phase != 3 && !hold.is_some_and(|h| h < intent) { return Err(bad()); }
                        match phase {
                            1 => ReplacementStatus::Prepared { intent, retired },
                            2 => ReplacementStatus::Joint { intent, retired },
                            _ => ReplacementStatus::Committed { intent, retired },
                        }
                    }
                    _ => return Err(bad()),
                };
                MaintenanceReply::Status(index, MaintenanceState { revision, hold }, replacement)
            }
            (MaintenanceOp::Enter(revision), 9) if b[41..].iter().all(|&x| x == 0) && n(&b, 33) > revision => {
                MaintenanceReply::Held(nz(&b, 33)?)
            }
            (MaintenanceOp::Resume(hold), 10) if b[41..].iter().all(|&x| x == 0) && n(&b, 33) > hold.get() => {
                MaintenanceReply::Resumed(nz(&b, 33)?)
            }
            (MaintenanceOp::Enter(_) | MaintenanceOp::Resume(_), 2) if b[33..].iter().all(|&x| x == 0) => MaintenanceReply::Busy,
            (MaintenanceOp::Enter(_) | MaintenanceOp::Resume(_), 3) if b[33..].iter().all(|&x| x == 0) => MaintenanceReply::Stale,
            _ => return Err(bad()),
        })
    }
    /// Attempt numbers start at one for a fresh incarnation. Retry with exactly
    /// the same operands on transport failure; only an installed offer is usable.
    pub async fn try_acquire(
        &self,
        id: u64,
        h: &Holder,
        m: Access,
        seq: Nz,
    ) -> io::Result<TryGrant> {
        self.try_acquire_inner(id, h, m, seq, CacheTiers::None).await.map(|(grant, _)| grant)
    }

    /// Request a retained peer RAM allowance with this exact attempt.
    /// A full budget still allows a plain read grant.
    pub async fn try_acquire_tiered_reader(&self, id: u64, h: &Holder, seq: Nz, tiers: CacheTiers) -> io::Result<(TryGrant, CacheTiers)> {
        let provisioned = CacheTiers::new(self.domain.peer_cache_slots.is_some(), self.domain.peer_disk_slots.is_some());
        if !provisioned.allows(tiers) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.try_acquire_inner(id, h, Access::Read, seq, tiers).await
    }

    #[cfg(target_os = "linux")]
    pub(super) async fn surrender_drained_disk(
        &self, id: u64, holder: &Holder, offer: GrantOffer,
    ) -> io::Result<Option<Nz>> {
        self.check_read_offer(holder, offer)?;
        let reply = self.acquire_exchange(id, offer.scope, SURRENDER_DISK, offer.serial.get(), None).await?;
        match reply[32] {
            DISK_SURRENDERED if reply[41..].iter().all(|&b| b == 0) => Ok(Some(nz(&reply, 33)?)),
            3 if reply[33..].iter().all(|&b| b == 0) => Ok(None),
            _ => Err(bad()),
        }
    }

    async fn try_acquire_inner(&self, id: u64, h: &Holder, mode: Access, seq: Nz, cache: CacheTiers) -> io::Result<(TryGrant, CacheTiers)> {
        let (reply, charged) = self.acquire_result(id, h, Op::Try(mode, cache), seq).await?;
        match reply {
            QueueResult::Granted(o) => Ok((TryGrant::Granted(o), charged)),
            QueueResult::Busy => Ok((TryGrant::Busy, CacheTiers::None)),
            QueueResult::Stale => Ok((TryGrant::Stale, CacheTiers::None)),
            _ => Err(bad()),
        }
    }
    /// A Waiting reply reserves priority, not IO authority. Continue by retrying
    /// exactly the same attempt, including after election or a lost response.
    pub async fn queue_writer(&self, id: u64, h: &Holder, seq: Nz) -> io::Result<QueueResult> {
        self.acquire_call(id, h, Op::Queue, seq).await
    }
    /// Cancel only the named, still-waiting ticket. Does not undo any recall.
    pub async fn cancel_writer(&self, id: u64, h: &Holder, ticket: Nz) -> io::Result<QueueResult> {
        self.acquire_call(id, h, Op::Cancel, ticket).await
    }
    /// Cancel an exact pending block writer ticket using its enrolled TLS
    /// credential, without starting a holder or obtaining any I/O authority.
    pub async fn cancel_block_writer_ticket(
        &self,
        id: u64,
        scope: Scope,
        roster: [u8; 32],
        ticket: Nz,
    ) -> io::Result<bool> {
        if !self.domain.canonical_volume()
            || (scope.pool, scope.dataset) != (self.domain.pool, self.domain.dataset)
        {
            return Err(bad());
        }
        let b = self
            .acquire_exchange(id, scope, Op::Cancel.byte(), ticket.get(), Some(roster))
            .await?;
        match b[32] {
            5 if b[33..].iter().all(|&x| x == 0) => Ok(true),
            3 if b[33..].iter().all(|&x| x == 0) => Ok(false),
            _ => Err(bad()),
        }
    }

    /// Withdraw the original queue sequence (not a ticket). An authenticated
    /// Cancelled response prevents a delayed copy from acquiring. Issued(g)
    /// identifies a decision already made and conveys no IO authority. Retry
    /// this same withdrawal after an ambiguous reply, not the queue request.
    pub async fn withdraw_writer(&self, id: u64, h: &Holder, seq: Nz) -> io::Result<QueueResult> {
        self.acquire_call(id, h, Op::Withdraw, seq).await
    }
    async fn acquire_call(&self, id: u64, h: &Holder, op: Op, seq: Nz) -> io::Result<QueueResult> {
        self.acquire_result(id, h, op, seq).await.map(|(reply, _)| reply)
    }

    async fn acquire_result(&self, id: u64, h: &Holder, op: Op, seq: Nz) -> io::Result<(QueueResult, CacheTiers)> {
        let scope = self.holder_scope(h)?;
        let b = self
            .acquire_exchange(id, scope, op.byte(), seq.get(), None)
            .await?;
        let charged = charged_offer(b[32]);
        match b[32] {
            1 | CACHED_OFFER | DISK_OFFER | BOTH_OFFER if !matches!(op, Op::Cancel | Op::Withdraw)
                && op.requested().allows(charged) => {
                let o = GrantOffer {
                    scope,
                    mode: op.mode(),
                    serial: nz(&b, 33)?,
                    view: BoundView {
                        applied_index: nz(&b, 41)?,
                        root_digest: b[49..].try_into().unwrap(),
                    },
                };
                h.offer(o).map_err(|_| denied())?;
                Ok(QueueResult::Granted(o))
            }
            4 if op == Op::Queue && b[41..].iter().all(|&x| x == 0) => {
                Ok(QueueResult::Waiting(nz(&b, 33)?))
            }
            6 if op == Op::Withdraw && b[41..].iter().all(|&x| x == 0) => {
                Ok(QueueResult::Issued(nz(&b, 33)?))
            }
            5 if matches!(op, Op::Cancel | Op::Withdraw) && b[33..].iter().all(|&x| x == 0) => {
                Ok(QueueResult::Cancelled)
            }
            2 | 3 if b[33..].iter().all(|&x| x == 0) => Ok(if b[32] == 2 {
                QueueResult::Busy
            } else {
                QueueResult::Stale
            }),
            _ => Err(bad()),
        }.map(|reply| (reply, charged))
    }
    pub async fn replace_block_voter(&self, id: u64, seal: [u8; 32], plan: &Replacement) -> io::Result<Option<Nz>> {
        let reply = self.acquisition(id, operator_scope(&self.domain), REPLACEMENT, 0, Some(seal), &plan.encode()).await?;
        Ok(Nz::new(n(&reply, 32)))
    }

    pub async fn discover_block_operator(&self, seal: [u8; 32]) {
        self.discover_block_service(operator_scope(&self.domain), seal).await;
    }

    /// Export only through an original pinned endpoint, not a loaded hint.
    pub async fn export_block_route(&self, seal: [u8; 32]) -> io::Result<SavedBlockRoute> {
        for id in 1..=3 {
            let peer = self.peer(id)?;
            if let Ok(Some(plan)) = self.published_block_route(id, peer, operator_scope(&self.domain), seal).await {
                return Ok(SavedBlockRoute::published(seal, plan));
            }
        }
        Err(io::Error::other("no original voter confirmed a published successor route"))
    }

    pub(crate) async fn published_block_route(&self, id: u64, peer: &Peer, scope: Scope, seal: [u8; 32]) -> io::Result<Option<Replacement>> {
        let reply = self.acquisition_at(id, peer, scope, PUBLISHED_ROUTE, 0, Some(seal), &[]).await?;
        if reply.len() == 32 { return Ok(None); }
        Ok(Some(Replacement::decode(&reply[32..])?))
    }

    pub async fn admit_block_learner(
        &self, id: u64, seal: [u8; 32], candidate: &BlockLearner, leaf: &CertificateDer<'_>,
    ) -> io::Result<LearnerAdmission> {
        if leaf.is_empty() || leaf.len() > MAX_LEAF {
            return Err(bad());
        }
        let mut extra = vec![0; 2];
        candidate.encode(&mut extra);
        let descriptor_size = (extra.len() - 2) as u16;
        extra[..2].copy_from_slice(&descriptor_size.to_le_bytes());
        extra.extend_from_slice(leaf.as_ref());
        let reply = self.acquisition(id, operator_scope(&self.domain), LEARNER_ADMIT, 0, Some(seal), &extra).await?;
        Ok(match Nz::new(n(&reply, 32)) {
            Some(index) => LearnerAdmission::Admitted(index),
            None => LearnerAdmission::Occupied,
        })
    }

    pub async fn confirm_block_learner(
        &self, id: u64, seal: [u8; 32], hold: Nz,
    ) -> io::Result<Option<LearnerFrontier>> {
        let reply = self.acquire_exchange(id, operator_scope(&self.domain), LEARNER_CONFIRM, hold.get(), Some(seal)).await?;
        if reply[32..].iter().all(|&b| b == 0) {
            return Ok(None);
        }
        let frontier = LearnerFrontier::decode(&reply[32..])?;
        if frontier.hold != hold {
            return Err(bad());
        }
        Ok(Some(frontier))
    }

    /// Both operations use the same enrolled caller and bounded, digest-bound exchange.
    async fn acquire_exchange(
        &self,
        id: u64,
        scope: tidefs_delegation_rpc::Scope,
        opcode: u8,
        operand: u64,
        roster: Option<[u8; 32]>,
    ) -> io::Result<Vec<u8>> {
        self.acquisition(id, scope, opcode, operand, roster, &[]).await
    }

    async fn acquisition(
        &self, id: u64, scope: Scope, opcode: u8, operand: u64, roster: Option<[u8; 32]>, extra: &[u8],
    ) -> io::Result<Vec<u8>> {
        self.acquisition_at(id, self.peer(id)?, scope, opcode, operand, roster, extra).await
    }

    async fn acquisition_at(
        &self, id: u64, p: &Peer, scope: Scope, opcode: u8, operand: u64, roster: Option<[u8; 32]>, extra: &[u8],
    ) -> io::Result<Vec<u8>> {
        let (_credit, round) = self.admission()?;
        timeout(LIMIT, async {
            let mut s = self.connect(id, p, &self.acquire_tls, ACQUIRE_ALPN).await?;
            let mut b = scope.dataset.to_vec();
            for num in [id, p.incarnation.get(), operand] {
                b.extend(num.to_le_bytes());
            }
            b.push(opcode);
            b.extend(self.domain.wire_root());
            b.extend(roster.into_iter().flatten());
            b.extend(extra);
            let head = header(
                scope.pool,
                scope.holder,
                scope.incarnation,
                round,
                CALL,
                b.len(),
            );
            let want = digest(&head, &b);
            send(&mut s, &head, &b).await?;
            let mut head = [0; HEADER];
            s.read_exact(&mut head).await?;
            let len = u32::from_le_bytes(head[16..20].try_into().unwrap()) as usize;
            let status = wait_status::query(opcode);
            let kind = if status && wait_status::valid_len(opcode, len) {
                wait_status::REPLY
            } else if (opcode == PUBLISHED_ROUTE && (32..=32 + MAX_REPLACEMENT).contains(&len)) || len == match opcode {
                LEARNER_ADMIT | REPLACEMENT => 40,
                LEARNER_CONFIRM => LEARNER_REPLY,
                _ if !status => RESULT,
                _ => 0,
            } && len != 0 {
                REPLY
            } else {
                return Err(bad());
            };
            if head != header(scope.pool, server_id(id), p.incarnation, round, kind, len) {
                return Err(bad());
            }
            let b = body(&mut s, len).await?;
            if b[..32] != want {
                return Err(bad());
            }
            Ok(b)
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
}

// Compiled only for the disposable carrier fixture. The hook cannot
// produce an acknowledgement; it can only suppress an already decided one.
#[cfg(feature = "fixture-disk-surrender-reply")]
fn disk_surrender_reply_fault(voter: u64, grant: Nz, index: Nz, proposed: bool) -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    static DROPPED: AtomicBool = AtomicBool::new(false);
    let mode = std::env::var("TIDEFS_TEST_DISK_SURRENDER_REPLY");
    let outcome = match mode.as_deref() {
        Ok("drop") if proposed && !DROPPED.swap(true, Ordering::Relaxed) => "omitted",
        Ok("observe" | "drop") if !proposed => "replayed",
        _ => return false,
    };
    eprintln!("CUT-SURRENDER-REPLY {outcome} voter={voter} grant={grant} index={index}");
    outcome == "omitted"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reissued_writer_ticket_calls_require_the_sealed_block_shape() {
        for opcode in u8::MIN..=u8::MAX {
            assert!(!reissued_ticket_call(opcode, REQUEST));
            assert_eq!(reissued_ticket_call(opcode, ROSTER_REQUEST),
                matches!(opcode, wait_status::VOLUME_QUERY) || opcode == Op::Cancel.byte());
        }
    }
}
