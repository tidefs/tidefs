// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{
    wire::{bad, header, n, nz, server_id, HEADER},
    *,
};
use tidefs_canonical_frame::{namespace_wire::{valid_name, MAX_NAME_BYTES}, MAX_PAYLOAD};
use tidefs_delegation_rpc::{Access, Holder};
use tidefs_local_member::{DirectoryEntries, NamedFile};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub(super) const ALPN: &[u8] = b"tidefs-filesystem-observe/2";
const CALL: u16 = 0x031a;
const REPLY: u16 = 0x031b;
const PREFIX: usize = 105;
const RESULT: usize = 49;
const MAX_OPERAND_BYTES: usize = 1 + 2 * MAX_NAME_BYTES;

// Unlike the single-exchange RPC sender, do not half-close after a frame.
async fn send_frame(
    stream: &mut (impl AsyncWrite + Unpin),
    header: &[u8; HEADER],
    body: &[u8],
) -> io::Result<()> {
    stream.write_all(header).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

// The checked length bounds this frame. EOF would close the connection,
// and bytes from any next frame are checked independently by its header.
async fn frame_body(stream: &mut (impl AsyncRead + Unpin), len: usize) -> io::Result<Vec<u8>> {
    let mut body = vec![0; len];
    stream.read_exact(&mut body).await?;
    Ok(body)
}

// TLS identity can be reused; the grant, round, majority, selected root and
// member bytes cannot. Server ingress still enforces the original 3s maximum
// total worker lifetime, including handshake and all idle time.
const OBSERVATIONS_PER_STREAM: u8 = 32;
const REUSE_SINCE_SEND: Duration = Duration::from_millis(100);
const CONTINUATION_IDLE: Duration = Duration::from_millis(125);
const REUSE_AGE: Duration = Duration::from_secs(2);
pub(super) type IdleSlot = std::sync::Mutex<Option<ObservationStream>>;
pub(super) struct ObservationStream {
    tls: tokio_rustls::client::TlsStream<TcpStream>,
    started: tokio::time::Instant,
    last_send: tokio::time::Instant,
    used: u8,
}

impl ObservationStream {
    fn reusable(&self) -> bool {
        self.used < OBSERVATIONS_PER_STREAM
            && self.started.elapsed() < REUSE_AGE
            && self.last_send.elapsed() < REUSE_SINCE_SEND
    }
}

#[derive(Clone, Copy)]
pub enum FilesystemObservation<'a> {
    Barrier,
    Directory,
    Lookup(&'a [u8]),
    RenameCheck { from: &'a [u8], to: &'a [u8] },
    Inode { inode: Nz, offset: u64, size: u32 },
}

pub enum FilesystemResult {
    Absent,
    File(NamedFile, Vec<u8>),
    Directory(DirectoryEntries),
    RenameOperands([Option<Nz>; 2]),
}

// A Format-1 Names frame uses 272 bytes per row. The compact wire
// record uses at most 264; the enclosing RPC imposes the same payload cap.
fn directory_bytes(rows: DirectoryEntries, out: &mut Vec<u8>) -> io::Result<()> {
    for (name, inode) in rows {
        if valid_name(&name).is_err()
            || inode == Nz::MIN
            || out.len() + 9 + name.len() > RESULT + MAX_PAYLOAD
        {
            return Err(bad());
        }
        out.push(name.len() as u8);
        out.extend(inode.get().to_le_bytes());
        out.extend(name);
    }
    Ok(())
}

fn decode_directory(mut data: &[u8]) -> io::Result<DirectoryEntries> {
    let mut rows: DirectoryEntries = Vec::new();
    while !data.is_empty() {
        let len = 9 + data[0] as usize;
        if data.len() < len {
            return Err(bad());
        }
        let (row, rest) = data.split_at(len);
        let inode = nz(row, 1)?;
        let name = &row[9..];
        if valid_name(name).is_err()
            || inode == Nz::MIN
            || rows
                .last()
                .is_some_and(|(previous, _)| previous.as_slice() >= name)
        {
            return Err(bad());
        }
        rows.push((name.to_vec(), inode));
        data = rest;
    }
    Ok(rows)
}

impl<'a> FilesystemObservation<'a> {
    fn kind(self) -> &'static str {
        match self {
            Self::Barrier => "barrier",
            Self::Directory => "directory",
            Self::Lookup(_) => "lookup",
            Self::RenameCheck { .. } => "rename check",
            Self::Inode { .. } => "inode",
        }
    }

    fn decode(op: u8, bytes: &'a [u8]) -> io::Result<Self> {
        match op {
            0 if bytes.is_empty() => Ok(Self::Barrier),
            1 if valid_name(bytes).is_ok() => Ok(Self::Lookup(bytes)),
            2 if bytes.len() == 20 => {
                let size = u32::from_le_bytes(bytes[16..].try_into().unwrap());
                if size as usize > MAX_PAYLOAD {
                    return Err(bad());
                }
                Ok(Self::Inode {
                    inode: nz(bytes, 0)?,
                    offset: n(bytes, 8),
                    size,
                })
            }
            3 if bytes.is_empty() => Ok(Self::Directory),
            4 => {
                let (&len, pair) = bytes.split_first().ok_or_else(bad)?;
                let (from, to) = pair.split_at_checked(usize::from(len)).ok_or_else(bad)?;
                if valid_name(from).is_err() || valid_name(to).is_err() {
                    return Err(bad());
                }
                Ok(Self::RenameCheck { from, to })
            }
            _ => Err(bad()),
        }
    }
    fn encode(self, prefix: &mut Vec<u8>) -> io::Result<()> {
        match self {
            Self::Barrier => prefix.push(0),
            Self::Directory => prefix.push(3),
            Self::RenameCheck { from, to } if valid_name(from).is_ok() && valid_name(to).is_ok() => {
                prefix.extend([4, from.len() as u8]);
                prefix.extend(from);
                prefix.extend(to);
            }
            Self::Lookup(name) if valid_name(name).is_ok() => {
                prefix.push(1);
                prefix.extend(name);
            }
            Self::Inode {
                inode,
                offset,
                size,
            } if size as usize <= MAX_PAYLOAD => {
                prefix.push(2);
                prefix.extend(inode.get().to_le_bytes());
                prefix.extend(offset.to_le_bytes());
                prefix.extend(size.to_le_bytes());
            }
            _ => return Err(bad()),
        }
        Ok(())
    }
    fn matches(self, reply: NamedFile, len: usize) -> bool {
        if reply.links == 0 || reply.size as usize > MAX_PAYLOAD {
            return false;
        }
        match self {
            Self::Barrier | Self::Directory | Self::RenameCheck { .. } => false,
            Self::Lookup(_) => len == 0,
            Self::Inode {
                inode,
                offset,
                size,
            } => {
                reply.inode == inode
                    && len as u64
                        == u64::from(size).min(u64::from(reply.size).saturating_sub(offset))
            }
        }
    }
}

