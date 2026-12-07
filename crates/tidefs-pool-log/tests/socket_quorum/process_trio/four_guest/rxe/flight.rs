// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One real receive WR, no extra sink pin. Test sequencing carries no authority.
use super::*;
use crate::process_trio::peer_cache::poll;
use tidefs_rdma_stage::{Error, Progress};
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "five isolated guests: stop a voter with a posted RXE receive"]
async fn source() {
    let dir = tempfile::tempdir().unwrap();
    let mut input = Input::open(4);
    let w = input.node(dir.path(), scope());
    let src = input.node(dir.path(), second_scope());
    let block = input.last();
    assert_eq!(block.len(), 4096);
    let root = seed(&w, &block).await;
    let cache = VolumeCache::default();
    let o = prepare(&src, &cache).await;
    assert_eq!(o.view.root_digest, root);
    let data = TcpListener::bind(addr(4, DATA)).await.unwrap();
    let ctrl = TcpListener::bind(addr(4, CTRL)).await.unwrap();
    let (mut ctl, a) = timeout(Duration::from_secs(30), ctrl.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.ip(), addr(5, 0).ip());
    expect(&mut ctl, b'M').await;
    let q = Lookup {
        own: o,
        other: reader_scope(),
        side: Role::Source,
    };
    let (id, pair) = live(&ALL, async |i| src.c.read_pair(i, q).await).await;
    signal(&mut ctl, b'P').await;
    let (s, a) = timeout(Duration::from_secs(15), data.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.ip(), addr(5, 0).ip());
    let ep = DemandPeer {
        holder: &src.h,
        pair: &pair,
        identity: &src.identity,
        gids: gates(),
        cache: &cache,
    };
    let mut loads = vec![];
    let (ord, send) = tokio::task::block_in_place(|| {
        ep.prepare_send_with(socket(s), |r| {
            loads.push(r.key.ordinal);
            tokio::runtime::Handle::current()
                .block_on(src.c.warm_inline_frame(id, &cache, &src.h, o.serial, r))
        })
    })
    .unwrap();
    assert_eq!((ord, loads), (0, vec![0]));
    expect(&mut ctl, b'Q').await;
    let (old, _) = live(&ALL, async |i| src.c.read_pair(i, q).await).await;
    stop_guest(old);
    let ids: Vec<_> = ALL.into_iter().filter(|x| *x != old).collect();
    let t = ticket(&ids, &w).await;
    signal(&mut ctl, b'R').await;
    expect(&mut ctl, b'C').await;
    assert_eq!(ticket(&ids, &w).await, t);
    // The sink has closed. The switch chooses which side of local source
    // recall the post sees. Only the authenticated poll can close that gate.
    println!("S9-FLIGHT-CLOSED");
    std::io::stdout().flush().unwrap();
    let mut order = String::new();
    std::io::stdin().read_line(&mut order).unwrap();
    let outcome = match order.trim_end() {
        "RECALL-SOURCE" => {
            assert!(matches!(
                live(&ids, async |i| src.c.poll_recall(i, &src.h, o.serial).await)
                    .await
                    .1,
                RecallPoll::Draining
            ));
            assert!(
                matches!(
                    send.post(),
                    Err(tidefs_rdma_stage::peer::SendError::NotPosted(_))
                ),
                "recalled source did not prove refusal before its prepared SEND"
            );
            b'F'
        }
        "SEND-ALLOWED" => {
            let mut sent = send.post().unwrap();
            // Even if RXE has queued a WC, a wait that did not observe it
            // is not a drain. Recall must see the original send pin.
            assert_eq!(
                sent.wait_send_until(std::time::Instant::now())
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::TimedOut
            );
            assert!(matches!(
                live(&ids, async |i| src.c.poll_recall(i, &src.h, o.serial).await)
                    .await
                    .1,
                RecallPoll::Draining
            ));
            sent.wait_send_until(std::time::Instant::now() + Duration::from_secs(3))
                .unwrap();
            println!("five guests: expired SEND wait retained the source pin through recall; resumed the same local CQ");
            b'S'
        }
        _ => panic!("unknown source schedule"),
    };
    let (_, RecallPoll::Ready(p)) =
        live(&ids, async |i| src.c.poll_recall(i, &src.h, o.serial).await).await
    else {
        panic!("source did not drain")
    };
    let (_, idx) = live(&ids, async |i| src.c.finish_return(i, &p).await).await;
    assert_eq!(ticket(&ids, &w).await, t);
    signal(&mut ctl, outcome).await;
    expect(&mut ctl, b'L').await;
    assert_eq!(ticket(&ids, &w).await, t);
    signal(&mut ctl, b'G').await;
    expect(&mut ctl, b'D').await;
    let (_, QueueResult::Granted(g)) =
        live(&ids, async |i| w.c.queue_writer(i, &w.h, inc(2)).await).await
    else {
        panic!("writer did not acquire after sink return")
    };
    assert_eq!(g.view.root_digest, root);
    assert!(g.view.applied_index > idx);
    let (_, p) = live(&ids, async |i| w.c.prepare_return(i, &w.h, g.serial).await).await;
    live(&ids, async |i| {
        w.c.finish_return(i, p.as_ref().unwrap()).await
    })
    .await;
    signal(&mut ctl, b'N').await;
    serial("SINK-RETURNED");
    println!("five guests: voter {old} stopped with receive pending; source returned at {idx}; ticket {t} waited until sink return, writer granted at {}",g.view.applied_index);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "five isolated guests: definite late completion cannot publish"]
