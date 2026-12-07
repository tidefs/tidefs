// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One read of a replica's applied write history. There is deliberately no
//! write payload, current grant requirement, proposal or leader fallback here.
use super::{
    wire::{bad, body, header, n, nz, send, server_id, HEADER},
    *,
};
use tidefs_delegation_rpc::Scope;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio_rustls::server::TlsStream;
const LOOK: u16 = 0x030f;
const MISS: u16 = 0x0310;
const QUERY: usize = 80;
const ABSENT: usize = 48;
impl Client {
    /// A hit is an immutable decision for this exact operand. None means only
    /// that this replica has no matching applied receipt, never non-commit.
    pub async fn write_receipt(
        &self,
        id: u64,
        req: &WriteRequest,
    ) -> io::Result<Option<WriteReply>> {
        let p = self.recall_peer(id)?;
        let e = crate::volume::Entry::decode(&self.domain, &req.payload).ok_or_else(bad)?;
        let scope = e.scope(&self.domain);
        let (grant, op, _, _, data) = e.fields();
        let digest = *blake3::hash(&req.payload).as_bytes();
        let _credit = self.recall_credit()?;
        let round = self.next_round()?;
        timeout(LIMIT, async {
            let mut s = Self::connect(p, &self.receipt_tls, WRITE_RECEIPT_ALPN).await?;
            let mut b = self.domain.dataset.to_vec();
            for num in [id, p.incarnation.get(), grant.get(), op.get()] {
                b.extend(num.to_le_bytes())
            }
            b.extend(digest);
            send(
                &mut s,
                &header(
                    scope.pool,
                    scope.holder,
                    scope.incarnation,
                    round,
                    LOOK,
                    QUERY,
                ),
                &b,
            )
            .await?;
            recv(
                &mut s,
                &self.domain,
                id,
                p.incarnation,
                round,
                digest,
                data.len(),
            )
            .await
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
}
async fn recv(
    s: &mut (impl AsyncRead + Unpin),
    d: &Domain,
    id: u64,
    inc: Nz,
    round: Nz,
    digest: [u8; 32],
    size: usize,
) -> io::Result<Option<WriteReply>> {
    let mut h = [0; HEADER];
    s.read_exact(&mut h).await?;
    let expected = |kind, len| header(d.pool, server_id(id), inc, round, kind, len);
    if h == expected(wire::REPLY, wire::RESULT) {
        return wire::recv_outcome(s, d, digest, size).await.map(Some);
    }
    if h != expected(MISS, ABSENT) {
        return Err(bad());
    }
    let b = body(s, ABSENT).await?;
    if b[..16] != d.dataset || b[16..] != digest {
        return Err(bad());
    }
    Ok(None)
}
impl Server {
    pub(super) async fn serve_write_receipt(
        &self,
        s: &mut TlsStream<TcpStream>,
        leaf: &CertificateDer<'_>,
        v: &Voter,
    ) -> io::Result<()> {
        let mut h = [0; HEADER];
        s.read_exact(&mut h).await?;
        let round = nz(&h, 60)?;
        let scope = Scope {
            pool: self.domain.pool,
            dataset: self.domain.dataset,
            holder: h[36..52].try_into().unwrap(),
            incarnation: nz(&h, 52)?,
        };
        if h != header(
            scope.pool,
            scope.holder,
            scope.incarnation,
            round,
            LOOK,
            QUERY,
        ) {
            return Err(bad());
        }
        if !self.enrollment.iter().any(|e| {
            e.holder.scope == scope
                && e.holder.leaf == *leaf
                && e.maximum == tidefs_delegation_rpc::Access::Write
        }) {
            return Err(denied());
        }
        let b = body(s, QUERY).await?;
        if b[..16] != scope.dataset || n(&b, 16) != self.id || nz(&b, 24)? != self.inc {
            return Err(bad());
        }
        let digest = b[48..].try_into().unwrap();
        if let Some(hit) = v.write_receipt(scope, nz(&b, 32)?, nz(&b, 40)?, leaf, digest)? {
            return wire::send_reply(s, &self.domain, self.id, self.inc, round, &hit).await;
        }
        let mut absent = scope.dataset.to_vec();
        absent.extend(digest);
        send(
            s,
            &header(
                scope.pool,
                server_id(self.id),
                self.inc,
                round,
                MISS,
                ABSENT,
            ),
            &absent,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn only_complete_correlated_miss_or_exact_hit_is_evidence() {
        let d = Domain::empty_volume([3; 16], [4; 16]);
        let inc = Nz::new(8).unwrap();
        let round = Nz::new(10).unwrap();
        let digest = [0xa5; 32];
        let mut miss = header(d.pool, server_id(2), inc, round, MISS, ABSENT).to_vec();
        miss.extend(d.dataset);
        miss.extend(digest);
        let read = async |b: &[u8]| recv(&mut &b[..], &d, 2, inc, round, digest, 4).await;
        assert!(read(&miss).await.unwrap().is_none());
        for i in [8, 16, 20, 36, 52, 60, 68, 76, 84, 100] {
            let mut b = miss.clone();
            b[i] ^= 1;
            assert!(read(&b).await.is_err(), "miss offset {i}");
        }
        assert!(read(&miss[..miss.len() - 1]).await.is_err());
        miss.push(0);
        assert!(read(&miss).await.is_err());
        let mut hit = header(d.pool, server_id(2), inc, round, wire::REPLY, wire::RESULT).to_vec();
        hit.extend(d.dataset);
        hit.extend(digest);
        hit.extend(19u64.to_le_bytes());
        hit.extend([0x45; 32]);
        hit.extend(4u32.to_le_bytes());
        hit.push(1);
        assert_eq!(read(&hit).await.unwrap().unwrap().outcome().index.get(), 19);
        for i in [8, 16, 20, 36, 52, 60, 68, 76, 84, 100, 172, 176] {
            let mut b = hit.clone();
            b[i] ^= 1;
            assert!(read(&b).await.is_err(), "hit offset {i}");
        }
        hit.push(0);
        assert!(read(&hit).await.is_err());
    }
}
