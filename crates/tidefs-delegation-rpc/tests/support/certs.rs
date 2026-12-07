// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use rcgen::{Certificate, CertificateParams, ExtendedKeyUsagePurpose, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
pub(super) struct Leaf {
    pub(super) cert: CertificateDer<'static>,
    pub(super) key: PrivateKeyDer<'static>,
}
pub(super) fn leaf(ca: &Certificate, signer: &KeyPair, usage: ExtendedKeyUsagePurpose) -> Leaf {
    let mut params = CertificateParams::new(vec!["localhost".into()]).unwrap();
    params.extended_key_usages.push(usage);
    let key = KeyPair::generate().unwrap();
    let cert = params.signed_by(&key, ca, signer).unwrap().der().clone();
    Leaf {
        cert,
        key: PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    }
}
