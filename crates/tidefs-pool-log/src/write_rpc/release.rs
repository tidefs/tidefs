// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A self-close requests a committed recall. Only a separate, authenticated
//! return can remove the reservation; a lost acknowledgement is not failure.
use super::{
    wire::{bad, body, header, n, nz, send, server_id, HEADER},
    *,
};
use tidefs_delegation_rpc::{
    authority::{Decision, SelfClose},
    Holder, IncomingReturn, Recall, ReturnPermit, Scope,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_rustls::server::TlsStream;
const ASK: u16 = 0x0309;
const ROUND: u16 = 0x030a;
const POLL: u16 = 0x030b;
const POLLED: u16 = 0x030c;
pub enum RecallPoll {
    NoRecall,
    Draining,
    Ready(ReturnPermit),
}
const ACK: u16 = 0x0104;
const ASK_BYTES: usize = 40;
const ROUND_BYTES: usize = 56;
const ACK_BYTES: usize = 40;
fn call_digest(h: &[u8; HEADER], b: &[u8]) -> [u8; 32] {
    let mut d = blake3::Hasher::new();
    d.update(b"TIDEFS:SELF-CLOSE:v1\0");
    d.update(h);
    d.update(b);
    *d.finalize().as_bytes()
}
impl Server {
    pub(super) async fn self_close(
        &self,
        s: &mut (impl AsyncRead + AsyncWrite + Unpin),
        leaf: &CertificateDer<'_>,
        direct: bool,
        v: &Voter,
    ) -> io::Result<()> {
        let mut h = [0; HEADER];
        s.read_exact(&mut h).await?;
        let scope = Scope {
            pool: self.domain.pool,
            dataset: self.domain.dataset,
            holder: h[36..52].try_into().unwrap(),
            incarnation: nz(&h, 52)?,
        };
        let round = nz(&h, 60)?;
        let voluntary = match u16::from_le_bytes(h[8..10].try_into().unwrap()) {
            ASK => true,
            POLL => false,
            _ => return Err(bad()),
        };
        let (call, reply_kind) = if voluntary {
            (ASK, ROUND)
        } else {
            (POLL, POLLED)
        };
        if h != header(
            scope.pool,
            scope.holder,
            scope.incarnation,
            round,
            call,
            ASK_BYTES,
        ) {
            return Err(bad());
        }
        let b = body(s, ASK_BYTES).await?;
        if b[..16] != scope.dataset || n(&b, 16) != self.id || nz(&b, 24)? != self.inc {
            return Err(bad());
        }
        let grant = nz(&b, 32)?;
        // Only a poll may use a reissue. The existing poll planner can
        // refresh an already-closing row, but cannot start its recall.
        let reissued = if direct && !voluntary {
            self.reissued_block_holder(scope, leaf)
        } else {
            None
        };
        let enrolled = reissued.map_or(leaf, |row| &row.holder.leaf);
        v.barrier().await?;
        let plan = v
            .inspect(|t| t.close_plan(scope, grant, enrolled.as_ref(), voluntary))
            .ok_or_else(denied)?;
        let pending = match plan {
            SelfClose::NoRecall => None,
            SelfClose::Pending(p) => Some(p),
            SelfClose::Propose(cmd) => {
                if v.propose(&cmd).await?.1 != Decision::Recalling {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                Some(v.inspect(|t| t.pending(scope, grant)).ok_or_else(denied)?)
            }
        };
        let fields = pending.map_or([0; 3], |p| {
            let r = p.recall;
            [r.term.get(), r.config.get(), r.correlation.get()]
        });
        let mut reply = call_digest(&h, &b).to_vec();
        for num in fields {
            reply.extend(num.to_le_bytes())
        }
        send(
            s,
            &header(
                scope.pool,
                server_id(self.id),
                self.inc,
                round,
                reply_kind,
                ROUND_BYTES,
            ),
            &reply,
        )
        .await
    }
    pub(super) async fn release(&self, s: &mut TlsStream<TcpStream>, v: &Voter) -> io::Result<()> {
        let mut incoming = IncomingReturn::receive(s).await?;
        if let Some(row) = self.block_return_holder(incoming.binding().recall.scope) {
            incoming.bind_reissued_client(&row.holder);
        }
        let presented = incoming.binding();
        let r = &presented.recall;
        if (r.scope.pool, r.scope.dataset) != (self.domain.pool, self.domain.dataset) {
            return Err(denied());
        }
        enum Next {
            Receipt(Nz),
            Submit(tidefs_delegation_rpc::authority::ReservationCommand),
        }
        let next = v
            .inspect(|t| {
                if let Some(slot) = t.release_receipt(presented) {
                    return Some(Next::Receipt(slot));
                }
                let p = t.pending(r.scope, r.grant)?;
                t.propose_return(&incoming.qualify(&p)?).map(Next::Submit)
            })
            .ok_or_else(denied)?;
        let slot = match next {
            Next::Receipt(slot) => slot,
            Next::Submit(cmd) => {
                let (i, d) = v.propose(&cmd).await?;
                match d {
                    Decision::Released => Nz::new(i).ok_or_else(bad)?,
                    // Another exact return may have committed between lookup and apply.
                    Decision::Stale => v
                        .inspect(|t| t.release_receipt(presented))
                        .ok_or_else(denied)?,
                    _ => return Err(bad()),
                }
            }
        };
        let mut b = blake3::hash(&r.return_record()).as_bytes().to_vec();
        b.extend(slot.get().to_le_bytes());
        send(
            s,
            &header(
                self.domain.pool,
                server_id(self.id),
                self.inc,
                r.correlation,
                ACK,
                ACK_BYTES,
            ),
            &b,
        )
        .await
    }
}
impl Client {
    /// Ask the leader to commit recall of this exact grant, then close the local
    /// gate. None means work still holds a pin, never that the row was released.
    pub async fn prepare_return(
        &self,
        id: u64,
        h: &Holder,
        grant: Nz,
    ) -> io::Result<Option<ReturnPermit>> {
        match self.recall_call(id, h, grant, true).await? {
            RecallPoll::Ready(p) => Ok(Some(p)),
            RecallPoll::Draining => Ok(None),
            RecallPoll::NoRecall => Err(bad()),
        }
    }
    /// Fence a stopped Linux FUSE writer before turning its local custody into
    /// a drained return. Earlier committed edits remain authoritative. Late
    /// commands are checked again at apply against the closed reservation.
    #[cfg(target_os = "linux")]
    pub async fn recall_stopped_fuse(
        &self,
        id: u64,
        stopped: &tidefs_delegation_rpc::StoppedFuseWriter,
    ) -> io::Result<Recall> {
        let (scope, seed, grant, leaf) = stopped.binding();
        if !self.domain.filesystem || self.domain.root != seed || leaf != &self.leaf {
            return Err(denied());
        }
        self.recall_round(id, scope, grant, true).await?.ok_or_else(bad)
    }

    /// Recall only the exact writer bound to this stopped managed ublk launch.
    #[cfg(target_os = "linux")]
    pub async fn recall_stopped_ublk(
        &self,
        id: u64,
        stopped: &tidefs_delegation_rpc::StoppedUblkWriter,
    ) -> io::Result<Recall> {
        let (scope, roster, grant, leaf) = stopped.binding();
        if !self.domain.canonical_volume() || leaf != &self.leaf {
            return Err(denied());
        }
        let view = self.volume_reservations(id, scope, roster).await?;
        if !view.grants.blockers.iter().any(|row| row.holder == scope.holder
            && row.incarnation == scope.incarnation && row.serial == grant
            && row.mode == tidefs_delegation_rpc::Access::Write)
        {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied,
                "no exact committed stopped ublk writer grant"));
        }
        self.recall_round(id, scope, grant, true).await?.ok_or_else(bad)
    }

    /// Pull only an existing authority recall. NoRecall is an observation;
    /// this path never calls offer or grants access, even after a delayed reply.
    pub async fn poll_recall(&self, id: u64, h: &Holder, grant: Nz) -> io::Result<RecallPoll> {
        self.recall_call(id, h, grant, false).await
    }

    /// Ask quorum to recall this credential's exact block grant. The index
    /// names the recall, not a drain or return. Does not touch the holder gate.
    pub async fn request_block_recall(&self, id: u64, scope: Scope, grant: Nz) -> io::Result<Nz> {
        if !self.domain.canonical_volume() {
            return Err(denied());
        }
        self.recall_round(id, scope, grant, true)
            .await?
            .map(|r| r.correlation)
            .ok_or_else(bad)
    }

    /// Ask for the current recall of the exact grant named by a drain permit.
    pub async fn renew_return_recall(&self, id: u64, permit: &ReturnPermit) -> io::Result<Recall> {
        let (r, leaf) = permit.binding();
        if !self.matches_return_leaf(leaf) {
            return Err(denied());
        }
        self.recall_round(id, r.scope, r.grant, false)
            .await?
            .ok_or_else(bad)
    }

    async fn recall_call(
        &self,
        id: u64,
        h: &Holder,
        grant: Nz,
        voluntary: bool,
    ) -> io::Result<RecallPoll> {
        let (scope, leaf) = h.principal();
        if leaf != &self.leaf {
            return Err(denied());
        }
        let Some(recall) = self.recall_round(id, scope, grant, voluntary).await? else {
            return Ok(RecallPoll::NoRecall);
        };
        h.recall(&recall)
            .map(|permit| match permit {
                Some(p) => RecallPoll::Ready(p),
                None => RecallPoll::Draining,
            })
            .map_err(|_| denied())
    }

    async fn recall_round(
        &self,
        id: u64,
        scope: Scope,
        grant: Nz,
        voluntary: bool,
    ) -> io::Result<Option<Recall>> {
        let (call, reply_kind) = if voluntary {
            (ASK, ROUND)
        } else {
            (POLL, POLLED)
        };
        let p = self.recall_peer(id)?;
        if (scope.pool, scope.dataset) != (self.domain.pool, self.domain.dataset) {
            return Err(denied());
        }
        let _credit = self.recall_credit()?;
        let round = self.next_round()?;
        timeout(LIMIT, async {
            let mut s = self.connect(id, p, &self.close_tls, CLOSE_ALPN).await?;
            let mut b = scope.dataset.to_vec();
            for num in [id, p.incarnation.get(), grant.get()] {
                b.extend(num.to_le_bytes())
            }
            let h1 = header(
                scope.pool,
                scope.holder,
                scope.incarnation,
                round,
                call,
                ASK_BYTES,
            );
            let want = call_digest(&h1, &b);
            send(&mut s, &h1, &b).await?;
            let mut head = [0; HEADER];
            s.read_exact(&mut head).await?;
            if head
                != header(
                    scope.pool,
                    server_id(id),
                    p.incarnation,
                    round,
                    reply_kind,
                    ROUND_BYTES,
                )
            {
                return Err(bad());
            }
            let b = body(&mut s, ROUND_BYTES).await?;
            if b[..32] != want {
                return Err(bad());
            }
            if !voluntary && b[32..].iter().all(|&x| x == 0) {
                return Ok(None);
            }
            Ok(Some(Recall {
                scope,
                grant,
                term: nz(&b, 32)?,
                config: nz(&b, 40)?,
                correlation: nz(&b, 48)?,
            }))
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
    fn matches_return_leaf(&self, enrolled: &CertificateDer<'_>) -> bool {
        enrolled == &self.leaf
            || (self.domain.canonical_volume()
                && tidefs_delegation_rpc::matches_client_reissue(enrolled, &self.leaf))
    }

    /// Keep the permit across IO failure. An OK is the original quorum-committed
    /// release index, not a local send/flush or an absence check.
    pub async fn finish_return(&self, id: u64, permit: &ReturnPermit) -> io::Result<Nz> {
        let p = self.recall_peer(id)?;
        let (r, leaf) = permit.binding();
        if (r.scope.pool, r.scope.dataset) != (self.domain.pool, self.domain.dataset)
            || !self.matches_return_leaf(leaf)
        {
            return Err(denied());
        }
        let _credit = self.recall_credit()?;
        timeout(LIMIT, async {
            let mut s = self
                .connect(id, p, &self.return_tls, tidefs_delegation_rpc::ALPN)
                .await?;
            let raw = r.return_record();
            s.write_all(&raw).await?;
            s.shutdown().await?;
            let mut head = [0; HEADER];
            s.read_exact(&mut head).await?;
            if head
                != header(
                    r.scope.pool,
                    server_id(id),
                    p.incarnation,
                    r.correlation,
                    ACK,
                    ACK_BYTES,
                )
            {
                return Err(bad());
            }
            let b = body(&mut s, ACK_BYTES).await?;
            let index = nz(&b, 32)?;
            if &b[..32] != blake3::hash(&raw).as_bytes() || index <= r.correlation {
                return Err(bad());
            }
            Ok(index)
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
}
