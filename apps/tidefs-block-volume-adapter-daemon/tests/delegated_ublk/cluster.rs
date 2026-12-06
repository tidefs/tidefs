// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable three-voter group inside this guest. Each voter owns a directory,
//! TLS listener and key; they share a process and are not separate fault domains.
use super::*;
use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    RootCertStore,
};
use tidefs_delegation_rpc::{authority::EnrolledHolder, Scope};
use tidefs_pool_log::{
    transport::{Peer, VoterNet},
    write_rpc::{Enrollment, Server, SplitLimits},
    Domain, Voter,
};
use tokio::net::TcpListener;
struct Cred {
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}
async fn listeners() -> [TcpListener; 3] {
    let mut v = vec![];
    for _ in 0..3 {
        v.push(TcpListener::bind("127.0.0.1:0").await.unwrap())
    }
    v.try_into().unwrap()
}
pub(super) struct Group {
    pub owners: [(Arc<Client>, Arc<Holder>); 2],
    pub voters: Vec<Voter>,
    domain: Domain,
    roots: RootCertStore,
    data: [Peer; 3],
    recall: [std::net::SocketAddr; 3],
    creds: [Cred; 8],
}
impl Group {
    pub async fn start(dir: &Path) -> Self {
        let ca_key = KeyPair::generate().unwrap();
        let mut cp = CertificateParams::default();
        cp.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = cp.self_signed(&ca_key).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(ca.der().clone()).unwrap();
        let creds: [Cred; 8] = std::array::from_fn(|_| {
            let k = KeyPair::generate().unwrap();
            let mut p = CertificateParams::new(vec!["localhost".into()]).unwrap();
            p.extended_key_usages = vec![
                ExtendedKeyUsagePurpose::ClientAuth,
                ExtendedKeyUsagePurpose::ServerAuth,
            ];
            Cred {
                cert: p.signed_by(&k, &ca, &ca_key).unwrap().der().clone(),
                key: PrivatePkcs8KeyDer::from(k.serialize_der()).into(),
            }
        });
        let d = Domain::empty_volume([51; 16], [52; 16]);
        let net = listeners().await;
        let data = listeners().await;
        let recalls = listeners().await;
        let peers = |ls: &[TcpListener; 3], base: usize| {
            std::array::from_fn(|i| Peer {
                addr: ls[i].local_addr().unwrap(),
                name: "localhost".try_into().unwrap(),
                incarnation: Nz::MIN,
                leaf: creds[base + i].cert.clone(),
            })
        };
        let np = peers(&net, 0);
        let dp = peers(&data, 3);
        let rp = std::array::from_fn(|i| recalls[i].local_addr().unwrap());
        let scope = |i: usize| Scope {
            pool: d.pool,
            dataset: d.dataset,
            holder: [(1 + i) as u8; 16],
            incarnation: Nz::MIN,
        };
        let enrollment = (0..2)
            .map(|i| Enrollment {
                holder: EnrolledHolder {
                    scope: scope(i),
                    leaf: creds[6 + i].cert.clone(),
                },
                maximum: Access::Write,
            })
            .collect::<Vec<_>>();
        let mut voters = vec![];
        for (i, ((n, l), r)) in net.into_iter().zip(data).zip(recalls).enumerate() {
            let id = i as u64 + 1;
            let net = VoterNet::new(
                d.clone(),
                id,
                np.clone(),
                roots.clone(),
                vec![creds[i].cert.clone()],
                creds[i].key.clone_key(),
            )
            .unwrap();
            let v = Voter::create(&dir.join(format!("voter-{id}")), d.clone(), id, net.clone())
                .await
                .unwrap();
            let srv = Server::new(
                d.clone(),
                id,
                Nz::MIN,
                roots.clone(),
                vec![creds[3 + i].cert.clone()],
                creds[3 + i].key.clone_key(),
            )
            .unwrap()
            .with_enrollment(enrollment.clone())
            .unwrap();
            {
                let v = v.clone();
                tokio::spawn(async move { net.serve(n, v).await.unwrap() });
            }
            tokio::spawn(srv.serve_split(l, r, v.clone(), SplitLimits::default()));
            voters.push(v)
        }
        voters[0].bootstrap().await.unwrap();
        let owners = std::array::from_fn(|i| {
            let cred = &creds[6 + i];
            let h = Holder::start(
                dir,
                scope(i),
                roots.clone(),
                vec![cred.cert.clone()],
                cred.key.clone_key(),
            )
            .unwrap();
            let c = Client::new(
                d.clone(),
                dp.clone(),
                roots.clone(),
                vec![cred.cert.clone()],
                cred.key.clone_key(),
            )
            .unwrap()
            .with_recall_addresses(rp)
            .unwrap();
            (Arc::new(c), Arc::new(h))
        });
        Self {
            owners,
            voters,
            domain: d,
            roots,
            data: dp,
            recall: rp,
            creds,
        }
    }
}

#[path = "lost_ack.rs"]
mod lost_ack;
