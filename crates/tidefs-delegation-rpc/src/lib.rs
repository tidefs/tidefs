// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![forbid(unsafe_code)]
//! Holder, read cache, return RPC and reservation apply for a delegated dataset.
//! TLS ingress can qualify a release proposal. Only the trusted pool-log apply
//! path changes the reservation table; this crate does not determine commitment.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, RootCertStore, ServerConfig, ServerConnection, StreamOwned};

pub mod authority;
pub mod envelope;
mod incoming;
pub use incoming::IncomingReturn;
mod cache;
pub mod control;
mod client_reissue;
pub use client_reissue::matches_client_reissue;
pub use cache::{CacheReadError, PreparedRead, VolumeCache};
/// Logical block size for clustered volumes, independent of wire frame payload size.
pub const VOLUME_BLOCK_BYTES: usize = 4096;
mod frame_use;
pub use frame_use::FrameUse;
mod holder;
pub use holder::{
    Access, BoundView, GateError, GrantOffer, GrantWatch, Holder, ReturnPermit, Scope, Use,
};

#[cfg(target_os = "linux")]
pub use holder::{FuseWriterArm, StoppedFuseWaiter, StoppedFuseWriter, StoppedUblkWriter, UblkRecovery, UblkWriterArm};

pub const ALPN: &[u8] = b"tidefs-return/1";
pub const RECORD_BYTES: usize = 108;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Recall {
    pub scope: Scope,
    pub correlation: NonZeroU64,
    pub term: NonZeroU64,
    pub config: NonZeroU64,
    pub grant: NonZeroU64,
}

impl Recall {
    fn from_record(b: &[u8; RECORD_BYTES]) -> io::Result<Self> {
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
        if b != &r.return_record() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(r)
    }

    /// Canonical little-endian response, not evidence that it is safe to send.
    pub fn return_record(&self) -> [u8; RECORD_BYTES] {
        include!("return_record.inc")
    }
}

/// The exact leaf certificate enrolled for this holder incarnation. A CA,
/// hostname, IP address or node ID is not a cache-domain credential.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingRecall {
    pub recall: Recall,
    pub holder_leaf: CertificateDer<'static>,
}

/// Only a verified ingress can construct this. Check against the *current*
/// pending recall again when proposing/applying a removal after asynchronous IO.
#[derive(Debug)]
pub struct QualifiedReturn<'a>(&'a PendingRecall);

impl QualifiedReturn<'_> {
    pub fn matches(&self, current: &PendingRecall) -> bool {
        self.0 == current
    }
}

pub struct ReturnReceiver(Arc<ServerConfig>);

impl ReturnReceiver {
    pub fn new(
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        Ok(Self(tls_server(roots, chain, key, ALPN)?))
    }

    /// One record per connection. Require the authenticated TLS end of stream:
    /// neither a short record, an extra byte nor a bare TCP FIN is a return.
    pub fn receive<'a>(
        &self,
        socket: TcpStream,
        pending: &'a PendingRecall,
        deadline: Instant,
    ) -> io::Result<QualifiedReturn<'a>> {
        let mut socket = Until { socket, deadline };
        let mut tls = ServerConnection::new(self.0.clone()).map_err(io::Error::other)?;
        while tls.is_handshaking() {
            tls.complete_io(&mut socket)?;
        }
        if tls.alpn_protocol() != Some(ALPN)
            || tls.peer_certificates().and_then(|c| c.first()) != Some(&pending.holder_leaf)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "wrong return protocol or holder certificate",
            ));
        }
        let mut stream = StreamOwned::new(tls, socket);
        let mut wire = [0; RECORD_BYTES];
        stream.read_exact(&mut wire)?;
        if wire != pending.recall.return_record() || stream.read(&mut [0])? != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not the expected delegation return",
            ));
        }
        Ok(QualifiedReturn(pending))
    }
}

fn tls_server(
    roots: RootCertStore,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    alpn: &[u8],
) -> io::Result<Arc<ServerConfig>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verify = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(io::Error::other)?;
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io::Error::other)?
        .with_client_cert_verifier(verify)
        .with_single_cert(chain, key)
        .map_err(io::Error::other)?;
    config.alpn_protocols = vec![alpn.to_vec()];
    config.send_tls13_tickets = 0;
    Ok(Arc::new(config))
}
fn tls_client(
    roots: RootCertStore,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    alpn: &[u8],
) -> io::Result<Arc<ClientConfig>> {
    let mut tls =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(io::Error::other)?
            .with_root_certificates(roots)
            .with_client_auth_cert(chain, key)
            .map_err(io::Error::other)?;
    tls.resumption = rustls::client::Resumption::disabled();
    tls.alpn_protocols = vec![alpn.to_vec()];
    Ok(Arc::new(tls))
}

// A fresh idle timeout on every TLS record would let a trickle keep the recall
// worker forever. This bounds socket waits; expiry never releases a grant.
struct Until {
    socket: TcpStream,
    deadline: Instant,
}
impl Until {
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }
}
impl Read for Until {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(Some(self.remaining()?))?;
        self.socket.read(buf)
    }
}
impl Write for Until {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.socket.set_write_timeout(Some(self.remaining()?))?;
        self.socket.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}
