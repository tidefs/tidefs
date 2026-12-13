// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use rustls::pki_types::CertificateDer;

/// Compare client leaf identity for an explicitly allowed reissue. This is
/// not authentication: the caller must separately require a current directly
/// trusted TLS client leaf, and restrict the operations it may authorize.
pub fn matches_client_reissue(
    enrolled: &CertificateDer<'_>,
    presented: &CertificateDer<'_>,
) -> bool {
    use x509_parser::prelude::{FromDer, X509Certificate};

    if enrolled == presented {
        return true;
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
                usage.value.client_auth && !usage.value.server_auth && !usage.value.any
            })
        })
}
