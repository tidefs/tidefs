// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Kill the old holder; only its own identity, state directory and expected
//! grant number are available to the delivery-only replacement process.
use super::{reader_process::*, *};
use tidefs_delegation_rpc::ReturnPermit;
use tidefs_pool_log::write_rpc::{QueueResult, RecallPoll};
const PREFIX: &str = "process_trio::return_replay::";
const SWITCH: &str = "TIDEFS_TEST_LOCAL_OUTBOX";
fn byte() -> u8 {
    let mut b = [0];
    std::io::stdin().read_exact(&mut b).unwrap();
    b[0]
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "isolated holder process, killed by parent"]
async fn holding() {
    assert_eq!(std::env::var(SWITCH).as_deref(), Ok("1"));
    let (h, c) = configured_reader();
    let (id, TryGrant::Granted(o)) =
        retry(async |i| c.try_acquire(i, &h, Access::Read, Nz::MIN).await).await
    else {
        panic!("no read grant")
    };
    let pin = h.begin(o.serial, Access::Read).unwrap();
    report("ready", format!("{id} {}", o.serial));
    assert_eq!(byte(), 1);
    assert!(matches!(
        retry(async |i| c.poll_recall(i, &h, o.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    report("pinned", o.serial.to_string());
    assert_eq!(byte(), 2);
    pin.complete().unwrap();
    let (_, RecallPoll::Ready(p)) = retry(async |i| c.poll_recall(i, &h, o.serial).await).await
    else {
        panic!("not drained")
    };
    p.checkpoint().unwrap();
    report("saved", p.binding().0.correlation.to_string());
    std::future::pending::<()>().await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "replacement delivery process; never acquires an old grant"]
async fn delivering() {
    assert_eq!(std::env::var(SWITCH).as_deref(), Ok("1"));
    let (domain, roots, me, peers) = reader_credentials();
    let reader = reader_scope_for(&domain);
    let grant = fs::read_to_string("ready")
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let dir = Path::new(".");
    assert!(
        matches!(Holder::start(dir,reader,roots.clone(),vec![me.cert.clone()],me.key.clone_key()),Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists)
    );
    let p = ReturnPermit::recover(
        dir,
        reader,
        grant,
        roots.clone(),
        vec![me.cert.clone()],
        me.key.clone_key(),
    );
    let mode = byte();
    if mode == 0 {
        assert!(matches!(p,Err(e) if e.kind()==std::io::ErrorKind::NotFound));
        report("absent", grant.to_string());
        return;
    }
    let p = p.unwrap();
    let id = byte() as u64;
    let peer = &peers[(id - 1) as usize];
    if mode == 1 {
        // Send the clean TLS record without reading or persisting an ACK.
        p.send(
            std::net::TcpStream::connect(peer.addr).unwrap(),
            peer.name.clone(),
            &peer.leaf,
            std::time::Instant::now() + Duration::from_secs(3),
        )
        .unwrap();
        report("sent", grant.to_string());
        std::future::pending::<()>().await;
    }
    let c = Client::new(domain, peers, roots, vec![me.cert], me.key).unwrap();
    if mode == 2 {
        assert!(c.finish_return(id, &p).await.is_err());
        report("refused", grant.to_string());
        return;
    }
    assert_eq!(mode, 3);
    let index = observe_slot(|| c.finish_return(id, &p)).await;
    report("receipt", format!("{} {index}", p.binding().0.correlation));
}
#[derive(Clone, Copy, PartialEq)]
enum Cut {
    Pinned,
    Stale,
    Deliver,
}
async fn exercise(cut: Cut) {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (domain, _) = canonical::seed(dir.path(), [42; 16]);
    let mut trio = Trio::start_fixture(dir.path(), 1, &ca, &c, false, Some(&domain));
    let d = dir.path().join("reader");
    fs::create_dir(&d).unwrap();
    let spawn = |name: &str, trio: &Trio| {
        spawn_reader(&d, &format!("{PREFIX}{name}"), SWITCH, &ca, &c[7], trio)
    };
    let mut old = spawn("holding", &trio);
    let ch = old.0.as_mut().unwrap();
    let s = report_from(&d.join("ready"), ch).await;
    let (_, grant) = s.split_once(' ').unwrap();
    let w = Holder::start(
        dir.path(),
        scope_for(&domain),
        roots.clone(),
        vec![c[6].cert.clone()],
        c[6].key.clone_key(),
    )
    .unwrap();
    let wc = trio.client(&roots, &c[6]);
    let (id, QueueResult::Waiting(t)) =
        retry(async |i| wc.queue_writer(i, &w, Nz::MIN).await).await
    else {
        panic!("reader bypassed")
    };
    ch.stdin.as_mut().unwrap().write_all(&[1]).unwrap();
    assert_eq!(report_from(&d.join("pinned"), ch).await, grant);
    let round = if cut != Cut::Pinned {
        ch.stdin.as_mut().unwrap().write_all(&[2]).unwrap();
        Some(
            report_from(&d.join("saved"), ch)
                .await
                .parse::<Nz>()
                .unwrap(),
        )
    } else {
        None
    };
    old.kill();
    if cut != Cut::Deliver {
        trio.workers[id as usize - 1].kill()
    }
    let (active, wait) = retry(async |i| wc.queue_writer(i, &w, Nz::MIN).await).await;
    assert_eq!(wait, QueueResult::Waiting(t));
    if cut != Cut::Deliver {
        assert_ne!(active, id)
    }
    let mut recovered = spawn("delivering", &trio);
    let ch = recovered.0.as_mut().unwrap();
    let (mode, stage) = match cut {
        Cut::Pinned => (0, "absent"),
        Cut::Stale => (2, "refused"),
        Cut::Deliver => (1, "sent"),
    };
    ch.stdin
        .as_mut()
        .unwrap()
        .write_all(&[mode, active as u8])
        .unwrap();
    assert_eq!(report_from(&d.join(stage), ch).await, grant);
    if cut != Cut::Deliver {
        assert!(ch.wait().unwrap().success());
        assert_eq!(
            retry(async |i| wc.queue_writer(i, &w, Nz::MIN).await)
                .await
                .1,
            QueueResult::Waiting(t)
        );
        return;
    }
    let g = timeout(Duration::from_secs(8), async {
        loop {
            match retry(async |i| wc.queue_writer(i, &w, Nz::MIN).await)
                .await
                .1
            {
                QueueResult::Waiting(same) => assert_eq!(same, t),
                QueueResult::Granted(g) => break g,
                other => panic!("unexpected queue decision {other:?}"),
            }
            sleep(Duration::from_millis(15)).await
        }
    })
    .await
    .unwrap();
    let mut op = domain
        .prepare_write(
            &w,
            g.serial,
            Nz::MIN,
            g.view.root_digest,
            0,
            &holder_process::expected_block(),
        )
        .unwrap();
    let (writer_leader, ack) = retry(async |i| wc.write(i, op.request()).await).await;
    let written = op.resolve(&ack).unwrap();
    assert_eq!(written.status, WriteStatus::Written);
    recovered.kill();
    let sole = (1..=3).find(|i| *i != active && *i != writer_leader).unwrap();
    // A read-only check of the successor write proves that this follower has
    // applied the preceding release, without acknowledging the old permit.
    timeout(Duration::from_secs(8), async {
        loop {
            if let Ok(Some(receipt)) = wc.write_receipt(sole, op.request()).await {
                assert_eq!(receipt.outcome(), written);
                break;
            }
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("follower did not apply the successor write");
    for (n, worker) in trio.workers.iter_mut().enumerate() {
        if n as u64 + 1 != sole {
            worker.kill();
        }
    }
    let mut first = None;
    for _ in 0..2 {
        let mut again = spawn("delivering", &trio);
        let ch = again.0.as_mut().unwrap();
        ch.stdin
            .as_mut()
            .unwrap()
            .write_all(&[3, sole as u8])
            .unwrap();
        let receipt = report_from(&d.join("receipt"), ch).await;
        assert!(ch.wait().unwrap().success());
        let (r, idx) = receipt.split_once(' ').unwrap();
        let idx = idx.parse::<Nz>().unwrap();
        assert_eq!(Some(r.parse::<Nz>().unwrap()), round);
        assert!(idx > round.unwrap() && idx < g.view.applied_index);
        if let Some(prev) = first {
            assert_eq!(idx, prev)
        }
        first = Some(idx);
        fs::remove_file(d.join("receipt")).unwrap()
    }
    assert!(
        wc.prepare_return(sole, &w, g.serial).await.is_err(),
        "historical receipt service cannot authorize a new return in minority"
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_return_releases_then_recovers_lost_ack_from_sole_follower() {
    exercise(Cut::Deliver).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_uncommitted_return_cannot_cross_stale_recall_round() {
    exercise(Cut::Stale).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dead_holder_with_outstanding_pin_has_no_replay() {
    exercise(Cut::Pinned).await
}
