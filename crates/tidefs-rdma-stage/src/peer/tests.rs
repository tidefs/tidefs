// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::tests::Fixture;
use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::{
    net::TcpListener,
    sync::{Arc, Mutex},
};
use tidefs_canonical_frame::DatasetId;
use tidefs_delegation_rpc::{
    authority::{Decision, EnrolledHolder, LogPosition, Reservations},
    Access, Recall, Scope,
};
fn nz(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}
fn route(n: u8) -> Route {
    Route {
        gid: [n; 16],
        qpn: n.into(),
        psn: 30 + n as u32,
    }
}
// Fixed v1 vectors, not a second copy of the encoder. Source and sink
// have distinct serials, applied indices, identities and certificate bytes.
#[test]
fn frame_context_matches_v1_in_both_directions() {
    use tidefs_canonical_frame::{FrameKey, FrameRef, Kind, ObjectId};
    let mut rows = Reservations::from_genesis([3; 16], [4; 16]);
    let pos = |index| LogPosition {
        index: nz(index),
        term: nz(1),
        config: nz(1),
    };
    rows.apply_committed(pos(1), [5; 32], None).unwrap();
    let [a, b] = [1u8, 2].map(|i| {
        let scope = Scope {
            pool: [3; 16],
            dataset: [4; 16],
            holder: [i; 16],
            incarnation: nz(0x109 + u64::from(i)),
        };
        let cmd = rows
            .acquire(
                EnrolledHolder {
                    scope,
                    leaf: vec![8, i].into(),
                },
                Access::Read,
            )
            .unwrap();
        let Decision::Offered(o) = rows
            .apply_committed(pos(u64::from(i) + 1), [5; 32], Some(&cmd))
            .unwrap()
        else {
            panic!("expected a reader")
        };
        o
    });
    let frame = FrameRef {
        key: FrameKey {
            kind: Kind::Data,
            dataset: DatasetId([4; 16]),
            object: ObjectId([7; 16]),
            ordinal: 0x102,
            version: 1,
        },
        payload_len: 1,
        digest: [6; 32],
    };
    assert_eq!(
        context(&rows.read_pair(a, b).unwrap(), frame),
        [
            0xc6, 0x7f, 0xaf, 0xb1, 0xcd, 0xaa, 0x56, 0x5b, 0xa3, 0x19, 0xaf, 0x0b, 0x87, 0x56,
            0x6b, 0x0a, 0xac, 0x11, 0x01, 0x41, 0x08, 0x32, 0xfa, 0xee, 0xce, 0x46, 0x3c, 0xba,
            0xd5, 0x7c, 0xc4, 0xc1
        ]
    );
    assert_eq!(
        context(&rows.read_pair(b, a).unwrap(), frame),
        [
            0x41, 0x07, 0x28, 0xa1, 0x72, 0xc9, 0x92, 0xa5, 0x70, 0xda, 0x34, 0x7c, 0x7f, 0xef,
            0xbc, 0x87, 0x61, 0x63, 0x85, 0xb4, 0x04, 0x84, 0x00, 0xf4, 0x7d, 0xb0, 0x63, 0x4d,
            0x9b, 0xe4, 0x15, 0x6c
        ]
    );
}
#[derive(Default)]
struct State {
    received: bool,
    fail_send: bool,
    cut_ready: Option<TcpStream>,
    flush_requested: bool,
    deliver_flush: bool,
    posts: u8,
    connected: u8,
    sealed: Option<[u8; FRAME_BYTES]>,
}
// Deliberately reuse routes across sessions. Only the authenticated exporter
// changes. No verbs or network transfer is simulated as hardware evidence.
struct Script {
    role: Role,
    bus: Arc<Mutex<State>>,
}
impl Idle for Script {
    fn route(&self) -> Route {
        route(if self.role == Role::Source { 1 } else { 2 })
    }
    fn connect(&mut self, remote: Route) -> io::Result<()> {
        assert_eq!(remote, route(if self.role == Role::Source { 2 } else { 1 }));
        self.bus.lock().unwrap().connected += 1;
        Ok(())
    }
}
impl Port for Script {
    fn qp(&self) -> u32 {
        self.route().qpn
    }
    fn post(&mut self, id: u64, src: Option<&[u8; FRAME_BYTES]>) -> io::Result<()> {
        let mut b = self.bus.lock().unwrap();
        assert_eq!(id, 1);
        if let Some(bytes) = src {
            assert!(b.received);
            b.sealed = Some(*bytes)
        } else {
            b.received = true;
            if let Some(s) = b.cut_ready.take() {
                // The receive is definitely posted. Only the TLS write side is lost.
                s.shutdown(std::net::Shutdown::Write)?;
            }
        }
        b.posts += 1;
        if src.is_some() && b.fail_send {
            return Err(io::Error::other("provider posted SEND, then reported an error"));
        }
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        let mut b = self.bus.lock().unwrap();
        assert!(self.role == Role::Sink && b.received && !b.flush_requested);
        b.flush_requested = true;
        Ok(())
    }
    fn poll(&mut self) -> io::Result<Option<Completion>> {
        let b = self.bus.lock().unwrap();
        if b.deliver_flush {
            assert!(b.flush_requested);
            return Ok(Some(Completion {
                id: 1,
                qp: self.qp(),
                kind: CompletionKind::Flushed,
                len: 0,
            }));
        }
        Ok(b.sealed.map(|_| Completion {
            id: 1,
            qp: self.qp(),
            kind: CompletionKind::Success(if self.role == Role::Source {
                Op::Send
            } else {
                Op::Recv
            }),
            len: 4096,
        }))
    }
    fn copy(&self, out: &mut [u8; FRAME_BYTES]) {
        *out = self.bus.lock().unwrap().sealed.unwrap()
    }
    fn quarantine(&mut self) {}
}
#[test]
fn one_frame_tls_binds_both_readers_route_and_session() {
    exercise(false, None)
}
#[cfg(feature = "verbs")]
#[test]
#[ignore = "requires active Ethernet verbs device; does not fall back to a script"]
fn native_authenticated_queues_deliver_one_frame() {
    exercise(true, None)
}
#[test]
fn prepared_send_cannot_post_after_source_observes_recall() {
    exercise(false, Some(false))
}
#[test]
fn uncertain_send_keeps_source_pinned() {
    exercise(false, Some(true))
}
fn readers(
    dir: &std::path::Path,
    map: &VolumeProjection<'_>,
) -> (
    Reservations,
    [(Holder, Identity, tidefs_delegation_rpc::GrantOffer); 3],
) {
    let ca_key = KeyPair::generate().unwrap();
    let mut cp = CertificateParams::default();
    cp.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = cp.self_signed(&ca_key).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let mut rows = Reservations::from_genesis(map.pool(), map.dataset().0);
    let mut participant = |n: u8| {
        let k = KeyPair::generate().unwrap();
        let cert = CertificateParams::new(vec!["localhost".into()])
            .unwrap()
            .signed_by(&k, &ca, &ca_key)
            .unwrap()
            .der()
            .clone();
        let key: rustls::pki_types::PrivateKeyDer<'static> =
            PrivatePkcs8KeyDer::from(k.serialize_der()).into();
        let scope = Scope {
            pool: map.pool(),
            dataset: map.dataset().0,
            holder: [n; 16],
            incarnation: nz(1),
        };
        let h = Holder::start(
            dir,
            scope,
            roots.clone(),
            vec![cert.clone()],
            key.clone_key(),
        )
        .unwrap();
        let id = Identity::new(roots.clone(), vec![cert.clone()], key).unwrap();
        let c = rows
            .acquire(EnrolledHolder { scope, leaf: cert }, Access::Read)
            .unwrap();
        let Decision::Offered(o) = rows
            .apply_committed(
                LogPosition {
                    index: nz(n.into()),
                    term: nz(1),
                    config: nz(1),
                },
                map.digest(),
                Some(&c),
            )
            .unwrap()
        else {
            panic!("read grant")
        };
        h.offer(o).unwrap();
        (h, id, o)
    };
    let readers = [1, 2, 3].map(&mut participant);
    (rows, readers)
}

