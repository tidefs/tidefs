// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Guest five retains writer credentials, never the dead source's reader key.
use super::*;
const OFFSET: u64 = 5 * 4096;

#[test]
#[ignore = "child process of the five-guest source-loss test"]
fn direct() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_CUT_CONSUMER").as_deref(),
        Ok("1")
    );
    let (_, fd) = open_owned_direct(false);
    let mut dst = Aligned([0x55; 4096]);
    // Prove the descriptor works before submitting a single cold data read.
    assert_eq!(fd.read_at(&mut dst.0, 0).unwrap(), 4096);
    assert_eq!(dst.0, [0; 4096]);
    fs::write("opened", []).unwrap();
    await_file(Path::new("read"));
    dst.0.fill(0x55);
    assert_eq!(
        fd.read_at(&mut dst.0, OFFSET).unwrap_err().raw_os_error(),
        Some(libc::EIO)
    );
    assert_eq!(dst.0, [0x55; 4096]);
    drop(fd);
    fs::write("refused", []).unwrap();
    await_file(Path::new("exit"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "five private kernels: source VM reaped with a Linux direct read outstanding"]
async fn sink() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let mut f = fs::File::open(std::env::var_os("TIDEFS_TEST_GUEST_BUNDLE").unwrap()).unwrap();
    assert_eq!(get(&mut f), b"TideFS/test/three-voters/1");
    assert_eq!(get(&mut f), [5]);
    assert_eq!(get(&mut f), b"TideFS/test/peer-loss/1");
    let roster = guest_roster(&mut f);
    let w = GuestHolder::read(&mut f, tmp.path(), 43, &roster);
    let n = GuestHolder::read(&mut f, tmp.path(), 44, &roster);
    let data: [u8; 4096] = get(&mut f).try_into().unwrap();
    assert_eq!(Read::read(&mut f, &mut [0]).unwrap(), 0);
    let (_, TryGrant::Granted(seed)) =
        exact(async |i| w.c.try_acquire(i, &w.h, Access::Write, Nz::MIN).await).await
    else {
        panic!("no initial writer")
    };
    let mut op = Domain::empty_volume(seed.scope.pool, seed.scope.dataset)
        .prepare_write(
            &w.h,
            seed.serial,
            Nz::MIN,
            seed.view.root_digest,
            OFFSET,
            &data,
        )
        .unwrap();
    let (_, ack) = exact(async |i| w.c.write(i, op.request()).await).await;
    let outcome = op.resolve(&ack).unwrap();
    assert_eq!(
        outcome.status,
        tidefs_delegation_rpc::authority::WriteStatus::Written
    );
    let (_, Some(p)) = exact(async |i| w.c.prepare_return(i, &w.h, seed.serial).await).await else {
        panic!("initial writer not drained")
    };
    exact(async |i| w.c.finish_return(i, &p).await).await;
    let (id, TryGrant::Granted(o)) =
        exact(async |i| n.c.try_acquire(i, &n.h, Access::Read, Nz::MIN).await).await
    else {
        panic!("no reader")
    };
    assert_eq!(o.view.root_digest, outcome.root);
    let mut ctl = source_control().await;
    ctl.write_u8(b'M').await.unwrap();
    expect(&mut ctl, b'P').await;
    let cache = Arc::new(VolumeCache::default());
    let (deleted, teardown) = mpsc::channel();
    let (confirm, wait) = mpsc::channel();
    let srv = n.device(id, o, cache.clone(), move || {
        deleted.send(()).unwrap();
        wait.recv_timeout(BUDGET).map_err(io::Error::other)
    });
    let mut child = Consumer(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "remote_reader::five_guest::source_loss::direct",
                "--nocapture",
            ])
            .current_dir(tmp.path())
            .env("TIDEFS_TEST_CUT_CONSUMER", "1")
            .spawn()
            .unwrap(),
    );
    let end = Instant::now() + BUDGET;
    while !tmp.path().join("opened").exists() {
        if srv.is_finished() {
            panic!(
                "source-loss reader ended before device open: {:?}",
                srv.join().unwrap()
            );
        }
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "consumer exited before reading the hole"
        );
        assert!(
            Instant::now() < end,
            "consumer did not read the initial hole"
        );
        sleep(Duration::from_millis(10)).await;
    }
    fs::write(tmp.path().join("read"), []).unwrap();
    let mut reaped = String::new();
    io::stdin().read_line(&mut reaped).unwrap();
    assert_eq!(reaped.trim_end(), "SOURCE-REAPED");
    let refused = tmp.path().join("refused");
    assert!(
        !refused.exists(),
        "consumer reported failure before source reap acknowledgement"
    );
    await_file(&refused);
    teardown.recv_timeout(BUDGET).unwrap();
    assert!(possible().is_empty());
    assert!(child.0.try_wait().unwrap().is_none());
    assert!(matches!(
        exact(async |i| n.c.poll_recall(i, &n.h, o.serial).await)
            .await
            .1,
        RecallPoll::NoRecall
    ));
    {
        // Inspecting a cache miss also pins the grant. Release this test-only pin
        // before asking whether the device and consumer have drained.
        let tidefs_delegation_rpc::InlineLookup::Miss(m) =
            cache.inline(&n.h, o.serial, OFFSET, 1).unwrap()
        else {
            panic!("discarded receive installed frame")
        };
        let missing = m.missing_frames().unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].key.ordinal, 5);
    }
    let seq = Nz::new(2).unwrap();
    let (_, QueueResult::Waiting(ticket)) =
        exact(async |i| w.c.queue_writer(i, &w.h, seq).await).await
    else {
        panic!("writer bypassed readers")
    };
    let (_, Some(before)) = exact(async |i| w.c.writer_wait(i, &w.h, ticket).await).await else {
        panic!("lost writer ticket")
    };
    assert_eq!(before.blockers.len(), 2);
    let local = before
        .blockers
        .iter()
        .find(|r| r.holder == o.scope.holder)
        .unwrap();
    assert_eq!(
        (local.incarnation, local.serial),
        (o.scope.incarnation, o.serial)
    );
    assert!(
        before
            .blockers
            .iter()
            .all(|r| r.mode == Access::Read && r.recall_requested)
    );
    let source = *before
        .blockers
        .iter()
        .find(|r| r.holder == [45; 16])
        .unwrap();
    assert!(matches!(
        exact(async |i| n.c.poll_recall(i, &n.h, o.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    fs::write(tmp.path().join("exit"), []).unwrap();
    assert!(child.0.wait().unwrap().success());
    confirm.send(()).unwrap();
    srv.join().unwrap().unwrap();
    let (_, RecallPoll::Ready(p)) = exact(async |i| n.c.poll_recall(i, &n.h, o.serial).await).await
    else {
        panic!("local reader did not drain")
    };
    let (_, idx) = exact(async |i| n.c.finish_return(i, &p).await).await;
    assert_eq!(
        exact(async |i| w.c.queue_writer(i, &w.h, seq).await)
            .await
            .1,
        QueueResult::Waiting(ticket)
    );
    let (_, Some(after)) = exact(async |i| w.c.writer_wait(i, &w.h, ticket).await).await else {
        panic!("lost blocked ticket")
    };
    assert!(after.applied_index >= idx && after.applied_index > before.applied_index);
    assert_eq!(after.blockers, [source]);
    println!(
        "five guests: wait report at {} names only dead source reader {} incarnation {}, still recalling",
        after.applied_index, source.serial, source.incarnation
    );
    println!(
        "five guests: O_DIRECT EIO left 4096 bytes unchanged and frame 5 missing; sink return {idx} after consumer exit; writer ticket {ticket} still waits for dead source"
    );
}
