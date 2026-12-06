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
        Link::new(
            tcp,
            ClientConnection::new(self.client.clone(), name)
                .map_err(io::Error::other)?
                .into(),
            peer,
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
        )
    }
}
struct Timed {
    tcp: TcpStream,
    end: Instant,
}
impl Timed {
    fn left(&self) -> io::Result<Duration> {
        self.end
            .checked_duration_since(Instant::now())
            .filter(|t| !t.is_zero())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }
}
impl Read for Timed {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.tcp.set_read_timeout(Some(self.left()?))?;
        self.tcp.read(b)
    }
}
impl Write for Timed {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.tcp.set_write_timeout(Some(self.left()?))?;
        self.tcp.write(b)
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
    fn new(tcp: TcpStream, mut c: Connection, peer: &CertificateDer<'static>) -> io::Result<Self> {
        tcp.set_nodelay(true)?;
        let mut s = Timed {
            tcp,
            end: Instant::now() + Duration::from_secs(3),
        };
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
