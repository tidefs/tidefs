// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_block_volume_adapter_daemon::delegated_device::{
    serve_canonical_peer_reader, PeerSource, ReaderDevice,
};
use tidefs_delegation_rpc::{CacheReadError, VolumeCache};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated Linux guest: two owned ublk readers on one grant"]
async fn closing_one_device_cannot_return_the_other() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let tmp = tempfile::tempdir().unwrap();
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
