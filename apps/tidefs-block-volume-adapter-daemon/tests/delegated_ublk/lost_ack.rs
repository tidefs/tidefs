// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Lose a real kernel write’s reply. Isolate the device’s data and receipt
//! routes independently; the ordinary owners remain connected.
use super::*;
use std::{
    net::SocketAddr,
    os::unix::fs::OpenOptionsExt,
    sync::atomic::{AtomicUsize, Ordering},
};
use tidefs_pool_log::write_rpc::ALPN;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

#[test]
#[ignore = "private direct writer for the uncertain block write test"]
fn direct_writer() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    let pid = parent_pid();
    let hit = match std::env::var("WRITE_DISPOSITION").as_deref() {
        Ok("committed") => true,
        Ok("unseen") => false,
        _ => panic!("invalid direct write fixture"),
    };
    let end = Instant::now() + WAIT;
    let dev = loop {
        assert!(Instant::now() < end);
        if let Some(d) = possible().into_iter().find_map(|(n, _)| {
            if !owns(n, pid) {
                return None;
            }
            let d = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_DIRECT)
                .open(format!("/dev/ublkb{n}"))
                .ok()?;
            assert!(d.metadata().unwrap().file_type().is_block_device() && owns(n, pid));
            Some(d)
        }) {
            break d;
        }
        thread::sleep(Duration::from_millis(10));
    };
    #[repr(align(4096))]
    struct Aligned([u8; 4096]);
    let b = Aligned(pattern());
    fs::write("armed", []).unwrap();
    let r = dev.write_at(&b.0, 7 * 4096);
    if hit {
        assert_eq!(r.unwrap(), 4096)
    } else {
        assert_eq!(r.unwrap_err().raw_os_error(), Some(libc::EIO))
    };
}

