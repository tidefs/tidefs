// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{
    wire::{bad, body, header, n, nz, send, HEADER},
    *,
};
use crate::filesystem_apply::RenameRequest;
use tidefs_canonical_frame::namespace_wire::valid_name;
use tidefs_delegation_rpc::{authority::WriteOutcome, Access, Holder};
use tokio::io::AsyncReadExt;

pub(super) const ALPN: &[u8] = b"tidefs-filesystem-rename/1";
const CALL: u16 = 0x0319;
const PREFIX: usize = 116;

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
        if !(PREFIX + 2..=PREFIX + 510).contains(&len)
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
            || b[80..112] != self.domain.wire_root()
        {
            return Err(bad());
        }
        let a = usize::from(u16::from_le_bytes(b[112..114].try_into().unwrap()));
        let z = usize::from(u16::from_le_bytes(b[114..116].try_into().unwrap()));
        if len != PREFIX + a + z {
            return Err(bad());
        }
        let (from, to) = b[PREFIX..].split_at(a);
        let outcome = v
            .rename(RenameRequest {
                scope,
                leaf: leaf.as_ref(),
                grant: nz(&b, 32)?,
                operation: nz(&b, 40)?,
                before: b[48..80].try_into().unwrap(),
                from,
                to,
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
        let (scope, leaf) = holder.principal();
        if !self.domain.filesystem
            || (scope.pool, scope.dataset) != (self.domain.pool, self.domain.dataset)
            || leaf != &self.leaf
            || valid_name(from).is_err()
            || valid_name(to).is_err()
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
        b.extend((from.len() as u16).to_le_bytes());
        b.extend((to.len() as u16).to_le_bytes());
        b.extend(from);
        b.extend(to);
        let h = header(
            scope.pool,
            scope.holder,
            scope.incarnation,
            round,
            CALL,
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
                1,
            )
            .await?
            .outcome())
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
}
