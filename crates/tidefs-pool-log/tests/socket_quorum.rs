// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use tidefs_pool_log::LogNode;
use openraft::{
    network::{RPCOption, RaftNetworkV2, RaftNetworkFactory},
    raft::{AppendEntriesRequest, VoteRequest},
    ServerState, Vote,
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
    BlockRoster, Domain, Voter,
};
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};
use tokio_rustls::rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    RootCertStore,
};
#[path = "socket_quorum/holder_process.rs"]
mod holder_process;
#[cfg(unix)]
#[path = "socket_quorum/process_trio.rs"]
mod process_trio;
struct Cred {
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}
fn credentials() -> (RootCertStore, [Cred; 11], CertificateDer<'static>) {
    let (roots, creds, ca, _) = make_credentials(false);
    (roots, creds, ca)
}
fn make_credentials(reissue_writer: bool) -> (RootCertStore, [Cred; 11], CertificateDer<'static>, Option<CertificateDer<'static>>) {
    let key = KeyPair::generate().unwrap();
    let mut cp = CertificateParams::default();
    cp.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = cp.self_signed(&key).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let mut reissued = None;
    let creds = std::array::from_fn(|i| {
        let k = KeyPair::generate().unwrap();
        let mut p = CertificateParams::new(vec!["localhost".into()]).unwrap();
        p.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ClientAuth,
            ExtendedKeyUsagePurpose::ServerAuth,
        ];
        if reissue_writer && i == 3 {
            let mut client = p.clone();
            client.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
            reissued = Some(client.signed_by(&k, &ca, &key).unwrap().der().clone());
        }
        let cert = p.signed_by(&k, &ca, &key).unwrap();
        Cred {
            cert: cert.der().clone(),
            key: PrivatePkcs8KeyDer::from(k.serialize_der()).into(),
        }
    });
    (roots, creds, ca.der().clone(), reissued)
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
// These tests introduce deliberate voter failures. Isolate election experiments
// from each other's scheduling load; the fixtures do not qualify loaded-host timing.
static ELECTION_EXPERIMENT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn shared_pins_cannot_exchange_consensus_messages_across_block_rosters() {
    let dir = tempfile::tempdir().unwrap();
    let (d, member) = canonical::seed(dir.path(), [63; 16]);
    let (roots, creds, _) = credentials();
    let listeners = [
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
    ];
    let peers = std::array::from_fn(|i| Peer {
        addr: listeners[i].local_addr().unwrap(),
        name: "localhost".try_into().unwrap(),
        incarnation: Nz::MIN,
        leaf: creds[i].cert.clone(),
    });
    let services = std::array::from_fn(|i| Peer { leaf: creds[6 + i].cert.clone(), ..peers[i].clone() });
    let net = |slot: usize, peers, services, holders| {
        let roster = BlockRoster::new(d.clone(), peers, services, holders, None).unwrap();
        VoterNet::for_block(
            &roster, slot as u64 + 1, roots.clone(),
            vec![creds[slot].cert.clone()], creds[slot].key.clone_key(), None,
        ).unwrap()
    };
    let receiver = net(1, peers.clone(), services.clone(), vec![]);
    let voter = Voter::open_canonical(
        &dir.path().join("voter"), d.clone(), 2, receiver.clone(),
        |read_only| volume::open_member(dir.path(), &member, read_only), "vol".to_owned(), true, None,
    ).await.unwrap();
    let [_, listener, _] = listeners;
    let serving = voter.clone();
    let serve = tokio::spawn(async move { receiver.serve(listener, serving).await });
    let opt = || RPCOption::new(Duration::from_secs(2));

    // Both endpoints still trust and pin each other; only the third slot
    // disagrees. Neither an election request nor an append may reach Raft.
    let mut conflicting = peers.clone();
    conflicting[2].leaf = creds[3].cert.clone();
    let mut sender = net(0, conflicting, services.clone(), vec![]);
    let mut link = sender.new_client(2, &LogNode::default()).await;
    assert!(link.pre_vote(VoteRequest::new(Vote::new(11, 1), None), opt()).await.is_err());
    assert!(link.vote(VoteRequest::new(Vote::new(11, 1), None), opt()).await.is_err());
    assert!(link.append_entries(AppendEntriesRequest {
        vote: Vote::new_committed(11, 1), prev_log_id: None, entries: vec![], leader_commit: None,
    }, opt()).await.is_err());
    assert_eq!(voter.metrics().current_term, 0);

    let mut conflicting = services.clone();
    conflicting[2].leaf = creds[3].cert.clone();
    let mut sender = net(0, peers.clone(), conflicting, vec![]);
    let mut link = sender.new_client(2, &LogNode::default()).await;
    assert!(link.vote(VoteRequest::new(Vote::new(11, 1), None), opt()).await.is_err());
    assert_eq!(voter.metrics().current_term, 0);

    let mut sender = net(0, peers, services, vec![]);
    let mut link = sender.new_client(2, &LogNode::default()).await;
    let image = dir.path().join("voter/image");
    let before = std::fs::read(&image).unwrap();
    let request = || VoteRequest::new(Vote::new(11, 1), None);
    assert!(link.pre_vote(request(), opt()).await.unwrap().vote_granted);
    assert_eq!(voter.metrics().current_term, 0);
    assert_eq!(std::fs::read(&image).unwrap(), before);
    assert!(link.vote(VoteRequest::new(Vote::new(11, 1), None), opt()).await.is_ok());
    serve.abort();
    voter.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn only_enrolled_socket_peers_can_elect_and_preserve_a_reservation() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let d = Domain {
        pool: [1; 16],
        dataset: [2; 16],
        root: [3; 32],
        filesystem: false,
        volume_bytes: 0,
        peer_cache_slots: None,
    };
    let (roots, c, _) = credentials();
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
        let mut link = n.new_client(2, &LogNode::default()).await;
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
    // This group serves reservations only: even a genuine delivered writer
    // cannot read a volume here. The refusal must leave its first use intact.
    let mut dst = [0x55];
    assert_eq!(
        r.read_volume(&writer, next.serial, 0, &mut dst)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::Unsupported
    );
    assert_eq!(dst, [0x55]);
    writer
        .attach_writer(next)
        .expect("unsupported volume spent the grant")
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

fn scripted_service(roots: RootCertStore, me: &Cred, alpn: &[u8]) -> tokio_rustls::TlsAcceptor {
    scripted_protocols(roots, me, &[alpn])
}
fn scripted_protocols(
    roots: RootCertStore,
    me: &Cred,
    alpns: &[&[u8]],
) -> tokio_rustls::TlsAcceptor {
    use std::sync::Arc;
    use tokio_rustls::{
        rustls::{self, server::WebPkiClientVerifier, ServerConfig},
        TlsAcceptor,
    };
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let auth = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .unwrap();
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_client_cert_verifier(auth)
        .with_single_cert(vec![me.cert.clone()], me.key.clone_key())
        .unwrap();
    cfg.alpn_protocols = alpns.iter().map(|p| p.to_vec()).collect();
    TlsAcceptor::from(Arc::new(cfg))
}
#[tokio::test]
async fn follower_stream_reuses_only_complete_correlated_append_replies() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (roots, creds, _) = credentials();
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
        filesystem: false,
        volume_bytes: 0,
        peer_cache_slots: None,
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
    let accept = scripted_service(roots, &creds[1], tidefs_pool_log::transport::ALPN);
    // A reachable, authenticated follower that consumes a complete request
    // but does not answer before the deadline is not a failed route.
    let delay = Duration::from_millis(150);
    let stalled = async {
        let (s, _) = l.accept().await.unwrap();
        let mut tls = accept.accept(s).await.unwrap();
        let mut request = [0; 84 + 48 + 17 + 1 + 1 + 1 + 4];
        tls.read_exact(&mut request).await.unwrap();
        assert_eq!(&request[request.len() - 4..], b"TEND");
        tokio::time::sleep(delay * 2).await;
    };
    let mut link = n.new_client(2, &LogNode::default()).await;
    let (_, timed) = timeout(
        Duration::from_secs(2),
        async {
            tokio::join!(
                stalled,
                link.append_entries(
                    AppendEntriesRequest {
                        vote: Vote::new_committed(1, 1),
                        prev_log_id: None,
                        entries: vec![],
                        leader_commit: None,
                    },
                    RPCOption::new(delay),
                )
            )
        },
    )
    .await
    .unwrap();
    assert!(matches!(timed, Err(openraft::errors::RPCError::Timeout(e))
        if e.action == openraft::RPCTypes::AppendEntries && e.id == 1 && e.target == 2 && e.timeout == delay));
    type Stream = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    async fn request(tls: &mut Stream) -> (u64, Vec<u8>) {
        // Independent framing, including an explicit end marker.
        let mut req = [0; 84 + 48 + 17 + 1 + 1 + 1 + 4];
        tls.read_exact(&mut req).await.unwrap();
        assert_eq!(&req[..4], b"TDRP");
        assert_eq!(&req[8..10], &0x0203u16.to_le_bytes());
        assert_eq!(&req[req.len() - 4..], b"TEND");
        let round = u64::from_le_bytes(req[60..68].try_into().unwrap());
        let mut reply = req[..132].to_vec();
        reply[8] = 4;
        reply[16..20].copy_from_slice(&50u32.to_le_bytes());
        reply[36] = 2;
        reply.extend([0, 0]);
        (round, reply)
    }
    async fn respond(tls: &mut Stream, mut reply: Vec<u8>, fault: u8) {
        if fault == 2 {
            reply[60] ^= 1;
        }
        if fault == 3 {
            reply.push(0);
        }
        if fault != 1 {
            reply.extend(b"TEND");
        }
        tls.write_all(&reply).await.unwrap();
        tls.flush().await.unwrap();
    }
    let scripted = async {
        let mut previous = 0;
        for (connections, fault) in [(1, 1), (1, 2), (1, 3), (2, 0)] {
            let (s, _) = l.accept().await.unwrap();
            let mut tls = accept.accept(s).await.unwrap();
            for _ in 0..connections {
                let (round, reply) = request(&mut tls).await;
                assert!(round > previous);
                previous = round;
                respond(&mut tls, reply, fault).await;
            }
            // Keep the clean stream open for the concurrent rounds below.
            if fault == 0 {
                return (tls, previous);
            }
            let _ = tls.shutdown().await;
        }
        unreachable!()
    };
    let calls = async {
        for ok in [false, false, false, true, true] {
            // OpenRaft's linearizable barriers can create new Links. They
            // must reuse the voter-level channel, not a particular Link.
            let mut link = n.new_client(2, &LogNode::default()).await;
            let ack = link
                .append_entries(
                    AppendEntriesRequest {
                        vote: Vote::new_committed(1, 1),
                        prev_log_id: None,
                        entries: vec![],
                        leader_commit: None,
                    },
                    RPCOption::new(Duration::from_secs(2)),
                )
                .await;
            assert_eq!(ack.is_ok(), ok);
        }
    };
    let ((mut first, previous), ()) = timeout(Duration::from_secs(10), async {
        tokio::join!(scripted, calls)
    })
    .await
    .unwrap();
    let mut a = n.new_client(2, &LogNode::default()).await;
    let mut b = n.new_client(2, &LogNode::default()).await;
    let request_msg = || AppendEntriesRequest {
        vote: Vote::new_committed(1, 1),
        prev_log_id: None,
        entries: vec![],
        leader_commit: None,
    };
    let opt = || RPCOption::new(Duration::from_secs(2));
    let warm = async {
        let (s, _) = l.accept().await.unwrap();
        let mut second = accept.accept(s).await.unwrap();
        let ((ra, pa), (rb, pb)) = tokio::join!(request(&mut first), request(&mut second));
        assert!(ra > previous && rb > previous && ra != rb);
        tokio::join!(respond(&mut first, pa, 0), respond(&mut second, pb, 0));
        (second, ra.max(rb))
    };
    let ((mut second, previous), x, y) = timeout(Duration::from_secs(4), async {
        tokio::join!(
            warm,
            a.append_entries(request_msg(), opt()),
            b.append_entries(request_msg(), opt()),
        )
    })
    .await
    .unwrap();
    assert!(x.is_ok() && y.is_ok(), "both warmed streams must complete");

    let serve_warm = async {
        let ((ra, pa), (rb, pb)) = tokio::join!(request(&mut first), request(&mut second));
        assert!(ra > previous && rb > previous && ra != rb);
        tokio::join!(respond(&mut first, pa, 0), respond(&mut second, pb, 0));
    };
    let server = async {
        tokio::select! {
            _ = l.accept() => panic!("a warmed heartbeat lane opened a replacement connection"),
            () = serve_warm => (),
        }
    };
    let ((), x, y) = timeout(Duration::from_secs(4), async {
        tokio::join!(
            server,
            a.append_entries(request_msg(), opt()),
            b.append_entries(request_msg(), opt()),
        )
    })
    .await
    .unwrap();
    assert!(x.is_ok() && y.is_ok(), "both calls need fresh correlated replies");
}