// Refuse rather than blackhole other routes. Count later data connections:
// an observed recall must not select the mutating protocol at another slot.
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
async fn bounded(s: &mut (impl tokio::io::AsyncRead + Unpin), max: usize) -> Vec<u8> {
    let mut b = vec![];
    s.take(max as u64 + 1).read_to_end(&mut b).await.unwrap();
    assert!(b.len() <= max);
    b
}
impl Group {
    fn writer_tls(&self, slot: usize) -> (TlsAcceptor, TlsConnector) {
        let p = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(self.roots.clone()),
            p.clone(),
        )
        .build()
        .unwrap();
        let me = &self.creds[3 + slot];
        let caller = &self.creds[6];
        let mut cfg = rustls::ServerConfig::builder_with_provider(p.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![me.cert.clone()], me.key.clone_key())
            .unwrap();
        cfg.alpn_protocols = vec![ALPN.to_vec()];
        let mut out = rustls::ClientConfig::builder_with_provider(p)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(self.roots.clone())
            .with_client_auth_cert(vec![caller.cert.clone()], caller.key.clone_key())
            .unwrap();
        out.alpn_protocols = vec![ALPN.to_vec()];
        (
            TlsAcceptor::from(Arc::new(cfg)),
            TlsConnector::from(Arc::new(out)),
        )
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated guest: exact receipt after a recalled direct write loses its reply"]
async fn committed() {
    lost(Cut::RecalledHit).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated guest: an undelivered direct write strands the recalled attachment"]
async fn unseen() {
    lost(Cut::RecalledMiss).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated guest: exact follower receipt before any mutating retry"]
async fn follower_receipt() {
    lost(Cut::FollowerHit).await
}
#[derive(Copy, Clone, PartialEq, Eq)]
enum Cut {
    RecalledHit,
    RecalledMiss,
    FollowerHit,
}
async fn lost(cut: Cut) {
    let hit = cut != Cut::RecalledMiss;
    let follower = cut == Cut::FollowerHit;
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
    let slot = id as usize - 1;
    let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut routes = g.data.clone();
    let mut recall = g.recall;
    let data_calls = Arc::new(AtomicUsize::new(0));
    let misses = Arc::new(AtomicUsize::new(0));
    for i in 0..3 {
        if i == slot {
            routes[i].addr = relay.local_addr().unwrap()
        } else {
            routes[i].addr = refused(data_calls.clone()).await;
            if !follower {
                recall[i] = refused(misses.clone()).await;
            }
        }
    }
    // Keep the original receipt route down until the kernel has received its
    // write disposition. Restore the *same* address for the later recall.
    let restore = Arc::new(AtomicBool::new(false));
    if follower {
        let original = g.recall[slot];
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        recall[slot] = l.local_addr().unwrap();
        let restore = restore.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                if restore.load(Ordering::Acquire) {
                    let mut up = TcpStream::connect(original).await.unwrap();
                    tokio::spawn(async move {
                        let _ = tokio::io::copy_bidirectional(&mut s, &mut up).await;
                    });
                }
            }
        });
    }
    let me = &g.creds[6];
    let c = Client::new(
        g.domain.clone(),
        routes,
        g.roots.clone(),
        vec![me.cert.clone()],
        me.key.clone_key(),
    )
    .unwrap()
    .with_recall_addresses(recall)
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let (deleted, wait) = mpsc::channel();
    let (confirmed, permit) = mpsc::channel();
    let srv = attach(Arc::new(c), h.clone(), o, id, stop.clone(), move || {
        assert!(hit, "unknown write reached consumer confirmation");
        deleted.send(()).unwrap();
        permit.recv_timeout(WAIT).map_err(io::Error::other)
    });
    let mut child = Consumer(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "cluster::lost_ack::direct_writer",
                "--nocapture",
            ])
            .env(
                "WRITE_DISPOSITION",
                if hit { "committed" } else { "unseen" },
            )
            .current_dir(tmp.path())
            .spawn()
            .unwrap(),
    );
    let peer = &g.data[slot];
    let tcp = timeout(WAIT, async {
        loop {
            let (mut s, _) = relay.accept().await.unwrap();
            if tmp.path().join("armed").exists() {
                break s;
            }
            // Kernel probe reads: opaque pass-through, including end-to-end TLS.
            let mut up = TcpStream::connect(peer.addr).await.unwrap();
            tokio::spawn(async move {
                let _ = tokio::io::copy_bidirectional(&mut s, &mut up).await;
            });
        }
    })
    .await
    .unwrap();
    let (accept, connect) = g.writer_tls(slot);
    let mut s = accept.accept(tcp).await.unwrap();
    assert_eq!(s.get_ref().1.peer_certificates().unwrap()[0], me.cert);
    assert_eq!(s.get_ref().1.alpn_protocol(), Some(ALPN));
    let b = bounded(&mut s, 84 + 88 + 4096).await;
    assert_eq!(b.len(), 84 + 88 + 4096);
    assert_eq!(&b[172..], &pattern());
    let mut committed = None;
    if hit {
        let mut target = connect
            .connect(
                peer.name.clone(),
                TcpStream::connect(peer.addr).await.unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            target.get_ref().1.peer_certificates().unwrap()[0],
            peer.leaf
        );
        target.write_all(&b).await.unwrap();
        target.shutdown().await.unwrap();
        let r = bounded(&mut target, 84 + 93).await;
        assert_eq!(r.len(), 84 + 93);
        assert_eq!(r[176], 1);
        assert_eq!(u32::from_le_bytes(r[172..176].try_into().unwrap()), 4096);
        committed = Some((
            u64::from_le_bytes(r[132..140].try_into().unwrap()),
            <[u8; 32]>::try_from(&r[140..172]).unwrap(),
        ));
    }
    let request_recall = async || {
        let (_, QueueResult::Waiting(t)) =
            exact(async |id| nc.queue_writer(id, n, Nz::MIN).await).await
        else {
            panic!("missing blocker")
        };
        timeout(WAIT, async {
            while !stop.load(Ordering::Acquire) {
                sleep(Duration::from_millis(5)).await
            }
        })
        .await
        .unwrap();
        // Distinguish an actual closed gate from a stop bit set by an I/O error.
        assert!(matches!(
            h.begin(o.serial, Access::Write),
            Err(tidefs_delegation_rpc::GateError::Retired)
        ));
        t
    };
    let t = if follower {
        let index = committed.unwrap().0;
        timeout(WAIT, async {
            while g
                .voters
                .iter()
                .any(|v| v.metrics().last_applied.is_none_or(|x| x.index < index))
            {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            wc.poll_recall(id, h, o.serial).await.unwrap(),
            RecallPoll::NoRecall
        ));
        None
    } else {
        Some(request_recall().await)
    };
    count_connections(relay, data_calls.clone());
    s.shutdown().await.unwrap();
    drop(s);
    let status = timeout(WAIT, async {
        loop {
            if let Some(s) = child.0.try_wait().unwrap() {
                break s;
            }
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
    assert!(status.success(), "direct writer disagrees with disposition");
    assert_eq!(data_calls.load(Ordering::Relaxed), 0);
    let t = match t {
        Some(t) => t,
        None => {
            restore.store(true, Ordering::Release);
            request_recall().await
        }
    };
    if hit {
        wait.recv_timeout(WAIT).unwrap();
    }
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
        QueueResult::Waiting(t)
    );
    if let Some((index, root)) = committed {
        assert!(possible().is_empty());
        confirmed.send(()).unwrap();
        srv.join().unwrap().unwrap();
        let (_, RecallPoll::Ready(p)) =
            exact(async |id| wc.poll_recall(id, h, o.serial).await).await
        else {
            panic!("attachment still live")
        };
        let (_, release) = exact(async |id| wc.finish_return(id, &p).await).await;
        let (_, QueueResult::Granted(new)) =
            exact(async |id| nc.queue_writer(id, n, Nz::MIN).await).await
        else {
            panic!("successor blocked")
        };
        assert!(index < release.get() && release < new.view.applied_index);
        assert_eq!(new.view.root_digest, root);
        let mut b = [0x55; 4096];
        exact(async |id| {
            nc.read_writer(id, n, new.serial, root, 7 * 4096, &mut b)
                .await
        })
        .await;
        assert_eq!(b, pattern());
        println!("lost committed reply: direct write returned 4096 and successor verified the block only after return {release}");
    } else {
        let e = srv.join().unwrap().unwrap_err();
        assert!(
            e.to_string().contains("final writable backend flush"),
            "unexpected teardown: {e}"
        );
        assert!(possible().is_empty());
        assert_eq!(misses.load(Ordering::Relaxed), 2);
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
            QueueResult::Waiting(t)
        );
        println!("undelivered direct write: EIO, no clean final flush or return; successor still waiting after DEL");
    }
    for v in g.voters {
        v.stop().await.unwrap()
    }
}
