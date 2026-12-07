// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Guest four owns the block device and two separately enrolled holder keys.
//! The private switch acknowledges only after reaping the selected voter VM.
use super::*;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use std::io::Write;
use tidefs_delegation_rpc::{Scope, VolumeCache};
use tidefs_pool_log::{transport::Peer, Domain};

type Owner = (Arc<Client>, Arc<Holder>);
fn holders(dir: &Path) -> ([Owner; 2], [Peer; 3]) {
    let mut f = fs::File::open(std::env::var_os("TIDEFS_TEST_GUEST_BUNDLE").unwrap()).unwrap();
    assert_eq!(get(&mut f), b"TideFS/test/three-voters/1");
    assert_eq!(get(&mut f), [4]);
    let (roots, peers) = guest_roster(&mut f);
    let clients = [43, 44].map(|id| {
        let chain = vec![get(&mut f).into()];
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(get(&mut f)));
        let scope = Scope {
            pool: [41; 16],
            dataset: [42; 16],
            holder: [id; 16],
            incarnation: Nz::MIN,
        };
        let c = Client::new(
            Domain::empty_volume(scope.pool, scope.dataset),
            peers.clone(),
            roots.clone(),
            chain.clone(),
            key.clone_key(),
        )
        .unwrap();
        (
            Arc::new(c),
            Arc::new(Holder::start(dir, scope, roots.clone(), chain, key).unwrap()),
        )
    });
    assert_eq!(Read::read(&mut f, &mut [0]).unwrap(), 0);
    (clients, peers)
}
fn stop_voter(id: u64) {
    assert!((1..=3).contains(&id));
    println!("S9-STOP-VOTER {id}");
    io::stdout().flush().unwrap();
    let mut ack = String::new();
    io::stdin().read_line(&mut ack).unwrap();
    assert_eq!(ack.trim_end(), format!("STOPPED {id}"));
}
fn second() -> [u8; 4096] {
    pattern().map(|x| !x)
}
#[test]
#[ignore = "child of the isolated four-guest writer; one syscall per block"]
fn direct() {
    let read_first = match std::env::var("TIDEFS_TEST_DIRECT_WRITER_CUT").as_deref() {
        Ok("read-first") => true,
        Ok("write-first") => false,
        _ => panic!("expected a four-guest writer cut"),
    };
    let (n, fd) = open_owned_direct(true);
    let sys = format!("/sys/class/block/ublkb{n}");
    for (offset, block) in [(4096, pattern()), (8192, second())] {
        assert_eq!(fd.write_at(&Aligned(block).0, offset).unwrap(), 4096);
        let before = flushes(Path::new(&sys));
        fd.sync_all().unwrap();
        assert!(flushes(Path::new(&sys)) > before);
        if offset == 4096 {
            fs::write("first", []).unwrap();
            let end = Instant::now() + WAIT;
            while !Path::new("continue").exists() {
                assert!(Instant::now() < end);
                thread::sleep(Duration::from_millis(10));
            }
            if read_first {
                // The old voter is gone. Nothing has written the successor's
                // block yet; both reads must use the first receipt's root.
                let mut dst = Aligned([0x55; 4096]);
                for (at, expected) in [(4096, pattern()), (8192, [0; 4096])] {
                    assert_eq!(
                        fd.read_at(&mut dst.0, at)
                            .expect("first post-stop read before the second write"),
                        4096
                    );
                    assert_eq!(dst.0, expected);
                }
                // Do not retry failed syscalls or fall back to a cache. The
                // original device needs fresh writer read confirmations
                // while this two-voter majority also does regular heartbeats.
                let fd = &fd;
                thread::scope(|scope| {
                    for worker in 0..4 {
                        scope.spawn(move || {
                            let durable = pattern();
                            let hole = [0; 4096];
                            let mut got = Aligned([0x55; 4096]);
                            for ordinal in 0..64 {
                                let (at, expected) = if (worker + ordinal) % 2 == 0 {
                                    (4096, &durable)
                                } else {
                                    (8192, &hole)
                                };
                                got.0.fill(0x55);
                                assert_eq!(
                                    fd.read_at(&mut got.0, at).unwrap_or_else(|e| {
                                        panic!("post-stop read {worker}/{ordinal} at {at}: {e}")
                                    }),
                                    4096
                                );
                                assert_eq!(&got.0, expected);
                            }
                        });
                    }
                });
                println!("four guests: 256 direct reads of the committed block and adjacent hole passed on the original device before the second write");
            }
        }
    }
    let mut b = Aligned([0x55; 4096]);
    for (at, expected) in [(4096, pattern()), (8192, second()), (0, [0; 4096])] {
        assert_eq!(fd.read_at(&mut b.0, at).unwrap(), 4096);
        assert_eq!(b.0, expected);
    }
    println!("four guests: one O_DIRECT descriptor wrote and flushed adjacent blocks across a voter stop; both blocks and adjacent hole verified");
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "private four-guest switch, one writable Linux ublk attachment"]
async fn takeover() {
    handoff(false).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "private four-guest switch, unacknowledged return and sole follower"]
