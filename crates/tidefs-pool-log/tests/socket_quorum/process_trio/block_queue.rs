// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Exercise the queue used by the Linux carrier, without claiming a kernel
//! teardown on this host. Explicit finish stands for that trusted boundary.
use super::*;
use tidefs_delegation_rpc::INLINE_BLOCK_BYTES as BLOCK;
use tidefs_pool_log::write_rpc::{QueueResult, RecallPoll};
async fn readback(
    q: &tidefs_pool_log::write_rpc::BlockQueue<'_>,
    id: u64,
    block: usize,
    expected: &[u8; BLOCK],
) {
    observe_slot(async || {
        let mut dst = [0x55; BLOCK];
        let result = q.read(id, block, &mut dst).await;
        if result.is_err() {
            assert_eq!(dst, [0x55; BLOCK]);
        } else {
            assert_eq!(&dst, expected);
        }
        result
    })
    .await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_write_blocks_flush_and_settled_receipt_does_not_detach() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (d, _) = canonical::seed(dir.path(), [42; 16]);
    let mut t = Trio::start_fixture(dir.path(), 1, &ca, &c, true, Some(&d));
    let wc = t.client(&roots, &c[6]);
    let next = t.client(&roots, &c[8]);
    let holder = |s, i: usize| {
        Holder::start(
            dir.path(),
            s,
            roots.clone(),
            vec![c[i].cert.clone()],
            c[i].key.clone_key(),
        )
        .unwrap()
    };
    let writer = scope_for(&d);
    let h = holder(writer, 6);
    let peer = holder(
        Scope {
            holder: [45; 16],
            ..writer
        },
        8,
    );
    let (old, o) = t.writer(&wc, &h).await;
    let id = old as u64 + 1;
    let mut dst = [0x55; BLOCK];
    assert_eq!(
        next.read_writer(id, &h, o.serial, o.view.root_digest, 0, &mut dst)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert_eq!(dst, [0x55; BLOCK]);
    // A block witness requires a frozen read view, not the writer's mutable root.
    let read = GrantOffer {
        mode: Access::Read,
        ..o
    };
    assert!(wc.canonical_block_witness(id, &h, read, 1).await.is_err());
    let mut q = wc
        .attach_block_queue(&h, o)
        .expect("rejected witness probe consumed the fresh writer");
    assert!(wc.attach_block_queue(&h, o).is_err());
    assert!(h.begin(o.serial, Access::Write).is_err());
    assert_eq!(q.flush().unwrap(), o.view.applied_index);
    let b = [0x37; BLOCK];
    let third = (old + 1) % 3;
    t.workers[third].kill();
    let dead = third as u64 + 1;
    // The fixture sends the very same first operand to the healthy service but
    // discards the reply. The attachment cannot infer a decision from that send.
    lose_write_reply(
        &d,
        (id, &t.service[old]),
        (&roots, &c[6]),
        o,
        BLOCK as u64,
        &b,
    )
    .await;
    assert!(q.write(dead, 1, &b).await.is_err());
    assert!(q.pending());
    assert!(q.flush().is_err());
    assert!(q.drained_receipt().is_err());
    assert!(q.read(id, 1, &mut dst).await.is_err());
    assert_eq!(dst, [0x55; BLOCK]);
    assert!(q.write(id, 2, &[0x91; BLOCK]).await.is_err());
    // The abandoned call may still occupy the sole data worker. Retry only
    // the saved operand while its decision is unknown, never the block write.
    let first = timeout(Duration::from_secs(8), async {
        loop {
            match q.retry(id).await {
                Ok(r) => break r,
                Err(_) if q.pending() => sleep(Duration::from_millis(20)).await,
                Err(e) => panic!("decided write refusal: {e}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        (first.status, first.count),
        (WriteStatus::Written, BLOCK as u32)
    );
    assert!(!q.pending());
    assert_eq!(q.flush().unwrap(), first.index);
    assert_ne!(q.read_routed(id, 1, &mut dst).await.unwrap(), dead);
    assert_eq!(dst, b);
    // The returned route may be a follower holding the exact committed
    // receipt. Only the subsequent linearizable read identifies a live
    // service for the new root; the original acquire slot is not authority.
    let (receipt, second) = q.write_routed(dead, 2, &[0xe9; BLOCK]).await.unwrap();
    assert_ne!(receipt, dead);
    let id = observe_slot(async || q.read_routed(receipt, 2, &mut dst).await).await;
    assert_ne!(id, dead);
    assert_eq!(dst, [0xe9; BLOCK]);
    assert!(second.index > first.index);
    assert_eq!(q.flush().unwrap(), second.index);
    // Explicit recovery of a write that never reached any voter: the two
    // survivors report no receipt. The open gate allows the saved write.
    assert!(q.write(dead, 3, &[0xab; BLOCK]).await.is_err());
    let last = q.retry(id).await.unwrap();
    assert_eq!(
        (last.status, last.count),
        (WriteStatus::Written, BLOCK as u32)
    );
    assert!(last.index > second.index);
    let QueueResult::Waiting(ticket) = next.queue_writer(id, &peer, Nz::MIN).await.unwrap() else {
        panic!("writer bypassed device")
    };
    assert!(q.recalled(id).await.unwrap());
    assert!(q.flush().is_err());
    assert_eq!(q.drained_receipt().unwrap(), last.index);
    assert!(matches!(
        wc.poll_recall(id, &h, o.serial).await.unwrap(),
        RecallPoll::Draining
    ));
    assert_eq!(
        next.queue_writer(id, &peer, Nz::MIN).await.unwrap(),
        QueueResult::Waiting(ticket)
    );
    assert!(q.write(id, 1, &b).await.is_err());
    dst.fill(0x55);
    assert!(q.read(id, 1, &mut dst).await.is_err());
    assert_eq!(dst, [0x55; BLOCK]);
    q.finish_quiesced(|| Ok(())).unwrap();
    assert!(wc.attach_block_queue(&h, o).is_err());
    let RecallPoll::Ready(p) = wc.poll_recall(id, &h, o.serial).await.unwrap() else {
        panic!("clean detach did not finish lifetime pin")
    };
    wc.finish_return(id, &p).await.unwrap();
    let QueueResult::Granted(g) = next.queue_writer(id, &peer, Nz::MIN).await.unwrap() else {
        panic!("writer still blocked after committed release")
    };
    let q2 = next.attach_block_queue(&peer, g).unwrap();
    for (block, expected) in [(1, b), (2, [0xe9; BLOCK]), (3, [0xab; BLOCK])] {
        readback(&q2, id, block, &expected).await;
    }
    // The caller lost its device-teardown evidence. Even without pending writes
    // a dropped queue must not be reconstructed or returned in this incarnation.
    assert!(q2
        .finish_quiesced(|| Err(std::io::Error::other("consumer still attached")))
        .is_err());
    assert!(next.attach_block_queue(&peer, g).is_err());
    assert!(next
        .prepare_return(id, &peer, g.serial)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_writer_reads_leave_grant_available_for_attachment() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (d, _) = canonical::seed(dir.path(), [42; 16]);
    let t = Trio::start_fixture(dir.path(), 1, &ca, &c, false, Some(&d));
    let wc = t.client(&roots, &c[6]);
    let next = t.client(&roots, &c[8]);
    let h = Holder::start(
        dir.path(),
        scope_for(&d),
        roots.clone(),
        vec![c[6].cert.clone()],
        c[6].key.clone_key(),
    )
    .unwrap();
    let (slot, o) = t.writer(&wc, &h).await;
    let id = slot as u64 + 1;
    // Local refusals must not consume this grant's one fresh attachment.
    let mut probe = [0x55; BLOCK];
    for (client, slot, at) in [(&next, id, 0), (&wc, 0, 0), (&wc, id, u64::MAX)] {
        assert!(client
            .read_writer(slot, &h, o.serial, o.view.root_digest, at, &mut probe)
            .await
            .is_err());
        assert_eq!(probe, [0x55; BLOCK]);
    }
    let mut q = wc
        .attach_block_queue(&h, o)
        .expect("a locally rejected probe consumed the fresh writer");
    let (_, written) = q.write_routed(id, 1, &[0x37; BLOCK]).await.unwrap();
    let mut dst = [0x55; BLOCK];
    q.read_routed(id, 1, &mut dst).await.unwrap();
    assert_eq!(dst, [0x37; BLOCK]);
    assert_eq!(q.flush().unwrap(), written.index);
    q.finish_quiesced(|| Ok(())).unwrap();
}
