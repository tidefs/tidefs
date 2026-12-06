// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One disposable Linux guest, three voter processes and two holder processes.
//! No RDMA fallback, manufactured FrameRef or shared payload file.
use super::{reader_process::*, *};
use std::net::{Ipv6Addr, TcpListener as Listener, TcpStream};
use tidefs_canonical_frame::MAX_PAYLOAD;
use tidefs_delegation_rpc::{
    authority::pairing::Lookup, CacheReadError, InlineLookup, VolumeCache,
};
use tidefs_rdma_stage::{
    peer::{Endpoint, Identity, PeerFlight, Role},
    Error, Progress,
};
fn gids() -> [[u8; 16]; 2] {
    let gid: Ipv6Addr = std::env::var("TIDEFS_TEST_LOCAL_RC_GID")
        .expect("set the first active Ethernet provider's trusted local GID")
        .parse()
        .unwrap();
    [gid.octets(); 2]
}
fn poll(f: &mut PeerFlight<'_>, dst: &mut [u8]) -> Result<Progress, Error> {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        match f.poll(dst) {
            Ok(Progress::Pending) => {
                assert!(Instant::now() < end, "RXE completion timeout");
                std::thread::yield_now()
            }
            r => return r,
        }
    }
}
async fn acquire(client: &Client, h: &Holder, seq: Nz) -> (u64, GrantOffer) {
    let (id, TryGrant::Granted(o)) =
        retry(async |id| client.try_acquire(id, h, Access::Read, seq).await).await
    else {
        panic!("expected a reader")
    };
    (id, o)
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "private native source process"]
async fn source() {
    assert_eq!(std::env::var("TIDEFS_TEST_RC_SOURCE").as_deref(), Ok("1"));
    let (roots, me, peers) = reader_credentials();
    let identity = Identity::new(roots.clone(), vec![me.cert.clone()], me.key.clone_key()).unwrap();
    let h = Holder::start(
        Path::new("."),
        reader_scope(),
        roots.clone(),
        vec![me.cert.clone()],
        me.key.clone_key(),
    )
    .unwrap();
    let c = Client::new(domain(), peers, roots, vec![me.cert], me.key).unwrap();
    let (id, o) = acquire(&c, &h, Nz::MIN).await;
    let cache = VolumeCache::default();
    c.prepare_read(id, &cache, &h, o.serial, 0, 4096)
        .await
        .unwrap()
        .publish(&mut [0; 4096])
        .unwrap();
    let (_, pair) = retry(async |id| {
        c.read_pair(
            id,
            Lookup {
                own: o,
                other: second_scope(),
                side: Role::Source,
            },
        )
        .await
    })
    .await;
    let l = Listener::bind("127.0.0.1:0").unwrap();
    report("listen", l.local_addr().unwrap().to_string());
    for ordinal in [0, 1] {
        let ep = Endpoint::open_inline(&h, &pair, Role::Source, gids(), &cache, ordinal).unwrap();
        let mut tx = ep.send_cached(&identity, l.accept().unwrap().0).unwrap();
        assert_eq!(poll(&mut tx, &mut []).unwrap(), Progress::Sent);
        report(&format!("sent-{ordinal}"), o.serial.to_string());
    }
    let (_, permit) = retry(async |id| c.prepare_return(id, &h, o.serial).await).await;
    let p = permit.expect("source CQ drained");
    let (_, idx) = retry(async |id| c.finish_return(id, &p).await).await;
    report("released", idx.to_string());
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires explicit native RC provider and a trusted TIDEFS_TEST_LOCAL_RC_GID"]
async fn discovered_peer_fills_cache_and_recalled_receive_cannot_warm_it() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let gids = gids();
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let trio = Trio::start(dir.path(), 1, &ca, &c);
    let holder = |scope, i: usize| {
        Holder::start(
            dir.path(),
            scope,
            roots.clone(),
            vec![c[i].cert.clone()],
            c[i].key.clone_key(),
        )
        .unwrap()
    };
    let writer = holder(scope(), 6);
    let wc = trio.client(&roots, &c[6]);
    let (_, wo) = trio.writer(&wc, &writer).await;
    let mut data = [0; 4096];
    let seed = blake3::hash(c[6].cert.as_ref());
    for (i, b) in data.iter_mut().enumerate() {
        *b = seed.as_bytes()[i % 32] ^ (i / 32) as u8
    }
    let mut write = domain()
        .prepare_write(&writer, wo.serial, Nz::MIN, wo.view.root_digest, 0, &data)
        .unwrap();
    let (_, ack) = retry(async |id| wc.write(id, write.request()).await).await;
    let done = write.resolve(&ack).unwrap();
    assert_eq!(done.status, WriteStatus::Written);
    let (_, p) = retry(async |id| wc.prepare_return(id, &writer, wo.serial).await).await;
    let p = p.unwrap();
    retry(async |id| wc.finish_return(id, &p).await).await;
    let h = holder(second_scope(), 8);
    let rc = trio.client(&roots, &c[8]);
    let identity =
        Identity::new(roots.clone(), vec![c[8].cert.clone()], c[8].key.clone_key()).unwrap();
    let (id, o) = acquire(&rc, &h, Nz::MIN).await;
    assert_eq!(o.view.root_digest, done.root);
    let cache = VolumeCache::default();
    rc.prepare_read(id, &cache, &h, o.serial, 0, 0)
        .await
        .unwrap()
        .publish(&mut [])
        .unwrap();
    for ord in [0, 1] {
        assert!(matches!(
            cache
                .inline(&h, o.serial, ord * MAX_PAYLOAD as u64, 1)
                .unwrap(),
            InlineLookup::Miss(_)
        ));
    }
    let d = dir.path().join("reader");
    fs::create_dir(&d).unwrap();
    let mut child = spawn_reader(
        &d,
        "process_trio::peer_cache::source",
        "TIDEFS_TEST_RC_SOURCE",
        &ca,
        &c[7],
        &trio.service,
    );
    let ch = child.0.as_mut().unwrap();
    let addr: SocketAddr = report_from(&d.join("listen"), ch).await.parse().unwrap();
    let (_, pair) = retry(async |id| {
        rc.read_pair(
            id,
            Lookup {
                own: o,
                other: reader_scope(),
                side: Role::Sink,
            },
        )
        .await
    })
    .await;
    for ordinal in [0, 1] {
        let ep = Endpoint::open_inline(&h, &pair, Role::Sink, gids, &cache, ordinal).unwrap();
        let mut rx = ep
            .receive(
                &identity,
                TcpStream::connect_timeout(&addr, Duration::from_secs(3)).unwrap(),
                "localhost".try_into().unwrap(),
            )
            .unwrap();
        let sent = report_from(&d.join(format!("sent-{ordinal}")), ch).await;
        assert_eq!(sent, pair.source().0.serial.to_string());
        let mut dst = [0x55; MAX_PAYLOAD];
        if ordinal == 0 {
            assert_eq!(poll(&mut rx, &mut dst).unwrap(), Progress::Published);
            assert_eq!(dst[..], data[..MAX_PAYLOAD]);
            let InlineLookup::Hit(hit) = cache.inline(&h, o.serial, 127, 7).unwrap() else {
                panic!("native payload not cached")
            };
            let mut bytes = [0; 7];
            hit.publish(&mut bytes).unwrap();
            assert_eq!(bytes, data[127..134]);
        } else {
            assert!(retry(async |id| rc.prepare_return(id, &h, o.serial).await)
                .await
                .1
                .is_none());
            assert!(matches!(
                poll(&mut rx, &mut dst),
                Err(Error::Read(CacheReadError::Gate(_)))
            ));
            assert_eq!(dst, [0x55; MAX_PAYLOAD]);
        }
    }
    let (_, p) = retry(async |id| rc.prepare_return(id, &h, o.serial).await).await;
    let p = p.expect("sink receive drained");
    retry(async |id| rc.finish_return(id, &p).await).await;
    report_from(&d.join("released"), ch).await;
    assert!(ch.wait().unwrap().success());
    let (_, fresh) = acquire(&rc, &h, inc(2)).await;
    assert_ne!(fresh.serial, o.serial);
    assert_eq!(fresh.view.root_digest, done.root);
    assert!(matches!(
        cache.inline(&h, fresh.serial, 0, 1).unwrap(),
        InlineLookup::Hit(_)
    ));
    assert!(matches!(
        cache
            .inline(&h, fresh.serial, MAX_PAYLOAD as u64, 1)
            .unwrap(),
        InlineLookup::Miss(_)
    ));
    println!("two processes: RXE delivered frame 0 into the cache; delayed frame 1 withheld on recall and still missing under fresh grant {}",fresh.serial);
    // Change a different frame. A good payload in cache must not authorize its
    // own ordinal in a new root, even when it happens to be unchanged there.
    let (_, p) = retry(async |id| rc.prepare_return(id, &h, fresh.serial).await).await;
    let p = p.unwrap();
    retry(async |id| rc.finish_return(id, &p).await).await;
    let (_, TryGrant::Granted(w)) =
        retry(async |id| wc.try_acquire(id, &writer, Access::Write, inc(2)).await).await
    else {
        panic!("writer did not reacquire")
    };
    let mut write = domain()
        .prepare_write(
            &writer,
            w.serial,
            Nz::MIN,
            w.view.root_digest,
            2 * MAX_PAYLOAD as u64,
            b"next",
        )
        .unwrap();
    let (_, ack) = retry(async |id| wc.write(id, write.request()).await).await;
    let changed = write.resolve(&ack).unwrap();
    assert_eq!(changed.status, WriteStatus::Written);
    assert_ne!(changed.root, done.root);
    let (_, p) = retry(async |id| wc.prepare_return(id, &writer, w.serial).await).await;
    let p = p.unwrap();
    retry(async |id| wc.finish_return(id, &p).await).await;
    let (id, r) = acquire(&rc, &h, inc(3)).await;
    assert_eq!(r.view.root_digest, changed.root);
    assert!(matches!(
        tidefs_delegation_rpc::FrameUse::begin_inline(&h, r.serial, &cache, 0),
        Err(CacheReadError::WrongView)
    ));
    rc.prepare_read(id, &cache, &h, r.serial, 0, 0)
        .await
        .unwrap()
        .publish(&mut [])
        .unwrap();
    let InlineLookup::Hit(hit) = cache.inline(&h, r.serial, 0, MAX_PAYLOAD).unwrap() else {
        panic!("new map did not select the unchanged frame")
    };
    let mut bytes = [0; MAX_PAYLOAD];
    hit.publish(&mut bytes).unwrap();
    assert_eq!(bytes[..], data[..MAX_PAYLOAD]);
    assert!(matches!(
        tidefs_delegation_rpc::FrameUse::begin_inline(&h, r.serial, &cache, 3),
        Err(CacheReadError::Range)
    ));
    let (_, p) = retry(async |id| rc.prepare_return(id, &h, r.serial).await).await;
    let p = p.expect("stale map and hole failures must not leak pins");
    retry(async |id| rc.finish_return(id, &p).await).await;
    println!("changed root refused stale map; metadata refresh selected the original RXE payload without fetching it again");
}
