// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable three-voter group inside this guest. Each voter owns a directory,
//! TLS listener and key; they share a process and are not separate fault domains.
use super::*;
use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    RootCertStore,
};
use std::{
    net::SocketAddr,
    sync::atomic::{AtomicUsize, Ordering},
};
use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
use tidefs_delegation_rpc::{authority::EnrolledHolder, Scope};
use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
use tidefs_pool_log::{
    transport::{Peer, VoterNet},
    write_rpc::{Enrollment, Server, SplitLimits},
    Domain, Voter,
};
use tidefs_pool_runtime::PoolRuntime;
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
    pub(super) domain: Domain,
    roots: RootCertStore,
    data: [Peer; 3],
    recall: [std::net::SocketAddr; 3],
    creds: [Cred; 8],
}
fn owner(dir: &Path, path: &Path) -> PoolRuntime {
    PoolRuntime::open_block_devices(
        dir,
        &[path.to_owned()],
        "tank",
        PoolRedundancyPolicy::default(),
        &StoreOptions::default(),
    )
    .unwrap()
}
fn canonical_seed(dir: &Path) -> (Domain, PathBuf) {
    let seed = dir.join("seed.member");
    fs::File::create(&seed).unwrap().set_len(96 << 20).unwrap();
    let mut pool = owner(dir, &seed);
    let dataset = DatasetId::from_bytes([52; 16]);
    pool.create_volume(
        "vol",
        dataset,
        CANONICAL_BYTES,
        vec![],
        DatasetFlags::NONE,
        SyncGuarantee::Local,
    )
    .unwrap();
    let (root, geometry) = pool.verified_cluster_seed("vol").unwrap();
    let d = Domain {
        pool: pool.pool().pool_guid(),
        dataset: *root.dataset_id.as_bytes(),
        root: root.digest,
        filesystem: false,
        volume_bytes: geometry.capacity_bytes,
    };
    (d, seed)
}
impl Group {
    pub async fn start(dir: &Path) -> Self {
        let (domain, seed) = canonical_seed(dir);
        Self::launch(dir, domain, Some(&seed)).await
    }
    #[cfg(feature = "native-reader-tests")]
    fn reader_identity(&self) -> tidefs_rdma_stage::peer::Identity {
        let reader = &self.creds[6];
        tidefs_rdma_stage::peer::Identity::new(
            self.roots.clone(),
            vec![reader.cert.clone()],
            reader.key.clone_key(),
        )
        .unwrap()
    }
    pub async fn inline_reader_fixture(dir: &Path) -> Self {
        Self::launch(dir, Domain::empty_volume([51; 16], [52; 16]), None).await
    }
    async fn launch(dir: &Path, d: Domain, seed: Option<&Path>) -> Self {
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
            let journal = dir.join(format!("voter-{id}"));
            let v = if let Some(seed) = seed {
                let member = dir.join(format!("member-{id}"));
                fs::copy(seed, &member).unwrap();
                Voter::open_canonical(
                    &journal,
                    d.clone(),
                    id,
                    net.clone(),
                    owner(dir, &member),
                    "vol".to_owned(),
                    true,
                )
                .await
            } else {
                Voter::create(&journal, d.clone(), id, net.clone()).await
            }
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

// Keep the address occupied and count attempts. Accept and drop before TLS;
// no valid data or recall response can come from this listener.
async fn refused(counter: Arc<AtomicUsize>) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    count_connections(l, counter);
    a
}
fn count_connections(l: TcpListener, counter: Arc<AtomicUsize>) {
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            counter.fetch_add(1, Ordering::Relaxed);
            drop(s)
        }
    });
}
impl Group {
    fn writer_client(&self, data: [Peer; 3], recall: [SocketAddr; 3]) -> Client {
        let me = &self.creds[6];
        Client::new(
            self.domain.clone(),
            data,
            self.roots.clone(),
            vec![me.cert.clone()],
            me.key.clone_key(),
        )
        .unwrap()
        .with_recall_addresses(recall)
        .unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated Linux ublk with separate holder and device recall routes"]
async fn idle_device_observes_local_recall() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let g = Group::start(tmp.path()).await;
    let [(wc, h), (nc, n)] = &g.owners;
    let (id, TryGrant::Granted(o)) =
        exact(async |id| wc.try_acquire(id, h, Access::Write, Nz::MIN).await).await
    else {
        panic!("no writer")
    };
    let attempts: [Arc<AtomicUsize>; 3] = std::array::from_fn(|_| Arc::default());
    let mut routes = g.recall;
    for (a, c) in routes.iter_mut().zip(&attempts) {
        *a = refused(c.clone()).await;
    }
    let client = Arc::new(g.writer_client(g.data.clone(), routes));
    let (deleted, wait) = mpsc::channel();
    let (confirm, until) = mpsc::channel();
    let srv = attach(
        client,
        h.clone(),
        o,
        id,
        Arc::new(AtomicBool::new(false)),
        move || {
            deleted.send(()).map_err(io::Error::other)?;
            until.recv_timeout(WAIT).map_err(io::Error::other)
        },
    );
    let mut child = Consumer::start(tmp.path(), "write");
    let minor = child.observed(tmp.path()).await;
    fs::write(tmp.path().join("exit"), []).unwrap();
    assert!(child.0.wait().unwrap().success());
    timeout(WAIT, async {
        while attempts.iter().any(|a| a.load(Ordering::Relaxed) == 0) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        owns(minor, std::process::id()),
        "route failures alone stopped the device"
    );
    let (_, QueueResult::Waiting(ticket)) =
        exact(async |id| nc.queue_writer(id, n, Nz::MIN).await).await
    else {
        panic!("writer bypassed device")
    };
    assert!(matches!(
        exact(async |id| wc.poll_recall(id, h, o.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    wait.recv_timeout(WAIT)
        .expect("idle device ignored the holder's closed gate");
    assert!(possible().is_empty());
    assert!(matches!(
        exact(async |id| wc.poll_recall(id, h, o.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    assert_eq!(
        exact(async |id| nc.queue_writer(id, n, Nz::MIN).await)
            .await
            .1,
        QueueResult::Waiting(ticket)
    );
    confirm.send(()).unwrap();
    srv.join().unwrap().unwrap();
    let (_, RecallPoll::Ready(p)) = exact(async |id| wc.poll_recall(id, h, o.serial).await).await
    else {
        panic!("not drained")
    };
    let (_, released) = exact(async |id| wc.finish_return(id, &p).await).await;
    let (_, QueueResult::Granted(next)) =
        exact(async |id| nc.queue_writer(id, n, Nz::MIN).await).await
    else {
        panic!("waiting writer not admitted")
    };
    assert!(next.view.applied_index > released);
    assert_ne!(o.view.root_digest, next.view.root_digest);
    println!("idle ublk: all three observer routes refused; local recall removed the device, ticket {ticket} followed committed return {released}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated Linux ublk with TIDEFS_UBLK_COMPLETION_ARTIFACT_INJECT_ERROR_OP=write"]
async fn submitted_eio_does_not_roll_back_the_write() {
    use tidefs_block_volume_adapter_daemon::ublk_completion::UBLK_COMPLETION_ARTIFACT_INJECT_ERROR_OP_ENV;
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert_eq!(
        std::env::var(UBLK_COMPLETION_ARTIFACT_INJECT_ERROR_OP_ENV).as_deref(),
        Ok("write")
    );
    assert!(possible().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let group = Group::start(tmp.path()).await;
    let [(wc, h), (nc, n)] = &group.owners;
    let (id, TryGrant::Granted(o)) =
        exact(async |id| wc.try_acquire(id, h, Access::Write, Nz::MIN).await).await
    else {
        panic!("first writer refused")
    };
    let srv = attach(wc.clone(), h.clone(), o, id, Arc::default(), || {
        assert!(possible().is_empty());
        Ok(())
    });
    let (_, dev) = open_owned_direct_except(std::process::id(), true, None, CANONICAL_BYTES);
    let at = 7 * 4096;
    let bytes = Aligned(pattern());
    // The injector changes only the completion result, after the backend has
    // committed the write. Do not retry the write after seeing EIO.
    assert_eq!(
        dev.write_at(&bytes.0, at).unwrap_err().raw_os_error(),
        Some(libc::EIO)
    );
    let mut read = Aligned([0; 4096]);
    assert_eq!(dev.read_at(&mut read.0, at).unwrap(), read.0.len());
    assert_eq!(read.0, bytes.0);
    drop(dev);
    let (_, QueueResult::Waiting(ticket)) =
        exact(async |id| nc.queue_writer(id, n, Nz::MIN).await).await
    else {
        panic!("writer bypassed the device")
    };
    srv.join().unwrap().unwrap();
    let (_, RecallPoll::Ready(permit)) =
        exact(async |id| wc.poll_recall(id, h, o.serial).await).await
    else {
        panic!("submitted EIO stranded the attachment")
    };
    assert_eq!(
        exact(async |id| nc.queue_writer(id, n, Nz::MIN).await)
            .await
            .1,
        QueueResult::Waiting(ticket)
    );
    let (_, released) = exact(async |id| wc.finish_return(id, &permit).await).await;
    let (_, QueueResult::Granted(next)) =
        exact(async |id| nc.queue_writer(id, n, Nz::MIN).await).await
    else {
        panic!("successor still blocked")
    };
    assert!(next.view.applied_index > released && released > ticket);
    assert_ne!(next.view.root_digest, o.view.root_digest);
    read.0.fill(0);
    exact(async |id| {
        nc.read_writer(id, n, next.serial, next.view.root_digest, at, &mut read.0)
            .await
    })
    .await;
    assert_eq!(read.0, bytes.0);
}

#[path = "lost_ack.rs"]
mod lost_ack;

#[path = "shared_reader.rs"]
mod shared_reader;