async fn follower_return_receipt() {
    handoff(true).await
}
async fn handoff(lose_ack: bool) {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let ([(wc, w), (rc, r)], peers) = holders(tmp.path());
    let (old, TryGrant::Granted(o)) =
        exact(async |id| wc.try_acquire(id, &w, Access::Write, Nz::MIN).await).await
    else {
        panic!("no writer")
    };
    let mut probe = [0x55];
    assert!(rc
        .read_writer(old, &w, o.serial, o.view.root_digest, 0, &mut probe)
        .await
        .is_err());
    assert_eq!(probe, [0x55]);
    let (deleted, teardown) = mpsc::channel();
    let (confirm, until) = mpsc::channel();
    let srv = attach(
        wc.clone(),
        w.clone(),
        o,
        old,
        Arc::new(AtomicBool::new(false)),
        move || {
            deleted.send(()).map_err(io::Error::other)?;
            until.recv_timeout(WAIT).map_err(io::Error::other)
        },
    );
    let mut child = Consumer(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "four_guest_writer::direct",
                "--nocapture",
            ])
            .env(
                "TIDEFS_TEST_DIRECT_WRITER_CUT",
                if lose_ack {
                    "read-first"
                } else {
                    "write-first"
                },
            )
            .current_dir(tmp.path())
            .spawn()
            .unwrap(),
    );
    timeout(WAIT, async {
        while !tmp.path().join("first").exists() {
            assert!(child.0.try_wait().unwrap().is_none());
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop_voter(old);
    if lose_ack {
        // Observe an elected majority without writing, acquiring a new grant,
        // or telling the device which survivor answered the poll.
        let (live, state) = exact(async |id| wc.poll_recall(id, &w, o.serial).await).await;
        assert_ne!(live, old);
        assert!(matches!(state, RecallPoll::NoRecall));
    }
    fs::write(tmp.path().join("continue"), []).unwrap();
    let status = timeout(Duration::from_secs(40), async {
        loop {
            if let Some(s) = child.0.try_wait().unwrap() {
                break s;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(status.success());
    let (new, permit) = exact(async |id| wc.prepare_return(id, &w, o.serial).await).await;
    assert_ne!(old, new);
    assert!(permit.is_none());
    teardown.recv_timeout(WAIT).unwrap();
    assert!(possible().is_empty());
    assert!(matches!(
        rc.try_acquire(new, &r, Access::Read, Nz::MIN)
            .await
            .unwrap(),
        TryGrant::Busy
    ));
    confirm.send(()).unwrap();
    srv.join().unwrap().unwrap();
    let p = wc.prepare_return(new, &w, o.serial).await.unwrap().unwrap();
    let acknowledged = if lose_ack {
        // A send closes the TLS write side; it never reads the release ACK.
        // Reader admission below, not a local send or sleep, proves release.
        let peer = &peers[(new - 1) as usize];
        p.send(
            std::net::TcpStream::connect_timeout(&peer.addr, WAIT).unwrap(),
            peer.name.clone(),
            &peer.leaf,
            Instant::now() + WAIT,
        )
        .unwrap();
        None
    } else {
        Some(wc.finish_return(new, &p).await.unwrap())
    };
    let grant = timeout(WAIT, async {
        let mut seq = Nz::new(2).unwrap();
        loop {
            match rc.try_acquire(new, &r, Access::Read, seq).await.unwrap() {
                TryGrant::Granted(grant) => return grant,
                TryGrant::Busy => {
                    seq = seq.checked_add(1).unwrap();
                    sleep(Duration::from_millis(10)).await;
                }
                other => panic!("reader after writer return: {other:?}"),
            }
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        rc.poll_recall(new, &r, grant.serial).await.unwrap(),
        RecallPoll::NoRecall
    ));
    assert_ne!(grant.view.root_digest, o.view.root_digest);
    let cache = VolumeCache::default();
    for (at, expected) in [(4096, pattern()), (8192, second()), (0, [0; 4096])] {
        let mut b = [0x55; 4096];
        rc.prepare_read(new, &cache, &r, grant.serial, at, 4096)
            .await
            .unwrap()
            .publish(&mut b)
            .unwrap();
        assert_eq!(b, expected);
    }
    let other = (1..=3).find(|i| *i != old && *i != new).unwrap();
    let (sole, released) = if let Some(released) = acknowledged {
        stop_voter(other);
        (new, released)
    } else {
        stop_voter(new);
        // The sender has never read an ACK. A second identical replay may
        // confirm the first receipt, but must not advance its index.
        let released = wc
            .finish_return(other, &p)
            .await
            .expect("sole follower lost the applied release receipt");
        assert_eq!(wc.finish_return(other, &p).await.unwrap(), released);
        assert!(
            rc.prepare_return(other, &r, grant.serial).await.is_err(),
            "sole follower initiated a new return"
        );
        println!("four guests: first ACK for writer return came from sole follower {other} at index {released}; it could not initiate reader return");
        (other, released)
    };
    assert!(p.binding().0.correlation < released && released < grant.view.applied_index);
    let cold = VolumeCache::default();
    assert!(rc
        .prepare_read(sole, &cold, &r, grant.serial, 4096, 4096)
        .await
        .is_err());
    let mut b = [0x55; 4096];
    rc.prepare_read(sole, &cache, &r, grant.serial, 8192, 4096)
        .await
        .unwrap()
        .publish(&mut b)
        .unwrap();
    assert_eq!(b, second());
    println!("four guests: voter {new} committed return {released}; distinct reader verified both blocks. Sole voter could not serve a cold read; verified cache hit remained usable under the open grant.");
}