// Independent client encoder. Close the request normally, then abandon the
// response stream; no application receipt or release can come from this call.
async fn lose_write_reply(
    d: &Domain,
    target: (u64, &Peer),
    cred: (&RootCertStore, &Cred),
    grant: tidefs_delegation_rpc::GrantOffer,
    at: u64,
    bytes: &[u8],
) {
    let (id, peer) = target;
    let mut b = b"TDRP\x01\0\0\0\x01\x03\0\0".to_vec();
    b.extend(84u32.to_le_bytes());
    b.extend(((88 + bytes.len()) as u32).to_le_bytes());
    b.extend(d.pool);
    b.extend(grant.scope.holder);
    for n in [grant.scope.incarnation.get(), 17, 0, 1] {
        b.extend(n.to_le_bytes())
    }
    b.extend(d.dataset);
    for n in [id, peer.incarnation.get(), grant.serial.get(), 1] {
        b.extend(n.to_le_bytes())
    }
    b.extend(grant.view.root_digest);
    b.extend(at.to_le_bytes());
    b.extend(bytes);
    abandon(peer, cred, b"tidefs-write/1", &b).await;
}
// Independent encoder for a canonical acquire/queue/withdraw call. Fault
// drivers use it to hold EOF or discard the reply without changing the operand.
fn acquire_call(
    d: &Domain,
    scope: Scope,
    target: (u64, Nz),
    round: Nz,
    seq: Nz,
    op: u8,
) -> Vec<u8> {
    let (id, incarnation) = target;
    let mut b = b"TDRP\x01\0\0\0\x05\x03\0\0".to_vec();
    b.extend(84u32.to_le_bytes());
    b.extend(73u32.to_le_bytes());
    b.extend(scope.pool);
    b.extend(scope.holder);
    for n in [scope.incarnation.get(), round.get(), 0, 1] {
        b.extend(n.to_le_bytes())
    }
    b.extend(scope.dataset);
    for n in [id, incarnation.get(), seq.get()] {
        b.extend(n.to_le_bytes())
    }
    b.push(op);
    let mut h = blake3::Hasher::new_derive_key("TideFS authenticated voter volume domain");
    h.update(&d.root);
    h.update(&d.volume_bytes.to_le_bytes());
    b.extend(h.finalize().as_bytes());
    b
}
async fn lose_acquire_reply(
    d: &Domain,
    peer: &Peer,
    id: u64,
    cred: (&RootCertStore, &Cred),
    scope: Scope,
    seq: Nz,
    op: u8,
) {
    let b = acquire_call(
        d,
        scope,
        (id, peer.incarnation),
        Nz::new(81).unwrap(),
        seq,
        op,
    );
    abandon(peer, cred, b"tidefs-acquire/1", &b).await;
}
async fn abandon(peer: &Peer, cred: (&RootCertStore, &Cred), alpn: &[u8], b: &[u8]) {
    use tokio::io::AsyncWriteExt;
    let mut tls = test_stream(peer, cred, alpn).await.unwrap();
    tls.write_all(b).await.unwrap();
    tls.shutdown().await.unwrap();
}
async fn test_stream(
    peer: &Peer,
    cred: (&RootCertStore, &Cred),
    alpn: &[u8],
) -> std::io::Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>> {
    use tokio_rustls::{
        rustls::{self, ClientConfig},
        TlsConnector,
    };
    let (roots, c) = cred;
    let mut cfg = ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .unwrap()
    .with_root_certificates(roots.clone())
    .with_client_auth_cert(vec![c.cert.clone()], c.key.clone_key())
    .unwrap();
    cfg.alpn_protocols = vec![alpn.to_vec()];
    let tcp = tokio::net::TcpStream::connect(peer.addr).await?;
    let tls = TlsConnector::from(std::sync::Arc::new(cfg))
        .connect(peer.name.clone(), tcp)
        .await?;
    assert_eq!(tls.get_ref().1.peer_certificates().unwrap()[0], peer.leaf);
    Ok(tls)
}
// A barrier can refuse a read transiently (especially just after election).
// Retry only a reported lack of quorum, never a data, permission or gate error.
async fn read_majority(v: &Voter, h: &Holder, grant: Nz, at: u64, dst: &mut [u8]) -> [u8; 32] {
    let before = dst.to_vec();
    timeout(Duration::from_secs(5), async {
        loop {
            match v.read_volume(h, grant, at, dst).await {
                Ok(root) => return root,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert_eq!(dst, before);
                    sleep(Duration::from_millis(30)).await
                }
                Err(e) => panic!("read failed: {e}"),
            }
        }
    })
    .await
    .expect("read majority unavailable")
}
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn canonical_write_retry_recall_and_full_replay_keep_exact_bytes_and_result() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    use tidefs_delegation_rpc::authority::WriteStatus;
    let tmp = tempfile::tempdir().unwrap();
    let (d, seed) = canonical::seed(tmp.path(), [4; 16]);
    let members: [_; 3] = std::array::from_fn(|i| {
        let member = tmp.path().join(format!("member-{i}"));
        canonical::copy_member(&seed, &member);
        member
    });
    let (roots, c, ca) = credentials();
    use tidefs_pool_log::write_rpc::{Client, Enrollment, Server, TryGrant};
    let rpc_client = |peers: [Peer; 3], i: usize| {
        Client::new(
            d.clone(),
            peers,
            roots.clone(),
            vec![c[i].cert.clone()],
            c[i].key.clone_key(),
        )
        .unwrap()
    };
    let client = |i: usize| EnrolledHolder {
        scope: Scope {
            pool: d.pool,
            dataset: d.dataset,
            holder: [i as u8; 16],
            incarnation: Nz::MIN,
        },
        leaf: c[i].cert.clone(),
    };
    let roster = || {
        vec![3, 4, 9, 10]
            .into_iter()
            .map(|i| Enrollment {
                holder: client(i),
                maximum: if i == 3 { Access::Write } else { Access::Read },
            })
            .collect()
    };
    let open_nodes = |cold: bool| {
        let (d, tmp, roots, c, members) = (&d, &tmp, &roots, &c, &members);
        async move {
            let mut ls = vec![];
            for _ in 0..3 {
                ls.push(TcpListener::bind("127.0.0.1:0").await.unwrap())
            }
            let peers: [Peer; 3] = std::array::from_fn(|i| Peer {
                addr: ls[i].local_addr().unwrap(),
                name: "localhost".try_into().unwrap(),
                incarnation: Nz::MIN,
                leaf: c[i].cert.clone(),
            });
            let mut nodes = BTreeMap::new();
            let mut tasks = BTreeMap::new();
            let mut ingress = Vec::new();
            let mut write_peers = Vec::new();
            for i in 0..3 {
                let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
                write_peers.push(Peer {
                    addr: l.local_addr().unwrap(), name: "localhost".try_into().unwrap(),
                    incarnation: Nz::new(72 + i as u64).unwrap(), leaf: c[6 + i].cert.clone(),
                });
                ingress.push(l);
            }
            let write_peers: [Peer; 3] = write_peers.try_into().ok().unwrap();
            let roster = BlockRoster::new(d.clone(), peers, write_peers.clone(), roster(), None).unwrap();
            let mut services = BTreeMap::new();
            for (i, (l, listener)) in ls.into_iter().zip(ingress).enumerate() {
                let id = i as u64 + 1;
                let net = VoterNet::for_block(
                    &roster,
                    id,
                    roots.clone(),
                    vec![c[i].cert.clone()],
                    c[i].key.clone_key(),
                    None,
                )
                .unwrap();
                let path = tmp.path().join(format!("voter-{id}"));
                let v = Voter::open_canonical(
                    &path,
                    d.clone(),
                    id,
                    net.clone(),
                    |read_only| volume::open_member(tmp.path(), &members[i], read_only),
                    "vol".to_owned(),
                    !cold,
                    None,
                )
                .await
                .unwrap();
                let server = Server::for_block(
                    roster.clone(),
                    net.clone(),
                    id,
                    roots.clone(),
                    vec![c[6 + i].cert.clone()],
                    c[6 + i].key.clone_key(),
                )
                .unwrap();
                let node = v.clone();
                services.insert(id, tokio::spawn(server.serve(listener, node)));
                nodes.insert(id, v.clone());
                tasks.insert(id, tokio::spawn(async move { net.serve(l, v).await }));
            }
            (
                nodes,
                tasks,
                services,
                write_peers,
            )
        }
    };
    let (mut nodes, mut tasks, mut services, peers) = open_nodes(false).await;
    let client_rpc = rpc_client(peers.clone(), 3);
    nodes[&1].bootstrap().await.unwrap();
    let first = leader(&nodes).await;
    let v = &nodes[&first];
    let make_holder = |i| {
        Holder::start(
            tmp.path(),
            client(i).scope,
            roots.clone(),
            vec![c[i].cert.clone()],
            c[i].key.clone_key(),
        )
        .unwrap()
    };
    let w = make_holder(3);
    let r = make_holder(4);
    let read_client = rpc_client(peers.clone(), 4);
    let prev = v.metrics().last_log_index;
    assert!(read_client
        .try_acquire(first, &r, Access::Write, Nz::MIN)
        .await
        .is_err());
    let unlisted = make_holder(5);
    assert!(rpc_client(peers.clone(), 5)
        .try_acquire(first, &unlisted, Access::Read, Nz::MIN)
        .await
        .is_err());
    assert_eq!(v.metrics().last_log_index, prev);
    lose_acquire_reply(
        &d,
        &peers[first as usize - 1],
        first,
        (&roots, &c[3]),
        client(3).scope,
        Nz::MIN,
        2,
    )
    .await;
    let first_offer = timeout(Duration::from_secs(5), async {
        loop {
            if let Some(o) = v.inspect(|t| t.blockers().next()) {
                break o;
            }
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .expect("lost acquire response did not commit");
    // The test observer saw apply, but the holder has received no authority.
    assert!(w.begin(first_offer.serial, Access::Write).is_err());
    let after = v.metrics().last_log_index;
    let TryGrant::Granted(o) = client_rpc
        .try_acquire(first, &w, Access::Write, Nz::MIN)
        .await
        .unwrap()
    else {
        panic!("no writer")
    };
    assert_eq!(first_offer, o);
    assert_eq!(after, v.metrics().last_log_index);
    let prev = v.metrics().last_log_index;
    assert_eq!(
        client_rpc
            .try_acquire(first, &w, Access::Write, Nz::MIN)
            .await
            .unwrap(),
        TryGrant::Granted(o)
    );
    assert_eq!(
        client_rpc
            .try_acquire(first, &w, Access::Read, Nz::MIN)
            .await
            .unwrap(),
        TryGrant::Stale
    );
    assert_eq!(v.metrics().last_log_index, prev);
    assert_eq!(
        read_client
            .try_acquire(first, &r, Access::Read, Nz::MIN)
            .await
            .unwrap(),
        TryGrant::Busy
    );
    let at = holder_process::BLOCK * 4096;
    let expected = holder_process::expected_block();
    let bytes = &expected;
    let mut dst = [0x55; 4096];
    let init = read_majority(v, &w, o.serial, at, &mut dst).await;
    assert!(
        w.attach_writer(o).is_err(),
        "a completed voter read must count as a writer use"
    );
    assert_eq!(init, d.root);
    assert_eq!(dst, [0; 4096]);
    let mut op = d
        .prepare_write(&w, o.serial, Nz::MIN, init, at, bytes)
        .unwrap();
    let req = op.request().clone();
    let prev = v.metrics().last_log_index;
    // Same root CA, SAN and EKUs; only the enrolled holder may submit here.
    let other = rpc_client(peers.clone(), 4);
    assert!(other.write(first, &req).await.is_err());
    let mut misplaced = peers.clone();
    misplaced[first as usize - 1].leaf = c[5].cert.clone();
    assert!(rpc_client(misplaced, 3).write(first, &req).await.is_err());
    let mut stale = peers.clone();
    stale[first as usize - 1].incarnation = Nz::MIN;
    assert!(rpc_client(stale, 3).write(first, &req).await.is_err());
    assert_eq!(v.metrics().last_log_index, prev);
    lose_write_reply(
        &d,
        (first, &peers[first as usize - 1]),
        (&roots, &c[3]),
        o,
        at,
        bytes,
    )
    .await;
    let committed = prev.unwrap() + 1;
    timeout(Duration::from_secs(5), async {
        while v
            .metrics()
            .last_applied
            .is_none_or(|id| id.index < committed)
        {
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .expect("dropped reply must not cancel submitted write");
    // The test observed apply, but the client has no receipt. Keep the writer pinned.
    assert!(v.read_volume(&w, o.serial, at, &mut dst).await.is_err());
    assert!(d
        .prepare_write(&w, o.serial, Nz::new(2).unwrap(), init, 0, &[0x61; 4096])
        .is_err());
    let service = services.remove(&first).unwrap();
    service.abort();
    let _ = service.await;
    let task = tasks.remove(&first).unwrap();
    task.abort();
    let _ = task.await;
    nodes.remove(&first).unwrap().stop().await.unwrap();
    let live = leader(&nodes).await;
    let v = &nodes[&live];
    let prev = v.metrics().last_log_index;
    assert_eq!(
        client_rpc
            .try_acquire(live, &w, Access::Write, Nz::MIN)
            .await
            .unwrap(),
        TryGrant::Granted(o)
    );
    assert_eq!(v.metrics().last_log_index, prev);
    let again = client_rpc.write(live, &req).await.unwrap();
    let written = op.resolve(&again).unwrap();
    assert_eq!(
        (written.index.get(), written.status, written.count),
        (committed, WriteStatus::Written, bytes.len() as u32)
    );
    assert_ne!(written.root, init);
    assert_eq!(
        read_majority(v, &w, o.serial, at, &mut dst).await,
        written.root
    );
    assert_eq!(dst, expected);
    let mut conflict = d
        .prepare_write(&w, o.serial, Nz::MIN, written.root, at, &[0x31; 4096])
        .unwrap();
    assert!(conflict.resolve(&again).is_err());
    let resp = client_rpc.write(live, conflict.request()).await.unwrap();
    assert_eq!(
        conflict.resolve(&resp).unwrap().status,
        WriteStatus::Conflict
    );
    let mut wrong = d
        .prepare_write(&w, o.serial, Nz::new(2).unwrap(), init, 0, &[0x32; 4096])
        .unwrap();
    let resp = client_rpc.write(live, wrong.request()).await.unwrap();
    assert_eq!(wrong.resolve(&resp).unwrap().status, WriteStatus::WrongRoot);
    let mut late = d
        .prepare_write(
            &w,
            o.serial,
            Nz::new(3).unwrap(),
            written.root,
            at,
            &[0x33; 4096],
        )
        .unwrap();
    let close = v.inspect(|t| t.recall(o).unwrap());
    assert_eq!(v.propose(&close).await.unwrap().1, Decision::Recalling);
    let p = v.inspect(|t| t.pending(o.scope, o.serial).unwrap());
    assert!(w.recall(&p.recall).unwrap().is_none());
    let resp = client_rpc.write(live, late.request()).await.unwrap();
    let refused = late.resolve(&resp).unwrap();
    assert_eq!((refused.status, refused.count), (WriteStatus::Closed, 0));
    assert_eq!(
        client_rpc.write(live, &req).await.unwrap().outcome(),
        written
    );
    let permit = w.recall(&p.recall).unwrap().unwrap();
    let end = std::time::Instant::now() + Duration::from_secs(3);
    let rx =
        ReturnReceiver::new(roots.clone(), vec![c[5].cert.clone()], c[5].key.clone_key()).unwrap();
    let leaf = &c[5].cert;
    let release = tokio::task::block_in_place(|| {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let tx = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        std::thread::scope(|t| {
            let job = t.spawn(|| permit.send(tx, "localhost".try_into().unwrap(), leaf, end));
            let q = rx.receive(s, &p, end).unwrap();
            job.join().unwrap().unwrap();
            v.inspect(|t| t.propose_return(&q).unwrap())
        })
    });
    assert_eq!(v.propose(&release).await.unwrap().1, Decision::Released);
    for (_, t) in services {
        t.abort();
        let _ = t.await;
    }
    for (_, t) in tasks {
        t.abort();
        let _ = t.await;
    }
    for (_, v) in nodes {
        v.stop().await.unwrap()
    }
    let (nodes, tasks, mut services, peers) = open_nodes(true).await;
    let cold = leader(&nodes).await;
    let v = &nodes[&cold];
    let prev = v.metrics().last_log_index;
    let other = rpc_client(peers.clone(), 4);
    let client_rpc = rpc_client(peers.clone(), 3);
    assert!(other.write(cold, &req).await.is_err());
    assert!(client_rpc.write(cold, conflict.request()).await.is_err());
    assert_eq!(
        client_rpc.write(cold, &req).await.unwrap().outcome(),
        written
    );
    assert_eq!(
        client_rpc
            .write(cold, late.request())
            .await
            .unwrap()
            .outcome(),
        refused
    );
    assert_eq!(
        v.metrics().last_log_index,
        prev,
        "history lookup must not append"
    );
    assert_eq!(
        client_rpc
            .try_acquire(cold, &w, Access::Write, Nz::MIN)
            .await
            .unwrap(),
        TryGrant::Stale
    );
    assert_eq!(
        other
            .try_acquire(cold, &r, Access::Read, Nz::MIN)
            .await
            .unwrap(),
        TryGrant::Busy
    );
    assert_eq!(v.metrics().last_log_index, prev);
    // No holder gate, map, keys for other identities, or voter handle crosses
    // this process boundary. Child exit is not evidence that a grant returned.
    let private = tempfile::tempdir().unwrap();
    holder_process::run(private.path(), &d, cold, &peers, &ca, &c[10]);
    let stranded = v.inspect(|t| t.blockers().collect::<Vec<_>>());
    assert_eq!(stranded.len(), 1);
    assert_eq!(stranded[0].scope, client(10).scope);
    assert_eq!(
        client_rpc
            .try_acquire(cold, &w, Access::Write, Nz::new(2).unwrap())
            .await
            .unwrap(),
        TryGrant::Busy
    );
    let TryGrant::Granted(ro) = other
        .try_acquire(cold, &r, Access::Read, Nz::new(2).unwrap())
        .await
        .unwrap()
    else {
        panic!("reader")
    };
    assert_eq!(ro.view.root_digest, written.root);
    assert!(d
        .prepare_write(&r, ro.serial, Nz::MIN, written.root, 0, &[0x34; 4096])
        .is_err());
    use holder_process::BLOCK;
    use tidefs_canonical_frame::{encode_into, FRAME_BYTES, MAX_PAYLOAD};
    use tidefs_delegation_rpc::{CacheReadError, VolumeCache};
    let cache = VolumeCache::default();
    let late_cache = VolumeCache::default();
    // Wrong client instance may not borrow another holder's pin.
    assert!(client_rpc
        .canonical_block_witness(cold, &r, ro, BLOCK)
        .await
        .is_err());
    let refs = other
        .canonical_block_witness(cold, &r, ro, BLOCK)
        .await
        .unwrap();
    let hole = other
        .canonical_block_witness(cold, &r, ro, BLOCK + 1)
        .await
        .unwrap();
    for (part, bytes) in hole.into_iter().zip([0; 4096].chunks(MAX_PAYLOAD)) {
        assert_eq!(
            encode_into(part.key, bytes, &mut [0; FRAME_BYTES]),
            Ok(part)
        );
    }
    // Inject known payload at the cache's fragment boundary; the quorum
    // witness must match each byte. The installed ublk test covers the actual
    // RDMA transport and confirms cached reads still require fresh control.
    let fill = |reference: tidefs_canonical_frame::FrameRef, dst: &mut [u8]| {
        let part = (reference.key.ordinal - 2 * BLOCK) as usize;
        let bytes = expected.chunks(MAX_PAYLOAD).nth(part).unwrap();
        dst.copy_from_slice(bytes);
        Ok::<(), CacheReadError>(())
    };
    dst.fill(0x55);
    cache
        .prepare_witnessed_block(&r, ro, refs, fill)
        .unwrap()
        .publish(&mut dst)
        .unwrap();
    assert_eq!(dst, expected);
    // Keep an actual verified fill private until after recall.
    let delayed = late_cache
        .prepare_witnessed_block(&r, ro, refs, fill)
        .unwrap();
    let second = make_holder(9);
    let second_client = rpc_client(peers.clone(), 9);
    let TryGrant::Granted(second_offer) = second_client
        .try_acquire(cold, &second, Access::Read, Nz::MIN)
        .await
        .unwrap()
    else {
        panic!("second reader")
    };
    let pair = v.read_pair(ro, second_offer).await.unwrap();
    assert_eq!((pair.source().0, pair.sink().0), (ro, second_offer));
    let second_refs = second_client
        .canonical_block_witness(cold, &second, second_offer, BLOCK)
        .await
        .unwrap();
    assert_eq!(second_refs, refs);
    let no_fetch = |_, _: &mut [u8]| -> Result<(), CacheReadError> {
        panic!("expected a hit on verified shared frames")
    };
    // Both readers have independent witness checks and pins on shared bytes.
    let staged_first = cache
        .prepare_witnessed_block(&r, ro, refs, no_fetch)
        .unwrap();
    let staged_second = cache
        .prepare_witnessed_block(&second, second_offer, second_refs, no_fetch)
        .unwrap();
    let close = v.inspect(|t| t.recall(ro).unwrap());
    assert_eq!(v.propose(&close).await.unwrap().1, Decision::Recalling);
    assert!(
        matches!(v.read_pair(ro,second_offer).await,Err(e) if e.kind()==std::io::ErrorKind::PermissionDenied)
    );
    let p = v.inspect(|t| t.pending(ro.scope, ro.serial).unwrap());
    assert!(r.recall(&p.recall).unwrap().is_none());
    dst.fill(0x55);
    assert!(delayed.publish(&mut dst).is_err());
    assert_eq!(dst, [0x55; 4096]);
    assert!(
        r.recall(&p.recall).unwrap().is_none(),
        "staged cache hit still pins the returning reader"
    );
    assert!(staged_first.publish(&mut dst).is_err());
    assert_eq!(dst, [0x55; 4096]);
    assert!(r.recall(&p.recall).unwrap().is_some());
    assert!(other
        .canonical_block_witness(cold, &r, ro, BLOCK)
        .await
        .is_err());
    let second_refs = second_client
        .canonical_block_witness(cold, &second, second_offer, BLOCK)
        .await
        .unwrap();
    let mut misses = 0;
    drop(
        late_cache
            .prepare_witnessed_block(&second, second_offer, second_refs, |reference, dst| {
                misses += 1;
                fill(reference, dst)
            })
            .unwrap(),
    );
    assert_eq!(misses, 2, "recalled private fill populated the cache");
    staged_second
        .publish(&mut dst)
        .expect("recall of a different reader invalidated a staged hit");
    assert_eq!(dst, expected);
    dst.fill(0x55);
    cache
        .prepare_witnessed_block(&second, second_offer, second_refs, no_fetch)
        .unwrap()
        .publish(&mut dst)
        .expect("surviving reader lost the shared verified frames");
    assert_eq!(dst, expected);
    let socket = services.remove(&cold).unwrap();
    socket.abort();
    let _ = socket.await;
    assert!(second_client
        .canonical_block_witness(cold, &second, second_offer, BLOCK)
        .await
        .is_err());
    for (_, t) in services {
        t.abort();
        let _ = t.await;
    }
    for (_, t) in tasks {
        t.abort();
        let _ = t.await;
    }
    for (_, v) in nodes {
        v.stop().await.unwrap()
    }
}

#[tokio::test]
async fn cancelling_writer_read_drains_only_its_pin_and_late_reply_cannot_publish() {
    use tidefs_delegation_rpc::{BoundView, GrantOffer, Recall, VOLUME_BLOCK_BYTES as BLOCK};
    use tidefs_pool_log::write_rpc::{Client, WRITER_READ_ALPN};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let d = Domain {
        pool: [61; 16],
        dataset: [62; 16],
        root: [63; 32],
        filesystem: false,
        volume_bytes: 64 << 20,
        peer_cache_slots: None,
    };
    let (roots, c, _) = credentials();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peers = std::array::from_fn(|i| Peer {
        addr: if i == 0 {
            l.local_addr().unwrap()
        } else {
            std::net::SocketAddr::from(([127, 0, 0, 1], i as u16))
        },
        name: "localhost".try_into().unwrap(),
        incarnation: Nz::MIN,
        leaf: c[i].cert.clone(),
    });
    let scope = Scope {
        pool: d.pool,
        dataset: d.dataset,
        holder: [63; 16],
        incarnation: Nz::MIN,
    };
    let h = Holder::start(
        dir.path(),
        scope,
        roots.clone(),
        vec![c[3].cert.clone()],
        c[3].key.clone_key(),
    )
    .unwrap();
    let client = Client::new(
        d.clone(),
        peers,
        roots.clone(),
        vec![c[3].cert.clone()],
        c[3].key.clone_key(),
    )
    .unwrap();
    let server = scripted_service(roots, &c[0], WRITER_READ_ALPN);
    let offer = GrantOffer {
        scope,
        serial: Nz::MIN,
        mode: Access::Write,
        view: BoundView {
            applied_index: Nz::MIN,
            root_digest: d.root,
        },
    };
    h.offer(offer).unwrap();
    let mut dst = [0x55; BLOCK];
    for cancel in [true, false] {
        let mut op = Box::pin(client.read_writer(1, &h, Nz::MIN, d.root, 0, &mut dst));
        let accepted = async {
            let (tcp, _) = l.accept().await.unwrap();
            let mut s = server.accept(tcp).await.unwrap();
            let mut req = vec![];
            s.read_to_end(&mut req).await.unwrap();
            (s, req)
        };
        let (mut s, req) = tokio::select! {r=accepted=>r,r=&mut op=>panic!("reader finished before a reply: {r:?}")};
        assert_eq!(req.len(), 168);
        assert_eq!(&req[8..10], &0x0307u16.to_le_bytes());
        assert_eq!(&req[164..], &(BLOCK as u32).to_le_bytes());
        assert!(h.begin(Nz::MIN, Access::Write).is_err());
        if cancel {
            drop(op);
            assert_eq!(dst, [0x55; BLOCK]);
            assert!(
                client.attach_block_queue(&h, offer).is_err(),
                "cancelled admitted read restored an unused grant"
            );
            h.begin(Nz::MIN, Access::Write).unwrap().complete().unwrap();
            continue;
        }
        let recall = Recall {
            scope,
            grant: Nz::MIN,
            term: Nz::MIN,
            config: Nz::MIN,
            correlation: Nz::MIN,
        };
        assert!(h.recall(&recall).unwrap().is_none());
        let mut digest = blake3::Hasher::new();
        digest.update(b"TIDEFS:WRITER-READ:v1\0");
        digest.update(&req);
        let mut reply = req[..84].to_vec();
        reply[8..10].copy_from_slice(&0x0308u16.to_le_bytes());
        reply[16..20].copy_from_slice(&((32 + BLOCK) as u32).to_le_bytes());
        reply[36..52].copy_from_slice(&1u128.to_le_bytes());
        reply.extend(digest.finalize().as_bytes());
        reply.extend([0x42; BLOCK]);
        s.write_all(&reply).await.unwrap();
        s.shutdown().await.unwrap();
        assert_eq!(
            op.await.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(dst, [0x55; BLOCK]);
        assert!(h.recall(&recall).unwrap().is_some());
    }
}

#[path = "socket_quorum/worker_io.rs"]
mod worker_io;

#[path = "support/volume.rs"]
mod volume;

#[path = "socket_quorum/canonical.rs"]
mod canonical;

#[path = "socket_quorum/filesystem.rs"]
mod filesystem;