#[test]
fn frame_admission_precedes_provider_open() {
    let f = Fixture::new();
    let recovered = f.reader.recover_pool(0).unwrap();
    let map = recovered.volume_projection(DatasetId([2; 16])).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (rows, [(source, _, a), (sink, _, b), (foreign, _, _)]) = readers(dir.path(), &map);
    let pair = rows.read_pair(a, b).unwrap();
    let gids = [route(2).gid, route(1).gid];
    let never = || -> io::Result<Option<Script>> { panic!("provider opened for refused setup") };
    for (h, configured, ordinal) in [
        (&foreign, gids, 0),
        (&sink, gids, 1),
        (&sink, [gids[0], [0xff; 16]], 0),
    ] {
        assert!(Setup::new(never, h, &pair, Role::Sink, configured, &map, ordinal).is_err());
    }
    let cache = tidefs_delegation_rpc::VolumeCache::default();
    assert!(Setup::with_frame(
        never,
        &source,
        &pair,
        Role::Source,
        [gids[1], gids[0]],
        |grant| FrameUse::begin_inline(&source, grant, &cache, 0)
    )
    .is_err());
    let recall = |o: tidefs_delegation_rpc::GrantOffer| Recall {
        scope: o.scope,
        grant: o.serial,
        term: nz(1),
        config: nz(1),
        correlation: nz(9),
    };
    assert!(
        source.recall(&recall(a)).unwrap().is_some(),
        "absent map stranded a source pin"
    );
    // Recall races setup after the frame is admitted. No provider work has
    // been posted, so a failed allocation must release this use without a CQE.
    let begin = |grant| FrameUse::begin(&sink, grant, &map, 0);
    assert!(
        Setup::<Script>::with_frame(|| Ok(None), &sink, &pair, Role::Sink, gids, begin)
            .unwrap()
            .is_none()
    );
    // The provider may independently return EAGAIN. It must not be reduced
    // to the no-slot outcome, even though both look like WouldBlock to a
    // caller that requires an endpoint.
    let fail_open = || -> io::Result<Option<Script>> {
        assert!(
            sink.recall(&recall(b)).unwrap().is_none(),
            "opening without the frame pinned"
        );
        Err(io::Error::from(io::ErrorKind::WouldBlock))
    };
    assert_eq!(
        Setup::with_frame(fail_open, &sink, &pair, Role::Sink, gids, begin)
            .err()
            .unwrap()
            .kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(
        sink.recall(&recall(b)).unwrap().is_some(),
        "failed idle setup stranded the pin"
    );
    assert!(Setup::new(never, &sink, &pair, Role::Sink, gids, &map, 0).is_err());
}

#[cfg(feature = "verbs")]
#[test]
#[ignore = "requires an isolated verbs provider; run without competing endpoint tests"]
fn full_endpoint_budget_does_not_mask_frame_refusals() {
    let f = Fixture::new();
    let recovered = f.reader.recover_pool(0).unwrap();
    let map = recovered.volume_projection(DatasetId([2; 16])).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (rows, [(source, _, a), (sink, _, b), (foreign, _, _)]) = readers(dir.path(), &map);
    let pair = rows.read_pair(a, b).unwrap();
    let mut ports: Vec<_> = (0..16)
        .map(|_| crate::native::Native::try_for_peer().unwrap().unwrap())
        .collect();
    let gids = [ports[0].route().gid; 2];
    let open = |h, ord| Endpoint::open(h, &pair, Role::Source, gids, &map, ord);
    assert_eq!(
        open(&source, 0).err().unwrap().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(
        open(&foreign, 0).err().unwrap().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(open(&source, 1).err().unwrap().kind(), io::ErrorKind::Other);
    let cache = tidefs_delegation_rpc::VolumeCache::default();
    assert_eq!(
        Endpoint::open_inline(&sink, &pair, Role::Sink, gids, &cache, 0)
            .err()
            .unwrap()
            .kind(),
        io::ErrorKind::Other
    );
    // Free exactly one slot. The same valid request can now allocate, and its
    // idle endpoint alone holds the pin until drop (no work was posted).
    drop(ports.pop().unwrap());
    let ep = open(&source, 0).unwrap();
    let recall = Recall {
        scope: a.scope,
        grant: a.serial,
        term: nz(1),
        config: nz(1),
        correlation: nz(9),
    };
    assert!(source.recall(&recall).unwrap().is_none());
    assert_eq!(open(&source, 0).err().unwrap().kind(), io::ErrorKind::Other);
    drop(ep);
    assert!(source.recall(&recall).unwrap().is_some());
}

fn exercise(native: bool, post_fault: Option<bool>) {
    let f = Fixture::new();
    let recovered = f.reader.recover_pool(0).unwrap();
    let map = recovered.volume_projection(DatasetId([2; 16])).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (mut rows, [(a, aid, ao), (b, bid, bo), (_, foreign, _)]) = readers(dir.path(), &map);
    let pair = rows.read_pair(ao, bo).unwrap();
    assert!(rows.read_pair(ao, ao).is_none());
    let recall = Recall {
        scope: bo.scope,
        grant: bo.serial,
        term: nz(1),
        config: nz(1),
        correlation: nz(9),
    };
    if let Some(fail_send) = post_fault {
        let bus = Arc::new(Mutex::new(State::default()));
        let idle = |role| Script {
            role,
            bus: bus.clone(),
        };
        let s = Setup::new(
            || Ok(Some(idle(Role::Source))),
            &a,
            &pair,
            Role::Source,
            [route(1).gid, route(2).gid],
            &map,
            0,
        )
        .unwrap();
        let r = Setup::new(
            || Ok(Some(idle(Role::Sink))),
            &b,
            &pair,
            Role::Sink,
            [route(2).gid, route(1).gid],
            &map,
            0,
        )
        .unwrap();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let sock = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (accepted, _) = l.accept().unwrap();
        std::thread::scope(|t| {
            let tx = t.spawn(|| {
                let mut link = aid.server(accepted, bid.leaf()).unwrap();
                let call = link.read().unwrap();
                let prepared = s.prepare_on(link, call, &f.bytes).unwrap();
                let close = Recall {
                    scope: ao.scope,
                    grant: ao.serial,
                    ..recall
                };
                if fail_send {
                    bus.lock().unwrap().fail_send = true;
                    assert!(matches!(prepared.post(), Err(SendError::Uncertain(_))));
                    assert!(a.recall(&close).unwrap().is_none());
                } else {
                    assert!(a.recall(&close).unwrap().is_none());
                    assert!(matches!(prepared.post(), Err(SendError::NotPosted(_))));
                    assert!(a.recall(&close).unwrap().is_some());
                }
            });
            let mut rx = r.sink(&bid, sock, "localhost".try_into().unwrap()).unwrap();
            tx.join().unwrap();
            assert_eq!(bus.lock().unwrap().posts, 1 + u8::from(fail_send));
            if fail_send {
                // The provider touched its staging and still gave an error.
                // The source can neither repost nor report a drained grant.
                assert!(bus.lock().unwrap().sealed.is_some());
                return;
            }
            let mut dst = [0x55; 32];
            assert_eq!(rx.poll(&mut dst).unwrap(), Progress::Pending);
            assert_eq!(dst, [0x55; 32]);
            drop(rx);
            assert!(
                b.recall(&recall).unwrap().is_none(),
                "abandoning an unmatched receive released the grant"
            );
        });
        return;
    }
    if native {
        #[cfg(feature = "verbs")]
        {
            // Single-host device qualification only. Discover the local GID
            // independently, never adopt it from the peer's socket bytes.
            let gid = crate::native::Native::try_for_peer()
                .unwrap()
                .expect("active native Ethernet provider required (no fallback)")
                .route()
                .gid;
            for recalled in [false, true] {
                let l = TcpListener::bind("127.0.0.1:0").unwrap();
                let sock = TcpStream::connect(l.local_addr().unwrap()).unwrap();
                let (accepted, _) = l.accept().unwrap();
                let expected = map.chunk(0).unwrap().unwrap().read_verified().unwrap();
                std::thread::scope(|t| {
                    let worker = t.spawn(|| {
                        let ep =
                            Endpoint::open(&a, &pair, Role::Source, [gid, gid], &map, 0).unwrap();
                        let mut tx = ep.send(&aid, accepted, &f.bytes).unwrap();
                        let end = Instant::now() + Duration::from_secs(3);
                        loop {
                            match tx.poll(&mut []).unwrap() {
                                Progress::Sent => break,
                                Progress::Pending if Instant::now() < end => {
                                    std::thread::yield_now()
                                }
                                r => panic!("source did not complete: {r:?}"),
                            }
                        }
                    });
                    let ep = Endpoint::open(&b, &pair, Role::Sink, [gid, gid], &map, 0).unwrap();
                    let mut rx = ep
                        .receive(&bid, sock, "localhost".try_into().unwrap())
                        .unwrap();
                    // Let the sender reap its success first, but delay the sink's
                    // CQ poll. A remote send completion cannot retire this pin.
                    worker.join().unwrap();
                    if recalled {
                        assert!(b.recall(&recall).unwrap().is_none());
                    }
                    let mut out = vec![0xaa; expected.len()];
                    let end = Instant::now() + Duration::from_secs(3);
                    loop {
                        match rx.poll(&mut out) {
                            Ok(Progress::Published) if !recalled => break,
                            Err(Error::Read(CacheReadError::Gate(_))) if recalled => break,
                            Ok(Progress::Pending) if Instant::now() < end => {
                                std::thread::yield_now()
                            }
                            r => panic!("sink did not complete: {r:?}"),
                        }
                    }
                    if recalled {
                        assert!(out.iter().all(|&x| x == 0xaa));
                        assert!(b.recall(&recall).unwrap().is_some());
                    } else {
                        assert_eq!(out, expected);
                    }
                });
            }
            return;
        }
        #[cfg(not(feature = "verbs"))]
        panic!("native test built without verbs");
    }
    let mut saved = None;
    for case in [
        "wrong-gid",
        "foreign-leaf",
        "no-ready",
        "ready-cut",
        "success",
        "cross-session",
        "recall",
    ] {
        let bus = Arc::new(Mutex::new(State::default()));
        let idle = |role| Script {
            role,
            bus: bus.clone(),
        };
        let a = Setup::new(
            || Ok(Some(idle(Role::Source))),
            &a,
            &pair,
            Role::Source,
            [
                route(1).gid,
                if case == "wrong-gid" {
                    [3; 16]
                } else {
                    route(2).gid
                },
            ],
            &map,
            0,
        )
        .unwrap();
        let sink = Setup::new(
            || Ok(Some(idle(Role::Sink))),
            &b,
            &pair,
            Role::Sink,
            [route(2).gid, route(1).gid],
            &map,
            0,
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let sock = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        let bad = matches!(case, "wrong-gid" | "foreign-leaf" | "no-ready");
        if case == "ready-cut" {
            bus.lock().unwrap().cut_ready = Some(sock.try_clone().unwrap());
        }
        std::thread::scope(|t| {
            let tx = t.spawn(|| {
                let res = a.source(&aid, accepted, &f.bytes);
                if bad || case == "ready-cut" {
                    assert!(res.is_err())
                } else {
                    assert_eq!(res.unwrap().poll(&mut []).unwrap(), Progress::Sent)
                }
            });
            if case == "no-ready" {
                // The genuine sink accepts the descriptors, then abandons the
                // exchange before posting a receive. Setup alone is not Ready.
                let mut s = bid
                    .client(sock, "localhost".try_into().unwrap(), aid.leaf())
                    .unwrap();
                s.write(&header(1, sink.ctx, route(2))).unwrap();
                let _reply = s.read::<64>().unwrap();
                let _tag = s.read::<16>().unwrap();
                s.end().unwrap();
                s.close().unwrap();
                drop(sink);
            } else if case == "foreign-leaf" {
                assert!(foreign
                    .client(sock, "localhost".try_into().unwrap(), aid.leaf())
                    .and_then(|mut s| {
                        s.write(&[0; 64])?;
                        s.read::<64>()
                    })
                    .is_err());
                drop(sink)
            } else {
                let res = sink.sink(&bid, sock, "localhost".try_into().unwrap());
                if case == "ready-cut" {
                    let Err(error) = res else {
                        panic!("sink accepted a failed Ready write")
                    };
                    let (cause, drain) = error.into_parts();
                    assert_eq!(cause.kind(), io::ErrorKind::BrokenPipe);
                    let mut drain = drain.expect("lost CQ after confirmed receive post");
                    assert_eq!(
                        drain
                            .wait_until(Instant::now() + Duration::from_millis(1))
                            .unwrap_err()
                            .kind(),
                        io::ErrorKind::TimedOut
                    );
                    {
                        let mut b = bus.lock().unwrap();
                        assert!(b.flush_requested && b.sealed.is_none());
                        assert_eq!(b.posts, 1);
                        b.deliver_flush = true;
                    }
                    assert_eq!(drain.poll().unwrap(), Some(DiscardedReceive::Flushed));
                    assert!(drain.poll().is_err());
                } else if bad {
                    let Err(error) = res else {
                        panic!("sink accepted wrong route")
                    };
                    assert!(error.into_parts().1.is_none());
                } else {
                    let mut rx = res.unwrap();
                    tx.join().unwrap();
                    let sealed = bus.lock().unwrap().sealed.unwrap();
                    assert_ne!(sealed, f.bytes);
                    if case == "cross-session" {
                        assert_ne!(Some(sealed), saved);
                        bus.lock().unwrap().sealed = saved
                    }
                    if case == "recall" {
                        assert!(b.recall(&recall).unwrap().is_none())
                    }
                    let expected = map.chunk(0).unwrap().unwrap().read_verified().unwrap();
                    let mut dst = vec![0xaa; expected.len()];
                    let r = rx.poll(&mut dst);
                    if case == "success" {
                        assert_eq!(r.unwrap(), Progress::Published);
                        assert_eq!(dst, expected);
                        saved = Some(sealed)
                    } else {
                        assert!(r.is_err());
                        assert!(dst.iter().all(|&x| x == 0xaa))
                    }
                    assert!(rx.poll(&mut dst).is_err());
                    return;
                }
            }
            tx.join().unwrap()
        });
        if bad {
            let state = bus.lock().unwrap();
            assert_eq!(state.posts, 0);
            assert_eq!(state.connected, u8::from(case == "no-ready"));
        }
    }
    assert!(b.recall(&recall).unwrap().is_some());
    let close = rows.recall(bo).unwrap();
    rows.apply_committed(
        LogPosition {
            index: nz(4),
            term: nz(1),
            config: nz(1),
        },
        map.digest(),
        Some(&close),
    )
    .unwrap();
    assert!(rows.read_pair(ao, bo).is_none());
}
