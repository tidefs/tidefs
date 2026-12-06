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
        leaf: &[u8],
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
        if h != header(
            scope.pool,
            scope.holder,
            scope.incarnation,
            round,
            ASK,
            ASK_BYTES,
        ) {
            return Err(bad());
        }
        let b = body(s, ASK_BYTES).await?;
        if b[..16] != scope.dataset || n(&b, 16) != self.id || nz(&b, 24)? != self.inc {
            return Err(bad());
        }
        let grant = nz(&b, 32)?;
        v.barrier().await?;
        let plan = v
            .inspect(|t| t.self_close(scope, grant, leaf))
            .ok_or_else(denied)?;
        let pending = match plan {
            SelfClose::Pending(p) => p,
            SelfClose::Propose(cmd) => {
                if v.propose(&cmd).await?.1 != Decision::Recalling {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                v.inspect(|t| t.pending(scope, grant)).ok_or_else(denied)?
            }
        };
        let r = pending.recall;
        let mut reply = call_digest(&h, &b).to_vec();
        for num in [r.term, r.config, r.correlation] {
            reply.extend(num.get().to_le_bytes())
        }
        send(
            s,
            &header(
                scope.pool,
                server_id(self.id),
                self.inc,
                round,
                ROUND,
                ROUND_BYTES,
            ),
            &reply,
        )
        .await
    }
    pub(super) async fn release(&self, s: &mut TlsStream<TcpStream>, v: &Voter) -> io::Result<()> {
        let incoming = IncomingReturn::receive(s).await?;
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
        let p = &self.peers[index(id)?];
        let (scope, leaf) = h.principal();
        if (scope.pool, scope.dataset, leaf) != (self.domain.pool, self.domain.dataset, &self.leaf)
        {
            return Err(denied());
        }
        let (_credit, round) = self.admission()?;
        timeout(LIMIT, async {
            let mut s = Self::connect(p, &self.close_tls, CLOSE_ALPN).await?;
            let mut b = scope.dataset.to_vec();
            for num in [id, p.incarnation.get(), grant.get()] {
                b.extend(num.to_le_bytes())
            }
            let h1 = header(
                scope.pool,
                scope.holder,
                scope.incarnation,
                round,
                ASK,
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
                    ROUND,
                    ROUND_BYTES,
                )
            {
                return Err(bad());
            }
            let b = body(&mut s, ROUND_BYTES).await?;
            if b[..32] != want || nz(&b, 40)? != Nz::MIN {
                return Err(bad());
            }
            h.recall(&Recall {
                scope,
                grant,
                term: nz(&b, 32)?,
                config: Nz::MIN,
                correlation: nz(&b, 48)?,
            })
            .map_err(|_| denied())
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
    /// Keep the permit across IO failure. An OK is the original quorum-committed
    /// release index, not a local send/flush or an absence check.
    pub async fn finish_return(&self, id: u64, permit: &ReturnPermit) -> io::Result<Nz> {
        let p = &self.peers[index(id)?];
        let (r, leaf) = permit.binding();
        if (r.scope.pool, r.scope.dataset, leaf)
            != (self.domain.pool, self.domain.dataset, &self.leaf)
        {
            return Err(denied());
        }
        let _credit = self.credit()?;
        timeout(LIMIT, async {
            let mut s = Self::connect(p, &self.return_tls, tidefs_delegation_rpc::ALPN).await?;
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