fn digest(h: &[u8; HEADER], b: &[u8]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new_derive_key("TideFS authenticated filesystem observation");
    hash.update(h);
    hash.update(b);
    *hash.finalize().as_bytes()
}

fn rename_operands(out: &[u8], request: FilesystemObservation<'_>) -> io::Result<FilesystemResult> {
    let FilesystemObservation::RenameCheck { from, to } = request else {
        return Err(bad());
    };
    if out.len() != RESULT {
        return Err(bad());
    }
    let pair = [Nz::new(n(out, 33)), Nz::new(n(out, 41))];
    if pair.contains(&Some(Nz::MIN)) || (from == to && pair[0] != pair[1]) {
        return Err(bad());
    }
    Ok(FilesystemResult::RenameOperands(pair))
}

impl Server {
    pub(super) async fn observe_filesystem(
        &self,
        stream: &mut tokio_rustls::server::TlsStream<TcpStream>,
        leaf: &CertificateDer<'static>,
        v: &Voter,
    ) -> io::Result<()> {
        let enrolled = self
            .enrollment
            .iter()
            .find(|row| row.maximum == Access::Write && row.holder.leaf == *leaf)
            .ok_or_else(denied)?;
        let mut previous = 0;
        for _ in 0..OBSERVATIONS_PER_STREAM {
            previous = self
                .observe_filesystem_round(stream, enrolled.holder.scope, leaf, v, previous)
                .await?;
        }
        Ok(())
    }

