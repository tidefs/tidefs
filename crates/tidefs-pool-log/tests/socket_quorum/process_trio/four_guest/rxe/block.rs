// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Guest four. Only the writer seeds data; the frame service loads via voters.
use super::*;
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "five private guests: stop a voter inside a Linux O_DIRECT block read"]
async fn source() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = Input::open(4);
    let w = b.node(dir.path(), scope());
    let src = b.node(dir.path(), second_scope());
    let block = b.last();
    assert_eq!(block.len(), 4096);
    let offset = 5 * 4096;
    let root = seed_at(&w, offset, &block).await;
    let cache = VolumeCache::default();
    cache.set_frame_limit(1).unwrap();
    let o = prepare_at(&src, &cache, offset).await;
    assert_eq!(o.view.root_digest, root);
    let data = TcpListener::bind(addr(4, DATA)).await.unwrap();
    let ctrl = TcpListener::bind(addr(4, CTRL)).await.unwrap();
    let (mut ctl, from) = timeout(Duration::from_secs(30), ctrl.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(from.ip(), addr(5, 0).ip());
    signal(&mut ctl, b'I').await;
    let grantor = match timeout(Duration::from_secs(30), ctl.read_u8())
        .await
        .unwrap()
        .unwrap()
    {
        b'M' => None,
        b'B' => Some(ctl.read_u8().await.unwrap() as u64),
        _ => panic!("unknown block fixture cut"),
    };
    let (first, pair) = src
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
    let sink_leaf = pair.sink().1.clone();
    drop(pair);
    let mut dead = grantor;
    if let Some(old) = dead {
        assert_eq!(first, old);
        stop_guest(old);
        signal(&mut ctl, b'S').await;
    }
    let service = tidefs_pool_log::write_rpc::FrameSource {
        client: &src.c,
        holder: &src.h,
        offer: o,
        sink: reader_scope(),
        cache: &cache,
        identity: &src.identity,
        gids: gates(),
    };
    // The consumer holds the verified fd but has not started the target read.
    // A block-zero probe should only see a hole, not fetch either frame.
    tokio::select! {
        _ = expect(&mut ctl, b'A') => (),
        _ = data.accept() => panic!("target frame needed before consumer read"),
    }
    signal(&mut ctl, b'G').await;
    let mut slot = first;
    for ordinal in [5, 6] {
        let (s, from) = timeout(Duration::from_secs(30), data.accept())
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
                .start_send(&tokio::runtime::Handle::current(), slot, req)
                .unwrap();
            posted
                .flight
                .wait_send_until(std::time::Instant::now() + Duration::from_secs(3))
                .unwrap();
            posted
        });
        assert_eq!(posted.ordinal, ordinal);
        assert!(posted.loaded_from_voter);
        assert_ne!(dead, Some(posted.voter));
        println!(
            "five guests: O_DIRECT frame {ordinal}, voter {}, matched local SEND",
            posted.voter
        );
        slot = posted.voter;
        if dead.is_none() {
            stop_guest(slot);
            dead = Some(slot);
        }
    }
    tokio::select! {
        _ = expect(&mut ctl, b'V') => (),
        _ = data.accept() => panic!("repeat or hole requested another frame"),
    }
    let ids: Vec<_> = ALL.into_iter().filter(|n| Some(*n) != dead).collect();
    let t = ticket(&ids, &w).await;
    let (_, RecallPoll::Ready(p)) =
        live(&ids, async |i| src.c.poll_recall(i, &src.h, o.serial).await).await
    else {
        panic!("source did not drain")
    };
    let (_, idx) = live(&ids, async |i| src.c.finish_return(i, &p).await).await;
    signal(&mut ctl, b'R').await;
    expect(&mut ctl, b'D').await;
    assert_eq!(ticket(&ids, &w).await, t); // Source returned and device deleted, consumer still alive.
    signal(&mut ctl, b'C').await;
    serial("SINK-RETURNED");
    let (_, QueueResult::Granted(g)) =
        live(&ids, async |i| w.c.queue_writer(i, &w.h, inc(2)).await).await
    else {
        panic!("missing successor grant")
    };
    assert!(g.view.applied_index > idx);
    assert_eq!(g.view.root_digest, root);
    let mut op = domain()
        .prepare_write(
            &w.h,
            g.serial,
            Nz::MIN,
            root,
            offset,
            b"after the direct read",
        )
        .unwrap();
    let (_, ack) = live(&ids, async |i| w.c.write(i, op.request()).await).await;
    let after = op.resolve(&ack).unwrap();
    assert_eq!(after.status, WriteStatus::Written);
    assert_ne!(after.root, root);
    println!("five guests: writer ticket {t} waited after source return {idx} and device removal; wrote at {} after consumer exit and sink return",after.index);
}
