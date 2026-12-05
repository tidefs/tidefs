// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use openraft::{
    network::{RPCOption, RaftNetwork, RaftNetworkFactory},
    raft::{AppendEntriesRequest, VoteRequest},
    BasicNode, ServerState, Vote,
};
use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair};
use std::{collections::BTreeMap, num::NonZeroU64 as Nz, time::Duration};
use tidefs_delegation_rpc::{
    authority::{Decision, EnrolledHolder},
    control::{AuthorityPin, Delivery, Dispatcher, Inbox, Received},
    Access, Holder, ReturnReceiver, Scope,
};
use tidefs_pool_log::{
    transport::{Peer, VoterNet},
    Domain, Voter,
};
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};
use tokio_rustls::rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    RootCertStore,
};
struct Cred {
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}
fn credentials() -> (RootCertStore, [Cred; 9]) {
    let key = KeyPair::generate().unwrap();
    let mut cp = CertificateParams::default();
    cp.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = cp.self_signed(&key).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let creds = std::array::from_fn(|_| {
        let k = KeyPair::generate().unwrap();
        let mut p = CertificateParams::new(vec!["localhost".into()]).unwrap();
        p.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ClientAuth,
            ExtendedKeyUsagePurpose::ServerAuth,
        ];
        let cert = p.signed_by(&k, &ca, &key).unwrap();
        Cred {
            cert: cert.der().clone(),
            key: PrivatePkcs8KeyDer::from(k.serialize_der()).into(),
        }
    });
    (roots, creds)
}
// Independent sender and receiver decisions. Successful flush is intentionally
// insufficient; assert the actual holder outcome (or refusal) on the other end.
fn push(
    inbox: &Inbox<'_>,
    tx: &Dispatcher,
    d: &Delivery,
) -> (std::io::Result<()>, std::io::Result<Received>) {
    tokio::task::block_in_place(|| {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let s = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (peer, _) = l.accept().unwrap();
        std::thread::scope(|t| {
            let w = t.spawn(|| tx.send(d, s, "localhost".try_into().unwrap(), deadline));
            let result = inbox.receive(peer, deadline);
            (w.join().unwrap(), result)
        })
    })
}
async fn leader(nodes: &BTreeMap<u64, Voter>) -> u64 {
    timeout(Duration::from_secs(8), async {
        loop {
            for (&id, v) in nodes {
                let m = v.metrics();
                assert!(m.running_state.is_ok(), "{m:?}");
                if m.state == ServerState::Leader
                    && m.last_applied
                        .is_some_and(|p| p.leader_id.term == m.current_term)
                    && matches!(
                        timeout(Duration::from_millis(400), v.barrier()).await,
                        Ok(Ok(()))
                    )
                {
                    return id;
                }
            }
            sleep(Duration::from_millis(15)).await
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "no elected leader: {:?}",
            nodes.values().map(Voter::metrics).collect::<Vec<_>>()
        )
    })
}
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn only_enrolled_socket_peers_can_elect_and_preserve_a_reservation() {
    let dir = tempfile::tempdir().unwrap();
    let d = Domain {
        pool: [1; 16],
        dataset: [2; 16],
        root: [3; 32],
    };
    let (roots, c) = credentials();
    let mut listeners = vec![];
    for _ in 0..3 {
        listeners.push(TcpListener::bind("127.0.0.1:0").await.unwrap())
    }
    let peers: [Peer; 3] = std::array::from_fn(|i| Peer {
        addr: listeners[i].local_addr().unwrap(),
        name: "localhost".try_into().unwrap(),
        incarnation: Nz::new(101 + i as u64).unwrap(),
        leaf: c[i].cert.clone(),
    });
    let net = |d: &Domain, i: usize, p: [Peer; 3], k: usize| {
        VoterNet::new(
            d.clone(),
            i as u64 + 1,
            p,
            roots.clone(),
            vec![c[k].cert.clone()],
            c[k].key.clone_key(),
        )
        .unwrap()
    };
    let mut nodes = BTreeMap::new();
    let mut tasks = BTreeMap::new();
    for (i, l) in listeners.into_iter().enumerate() {
        let id = i as u64 + 1;
        let n = net(&d, i, peers.clone(), i);
        let v = Voter::create(&dir.path().join(id.to_string()), d.clone(), id, n.clone())
            .await
            .unwrap();
        nodes.insert(id, v.clone());
        tasks.insert(id, tokio::spawn(async move { n.serve(l, v).await }));
    }
    // Use public client and server paths. Four distinct leaves have identical SAN,
    // CA and EKUs; only the configured leaf is allowed for each voter slot.
    let mut foreign_peer = peers.clone();
    foreign_peer[0].leaf = c[3].cert.clone();
    let mut wrong_server = peers.clone();
    wrong_server[1].leaf = c[3].cert.clone();
    let mut stale = peers.clone();
    stale[0].incarnation = Nz::MIN;
    let mut other = d.clone();
    other.pool[0] ^= 1;
    let mut misplaced = peers.clone();
    misplaced.swap(0, 2);
    for mut n in [
        net(&d, 0, foreign_peer, 3),
        net(&d, 0, wrong_server, 0),
        net(&d, 0, stale, 0),
        net(&other, 0, peers.clone(), 0),
        net(&d, 0, misplaced, 2),
    ] {
        let mut link = n.new_client(2, &BasicNode::default()).await;
        let opt = || RPCOption::new(Duration::from_secs(1));
        assert!(link
            .vote(VoteRequest::new(Vote::new(11, 1), None), opt())
            .await
            .is_err());
        assert!(link
            .append_entries(
                AppendEntriesRequest {
                    vote: Vote::new_committed(11, 1),
                    prev_log_id: None,
                    entries: vec![],
                    leader_commit: None
                },
                opt()
            )
            .await
            .is_err());
    }
    assert_eq!(nodes[&2].metrics().current_term, 0);
    nodes[&1].bootstrap().await.unwrap();
    let old = leader(&nodes).await;
    let client = |n| EnrolledHolder {
        scope: Scope {
            pool: d.pool,
            dataset: d.dataset,
            holder: [n; 16],
            incarnation: Nz::MIN,
        },
        leaf: if n == 8 {
            c[3].cert.clone()
        } else {
            c[4].cert.clone()
        },
    };
    let r = &nodes[&old];
    let cmd = r.inspect(|t| t.acquire(client(8), Access::Read).unwrap());
    let Decision::Offered(reader) = timeout(Duration::from_secs(3), r.propose(&cmd))
        .await
        .unwrap()
        .unwrap()
        .1
    else {
        panic!("missing reader")
    };
    let holder = Holder::start(
        dir.path(),
        reader.scope,
        roots.clone(),
        vec![c[3].cert.clone()],
        c[3].key.clone_key(),
    )
    .unwrap();
    let callback_pins: [AuthorityPin; 3] = std::array::from_fn(|i| AuthorityPin {
        incarnation: Nz::new(i as u64 + 71).unwrap(),
        leaf: c[6 + i].cert.clone(),
    });
    let callback_sender = |id: u64, k: usize| {
        Dispatcher::new(
            Nz::new(id).unwrap(),
            callback_pins[id as usize - 1].incarnation,
            roots.clone(),
            vec![c[k].cert.clone()],
            c[k].key.clone_key(),
        )
        .unwrap()
    };
    let inbox = Inbox::new(
        &holder,
        callback_pins.clone(),
        Nz::MIN,
        roots.clone(),
        vec![c[3].cert.clone()],
        c[3].key.clone_key(),
    )
    .unwrap();
    let old_dispatch = callback_sender(old, old as usize + 5);
    let old_offer = r.callback(reader.scope, reader.serial).await.unwrap();
    // Neither a CA-valid voter key nor another control key claiming this ID is accepted.
    for wrong in [old as usize - 1, 6 + (old as usize % 3)] {
        assert!(push(&inbox, &callback_sender(old, wrong), &old_offer)
            .1
            .is_err());
    }
    assert!(holder.begin(reader.serial, Access::Read).is_err());
    assert!(matches!(
        push(&inbox, &old_dispatch, &old_offer),
        (Ok(()), Ok(Received::Offered))
    ));
    assert!(holder.begin(reader.serial, Access::Write).is_err());
    let in_flight = holder.begin(reader.serial, Access::Read).unwrap();
    let task = tasks.remove(&old).unwrap();
    task.abort();
    let _ = task.await;
    nodes.remove(&old).unwrap().stop().await.unwrap();
    let new = leader(&nodes).await;
    let r = &nodes[&new];
    assert_eq!(r.inspect(|t| t.blockers().collect::<Vec<_>>()), [reader]);
    let writer = r.inspect(|t| t.acquire(client(9), Access::Write).unwrap());
    let Decision::Waiting(ticket) = r.propose(&writer).await.unwrap().1 else {
        panic!("missing writer")
    };
    let activate = r.inspect(|t| t.activate_writer(ticket));
    assert_eq!(r.propose(&activate).await.unwrap().1, Decision::Busy);
    let recall = r.inspect(|t| t.recall(reader).unwrap());
    assert_eq!(r.propose(&recall).await.unwrap().1, Decision::Recalling);
    let pending = r.inspect(|t| t.pending(reader.scope, reader.serial).unwrap());
    let new_dispatch = callback_sender(new, new as usize + 5);
    let recalling = r.callback(reader.scope, reader.serial).await.unwrap();
    assert!(matches!(
        push(&inbox, &new_dispatch, &recalling),
        (Ok(()), Ok(Received::Draining))
    ));
    assert!(holder.begin(reader.serial, Access::Read).is_err());
    assert!(push(&inbox, &old_dispatch, &old_offer).1.is_err());
    in_flight.complete().unwrap();
    let (Ok(()), Ok(Received::Ready(permit))) = push(&inbox, &new_dispatch, &recalling) else {
        panic!("no drained return")
    };
    let end = std::time::Instant::now() + Duration::from_secs(3);
    let rx =
        ReturnReceiver::new(roots.clone(), vec![c[5].cert.clone()], c[5].key.clone_key()).unwrap();
    let server = c[5].cert.clone();
    let node = r.clone();
    let release = tokio::task::spawn_blocking(move || {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let tx = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        std::thread::scope(|t| {
            let w = t.spawn(|| permit.send(tx, "localhost".try_into().unwrap(), &server, end));
            let q = rx.receive(s, &pending, end).unwrap();
            w.join().unwrap().unwrap();
            node.inspect(|t| t.propose_return(&q).unwrap())
        })
    })
    .await
    .unwrap();
    let activate = r.inspect(|t| t.activate_writer(ticket));
    assert_eq!(r.propose(&activate).await.unwrap().1, Decision::Busy);
    assert_eq!(r.propose(&release).await.unwrap().1, Decision::Released);
    let activate = r.inspect(|t| t.activate_writer(ticket));
    let Decision::Offered(next) = r.propose(&activate).await.unwrap().1 else {
        panic!("handoff failed")
    };
    assert_eq!((next.scope, next.mode), (client(9).scope, Access::Write));
    assert!(r.callback(reader.scope, reader.serial).await.is_err());
    assert!(push(&inbox, &old_dispatch, &old_offer).1.is_err());
    let writer = Holder::start(
        dir.path(),
        next.scope,
        roots.clone(),
        vec![c[4].cert.clone()],
        c[4].key.clone_key(),
    )
    .unwrap();
    let target = Inbox::new(
        &writer,
        callback_pins,
        Nz::MIN,
        roots,
        vec![c[4].cert.clone()],
        c[4].key.clone_key(),
    )
    .unwrap();
    let offered = r.callback(next.scope, next.serial).await.unwrap();
    let (sent, applied) = push(&inbox, &new_dispatch, &offered);
    assert!(sent.is_err() && applied.is_err());
    assert!(matches!(
        push(&target, &new_dispatch, &offered),
        (Ok(()), Ok(Received::Offered))
    ));
    writer
        .begin(next.serial, Access::Write)
        .unwrap()
        .complete()
        .unwrap();
    for (_, task) in tasks {
        task.abort();
        let _ = task.await;
    }
    for (_, v) in nodes {
        v.stop().await.unwrap();
    }
}