    async fn observe_filesystem_round(
        &self,
        stream: &mut tokio_rustls::server::TlsStream<TcpStream>,
        scope: tidefs_delegation_rpc::Scope,
        leaf: &CertificateDer<'static>,
        v: &Voter,
        previous: u64,
    ) -> io::Result<u64> {
        let mut h = [0; HEADER];
        if previous != 0 {
            // A parked observation stream cannot consume ingress capacity
            // for the full lifetime without sending a next frame. Once it
            // starts one, the outer worker deadline still bounds all work.
            timeout(CONTINUATION_IDLE, stream.read_exact(&mut h[..1]))
                .await
                .map_err(|_| io::ErrorKind::TimedOut)??;
            stream.read_exact(&mut h[1..]).await?;
        } else {
            stream.read_exact(&mut h).await?;
        }
        let round = nz(&h, 60)?;
        let len = u32::from_le_bytes(h[16..20].try_into().unwrap()) as usize;
        if round.get() <= previous
            || !(PREFIX..=PREFIX + MAX_OPERAND_BYTES).contains(&len)
            || h != header(
                scope.pool,
                scope.holder,
                scope.incarnation,
                round,
                CALL,
                len,
            )
        {
            return Err(bad());
        }
        let b = frame_body(stream, len).await?;
        if b[..16] != scope.dataset
            || n(&b, 16) != self.id
            || nz(&b, 24)? != self.inc
            || b[72..104] != self.domain.wire_root()
        {
            return Err(bad());
        }
        let request = FilesystemObservation::decode(b[104], &b[PREFIX..])?;
        let selected = v
            .filesystem_read(
                scope,
                nz(&b, 32)?,
                leaf.as_ref(),
                b[40..72].try_into().unwrap(),
                |member| match request {
                    FilesystemObservation::Barrier => {
                        member.verify_selected().map(|()| FilesystemResult::Absent)
                    }
                    FilesystemObservation::Directory => {
                        member.entries().map(FilesystemResult::Directory)
                    }
                    FilesystemObservation::RenameCheck { from, to } => {
                        member.rename_operands(from, to).map(FilesystemResult::RenameOperands)
                    }
                    FilesystemObservation::Lookup(name) => member.lookup(name).map(|p| {
                        p.map_or(FilesystemResult::Absent, |a| {
                            FilesystemResult::File(a, Vec::new())
                        })
                    }),
                    FilesystemObservation::Inode {
                        inode,
                        offset,
                        size,
                    } => member.read_inode(inode, offset, size).map(|p| {
                        p.map_or(FilesystemResult::Absent, |(a, data)| {
                            FilesystemResult::File(a, data)
                        })
                    }),
                },
            )
            .await
            .map_err(|(phase, error)| {
                if std::env::var_os("TIDEFS_TRACE_FILESYSTEM_OBSERVATION").is_some() {
                    tidefs_diagnostic_output::message(format_args!(
                        "cluster filesystem observation: {} failed at {phase}; voter {} round {round} ({:?})",
                        request.kind(), self.id, error.kind(),
                    ));
                }
                error
            })?;
        let mut out = digest(&h, &b).to_vec();
        match selected {
            FilesystemResult::File(file, data) => {
                out.push(1);
                out.extend(file.inode.get().to_le_bytes());
                out.extend(file.size.to_le_bytes());
                out.extend(file.links.to_le_bytes());
                out.extend(data);
            }
            FilesystemResult::Directory(rows) => {
                out.push(2);
                out.resize(RESULT, 0);
                directory_bytes(rows, &mut out)?;
            }
            FilesystemResult::Absent => out.resize(RESULT, 0),
            FilesystemResult::RenameOperands(pair) => {
                out.push(3);
                for inode in pair {
                    out.extend(inode.map_or(0, Nz::get).to_le_bytes());
                }
            }
        }
        send_frame(
            stream,
            &header(
                scope.pool,
                server_id(self.id),
                self.inc,
                round,
                REPLY,
                out.len(),
            ),
            &out,
        )
        .await?;
        Ok(round.get())
    }
}

impl Client {
    /// A successful callback is linearized before a local recall closes its
    /// writer. Only a verified miss becomes `None`; bad wire or quorum is an error.
    pub async fn observe_filesystem<T>(
        &self,
        id: u64,
        holder: &Holder,
        grant: Nz,
        root: [u8; 32],
        request: FilesystemObservation<'_>,
        publish: impl FnOnce(Option<(NamedFile, Vec<u8>)>) -> T,
    ) -> io::Result<T> {
        if matches!(request, FilesystemObservation::Directory | FilesystemObservation::RenameCheck { .. }) {
            return Err(bad());
        }
        self.holder_scope(holder)?;
        let pin = ReadPin(Some(
            holder.begin(grant, Access::Write).map_err(|_| denied())?,
        ));
        self.observe_filesystem_pinned(id, pin.0.as_ref().unwrap(), root, request, |result| {
            match result {
                FilesystemResult::Absent => Ok(publish(None)),
                FilesystemResult::File(file, data) => Ok(publish(Some((file, data)))),
                FilesystemResult::Directory(_) | FilesystemResult::RenameOperands(_) => Err(bad()),
            }
        })
        .await?
    }

