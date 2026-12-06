// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "guest four: writer then RDMA source during leader failover"]
async fn serve() {
    let dir = tempfile::tempdir().unwrap();
    let mut input = Input::open(4);
    let w = input.node(dir.path(), scope());
    let src = input.node(dir.path(), second_scope());
    let block = input.last();
    assert_eq!(block.len(), 4096);
    let (_, TryGrant::Granted(g)) = live(&ALL, async |id| {
        w.c.try_acquire(id, &w.h, Access::Write, Nz::MIN).await
    })
    .await
    else {
        panic!("no writer")
    };
    let mut op = domain()
        .prepare_write(&w.h, g.serial, Nz::MIN, g.view.root_digest, 0, &block)
        .unwrap();
    let (_, ack) = live(&ALL, async |id| w.c.write(id, op.request()).await).await;
    let before = op.resolve(&ack).unwrap();
    assert_eq!(before.status, WriteStatus::Written);
    let (_, p) = live(&ALL, async |id| {
        w.c.prepare_return(id, &w.h, g.serial).await
    })
    .await;
    live(&ALL, async |id| {
        w.c.finish_return(id, p.as_ref().unwrap()).await
    })
    .await;
    let cache = VolumeCache::default();
    let o = prepare(&src, &cache).await;
    assert_eq!(o.view.root_digest, before.root);
    let data = TcpListener::bind(addr(4, DATA)).await.unwrap();
    let ctrl = TcpListener::bind(addr(4, CTRL)).await.unwrap();
    let (mut ctl, from) = timeout(Duration::from_secs(30), ctrl.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(from.ip(), addr(5, 0).ip());
    expect(&mut ctl, b'M').await;
    let mut preferred = 1;
    let mut dead = None;
    let mut observed = vec![];
    let mut loads = vec![];
    for phase in 0..2 {
        let q = Lookup {
            own: o,
            other: reader_scope(),
            side: Role::Source,
        };
        let (id, pair) = src.c.locate_read_pair(preferred, q).await.unwrap();
        if phase == 1 {
            assert_ne!(Some(id), dead);
        }
        signal(&mut ctl, b'P').await;
        let (s, from) = timeout(Duration::from_secs(20), data.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(from.ip(), addr(5, 0).ip());
        let svc = DemandPeer {
            holder: &src.h,
            pair: &pair,
            identity: &src.identity,
            gids: gates(),
            cache: &cache,
        };
        let sent = tokio::task::block_in_place(|| {
            svc.serve_with(socket(s), |r| {
                loads.push(r.key.ordinal);
                tokio::runtime::Handle::current()
                    .block_on(src.c.warm_inline_frame(id, &cache, &src.h, o.serial, r))
            })
        })
        .unwrap();
        observed.push(sent);
        expect(&mut ctl, b'F').await;
        if phase == 0 {
            let (leader, _) = src.c.locate_read_pair(id, q).await.unwrap();
            stop_guest(leader);
            dead = Some(leader);
            preferred = leader;
        }
    }
    assert_eq!(observed, [0, 1]);
    assert_eq!(loads, observed);
    expect(&mut ctl, b'V').await;
    let survivors: Vec<_> = ALL.into_iter().filter(|x| Some(*x) != dead).collect();
    let pin = src.h.begin(o.serial, Access::Read).unwrap();
    let (_, QueueResult::Waiting(t)) = live(&survivors, async |id| {
        w.c.queue_writer(id, &w.h, inc(2)).await
    })
    .await
    else {
        panic!("reader bypassed")
    };
    assert!(matches!(
        live(&survivors, async |id| src
            .c
            .poll_recall(id, &src.h, o.serial)
            .await)
        .await
        .1,
        RecallPoll::Draining
    ));
    signal(&mut ctl, b'R').await;
    // The test runner relays this only after guest 5 receives its committed
    // return receipt. It cannot change a voter row or release our source pin.
    let mut milestone = String::new();
    std::io::stdin().read_line(&mut milestone).unwrap();
    assert_eq!(milestone.trim_end(), "SINK-RETURNED");
    assert_eq!(
        live(&survivors, async |id| w
            .c
            .queue_writer(id, &w.h, inc(2))
            .await)
        .await
        .1,
        QueueResult::Waiting(t)
    );
    pin.complete().unwrap();
    let (_, RecallPoll::Ready(p)) = live(&survivors, async |id| {
        src.c.poll_recall(id, &src.h, o.serial).await
    })
    .await
    else {
        panic!("source did not drain")
    };
    assert_eq!(
        live(&survivors, async |id| w
            .c
            .queue_writer(id, &w.h, inc(2))
            .await)
        .await
        .1,
        QueueResult::Waiting(t)
    );
    let (_, idx) = live(&survivors, async |id| src.c.finish_return(id, &p).await).await;
    let (_, QueueResult::Granted(g)) = live(&survivors, async |id| {
        w.c.queue_writer(id, &w.h, inc(2)).await
    })
    .await
    else {
        panic!("writer not granted")
    };
    let mut op = domain()
        .prepare_write(
            &w.h,
            g.serial,
            Nz::MIN,
            before.root,
            0,
            b"after peer read and recall",
        )
        .unwrap();
    let (_, ack) = live(&survivors, async |id| w.c.write(id, op.request()).await).await;
    let after = op.resolve(&ack).unwrap();
    assert_eq!(after.status, WriteStatus::Written);
    assert!(after.index > idx);
    println!("five guests: two cold source fills {loads:?} across stop of {}; writer waited for both returns, then committed at {}",dead.unwrap(),after.index);
}
