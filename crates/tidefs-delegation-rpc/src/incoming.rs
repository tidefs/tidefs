// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Complete, authenticated return for routing on a shared service listener.
//! The caller owns the server-side TLS verifier and deadline. Peer identity
//! and stream termination are obtained from that connection, not its payload.
use super::*;
use tokio::{io::AsyncReadExt, net::TcpStream as AsyncTcp};
use tokio_rustls::server::TlsStream;
pub struct IncomingReturn {
    binding: PendingRecall,
    direct: bool,
}
impl IncomingReturn {
    pub async fn receive(s: &mut TlsStream<AsyncTcp>) -> io::Result<Self> {
        let conn = s.get_ref().1;
        if conn.alpn_protocol() != Some(ALPN)
            || conn.protocol_version() != Some(rustls::ProtocolVersion::TLSv1_3)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let chain = conn
            .peer_certificates()
            .ok_or(io::ErrorKind::PermissionDenied)?;
        let leaf = chain
            .first()
            .ok_or(io::ErrorKind::PermissionDenied)?
            .clone();
        let direct = chain.len() == 1;
        let mut b = [0; RECORD_BYTES];
        s.read_exact(&mut b).await?;
        if s.read(&mut [0]).await? != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let r = Recall::from_record(&b)?;
        Ok(Self {
            binding: PendingRecall {
                recall: r,
                holder_leaf: leaf,
            },
            direct,
        })
    }
    pub fn binding(&self) -> &PendingRecall {
        &self.binding
    }
    /// Use the original enrolled leaf for lookup, never the reissued DER.
    /// Only call from ingress that permits recovery for this enrolled scope.
    pub fn bind_reissued_client(&mut self, enrolled: &authority::EnrolledHolder) {
        if self.direct
            && self.binding.recall.scope == enrolled.scope
            && self.binding.holder_leaf != enrolled.leaf
            && matches_client_reissue(&enrolled.leaf, &self.binding.holder_leaf)
        {
            self.binding.holder_leaf = enrolled.leaf.clone();
        }
    }
    /// This check does not change the row. Apply repeats the full comparison.
    pub fn qualify<'a>(&self, p: &'a PendingRecall) -> Option<QualifiedReturn<'a>> {
        (&self.binding == p).then_some(QualifiedReturn(p))
    }
}
