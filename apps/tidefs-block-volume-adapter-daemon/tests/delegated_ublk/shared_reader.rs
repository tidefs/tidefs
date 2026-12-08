// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_block_volume_adapter_daemon::delegated_device::{
    run_delegated_read_device, ReaderDevice,
};
use tidefs_delegation_rpc::{authority::WriteStatus, VolumeCache};

#[cfg(feature = "native-reader-tests")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated Linux guest: two owned ublk readers on one grant"]
async fn closing_one_device_cannot_return_the_other() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    use tidefs_block_volume_adapter_daemon::delegated_device::{
        serve_canonical_peer_reader, PeerSource,
    };
    use tidefs_delegation_rpc::CacheReadError;

    let group = Group::start(tmp.path()).await;
    let [(rc, r), (wc, w)] = &group.owners;
    let (id, TryGrant::Granted(seed)) =
        exact(async |id| wc.try_acquire(id, w, Access::Write, Nz::MIN).await).await
    else {
        panic!("no seed writer")
    };
    let block = LAST_BLOCK / 4096;
    let mut queue = wc.attach_block_queue(w, seed).unwrap();
    let (id, _) = queue.write_routed(id, block as usize, &pattern()).await.unwrap();
    queue.flush().unwrap();
    queue.finish_quiesced(|| Ok(())).unwrap();
    let permit = wc.prepare_return(id, w, seed.serial).await.unwrap().unwrap();
    wc.finish_return(id, &permit).await.unwrap();
    let (id, TryGrant::Granted(offer)) =
        exact(async |id| rc.try_acquire(id, r, Access::Read, Nz::MIN).await).await
    else {
        panic!("no reader")
    };
    let off = LAST_BLOCK;
    let cache = Arc::new(VolumeCache::default());
    // Prime the immutable cache with the known committed fixture bytes. The
    // real voter witness authenticates both fragments, including each hole.
    // This test checks Linux and consumer pins, not cold peer transport.
    // Include the partition probes at the front and read-ahead at the end.
    let blocks = (0..8).chain(block - 7..=block);
    for number in blocks {
        let bytes = if number == block { pattern() } else { [0; 4096] };
        let refs = rc.canonical_block_witness(id, r, offer, number).await.unwrap();
        cache
            .prepare_witnessed_block::<CacheReadError>(r, offer, refs, |reference, dst| {
                let offset = if reference == refs[0] { 0 } else { 4096 - dst.len() };
                dst.copy_from_slice(&bytes[offset..offset + dst.len()]);
                Ok(())
            })
            .unwrap()
            .publish(&mut [0; 4096])
            .unwrap();
    }
    let launch = |stop: Arc<AtomicBool>| {
        let (client, holder, cache) = (rc.clone(), r.clone(), cache.clone());
        let source = seed.scope;
        let identity = group.reader_identity();
        let (deleted, removed) = mpsc::channel();
        let (confirm, wait) = mpsc::channel();
        let srv = thread::spawn(move || {
            let spec = ReaderDevice {
                client: &client,
                holder: &holder,
                cache: &cache,
                offer,
                first: id,
            };
            let sink = client.canonical_frame_sink(
                id,
                &holder,
                offer,
                &cache,
                PeerSource {
                    scope: source,
                    addr: ([127, 0, 0, 1], 1).into(),
                    name: "localhost",
                    gids: [1_u128.to_be_bytes(), 2_u128.to_be_bytes()],
                    local_identity: &identity,
                },
            )?;
            serve_canonical_peer_reader(spec, sink, stop)?.finish_until(Instant::now() + WAIT, || {
                deleted.send(()).map_err(io::Error::other)?;
                wait.recv_timeout(WAIT).map_err(io::Error::other)
            })
        });
        (srv, removed, confirm)
    };
    // Open the retained consumer before creating its sibling, so each read
    // is attributed to a different kernel device owned by this process.
    let (retained, removed, confirm) = launch(Arc::default());
    let mut child = Consumer::start(tmp.path(), "retain");
    let first = child.observed(tmp.path()).await;
    let stop = Arc::new(AtomicBool::new(false));
    let (other, other_removed, other_confirm) = launch(stop.clone());
    let (second, fd) = open_owned_direct_except(std::process::id(), false, Some(first), CANONICAL_BYTES);
    let mut block = Aligned([0x55; 4096]);
    assert_eq!(fd.read_at(&mut block.0, off).unwrap(), 4096);
    assert_eq!(block.0, pattern());
    drop(fd);
    stop.store(true, Ordering::Release);
    other_removed.recv_timeout(WAIT).unwrap();
    assert!(!Path::new(&format!("/sys/class/block/ublkb{second}")).exists());
    assert!(!r.is_retired(offer.serial).unwrap());
    assert!(owns(first, std::process::id()));
    other_confirm.send(()).unwrap();
    other.join().unwrap().unwrap();
    assert!(
        r.is_retired(offer.serial).unwrap(),
        "clean close did not retire the shared serial"
    );
    removed
        .recv_timeout(WAIT)
        .expect("sibling ignored local retirement");
    assert!(possible().is_empty());
    fs::write(tmp.path().join("sample"), []).unwrap();
    timeout(WAIT, async {
        while !tmp.path().join("cached").exists() {
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
    assert_eq!(fs::read(tmp.path().join("cached")).unwrap(), pattern());
    let seq = Nz::new(2).unwrap();
    let QueueResult::Waiting(ticket) = wc.queue_writer(id, w, seq).await.unwrap() else {
        panic!("writer bypassed retained consumer")
    };
    assert!(
        matches!(
            rc.poll_recall(id, r, offer.serial).await.unwrap(),
            RecallPoll::Draining
        ),
        "one close discharged both device pins"
    );
    assert_eq!(
        wc.queue_writer(id, w, seq).await.unwrap(),
        QueueResult::Waiting(ticket)
    );
    fs::write(tmp.path().join("exit"), []).unwrap();
    assert!(child.0.wait().unwrap().success());
    confirm.send(()).unwrap();
    retained.join().unwrap().unwrap();
    let RecallPoll::Ready(p) = rc.poll_recall(id, r, offer.serial).await.unwrap() else {
        panic!("last device did not drain")
    };
    assert_eq!(
        wc.queue_writer(id, w, seq).await.unwrap(),
        QueueResult::Waiting(ticket),
        "local drain is not a committed return"
    );
    let release = rc.finish_return(id, &p).await.unwrap();
    let QueueResult::Granted(next) = wc.queue_writer(id, w, seq).await.unwrap() else {
        panic!("waiting writer did not acquire")
    };
    assert!(next.view.applied_index > release);
    assert_eq!(next.view.root_digest, offer.view.root_digest);
    println!("ublkb{first} and ublkb{second} read the same 4096 bytes; one close retired the serial, but ticket {ticket} waited for the other consumer and return {release}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated Linux guest: shared grant retired during a direct read's final fill"]
async fn sibling_close_refuses_fully_fetched_read() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let group = Group::inline_reader_fixture(tmp.path()).await;
    let [(rc, r), _] = &group.owners;
    let (id, offer) = grant_reader(&group).await;
    let cache = VolumeCache::default();
    rc.prepare_reader_map(id, &cache, r, offer.serial)
        .await
        .unwrap();
    let device = || ReaderDevice {
        client: rc,
        holder: r,
        cache: &cache,
        offer,
        first: id,
    };
    let rt = tokio::runtime::Handle::current();
    let pid = std::process::id();
    thread::scope(|s| {
        let (arrived, filled) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let (closed, consumer_gone) = mpsc::channel();
        let cache = &cache;
        let reader = s.spawn(move || {
            run_delegated_read_device(
                device(),
                Arc::default(),
                |f| {
                    rt.block_on(rc.warm_inline_frame(id, cache, r, offer.serial, f))?;
                    arrived.send(f.key.ordinal).unwrap();
                    // The head is already private. Only the final capture and publication
                    // remain after the tail's fetch callback returns.
                    if f.key.ordinal == 8 {
                        wait.recv_timeout(WAIT).unwrap();
                    }
                    Ok(())
                },
                || consumer_gone.recv_timeout(WAIT).map_err(io::Error::other),
            )
        });
        let (first, left) = open_owned_direct_except(pid, false, None, tidefs_pool_log::VOLUME_BYTES);
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let sibling = s.spawn(move || {
            run_delegated_read_device(
                device(),
                signal,
                |_| Err(io::Error::other("unexpected sibling fetch")),
                || Ok(()),
            )
        });
        let (_, right) = open_owned_direct_except(pid, false, Some(first), tidefs_pool_log::VOLUME_BYTES);
        let read = s.spawn(move || {
            let mut out = Aligned([0x55; 4096]);
            let result = left.read_at(&mut out.0, 7 * 4096);
            drop(left);
            closed.send(()).unwrap();
            (result, out)
        });
        assert_eq!(filled.recv_timeout(WAIT).unwrap(), 7);
        assert_eq!(filled.recv_timeout(WAIT).unwrap(), 8);
        drop(right);
        stop.store(true, Ordering::Release);
        sibling.join().unwrap().unwrap();
        assert!(owns(first, pid) && r.is_retired(offer.serial).unwrap());
        resume.send(()).unwrap();
        let (result, out) = read.join().unwrap();
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
        assert_eq!(out.0, [0x55; 4096]);
        reader.join().unwrap().unwrap();
    });
    assert!(possible().is_empty());
    assert!(matches!(
        rc.poll_recall(id, r, offer.serial).await.unwrap(),
        RecallPoll::NoRecall
    ));
    let permit = rc
        .prepare_return(id, r, offer.serial)
        .await
        .unwrap()
        .unwrap();
    rc.finish_return(id, &permit).await.unwrap();
}

// Read a committed final block, not a synthetic cache entry.
async fn grant_reader(group: &Group) -> (u64, GrantOffer) {
    let [(rc, r), (wc, w)] = &group.owners;
    let (id, TryGrant::Granted(seed)) =
        exact(async |id| wc.try_acquire(id, w, Access::Write, Nz::MIN).await).await
    else {
        panic!("no seed writer")
    };
    let off = 7 * 4096;
    let mut op = group
        .domain
        .prepare_write(
            w,
            seed.serial,
            Nz::MIN,
            seed.view.root_digest,
            off,
            &pattern(),
        )
        .unwrap();
    let ack = wc.write(id, op.request()).await.unwrap();
    let written = op.resolve(&ack).unwrap();
    assert_eq!(written.status, WriteStatus::Written);
    let permit = wc
        .prepare_return(id, w, seed.serial)
        .await
        .unwrap()
        .unwrap();
    wc.finish_return(id, &permit).await.unwrap();
    let TryGrant::Granted(offer) = rc.try_acquire(id, r, Access::Read, Nz::MIN).await.unwrap()
    else {
        panic!("no reader")
    };
    (id, offer)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated guest: two Linux devices competing for one verified cache slot"]
async fn eviction_after_fetch_refuses_one_read_not_the_device() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let group = Group::inline_reader_fixture(tmp.path()).await;
    let [(rc, r), _] = &group.owners;
    let (id, offer) = grant_reader(&group).await;
    let cache = Arc::new(VolumeCache::default());
    cache.set_frame_limit(1).unwrap();
    rc.prepare_read(id, &cache, r, offer.serial, 0, 0)
        .await
        .unwrap()
        .publish(&mut [])
        .unwrap();
    let head = 7;
    let off = 7 * 4096;
    // Pause A after the verified head arrived, before the queue captures it.
    // B consumes that head, then installs the tail in the same slot.
    let launch = |pause: bool| {
        let (client, holder, cache) = (rc.clone(), r.clone(), cache.clone());
        let rt = tokio::runtime::Handle::current();
        let (arrived, filled) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = calls.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let srv = thread::spawn(move || {
            run_delegated_read_device(
                ReaderDevice {
                    client: &client,
                    holder: &holder,
                    cache: &cache,
                    offer,
                    first: id,
                },
                signal,
                |f| {
                    rt.block_on(client.warm_inline_frame(id, &cache, &holder, offer.serial, f))?;
                    let first = {
                        let mut calls = seen.lock().unwrap();
                        calls.push(f.key.ordinal);
                        calls.len() == 1
                    };
                    if pause && first {
                        arrived.send(f.key.ordinal).unwrap();
                        wait.recv_timeout(WAIT).unwrap();
                    }
                    Ok(())
                },
                || Ok(()),
            )
        });
        (srv, stop, calls, filled, resume)
    };
    let pid = std::process::id();
    let (a, stop_a, a_calls, filled, resume) = launch(true);
    let (first, left) = open_owned_direct_except(pid, false, None, tidefs_pool_log::VOLUME_BYTES);
    let (b, stop_b, b_calls, _, _) = launch(false);
    let (second, right) = open_owned_direct_except(pid, false, Some(first), tidefs_pool_log::VOLUME_BYTES);
    thread::scope(|s| {
        let left_read = s.spawn(|| {
            let mut out = Aligned([0x55; 4096]);
            assert_eq!(
                left.read_at(&mut out.0, off).unwrap_err().raw_os_error(),
                Some(libc::EIO)
            );
            assert_eq!(out.0, [0x55; 4096]);
        });
        assert_eq!(filled.recv_timeout(WAIT).unwrap(), head);
        let mut out = Aligned([0x55; 4096]);
        assert_eq!(right.read_at(&mut out.0, off).unwrap(), 4096);
        assert_eq!(out.0, pattern());
        assert_eq!(*b_calls.lock().unwrap(), [head + 1]);
        resume.send(()).unwrap();
        left_read.join().unwrap();
    });
    assert_eq!(*a_calls.lock().unwrap(), [head]);
    assert!(
        !stop_a.load(Ordering::Acquire),
        "eviction retired the reader device"
    );
    assert!(owns(first, pid) && owns(second, pid) && !r.is_retired(offer.serial).unwrap());
    let mut again = Aligned([0x55; 4096]);
    assert_eq!(left.read_at(&mut again.0, off).unwrap(), 4096);
    assert_eq!(again.0, pattern());
    assert_eq!(*a_calls.lock().unwrap(), [head, head]);
    drop((left, right));
    stop_a.store(true, Ordering::Release);
    stop_b.store(true, Ordering::Release);
    a.join().unwrap().unwrap();
    b.join().unwrap().unwrap();
    let p = rc
        .prepare_return(id, r, offer.serial)
        .await
        .unwrap()
        .unwrap();
    rc.finish_return(id, &p).await.unwrap();
    assert!(possible().is_empty());
    println!("ublkb{first} lost its fetched head to ublkb{second}'s tail; one EIO left 4096 bytes unchanged, same descriptor retry read the committed block");
}
