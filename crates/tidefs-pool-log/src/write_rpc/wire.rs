// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
pub(super) use tidefs_delegation_rpc::envelope::{header, HEADER};
use tidefs_delegation_rpc::{
    authority::{WriteOutcome, WriteStatus},
    Scope,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
const CALL: u16 = 0x0301;
pub(super) const REPLY: u16 = 0x0302;
const PREFIX: usize = 88; // dataset, target id/incarnation, grant, op, root, offset
pub(super) const RESULT: usize = 93; // dataset, request digest, decided slot, root, count, status
pub(super) fn bad() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
pub(super) fn n(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
pub(super) fn nz(b: &[u8], at: usize) -> io::Result<Nz> {
    Nz::new(n(b, at)).ok_or_else(bad)
}
pub(super) async fn body(stream: &mut (impl AsyncRead + Unpin), len: usize) -> io::Result<Vec<u8>> {
    let mut b = vec![0; len];
    stream.read_exact(&mut b).await?;
    if stream.read(&mut [0]).await? != 0 {
        return Err(bad());
    }
    Ok(b)
}
pub(super) async fn send(
    stream: &mut (impl AsyncWrite + Unpin),
    h: &[u8; HEADER],
    b: &[u8],
) -> io::Result<()> {
    stream.write_all(h).await?;
    stream.write_all(b).await?;
    stream.flush().await?;
    stream.shutdown().await
}
pub(super) fn server_id(slot: u64) -> [u8; 16] {
    (slot as u128).to_le_bytes()
}
pub(super) async fn send_call(
    stream: &mut (impl AsyncWrite + Unpin),
    d: &Domain,
    r: &WriteRequest,
    id: u64,
    inc: Nz,
    round: Nz,
) -> io::Result<usize> {
    let e = crate::volume::Entry::decode(d, &r.payload).ok_or_else(bad)?;
    let s = e.scope(d);
    let (g, op, before, at, bytes) = e.fields();
    let mut b = d.dataset.to_vec();
    for num in [id, inc.get(), g.get(), op.get()] {
        b.extend(num.to_le_bytes())
    }
    b.extend(before);
    b.extend(at.to_le_bytes());
    b.extend(bytes);
    send(
        stream,
        &header(d.pool, s.holder, s.incarnation, round, CALL, b.len()),
        &b,
    )
    .await?;
    Ok(bytes.len())
}
pub(super) async fn recv_call(
    stream: &mut (impl AsyncRead + Unpin),
    d: &Domain,
    id: u64,
    inc: Nz,
    leaf: &[u8],
) -> io::Result<(Nz, WriteRequest)> {
    let mut h = [0; HEADER];
    stream.read_exact(&mut h).await?;
    let len = u32::from_le_bytes(h[16..20].try_into().unwrap()) as usize;
    let holder = h[36..52].try_into().unwrap();
    let incarnation = nz(&h, 52)?;
    let round = nz(&h, 60)?;
    if len != PREFIX + tidefs_delegation_rpc::VOLUME_BLOCK_BYTES
        || h != header(d.pool, holder, incarnation, round, CALL, len)
    {
        return Err(bad());
    }
    let b = body(stream, len).await?;
    if b[..16] != d.dataset || n(&b, 16) != id || nz(&b, 24)? != inc {
        return Err(bad());
    }
    let s = Scope {
        pool: d.pool,
        dataset: d.dataset,
        holder,
        incarnation,
    };
    let at = n(&b, 80);
    if !d.io_range(at, len - PREFIX) {
        return Err(bad());
    }
    Ok((
        round,
        WriteRequest::from_peer(
            s,
            leaf,
            nz(&b, 32)?,
            nz(&b, 40)?,
            b[48..80].try_into().unwrap(),
            at,
            &b[PREFIX..],
        )?,
    ))
}
fn reply_payload(d: &Domain, r: &WriteReply) -> io::Result<Vec<u8>> {
    let mut b = d.dataset.to_vec();
    b.extend(r.digest);
    b.extend(r.outcome.index.get().to_le_bytes());
    b.extend(r.outcome.root);
    b.extend(r.outcome.count.to_le_bytes());
    b.push(match r.outcome.status {
        WriteStatus::Written => 1,
        WriteStatus::Closed => 2,
        WriteStatus::WrongRoot => 3,
        WriteStatus::Conflict => 4,
        WriteStatus::NoSpace if d.filesystem && r.outcome.count == 0 => 5,
        WriteStatus::NoSpace => return Err(bad()),
    });
    Ok(b)
}
pub(super) async fn send_reply(
    stream: &mut (impl AsyncWrite + Unpin),
    d: &Domain,
    id: u64,
    inc: Nz,
    round: Nz,
    r: &WriteReply,
) -> io::Result<()> {
    send(
        stream,
        &header(d.pool, server_id(id), inc, round, REPLY, RESULT),
        &reply_payload(d, r)?,
    )
    .await
}

// Only the filesystem edit protocol uses these framed replies. Block RPCs
// still require the one-shot TLS close after the reply.
pub(super) async fn send_framed_reply(
    stream: &mut (impl AsyncWrite + Unpin),
    d: &Domain,
    id: u64,
    inc: Nz,
    round: Nz,
    r: &WriteReply,
) -> io::Result<()> {
    send_frame(
        stream,
        &header(d.pool, server_id(id), inc, round, REPLY, RESULT),
        &reply_payload(d, r)?,
    )
    .await
}

pub(super) async fn send_frame(
    stream: &mut (impl AsyncWrite + Unpin),
    h: &[u8; HEADER],
    body: &[u8],
) -> io::Result<()> {
    let mut frame = Vec::with_capacity(HEADER + body.len());
    frame.extend_from_slice(h);
    frame.extend_from_slice(body);
    stream.write_all(&frame).await?;
    stream.flush().await
}

pub(super) async fn recv_framed_reply(
    stream: &mut (impl AsyncRead + Unpin),
    d: &Domain,
    id: u64,
    inc: Nz,
    round: Nz,
    digest: [u8; 32],
    size: usize,
) -> io::Result<WriteReply> {
    check_reply_header(stream, d, id, inc, round).await?;
    let mut b = [0; RESULT];
    stream.read_exact(&mut b).await?;
    decode_outcome(&b, d, digest, size)
}
pub(super) async fn recv_reply(
    stream: &mut (impl AsyncRead + Unpin),
    d: &Domain,
    id: u64,
    inc: Nz,
    round: Nz,
    digest: [u8; 32],
    size: usize,
) -> io::Result<WriteReply> {
    check_reply_header(stream, d, id, inc, round).await?;
    recv_outcome(stream, d, digest, size).await
}
async fn check_reply_header(
    stream: &mut (impl AsyncRead + Unpin),
    d: &Domain,
    id: u64,
    inc: Nz,
    round: Nz,
) -> io::Result<()> {
    let mut h = [0; HEADER];
    stream.read_exact(&mut h).await?;
    if h != header(d.pool, server_id(id), inc, round, REPLY, RESULT) {
        return Err(bad());
    }
    Ok(())
}
pub(super) async fn recv_outcome(
    stream: &mut (impl AsyncRead + Unpin),
    d: &Domain,
    digest: [u8; 32],
    size: usize,
) -> io::Result<WriteReply> {
    let b = body(stream, RESULT).await?;
    decode_outcome(&b, d, digest, size)
}
fn decode_outcome(b: &[u8], d: &Domain, digest: [u8; 32], size: usize) -> io::Result<WriteReply> {
    if b[..16] != d.dataset || b[16..48] != digest {
        return Err(bad());
    }
    let count = u32::from_le_bytes(b[88..92].try_into().unwrap());
    let status = match (b[92], count) {
        (1, c) if c as usize == size => WriteStatus::Written,
        (2, 0) => WriteStatus::Closed,
        (3, 0) => WriteStatus::WrongRoot,
        (4, 0) => WriteStatus::Conflict,
        (5, 0) if d.filesystem => WriteStatus::NoSpace,
        _ => return Err(bad()),
    };
    Ok(WriteReply {
        digest,
        outcome: WriteOutcome {
            index: nz(&b, 48)?,
            root: b[56..88].try_into().unwrap(),
            count,
            status,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    // A plausible reply cannot complete a different application request. TLS
    // identity/close are checked by the actual stream tests, not by this cursor.
    #[tokio::test]
    async fn decision_requires_exact_request_round_and_count() {
        let d = crate::test_volume_domain();
        let inc = Nz::new(9).unwrap();
        let round = Nz::new(18).unwrap();
        let mut b = b"TDRP\x01\0\0\0\x02\x03\0\0".to_vec();
        b.extend(84u32.to_le_bytes());
        b.extend(93u32.to_le_bytes());
        b.extend(d.pool);
        b.extend(2u128.to_le_bytes());
        for x in [9u64, 18, 0, 1] {
            b.extend(x.to_le_bytes())
        }
        b.extend(d.dataset);
        b.extend([33; 32]);
        b.extend(10u64.to_le_bytes());
        b.extend([59; 32]);
        b.extend(4096u32.to_le_bytes());
        b.push(1);
        assert_eq!(
            recv_reply(&mut b.as_slice(), &d, 2, inc, round, [33; 32], 4096)
                .await
                .unwrap()
                .outcome
                .count,
            4096
        );
        for ix in [0, 8, 16, 20, 36, 52, 60, 68, 76, 84, 100, 172, 176] {
            let mut other = b.clone();
            other[ix] ^= 1;
            assert!(
                recv_reply(&mut other.as_slice(), &d, 2, inc, round, [33; 32], 4096)
                    .await
                    .is_err(),
                "offset {ix}"
            );
        }
        let mut frames = b.clone();
        frames.extend_from_slice(&b);
        let mut cursor = frames.as_slice();
        assert!(
            recv_framed_reply(&mut cursor, &d, 2, inc, round, [33; 32], 4096)
                .await
                .is_ok()
        );
        assert_eq!(cursor, b);
        assert!(recv_framed_reply(
            &mut cursor,
            &d,
            2,
            inc,
            Nz::new(19).unwrap(),
            [33; 32],
            4096
        )
        .await
        .is_err());
        let mut short = &b[..b.len() - 1];
        assert!(
            recv_framed_reply(&mut short, &d, 2, inc, round, [33; 32], 4096)
                .await
                .is_err()
        );
        b.push(0);
        assert!(
            recv_reply(&mut b.as_slice(), &d, 2, inc, round, [33; 32], 4096)
                .await
                .is_err()
        );
    }
}
