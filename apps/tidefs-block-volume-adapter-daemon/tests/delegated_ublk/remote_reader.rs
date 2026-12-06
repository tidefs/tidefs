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
    os::unix::fs::OpenOptionsExt,
    sync::atomic::{AtomicUsize, Ordering},
};
use tidefs_block_volume_adapter_daemon::delegated_device::{
    run_delegated_read_device, ReaderDevice,
};
use tidefs_delegation_rpc::{authority::pairing::Lookup, Scope, VolumeCache};
use tidefs_pool_log::{transport::Peer, Domain};
use tidefs_rdma_stage::peer::{DemandPeer, Identity, Role};
const SOURCE: &str = "192.0.2.1:19101";
fn get(f: &mut fs::File) -> Vec<u8> {
    let mut n = [0; 4];
    f.read_exact(&mut n).unwrap();
    let n = u32::from_le_bytes(n) as usize;
    assert!(n <= 16384);
    let mut b = vec![0; n];
    f.read_exact(&mut b).unwrap();
    b
}
#[repr(align(4096))]
struct Aligned([u8; 4096]);
#[test]
#[ignore = "private consumer for two-guest read-only ublk test"]
fn direct_consumer() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_DIRECT_CONSUMER").as_deref(),
        Ok("1")
    );
    let pid = std::env::var("OWNER_PID").unwrap().parse().unwrap();
    let end = Instant::now() + WAIT;
    let (n, sys, dev) = loop {
        assert!(Instant::now() < end);
        if let Some(r) = possible().into_iter().find_map(|(n, sys)| {
            if !owns(n, pid) {
                return None;
            }
            let d = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECT)
                .open(format!("/dev/ublkb{n}"))
                .ok()?;
            assert!(d.metadata().unwrap().file_type().is_block_device() && owns(n, pid));
            Some((n, sys, d))
        }) {
            break r;
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(attr(&sys, "ro"), 1);
    assert_eq!(attr(&sys, "queue/logical_block_size"), 4096);
    let mut b = Aligned([0x55; 4096]);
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
    let first = timeout(WAIT, async {
        loop {
            if let Ok(s) = tokio::net::TcpStream::connect(addr).await {
                break s.into_std().unwrap();
            }
            sleep(Duration::from_millis(30)).await
        }
    })
    .await
    .unwrap();
    first.set_nonblocking(false).unwrap();
    let (id, TryGrant::Granted(o)) =
        exact(async |id| c.try_acquire(id, &h, Access::Read, Nz::MIN).await).await
    else {
        panic!("no read grant")
    };
    let cache = Arc::new(VolumeCache::default());
    c.prepare_read(id, &cache, &h, o.serial, 0, 0)
        .await
        .unwrap()
        .publish(&mut [])
        .unwrap();
    let (_, pair) = exact(async |id| {
        c.read_pair(
            id,
            Lookup {
                own: o,
                other: Scope {
                    holder: [45; 16],
                    ..scope
                },
                side: Role::Sink,
            },
        )
        .await
    })
    .await;
    let gids = ["TIDEFS_TEST_LOCAL_RC_GID", "TIDEFS_TEST_REMOTE_RC_GID"].map(|n| {
        std::env::var(n)
            .unwrap()
            .parse::<Ipv6Addr>()
            .unwrap()
            .octets()
    });
    let count = Arc::new(AtomicUsize::new(0));
    let (deleted, teardown) = mpsc::channel();
    let (confirmed, permit) = mpsc::channel();
    let srv = {
        let (c, h, count) = (c.clone(), h.clone(), count.clone());
        thread::spawn(move || {
            let first = RefCell::new(Some(first));
            run_delegated_read_device(
                ReaderDevice {
                    client: &c,
                    holder: &h,
                    offer: o,
                    cache: &cache,
                    first: id,
                },
                Arc::new(AtomicBool::new(false)),
                |r| {
                    let sock = match first.borrow_mut().take() {
                        Some(sock) => sock,
                        None => TcpStream::connect_timeout(&addr, Duration::from_secs(3))?,
                    };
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
                        .inspect_err(|e| {
                            eprintln!("demand sink {} refused: {e:?}", r.key.ordinal)
                        })?;
                    count.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                },
                || {
                    deleted.send(()).unwrap();
                    permit.recv_timeout(WAIT).map_err(io::Error::other)
                },
            )
        })
    };
    let mut child = Consumer(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "remote_reader::direct_consumer",
                "--nocapture",
            ])
            .current_dir(tmp.path())
            .env("TIDEFS_TEST_DIRECT_CONSUMER", "1")
            .env("OWNER_PID", std::process::id().to_string())
            .spawn()
            .unwrap(),
    );
    let status = timeout(WAIT, async {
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
    assert_eq!(count.load(Ordering::Relaxed), 4);
    TcpStream::connect_timeout(&"192.0.2.1:19102".parse().unwrap(), Duration::from_secs(3))
        .unwrap()
        .write_all(&[1])
        .unwrap();
    teardown.recv_timeout(WAIT).unwrap();
    assert!(possible().is_empty());
    assert!(matches!(
        exact(async |id| c.poll_recall(id, &h, o.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    confirmed.send(()).unwrap();
    srv.join().unwrap().unwrap();
    let (_, RecallPoll::Ready(p)) = exact(async |id| c.poll_recall(id, &h, o.serial).await).await
    else {
        panic!("reader did not retire")
    };
    let (_, slot) = exact(async |id| c.finish_return(id, &p).await).await;
    println!("two kernels: ublk served two selected blocks from four demanded RXE frames, repeated read and hole with no extra fills; device drain and consumer exit before return {slot}");
}
