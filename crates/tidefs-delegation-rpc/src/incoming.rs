// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Complete, authenticated return for routing on a shared service listener.
//! The caller owns the server-side TLS verifier and deadline. Peer identity
//! and stream termination are obtained from that connection, not its payload.
use super::*;
use tokio::{io::AsyncReadExt, net::TcpStream as AsyncTcp};
use tokio_rustls::server::TlsStream;
pub struct IncomingReturn(PendingRecall);
impl IncomingReturn {
    pub async fn receive(s: &mut TlsStream<AsyncTcp>) -> io::Result<Self> {
        let conn = s.get_ref().1;
        if conn.alpn_protocol() != Some(ALPN)
            || conn.protocol_version() != Some(rustls::ProtocolVersion::TLSv1_3)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let leaf = conn
            .peer_certificates()
            .and_then(|c| c.first())
            .ok_or(io::ErrorKind::PermissionDenied)?
            .clone();
        let mut b = [0; RECORD_BYTES];
        s.read_exact(&mut b).await?;
        if s.read(&mut [0]).await? != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let nz = |i: usize| {
            NonZeroU64::new(u64::from_le_bytes(b[i..i + 8].try_into().unwrap()))
                .ok_or(io::ErrorKind::InvalidData)
        };
        let r = Recall {
            scope: Scope {
                pool: b[20..36].try_into().unwrap(),
                dataset: b[84..100].try_into().unwrap(),
                holder: b[36..52].try_into().unwrap(),
                incarnation: nz(52)?,
            },
            grant: nz(100)?,
            term: nz(68)?,
            config: nz(76)?,
            correlation: nz(60)?,
        };
        if b != r.return_record() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self(PendingRecall {
            recall: r,
            holder_leaf: leaf,
        }))
    }
    pub fn binding(&self) -> &PendingRecall {
        &self.0
    }
    /// This check does not change the row. Apply repeats the full comparison.
    pub fn qualify<'a>(&self, p: &'a PendingRecall) -> Option<QualifiedReturn<'a>> {
        (&self.0 == p).then_some(QualifiedReturn(p))
    }
}
