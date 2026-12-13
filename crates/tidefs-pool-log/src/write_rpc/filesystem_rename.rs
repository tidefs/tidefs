// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{
    wire::{bad, header, n, nz, send_frame, HEADER},
    *,
};
use crate::filesystem_apply::{Edit, EditRequest};
use tidefs_delegation_rpc::{
    authority::{WriteOutcome, WriteStatus},
    Access, Holder, Scope,
};
use tokio::io::AsyncReadExt;

pub(super) const ALPN: &[u8] = b"tidefs-filesystem-edit/1";
const CALL: u16 = 0x0319;
const PREFIX: usize = 112;
const SIZE_CALL: u16 = 0x031d;
const WRITE_CALL: u16 = 0x031c;
const WRITE_TAIL: usize = 16;
const RENAME_TAIL: usize = 4;
// Authenticated but idle edit streams share the existing ingress limit and
// the outer three-second lifetime. No grant or result is cached on them.
const EDITS_PER_STREAM: u8 = 32;
const REUSE_SINCE_SEND: Duration = Duration::from_millis(100);
const SERVER_IDLE: Duration = Duration::from_millis(125);
const REUSE_AGE: Duration = Duration::from_secs(2);
pub(super) type IdleSlot = std::sync::Mutex<Option<EditStream>>;
pub(super) struct EditStream {
    tls: tokio_rustls::client::TlsStream<TcpStream>,
    started: tokio::time::Instant,
    last_send: tokio::time::Instant,
    used: u8,
}
impl EditStream {
    fn reusable(&self) -> bool {
        self.used < EDITS_PER_STREAM
            && self.started.elapsed() < REUSE_AGE
            && self.last_send.elapsed() < REUSE_SINCE_SEND
    }
}
fn settled(status: WriteStatus) -> bool {
    matches!(status, WriteStatus::Written | WriteStatus::NoSpace)
}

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
    pub(super) async fn filesystem_edits(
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
        for _ in 0..EDITS_PER_STREAM {
            let (round, status) = self
                .filesystem_edit_round(stream, enrolled.holder.scope, leaf, v, previous)
                .await?;
            if !settled(status) {
                break;
            }
            previous = round.get();
        }
        Ok(())
    }

    async fn filesystem_edit_round(
        &self,
        stream: &mut tokio_rustls::server::TlsStream<TcpStream>,
        scope: Scope,
        leaf: &CertificateDer<'static>,
        v: &Voter,
        previous: u64,
    ) -> io::Result<(Nz, WriteStatus)> {
        let mut h = [0; HEADER];
        if previous != 0 {
            timeout(SERVER_IDLE, stream.read_exact(&mut h[..1]))
                .await
                .map_err(|_| io::ErrorKind::TimedOut)??;
            stream.read_exact(&mut h[1..]).await?;
        } else {
            stream.read_exact(&mut h).await?;
        }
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
        if round.get() <= previous
            || h != header(
                scope.pool,
                scope.holder,
                scope.incarnation,
                round,
                call,
                len,
            )
        {
            return Err(bad());
        }
        let mut b = vec![0; len];
        stream.read_exact(&mut b).await?;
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
        wire::send_framed_reply(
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
        .await?;
        Ok((round, outcome.status))
    }
}

pub(super) struct EditFailure {
    pub error: io::Error,
    pub phase: &'static str,
}

impl From<io::Error> for EditFailure {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            phase: "prepare",
        }
    }
}

impl<'a> EditRequest<'a> {
    pub(super) fn from_holder(
        holder: &'a Holder,
        grant: Nz,
        operation: Nz,
        before: [u8; 32],
        edit: Edit<'a>,
    ) -> Self {
        let (scope, leaf) = holder.principal();
        Self {
            scope,
            leaf: leaf.as_ref(),
            grant,
            operation,
            before,
            edit,
        }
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
        let request =
            EditRequest::from_holder(holder, grant, operation, before, Edit::Rename(from, to));
        self.send_filesystem_edit(id, &request, || {})
            .await
            .map_err(|failure| failure.error)
    }

    pub(super) async fn send_filesystem_edit(
        &self,
        id: u64,
        request: &EditRequest<'_>,
        before_send: impl FnOnce(),
    ) -> Result<WriteOutcome, EditFailure> {
        let EditRequest {
            scope,
            leaf,
            grant,
            operation,
            before,
            edit,
        } = *request;
        if !self.domain.filesystem
            || (scope.pool, scope.dataset) != (self.domain.pool, self.domain.dataset)
            || leaf != self.leaf.as_ref()
            || !edit.valid()
        {
            return Err(denied().into());
        }
        let peer = &self.peers[index(id)?];
        let slot = &self.filesystem_edit_idle[index(id)?];
        let _credit = self.credit()?;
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
        // Keep the phase outside the future so a timeout identifies the
        // interrupted operation without wrapping or replacing its error.
        let mut phase = "connect";
        let (reply, stream) = timeout(LIMIT, async {
            let idle = slot.lock().ok().and_then(|mut slot| slot.take());
            let mut stream = if let Some(stream) = idle.filter(EditStream::reusable) {
                stream
            } else {
                let started = tokio::time::Instant::now();
                EditStream {
                    tls: self.connect(id, peer, &self.tls, ALPN).await?,
                    started,
                    last_send: started,
                    used: 0,
                }
            };
            // Allocate after taking exclusive custody of this connection.
            phase = "prepare";
            let round = self.next_round()?;
            let h = header(
                scope.pool,
                scope.holder,
                scope.incarnation,
                round,
                call,
                b.len(),
            );
            stream.used += 1;
            phase = if stream.used == 1 {
                "send on new stream"
            } else {
                "send on reused stream"
            };
            // The voter starts its idle timer after sending the reply.
            // A delayed reply may arrive after that timer has expired.
            before_send();
            stream.last_send = tokio::time::Instant::now();
            send_frame(&mut stream.tls, &h, &b).await?;
            phase = if stream.used == 1 {
                "reply on new stream"
            } else {
                "reply on reused stream"
            };
            // Falling out of this future drops the stream. Never re-send an
            // unknown edit here: the queue owns the exact pending operands.
            let reply = wire::recv_framed_reply(
                &mut stream.tls,
                &self.domain,
                id,
                peer.incarnation,
                round,
                digest(&h, &b),
                count,
            )
            .await?
            .outcome();
            Ok::<_, io::Error>((reply, stream))
        })
        .await
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
        .map_err(|error| EditFailure { error, phase })?;
        let exact_decision = match reply.status {
            WriteStatus::Written => reply.root != [0; 32] && (call != CALL || reply.root != before),
            WriteStatus::NoSpace => reply.root == before,
            _ => false,
        };
        if exact_decision && stream.reusable() {
            if let Ok(mut idle) = slot.lock() {
                *idle = Some(stream);
            }
        }
        Ok(reply)
    }
}
