// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! TLS builders shared by the voter and holder data services. Each caller pins
//! its own ALPN and checks peer identity after the handshake.
use std::{io, sync::Arc};
use tokio_rustls::{
    rustls::{
        self,
        client::Resumption,
        pki_types::{CertificateDer, PrivateKeyDer},
        server::WebPkiClientVerifier,
        ClientConfig, RootCertStore, ServerConfig,
    },
    TlsAcceptor, TlsConnector,
};
pub(super) fn server(
    alpn: &[&[u8]],
    roots: RootCertStore,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> io::Result<TlsAcceptor> {
    let prov = Arc::new(rustls::crypto::ring::default_provider());
    let verify = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), prov.clone())
        .build()
        .map_err(io::Error::other)?;
    let mut cfg = ServerConfig::builder_with_provider(prov)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io::Error::other)?
        .with_client_cert_verifier(verify)
        .with_single_cert(chain, key)
        .map_err(io::Error::other)?;
    cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    cfg.send_tls13_tickets = 0;
    Ok(Arc::new(cfg).into())
}
pub(super) fn client(
    alpn: &[u8],
    roots: RootCertStore,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> io::Result<TlsConnector> {
    let prov = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = ClientConfig::builder_with_provider(prov)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_client_auth_cert(chain, key)
        .map_err(io::Error::other)?;
    cfg.alpn_protocols = vec![alpn.to_vec()];
    cfg.resumption = Resumption::disabled();
    Ok(Arc::new(cfg).into())
}
