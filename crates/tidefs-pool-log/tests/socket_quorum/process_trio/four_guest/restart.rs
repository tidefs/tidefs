// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Reap every voter, then start the old leader alone before forming a majority.
use super::*;
fn power(stage: &str, slot: u64) {
    println!("S9-POWER {stage} {slot}");
    std::io::stdout().flush().unwrap();
    let mut ack = String::new();
    std::io::stdin().read_line(&mut ack).unwrap();
    assert_eq!(ack.trim_end(), format!("POWERED {stage} {slot}"));
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "three persistent private guest disks; generation-two roster; fourth holder stays live"]
async fn all_disks() {
    let dir = tempfile::tempdir().unwrap();
    let ((wc, w), (rc, r)) = holders(dir.path());
    let all = [1, 2, 3];
    let (_, TryGrant::Granted(g)) = live(&all, async |id| {
        wc.try_acquire(id, &w, Access::Write, Nz::MIN).await
    })
    .await
    else {
        panic!("no writer")
    };
    let mut bytes = [0; 4096];
    fs::File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut bytes)
        .unwrap();
    let mut op = domain()
        .prepare_write(&w, g.serial, Nz::MIN, g.view.root_digest, 4096, &bytes)
        .unwrap();
    let (_, ack) = live(&all, async |id| wc.write(id, op.request()).await).await;
    let before = op.resolve(&ack).unwrap();
    assert_eq!((before.status, before.count), (WriteStatus::Written, 4096));
    let (_, p) = live(&all, async |id| wc.prepare_return(id, &w, g.serial).await).await;
    live(&all, async |id| {
        wc.finish_return(id, p.as_ref().unwrap()).await
    })
    .await;
    let (_, TryGrant::Granted(o)) = live(&all, async |id| {
        rc.try_acquire(id, &r, Access::Read, Nz::MIN).await
    })
    .await
    else {
        panic!("no reader")
    };
    assert_eq!(o.view.root_digest, before.root);
    let cache = VolumeCache::default();
    let (_, staged) = live(&all, async |id| {
        rc.prepare_read(id, &cache, &r, o.serial, 4096, 4096).await
    })
    .await;
    let (old, QueueResult::Waiting(ticket)) =
        live(&all, async |id| wc.queue_writer(id, &w, inc(2)).await).await
    else {
        panic!("reader bypassed")
    };
    assert!(matches!(
        observe_slot(async || rc.poll_recall(old, &r, o.serial).await).await,
        RecallPoll::Draining
    ));
    assert_eq!(
        observe_slot(async || wc.write_receipt(old, op.request()).await)
            .await
            .unwrap()
            .outcome(),
        before
    );
    let blocker = recalled_reader(o);
    let issued = observe_slot(async || wc.writer_wait(old, &w, ticket).await)
        .await
        .unwrap();
    assert_eq!(issued.blockers, [blocker]);
    power("OFF", old);
    for id in all {
        assert!(
            !matches!(
                timeout(
                    Duration::from_millis(300),
                    tokio::net::TcpStream::connect(addr(id as usize, SERVICE))
                )
                .await,
                Ok(Ok(_))
            ),
            "voter remained reachable after stop"
        );
    }
    // Only the transport incarnation changes; these are the original holder gates.
    let [(next, _, _), (reader, _, _)] = bindings(2);
    power("ONE", old);
    let (_, replayed) = live(&[old], async |id| next.write(id, op.request()).await).await;
    assert_eq!(replayed.outcome(), before);
    assert!(
        wc.write(old, op.request()).await.is_err(),
        "old incarnation replayed a receipt"
    );
    assert!(
        next.queue_writer(old, &w, inc(2)).await.is_err(),
        "one reopened voter satisfied a fresh barrier"
    );
    assert!(
        next.writer_wait(old, &w, ticket).await.is_err(),
        "one voter reported current ticket state without a quorum"
    );
    power("REST", old);
    // Inspect before retrying the queue or refreshing the reader's recall round.
    let (_, Some(recovered)) = live(&all, async |id| next.writer_wait(id, &w, ticket).await).await
    else {
        panic!("replay lost the live ticket")
    };
    assert!(recovered.applied_index >= issued.applied_index);
    assert_eq!(recovered.blockers, [blocker]);
    let (_, again) = live(&all, async |id| next.queue_writer(id, &w, inc(2)).await).await;
    assert_eq!(again, QueueResult::Waiting(ticket));
    assert!(matches!(
        live(&all, async |id| reader.poll_recall(id, &r, o.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    let mut dst = [0x55; 4096];
    assert!(matches!(
        staged.publish(&mut dst),
        Err(CacheReadError::Gate(_))
    ));
    assert_eq!(dst, [0x55; 4096]);
    let (_, RecallPoll::Ready(p)) =
        live(&all, async |id| reader.poll_recall(id, &r, o.serial).await).await
    else {
        panic!("reader did not drain")
    };
    assert_eq!(
        live(&all, async |id| next.queue_writer(id, &w, inc(2)).await)
            .await
            .1,
        QueueResult::Waiting(ticket)
    );
    let (_, Some(drained)) = live(&all, async |id| next.writer_wait(id, &w, ticket).await).await
    else {
        panic!("local drain removed ticket")
    };
    assert_eq!(drained.blockers, [blocker]);
    let (_, idx) = live(&all, async |id| reader.finish_return(id, &p).await).await;
    let (_, Some(empty)) = live(&all, async |id| next.writer_wait(id, &w, ticket).await).await
    else {
        panic!("return activated ticket without a queue operation")
    };
    assert!(empty.applied_index >= idx && idx > drained.applied_index);
    assert!(empty.blockers.is_empty());
    let (_, QueueResult::Granted(g)) =
        live(&all, async |id| next.queue_writer(id, &w, inc(2)).await).await
    else {
        panic!("missing grant after committed return")
    };
    assert!(
        live(&all, async |id| next.writer_wait(id, &w, ticket).await)
            .await
            .1
            .is_none()
    );
    println!("four guests: lone voter {old} refused wait report; reopened quorum named reader {} incarnation {} for ticket {ticket} until committed return {idx}; empty ticket became absent only after activation", blocker.serial, blocker.incarnation);
    assert_eq!(g.view.root_digest, before.root);
    live(&all, async |id| {
        let result = next
            .read_writer(id, &w, g.serial, before.root, 4096, &mut dst)
            .await;
        if result.is_err() {
            assert_eq!(dst, [0x55; 4096]);
        }
        result
    })
    .await;
    assert_eq!(dst, bytes);
    let mut op = domain()
        .prepare_write(
            &w,
            g.serial,
            Nz::MIN,
            before.root,
            0,
            b"after all voters restarted",
        )
        .unwrap();
    let (_, ack) = live(&all, async |id| next.write(id, op.request()).await).await;
    let after = op.resolve(&ack).unwrap();
    assert_eq!(after.status, WriteStatus::Written);
    assert!(after.index > idx && idx > before.index);
    for n in all {
        let (_, stored) = live(&[n], async |id| next.write(id, op.request()).await).await;
        assert_eq!(stored.outcome(), after);
    }
    println!("four guests: all voters stopped; lone reopened voter {old} replayed {} but refused old incarnation and fresh queue; recovered ticket {ticket} until return {idx}, prior block verified, all replicas returned receipt {}",before.index,after.index);
}
