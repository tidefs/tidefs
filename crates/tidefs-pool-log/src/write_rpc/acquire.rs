// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Non-queuing acquisition. The TLS leaf selects a provisioned scope and
//! maximum access. Acquiring never recalls or cancels someone else's grant.
use super::{
    wire::{bad, body, header, n, nz, send, server_id, HEADER},
    *,
};
use tidefs_delegation_rpc::{
    authority::{Decision, EnrolledHolder},
    Access, BoundView, GrantOffer, Holder,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
const CALL: u16 = 0x0305;
const REPLY: u16 = 0x0306;
const REQUEST: usize = 41;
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
fn mode(m: Access) -> u8 {
    match m {
        Access::Read => 1,
        Access::Write => 2,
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
        if h != header(
            scope.pool,
            scope.holder,
            scope.incarnation,
            round,
            CALL,
            REQUEST,
        ) {
            return Err(denied());
        }
        let b = body(s, REQUEST).await?;
        if b[..16] != scope.dataset || n(&b, 16) != self.id || nz(&b, 24)? != self.inc {
            return Err(bad());
        }
        let seq = nz(&b, 32)?;
        let m = match b[40] {
            1 => Access::Read,
            2 if e.maximum == Access::Write => Access::Write,
            _ => return Err(denied()),
        };
        let hash = digest(&h, &b);
        v.barrier().await?;
        let d = if let Some(decided) = v.inspect(|t| t.prior_attempt(c, m, seq)) {
            decided
        } else {
            // Apply checks the sequence and live rows again, including a writer
            // queued between this lookup and the new entry.
            let cmd = v
                .inspect(|t| t.try_acquire(c.clone(), m, seq))
                .map_err(|_| denied())?;
            v.propose(&cmd).await?.1
        };
        let mut reply = [0; RESULT];
        reply[..32].copy_from_slice(&hash);
        reply[32] = match d {
            Decision::Offered(o) if o.scope == scope && o.mode == m => {
                reply[33..41].copy_from_slice(&o.serial.get().to_le_bytes());
                reply[41..49].copy_from_slice(&o.view.applied_index.get().to_le_bytes());
                reply[49..].copy_from_slice(&o.view.root_digest);
                1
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
        let p = &self.peers[index(id)?];
        let (scope, leaf) = h.principal();
        if (scope.pool, scope.dataset, leaf) != (self.domain.pool, self.domain.dataset, &self.leaf)
        {
            return Err(denied());
        }
        let (_credit, round) = self.admission()?;
        timeout(LIMIT, async {
            let mut s = Self::connect(p, &self.acquire_tls, ACQUIRE_ALPN).await?;
            let mut b = scope.dataset.to_vec();
            for num in [id, p.incarnation.get(), seq.get()] {
                b.extend(num.to_le_bytes())
            }
            b.push(mode(m));
            let head = header(
                scope.pool,
                scope.holder,
                scope.incarnation,
                round,
                CALL,
                REQUEST,
            );
            let want = digest(&head, &b);
            send(&mut s, &head, &b).await?;
            let mut head = [0; HEADER];
            s.read_exact(&mut head).await?;
            if head
                != header(
                    scope.pool,
                    server_id(id),
                    p.incarnation,
                    round,
                    REPLY,
                    RESULT,
                )
            {
                return Err(bad());
            }
            let b = body(&mut s, RESULT).await?;
            if b[..32] != want {
                return Err(bad());
            }
            match b[32] {
                1 => {
                    let o = GrantOffer {
                        scope,
                        mode: m,
                        serial: nz(&b, 33)?,
                        view: BoundView {
                            applied_index: nz(&b, 41)?,
                            root_digest: b[49..].try_into().unwrap(),
                        },
                    };
                    h.offer(o).map_err(|_| denied())?;
                    Ok(TryGrant::Granted(o))
                }
                2 | 3 if b[33..].iter().all(|&x| x == 0) => Ok(if b[32] == 2 {
                    TryGrant::Busy
                } else {
                    TryGrant::Stale
                }),
                _ => Err(bad()),
            }
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
}
