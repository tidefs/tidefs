// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Canonical block reads use the read listener for reference metadata only.
//! The two ordered digests come from a quorum-checked Pool read, never from
//! the RDMA peer. This trusts authenticated voters to read the selected root.
use crate::range_phases;
use super::{
    wire::{bad, body, header, n, nz, send, server_id, HEADER},
    *,
};
use tidefs_canonical_frame::{
    encode_into, DatasetId, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES, MAX_PAYLOAD,
};
use tidefs_delegation_rpc::{
    Access, BoundView, GrantOffer, Holder, Scope, VOLUME_BLOCK_BYTES as BLOCK, WITNESSED_READ_BLOCKS,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};

const CALL: u16 = 0x0313;
const REPLY: u16 = 0x0314;
const RANGE_CALL: u16 = 0x0317;
const RANGE_REPLY: u16 = 0x0318;
const REQUEST: usize = 120;
const DIGEST: usize = 32;
const RANGE_REQUEST: usize = REQUEST + 8;
fn response_len(count: usize) -> usize { (1 + 2 * count) * DIGEST }
const SIZES: [usize; 2] = [MAX_PAYLOAD, BLOCK - MAX_PAYLOAD];

pub(super) fn offset(d: &Domain, block: u64) -> io::Result<u64> {
    range_offset(d, block, 1)
}

pub(super) fn range_offset(d: &Domain, block: u64, count: usize) -> io::Result<u64> {
    let capacity = d.volume_bytes / BLOCK as u64;
    if !d.canonical_volume() || !(1..=WITNESSED_READ_BLOCKS).contains(&count)
        || count as u64 > capacity.saturating_sub(block)
    {
        return Err(bad());
    }
    Ok(block * BLOCK as u64)
}

// A reader's grant index is specific to that reader, even at the same Pool
// root. Bind it in the request, not in the frame key: peers need identical
// references for an immutable block regardless of their grant serials.
fn keys(d: &Domain, root: [u8; 32], block: u64) -> [FrameKey; 2] {
    let mut h = blake3::Hasher::new_derive_key("TideFS canonical RDMA block object v1");
    h.update(&d.pool);
    h.update(&d.dataset);
    h.update(&d.wire_root());
    h.update(&root);
    let object = ObjectId(h.finalize().as_bytes()[..16].try_into().unwrap());
    std::array::from_fn(|part| FrameKey {
        object,
        dataset: DatasetId(d.dataset),
        kind: Kind::Data,
        version: 1,
        // offset() established that block fits within a u64 byte range.
        ordinal: 2 * block + part as u64,
    })
}

fn correlation(h: &[u8; HEADER], b: &[u8]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new_derive_key("TideFS canonical block witness request v1");
    hash.update(h);
    hash.update(b);
    *hash.finalize().as_bytes()
}

pub(super) async fn serve(
    s: &mut (impl AsyncRead + AsyncWrite + Unpin),
    d: &Domain,
    id: u64,
    inc: Nz,
    leaf: tokio_rustls::rustls::pki_types::CertificateDer<'static>,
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
    let request = |op, len| header(scope.pool, scope.holder, scope.incarnation, round, op, len);
    let (len, reply) = if h == request(CALL, REQUEST) {
        (REQUEST, REPLY)
    } else if h == request(RANGE_CALL, RANGE_REQUEST) {
        (RANGE_REQUEST, RANGE_REPLY)
    } else {
        return Err(bad());
    };
    let b = body(s, len).await?;
    if b[..16] != d.dataset || n(&b, 16) != id || nz(&b, 24)? != inc || b[88..REQUEST] != d.wire_root() {
        return Err(bad());
    }
    let offer = GrantOffer {
        scope,
        serial: nz(&b, 32)?,
        mode: Access::Read,
        view: BoundView {
            applied_index: nz(&b, 40)?,
            root_digest: b[48..80].try_into().unwrap(),
        },
    };
    let block = n(&b, 80);
    let mut response = Vec::new();
    response.extend(correlation(&h, &b));
    let mut frame = [0; FRAME_BYTES];
    if len == REQUEST {
        let data = v.canonical_block_for(offer, offset(d, block)?, leaf).await?;
        append_block(d, offer, block, &data, &mut frame, &mut response)?;
    } else {
        let count = usize::try_from(n(&b, REQUEST)).map_err(|_| bad())?;
        if count < 2 { return Err(bad()); }
        let at = range_offset(d, block, count)?;
        let start = range_phases::clock(block, count);
        let (data, phase) = v.canonical_range_for(offer, at, count, leaf, start.is_some()).await?;
        if data.len() != count * BLOCK { return Err(bad()); }
        let encode = start.map(|_| std::time::Instant::now());
        for (i, data) in data.chunks_exact(BLOCK).enumerate() {
            append_block(d, offer, block + i as u64, data, &mut frame, &mut response)?;
        }
        let encoding = range_phases::elapsed(encode);
        send(s, &header(d.pool, server_id(id), inc, round, reply, response.len()), &response).await?;
        if start.is_some() {
            static SAMPLES: range_phases::Series<10> = range_phases::Series::new();
            SAMPLES.record("voter", ["worker", "barrier", "check_lock", "raft", "rechecks",
                "executor", "applied_lock", "pool", "encode", "total"], [phase.worker, phase.barrier,
                phase.check.gate, phase.check.raft, phase.check.rechecks, phase.executor,
                phase.applied_lock, phase.pool, encoding, range_phases::elapsed(start)]);
        }
        return Ok(());
    }
    send(s, &header(d.pool, server_id(id), inc, round, reply, response.len()), &response).await
}

