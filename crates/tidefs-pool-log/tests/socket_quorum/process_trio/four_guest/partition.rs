// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! No VM exits. The host changes the private switch before acknowledging each phase.
use super::*;
fn switch(action: &str, id: u64) {
    println!("S9-LINK {action} {id}");
    std::io::stdout().flush().unwrap();
    let mut ack = String::new();
    std::io::stdin().read_line(&mut ack).unwrap();
    assert_eq!(ack.trim_end(), format!("LINKED {action} {id}"));
}
fn others(id: u64) -> Vec<u64> {
    (1..=3).filter(|n| *n != id).collect()
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "four isolated VMs with host-controlled voter peer links and live client ingress"]
async fn rotate() {
    let dir = tempfile::tempdir().unwrap();
    let ((wc, w), (rc, r)) = holders(dir.path());
    let all = [1, 2, 3];
    let (_, TryGrant::Granted(o)) = live(&all, async |id| {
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
        .prepare_write(&w, o.serial, Nz::MIN, o.view.root_digest, 4096, &bytes)
        .unwrap();
    let (old, ack) = live(&all, async |id| wc.write(id, op.request()).await).await;
    let before = op.resolve(&ack).unwrap();
    assert_eq!(before.status, WriteStatus::Written);
    let mut dst = [0x55; 4096];
    wc.read_writer(old, &w, o.serial, before.root, 4096, &mut dst)
        .await
        .unwrap();
    assert_eq!(dst, bytes);
    switch("CUT", old);
    let a = others(old);
    // A replay of an applied outcome is not a new grant or a read barrier.
    assert_eq!(
        wc.write_receipt(old, op.request())
            .await
            .unwrap()
            .unwrap()
            .outcome(),
        before
    );
    // Change every byte so a stale block cannot compare equal by chance.
    bytes.iter_mut().for_each(|b| *b = !*b);
    let mut unknown = domain()
        .prepare_write(&w, o.serial, inc(2), before.root, 4096, &bytes)
        .unwrap();
    assert!(
        wc.write(old, unknown.request()).await.is_err(),
        "isolated voter returned a decision"
    );
    assert!(
        w.begin(o.serial, Access::Write).is_err(),
        "unknown write lost its pin"
    );
    let (new, ack) = live(&a, async |id| wc.write(id, unknown.request()).await).await;
    // A real, authenticated miss on the isolated replica even though the
    // majority has committed. Do not resolve the pin from that reply.
    assert!(wc
        .write_receipt(old, unknown.request())
        .await
        .unwrap()
        .is_none());
    assert!(w.begin(o.serial, Access::Write).is_err());
    let saved = wc
        .write_receipt(new, unknown.request())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.outcome(), ack.outcome());
    let committed = unknown.resolve(&saved).unwrap();
    assert_eq!(
        (committed.status, committed.count),
        (WriteStatus::Written, 4096)
    );
    assert!(committed.index > before.index && committed.root != before.root);
    assert_eq!(
        wc.write(new, unknown.request()).await.unwrap().outcome(),
        committed
    );
    // The old root really existed and the grant is still open. Make the call
    // after the other majority acknowledged different bytes at the same offset.
    dst.fill(0x55);
    assert!(
        wc.read_writer(old, &w, o.serial, before.root, 4096, &mut dst)
            .await
            .is_err(),
        "stale root served by reachable former leader"
    );
    assert_eq!(dst, [0x55; 4096]);
    wc.read_writer(new, &w, o.serial, committed.root, 4096, &mut dst)
        .await
        .unwrap();
    assert_eq!(dst, bytes);
    let (_, p) = live(&a, async |id| wc.prepare_return(id, &w, o.serial).await).await;
    live(&a, async |id| {
        wc.finish_return(id, p.as_ref().unwrap()).await
    })
    .await;
    let (_, TryGrant::Granted(ro)) = live(&a, async |id| {
        rc.try_acquire(id, &r, Access::Read, Nz::MIN).await
    })
    .await
    else {
        panic!("no reader")
    };
    assert_eq!(ro.view.root_digest, committed.root);
    let cache = VolumeCache::default();
    let (_, staged) = live(&a, async |id| {
        rc.prepare_read(id, &cache, &r, ro.serial, 4096, 4096).await
    })
    .await;
    // A minority refusal says nothing about another copy of this attempt.
    // The majority retires it before any queue/recall. The still-open reader
    // must not receive a recall for the cancelled, never-admitted attempt.
    assert!(wc.withdraw_writer(old, &w, inc(2)).await.is_err());
    assert_eq!(
        live(&a, async |id| wc.withdraw_writer(id, &w, inc(2)).await)
            .await
            .1,
        QueueResult::Cancelled
    );
    assert_eq!(
        live(&a, async |id| wc.queue_writer(id, &w, inc(2)).await)
            .await
            .1,
        QueueResult::Stale
    );
    assert!(matches!(
        live(&a, async |id| rc.poll_recall(id, &r, ro.serial).await)
            .await
            .1,
        RecallPoll::NoRecall
    ));
    let (cut, QueueResult::Waiting(abandoned)) =
        live(&a, async |id| wc.queue_writer(id, &w, inc(3)).await).await
    else {
        panic!("reader bypassed")
    };
    assert!(matches!(
        rc.poll_recall(cut, &r, ro.serial).await.unwrap(),
        RecallPoll::Draining
    ));
    let before_cut = wc.writer_wait(cut, &w, abandoned).await.unwrap().unwrap();
    let blocker = tidefs_delegation_rpc::authority::BlockingGrant {
        holder: ro.scope.holder,
        incarnation: ro.scope.incarnation,
        serial: ro.serial,
        mode: Access::Read,
        recall_requested: true,
    };
    assert_eq!(before_cut.blockers, [blocker]);
    switch("ROTATE", cut);
    let b = others(cut);
    assert!(b.contains(&old));
    let (successor, Some(carried)) =
        live(&b, async |id| wc.writer_wait(id, &w, abandoned).await).await
    else {
        panic!("successor lost a waiting ticket");
    };
    assert_eq!(carried.blockers, [blocker]);
    assert!(carried.applied_index >= before_cut.applied_index);
    assert!(wc.withdraw_writer(cut, &w, inc(3)).await.is_err());
    assert_eq!(
        live(&b, async |id| wc.withdraw_writer(id, &w, inc(3)).await)
            .await
            .1,
        QueueResult::Cancelled
    );
    assert_eq!(
        live(&b, async |id| wc.queue_writer(id, &w, inc(3)).await)
            .await
            .1,
        QueueResult::Stale
    );
    let (leader, QueueResult::Waiting(ticket)) =
        live(&b, async |id| wc.queue_writer(id, &w, inc(4)).await).await
    else {
        panic!("withdraw freed reader")
    };
    assert!(ticket > abandoned);
    // The isolated voter applied the old ticket and cannot have seen its
    // withdrawal or replacement. Its receipt port is still reachable.
    assert_eq!(
        wc.write_receipt(cut, unknown.request())
            .await
            .unwrap()
            .unwrap()
            .outcome(),
        committed
    );
    assert!(wc
        .writer_wait(leader, &w, abandoned)
        .await
        .unwrap()
        .is_none());
    assert!(
        wc.writer_wait(cut, &w, abandoned).await.is_err(),
        "isolated voter answered for a withdrawn ticket"
    );
    assert!(
        wc.writer_wait(cut, &w, ticket).await.is_err(),
        "isolated voter answered for a replacement ticket"
    );
    let replacement = wc.writer_wait(leader, &w, ticket).await.unwrap().unwrap();
    assert_eq!(replacement.blockers, [blocker]);
    assert!(
        replacement.applied_index >= ticket && replacement.applied_index > carried.applied_index
    );
    println!("four guests: successor {successor} reported ticket {abandoned} with reader {}; majority saw its withdrawal and replacement {ticket}; isolated voter {cut} replayed a receipt but refused both wait queries", ro.serial);

    assert_eq!(
        live(&b, async |id| wc.withdraw_writer(id, &w, inc(3)).await)
            .await
            .1,
        QueueResult::Stale
    );
    dst.fill(0x55);
    assert!(matches!(
        staged.publish(&mut dst),
        Err(CacheReadError::Gate(_))
    ));
    assert_eq!(dst, [0x55; 4096]);
    let (_, RecallPoll::Ready(p)) =
        live(&b, async |id| rc.poll_recall(id, &r, ro.serial).await).await
    else {
        panic!("reader still pinned")
    };
    assert_eq!(
        wc.queue_writer(leader, &w, inc(4)).await.unwrap(),
        QueueResult::Waiting(ticket)
    );
    let (_, returned) = live(&b, async |id| rc.finish_return(id, &p).await).await;
    let (id, QueueResult::Granted(g)) =
        live(&b, async |id| wc.queue_writer(id, &w, inc(4)).await).await
    else {
        panic!("no writer after return")
    };
    assert_eq!(
        live(&b, async |id| wc.withdraw_writer(id, &w, inc(4)).await)
            .await
            .1,
        QueueResult::Issued(g.serial)
    );
    assert_eq!(g.view.root_digest, committed.root);
    wc.read_writer(id, &w, g.serial, committed.root, 4096, &mut dst)
        .await
        .unwrap();
    assert_eq!(dst, bytes);
    let mut op = domain()
        .prepare_write(
            &w,
            g.serial,
            Nz::MIN,
            committed.root,
            0,
            b"after rotated cut",
        )
        .unwrap();
    let (_, ack) = live(&b, async |id| wc.write(id, op.request()).await).await;
    let final_write = op.resolve(&ack).unwrap();
    assert_eq!(final_write.status, WriteStatus::Written);
    assert!(final_write.index > returned && returned > committed.index);
    assert_eq!(
        wc.write(id, unknown.request()).await.unwrap().outcome(),
        committed
    );
    assert!(
        wc.write_receipt(cut, op.request()).await.unwrap().is_none(),
        "isolated voter supplied the new decision before heal"
    );
    switch("HEAL", cut);
    // Ask only the voter that could not know this outcome before healing.
    let (_, replay) = live(&[cut], async |id| {
        wc.write_receipt(id, op.request())
            .await?
            .ok_or_else(|| std::io::ErrorKind::WouldBlock.into())
    })
    .await;
    assert_eq!(replay.outcome(), final_write);
    println!("four guests: live isolated leader {old} refused a stale read; majority leader {new} decided the retry at {}; rotated cut at {cut} withdrew {abandoned} by attempt and kept replacement ticket {ticket} until return {returned}; majority including {old} committed at {}; healed voter {cut} returned that exact receipt",committed.index,final_write.index);
}
