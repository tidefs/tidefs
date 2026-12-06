// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One read-only grant, complete logical map, and only the allocated frames
//! touched by the range. Never copy a reply directly into the caller's slice.
use super::{
    wire::{bad, body, header, n, nz, send, server_id, HEADER},
    *,
};
use tidefs_canonical_frame::{DatasetId, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES};
use tidefs_delegation_rpc::{
    BoundView, Holder, InlineLookup, InlineRange, PreparedRead, Scope, VolumeCache, INLINE_CHUNKS,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
const CALL: u16 = 0x0303;
const REPLY: u16 = 0x0304;
const REQUEST: usize = 92;
const REF: usize = 52;
const MAX: usize = 33 + INLINE_CHUNKS * REF + 2 * FRAME_BYTES;
fn request(q: InlineRange, id: u64, inc: Nz) -> Vec<u8> {
    let mut b = q.scope.dataset.to_vec();
    for num in [id, inc.get(), q.grant.get(), q.view.applied_index.get()] {
        b.extend(num.to_le_bytes())
    }
    b.extend(q.view.root_digest);
    b.extend(q.offset.to_le_bytes());
    b.extend(q.len.to_le_bytes());
    b
}
fn digest(h: &[u8; HEADER], b: &[u8]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(b"TIDEFS:READ:CALL:1\0");
    hash.update(h);
    hash.update(b);
    *hash.finalize().as_bytes()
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
    let holder = h[36..52].try_into().unwrap();
    let incarnation = nz(&h, 52)?;
    let round = nz(&h, 60)?;
    if h != header(d.pool, holder, incarnation, round, CALL, REQUEST) {
        return Err(bad());
    }
    let b = body(s, REQUEST).await?;
    if b[..16] != d.dataset || n(&b, 16) != id || nz(&b, 24)? != inc {
        return Err(bad());
    }
    let q = InlineRange {
        scope: Scope {
            pool: d.pool,
            dataset: d.dataset,
            holder,
            incarnation,
        },
        grant: nz(&b, 32)?,
        view: BoundView {
            applied_index: nz(&b, 40)?,
            root_digest: b[48..80].try_into().unwrap(),
        },
        offset: n(&b, 80),
        len: u32::from_le_bytes(b[88..].try_into().unwrap()),
    };
    if !q.valid() {
        return Err(bad());
    }
    let (refs, frames) = v.peer_frames(q, leaf).await?;
    let mut reply = digest(&h, &b).to_vec();
    reply.push(refs.len() as u8);
    for r in refs {
        reply.extend(r.key.ordinal.to_le_bytes());
        reply.extend(r.key.version.to_le_bytes());
        reply.extend(r.payload_len.to_le_bytes());
        reply.extend(r.digest)
    }
    reply.extend(frames);
    send(
        s,
        &header(d.pool, server_id(id), inc, round, REPLY, reply.len()),
        &reply,
    )
    .await
}
impl Client {
    /// Publish the complete verified map for this local read grant without
    /// requesting any payload. A transport interruption may start a fresh
    /// map-only round at another configured voter. The returned slot is only
    /// a routing hint: a matching local map needs no network round at all.
    pub async fn prepare_reader_map(
        &self,
        first: u64,
        cache: &VolumeCache,
        h: &Holder,
        grant: Nz,
    ) -> io::Result<u64> {
        let (slot, map) = self
            .probe_read_roster(first, |slot| self.prepare_read(slot, cache, h, grant, 0, 0))
            .await?;
        map.publish(&mut []).map_err(cache_err)?;
        Ok(slot)
    }
    /// Fill one immutable frame named by the holder's already verified map.
    /// The one-byte logical range touches exactly that frame; the voter supplies
    /// its entire canonical encoding. No arbitrary offset or naked digest source.
    pub async fn warm_inline_frame(
        &self,
        id: u64,
        cache: &VolumeCache,
        h: &Holder,
        grant: Nz,
        want: FrameRef,
    ) -> io::Result<()> {
        // A caller with another holder's client must not inspect its map,
        // even to reject a mismatched frame before the read RPC.
        self.holder_scope(h)?;
        let bound =
            tidefs_delegation_rpc::FrameUse::begin_inline(h, grant, cache, want.key.ordinal)
                .map_err(cache_err)?;
        let actual = bound.expected();
        bound.finish().map_err(cache_err)?;
        if actual != want {
            return Err(bad());
        }
        self.prepare_read(
            id,
            cache,
            h,
            grant,
            want.key.ordinal * tidefs_canonical_frame::MAX_PAYLOAD as u64,
            1,
        )
        .await?
        .publish(&mut [0])
        .map_err(cache_err)
    }
    /// Hits/holes reuse verified content without network I/O. A prepared answer
    /// is private and is still subject to the gate at final publication.
    pub async fn prepare_read<'a>(
        &self,
        id: u64,
        cache: &'a VolumeCache,
        h: &'a Holder,
        grant: Nz,
        at: u64,
        len: usize,
    ) -> io::Result<PreparedRead<'a>> {
        let p = &self.peers[index(id)?];
        self.holder_scope(h)?;
        let entry = cache.inline(h, grant, at, len).map_err(cache_err)?;
        let fill = match entry {
            InlineLookup::Hit(read) => return Ok(read),
            InlineLookup::Miss(f) => f,
        };
        let q = fill.request();
        let (_credit, round) = self.admission()?;
        timeout(LIMIT, async {
            let mut s = Self::connect(p, &self.read_tls, READ_ALPN).await?;
            let b = request(q, id, p.incarnation);
            let h = header(
                self.domain.pool,
                q.scope.holder,
                q.scope.incarnation,
                round,
                CALL,
                REQUEST,
            );
            let want = digest(&h, &b);
            send(&mut s, &h, &b).await?;
            let mut h = [0; HEADER];
            s.read_exact(&mut h).await?;
            let len = u32::from_le_bytes(h[16..20].try_into().unwrap()) as usize;
            if !(33..=MAX).contains(&len)
                || h != header(
                    self.domain.pool,
                    server_id(id),
                    p.incarnation,
                    round,
                    REPLY,
                    len,
                )
            {
                return Err(bad());
            }
            let b = body(&mut s, len).await?;
            let count = b[32] as usize;
            if b[..32] != want || count > INLINE_CHUNKS || 33 + count * REF > b.len() {
                return Err(bad());
            }
            let mut refs = Vec::with_capacity(count);
            for row in b[33..33 + count * REF].chunks_exact(REF) {
                refs.push(FrameRef {
                    key: FrameKey {
                        dataset: DatasetId(q.scope.dataset),
                        object: ObjectId(*b"TIDE:VOL:RAW:v1\0"),
                        kind: Kind::Data,
                        ordinal: n(row, 0),
                        version: n(row, 8),
                    },
                    payload_len: u32::from_le_bytes(row[16..20].try_into().unwrap()),
                    digest: row[20..].try_into().unwrap(),
                })
            }
            fill.stage(refs, &b[33 + count * REF..]).map_err(cache_err)
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
}
pub(super) fn cache_err(e: tidefs_delegation_rpc::CacheReadError) -> io::Error {
    io::Error::other(format!("delegated read: {e:?}"))
}
