// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_rdma_stage::{Progress, peer::DiscardedReceive};
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "guest four: killed with one prepared SEND, no writer key"]
async fn source() {
    armed_source(false).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "guest four: killed before SEND for an actual Linux block read"]
async fn block_source() {
    armed_source(true).await
}
async fn armed_source(block_read: bool) {
    let d = tempfile::tempdir().unwrap();
    let mut b = Input::profile(4, LOSS);
    let n = b.node(d.path(), second_scope());
    assert_eq!(b.last().len(), 32);
    let data = TcpListener::bind(addr(4, DATA)).await.unwrap();
    let ctrl = TcpListener::bind(addr(4, CTRL)).await.unwrap();
    let (mut ctl, a) = timeout(Duration::from_secs(30), ctrl.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.ip(), addr(5, 0).ip());
    expect(&mut ctl, b'M').await;
    let cache = VolumeCache::default();
    let at = if block_read { 5 * 4096 } else { 0 };
    let o = prepare_at(&n, &cache, at).await;
    let q = Lookup {
        own: o,
        other: reader_scope(),
        side: Role::Source,
    };
    let (id, pair) = live(&ALL, async |i| n.c.read_pair(i, q).await).await;
    signal(&mut ctl, b'P').await;
    let (s, a) = timeout(Duration::from_secs(15), data.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.ip(), addr(5, 0).ip());
    let ep = DemandPeer {
        holder: &n.h,
        pair: &pair,
        identity: &n.identity,
        gids: gates(),
        cache: &cache,
    };
    let (ord, prepared) = tokio::task::block_in_place(|| {
        ep.prepare_send_with(socket(s), |r| {
            tokio::runtime::Handle::current()
                .block_on(n.c.warm_inline_frame(id, &cache, &n.h, o.serial, r))
        })
    })
    .unwrap();
    if block_read {
        assert_eq!(ord, 5);
    } else {
        assert_eq!(ord, 0);
        expect(&mut ctl, b'Q').await;
    }
    println!("S9-KILL-SOURCE");
    std::io::stdout().flush().unwrap();
    let mut ack = String::new();
    std::io::stdin().read_line(&mut ack).unwrap();
    drop(prepared);
    panic!("source should have been reaped instead of replying");
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "guest five: reap only the local receive after source death"]
async fn sink() {
    let d = tempfile::tempdir().unwrap();
    let mut b = Input::profile(5, LOSS);
    let w = b.node(d.path(), scope());
    let n = b.node(d.path(), reader_scope());
    let block = b.last();
    assert_eq!(block.len(), 4096);
    let root = seed(&w, &block).await;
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
    assert_eq!(o.view.root_digest, root);
    signal(&mut ctl, b'M').await;
    expect(&mut ctl, b'P').await;
    let (_, pair) = live(&ALL, async |i| {
        n.c.read_pair(
            i,
            Lookup {
                own: o,
                other: second_scope(),
                side: Role::Sink,
            },
        )
        .await
    })
    .await;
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
    let mut dst = vec![0x55; len];
    assert_eq!(rx.poll(&mut dst).unwrap(), Progress::Pending);
    signal(&mut ctl, b'Q').await;
    let mut ack = String::new();
    std::io::stdin().read_line(&mut ack).unwrap();
    assert_eq!(ack.trim_end(), "SOURCE-REAPED");
    let (_, QueueResult::Waiting(t)) =
        live(&ALL, async |i| w.c.queue_writer(i, &w.h, inc(2)).await).await
    else {
        panic!("lost reader bypassed")
    };
    assert!(matches!(
        live(&ALL, async |i| n.c.poll_recall(i, &n.h, o.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    assert_eq!(rx.poll(&mut dst).unwrap(), Progress::Pending);
    let (timeout_error, observer) = tokio::task::block_in_place(|| {
        rx.finish_receive_until(
            &mut dst,
            std::time::Instant::now() + Duration::from_millis(25),
        )
    })
    .unwrap_err()
    .into_parts();
    assert_eq!(timeout_error.kind(), std::io::ErrorKind::TimedOut);
    let mut drain = observer.expect("timeout discarded the only CQ observer");
    assert_eq!(
        drain
            .wait_until(std::time::Instant::now())
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::TimedOut
    );
    assert!(matches!(
        live(&ALL, async |i| n.c.poll_recall(i, &n.h, o.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    let result = tokio::task::block_in_place(|| {
        drain.wait_until(std::time::Instant::now() + Duration::from_secs(5))
    })
    .unwrap();
    assert_eq!(result, DiscardedReceive::Flushed);
    assert!(dst.iter().all(|b| *b == 0x55));
    let (_, RecallPoll::Ready(p)) =
        live(&ALL, async |i| n.c.poll_recall(i, &n.h, o.serial).await).await
    else {
        panic!("local receive still pinned")
    };
    let (_, idx) = live(&ALL, async |i| n.c.finish_return(i, &p).await).await;
    assert_eq!(
        live(&ALL, async |i| w.c.queue_writer(i, &w.h, inc(2)).await)
            .await
            .1,
        QueueResult::Waiting(t)
    );
    assert!(w.h.begin(o.serial, Access::Write).is_err());
    println!(
        "five guests: source reaped before SEND; matched local flushed receive, returned sink at {idx}; writer ticket {t} still waiting for dead source"
    );
}
