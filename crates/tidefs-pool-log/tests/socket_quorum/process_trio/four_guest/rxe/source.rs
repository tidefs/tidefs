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
    let root = seed(&w, &block).await;
    let cache = VolumeCache::default();
    cache.set_frame_limit(1).unwrap();
    let o = prepare(&src, &cache).await;
    assert_eq!(o.view.root_digest, root);
    let data = TcpListener::bind(addr(4, DATA)).await.unwrap();
    let ctrl = TcpListener::bind(addr(4, CTRL)).await.unwrap();
    let (mut ctl, from) = timeout(Duration::from_secs(30), ctrl.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(from.ip(), addr(5, 0).ip());
    expect(&mut ctl, b'M').await;
    // Bootstrap only the expected TLS leaf. The service never receives an old pair.
    let (mut preferred, initial) = src
        .c
        .locate_read_pair(
            1,
            Lookup {
                own: o,
                other: reader_scope(),
                side: Role::Source,
            },
        )
        .await
        .unwrap();
    let sink_leaf = initial.sink().1.clone();
    drop(initial);
    let service = tidefs_pool_log::write_rpc::FrameSource {
        client: &src.c,
        holder: &src.h,
        offer: o,
        sink: reader_scope(),
        cache: &cache,
        identity: &src.identity,
        gids: gates(),
    };
    let mut dead = None;
    let mut observed = vec![];
    let mut loads = vec![];
    for phase in 0..5 {
        signal(&mut ctl, b'P').await;
        let (s, from) = timeout(Duration::from_secs(20), data.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(from.ip(), addr(5, 0).ip());
        let posted = tokio::task::block_in_place(|| {
            let req = tidefs_rdma_stage::peer::IncomingDemand::accept(
                &src.identity,
                socket(s),
                &sink_leaf,
            )
            .unwrap();
            let mut posted = service
                .start_send(&tokio::runtime::Handle::current(), preferred, req)
                .unwrap();
            if phase == 0 {
                assert_eq!(
                    posted
                        .flight
                        .wait_send_until(std::time::Instant::now())
                        .unwrap_err()
                        .kind(),
                    std::io::ErrorKind::TimedOut
                );
            }
            posted
                .flight
                .wait_send_until(std::time::Instant::now() + Duration::from_secs(3))
                .unwrap();
            posted
        });
        assert_ne!(Some(posted.voter), dead);
        if posted.loaded_from_voter {
            loads.push(posted.ordinal);
        }
        preferred = posted.voter;
        observed.push(posted.ordinal);
        expect(&mut ctl, b'F').await;
        if phase == 0 {
            stop_guest(preferred);
            dead = Some(preferred);
        }
    }
    assert_eq!(observed, [0, 1, 0, 1, 0]);
    assert_eq!(loads, observed);
    expect(&mut ctl, b'V').await;
    let survivors: Vec<_> = ALL.into_iter().filter(|x| Some(*x) != dead).collect();
    let (s, _) = timeout(Duration::from_secs(8), data.accept())
        .await
        .unwrap()
        .unwrap();
    let req = tokio::task::block_in_place(|| {
        tidefs_rdma_stage::peer::IncomingDemand::accept(&src.identity, socket(s), &sink_leaf)
    })
    .unwrap();
    // Frame zero is resident; neither local holder has polled for recall yet.
    let InlineLookup::Hit(check) = cache.inline(&src.h, o.serial, 0, 1).unwrap() else {
        panic!("expected a warm source")
    };
    check.publish(&mut [0]).unwrap();
    let pin = src.h.begin(o.serial, Access::Read).unwrap();
    let (_, QueueResult::Waiting(t)) = live(&survivors, async |id| {
        w.c.queue_writer(id, &w.h, inc(2)).await
    })
    .await
    else {
        panic!("reader bypassed")
    };
    let reason = tokio::task::block_in_place(|| {
        service.start_send(&tokio::runtime::Handle::current(), preferred, req)
    })
    .err()
    .expect("served a waiting writer's recalled pair");
    assert!(matches!(
        reason,
        tidefs_pool_log::write_rpc::FrameSourceError::NoPair{voter} if survivors.contains(&voter)
    ));
    println!("five guests: authenticated request for resident frame refused before either local recall poll: {reason}");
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
            root,
            0,
            b"after peer read and recall",
        )
        .unwrap();
    let (_, ack) = live(&survivors, async |id| w.c.write(id, op.request()).await).await;
    let after = op.resolve(&ack).unwrap();
    assert_eq!(after.status, WriteStatus::Written);
    assert!(after.index > idx);
    println!("five guests: one-frame source fills {loads:?} across stop of {}; writer waited for both returns, then committed at {}",dead.unwrap(),after.index);
}