fn append_block(
    d: &Domain, offer: GrantOffer, block: u64, data: &[u8],
    frame: &mut [u8; FRAME_BYTES], response: &mut Vec<u8>,
) -> io::Result<()> {
    for (key, fragment) in keys(d, offer.view.root_digest, block).into_iter().zip(data.chunks(MAX_PAYLOAD)) {
        let reference = encode_into(key, fragment, frame).map_err(|_| bad())?;
        response.extend(reference.digest);
    }
    Ok(())
}

impl Client {
    /// Get exactly two frame references for an aligned 4 KiB block (including
    /// holes). This gives no bytes and conveys no authority for a later post.
    /// The caller must separately select a current pair and recheck the gate
    /// when posting or publishing. `id` is a single configured voter slot.
    pub async fn canonical_block_witness(
        &self,
        id: u64,
        h: &Holder,
        offer: GrantOffer,
        block: u64,
    ) -> io::Result<[FrameRef; 2]> {
        self.witness(id, h, offer, block, 1, |root, digests| {
            decode_block(&self.domain, root, block, digests)
        }).await.map(|(refs, _)| refs)
    }

    /// Check one complete contiguous range in a single fresh voter round.
    pub(super) async fn canonical_range_witness(
        &self, id: u64, h: &Holder, offer: GrantOffer, block: u64, count: usize,
    ) -> io::Result<(Vec<[FrameRef; 2]>, range_phases::Client)> {
        if count < 2 { return Err(bad()); }
        self.witness(id, h, offer, block, count, |root, digests| {
            digests.chunks_exact(2 * DIGEST).enumerate().map(|(i, data)| {
                decode_block(&self.domain, root, block + i as u64, data)
            }).collect()
        }).await
    }

    async fn witness<T>(
        &self, id: u64, h: &Holder, offer: GrantOffer, block: u64, count: usize,
        decode: impl FnOnce([u8; 32], &[u8]) -> T,
    ) -> io::Result<(T, range_phases::Client)> {
        let started = range_phases::clock(block, count);
        let p = self.peer(id)?;
        self.check_read_offer(h, offer)?;
        range_offset(&self.domain, block, count)?;
        let (_credit, round) = self.admission()?;
        let (pin, view) = h.begin_read_view(offer.serial).map_err(|_| denied())?;
        let pin = ReadPin(Some(pin));
        if view != offer.view {
            return Err(denied());
        }
        timeout(LIMIT, async {
            let connect_start = started.map(|_| std::time::Instant::now());
            let mut s = self.connect(id, p, &self.read_tls, READ_ALPN).await?;
            let connect = range_phases::elapsed(connect_start);
            let exchange_start = started.map(|_| std::time::Instant::now());
            let mut b = offer.scope.dataset.to_vec();
            for num in [
                id,
                p.incarnation.get(),
                offer.serial.get(),
                view.applied_index.get(),
            ] {
                b.extend(num.to_le_bytes());
            }
            b.extend(view.root_digest);
            b.extend(block.to_le_bytes());
            b.extend(self.domain.wire_root());
            let (call, reply) = if count == 1 {
                (CALL, REPLY)
            } else {
                b.extend((count as u64).to_le_bytes());
                (RANGE_CALL, RANGE_REPLY)
            };
            let scope = offer.scope;
            let head = header(
                scope.pool,
                scope.holder,
                scope.incarnation,
                round,
                call,
                b.len(),
            );
            let want = correlation(&head, &b);
            send(&mut s, &head, &b).await?;
            let mut head = [0; HEADER];
            s.read_exact(&mut head).await?;
            if head
                != header(
                    scope.pool,
                    server_id(id),
                    p.incarnation,
                    round,
                    reply,
                    response_len(count),
                )
            {
                return Err(bad());
            }
            let b = body(&mut s, response_len(count)).await?;
            if b[..DIGEST] != want {
                return Err(bad());
            }
            let refs = pin.0
                .as_ref()
                .unwrap()
                .publish_read(|| decode(view.root_digest, &b[DIGEST..]))
                .map_err(|_| denied())?;
            Ok((refs, range_phases::Client { connect, exchange: range_phases::elapsed(exchange_start),
                total: range_phases::elapsed(started) }))
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
}

fn decode_block(d: &Domain, root: [u8; 32], block: u64, digests: &[u8]) -> [FrameRef; 2] {
    let keys = keys(d, root, block);
    std::array::from_fn(|part| FrameRef {
        key: keys[part],
        payload_len: SIZES[part] as u32,
        digest: digests[part * DIGEST..(part + 1) * DIGEST].try_into().unwrap(),
    })
}
