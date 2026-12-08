// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Kill only the receiver after its own gate has reported Draining. No thread
//! polls its discard observer, publishes or returns on the crash arm. The
//! source withholds SEND after the receive post; its return cannot drain the sink.
use super::*;
use tidefs_canonical_frame::encode_into;
use tidefs_pool_log::write_rpc::{QueueResult, RecallPoll};
use tidefs_rdma_stage::peer::{DemandEndpoint, DiscardedReceive, IncomingDemand};
fn signal(w: &mut Child, b: u8) {
    w.stdin.as_mut().unwrap().write_all(&[b]).unwrap()
}
fn await_signal(b: u8) {
    let mut x = [0];
    std::io::stdin().read_exact(&mut x).unwrap();
    assert_eq!(x, [b]);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "private receiver process for the crash/control experiment"]
async fn sink() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_RC_CRASH_SINK").as_deref(),
        Ok("1")
    );
    let (domain, roots, me, peers) = reader_credentials();
    let addr: SocketAddr = String::from_utf8(get(&mut std::io::stdin()))
        .unwrap()
        .parse()
        .unwrap();
    let identity = Identity::new(roots.clone(), vec![me.cert.clone()], me.key.clone_key()).unwrap();
    let h = Holder::start(
        Path::new("."),
        reader_scope_for(&domain),
        roots.clone(),
        vec![me.cert.clone()],
        me.key.clone_key(),
    )
    .unwrap();
    let source = second_scope_for(&domain);
    let c = Client::new(domain, peers, roots, vec![me.cert], me.key).unwrap();
    let (id, o) = acquire(&c, &h, Nz::MIN).await;
    let reference = c.canonical_block_witness(id, &h, o, 0).await.unwrap()[0];
    let (_, pair) = retry(async |id| {
        c.read_pair(
            id,
            Lookup {
                own: o,
                other: source,
                side: Role::Sink,
            },
        )
        .await
    })
    .await;
    let ep = DemandEndpoint {
        holder: &h,
        pair: &pair,
        identity: &identity,
        gids: gids(),
    };
    let mut dst = [0x5a; MAX_PAYLOAD];
    let (error, drain) = tokio::task::block_in_place(|| {
        ep.try_receive_witnessed(
            || TcpStream::connect_timeout(&addr, Duration::from_secs(3)),
            "localhost".try_into().unwrap(),
            reference,
            &mut dst,
        )
        .expect_err("sender intentionally withheld SEND")
        .into_parts()
    });
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert_eq!(dst, [0x5a; MAX_PAYLOAD]);
    let mut drain = drain.expect("the posted receive still needs a definite discard");
    report("discard-pending", o.serial.to_string());
    await_signal(1);
    assert!(matches!(
        retry(async |id| c.poll_recall(id, &h, o.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    assert!(h.begin(o.serial, Access::Read).is_err());
    report("draining", o.serial.to_string());
    // The crash arm never polls this discard observer.
    await_signal(2);
    assert_eq!(
        drain
            .wait_until(Instant::now() + Duration::from_secs(3))
            .unwrap(),
        DiscardedReceive::Flushed
    );
    assert_eq!(dst, [0x5a; MAX_PAYLOAD]);
    let (_, RecallPoll::Ready(p)) = retry(async |id| c.poll_recall(id, &h, o.serial).await).await
    else {
        panic!("polled receive must drain")
    };
    let (_, slot) = retry(async |id| c.finish_return(id, &p).await).await;
    report("released", slot.to_string());
}

async fn experiment(crash: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (domain, _) = canonical::seed(dir.path(), [42; 16]);
    let mut trio = Trio::start_fixture(dir.path(), 1, &ca, &c, false, Some(&domain));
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
    let w = holder(scope_for(&domain), 6);
    let wc = trio.client(&roots, &c[6]);
    let (_, wo) = trio.writer(&wc, &w).await;
    let data = holder_process::expected_block();
    let root = write_then_return(&domain, &wc, &w, wo, 0, &data).await;
    let h = holder(second_scope_for(&domain), 8);
    let rc = trio.client(&roots, &c[8]);
    let (id, o) = acquire(&rc, &h, Nz::MIN).await;
    assert_eq!(o.view.root_digest, root);
    let reference = rc.canonical_block_witness(id, &h, o, 0).await.unwrap()[0];
    let identity =
        Identity::new(roots.clone(), vec![c[8].cert.clone()], c[8].key.clone_key()).unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let d = dir.path().join("sink");
    fs::create_dir(&d).unwrap();
    let mut child = spawn_reader(
        &d,
        "process_trio::peer_cache::receiver_crash::sink",
        "TIDEFS_TEST_RC_CRASH_SINK",
        &ca,
        &c[7],
        &trio,
    );
    let ch = child.0.as_mut().unwrap();
    put(
        ch.stdin.as_mut().unwrap(),
        l.local_addr().unwrap().to_string().as_bytes(),
    );
    let (_, pair) = retry(async |id| {
        rc.read_pair(
            id,
            Lookup {
                own: o,
                other: reader_scope_for(&domain),
                side: Role::Source,
            },
        )
        .await
    })
    .await;
    let sock = timeout(Duration::from_secs(6), l.accept())
        .await
        .unwrap()
        .unwrap()
        .0
        .into_std()
        .unwrap();
    sock.set_nonblocking(false).unwrap();
    let ep = DemandEndpoint {
        holder: &h,
        pair: &pair,
        identity: &identity,
        gids: gids(),
    };
    let prepared = tokio::task::block_in_place(|| {
        let demand = IncomingDemand::accept(&identity, sock, &c[7].cert).unwrap();
        demand
            .prepare_witnessed_send(&ep, reference, |frame| {
                assert_eq!(
                    encode_into(reference.key, &data[..MAX_PAYLOAD], frame),
                    Ok(reference)
                );
                Ok(())
            })
            .unwrap()
    });
    let serial = pair.sink().0.serial.to_string();
    assert_eq!(report_from(&d.join("discard-pending"), ch).await, serial);
    drop(prepared);
    let seq = inc(2);
    let (_, QueueResult::Waiting(ticket)) =
        retry(async |id| wc.queue_writer(id, &w, seq).await).await
    else {
        panic!("writer did not queue")
    };
    signal(ch, 1);
    assert_eq!(report_from(&d.join("draining"), ch).await, serial);
    let (_, RecallPoll::Ready(p)) = retry(async |id| rc.poll_recall(id, &h, o.serial).await).await
    else {
        panic!("sender held no posted work")
    };
    let (_, source_return) = retry(async |id| rc.finish_return(id, &p).await).await;
    assert!(source_return > ticket);
    let (leader, decision) = retry(async |id| wc.queue_writer(id, &w, seq).await).await;
    assert_eq!(decision, QueueResult::Waiting(ticket));
    if !crash {
        signal(ch, 2);
        let released: Nz = report_from(&d.join("released"), ch).await.parse().unwrap();
        assert!(released > source_return);
        assert!(ch.wait().unwrap().success());
        let (_, QueueResult::Granted(next)) =
            retry(async |id| wc.queue_writer(id, &w, seq).await).await
        else {
            panic!("writer still blocked after both returns")
        };
        assert_eq!(next.view.root_digest, root);
        assert_ne!(
            write_then_return(&domain, &wc, &w, next, 4096, &data).await,
            root
        );
        println!("control: RXE flush completion drained the sink; both returns committed before the writer changed the root");
        return;
    }
    child.kill();
    assert!(!d.join("released").exists());
    assert!(
        matches!(Holder::start(&d,reader_scope_for(&domain),roots.clone(),vec![c[7].cert.clone()],c[7].key.clone_key()),Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists)
    );
    assert_eq!(
        retry(async |id| wc.queue_writer(id, &w, seq).await).await.1,
        QueueResult::Waiting(ticket)
    );
    trio.workers[leader as usize - 1].kill();
    let (replacement, decision) = retry(async |id| wc.queue_writer(id, &w, seq).await).await;
    assert_ne!(leader, replacement);
    assert_eq!(decision, QueueResult::Waiting(ticket));
    drop(trio);
    let reopened = Trio::start_fixture(dir.path(), 2, &ca, &c, false, Some(&domain));
    let wc = reopened.client(&roots, &c[6]);
    assert_eq!(
        retry(async |id| wc.queue_writer(id, &w, seq).await).await.1,
        QueueResult::Waiting(ticket)
    );
    assert_eq!(
        retry(async |id| wc.cancel_writer(id, &w, ticket).await)
            .await
            .1,
        QueueResult::Cancelled
    );
    assert_eq!(
        retry(async |id| wc.try_acquire(id, &w, Access::Write, inc(3)).await)
            .await
            .1,
        TryGrant::Busy
    );
    println!("crash: SIGKILL during receive drain; writer ticket {ticket} remained waiting after takeover and cold replay; cancelling did not clear the reader");
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires explicit native RC provider and TIDEFS_TEST_LOCAL_RC_GID"]
async fn dead_receiver_does_not_release_even_after_cold_replay() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    for crash in [false, true] {
        experiment(crash).await;
    }
}