    pub(super) async fn observe_filesystem_pinned<T>(
        &self,
        id: u64,
        pin: &tidefs_delegation_rpc::Use<'_>,
        root: [u8; 32],
        request: FilesystemObservation<'_>,
        publish: impl FnOnce(FilesystemResult) -> T,
    ) -> io::Result<T> {
        let (scope, leaf) = pin.principal();
        if !self.domain.filesystem
            || (scope.pool, scope.dataset, leaf)
                != (self.domain.pool, self.domain.dataset, &self.leaf)
        {
            return Err(denied());
        }
        pin.publish_writer_observation(|| ())
            .map_err(|_| denied())?;
        let grant = pin.serial();
        let i = index(id)?;
        let peer = &self.peers[i];
        let slot = &self.filesystem_idle[i];
        let _credit = self.credit()?;
        let mut b = scope.dataset.to_vec();
        for n in [id, peer.incarnation.get(), grant.get()] {
            b.extend(n.to_le_bytes());
        }
        b.extend(root);
        b.extend(self.domain.wire_root());
        request.encode(&mut b)?;
        let (result, stream) = timeout(LIMIT, async {
            let idle = slot.lock().ok().and_then(|mut slot| slot.take());
            if let Some(mut stream) = idle.filter(ObservationStream::reusable) {
                let round = self.next_round()?;
                match self
                    .filesystem_round(&mut stream, scope, id, round, request, &b)
                    .await
                {
                    Ok(result) => return Ok((result, stream)),
                    // A read-only observation can be retried on a fresh
                    // connection with a new round within the same deadline.
                    // Never do this for a malformed or mismatched reply.
                    Err(e) if interrupted(&e) => (),
                    Err(e) => return Err(e),
                }
                pin.publish_writer_observation(|| ())
                    .map_err(|_| denied())?;
            }
            let round = self.next_round()?;
            let started = tokio::time::Instant::now();
            let mut stream = ObservationStream {
                tls: self.connect(id, peer, &self.read_tls, ALPN).await?,
                started,
                last_send: started,
                used: 0,
            };
            let result = self
                .filesystem_round(&mut stream, scope, id, round, request, &b)
                .await?;
            Ok((result, stream))
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)??;
        let published = pin
            .publish_writer_observation(|| publish(result))
            .map_err(|_| denied())?;
        if stream.reusable() {
            if let Ok(mut idle) = slot.lock() {
                *idle = Some(stream);
            }
        }
        Ok(published)
    }

    async fn filesystem_round(
        &self,
        stream: &mut ObservationStream,
        scope: tidefs_delegation_rpc::Scope,
        id: u64,
        round: Nz,
        request: FilesystemObservation<'_>,
        b: &[u8],
    ) -> io::Result<FilesystemResult> {
        let peer = &self.peers[index(id)?];
        let h = header(
            scope.pool,
            scope.holder,
            scope.incarnation,
            round,
            CALL,
            b.len(),
        );
        stream.used += 1;
        // The voter starts its idle timer after replying. A delayed reply
        // can arrive after it closes, so publication cannot renew this window.
        stream.last_send = tokio::time::Instant::now();
        let s = &mut stream.tls;
        send_frame(s, &h, b).await?;
        let mut reply = [0; HEADER];
        s.read_exact(&mut reply).await?;
        let len = u32::from_le_bytes(reply[16..20].try_into().unwrap()) as usize;
        if !(RESULT..=RESULT + MAX_PAYLOAD).contains(&len)
            || reply
                != header(
                    scope.pool,
                    server_id(id),
                    peer.incarnation,
                    round,
                    REPLY,
                    len,
                )
        {
            return Err(bad());
        }
        let out = frame_body(s, len).await?;
        if out[..32] != digest(&h, b) {
            return Err(bad());
        }
        match out[32] {
            0 if !matches!(request, FilesystemObservation::Directory | FilesystemObservation::RenameCheck { .. })
                && len == RESULT
                && out[33..].iter().all(|&b| b == 0) =>
            {
                Ok(FilesystemResult::Absent)
            }
            2 if matches!(request, FilesystemObservation::Directory)
                && out[33..RESULT].iter().all(|&b| b == 0) =>
            {
                decode_directory(&out[RESULT..]).map(FilesystemResult::Directory)
            }
            3 => rename_operands(&out, request),
            1 => {
                let file = NamedFile {
                    inode: nz(&out, 33)?,
                    size: u32::from_le_bytes(out[41..45].try_into().unwrap()),
                    links: u32::from_le_bytes(out[45..49].try_into().unwrap()),
                };
                if !request.matches(file, len - RESULT) {
                    return Err(bad());
                }
                Ok(FilesystemResult::File(file, out[RESULT..].to_vec()))
            }
            _ => Err(bad()),
        }
    }
}

#[cfg(test)]
mod directory_wire_tests {
    use super::*;

