// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! End-to-end retention boundary: the local return outbox is not a receipt.
use super::{reader_process::retry, *};
use tidefs_delegation_rpc::ReturnPermit;
use tidefs_pool_log::write_rpc::QueueResult;

async fn acquire(c: &Client, h: &Holder, seq: u64) -> GrantOffer {
    let (_, TryGrant::Granted(g)) =
        retry(async |i| c.try_acquire(i, h, Access::Read, inc(seq)).await).await
    else {
        panic!("reader not admitted")
    };
    g
}
async fn release(c: &Client, h: &Holder, grant: Nz) -> (ReturnPermit, Nz) {
    let (_, Some(p)) = retry(async |i| c.prepare_return(i, h, grant).await).await else {
        panic!("idle reader still pinned")
    };
    let (_, index) = retry(async |i| c.finish_return(i, &p).await).await;
    (p, index)
}
async fn retained(c: &Client, p: &ReturnPermit, index: Nz) {
    for id in 1..=3 {
        let (_, seen) = retry(async |_| c.finish_return(id, p).await).await;
        assert_eq!(seen, index);
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "opt-in long-running release-profile check: fills the 128-receipt FIFO and reopens three voter directories"]
async fn recovered_permit_at_release_receipt_boundary() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (d, _) = canonical::seed(dir.path(), [42; 16]);
    let trio = Trio::start_fixture(dir.path(), 1, &ca, &c, false, Some(&d));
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
    let writer = scope_for(&d);
    let reader = Scope {
        holder: [44; 16],
        ..writer
    };
    let (r, w) = (holder(reader, 7), holder(writer, 6));
    let rc = trio.client(&roots, &c[7]);
    let old = acquire(&rc, &r, 1).await;
    let (_, Some(p)) = retry(async |id| rc.prepare_return(id, &r, old.serial).await).await else {
        panic!("first reader busy")
    };
    p.checkpoint().unwrap();
    let (_, first) = retry(async |id| rc.finish_return(id, &p).await).await;
    drop(p);
    let recover = || {
        ReturnPermit::recover(
            dir.path(),
            reader,
            old.serial,
            roots.clone(),
            vec![c[7].cert.clone()],
            c[7].key.clone_key(),
        )
        .unwrap()
    };
    // Later returns do not replace the first permit in this manual sender's outbox.
    let second = acquire(&rc, &r, 2).await;
    let (second, index2) = release(&rc, &r, second.serial).await;
    for seq in 3..=128 {
        let g = acquire(&rc, &r, seq).await;
        release(&rc, &r, g.serial).await;
    }
    retained(&rc, &recover(), first).await;
    // Looking up the oldest receipt did not refresh its position in the FIFO.
    let last = acquire(&rc, &r, 129).await;
    let (last, index129) = release(&rc, &r, last.serial).await;
    assert!(first < index2 && index2 < index129);
    retained(&rc, &last, index129).await;
    let live = acquire(&rc, &r, 130).await;
    let wc = trio.client(&roots, &c[6]);
    let (_, QueueResult::Waiting(ticket)) =
        retry(async |id| wc.queue_writer(id, &w, Nz::MIN).await).await
    else {
        panic!("writer bypassed new reader")
    };
    drop(trio);
    let cold = Trio::start_fixture(dir.path(), 2, &ca, &c, false, Some(&d));
    let (rc, wc) = (cold.client(&roots, &c[7]), cold.client(&roots, &c[6]));
    let saved = recover();
    // A follower that has not applied the evicting entry can still have the
    // old receipt. Require a positive receipt for that entry on *every* voter.
    retained(&rc, &last, index129).await;
    for id in 1..=3 {
        assert!(
            rc.finish_return(id, &saved).await.is_err(),
            "evicted receipt acknowledged by voter {id}"
        );
    }
    retained(&rc, &second, index2).await;
    let (_, view) = retry(async |id| wc.writer_wait(id, &w, ticket).await).await;
    let view = view.expect("lost writer ticket");
    assert_eq!(view.blockers.len(), 1);
    assert_eq!(view.blockers[0].serial, live.serial);
    assert_eq!(view.blockers[0].holder, live.scope.holder);
    assert!(view.blockers[0].recall_requested);
    let (_, release) = release(&rc, &r, live.serial).await;
    let (_, QueueResult::Granted(g)) =
        retry(async |id| wc.queue_writer(id, &w, Nz::MIN).await).await
    else {
        panic!("queued writer not admitted after actual return")
    };
    assert!(release > index129 && g.view.applied_index >= release);
    println!("first receipt {first} survived 127 later releases; after 128 and cold voter replay, all three refused it, kept {index2}, and writer waited for current release {release}");
}
