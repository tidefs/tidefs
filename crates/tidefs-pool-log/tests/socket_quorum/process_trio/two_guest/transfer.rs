// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Guest A: all three voters, writer and source. Guest B: remote read holder.
use super::{
    super::{
        peer_cache::{acquire, poll, write_then_return},
        reader_process::retry,
    },
    *,
};
use std::net::{Ipv6Addr, TcpStream};
use tidefs_canonical_frame::MAX_PAYLOAD;
use tidefs_delegation_rpc::{
    authority::pairing::Lookup, CacheReadError, InlineLookup, VolumeCache,
};
use tidefs_pool_log::write_rpc::{QueueResult, RecallPoll};
use tidefs_rdma_stage::{
    peer::{Endpoint, Identity, Role},
    Error, Progress,
};
const ADDR: &str = "192.0.2.1:19101";
fn routes() -> [SocketAddr; 3] {
    std::array::from_fn(|i| ([192, 0, 2, 1], 19001 + i as u16).into())
}
fn gates() -> [[u8; 16]; 2] {
    let gs = ["TIDEFS_TEST_LOCAL_RC_GID", "TIDEFS_TEST_REMOTE_RC_GID"].map(|n| {
        std::env::var(n)
            .unwrap()
            .parse::<Ipv6Addr>()
            .unwrap()
            .octets()
    });
    assert_ne!(gs[0], gs[1]);
    gs
}
fn bundle() -> (fs::File, CertificateDer<'static>, RootCertStore) {
    let mut f = fs::File::open(std::env::var_os("TIDEFS_TEST_GUEST_BUNDLE").unwrap()).unwrap();
    let ca: CertificateDer = get(&mut f).into();
    let mut roots = RootCertStore::empty();
    roots.add(ca.clone()).unwrap();
    (f, ca, roots)
}
fn key(f: &mut fs::File) -> Cred {
    Cred {
        cert: get(f).into(),
        key: PrivatePkcs8KeyDer::from(get(f)).into(),
    }
}
fn ended(f: &mut fs::File) {
    assert_eq!(f.read(&mut [0]).unwrap(), 0)
}
fn holder(dir: &Path, scope: Scope, roots: &RootCertStore, c: &Cred) -> Holder {
    Holder::start(
        dir,
        scope,
        roots.clone(),
        vec![c.cert.clone()],
        c.key.clone_key(),
    )
    .unwrap()
}
fn identity(roots: &RootCertStore, c: &Cred) -> Identity {
    Identity::new(roots.clone(), vec![c.cert.clone()], c.key.clone_key()).unwrap()
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two isolated guests: source, writer and three voters"]
async fn source() {
    run_source(Mode::Scheduled).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "source for remote read-only Linux block device"]
async fn block_source() {
    run_source(Mode::Block).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two isolated guests: refuse empty and recalled source loads before reply"]
async fn cold_source() {
    run_source(Mode::Refuse).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "source and queued writer for recall midway through a remote direct read"]
async fn mid_read_source() {
    run_source(Mode::MidRead).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "return the live source's reader grant before a cold device read"]
async fn retired_source() {
    run_source(Mode::Retire).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two isolated guests: pause two owned voters while the frame source remains live"]
async fn minority_source() {
    run_source(Mode::Minority).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two private guests: close one authenticated frame demand before replying"]
async fn disconnected_peer_source() {
    run_source(Mode::Disconnect).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two private guests: withhold the SEND after authenticated receive-ready"]
async fn unsent_frame_source() {
    run_source(Mode::Unsent).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "temporarily close just the frame listener on the enrolled source"]
async fn refused_dial_source() {
    run_source(Mode::RefusedDial).await;
}
#[derive(Copy, Clone, PartialEq, Eq)]
enum Mode {
    Scheduled,
    Block,
    MidRead,
    Retire,
    Minority,
    RefusedDial,
    Disconnect,
    Unsent,
    Refuse,
}
async fn run_source(mode: Mode) {
    let wait_for_block = matches!(
        mode,
        Mode::Block
            | Mode::MidRead
            | Mode::Retire
            | Mode::RefusedDial
            | Mode::Minority
            | Mode::Disconnect
            | Mode::Unsent
    );
    let dir = tempfile::tempdir().unwrap();
    let (mut f, ca, roots) = bundle();
    let creds: [Cred; 8] = std::array::from_fn(|_| key(&mut f));
    let sink_leaf: CertificateDer = get(&mut f).into();
    let block = get(&mut f);
    assert_eq!(block.len(), 4096);
    ended(&mut f);
    let w = &creds[6];
    let me = &creds[7];
    let idn = identity(&roots, me);
    let trio = Trio::launch(
        dir.path(),
        1,
        &ca,
        &creds[..6],
        [&w.cert, &sink_leaf, &me.cert],
        false,
        routes(),
        None,
    );
    let wh = holder(dir.path(), scope(), &roots, w);
    let wc = trio.client(&roots, w);
    let (_, wo) = trio.writer(&wc, &wh).await;
    let mut reversed = block.clone();
    reversed.reverse();
    let root = if wait_for_block {
        let mut op = domain()
            .prepare_write(
                &wh,
                wo.serial,
                Nz::MIN,
                wo.view.root_digest,
                4096,
                &reversed,
            )
            .unwrap();
        let (_, ack) = retry(async |id| wc.write(id, op.request()).await).await;
        let first = op.resolve(&ack).unwrap();
        assert_eq!(first.status, WriteStatus::Written);
        let mut op = domain()
            .prepare_write(&wh, wo.serial, inc(2), first.root, 5 * 4096, &block)
            .unwrap();
        let (_, ack) = retry(async |id| wc.write(id, op.request()).await).await;
        let next = op.resolve(&ack).unwrap();
        assert_eq!(next.status, WriteStatus::Written);
        let (_, p) = retry(async |id| wc.prepare_return(id, &wh, wo.serial).await).await;
        let p = p.unwrap();
        retry(async |id| wc.finish_return(id, &p).await).await;
        next.root
    } else {
        write_then_return(&domain(), &wc, &wh, wo, 0, &block).await
    };
    let h = holder(dir.path(), second_scope(), &roots, me);
    let c = trio.client(&roots, me);
    let (id, o) = acquire(&c, &h, Nz::MIN).await;
    assert_eq!(o.view.root_digest, root);
    let cache = VolumeCache::default();
    if mode == Mode::MidRead {
        cache.set_frame_limit(1).unwrap();
    }
    if mode != Mode::Scheduled {
        c.prepare_read(id, &cache, &h, o.serial, 0, 0)
            .await
            .unwrap()
            .publish(&mut [])
            .unwrap();
    } else {
        let mut data = [0; 4096];
        c.prepare_read(id, &cache, &h, o.serial, 0, 4096)
            .await
            .unwrap()
            .publish(&mut data)
            .unwrap();
        assert_eq!(&data[..], block.as_slice());
    }
    let mut loads = vec![];
    let mut preferred = id;
    // A fixture signal schedules the writer, either after consumer exit or
    // between frame demands. It cannot grant access or complete a return.
    let done = if wait_for_block {
        Some(TcpListener::bind("192.0.2.1:19102").await.unwrap())
    } else {
        None
    };
    let mut l = TcpListener::bind(ADDR).await.unwrap();
    let mut observed = vec![];
    let mut scheduled = 0;
    let mut retired = false;
    let mut dropped_demands = None;
    let mut sent_before_failure = 0;
    // Keep the source QP live and idle until B has finished the failed read.
    let mut unsent = None;
    let mut paused = Vec::new();
    let mut restored = false;
    loop {
        let next = async {
            if let Some(done) = &done {
                tokio::select! {
                    data=l.accept()=>Some((true,data.unwrap())),
                    ctrl=done.accept()=>Some((false,ctrl.unwrap())),
                }
            } else if scheduled < 2 {
                Some((true, l.accept().await.unwrap()))
            } else {
                None
            }
        };
        let Some((data, (sock, from))) = timeout(Duration::from_secs(30), next).await.unwrap()
        else {
            break;
        };
        if !data {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            assert_eq!(from.ip(), std::net::IpAddr::from([192, 0, 2, 2]));
            let mut ctl = sock;
            match ctl.read_u8().await.unwrap() {
                0 => ctl.write_u8(0).await.unwrap(), // Fixture is ready; not a pair or a payload.
                1 => break,
                2 if mode == Mode::Retire && !retired => {
                    assert!(observed.ends_with(&[5, 6]));
                    let (_, p) = retry(async |id| c.prepare_return(id, &h, o.serial).await).await;
                    let (_, idx) =
                        retry(async |id| c.finish_return(id, p.as_ref().unwrap()).await).await;
                    retired = true;
                    println!("two kernels: source return committed at {idx}; listener still live");
                    ctl.write_u8(2).await.unwrap();
                }
                3 if mode == Mode::Minority && paused.is_empty() && !restored => {
                    use rustix::process::{kill_process, waitpid, Pid, Signal, WaitOptions};
                    // Linux may probe block 0 when adding the disk, warming
                    // frame 1. Frame 2 is still required for block 1.
                    assert!(observed.ends_with(&[5, 6]) && !observed.contains(&2));
                    for (i, worker) in trio.workers.iter().enumerate() {
                        if i as u64 + 1 == preferred {
                            continue;
                        }
                        let pid = Pid::from_child(worker.0.as_ref().unwrap());
                        kill_process(pid, Signal::STOP).unwrap();
                        let (_, status) =
                            waitpid(Some(pid), WaitOptions::UNTRACED).unwrap().unwrap();
                        assert_eq!(status.stopping_signal(), Some(Signal::STOP.as_raw()));
                        paused.push(pid);
                    }
                    assert_eq!(paused.len(), 2);
                    ctl.write_u8(3).await.unwrap();
                }
                4 if mode == Mode::Minority && paused.len() == 2 => {
                    use rustix::process::{kill_process, Signal};
                    for pid in paused.drain(..) {
                        kill_process(pid, Signal::CONT).unwrap();
                    }
                    let (_, state) = retry(async |id| c.poll_recall(id, &h, o.serial).await).await;
                    assert!(matches!(state, RecallPoll::NoRecall));
                    restored = true;
                    ctl.write_u8(4).await.unwrap();
                }
                5 if matches!(mode, Mode::Disconnect | Mode::Unsent)
                    && dropped_demands.is_none() =>
                {
                    assert!(observed.ends_with(&[5, 6]));
                    sent_before_failure = observed.len();
                    dropped_demands = Some(0);
                    ctl.write_u8(5).await.unwrap();
                }
                7 if mode == Mode::RefusedDial && !restored => {
                    assert!(
                        observed.ends_with(&[5, 6]),
                        "unexpected warmup {observed:?}"
                    );
                    drop(l);
                    ctl.write_u8(7).await.unwrap();
                    let (mut resume, from) =
                        timeout(Duration::from_secs(30), done.as_ref().unwrap().accept())
                            .await
                            .unwrap()
                            .unwrap();
                    assert_eq!(from.ip(), std::net::IpAddr::from([192, 0, 2, 2]));
                    assert_eq!(resume.read_u8().await.unwrap(), 8);
                    l = TcpListener::bind(ADDR).await.unwrap();
                    restored = true;
                    resume.write_u8(8).await.unwrap();
                }
                6 if mode == Mode::Unsent => {
                    let (ord, _) = unsent.as_ref().expect("no confirmed remote receive");
                    ctl.write_u8(u8::try_from(*ord).unwrap()).await.unwrap();
                }
                _ => panic!("unexpected fixture control"),
            }
            continue;
        }
        assert!(
            paused.is_empty(),
            "sink dialed the source without a majority"
        );
        assert!(!retired, "sink contacted a retired source on a new miss");
        assert_eq!(from.ip(), std::net::IpAddr::from([192, 0, 2, 2]));
        let sock = sock.into_std().unwrap();
        sock.set_nonblocking(false).unwrap();
        if let Some(count) = &mut dropped_demands {
            assert_eq!(*count, 0, "unexpected second peer connection after failure");
            let req = tokio::task::block_in_place(|| {
                tidefs_rdma_stage::peer::IncomingDemand::accept(&idn, sock, &sink_leaf).unwrap()
            });
            if mode == Mode::Unsent {
                let (voter, pair) = retry(async |i| {
                    c.read_pair(
                        i,
                        Lookup {
                            own: o,
                            other: reader_scope(),
                            side: Role::Source,
                        },
                    )
                    .await
                })
                .await;
                let peer = tidefs_rdma_stage::peer::DemandPeer {
                    holder: &h,
                    pair: &pair,
                    identity: &idn,
                    gids: gates(),
                    cache: &cache,
                };
                // Preparation reads B's transcript-bound READY after the RX post.
                // Do not call post(), drop the connected QP, or request recall.
                let (ord, prepared) = tokio::task::block_in_place(|| {
                    req.prepare_send_with(&peer, |r| {
                        tokio::runtime::Handle::current()
                            .block_on(c.warm_inline_frame(voter, &cache, &h, o.serial, r))
                    })
                })
                .unwrap();
                // It may have been sent during initial disk probing, before eviction.
                // No SEND for this demand: retain the prepared (unposted) source QP.
                assert!([1, 2].contains(&ord));
                unsent = Some((ord, prepared));
            } // Otherwise drop the demand before replying with a route.
            *count += 1;
            continue;
        }
        if wait_for_block {
            let service = tidefs_pool_log::write_rpc::FrameSource {
                client: &c,
                holder: &h,
                offer: o,
                sink: reader_scope(),
                cache: &cache,
                identity: &idn,
                gids: gates(),
            };
            let posted = tokio::task::block_in_place(|| {
                let req = tidefs_rdma_stage::peer::IncomingDemand::accept(&idn, sock, &sink_leaf)
                    .unwrap();
                let mut posted = service
                    .start_send(&tokio::runtime::Handle::current(), preferred, req)
                    .unwrap();
                posted
                    .flight
                    .wait_send_until(std::time::Instant::now() + Duration::from_secs(3))
                    .unwrap();
                posted
            });
            preferred = posted.voter;
            if posted.loaded_from_voter {
                loads.push(posted.ordinal);
            }
            observed.push(posted.ordinal);
            continue;
        }
        let (_, pair) = retry(async |id| {
            c.read_pair(
                id,
                Lookup {
                    own: o,
                    other: reader_scope(),
                    side: Role::Source,
                },
            )
            .await
        })
        .await;
        assert_eq!(pair.sink().1, sink_leaf);
        if mode == Mode::Refuse {
            let svc = tidefs_rdma_stage::peer::DemandPeer {
                holder: &h,
                pair: &pair,
                identity: &idn,
                gids: gates(),
                cache: &cache,
            };
            let mut called = false;
            let result = tokio::task::block_in_place(|| {
                svc.prepare_send_with(sock, |r| {
                    assert_eq!(r.key.ordinal, 0);
                    called = true;
                    if scheduled == 1 {
                        tokio::runtime::Handle::current().block_on(async {
                            // Real voter response staged under this source's grant.
                            let staged = c
                                .prepare_read(id, &cache, &h, o.serial, 0, 1)
                                .await
                                .unwrap();
                            assert!(matches!(
                                retry(async |id| wc.queue_writer(id, &wh, inc(2)).await)
                                    .await
                                    .1,
                                QueueResult::Waiting(_)
                            ));
                            assert!(matches!(
                                retry(async |id| c.poll_recall(id, &h, o.serial).await)
                                    .await
                                    .1,
                                RecallPoll::Draining
                            ));
                            let mut sentinel = [0x55];
                            assert!(matches!(
                                staged.publish(&mut sentinel),
                                Err(CacheReadError::Gate(_))
                            ));
                            assert_eq!(sentinel, [0x55]);
                        });
                    }
                    // First callback installs nothing. Second withholds the recalled
                    // reply. Neither success indication is a verified payload.
                    Ok(())
                })
            });
            assert!(called);
            assert!(result.is_err());
            scheduled += 1;
            continue;
        } else {
            let ep =
                Endpoint::open_inline(&h, &pair, Role::Source, gates(), &cache, scheduled).unwrap();
            scheduled += 1;
            let mut tx = ep.send_cached(&idn, sock).unwrap();
            assert_eq!(poll(&mut tx, &mut []).unwrap(), Progress::Sent);
        }
    }
    if wait_for_block {
        if mode == Mode::RefusedDial {
            // Some kernels scan the cold sector before we explicitly warm the other block.
            assert!(loads.contains(&2) && observed.last() == Some(&2));
        } else {
            assert_eq!(loads, observed);
        }
        println!(
            "two kernels: source loaded {loads:?} from voter on demand and sent them over RXE"
        );
        if !retired && !matches!(mode, Mode::Disconnect | Mode::Unsent) {
            assert!(observed.windows(2).any(|w| w[0] > w[1]));
        }
        if matches!(mode, Mode::Disconnect | Mode::Unsent) {
            assert_eq!(unsent.is_some(), mode == Mode::Unsent);
            assert_eq!(dropped_demands, Some(1));
            assert_eq!(observed.len(), sent_before_failure);
        } else if mode == Mode::Retire {
            assert!(retired);
            assert!(!observed.contains(&2));
        } else if matches!(mode, Mode::Minority | Mode::RefusedDial) {
            assert!(restored);
            assert_eq!(observed.last(), Some(&2));
        } else if mode == Mode::MidRead {
            assert!(observed.ends_with(&[5, 6, 1]));
            assert!(!observed.contains(&2));
        } else {
            observed.sort_unstable();
            assert_eq!(observed, [1, 2, 5, 6]);
        }
    }
    drop(unsent); // Release only the idle source pin, never B's posted receive.
    let (_, QueueResult::Waiting(t)) =
        retry(async |id| wc.queue_writer(id, &wh, inc(2)).await).await
    else {
        panic!("missing ticket")
    };
    if !retired {
        let (_, RecallPoll::Ready(p)) =
            retry(async |id| c.poll_recall(id, &h, o.serial).await).await
        else {
            panic!("source did not drain")
        };
        retry(async |id| c.finish_return(id, &p).await).await;
    }
    let o = timeout(Duration::from_secs(20), async {
        loop {
            match retry(async |id| wc.queue_writer(id, &wh, inc(2)).await)
                .await
                .1
            {
                QueueResult::Granted(o) => break o,
                QueueResult::Waiting(ticket) if ticket == t => {
                    sleep(Duration::from_millis(20)).await
                }
                x => panic!("unexpected {x:?}"),
            }
        }
    })
    .await
    .unwrap();
    assert_ne!(
        write_then_return(&domain(), &wc, &wh, o, 0, b"after remote recall").await,
        root
    );
    println!("two kernels: source committed a write after remote return");
}
async fn dial() -> TcpStream {
    timeout(Duration::from_secs(25), async {
        loop {
            if let Ok(s) = tokio::net::TcpStream::connect(ADDR).await {
                let std = s.into_std().unwrap();
                std.set_nonblocking(false).unwrap();
                break std;
            }
            sleep(Duration::from_millis(40)).await
        }
    })
    .await
    .unwrap()
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two isolated guests: remote read holder with no voter or source private key"]
async fn sink() {
    run_sink(false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two isolated guests: check source refusals do not fill the sink"]
async fn cold_sink() {
    run_sink(true).await;
}
async fn run_sink(refuse: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, _, roots) = bundle();
    let me = key(&mut f);
    let routes = routes();
    let peers = std::array::from_fn(|i| peer(routes[i], 1, get(&mut f).into()));
    let expected: [u8; 32] = get(&mut f).try_into().unwrap();
    ended(&mut f);
    let idn = identity(&roots, &me);
    let h = holder(dir.path(), reader_scope(), &roots, &me);
    let c = Client::new(domain(), peers, roots, vec![me.cert], me.key).unwrap();
    let first = dial().await;
    let (id, o) = acquire(&c, &h, Nz::MIN).await;
    let cache = VolumeCache::default();
    c.prepare_read(id, &cache, &h, o.serial, 0, 0)
        .await
        .unwrap()
        .publish(&mut [])
        .unwrap();
    let (_, pair) = retry(async |id| {
        c.read_pair(
            id,
            Lookup {
                own: o,
                other: second_scope(),
                side: Role::Sink,
            },
        )
        .await
    })
    .await;
    let mut first = Some(first);
    if refuse {
        let svc = tidefs_rdma_stage::peer::DemandPeer {
            holder: &h,
            pair: &pair,
            identity: &idn,
            gids: gates(),
            cache: &cache,
        };
        for _ in 0..2 {
            let sock = match first.take() {
                Some(s) => s,
                None => dial().await,
            };
            let (_, drain) = svc
                .fetch(sock, "localhost".try_into().unwrap(), 0)
                .unwrap_err()
                .into_parts();
            assert!(
                drain.is_none(),
                "pre-post refusal unexpectedly owns a drain"
            );
            assert!(matches!(
                cache.inline(&h, o.serial, 0, 1).unwrap(),
                InlineLookup::Miss(_)
            ));
        }
        let (_, RecallPoll::Ready(p)) =
            retry(async |id| c.poll_recall(id, &h, o.serial).await).await
        else {
            panic!("a pre-post refusal stranded a receive")
        };
        let (_, idx) = retry(async |id| c.finish_return(id, &p).await).await;
        println!(
            "two kernels: empty and recalled source loads left a sink miss, returned at {idx}"
        );
        return;
    }
    for ordinal in [0, 1] {
        assert!(matches!(
            cache
                .inline(&h, o.serial, ordinal * MAX_PAYLOAD as u64, 1)
                .unwrap(),
            InlineLookup::Miss(_)
        ));
        let ep = Endpoint::open_inline(&h, &pair, Role::Sink, gates(), &cache, ordinal).unwrap();
        let sock = match first.take() {
            Some(s) => s,
            None => dial().await,
        };
        let mut rx = ep
            .receive(&idn, sock, "localhost".try_into().unwrap())
            .unwrap();
        let mut dst = [0x55; MAX_PAYLOAD];
        if ordinal == 0 {
            assert_eq!(poll(&mut rx, &mut dst).unwrap(), Progress::Published);
            assert_eq!(blake3::hash(&dst).as_bytes(), &expected);
            let InlineLookup::Hit(hit) = cache.inline(&h, o.serial, 0, MAX_PAYLOAD).unwrap() else {
                panic!("no RXE cache hit")
            };
            let mut bytes = [0; MAX_PAYLOAD];
            hit.publish(&mut bytes).unwrap();
            assert_eq!(bytes, dst);
        } else {
            timeout(Duration::from_secs(20), async {
                loop {
                    match retry(async |id| c.poll_recall(id, &h, o.serial).await)
                        .await
                        .1
                    {
                        RecallPoll::NoRecall => sleep(Duration::from_millis(20)).await,
                        RecallPoll::Draining => break,
                        _ => panic!("unpolled receive allowed return"),
                    }
                }
            })
            .await
            .unwrap();
            assert!(matches!(
                poll(&mut rx, &mut dst),
                Err(Error::Read(CacheReadError::Gate(_)))
            ));
            assert_eq!(dst, [0x55; MAX_PAYLOAD]);
        }
    }
    let (_, RecallPoll::Ready(p)) = retry(async |id| c.poll_recall(id, &h, o.serial).await).await
    else {
        panic!("sink did not drain")
    };
    let (_, slot) = retry(async |id| c.finish_return(id, &p).await).await;
    println!("two kernels: sink verified cold RXE fill, local cache hit, rejected delayed publication, committed return {slot}");
}
