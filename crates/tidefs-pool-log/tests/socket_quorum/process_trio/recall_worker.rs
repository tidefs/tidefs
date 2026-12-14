// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A separate holder receives only its own key. The parent controls the last
//! application read and kills a voter, not the worker's polls or returns.
use super::*;
use tidefs_pool_log::write_rpc::QueueResult;

use super::reader_process::*;

#[test]
#[ignore = "private holder process for the automatic recall test"]
fn reader_worker() {
    assert_eq!(std::env::var("TIDEFS_TEST_AUTO_READER").as_deref(), Ok("1"));
    let (h, client) = configured_reader();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(hold_until_recalled(&h, &client));
}
async fn hold_until_recalled(h: &Holder, client: &Client) {
    let (id, offer) = timeout(Duration::from_secs(16), async {
        loop {
            for id in 1..=3 {
                match client.try_acquire(id, h, Access::Read, Nz::MIN).await {
                    Ok(TryGrant::Granted(o)) => return (id, o),
                    Ok(d) => panic!("reader: {d:?}"),
                    Err(_) => (),
                }
            }
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    let cache = tidefs_delegation_rpc::VolumeCache::default();
    let refs = client
        .canonical_block_witness(id, h, offer, 0)
        .await
        .unwrap();
    let staged = cache
        .prepare_witnessed_block::<tidefs_delegation_rpc::CacheReadError>(
            h,
            offer,
            refs,
            |_, part| {
                part.fill(0);
                Ok(())
            },
        )
        .unwrap();
    let mut w = client.recall_worker(h, offer, id).unwrap();
    assert!(client.recall_worker(h, offer, id).is_err());
    report("ready", format!("{id} {}", offer.serial));
    let application = async {
        loop {
            match h.begin(offer.serial, Access::Read) {
                Ok(u) => u.complete().unwrap(),
                Err(tidefs_delegation_rpc::GateError::Retired) => break,
                other => panic!("unexpected holder state: {:?}", other.err()),
            }
            sleep(Duration::from_millis(15)).await
        }
        report("closed", offer.serial.to_string());
        // Ordinary application completion signal only. There is deliberately no IPC
        // accepting a recall, instructing a poll, returning a permit or changing leader.
        tokio::task::spawn_blocking(|| {
            let mut b = [0];
            std::io::stdin().read_exact(&mut b).unwrap();
            assert_eq!(b, [1])
        })
        .await
        .unwrap();
        let mut dst = [0x55; 4096];
        assert!(staged.publish(&mut dst).is_err());
        assert_eq!(dst, [0x55; 4096]);
    };
    let (_, done) = timeout(Duration::from_secs(30), async {
        tokio::join!(application, w.run())
    })
    .await
    .unwrap();
    assert_eq!(done.recall.scope, offer.scope);
    assert_eq!(done.recall.grant, offer.serial);
    assert_eq!(w.run().await, done);
    report(
        "released",
        format!(
            "{} {} {}",
            offer.serial, done.recall.correlation, done.index
        ),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reader_worker_drains_pinned_read_and_delivers_return_after_leader_death() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (domain, _) = canonical::seed(dir.path(), [42; 16]);
    let mut trio = Trio::start_fixture(dir.path(), 1, &ca, &c, false, &domain);
    let d = dir.path().join("reader");
    fs::create_dir(&d).unwrap();
    let mut process = spawn_reader(
        &d,
        "process_trio::recall_worker::reader_worker",
        "TIDEFS_TEST_AUTO_READER",
        &ca,
        &c[7],
        &trio,
    );
    let ch = process.0.as_mut().unwrap();
    let ready = report_from(&d.join("ready"), ch).await;
    let (id, grant) = ready.split_once(' ').unwrap();
    let id: u64 = id.parse().unwrap();
    let grant = grant.parse::<Nz>().unwrap();
    let wc = trio.client(&roots, &c[6]);
    let w = Holder::start(
        dir.path(),
        scope_for(&domain),
        roots.clone(),
        vec![c[6].cert.clone()],
        c[6].key.clone_key(),
    )
    .unwrap();
    let QueueResult::Waiting(ticket) = wc.queue_writer(id, &w, Nz::MIN).await.unwrap() else {
        panic!("writer passed an active reader")
    };
    assert_eq!(report_from(&d.join("closed"), ch).await, grant.to_string());
    trio.workers[id as usize - 1].kill();
    let new = timeout(Duration::from_secs(16), async {
        loop {
            for slot in 1..=3 {
                if slot == id {
                    continue;
                }
                match wc.queue_writer(slot, &w, Nz::MIN).await {
                    Ok(QueueResult::Waiting(t)) if t == ticket => return slot,
                    Ok(d) => panic!("ticket did not survive reader drain: {d:?}"),
                    Err(_) => (),
                }
            }
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    ch.stdin.as_mut().unwrap().write_all(&[1]).unwrap();
    let result = report_from(&d.join("released"), ch).await;
    let r: Vec<u64> = result
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    assert_eq!(r.len(), 3);
    assert_eq!(r[0], grant.get());
    assert!(r[1] >= ticket.get() && r[2] > r[1]);
    assert!(ch.wait().unwrap().success());
    // The automatic worker checkpointed the exact round before sending it.
    let saved = tidefs_delegation_rpc::ReturnPermit::recover(
        &d,
        reader_scope_for(&domain),
        grant,
        roots.clone(),
        vec![c[7].cert.clone()],
        c[7].key.clone_key(),
    )
    .unwrap();
    assert_eq!(saved.binding().0.correlation.get(), r[1]);
    let reader = trio.client(&roots, &c[7]);
    assert_eq!(reader.finish_return(new, &saved).await.unwrap().get(), r[2]);
    let QueueResult::Granted(o) = wc.queue_writer(new, &w, Nz::MIN).await.unwrap() else {
        panic!("autonomous reader return did not unblock writer")
    };
    assert!(o.view.applied_index.get() > r[2]);
    let data = holder_process::expected_block();
    let mut write = domain
        .prepare_write(&w, o.serial, Nz::MIN, o.view.root_digest, 0, &data)
        .unwrap();
    let ack = wc.write(new, write.request()).await.unwrap();
    let written = write.resolve(&ack).unwrap();
    assert_eq!(written.status, WriteStatus::Written);
    let mut dst = [0x55; 4096];
    wc.read_writer(new, &w, o.serial, written.root, 0, &mut dst)
        .await
        .unwrap();
    assert_eq!(dst, data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_return_reply_does_not_block_the_next_grants_watch() {
    use tidefs_delegation_rpc::{IncomingReturn, ALPN as RETURN_ALPN};
    use tidefs_pool_log::write_rpc::{RecallPoll, CLOSE_ALPN};
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (domain, _) = canonical::seed(dir.path(), [42; 16]);
    let t = Trio::start_fixture(dir.path(), 1, &ca, &c, true, &domain);
    let open = |scope, i: usize| {
        Holder::start(
            dir.path(),
            scope,
            roots.clone(),
            vec![c[i].cert.clone()],
            c[i].key.clone_key(),
        )
        .unwrap()
    };
    let h = open(scope_for(&domain), 6);
    let client = t.client(&roots, &c[6]);
    let (id, TryGrant::Granted(first)) =
        retry(async |id| client.try_acquire(id, &h, Access::Read, Nz::MIN).await).await
    else {
        panic!("no initial grant")
    };
    let slot = (id - 1) as usize;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut routes = t.recall.unwrap();
    let original = Peer {
        addr: routes[slot],
        ..t.service[slot].clone()
    };
    routes[slot] = listener.local_addr().unwrap();
    let delayed = t
        .client(&roots, &c[6])
        .with_recall_addresses(routes)
        .unwrap();
    let mut old = delayed.recall_worker(&h, first, id).unwrap();
    let mut pin = Some(h.begin(first.serial, Access::Read).unwrap());
    assert!(client
        .prepare_return(id, &h, first.serial)
        .await
        .unwrap()
        .is_none());
    let ingress = scripted_protocols(roots.clone(), &c[3 + slot], &[CLOSE_ALPN, RETURN_ALPN]);
    let intercept = async {
        let mut polls = 0;
        loop {
            let mut call = ingress
                .accept(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            let tls = call.get_ref().1;
            assert_eq!(tls.peer_certificates().unwrap()[0], c[6].cert);
            match tls.alpn_protocol().unwrap() {
                CLOSE_ALPN => {
                    // The first observation cannot yield a permit. Release the
                    // read only when the worker comes back for another poll.
                    polls += 1;
                    if polls == 2 {
                        pin.take().unwrap().complete().unwrap();
                    }
                    let mut peer = observe_slot(async || {
                        test_stream(&original, (&roots, &c[6]), CLOSE_ALPN).await
                    })
                    .await;
                    tokio::io::copy_bidirectional(&mut call, &mut peer)
                        .await
                        .unwrap();
                }
                RETURN_ALPN => {
                    assert!(polls >= 2, "return before the pinned read drained");
                    let presented = IncomingReturn::receive(&mut call).await.unwrap();
                    let (_, RecallPoll::Ready(permit)) =
                        retry(async |i| client.poll_recall(i, &h, first.serial).await).await
                    else {
                        panic!("expected a drained, still-pending grant")
                    };
                    let (binding, leaf) = permit.binding();
                    assert_eq!(
                        (
                            &presented.binding().recall,
                            &presented.binding().holder_leaf
                        ),
                        (binding, leaf)
                    );
                    let (_, release) =
                        retry(async |i| client.finish_return(i, &permit).await).await;
                    break (release, binding.clone(), call);
                }
                _ => panic!("unexpected recall service protocol"),
            }
        }
    };
    let (release, binding, held) = timeout(Duration::from_secs(8), async {
        tokio::select! {
            r = old.run() => panic!("worker reported a withheld ACK: {r:?}"),
            committed = intercept => committed,
        }
    })
    .await
    .unwrap();
    drop(held);
    drop(listener);
    let TryGrant::Granted(next) = client
        .try_acquire(id, &h, Access::Read, inc(2))
        .await
        .unwrap()
    else {
        panic!("reader did not reacquire")
    };
    assert!(next.serial > first.serial && next.view.applied_index > release);
    let mut current = client
        .recall_worker(&h, next, id)
        .expect("unacknowledged old return blocked the next observer");
    assert!(client.recall_worker(&h, next, id).is_err());
    let receipt = timeout(Duration::from_secs(8), old.run()).await.unwrap();
    assert_eq!((&receipt.recall, receipt.index), (&binding, release));
    assert_eq!(old.run().await, receipt);
    drop(old);
    assert!(
        client.recall_worker(&h, next, id).is_err(),
        "dropping old receipt cleared the current registration"
    );
    assert!(matches!(
        observe_slot(|| client.poll_recall(id, &h, next.serial)).await,
        RecallPoll::NoRecall
    ));
    // Queue on the data listener instead of self-closing the new grant on
    // the one-worker recall listener. Only its watcher will drain and return it.
    let w = open(second_scope_for(&domain), 8);
    let writer = t.client(&roots, &c[8]);
    let queue = async || {
        retry(async |i| writer.queue_writer(i, &w, Nz::MIN).await)
            .await
            .1
    };
    let QueueResult::Waiting(ticket) = queue().await else {
        panic!("writer bypassed the new reader")
    };
    let second = timeout(Duration::from_secs(8), current.run())
        .await
        .unwrap();
    assert_eq!(second.recall.grant, next.serial);
    assert!(ticket > next.view.applied_index && second.recall.correlation >= ticket);
    assert!(second.index > second.recall.correlation);
    assert_eq!(current.run().await, second);
    let QueueResult::Granted(o) = queue().await else {
        panic!("writer still waiting after new grant returned")
    };
    assert!(o.view.applied_index > second.index);
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_checkpoint_keeps_writer_waiting_until_same_worker_retries() {
    use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
    use std::mem::MaybeUninit;
    use tidefs_delegation_rpc::ReturnPermit;

    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (domain, _) = canonical::seed(dir.path(), [42; 16]);
    let trio = Trio::start_fixture(dir.path(), 1, &ca, &c, false, &domain);
    let reader_dir = tempfile::tempdir().unwrap();
    let h = Holder::start(
        reader_dir.path(),
        reader_scope_for(&domain),
        roots.clone(),
        vec![c[7].cert.clone()],
        c[7].key.clone_key(),
    )
    .unwrap();
    let w = Holder::start(
        dir.path(),
        scope_for(&domain),
        roots.clone(),
        vec![c[6].cert.clone()],
        c[6].key.clone_key(),
    )
    .unwrap();
    let reader = trio.client(&roots, &c[7]);
    let writer = trio.client(&roots, &c[6]);
    let (id, TryGrant::Granted(o)) =
        retry(async |i| reader.try_acquire(i, &h, Access::Read, Nz::MIN).await).await
    else {
        panic!("reader not granted")
    };
    let mut worker = reader.recall_worker(&h, o, id).unwrap();
    let queue = async || {
        retry(async |i| writer.queue_writer(i, &w, Nz::MIN).await)
            .await
            .1
    };
    let QueueResult::Waiting(ticket) = queue().await else {
        panic!("writer bypassed reader")
    };

    // The outbox rejects this directory before creating a temporary file,
    // even as root. Watch its permanent lock marker instead: each attempt
    // opens it read-only and closes it after checking the destination.
    let marker = fs::read_dir(reader_dir.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(marker.extension().unwrap(), "once");
    let slot = marker.with_extension("returned");
    fs::create_dir(&slot).unwrap();
    let watch = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).unwrap();
    // Include OPEN so the kernel cannot coalesce consecutive close events.
    inotify::add_watch(&watch, &marker, WatchFlags::OPEN | WatchFlags::CLOSE_NOWRITE).unwrap();
    let failures = async {
        let mut buf = [MaybeUninit::uninit(); 512];
        let mut events = inotify::Reader::new(watch, &mut buf);
        for _ in 0..2 {
            loop {
                match events.next() {
                    Ok(event) if event.events() == ReadFlags::CLOSE_NOWRITE => break,
                    Ok(event) => assert_eq!(event.events(), ReadFlags::OPEN),
                    Err(rustix::io::Errno::AGAIN) => sleep(Duration::from_millis(10)).await,
                    Err(e) => panic!("checkpoint directory watch failed: {e}"),
                }
            }
        }
    };
    timeout(Duration::from_secs(8), async {
        tokio::select! {
            r = worker.run() => panic!("worker reported release with an unsaved permit: {r:?}"),
            () = failures => (),
        }
    })
    .await
    .expect("worker did not retry the failed checkpoint");
    assert!(slot.is_dir());
    assert!(h.begin(o.serial, Access::Read).is_err());
    assert_eq!(queue().await, QueueResult::Waiting(ticket));

    // Resume the same worker, not a new holder or a manual release sender.
    fs::remove_dir(&slot).unwrap();
    let done = timeout(Duration::from_secs(12), worker.run())
        .await
        .unwrap();
    let saved = ReturnPermit::recover(
        reader_dir.path(),
        reader_scope_for(&domain),
        o.serial,
        roots,
        vec![c[7].cert.clone()],
        c[7].key.clone_key(),
    )
    .unwrap();
    assert_eq!(saved.binding().0, &done.recall);
    assert_eq!(
        retry(async |i| reader.finish_return(i, &saved).await)
            .await
            .1,
        done.index
    );
    let QueueResult::Granted(g) = queue().await else {
        panic!("committed return did not unblock writer")
    };
    assert!(done.index > ticket && g.view.applied_index > done.index);
}