async fn sink() {
    let dir = tempfile::tempdir().unwrap();
    let mut input = Input::open(5);
    let n = input.node(dir.path(), reader_scope());
    assert_eq!(input.last().len(), 32);
    let mut ctl = timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(s) = TcpStream::connect(addr(4, CTRL)).await {
                break s;
            }
            sleep(Duration::from_millis(40)).await
        }
    })
    .await
    .unwrap();
    let cache = VolumeCache::default();
    let o = prepare(&n, &cache).await;
    let missing = |serial| {
        let InlineLookup::Miss(m) = cache.inline(&n.h, serial, 0, 1).unwrap() else {
            panic!("late frame installed")
        };
        let refs = m.missing_frames().unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].key.ordinal, 0);
        refs[0]
    };
    let expected = missing(o.serial);
    signal(&mut ctl, b'M').await;
    expect(&mut ctl, b'P').await;
    let q = Lookup {
        own: o,
        other: second_scope(),
        side: Role::Sink,
    };
    let (_, pair) = live(&ALL, async |i| n.c.read_pair(i, q).await).await;
    let ep = DemandPeer {
        holder: &n.h,
        pair: &pair,
        identity: &n.identity,
        gids: gates(),
        cache: &cache,
    };
    let s = TcpStream::connect(addr(4, DATA)).await.unwrap();
    let (mut rx, len) = tokio::task::block_in_place(|| {
        ep.start_fetch(socket(s), "localhost".try_into().unwrap(), 0)
    })
    .unwrap();
    assert_eq!(len, expected.payload_len as usize);
    let mut out = vec![0x55; len];
    assert_eq!(rx.poll(&mut out).unwrap(), Progress::Pending);
    signal(&mut ctl, b'Q').await;
    expect(&mut ctl, b'R').await;
    assert!(matches!(
        live(&ALL, async |i| n.c.poll_recall(i, &n.h, o.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    assert_eq!(rx.poll(&mut out).unwrap(), Progress::Pending);
    assert!(out.iter().all(|b| *b == 0x55));
    signal(&mut ctl, b'C').await;
    match timeout(Duration::from_secs(30), ctl.read_u8())
        .await
        .unwrap()
        .unwrap()
    {
        b'S' => {
            // A full matched frame reaches the closed publication gate.
            assert!(matches!(
                poll(&mut rx, &mut out),
                Err(Error::Read(CacheReadError::Gate(_)))
            ));
        }
        b'F' => {
            // Source refusal and even its committed return cannot complete
            // our receive. The dedicated local CQ must report its flush.
            assert_eq!(rx.poll(&mut out).unwrap(), Progress::Pending);
            let mut drain = rx.discard_receive().unwrap();
            assert!(matches!(
                live(&ALL, async |i| n.c.poll_recall(i, &n.h, o.serial).await)
                    .await
                    .1,
                RecallPoll::Draining
            ));
            assert_eq!(
                drain
                    .wait_until(std::time::Instant::now() + Duration::from_secs(5))
                    .unwrap(),
                tidefs_rdma_stage::peer::DiscardedReceive::Flushed
            );
            println!("five guests: source refused the prepared SEND; sink still pinned after source return and locally matched its flushed receive");
        }
        other => panic!("unexpected source result {other}"),
    }
    assert!(out.iter().all(|b| *b == 0x55));
    let (_, RecallPoll::Ready(p)) =
        live(&ALL, async |i| n.c.poll_recall(i, &n.h, o.serial).await).await
    else {
        panic!("matched completion did not retire pin")
    };
    signal(&mut ctl, b'L').await;
    expect(&mut ctl, b'G').await;
    let (_, idx) = live(&ALL, async |i| n.c.finish_return(i, &p).await).await;
    signal(&mut ctl, b'D').await;
    expect(&mut ctl, b'N').await;
    // Fresh authorization for the unchanged root, same cache, no payload RPC.
    let (_, TryGrant::Granted(next)) = live(&ALL, async |i| {
        n.c.try_acquire(i, &n.h, Access::Read, inc(2)).await
    })
    .await
    else {
        panic!("fresh reader unavailable")
    };
    assert_ne!(next.serial, o.serial);
    assert_eq!(next.view.root_digest, o.view.root_digest);
    assert_eq!(missing(next.serial), expected);
    let (_, p) = live(&ALL, async |i| {
        n.c.prepare_return(i, &n.h, next.serial).await
    })
    .await;
    live(&ALL, async |i| {
        n.c.finish_return(i, p.as_ref().unwrap()).await
    })
    .await;
    println!("S9-SINK-RETURNED");
    std::io::stdout().flush().unwrap();
    println!("five guests: posted receive drained without publication; sentinel unchanged and exact frame still missing under fresh grant; sink returned at {idx}");
}
