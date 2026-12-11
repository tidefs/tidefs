// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{
    wire::{bad, header, n, nz, server_id, HEADER},
    *,
};
use tidefs_canonical_frame::{leaf_wire::Tree, namespace_wire::valid_name, MAX_PAYLOAD};
use tidefs_delegation_rpc::{Access, Holder};
use tidefs_local_member::{DirectoryEntries, NamedFile};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub(super) const ALPN: &[u8] = b"tidefs-filesystem-observe/2";
const CALL: u16 = 0x031a;
const REPLY: u16 = 0x031b;
const PREFIX: usize = 105;
const RESULT: usize = 49;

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
const REUSE_IDLE: Duration = Duration::from_millis(100);
const CONTINUATION_IDLE: Duration = Duration::from_millis(125);
const REUSE_AGE: Duration = Duration::from_secs(2);
pub(super) type IdleSlot = std::sync::Mutex<Option<ObservationStream>>;
pub(super) struct ObservationStream {
    tls: tokio_rustls::client::TlsStream<TcpStream>,
    started: tokio::time::Instant,
    returned: tokio::time::Instant,
    used: u8,
}

impl ObservationStream {
    fn reusable(&self) -> bool {
        self.used < OBSERVATIONS_PER_STREAM
            && self.started.elapsed() < REUSE_AGE
            && self.returned.elapsed() < REUSE_IDLE
    }
}

#[derive(Clone, Copy)]
pub enum FilesystemObservation<'a> {
    Barrier,
    Directory,
    Lookup(&'a [u8]),
    Inode { inode: Nz, offset: u64, size: u32 },
}

pub enum FilesystemResult<D = DirectoryCapture> {
    Absent,
    File(NamedFile, Vec<u8>),
    Directory(D),
}

/// Ordered names and inode numbers from one checked directory observation.
/// Holding or sharing these bytes does not authorize another reply.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectoryCapture(Arc<[u8]>);

impl DirectoryCapture {
    pub const MAX_ENTRIES: usize = Tree::Names.limit();

    pub fn entries(&self) -> impl Iterator<Item = (&[u8], Nz)> {
        let mut bytes = self.0.as_ref();
        std::iter::from_fn(move || {
            if bytes.is_empty() {
                return None;
            }
            let (row, rest) = directory_row(bytes).expect("validated capture");
            bytes = rest;
            Some(row)
        })
    }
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

type DirectoryRow<'a> = (&'a [u8], Nz);

fn directory_row(data: &[u8]) -> io::Result<(DirectoryRow<'_>, &[u8])> {
    let len = 9 + usize::from(*data.first().ok_or_else(bad)?);
    let (row, rest) = data.split_at_checked(len).ok_or_else(bad)?;
    Ok(((&row[9..], nz(row, 1)?), rest))
}

fn decode_directory(bytes: &[u8]) -> io::Result<DirectoryCapture> {
    if bytes.len() > MAX_PAYLOAD {
        return Err(bad());
    }
    let mut data = bytes;
    let mut previous = None;
    let mut count = 0;
    while !data.is_empty() {
        let ((name, inode), rest) = directory_row(data)?;
        count += 1;
        if valid_name(name).is_err()
            || inode == Nz::MIN
            || previous.is_some_and(|old| old >= name)
            || count > DirectoryCapture::MAX_ENTRIES
        {
            return Err(bad());
        }
        previous = Some(name);
        data = rest;
    }
    Ok(DirectoryCapture(Arc::from(bytes)))
}

impl<'a> FilesystemObservation<'a> {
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
            _ => Err(bad()),
        }
    }
    fn encode(self, prefix: &mut Vec<u8>) -> io::Result<()> {
        match self {
            Self::Barrier => prefix.push(0),
            Self::Directory => prefix.push(3),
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
            Self::Barrier | Self::Directory => false,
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
            || !(PREFIX..=PREFIX + 255).contains(&len)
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
        let selected: FilesystemResult<DirectoryEntries> = v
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
            .await?;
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
        if matches!(request, FilesystemObservation::Directory) {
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
                FilesystemResult::Directory(_) => Err(bad()),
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
        let (result, mut stream) = timeout(LIMIT, async {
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
                tls: Self::connect(peer, &self.read_tls, ALPN).await?,
                started,
                returned: started,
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
        stream.returned = tokio::time::Instant::now();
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
            0 if !matches!(request, FilesystemObservation::Directory)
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
    fn ordered_raw_names_share_an_inode_but_cannot_duplicate_rows() {
        let inode = Nz::new(2).unwrap();
        let list = vec![(b"one".to_vec(), inode), (vec![0xff], inode)];
        let mut bytes = vec![0; RESULT];
        directory_bytes(list.clone(), &mut bytes).unwrap();
        let wire = &bytes[RESULT..];
        assert!(decode_directory(wire)
            .unwrap()
            .entries()
            .eq(list.iter().map(|(name, ino)| (name.as_slice(), *ino))));
        assert!(decode_directory(&wire[..wire.len() - 1]).is_err());
        let mut dup = wire[..12].to_vec();
        dup.extend(&wire[..12]);
        assert!(decode_directory(&dup).is_err());
        let mut root = wire.to_vec();
        root[1..9].copy_from_slice(&1u64.to_le_bytes());
        assert!(decode_directory(&root).is_err());
        assert!(decode_directory(&[]).unwrap().entries().next().is_none());
    }

    #[test]
    fn packed_directory_keeps_one_exact_slice_until_last_handle() {
        let rows: DirectoryEntries = (0..DirectoryCapture::MAX_ENTRIES)
            .map(|i| (vec![b'a' + i as u8; 255], Nz::new(i as u64 + 2).unwrap()))
            .collect();
        let mut encoded = vec![0; RESULT];
        directory_bytes(rows.clone(), &mut encoded).unwrap();
        let wire = &encoded[RESULT..];
        let captured = decode_directory(wire).unwrap();
        assert_eq!(&*captured.0, wire);
        assert_eq!(captured.0.len(), 264 * DirectoryCapture::MAX_ENTRIES);
        let previous_heap = rows.capacity() * std::mem::size_of::<(Vec<u8>, Nz)>()
            + rows.iter().map(|(name, _)| name.capacity()).sum::<usize>()
            + std::mem::size_of::<DirectoryEntries>();
        eprintln!("max-length capture backing: {previous_heap} -> {} bytes before Arc header", captured.0.len());
        assert!(captured.0.len() < previous_heap);
        let handles = vec![captured.clone(); 64];
        assert!(handles.iter().all(|other| Arc::ptr_eq(&captured.0, &other.0)));
        let weak = Arc::downgrade(&captured.0);
        drop(captured);
        assert!(weak.upgrade().is_some());
        drop(handles);
        assert!(weak.upgrade().is_none());
        let mut changed = wire.to_vec();
        changed[1..9].copy_from_slice(&99u64.to_le_bytes());
        assert_ne!(decode_directory(wire).unwrap(), decode_directory(&changed).unwrap());
        let mut too_many = vec![0; RESULT];
        directory_bytes((0..=DirectoryCapture::MAX_ENTRIES)
            .map(|i| (vec![b'a' + i as u8], Nz::new(2).unwrap())).collect(), &mut too_many).unwrap();
        assert!(decode_directory(&too_many[RESULT..]).is_err());
    }

}
