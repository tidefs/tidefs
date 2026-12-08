// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Drop a write before or after forwarding it. No injected receipt or callback can
//! release the queue. The production client must use the separate recall lane.
use super::{reader_process::retry, *};
use tidefs_delegation_rpc::INLINE_BLOCK_BYTES as BLOCK;
use tidefs_pool_log::write_rpc::{QueueResult, RecallPoll, ALPN};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
async fn bounded(s: &mut (impl tokio::io::AsyncRead + Unpin), max: usize) -> Vec<u8> {
    let mut b = Vec::new();
    s.take(max as u64 + 1).read_to_end(&mut b).await.unwrap();
    assert!(b.len() <= max);
    b
}
#[derive(Clone, Copy, PartialEq)]
enum Cut {
    BeforeDelivery,
    AfterCommit,
    CancelAfterCommit,
}
async fn lost(cut: Cut) {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let d = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (domain, _) = canonical::seed(d.path(), [42; 16]);
    let mut trio = Trio::start_fixture(d.path(), 1, &ca, &c, true, Some(&domain));
    let wc = trio.client(&roots, &c[6]);
    let next = trio.client(&roots, &c[8]);
    let holder = |s, i: usize| {
        Holder::start(
            d.path(),
            s,
            roots.clone(),
            vec![c[i].cert.clone()],
            c[i].key.clone_key(),
        )
        .unwrap()
    };
    let writer = scope_for(&domain);
    let w = holder(writer, 6);
    let w2 = holder(
        Scope {
            holder: [45; 16],
            ..writer
        },
        8,
    );
    let (slot, o) = trio.writer(&wc, &w).await;
    let id = slot as u64 + 1;
    // One in-process, pinned TLS terminator forwards an entire call or nothing;
    // in either case the calling queue gets no reply bytes. The real voters are
    // independent processes and do not expose their machine or store to the test.
    let fake = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut routes = trio.service.clone();
    // All data routes go to the fixture. A new connection cannot reach a voter
    // unless the test explicitly forwards it.
    let mut listeners = Vec::new();
    for (i, p) in routes.iter_mut().enumerate() {
        if i == slot {
            p.addr = fake.local_addr().unwrap()
        } else {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            p.addr = l.local_addr().unwrap();
            listeners.push(l)
        }
    }
    let look = Client::new(
        domain,
        routes,
        roots.clone(),
        vec![c[6].cert.clone()],
        c[6].key.clone_key(),
    )
    .unwrap()
    .with_recall_addresses(trio.recall.unwrap())
    .unwrap();
    let mut q = look.attach_block_queue(&w, o).unwrap();
    let proxy = async {
        let mut s = scripted_service(roots.clone(), &c[3 + slot], ALPN)
            .accept(fake.accept().await.unwrap().0)
            .await
            .unwrap();
        let b = bounded(&mut s, 84 + 88 + BLOCK).await;
        assert_eq!(b.len(), 84 + 88 + BLOCK);
        let mut idx = None;
        if cut != Cut::BeforeDelivery {
            let mut peer = test_stream(&trio.service[slot], (&roots, &c[6]), ALPN)
                .await
                .unwrap();
            peer.write_all(&b).await.unwrap();
            peer.shutdown().await.unwrap();
            let reply = bounded(&mut peer, 84 + 93).await;
            assert_eq!(reply.len(), 84 + 93);
            assert_eq!(*reply.last().unwrap(), 1);
            idx = Some(inc(u64::from_le_bytes(reply[132..140].try_into().unwrap())));
        }
        (idx, s)
    };
    let payload = [0xa5; BLOCK];
    let idx = if cut == Cut::CancelAfterCommit {
        // The proxy holds the genuine decision off the wire. Cancel the routed
        // write while it is still waiting for that reply, not before staging.
        let (idx, held) = tokio::select! {
            held = proxy => held,
            r = q.write_routed(id, 3, &payload) => panic!("routed write ended before cancellation: {r:?}"),
        };
        drop(held);
        trio.workers[slot].kill();
        idx
    } else {
        let abort = async {
            let (idx, mut s) = proxy.await;
            s.shutdown().await.unwrap();
            idx
        };
        let (idx, error) = tokio::join!(abort, q.write(id, 3, &payload));
        assert!(error.is_err());
        idx
    };
    assert!(q.pending() && q.flush().is_err());
    let resumed = if cut == Cut::CancelAfterCommit {
        // The replacement leader has applied the committed prefix. The holder
        // is still open; a mutating replay is neither required nor allowed by
        // this fixture. Start recovery at the dead original voter.
        let (live, state) = retry(async |i| wc.poll_recall(i, &w, o.serial).await).await;
        assert_ne!(live, id);
        assert!(matches!(state, RecallPoll::NoRecall));
        let r = tokio::select! {
            r = q.retry(id) => r.unwrap(),
            _ = fake.accept() => panic!("resuming the canceled write opened the original data route"),
        };
        for l in &listeners {
            assert!(
                timeout(Duration::from_millis(10), l.accept())
                    .await
                    .is_err(),
                "resumption opened another data route"
            );
        }
        assert_eq!(q.flush().unwrap(), r.index);
        Some(r)
    } else {
        None
    };
    let (active, QueueResult::Waiting(t)) =
        retry(async |i| next.queue_writer(i, &w2, Nz::MIN).await).await
    else {
        panic!("other writer bypassed device")
    };
    assert!(matches!(
        retry(async |i| wc.poll_recall(i, &w, o.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    // Only the independent observer closed the holder; q.recalled was not driven.
    // Dropping the listener makes a fallback to the old data route observable.
    drop(fake);
    drop(listeners);
    if let Some(idx) = idx {
        let written = match resumed {
            Some(r) => r,
            None => retry(async |i| q.retry(i).await).await.1,
        };
        assert_eq!(
            (written.index, written.count, written.status),
            (idx, BLOCK as u32, WriteStatus::Written)
        );
        assert!(!q.pending() && q.flush().is_err());
        assert_eq!(q.drained_receipt().unwrap(), idx);
        assert_eq!(
            retry(async |i| next.queue_writer(i, &w2, Nz::MIN).await)
                .await
                .1,
            QueueResult::Waiting(t)
        );
        q.finish_quiesced(|| Ok(())).unwrap();
        let (_, RecallPoll::Ready(p)) =
            retry(async |i| wc.poll_recall(i, &w, o.serial).await).await
        else {
            panic!("not drained")
        };
        let (_, release) = retry(async |i| wc.finish_return(i, &p).await).await;
        let (_, QueueResult::Granted(g)) =
            retry(async |i| next.queue_writer(i, &w2, Nz::MIN).await).await
        else {
            panic!("writer not granted")
        };
        assert!(idx < release && release < g.view.applied_index);
        let mut dst = [0x55; BLOCK];
        retry(async |i| {
            next.read_writer(
                i,
                &w2,
                g.serial,
                g.view.root_digest,
                3 * BLOCK as u64,
                &mut dst,
            )
            .await
        })
        .await;
        assert_eq!(dst, payload)
    } else {
        for i in 1..=3 {
            assert!(retry(async |_| q.reconcile(i).await).await.1.is_none());
        }
        assert!(matches!(q.retry(active).await,Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        assert!(q.pending() && q.flush().is_err() && q.drained_receipt().is_err());
        assert!(q
            .finish_quiesced(|| panic!("no decision: must not detach"))
            .is_err());
        assert!(matches!(
            retry(async |i| wc.poll_recall(i, &w, o.serial).await)
                .await
                .1,
            RecallPoll::Draining
        ));
        assert_eq!(
            retry(async |i| next.queue_writer(i, &w2, Nz::MIN).await)
                .await
                .1,
            QueueResult::Waiting(t)
        );
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_committed_ack_drains_without_resubmitting_write() {
    lost(Cut::AfterCommit).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recalled_unseen_write_stays_unknown_on_every_voter() {
    lost(Cut::BeforeDelivery).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn canceled_routed_write_recovers_after_committing_voter_stops() {
    lost(Cut::CancelAfterCommit).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn receipt_requires_original_identity_and_operands_even_for_reused_op() {
    let _lock = ELECTION_EXPERIMENT.lock().await;
    let d = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (domain, _) = canonical::seed(d.path(), [42; 16]);
    let t = Trio::start_fixture(d.path(), 1, &ca, &c, true, Some(&domain));
    let wc = t.client(&roots, &c[6]);
    let foreign = t.client(&roots, &c[8]);
    let w = Holder::start(
        d.path(),
        scope_for(&domain),
        roots.clone(),
        vec![c[6].cert.clone()],
        c[6].key.clone_key(),
    )
    .unwrap();
    let (_, o) = t.writer(&wc, &w).await;
    let mut original = domain
        .prepare_write(&w, o.serial, Nz::MIN, o.view.root_digest, 0, &[0xa1; BLOCK])
        .unwrap();
    let (_, ack) = retry(async |i| wc.write(i, original.request()).await).await;
    let written = original.resolve(&ack).unwrap();
    assert_eq!(written.status, WriteStatus::Written);
    // Use the very replica known to have applied the original, not the
    // former acquisition leader, which can legitimately lag.
    let (id, hit) = retry(async |i| {
        wc.write_receipt(i, original.request())
            .await?
            .ok_or_else(|| std::io::ErrorKind::WouldBlock.into())
    })
    .await;
    assert_eq!(hit.outcome(), written);
    let mut other = domain
        .prepare_write(&w, o.serial, Nz::MIN, o.view.root_digest, 0, &[0xb2; BLOCK])
        .unwrap();
    assert!(observe_slot(|| wc.write_receipt(id, other.request()))
        .await
        .is_none());
    assert!(other.resolve(&hit).is_err());
    assert!(foreign.write_receipt(id, original.request()).await.is_err());
    let data_only = Client::new(
        domain.clone(),
        t.service.clone(),
        roots,
        vec![c[6].cert.clone()],
        c[6].key.clone_key(),
    )
    .unwrap();
    assert!(data_only
        .write_receipt(id, original.request())
        .await
        .is_err());
    assert_eq!(
        observe_slot(|| wc.write_receipt(id, original.request()))
            .await
            .unwrap()
            .outcome(),
        written
    );
}
