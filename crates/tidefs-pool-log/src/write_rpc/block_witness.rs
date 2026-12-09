// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Canonical block reads use the read listener for reference metadata only.
//! The two ordered digests come from a quorum-checked Pool read, never from
//! the RDMA peer. This trusts authenticated voters to read the selected root.
use super::{
    wire::{bad, body, header, n, nz, send, server_id, HEADER},
    *,
};
use tidefs_canonical_frame::{
    encode_into, DatasetId, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES, MAX_PAYLOAD,
};
use tidefs_delegation_rpc::{
    Access, BoundView, GrantOffer, Holder, Scope, VOLUME_BLOCK_BYTES as BLOCK,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const CALL: u16 = 0x0313;
const REPLY: u16 = 0x0314;
const REQUEST: usize = 120;
const DIGEST: usize = 32;
const RESPONSE: usize = 3 * DIGEST;
const SIZES: [usize; 2] = [MAX_PAYLOAD, BLOCK - MAX_PAYLOAD];

async fn send_witness(
    stream: &mut (impl AsyncWrite + Unpin),
    h: &[u8; HEADER],
    body: &[u8],
) -> io::Result<()> {
    if std::env::var_os("TIDEFS_PROBE_JOINED_WITNESS").is_none() {
        return send(stream, h, body).await;
    }
    if !matches!(body.len(), REQUEST | RESPONSE) {
        return Err(bad());
    }
    let mut message = [0; HEADER + REQUEST];
    let end = HEADER + body.len();
    message[..HEADER].copy_from_slice(h);
    message[HEADER..end].copy_from_slice(body);
    stream.write_all(&message[..end]).await?;
    stream.flush().await?;
    stream.shutdown().await
}

pub(super) fn offset(d: &Domain, block: u64) -> io::Result<u64> {
    if !d.canonical_volume() || block >= d.volume_bytes / BLOCK as u64 {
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
        scope.pool,
        scope.holder,
        scope.incarnation,
        round,
        CALL,
        REQUEST,
    ) {
        return Err(bad());
    }
    let b = body(s, REQUEST).await?;
    if b[..16] != d.dataset || n(&b, 16) != id || nz(&b, 24)? != inc || b[88..] != d.wire_root() {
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
    let data = v
        .canonical_block_for(offer, offset(d, block)?, leaf)
        .await?;
    let mut response = [0; RESPONSE];
    response[..DIGEST].copy_from_slice(&correlation(&h, &b));
    let mut frame = [0; FRAME_BYTES];
    for ((key, fragment), out) in keys(d, offer.view.root_digest, block)
        .into_iter()
        .zip(data.chunks(MAX_PAYLOAD))
        .zip(response[DIGEST..].chunks_exact_mut(DIGEST))
    {
        let reference = encode_into(key, fragment, &mut frame).map_err(|_| bad())?;
        out.copy_from_slice(&reference.digest);
    }
    send_witness(
        s,
        &header(d.pool, server_id(id), inc, round, REPLY, RESPONSE),
        &response,
    )
    .await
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
        let p = &self.peers[index(id)?];
        self.check_read_offer(h, offer)?;
        offset(&self.domain, block)?;
        let (_credit, round) = self.admission()?;
        let (pin, view) = h.begin_read_view(offer.serial).map_err(|_| denied())?;
        let pin = ReadPin(Some(pin));
        if view != offer.view {
            return Err(denied());
        }
        timeout(LIMIT, async {
            let mut timing = std::env::var_os("TIDEFS_TRACE_WARM_WITNESS")
                .is_some()
                .then_some((Duration::ZERO, Duration::ZERO));
            let mut s = Self::connect_measured(p, &self.read_tls, READ_ALPN, timing.as_mut()).await?;
            let connected = timing.map(|phases| (phases, std::time::Instant::now()));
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
            let scope = offer.scope;
            let head = header(
                scope.pool,
                scope.holder,
                scope.incarnation,
                round,
                CALL,
                REQUEST,
            );
            let want = correlation(&head, &b);
            send_witness(&mut s, &head, &b).await?;
            let mut head = [0; HEADER];
            s.read_exact(&mut head).await?;
            if head
                != header(
                    scope.pool,
                    server_id(id),
                    p.incarnation,
                    round,
                    REPLY,
                    RESPONSE,
                )
            {
                return Err(bad());
            }
            let b = body(&mut s, RESPONSE).await?;
            if b[..DIGEST] != want {
                return Err(bad());
            }
            let keys = keys(&self.domain, view.root_digest, block);
            let refs = std::array::from_fn(|part| FrameRef {
                key: keys[part],
                payload_len: SIZES[part] as u32,
                digest: b[(1 + part) * DIGEST..(2 + part) * DIGEST]
                    .try_into()
                    .unwrap(),
            });
            let published = pin.0
                .as_ref()
                .unwrap()
                .publish_read(|| refs)
                .map_err(|_| denied());
            if let Some(((tcp, tls), request)) = connected.filter(|_| published.is_ok()) {
                eprintln!(
                    "WITNESS-RPC {block} {} {} {}",
                    tcp.as_nanos(), tls.as_nanos(), request.elapsed().as_nanos(),
                );
            }
            published
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
}
