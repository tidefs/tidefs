// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Receiver for the pool-log two-guest fixture. Only the complete map comes
//! through the voter read RPC; neither the bundle nor the callback supplies a block.
use super::*;
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    RootCertStore,
};
use std::{
    cell::RefCell,
    io::{Read, Write},
    net::{Ipv6Addr, SocketAddr, TcpStream},
    sync::atomic::{AtomicUsize, Ordering},
};
use tidefs_block_volume_adapter_daemon::delegated_device::{
    run_delegated_read_device, run_peer_read_device, serve_peer_read_device, PeerSource,
    ReaderDevice,
};
use tidefs_delegation_rpc::{authority::pairing::Lookup, Scope, VolumeCache};
use tidefs_pool_log::{transport::Peer, Domain};
use tidefs_rdma_stage::peer::{DemandPeer, Identity, Role};
const SOURCE: &str = "192.0.2.1:19101";
#[test]
#[ignore = "private consumer for two-guest read-only ublk test"]
fn direct_consumer() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_DIRECT_CONSUMER").as_deref(),
        Ok("1")
    );
    let (n, dev) = open_owned_direct(false);
    let mut b = Aligned([0x55; 4096]);
    if std::env::var_os("TIDEFS_TEST_RECALL_MID_BLOCK").is_some() {
        dev.read_exact_at(&mut b.0, 5 * 4096).unwrap();
        assert_eq!(
            blake3::hash(&b.0).as_bytes(),
            fs::read("expected").unwrap().as_slice()
        );
        dev.read_exact_at(&mut b.0, 7 * 4096).unwrap();
        assert_eq!(b.0, [0; 4096]);
        // Arm only after the open/probe and the positive read have completed.
        fs::write("recall-on-next-frame", []).unwrap();
        b.0.fill(0x55);
        let error = dev
            .read_at(&mut b.0, 4096)
            .expect_err("recalled read returned a byte count");
        assert_eq!(error.raw_os_error(), Some(libc::EIO));
        assert_eq!(b.0, [0x55; 4096]);
        println!("owned read-only ublkb{n}: recalled direct read returned EIO and left all 4096 sentinel bytes unchanged");
        return;
    }
    if Path::new("sink-slots.sock").exists() {
        // Finish probing and warm the first block before the parent occupies
        // the sink process's slots. Keep this same descriptor for the retry.
        dev.read_exact_at(&mut b.0, 5 * 4096).unwrap();
        let expected = fs::read("expected").unwrap();
        assert_eq!(blake3::hash(&b.0).as_bytes(), expected.as_slice());
        let mut ctl = std::os::unix::net::UnixStream::connect("sink-slots.sock").unwrap();
        ctl.set_read_timeout(Some(WAIT)).unwrap();
        let mut ack = [0];
        ctl.read_exact(&mut ack).unwrap();
        assert_eq!(ack, [1]);
        b.0.fill(0x55);
        assert_eq!(
            dev.read_at(&mut b.0, 4096).unwrap_err().raw_os_error(),
            Some(libc::EIO)
        );
        assert_eq!(b.0, [0x55; 4096]);
        ctl.write_all(&[2]).unwrap();
        ctl.read_exact(&mut ack).unwrap();
        assert_eq!(ack, [2]);
        assert_eq!(dev.read_at(&mut b.0, 5 * 4096).unwrap(), 4096);
        assert_eq!(blake3::hash(&b.0).as_bytes(), expected.as_slice());
        assert_eq!(dev.read_at(&mut b.0, 7 * 4096).unwrap(), 4096);
        assert_eq!(b.0, [0; 4096]);
        ctl.write_all(&[3]).unwrap();
        ctl.read_exact(&mut ack).unwrap();
        assert_eq!(ack, [3]);
        assert_eq!(dev.read_at(&mut b.0, 4096).unwrap(), 4096);
        assert_eq!(
            blake3::hash(&b.0).as_bytes(),
            fs::read("earlier").unwrap().as_slice()
        );
        println!("owned ublkb{n}: full sink slots refused one cold read; repeat and hole succeeded; one freed slot restored the cold block on the same descriptor");
        return;
    }
    let minority = std::env::var_os("TIDEFS_TEST_MINORITY").is_some();
    let disconnect = std::env::var_os("TIDEFS_TEST_PEER_DISCONNECT").is_some();
    let refused = std::env::var_os("TIDEFS_TEST_REFUSED_DIAL").is_some();
    if disconnect || minority || refused || std::env::var_os("TIDEFS_TEST_RETIRED_SOURCE").is_some()
    {
        let expected = fs::read("expected").unwrap();
        dev.read_exact_at(&mut b.0, 5 * 4096).unwrap();
        assert_eq!(blake3::hash(&b.0).as_bytes(), expected.as_slice());
        let cut = if refused {
            7
        } else if disconnect {
            5
        } else if minority {
            3
        } else {
            2
        };
        assert_eq!(control(cut).unwrap(), cut);
        b.0.fill(0x55);
        dev.read_exact_at(&mut b.0, 5 * 4096).unwrap();
        assert_eq!(blake3::hash(&b.0).as_bytes(), expected.as_slice());
        b.0.fill(0x55);
        assert_eq!(
            dev.read_at(&mut b.0, 4096).unwrap_err().raw_os_error(),
            Some(libc::EIO)
        );
        assert_eq!(b.0, [0x55; 4096]);
        if disconnect {
            println!("owned ublkb{n}: failed peer demand; EIO left 4096 bytes unchanged");
            return;
        }
        // No cache fill and no new attachment after the refusal.
        assert_eq!(
            dev.read_at(&mut b.0, 5 * 4096)
                .expect("verified block after refused cold miss"),
            4096
        );
        assert_eq!(blake3::hash(&b.0).as_bytes(), expected.as_slice());
        assert_eq!(dev.read_at(&mut b.0, 7 * 4096).unwrap(), 4096);
        assert_eq!(b.0, [0; 4096]);
        if minority || refused {
            b.0.fill(0x55);
            assert_eq!(
                dev.read_at(&mut b.0, 4096).unwrap_err().raw_os_error(),
                Some(libc::EIO)
            );
            assert_eq!(b.0, [0x55; 4096]);
            let resume = if refused { 8 } else { 4 };
            assert_eq!(control(resume).unwrap(), resume);
            assert_eq!(dev.read_at(&mut b.0, 4096).unwrap(), 4096);
            assert_eq!(
                blake3::hash(&b.0).as_bytes(),
                fs::read("earlier").unwrap().as_slice()
            );
            println!("owned ublkb{n}: two cold reads failed; same descriptor verified a fresh RXE fill after control {resume}");
        }
        println!("owned ublkb{n}: cold miss returned EIO without copying; same fd then served verified block and hole");
        return;
    }
    for (block, hashfile) in [(5, "expected"), (1, "earlier"), (5, "expected")] {
        dev.read_exact_at(&mut b.0, block * 4096).unwrap();
        assert_eq!(
            blake3::hash(&b.0).as_bytes(),
            fs::read(hashfile).unwrap().as_slice()
        );
    }
    dev.read_exact_at(&mut b.0, 7 * 4096).unwrap();
    assert_eq!(b.0, [0; 4096]);
    drop(dev);
    println!("owned read-only ublkb{n}: verified nonsequential direct reads, a repeat and a hole");
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two isolated guests, private RXE link and disposable Linux ublk"]
async fn block_sink() {
    run_block_sink(Profile::Ordinary).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two private RXE guests: exhaust and release the sink's native endpoint slots"]
async fn full_sink_slots() {
    run_block_sink(Profile::FullSlots).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "private Linux block device: recall before the second frame fetch"]
async fn mid_read_sink() {
    run_block_sink(Profile::MidRead).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two private guests: read after only the source relinquishes its grant"]
async fn retired_source_sink() {
    run_block_sink(Profile::Retired).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two private guests: read through temporary loss of the voter majority"]
async fn minority_sink() {
    run_block_sink(Profile::Minority).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two private guests: accepted demand closes before the source route reply"]
async fn disconnected_peer_sink() {
    run_block_sink(Profile::Disconnect).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two private guests: posted receive times out on the live block device"]
async fn unsent_frame_sink() {
    run_block_sink(Profile::Unsent).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two private guests: resume discard after bounded waits on a stopped peer reader"]
async fn resumed_frame_sink() {
    run_block_sink(Profile::Resume).await
}
fn control(which: u8) -> io::Result<u8> {
    let mut s =
        TcpStream::connect_timeout(&"192.0.2.1:19102".parse().unwrap(), Duration::from_secs(3))?;
    s.set_read_timeout(Some(WAIT))?;
    s.write_all(&[which])?;
    let mut ack = [0];
    s.read_exact(&mut ack)?;
    Ok(ack[0])
}
fn request_writer() -> io::Result<()> {
    TcpStream::connect_timeout(&"192.0.2.1:19102".parse().unwrap(), Duration::from_secs(3))?
        .write_all(&[1])
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "two private guests: refuse cold reads until the frame listener reopens"]
async fn refused_dial_sink() {
    run_block_sink(Profile::RefusedDial).await
}
#[derive(Copy, Clone, PartialEq, Eq)]
enum Profile {
    Ordinary,
    FullSlots,
    MidRead,
    Retired,
    Minority,
    RefusedDial,
    Disconnect,
    Unsent,
    Resume,
}
async fn run_block_sink(profile: Profile) {
    let mid_read = profile == Profile::MidRead;
    let peer_failure = matches!(
        profile,
        Profile::Disconnect | Profile::Unsent | Profile::Resume
    );
    let retire = profile == Profile::Retired;
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let mut f = fs::File::open(std::env::var_os("TIDEFS_TEST_GUEST_BUNDLE").unwrap()).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(get(&mut f).into()).unwrap();
    let me: CertificateDer = get(&mut f).into();
    let key: PrivateKeyDer = PrivatePkcs8KeyDer::from(get(&mut f)).into();
    let peers = std::array::from_fn(|i| Peer {
        addr: ([192, 0, 2, 1], 19001 + i as u16).into(),
        incarnation: Nz::MIN,
        leaf: get(&mut f).into(),
        name: "localhost".try_into().unwrap(),
    });
    let expected: [u8; 32] = get(&mut f).try_into().unwrap();
    let earlier: [u8; 32] = get(&mut f).try_into().unwrap();
    fs::write(tmp.path().join("earlier"), earlier).unwrap();
    assert_eq!(f.read(&mut [0]).unwrap(), 0);
    fs::write(tmp.path().join("expected"), expected).unwrap();
    let scope = Scope {
        pool: [41; 16],
        dataset: [42; 16],
        holder: [44; 16],
        incarnation: Nz::MIN,
    };
    let idn = Identity::new(roots.clone(), vec![me.clone()], key.clone_key()).unwrap();
    let h = Arc::new(
        Holder::start(
            tmp.path(),
            scope,
            roots.clone(),
            vec![me.clone()],
            key.clone_key(),
        )
        .unwrap(),
    );
    let c = Arc::new(
        Client::new(
            Domain::empty_volume(scope.pool, scope.dataset),
            peers,
            roots,
            vec![me],
            key,
        )
        .unwrap(),
    );
    let addr: SocketAddr = SOURCE.parse().unwrap();
    // Wait on a sequencing port, not a preconnected data socket. A failed
    // pair lookup must not even dial the configured data service.
    timeout(WAIT, async {
        loop {
            if tokio::task::block_in_place(|| control(0)).is_ok_and(|v| v == 0) {
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    let (id, TryGrant::Granted(o)) =
        exact(async |id| c.try_acquire(id, &h, Access::Read, Nz::MIN).await).await
    else {
        panic!("no read grant")
    };
    let cache = Arc::new(VolumeCache::default());
    if mid_read {
        cache.set_frame_limit(1).unwrap();
    } else if peer_failure || profile == Profile::RefusedDial {
        // Block probing may already have read the cold sector. Keep just the warm sector.
        cache.set_frame_limit(2).unwrap();
    }
    let src = Scope {
        holder: [45; 16],
        ..scope
    };
    // Only the cut-between-frames diagnostic supplies its own fetch callback.
    let diagnostic_pair = if mid_read {
        c.prepare_read(id, &cache, &h, o.serial, 0, 0)
            .await
            .unwrap()
            .publish(&mut [])
            .unwrap();
        Some(
            exact(async |id| {
                c.read_pair(
                    id,
                    Lookup {
                        own: o,
                        other: src,
                        side: Role::Sink,
                    },
                )
                .await
            })
            .await
            .1,
        )
    } else {
        None
    };
    let gids = ["TIDEFS_TEST_LOCAL_RC_GID", "TIDEFS_TEST_REMOTE_RC_GID"].map(|n| {
        std::env::var(n)
            .unwrap()
            .parse::<Ipv6Addr>()
            .unwrap()
            .octets()
    });
    let armed_calls = Arc::new(AtomicUsize::new(0));
    let (deleted, teardown) = mpsc::channel();
    let (expired, stopped) = mpsc::channel();
    let (resume, next_wait) = mpsc::channel();
    let (confirmed, permit) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let srv = {
        let stop = stop.clone();
        let (c, h, cache) = (c.clone(), h.clone(), cache.clone());
        let arm = tmp.path().join("recall-on-next-frame");
        let armed_calls = armed_calls.clone();
        thread::spawn(move || {
            let spec = ReaderDevice {
                client: &c,
                holder: &h,
                offer: o,
                cache: &cache,
                first: id,
            };
            let confirm = || {
                deleted.send(()).unwrap();
                permit.recv_timeout(WAIT).map_err(io::Error::other)
            };
            let Some(pair) = diagnostic_pair else {
                let source = PeerSource {
                    scope: src,
                    local_identity: &idn,
                    addr,
                    name: "localhost",
                    gids,
                };
                if profile != Profile::Resume {
                    return run_peer_read_device(spec, source, stop, confirm);
                }
                let mut device = serve_peer_read_device(spec, source, stop)?;
                for _ in 0..2 {
                    // The WC may already be queued; the owner has not observed it.
                    let e = device
                        .finish_until(Instant::now(), || panic!("confirmed before discard"))
                        .unwrap_err();
                    assert_eq!(e.kind(), io::ErrorKind::TimedOut);
                }
                expired.send(()).unwrap();
                next_wait.recv_timeout(WAIT).unwrap();
                device.finish_until(Instant::now() + WAIT, confirm)?;
                assert_eq!(
                    device
                        .finish_until(Instant::now() + WAIT, || panic!("duplicate confirmation"))
                        .unwrap_err()
                        .kind(),
                    io::ErrorKind::InvalidInput
                );
                return Ok(());
            };
            let pending = RefCell::new(None);
            run_delegated_read_device(
                spec,
                stop.clone(),
                |r| {
                    if pending.borrow().is_some() {
                        return Err(io::ErrorKind::WouldBlock.into());
                    }
                    let armed = mid_read && arm.exists();
                    if armed {
                        assert_eq!(
                            armed_calls.fetch_add(1, Ordering::Relaxed),
                            0,
                            "fetcher called again after observed recall"
                        );
                        assert_eq!(r.key.ordinal, 1);
                    }

                    let sock = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
                    let demand = DemandPeer {
                        holder: &h,
                        pair: &pair,
                        identity: &idn,
                        gids,
                        cache: &cache,
                    };
                    eprintln!("demand sink requests {}", r.key.ordinal);
                    demand
                        .fetch(sock, "localhost".try_into().unwrap(), r.key.ordinal)
                        .map_err(|e| {
                            let (cause, drain) = e.into_parts();
                            *pending.borrow_mut() = drain;
                            cause
                        })?;
                    if armed {
                        request_writer()?;
                        let end = Instant::now() + WAIT;
                        while !stop.load(Ordering::Acquire) {
                            assert!(
                                Instant::now() < end,
                                "device observer did not close the reader"
                            );
                            thread::sleep(Duration::from_millis(5));
                        }
                    }

                    Ok(())
                },
                || {
                    if let Some(drain) = pending.borrow_mut().as_mut() {
                        drain.wait_until(Instant::now() + WAIT)?;
                    }
                    confirm()
                },
            )
        })
    };
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .env_remove("TIDEFS_TEST_RECALL_MID_BLOCK")
        .env_remove("TIDEFS_TEST_RETIRED_SOURCE")
        .env_remove("TIDEFS_TEST_MINORITY")
        .env_remove("TIDEFS_TEST_PEER_DISCONNECT");
    if peer_failure {
        command.env("TIDEFS_TEST_PEER_DISCONNECT", "1");
    }
    if profile == Profile::RefusedDial {
        command.env("TIDEFS_TEST_REFUSED_DIAL", "1");
    }
    if profile == Profile::Minority {
        command.env("TIDEFS_TEST_MINORITY", "1");
    }
    if retire {
        command.env("TIDEFS_TEST_RETIRED_SOURCE", "1");
    }
    if mid_read {
        command.env("TIDEFS_TEST_RECALL_MID_BLOCK", "1");
    }
    let slots = (profile == Profile::FullSlots)
        .then(|| tokio::net::UnixListener::bind(tmp.path().join("sink-slots.sock")).unwrap());
    let mut child = Consumer(
        command
            .args([
                "--ignored",
                "--exact",
                "remote_reader::direct_consumer",
                "--nocapture",
            ])
            .current_dir(tmp.path())
            .env("TIDEFS_TEST_DIRECT_CONSUMER", "1")
            .spawn()
            .unwrap(),
    );
    // Keep the remaining fifteen actual endpoints alive through the retry.
    let mut held = Vec::new();
    if let Some(listener) = slots {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        timeout(WAIT, async {
            let (mut ctl, _) = listener.accept().await.unwrap();
            for _ in 0..8 {
                let (a, b) = tidefs_rdma_stage::Lane::local_pair().unwrap();
                held.extend([a, b]);
            }
            ctl.write_u8(1).await.unwrap();
            assert_eq!(ctl.read_u8().await.unwrap(), 2);
            assert!(
                !stop.load(Ordering::Acquire),
                "sink slot pressure stopped the reader"
            );
            ctl.write_u8(2).await.unwrap();
            assert_eq!(ctl.read_u8().await.unwrap(), 3);
            drop(held.pop().unwrap());
            ctl.write_u8(3).await.unwrap();
        })
        .await
        .unwrap();
    }
    // A minority pass can spend a full timeout at each of three slots.
    let budget = if profile == Profile::Minority {
        Duration::from_secs(40)
    } else {
        WAIT
    };
    let status = timeout(budget, async {
        loop {
            if let Some(s) = child.0.try_wait().unwrap() {
                break s;
            }
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .expect("direct consumer did not exit");
    assert!(status.success());
    drop(held);
    if mid_read {
        assert_eq!(armed_calls.load(Ordering::Relaxed), 1)
    } else if !peer_failure {
        request_writer().unwrap();
    }
    if profile == Profile::Resume {
        stopped
            .recv_timeout(WAIT)
            .expect("owner did not retain the stopped reader");
    } else {
        teardown
            .recv_timeout(WAIT)
            .expect("device did not reach consumer confirmation");
    }
    assert!(possible().is_empty());
    if peer_failure {
        // No writer has requested recall. Only the peer error can have
        // stopped this device; deletion alone cannot discharge its pin.
        assert!(matches!(
            exact(async |id| c.poll_recall(id, &h, o.serial).await)
                .await
                .1,
            RecallPoll::NoRecall
        ));
        if matches!(profile, Profile::Unsent | Profile::Resume) {
            // A identifies the exact ordinal from the confirmed setup, not
            // from assumptions about partition probing on this Linux build.
            let ord = u64::from(control(6).unwrap());
            assert!([1, 2].contains(&ord));
            let at = ord * tidefs_canonical_frame::MAX_PAYLOAD as u64;
            let tidefs_delegation_rpc::InlineLookup::Miss(m) =
                cache.inline(&h, o.serial, at, 1).unwrap()
            else {
                panic!("discarded RX installed its frame");
            };
            let missing = m.missing_frames().unwrap();
            assert_eq!(missing.len(), 1);
            assert_eq!(missing[0].key.ordinal, ord);
            println!("two kernels: confirmed posted receive for frame {ord}, no SEND or cache installation");
        }
        request_writer().unwrap();
    }
    timeout(WAIT, async {
        loop {
            match exact(async |id| c.poll_recall(id, &h, o.serial).await)
                .await
                .1
            {
                RecallPoll::Draining => break,
                RecallPoll::NoRecall => sleep(Duration::from_millis(10)).await,
                RecallPoll::Ready(_) => panic!("reader bypassed external confirmation"),
            }
        }
    })
    .await
    .unwrap();
    if profile == Profile::Resume {
        resume.send(()).unwrap();
        teardown
            .recv_timeout(WAIT)
            .expect("resumed discard never reached confirmation");
        assert!(matches!(
            exact(async |id| c.poll_recall(id, &h, o.serial).await)
                .await
                .1,
            RecallPoll::Draining
        ));
        println!("two kernels: resumed discard after two expired waits; writer still blocked at consumer confirmation");
    }
    confirmed.send(()).unwrap();
    srv.join().unwrap().unwrap();
    let (_, RecallPoll::Ready(p)) = exact(async |id| c.poll_recall(id, &h, o.serial).await).await
    else {
        panic!("reader did not retire after device and receive drain")
    };
    let (_, slot) = exact(async |id| c.finish_return(id, &p).await).await;
    if peer_failure {
        println!("two kernels: peer failure stopped the device before writer recall; return {slot} required consumer confirmation");
        return;
    }
    if profile == Profile::RefusedDial {
        println!("two kernels: refused peer dial left the reader attached until recall and committed return {slot}");
        return;
    }
    if profile == Profile::Minority {
        println!("two kernels: original reader survived quorum loss, filled the cold block after recovery, and returned at {slot}");
        return;
    }
    if retire {
        println!("two kernels: retired source refused on a cold miss; cached direct read still worked; committed sink return {slot}");
        return;
    }
    if mid_read {
        println!("two kernels: one-slot ublk read refused after the first RXE fill; device and consumer drained before return {slot}");
        return;
    }
    println!("two kernels: ublk served two selected blocks from four demanded RXE frames, repeated read and hole with no extra fills; device drain and consumer exit before return {slot}");
}

#[path = "five_guest.rs"]
mod five_guest;
