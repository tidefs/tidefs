// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Enrollment-bound acquisition. The explicit queued-write operation can
//! recall conflicting rows but cannot release them. Try-acquire never queues.
use super::{
    wire::{bad, body, header, n, nz, send, server_id, HEADER},
    *,
};
use tidefs_delegation_rpc::{
    authority::{Decision, EnrolledHolder, QueuePlan},
    Access, BoundView, GrantOffer, Holder,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
#[path = "wait_status.rs"]
mod wait_status;
const CALL: u16 = 0x0305;
const REPLY: u16 = 0x0306;
const REQUEST: usize = 41;
const DOMAIN_REQUEST: usize = REQUEST + 32;
fn request_len(domain: &Domain) -> usize {
    if domain.canonical_volume() || domain.filesystem {
        DOMAIN_REQUEST
    } else {
        REQUEST
    }
}
const RESULT: usize = 81;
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
    Try(Access),
    TryCachedRead,
    Queue,
    Cancel,
    Withdraw,
}
impl Op {
    fn byte(self) -> u8 {
        match self {
            Self::Try(Access::Read) => 1,
            Self::Try(Access::Write) => 2,
            Self::TryCachedRead => 7,
            Self::Queue => 3,
            Self::Cancel => 4,
            Self::Withdraw => 5,
        }
    }
    fn mode(self) -> Access {
        if matches!(self, Self::Try(Access::Read) | Self::TryCachedRead) {
            Access::Read
        } else {
            Access::Write
        }
    }
}
fn digest(h: &[u8; HEADER], b: &[u8]) -> [u8; 32] {
    let mut d = blake3::Hasher::new();
    d.update(b"TIDEFS:TRY-GRANT:v1\0");
    d.update(h);
    d.update(b);
    *d.finalize().as_bytes()
}
impl Server {
    /// Trusted identical configuration on all three voters. Empty by default.
    /// Replacing the roster is not a way to revoke an outstanding reservation.
    pub fn with_enrollment(mut self, rows: Vec<Enrollment>) -> io::Result<Self> {
        if rows.len() > 128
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
        v: &Voter,
    ) -> io::Result<()> {
        let e = self
            .enrollment
            .iter()
            .find(|e| &e.holder.leaf == leaf)
            .ok_or_else(denied)?;
        let c = &e.holder;
        let scope = c.scope;
        let mut h = [0; HEADER];
        s.read_exact(&mut h).await?;
        let round = nz(&h, 60)?;
        let len = request_len(&self.domain);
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
            || (len == DOMAIN_REQUEST && b[REQUEST..] != self.domain.wire_root())
        {
            return Err(bad());
        }
        let seq = nz(&b, 32)?;
        let hash = digest(&h, &b);
        if b[40] == wait_status::QUERY && e.maximum == Access::Write {
            v.barrier().await?;
            let snapshot = v.inspect(|t| t.writer_wait(c, seq));
            let reply = wait_status::encode(hash, snapshot.as_ref());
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
        let op = match b[40] {
            1 => Op::Try(Access::Read),
            7 if self.domain.peer_cache_slots.is_some() => Op::TryCachedRead,
            2 if e.maximum == Access::Write => Op::Try(Access::Write),
            3 if e.maximum == Access::Write => Op::Queue,
            4 if e.maximum == Access::Write => Op::Cancel,
            5 if e.maximum == Access::Write => Op::Withdraw,
            _ => return Err(denied()),
        };
        v.barrier().await?;
        let plan = |t: &tidefs_delegation_rpc::authority::Reservations| -> io::Result<QueuePlan> {
            Ok(match op {
                Op::Try(_) | Op::TryCachedRead => {
                    let mode = op.mode();
                    let wanted = op == Op::TryCachedRead;
                    match t.prior_attempt_with_cache(c, mode, seq, wanted) {
                        Some(d) => QueuePlan::Reply(d),
                        None => QueuePlan::Propose(
                            t.try_acquire_with_cache(c.clone(), mode, seq, wanted)
                                .map_err(|_| denied())?,
                        ),
                    }
                }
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
        reply[32] = match d {
            Decision::Offered(o) | Decision::OfferedCached(o)
                if o.scope == scope
                    && o.mode == op.mode()
                    && !matches!(op, Op::Cancel | Op::Withdraw) =>
            {
                reply[33..41].copy_from_slice(&o.serial.get().to_le_bytes());
                reply[41..49].copy_from_slice(&o.view.applied_index.get().to_le_bytes());
                reply[49..].copy_from_slice(&o.view.root_digest);
                if matches!(d, Decision::OfferedCached(_)) {
                    if op != Op::TryCachedRead {
                        return Err(bad());
                    }
                    7
                } else {
                    1
                }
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
    /// Attempt numbers start at one for a fresh incarnation. Retry with exactly
    /// the same operands on transport failure; only an installed offer is usable.
    pub async fn try_acquire(
        &self,
        id: u64,
        h: &Holder,
        m: Access,
        seq: Nz,
    ) -> io::Result<TryGrant> {
        self.try_acquire_inner(id, h, Op::Try(m), seq).await.map(|(grant, _)| grant)
    }
    /// Request a RAM allowance in the same committed operation as the read grant.
    pub async fn try_acquire_cached_reader(
        &self, id: u64, h: &Holder, seq: Nz,
    ) -> io::Result<(TryGrant, bool)> {
        if self.domain.peer_cache_slots.is_none() {
            let grant = self.try_acquire(id, h, Access::Read, seq).await?;
            return Ok((grant, matches!(grant, TryGrant::Granted(_))));
        }
        self.try_acquire_inner(id, h, Op::TryCachedRead, seq).await
    }
    async fn try_acquire_inner(
        &self, id: u64, h: &Holder, op: Op, seq: Nz,
    ) -> io::Result<(TryGrant, bool)> {
        let (decision, cached) = self.acquire_call(id, h, op, seq).await?;
        let grant = match decision {
            QueueResult::Granted(o) => TryGrant::Granted(o),
            QueueResult::Busy => TryGrant::Busy,
            QueueResult::Stale => TryGrant::Stale,
            _ => return Err(bad()),
        };
        Ok((grant, cached))
    }
    /// A Waiting reply reserves priority, not IO authority. Continue by retrying
    /// exactly the same attempt, including after election or a lost response.
    pub async fn queue_writer(&self, id: u64, h: &Holder, seq: Nz) -> io::Result<QueueResult> {
        self.acquire_call(id, h, Op::Queue, seq).await.map(|(d, _)| d)
    }
    /// Cancel only the named, still-waiting ticket. Does not undo any recall.
    pub async fn cancel_writer(&self, id: u64, h: &Holder, ticket: Nz) -> io::Result<QueueResult> {
        self.acquire_call(id, h, Op::Cancel, ticket).await.map(|(d, _)| d)
    }
    /// Withdraw the original queue sequence (not a ticket). An authenticated
    /// Cancelled response prevents a delayed copy from acquiring. Issued(g)
    /// identifies a decision already made and conveys no IO authority. Retry
    /// this same withdrawal after an ambiguous reply, not the queue request.
    pub async fn withdraw_writer(&self, id: u64, h: &Holder, seq: Nz) -> io::Result<QueueResult> {
        self.acquire_call(id, h, Op::Withdraw, seq).await.map(|(d, _)| d)
    }
    async fn acquire_call(
        &self, id: u64, h: &Holder, op: Op, seq: Nz,
    ) -> io::Result<(QueueResult, bool)> {
        let scope = self.holder_scope(h)?;
        let b = self.acquire_exchange(id, scope, op.byte(), seq).await?;
        let decision: io::Result<QueueResult> = match b[32] {
            1 | 7 if !matches!(op, Op::Cancel | Op::Withdraw)
                && (b[32] == 1 || op == Op::TryCachedRead) => {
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
        };
        Ok((decision?, b[32] == 7))
    }
    /// Both operations use the same enrolled caller and bounded, digest-bound exchange.
    async fn acquire_exchange(
        &self,
        id: u64,
        scope: tidefs_delegation_rpc::Scope,
        opcode: u8,
        operand: Nz,
    ) -> io::Result<Vec<u8>> {
        let p = &self.peers[index(id)?];
        let (_credit, round) = self.admission()?;
        timeout(LIMIT, async {
            let mut s = Self::connect(p, &self.acquire_tls, ACQUIRE_ALPN).await?;
            let mut b = scope.dataset.to_vec();
            for num in [id, p.incarnation.get(), operand.get()] {
                b.extend(num.to_le_bytes());
            }
            b.push(opcode);
            if request_len(&self.domain) == DOMAIN_REQUEST {
                b.extend(self.domain.wire_root());
            }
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
            let kind = if opcode == wait_status::QUERY && wait_status::valid_len(len) {
                wait_status::REPLY
            } else if opcode != wait_status::QUERY && len == RESULT {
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