#[tokio::test]
async fn follower_disconnect_or_wrong_round_is_not_an_append_ack() {
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::{
        rustls::{self, server::WebPkiClientVerifier, ServerConfig},
        TlsAcceptor,
    };
    let (roots, creds) = credentials();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let peers = std::array::from_fn(|i| Peer {
        addr: if i == 1 {
            addr
        } else {
            std::net::SocketAddr::from(([127, 0, 0, 1], (i + 1) as u16))
        },
        name: "localhost".try_into().unwrap(),
        incarnation: Nz::MIN,
        leaf: creds[i].cert.clone(),
    });
    let d = Domain {
        pool: [7; 16],
        dataset: [8; 16],
        root: [9; 32],
    };
    let mut n = VoterNet::new(
        d,
        1,
        peers,
        roots.clone(),
        vec![creds[0].cert.clone()],
        creds[0].key.clone_key(),
    )
    .unwrap();
    let mut link = n.new_client(2, &BasicNode::default()).await;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let auth = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .unwrap();
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_client_cert_verifier(auth)
        .with_single_cert(vec![creds[1].cert.clone()], creds[1].key.clone_key())
        .unwrap();
    cfg.alpn_protocols = vec![b"tidefs-voter/1".to_vec()];
    let accept = TlsAcceptor::from(Arc::new(cfg));
    // Same pinned follower, same complete Success byte. Authenticated EOF,
    // correlation and exact framing must *all* hold to report success.
    for (wrong_round, extra, clean) in [
        (false, false, false),
        (true, false, true),
        (false, true, true),
        (false, false, true),
    ] {
        let accept = accept.clone();
        let listener = &l;
        let scripted = async move {
            let (s, _) = listener.accept().await.unwrap();
            let mut tls = accept.accept(s).await.unwrap();
            let mut req = vec![];
            tls.read_to_end(&mut req).await.unwrap();
            assert_eq!(&req[..4], b"TDRP");
            assert_eq!(&req[8..10], &0x0203u16.to_le_bytes());
            assert_eq!(req.len(), 84 + 48 + 17 + 1 + 1 + 1);
            let mut reply = req[..132].to_vec();
            reply[8] = 4;
            reply[16..20].copy_from_slice(&49u32.to_le_bytes());
            reply[36] = 2;
            if wrong_round {
                reply[60] ^= 1
            }
            reply.push(0);
            if extra {
                reply.push(0)
            }
            tls.write_all(&reply).await.unwrap();
            tls.flush().await.unwrap();
            if clean {
                let _ = tls.shutdown().await;
            } else {
                tls.get_mut().0.shutdown().await.unwrap();
            }
        };
        let (_, ack) = tokio::join!(
            scripted,
            link.append_entries(
                AppendEntriesRequest {
                    vote: Vote::new_committed(1, 1),
                    prev_log_id: None,
                    entries: vec![],
                    leader_commit: None
                },
                RPCOption::new(Duration::from_secs(2))
            )
        );
        assert_eq!(ack.is_ok(), clean && !wrong_round && !extra);
    }
}
