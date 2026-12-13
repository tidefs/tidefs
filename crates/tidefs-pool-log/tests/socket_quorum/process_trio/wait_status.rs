// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{reader_process::retry, *};
use tidefs_delegation_rpc::authority::BlockingGrant;
use tidefs_pool_log::write_rpc::QueueResult;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_owner_can_inspect_a_wait_and_inspection_never_activates() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (d, _) = canonical::seed(dir.path(), [42; 16]);
    let trio = Trio::start_fixture(dir.path(), 1, &ca, &c, false, &d);
    let open = |s, i: usize| {
        (
            trio.client(&roots, &c[i]),
            Holder::start(
                dir.path(),
                s,
                roots.clone(),
                vec![c[i].cert.clone()],
                c[i].key.clone_key(),
            )
            .unwrap(),
        )
    };
    let (wc, w) = open(scope_for(&d), 6);
    let (rc, r) = open(reader_scope_for(&d), 7);
    let (other, h) = open(second_scope_for(&d), 8);
    let (_, TryGrant::Granted(g)) =
        retry(async |id| rc.try_acquire(id, &r, Access::Read, Nz::MIN).await).await
    else {
        panic!("no reader")
    };
    let (id, QueueResult::Waiting(t)) =
        retry(async |id| wc.queue_writer(id, &w, Nz::MIN).await).await
    else {
        panic!("writer did not wait")
    };
    let view = wc.writer_wait(id, &w, t).await.unwrap().unwrap();
    assert_eq!(
        view.blockers,
        [BlockingGrant {
            holder: g.scope.holder,
            incarnation: g.scope.incarnation,
            serial: g.serial,
            mode: Access::Read,
            recall_requested: true,
            peer_cache_charged: false,
        }]
    );
    assert!(other.writer_wait(id, &h, t).await.unwrap().is_none());
    assert!(wc
        .writer_wait(id, &w, inc(t.get() + 1))
        .await
        .unwrap()
        .is_none());
    assert!(rc.writer_wait(id, &r, t).await.is_err());
    assert_eq!(wc.writer_wait(id, &w, t).await.unwrap().unwrap(), view);
    let (_, Some(p)) = retry(async |i| rc.prepare_return(i, &r, g.serial).await).await else {
        panic!("reader busy")
    };
    let (id, idx) = retry(async |i| rc.finish_return(i, &p).await).await;
    let empty = wc.writer_wait(id, &w, t).await.unwrap().unwrap();
    assert!(empty.applied_index >= idx && empty.applied_index > view.applied_index);
    assert!(empty.blockers.is_empty());
    assert_eq!(wc.writer_wait(id, &w, t).await.unwrap().unwrap(), empty);
    // Even a report with no blockers did not issue anything: the ticket can still be cancelled.
    assert_eq!(
        wc.cancel_writer(id, &w, t).await.unwrap(),
        QueueResult::Cancelled
    );
    assert!(wc.writer_wait(id, &w, t).await.unwrap().is_none());
}
