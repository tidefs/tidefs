// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{reader_process::retry, *};
use tidefs_pool_log::write_rpc::{QueueResult as Q, ACQUIRE_ALPN};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_grant_reply_after_withdraw_and_return_cannot_open_the_holder() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (d, _) = canonical::seed(dir.path(), [42; 16]);
    let writer = scope_for(&d);
    let trio = Trio::start_fixture(dir.path(), 1, &ca, &c, false, Some(&d));
    let open = |s, i: usize| {
        Holder::start(
            dir.path(),
            s,
            roots.clone(),
            vec![c[i].cert.clone()],
            c[i].key.clone_key(),
        )
        .unwrap()
    };
    let w = open(writer, 6);
    let w2 = open(
        Scope {
            holder: [45; 16],
            ..writer
        },
        8,
    );
    let wc = trio.client(&roots, &c[6]);
    let other = trio.client(&roots, &c[8]);
    // The first holder discovers the leader and relinquishes its grant. The
    // delayed request below is a different principal's first numbered attempt.
    let (_, first) = trio.writer(&other, &w2).await;
    let (_, p) = retry(async |id| other.prepare_return(id, &w2, first.serial).await).await;
    let p = p.unwrap();
    let (id, _) = retry(async |id| other.finish_return(id, &p).await).await;
    let slot = id as usize - 1;
    let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut routes = trio.service.clone();
    routes[slot].addr = relay.local_addr().unwrap();
    let delayed = Client::new(
        d.clone(),
        routes,
        roots.clone(),
        vec![c[6].cert.clone()],
        c[6].key.clone_key(),
    )
    .unwrap();
    let (issued, seen) = tokio::sync::oneshot::channel();
    let (unblock, ready) = tokio::sync::oneshot::channel();
    let forward = async {
        let mut s = scripted_service(roots.clone(), &c[3 + slot], ACQUIRE_ALPN)
            .accept(relay.accept().await.unwrap().0)
            .await
            .unwrap();
        let mut call = [0; 84 + 73];
        s.read_exact(&mut call).await.unwrap();
        assert_eq!(call[124], 3);
        let mut peer = test_stream(&trio.service[slot], (&roots, &c[6]), ACQUIRE_ALPN)
            .await
            .unwrap();
        peer.write_all(&call).await.unwrap();
        peer.shutdown().await.unwrap();
        let mut reply = [0; 84 + 81];
        peer.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply[116], 1);
        let serial = inc(u64::from_le_bytes(reply[117..125].try_into().unwrap()));
        issued.send(serial).unwrap();
        ready.await.unwrap();
        s.write_all(&reply).await.unwrap();
        s.shutdown().await.unwrap();
    };
    let withdraw = async {
        let g = seen.await.unwrap();
        assert!(w.begin(g, Access::Write).is_err());
        let (_, out) = retry(async |id| wc.withdraw_writer(id, &w, Nz::MIN).await).await;
        assert_eq!(out, Q::Issued(g));
        assert!(w.begin(g, Access::Write).is_err());
        assert_eq!(
            retry(async |id| other.try_acquire(id, &w2, Access::Write, inc(2)).await)
                .await
                .1,
            TryGrant::Busy
        );
        let (_, p) = retry(async |id| wc.prepare_return(id, &w, g).await).await;
        let p = p.expect("uninstalled writer has no local IO");
        retry(async |id| wc.finish_return(id, &p).await).await;
        let (_, TryGrant::Granted(other_g)) =
            retry(async |id| other.try_acquire(id, &w2, Access::Write, inc(3)).await).await
        else {
            panic!("return did not free writer")
        };
        assert!(other_g.serial > g);
        w2.begin(other_g.serial, Access::Write)
            .unwrap()
            .complete()
            .unwrap();
        unblock.send(()).unwrap();
        g
    };
    let (_, g, answer) = tokio::join!(forward, withdraw, delayed.queue_writer(id, &w, Nz::MIN));
    assert_eq!(
        answer.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(w.begin(g, Access::Write).is_err());
    assert_eq!(
        retry(async |id| wc.queue_writer(id, &w, Nz::MIN).await)
            .await
            .1,
        Q::Stale
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_waiting_and_withdraw_replies_survive_cold_voter_replay() {
    use tidefs_pool_log::write_rpc::RecallPoll;
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (d, _) = canonical::seed(dir.path(), [42; 16]);
    let writer = scope_for(&d);
    let trio = Trio::start_fixture(dir.path(), 1, &ca, &c, false, Some(&d));
    let open = |s, i: usize| {
        Holder::start(
            dir.path(),
            s,
            roots.clone(),
            vec![c[i].cert.clone()],
            c[i].key.clone_key(),
        )
        .unwrap()
    };
    let r = open(
        Scope {
            holder: [44; 16],
            ..writer
        },
        7,
    );
    let w = open(writer, 6);
    let rc = trio.client(&roots, &c[7]);
    let wc = trio.client(&roots, &c[6]);
    let n = Nz::MIN;
    let (_, TryGrant::Granted(o)) =
        retry(async |id| rc.try_acquire(id, &r, Access::Read, n).await).await
    else {
        panic!("no read grant")
    };
    let pin = r.begin(o.serial, Access::Read).unwrap();
    // Close the queue stream without reading any reply. A reader poll detects
    // actual committed recall, without ever giving the writer its ticket.
    let (id, ()) = retry(async |id| match rc.poll_recall(id, &r, o.serial).await? {
        RecallPoll::NoRecall => {
            lose_acquire_reply(
                &d,
                &trio.service[id as usize - 1],
                id,
                (&roots, &c[6]),
                writer,
                n,
                3,
            )
            .await;
            Err(std::io::ErrorKind::WouldBlock.into())
        }
        RecallPoll::Draining => Ok(()),
        _ => panic!("outstanding read lost"),
    })
    .await;
    // Discard the withdrawal acknowledgement too. A duplicate queue attempt
    // cannot activate while the pin is held, and Stale proves withdrawal won.
    lose_acquire_reply(
        &d,
        &trio.service[id as usize - 1],
        id,
        (&roots, &c[6]),
        writer,
        n,
        5,
    )
    .await;
    retry(async |id| match wc.queue_writer(id, &w, n).await? {
        Q::Stale => Ok(()),
        Q::Waiting(_) => {
            lose_acquire_reply(
                &d,
                &trio.service[id as usize - 1],
                id,
                (&roots, &c[6]),
                writer,
                n,
                5,
            )
            .await;
            Err(std::io::ErrorKind::WouldBlock.into())
        }
        x => panic!("unexpected queue decision {x:?}"),
    })
    .await;
    drop(trio);
    let cold = Trio::start_fixture(dir.path(), 2, &ca, &c, false, Some(&d));
    let wc = cold.client(&roots, &c[6]);
    let rc = cold.client(&roots, &c[7]);
    assert_eq!(
        retry(async |id| wc.withdraw_writer(id, &w, n).await)
            .await
            .1,
        Q::Cancelled
    );
    assert!(matches!(
        retry(async |id| rc.poll_recall(id, &r, o.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    let (_, Q::Waiting(t)) = retry(async |id| wc.queue_writer(id, &w, inc(2)).await).await else {
        panic!("cold replay released the reader")
    };
    assert_eq!(
        retry(async |id| wc.withdraw_writer(id, &w, n).await)
            .await
            .1,
        Q::Stale
    );
    pin.complete().unwrap();
    let (_, RecallPoll::Ready(p)) = retry(async |id| rc.poll_recall(id, &r, o.serial).await).await
    else {
        panic!("reader failed to drain")
    };
    assert_eq!(
        retry(async |id| wc.queue_writer(id, &w, inc(2)).await)
            .await
            .1,
        Q::Waiting(t)
    );
    retry(async |id| rc.finish_return(id, &p).await).await;
    assert!(matches!(
        retry(async |id| wc.queue_writer(id, &w, inc(2)).await)
            .await
            .1,
        Q::Granted(_)
    ));
}
