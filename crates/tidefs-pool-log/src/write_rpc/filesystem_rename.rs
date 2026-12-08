// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{
    wire::{bad, body, header, n, nz, send, HEADER},
    *,
};
use crate::filesystem_apply::{Edit, EditRequest};
use tidefs_delegation_rpc::{authority::WriteOutcome, Access, Holder};
use tokio::io::AsyncReadExt;

pub(super) const ALPN: &[u8] = b"tidefs-filesystem-rename/1";
const CALL: u16 = 0x0319;
const PREFIX: usize = 112;
const SIZE_CALL: u16 = 0x031d;
const WRITE_CALL: u16 = 0x031c;
const WRITE_TAIL: usize = 16;
const RENAME_TAIL: usize = 4;

fn decode(call: u16, tail: &[u8]) -> io::Result<Edit<'_>> {
    let edit = match call {
        CALL if tail.len() >= RENAME_TAIL => {
            let a = usize::from(u16::from_le_bytes(tail[..2].try_into().unwrap()));
            let b = usize::from(u16::from_le_bytes(tail[2..4].try_into().unwrap()));
            if tail.len() != RENAME_TAIL + a + b {
                return Err(bad());
            }
            let (from, to) = tail[RENAME_TAIL..].split_at(a);
            Edit::Rename(from, to)
        }
        SIZE_CALL if tail.len() == WRITE_TAIL => Edit::Resize {
            inode: nz(tail, 0)?,
            size: n(tail, 8),
        },
        WRITE_CALL if tail.len() > WRITE_TAIL => Edit::Overwrite {
            inode: nz(tail, 0)?,
            offset: n(tail, 8),
            bytes: &tail[WRITE_TAIL..],
        },
        _ => return Err(bad()),
    };
    if edit.valid() {
        Ok(edit)
    } else {
        Err(bad())
    }
}

fn digest(h: &[u8; HEADER], b: &[u8]) -> [u8; 32] {
    let mut hash =
        blake3::Hasher::new_derive_key("TideFS authenticated filesystem rename response");
    hash.update(h);
    hash.update(b);
    *hash.finalize().as_bytes()
}

impl Server {
    pub(super) async fn rename(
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
        let call = match u16::from_le_bytes(h[8..10].try_into().unwrap()) {
            CALL if (PREFIX + RENAME_TAIL + 2..=PREFIX + RENAME_TAIL + 510).contains(&len) => CALL,
            SIZE_CALL if len == PREFIX + WRITE_TAIL => SIZE_CALL,
            WRITE_CALL
                if (PREFIX + WRITE_TAIL + 1
                    ..=PREFIX + WRITE_TAIL + tidefs_canonical_frame::MAX_PAYLOAD)
                    .contains(&len) =>
            {
                WRITE_CALL
            }
            _ => return Err(bad()),
        };
        if h != header(
            scope.pool,
            scope.holder,
            scope.incarnation,
            round,
            call,
            len,
        ) {
            return Err(bad());
        }
        let b = body(stream, len).await?;
        if b[..16] != scope.dataset
            || n(&b, 16) != self.id
            || nz(&b, 24)? != self.inc
            || b[80..112] != self.domain.wire_root()
        {
            return Err(bad());
        }
        let edit = decode(call, &b[PREFIX..])?;
        let outcome = v
            .edit_filesystem(EditRequest {
                scope,
                leaf: leaf.as_ref(),
                grant: nz(&b, 32)?,
                operation: nz(&b, 40)?,
                before: b[48..80].try_into().unwrap(),
                edit,
            })
            .await?;
        wire::send_reply(
            stream,
            &self.domain,
            self.id,
            self.inc,
            round,
            &WriteReply {
                digest: digest(&h, &b),
                outcome,
            },
        )
        .await
    }
}

impl Client {
    /// A transport error leaves the operation unknown. Keep the same holder
    /// use and retry with the exact grant, operation, predecessor and names.
    pub async fn rename_filesystem(
        &self,
        id: u64,
        holder: &Holder,
        grant: Nz,
        operation: Nz,
        before: [u8; 32],
        from: &[u8],
        to: &[u8],
    ) -> io::Result<WriteOutcome> {
        self.send_filesystem_edit(id, holder, grant, operation, before, Edit::Rename(from, to))
            .await
    }

    pub(super) async fn send_filesystem_edit(
        &self,
        id: u64,
        holder: &Holder,
        grant: Nz,
        operation: Nz,
        before: [u8; 32],
        edit: Edit<'_>,
    ) -> io::Result<WriteOutcome> {
        let (scope, leaf) = holder.principal();
        if !self.domain.filesystem
            || (scope.pool, scope.dataset) != (self.domain.pool, self.domain.dataset)
            || leaf != &self.leaf
            || !edit.valid()
        {
            return Err(denied());
        }
        let peer = &self.peers[index(id)?];
        let (_credit, round) = self.admission()?;
        let mut b = scope.dataset.to_vec();
        for n in [id, peer.incarnation.get(), grant.get(), operation.get()] {
            b.extend(n.to_le_bytes());
        }
        b.extend(before);
        b.extend(self.domain.wire_root());
        let (call, count) = match edit {
            Edit::Rename(from, to) => {
                b.extend((from.len() as u16).to_le_bytes());
                b.extend((to.len() as u16).to_le_bytes());
                b.extend(from);
                b.extend(to);
                (CALL, 1)
            }
            Edit::Resize { inode, size } => {
                b.extend(inode.get().to_le_bytes());
                b.extend(size.to_le_bytes());
                (SIZE_CALL, 1)
            }
            Edit::Overwrite {
                inode,
                offset,
                bytes,
            } => {
                b.extend(inode.get().to_le_bytes());
                b.extend(offset.to_le_bytes());
                b.extend(bytes);
                (WRITE_CALL, bytes.len())
            }
        };
        let h = header(
            scope.pool,
            scope.holder,
            scope.incarnation,
            round,
            call,
            b.len(),
        );
        timeout(LIMIT, async {
            let mut s = Self::connect(peer, &self.tls, ALPN).await?;
            send(&mut s, &h, &b).await?;
            Ok(wire::recv_reply(
                &mut s,
                &self.domain,
                id,
                peer.incarnation,
                round,
                digest(&h, &b),
                count,
            )
            .await?
            .outcome())
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
}