    #[tokio::test]
    async fn two_observation_frames_do_not_use_eof() {
        let (mut client, mut server) = tokio::io::duplex(128);
        timeout(Duration::from_secs(1), async {
            tokio::join!(
                async {
                    for n in [1, 2] {
                        send_frame(&mut client, &[n; HEADER], &[n, n])
                            .await
                            .unwrap();
                        assert_eq!(frame_body(&mut client, 1).await.unwrap(), [n]);
                    }
                },
                async {
                    for n in [1, 2] {
                        assert_eq!(frame_body(&mut server, HEADER).await.unwrap(), [n; HEADER]);
                        assert_eq!(frame_body(&mut server, 2).await.unwrap(), [n, n]);
                        server.write_all(&[n]).await.unwrap();
                    }
                },
            );
        })
        .await
        .expect("an observation frame must not require a TCP half-close");
    }

    #[test]
    fn two_rename_names_keep_exact_byte_boundaries() {
        let from = [0xff; MAX_NAME_BYTES];
        let to = [b't'; MAX_NAME_BYTES];
        let request = FilesystemObservation::RenameCheck { from: &from, to: &to };
        let mut wire = Vec::new();
        request.encode(&mut wire).unwrap();
        assert_eq!(wire.len(), 1 + MAX_OPERAND_BYTES);
        assert!(matches!(FilesystemObservation::decode(wire[0], &wire[1..]),
            Ok(FilesystemObservation::RenameCheck { from: a, to: b }) if a == from && b == to));
        assert!(FilesystemObservation::decode(4, &[4, b'a', b'b']).is_err());
        assert!(FilesystemObservation::decode(4, &[1, b'/', b'b']).is_err());
        assert!(FilesystemObservation::decode(4, &[1, b'a']).is_err());
        wire.push(b'x');
        assert!(FilesystemObservation::decode(wire[0], &wire[1..]).is_err());
    }

    #[test]
    fn compact_rename_reply_requires_the_right_request_and_size() {
        let request = FilesystemObservation::RenameCheck { from: b"a", to: b"b" };
        let inode = Nz::new(2).unwrap();
        let mut out = [0; RESULT];
        out[32] = 3;
        out[33..41].copy_from_slice(&inode.get().to_le_bytes());
        assert!(matches!(rename_operands(&out, request),
            Ok(FilesystemResult::RenameOperands([Some(source), None])) if source == inode));
        assert!(rename_operands(&out[..RESULT - 1], request).is_err());
        assert!(rename_operands(&out, FilesystemObservation::Directory).is_err());
        assert!(rename_operands(&out, FilesystemObservation::RenameCheck { from: b"a", to: b"a" }).is_err());
        out[41] = 1;
        assert!(rename_operands(&out, request).is_err());
    }

    #[test]
    fn ordered_raw_names_share_an_inode_but_cannot_duplicate_rows() {
        let inode = Nz::new(2).unwrap();
        let list = vec![(b"one".to_vec(), inode), (vec![0xff], inode)];
        let mut bytes = vec![0; RESULT];
        directory_bytes(list.clone(), &mut bytes).unwrap();
        let wire = &bytes[RESULT..];
        assert_eq!(decode_directory(wire).unwrap(), list);
        assert!(decode_directory(&wire[..wire.len() - 1]).is_err());
        let mut dup = wire[..12].to_vec();
        dup.extend(&wire[..12]);
        assert!(decode_directory(&dup).is_err());
        let mut root = wire.to_vec();
        root[1..9].copy_from_slice(&1u64.to_le_bytes());
        assert!(decode_directory(&root).is_err());
        assert!(decode_directory(&[]).unwrap().is_empty());
    }
}
