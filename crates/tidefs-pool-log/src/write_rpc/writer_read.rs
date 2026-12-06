// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Uncached read under a writer's last committed root. A read cannot resolve
//! a pending write. Cancellation releases only this local read pin.
use super::{
    wire::{bad, body, header, n, nz, send, server_id, HEADER},
    *,
};
use tidefs_delegation_rpc::{inline_io_range as valid, Access, Holder, Scope, Use};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
const CALL: u16 = 0x0307;
const REPLY: u16 = 0x0308;
const REQUEST: usize = 84;
fn digest(h: &[u8; HEADER], b: &[u8]) -> [u8; 32] {
    let mut d = blake3::Hasher::new();
    d.update(b"TIDEFS:WRITER-READ:v1\0");
    d.update(h);
    d.update(b);
    *d.finalize().as_bytes()
}
pub(super) async fn serve(
    s: &mut (impl AsyncRead + AsyncWrite + Unpin),
    d: &Domain,
    id: u64,
    inc: Nz,
    leaf: &[u8],
    v: &Voter,
) -> io::Result<()> {
    let mut h = [0; HEADER];
    s.read_exact(&mut h).await?;
    let scope = Scope {
        pool: d.pool,
        dataset: d.dataset,
        holder: h[36..52].try_into().unwrap(),
        incarnation: nz(&h, 52)?,
    };
    let round = nz(&h, 60)?;
    if h != header(
        d.pool,
        scope.holder,
        scope.incarnation,
        round,
        CALL,
        REQUEST,
    ) {
        return Err(bad());
    }
    let b = body(s, REQUEST).await?;
    let at = n(&b, 72);
    let len = u32::from_le_bytes(b[80..].try_into().unwrap()) as usize;
    if b[..16] != d.dataset || n(&b, 16) != id || nz(&b, 24)? != inc || !valid(at, len) {
        return Err(bad());
    }
    let mut out = digest(&h, &b).to_vec();
    out.extend(
        v.read_writer(
            scope,
            nz(&b, 32)?,
            leaf,
            b[40..72].try_into().unwrap(),
            at,
            len,
        )
        .await?,
    );
    send(
        s,
        &header(d.pool, server_id(id), inc, round, REPLY, out.len()),
        &out,
    )
    .await
}
struct ReadPin<'a>(Option<Use<'a>>);
impl Drop for ReadPin<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = p.complete();
        }
    }
}
impl Client {
    /// Read an exact committed writer view without populating the immutable cache.
    /// The destination is unchanged on transport, view, or publication failure.
    pub async fn read_writer(
        &self,
        id: u64,
        h: &Holder,
        grant: Nz,
        root: [u8; 32],
        at: u64,
        dst: &mut [u8],
    ) -> io::Result<()> {
        let pin = ReadPin(Some(h.begin(grant, Access::Write).map_err(|_| denied())?));
        self.read_pinned(id, pin.0.as_ref().unwrap(), grant, root, at, dst)
            .await
    }
    pub(super) async fn read_pinned(
        &self,
        id: u64,
        pin: &Use<'_>,
        grant: Nz,
        root: [u8; 32],
        at: u64,
        dst: &mut [u8],
    ) -> io::Result<()> {
        let p = &self.peers[index(id)?];
        let (scope, leaf) = pin.principal();
        if (scope.pool, scope.dataset, leaf) != (self.domain.pool, self.domain.dataset, &self.leaf)
            || !valid(at, dst.len())
        {
            return Err(denied());
        }
        let (_credit, round) = self.admission()?;
        pin.publish_committed(root, &[], &mut [])
            .map_err(|_| denied())?;
        timeout(LIMIT, async {
            let mut s = Self::connect(p, &self.writer_read_tls, WRITER_READ_ALPN).await?;
            let mut b = scope.dataset.to_vec();
            for num in [id, p.incarnation.get(), grant.get()] {
                b.extend(num.to_le_bytes())
            }
            b.extend(root);
            b.extend(at.to_le_bytes());
            b.extend((dst.len() as u32).to_le_bytes());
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
            let len = 32 + dst.len();
            if head != header(scope.pool, server_id(id), p.incarnation, round, REPLY, len) {
                return Err(bad());
            }
            let b = body(&mut s, len).await?;
            if b[..32] != want {
                return Err(bad());
            }
            pin.publish_committed(root, &b[32..], dst)
                .map_err(|_| denied())
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
}
