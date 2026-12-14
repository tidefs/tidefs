// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use rustls::{
    client::Resumption, pki_types::PrivateKeyDer, server::WebPkiClientVerifier, ClientConfig,
    ClientConnection, Connection, ServerConfig, ServerConnection,
};
use std::{
    io::{Read, Write},
    sync::Arc,
};
const ALPN: &[u8] = b"tidefs-rc-frame/1";
pub struct Identity {
    leaf: CertificateDer<'static>,
    client: Arc<ClientConfig>,
    server: Arc<ServerConfig>,
}
impl Identity {
    pub fn new(
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        let leaf = chain.first().ok_or_else(denied)?.clone();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots.clone()), provider.clone())
                .build()
                .map_err(io::Error::other)?;
        let mut server = ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(io::Error::other)?
            .with_client_cert_verifier(verifier)
            .with_single_cert(chain.clone(), key.clone_key())
            .map_err(io::Error::other)?;
        let mut client = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(io::Error::other)?
            .with_root_certificates(roots)
            .with_client_auth_cert(chain, key)
            .map_err(io::Error::other)?;
        client.resumption = Resumption::disabled();
        server.send_tls13_tickets = 0;
        client.alpn_protocols = vec![ALPN.to_vec()];
        server.alpn_protocols = client.alpn_protocols.clone();
        Ok(Self {
            leaf,
            client: Arc::new(client),
            server: Arc::new(server),
        })
    }
    pub(super) fn leaf(&self) -> &CertificateDer<'static> {
        &self.leaf
    }
    pub(super) fn client(
        &self,
        tcp: TcpStream,
        name: ServerName<'static>,
        peer: &CertificateDer<'static>,
    ) -> io::Result<Link> {
        self.client_until(tcp, name, peer, Instant::now() + Duration::from_secs(3))
    }
    pub(super) fn client_until(
        &self, tcp: TcpStream, name: ServerName<'static>,
        peer: &CertificateDer<'static>, end: Instant,
    ) -> io::Result<Link> {
        Link::new(
            tcp,
            ClientConnection::new(self.client.clone(), name)
                .map_err(io::Error::other)?
                .into(),
            peer,
            end,
        )
    }
    pub(super) fn server(
        &self,
        tcp: TcpStream,
        peer: &CertificateDer<'static>,
    ) -> io::Result<Link> {
        Link::new(
            tcp,
            ServerConnection::new(self.server.clone())
                .map_err(io::Error::other)?
                .into(),
            peer,
            Instant::now() + Duration::from_secs(3),
        )
    }
}
struct Timed {
    tcp: TcpStream,
    end: Instant,
}
// A signal may interrupt the kernel's blocking TCP read or write with zero
// progress. Retry *that syscall*, not a TLS record, frame request or verbs post.
fn socket_io<T>(end: Instant, mut op: impl FnMut(Duration) -> io::Result<T>) -> io::Result<T> {
    loop {
        let left = end
            .checked_duration_since(Instant::now())
            .filter(|t| !t.is_zero())
            .ok_or(io::ErrorKind::TimedOut)?;
        match op(left) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            r => return r,
        }
    }
}
impl Read for Timed {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        socket_io(self.end, |left| {
            self.tcp.set_read_timeout(Some(left))?;
            self.tcp.read(b)
        })
    }
}
impl Write for Timed {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        socket_io(self.end, |left| {
            self.tcp.set_write_timeout(Some(left))?;
            self.tcp.write(b)
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}
pub(super) struct Link {
    c: Connection,
    s: Timed,
}
impl Link {
    fn new(tcp: TcpStream, mut c: Connection, peer: &CertificateDer<'static>, end: Instant) -> io::Result<Self> {
        tcp.set_nodelay(true)?;
        let mut s = Timed { tcp, end };
        while c.is_handshaking() {
            c.complete_io(&mut s)?;
        }
        if c.alpn_protocol() != Some(ALPN)
            || c.peer_certificates().and_then(|chain| chain.first()) != Some(peer)
        {
            return Err(denied());
        }
        Ok(Self { c, s })
    }
    // A verified demand may require three 3s pair lookup rounds and one 3s
    // frame read. Budget those once, relative to the original handshake
    // deadline. Never refresh a deadline on partial progress or after a post.
    #[cfg(feature = "verbs")]
    pub(super) fn allow_demand_control(&mut self) {
        self.s.end += Duration::from_secs(12);
    }
    fn flush(&mut self) -> io::Result<()> {
        while self.c.wants_write() {
            if self.c.write_tls(&mut self.s)? == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
        }
        Ok(())
    }
    pub(super) fn write(&mut self, b: &[u8]) -> io::Result<()> {
        self.c.writer().write_all(b)?;
        self.flush()
    }
    pub(super) fn close(&mut self) -> io::Result<()> {
        self.c.send_close_notify();
        self.flush()
    }
    fn recv(&mut self, b: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.c.reader().read(b) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.c.read_tls(&mut self.s)?;
                    self.c.process_new_packets().map_err(io::Error::other)?;
                }
                r => return r,
            }
        }
    }
    pub(super) fn read<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut b = [0; N];
        let mut at = 0;
        while at < N {
            let n = self.recv(&mut b[at..])?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            at += n
        }
        Ok(b)
    }
    pub(super) fn end(&mut self) -> io::Result<()> {
        if self.recv(&mut [0])? != 0 {
            return Err(invalid());
        }
        Ok(())
    }
    pub(super) fn key(&self, ctx: [u8; 32]) -> io::Result<aead::LessSafeKey> {
        let k = self
            .c
            .export_keying_material([0; 32], LABEL, Some(&ctx))
            .map_err(io::Error::other)?;
        Ok(aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &k).map_err(|_| invalid())?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_socket_only_retries_zero_progress_within_deadline() {
        let mut n = 0;
        let end = Instant::now() + Duration::from_secs(2);
        let bytes = socket_io(end, |_| {
            n += 1;
            if n == 1 {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(7)
            }
        })
        .unwrap();
        assert_eq!((n, bytes), (2, 7));
        let err = socket_io(end, |_| {
            Err::<usize, _>(io::ErrorKind::UnexpectedEof.into())
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(
            socket_io(Instant::now(), |_| -> io::Result<usize> {
                panic!("expired")
            })
            .unwrap_err()
            .kind(),
            io::ErrorKind::TimedOut
        );
    }
}
