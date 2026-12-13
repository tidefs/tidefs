// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! TLS builders shared by the voter and holder data services. Each caller pins
//! its own ALPN and checks peer identity after the handshake.
use std::{io, sync::Arc};
use tokio_rustls::{
    rustls::{
        self,
        client::{Resumption, WebPkiServerVerifier},
        pki_types::{CertificateDer, PrivateKeyDer},
        server::{danger::ClientCertVerifier, WebPkiClientVerifier},
        ClientConfig, RootCertStore, ServerConfig,
    },
    TlsAcceptor, TlsConnector,
};

/// Extract the end of a leaf's validity window.
/// This does not verify its chain, purpose, name, or pin.
pub(super) fn not_after(leaf: &CertificateDer<'_>) -> io::Result<u64> {
    use x509_parser::prelude::{FromDer, X509Certificate};
    let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
    let (tail, cert) = X509Certificate::from_der(leaf.as_ref()).map_err(|_| denied())?;
    if !tail.is_empty() {
        return Err(denied());
    }
    cert.validity().not_after.timestamp().try_into().map_err(|_| denied())
}

/// Compare with the sealed original leaf, not a mutable route. This is not
/// authentication: callers verify the direct chain, time and server name.
#[derive(Clone, Copy)]
pub(super) enum ServerRole {
    HolderService,
    Consensus,
}

pub(super) fn matches_server_reissue(
    enrolled: &CertificateDer<'_>, presented: &CertificateDer<'_>, role: ServerRole,
) -> bool {
    use x509_parser::prelude::{FromDer, X509Certificate};

    if presented.len() > 16 * 1024 {
        return false;
    }
    let (Ok(([], enrolled)), Ok(([], presented))) = (
        X509Certificate::from_der(enrolled.as_ref()),
        X509Certificate::from_der(presented.as_ref()),
    ) else {
        return false;
    };
    enrolled.public_key().raw == presented.public_key().raw
        && enrolled.issuer().as_raw() == presented.issuer().as_raw()
        && enrolled.subject().as_raw() == presented.subject().as_raw()
        && presented.extended_key_usage().is_ok_and(|usage| {
            usage.is_some_and(|usage| {
                let usage = usage.value;
                usage.server_auth && usage.client_auth == matches!(role, ServerRole::Consensus)
                    && !usage.any && !usage.code_signing && !usage.email_protection
                    && !usage.time_stamping && !usage.ocsp_signing && usage.other.is_empty()
            })
        })
}

pub(super) fn server_verifier(roots: Arc<RootCertStore>) -> io::Result<Arc<WebPkiServerVerifier>> {
    WebPkiServerVerifier::builder_with_provider(roots, Arc::new(rustls::crypto::ring::default_provider()))
        .build().map_err(io::Error::other)
}

pub(super) fn client_verifier(roots: RootCertStore) -> io::Result<Arc<dyn ClientCertVerifier>> {
    WebPkiClientVerifier::builder_with_provider(Arc::new(roots), Arc::new(rustls::crypto::ring::default_provider()))
        .build().map_err(io::Error::other)
}

pub(super) fn server(
    alpn: &[&[u8]],
    roots: RootCertStore,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> io::Result<TlsAcceptor> {
    let prov = Arc::new(rustls::crypto::ring::default_provider());
    let verify = client_verifier(roots)?;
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
