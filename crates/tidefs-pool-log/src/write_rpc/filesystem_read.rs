// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{
    wire::{bad, body, header, n, nz, send, server_id, HEADER},
    *,
};
use tidefs_canonical_frame::{namespace_wire::valid_name, MAX_PAYLOAD};
use tidefs_delegation_rpc::{Access, Holder};
use tidefs_local_member::NamedFile;
use tokio::io::AsyncReadExt;

pub(super) const ALPN: &[u8] = b"tidefs-filesystem-observe/1";
const CALL: u16 = 0x031a;
const REPLY: u16 = 0x031b;
const PREFIX: usize = 105;
const RESULT: usize = 49;

#[derive(Clone, Copy)]
pub enum FilesystemObservation<'a> {
    Barrier,
    Lookup(&'a [u8]),
    Inode { inode: Nz, offset: u64, size: u32 },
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
            _ => Err(bad()),
        }
    }
    fn encode(self, prefix: &mut Vec<u8>) -> io::Result<()> {
        match self {
            Self::Barrier => prefix.push(0),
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
            Self::Barrier => false,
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
        let scope = enrolled.holder.scope;
        let mut h = [0; HEADER];
        stream.read_exact(&mut h).await?;
        let round = nz(&h, 60)?;
        let len = u32::from_le_bytes(h[16..20].try_into().unwrap()) as usize;
        if !(PREFIX..=PREFIX + 255).contains(&len)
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
        let b = body(stream, len).await?;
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
                    FilesystemObservation::Barrier => member.verify_selected().map(|()| None),
                    FilesystemObservation::Lookup(name) => {
                        member.lookup(name).map(|p| p.map(|a| (a, Vec::new())))
                    }
                    FilesystemObservation::Inode {
                        inode,
                        offset,
                        size,
                    } => member.read_inode(inode, offset, size),
                },
            )
            .await?;
        let mut out = digest(&h, &b).to_vec();
        if let Some((file, data)) = selected {
            out.push(1);
            out.extend(file.inode.get().to_le_bytes());
            out.extend(file.size.to_le_bytes());
            out.extend(file.links.to_le_bytes());
            out.extend(data);
        } else {
            out.resize(RESULT, 0);
        }
        send(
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
        .await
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
        self.holder_scope(holder)?;
        let pin = ReadPin(Some(
            holder.begin(grant, Access::Write).map_err(|_| denied())?,
        ));
        self.observe_filesystem_pinned(id, pin.0.as_ref().unwrap(), root, request, publish)
            .await
    }

    pub(super) async fn observe_filesystem_pinned<T>(
        &self,
        id: u64,
        pin: &tidefs_delegation_rpc::Use<'_>,
        root: [u8; 32],
        request: FilesystemObservation<'_>,
        publish: impl FnOnce(Option<(NamedFile, Vec<u8>)>) -> T,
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
        let peer = &self.peers[index(id)?];
        let (_credit, round) = self.admission()?;
        let mut b = scope.dataset.to_vec();
        for n in [id, peer.incarnation.get(), grant.get()] {
            b.extend(n.to_le_bytes());
        }
        b.extend(root);
        b.extend(self.domain.wire_root());
        request.encode(&mut b)?;
        let h = header(
            scope.pool,
            scope.holder,
            scope.incarnation,
            round,
            CALL,
            b.len(),
        );
        let observed = timeout(LIMIT, async {
            let mut s = Self::connect(peer, &self.read_tls, ALPN).await?;
            send(&mut s, &h, &b).await?;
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
            let out = body(&mut s, len).await?;
            if out[..32] != digest(&h, &b) {
                return Err(bad());
            }
            match out[32] {
                0 if len == RESULT && out[33..].iter().all(|&b| b == 0) => Ok(None),
                1 => {
                    let file = NamedFile {
                        inode: nz(&out, 33)?,
                        size: u32::from_le_bytes(out[41..45].try_into().unwrap()),
                        links: u32::from_le_bytes(out[45..49].try_into().unwrap()),
                    };
                    if !request.matches(file, len - RESULT) {
                        return Err(bad());
                    }
                    Ok(Some((file, out[RESULT..].to_vec())))
                }
                _ => Err(bad()),
            }
        })
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))
        .and_then(|v| v);
        observed.and_then(|v| {
            pin.publish_writer_observation(|| publish(v))
                .map_err(|_| denied())
        })
    }
}
