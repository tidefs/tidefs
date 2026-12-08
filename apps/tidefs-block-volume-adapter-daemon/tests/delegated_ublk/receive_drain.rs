// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_block_volume_adapter_daemon::delegated_device::{
    serve_canonical_peer_reader, PeerSource, ReaderDevice,
};
use tidefs_canonical_frame::encode_into;
use tidefs_delegation_rpc::{authority::pairing::Lookup, CacheReadError, VolumeCache};
use tidefs_rdma_stage::peer::{DemandEndpoint, IncomingDemand, Role};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated Linux ublk and RXE: a stopped canonical reader retains its receive"]
async fn expired_discard_does_not_return_the_reader() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let gid = std::env::var("TIDEFS_TEST_LOCAL_RC_GID")
        .unwrap()
        .parse::<std::net::Ipv6Addr>()
        .unwrap();
    let gids = [gid.octets(); 2];
    let tmp = tempfile::tempdir().unwrap();
    let g = Group::start(tmp.path()).await;
    let [(rc, r), (wc, w)] = &g.owners;
    let (sc, s) = g.frame_source(tmp.path());
    let (_, TryGrant::Granted(source)) =
        exact(async |id| sc.try_acquire(id, &s, Access::Read, Nz::MIN).await).await
    else {
        panic!("no source grant")
    };
    let (id, TryGrant::Granted(reader)) =
        exact(async |id| rc.try_acquire(id, r, Access::Read, Nz::MIN).await).await
    else {
        panic!("no sink grant")
    };
    let cache = VolumeCache::default();
    let last = LAST_BLOCK / 4096;
    // Keep Linux partition probes away from the single deliberately cold read.
    for block in (0..8).chain(last - 7..=last) {
        let refs = rc.canonical_block_witness(id, r, reader, block).await.unwrap();
        cache
            .prepare_witnessed_block::<CacheReadError>(r, reader, refs, |_, dst| {
                dst.fill(0);
                Ok(())
            })
            .unwrap()
            .publish(&mut [0; 4096])
            .unwrap();
    }
    let block = 2049;
    let reference = sc.canonical_block_witness(id, &s, source, block).await.unwrap()[0];
    let (_, pair) = sc.locate_read_pair(id, Lookup {
        own: source, other: reader.scope, side: Role::Source,
    }).await.unwrap();
    let sink_identity = g.peer_identity(0);
    let source_identity = g.peer_identity(2);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (expired, deadlines) = mpsc::channel();
    let (resume, next_wait) = mpsc::channel();
    let (drained, confirmation) = mpsc::channel();
    let (confirm, confirmed) = mpsc::channel();
    let server = {
        let (rc, r) = (rc.clone(), r.clone());
        let stop = Arc::new(AtomicBool::new(false));
        thread::spawn(move || -> io::Result<()> {
            let sink = rc.canonical_frame_sink(id, &r, reader, &cache, PeerSource {
                scope: source.scope, addr, name: "localhost", gids, local_identity: &sink_identity,
            })?;
            let mut stopped = serve_canonical_peer_reader(
                ReaderDevice { client: &rc, holder: &r, offer: reader, cache: &cache, first: id },
                sink, stop,
            )?;
            for _ in 0..2 {
                // No CQ observation yet, even if the kernel queued a flush.
                let error = stopped.finish_until(Instant::now(), || panic!("confirmed before discard"))
                    .unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            }
            expired.send(()).unwrap();
            next_wait.recv_timeout(WAIT).unwrap();
            stopped.finish_until(Instant::now() + WAIT, || {
                drained.send(()).unwrap();
                confirmed.recv_timeout(WAIT).map_err(io::Error::other)
            })?;
            assert_eq!(stopped.finish_until(Instant::now() + WAIT, || panic!("confirmed twice"))
                .unwrap_err().kind(), io::ErrorKind::InvalidInput);
            Ok(())
        })
    };
    let read = tokio::task::spawn_blocking(move || {
        let (_, dev) = open_owned_direct_except(std::process::id(), false, None, CANONICAL_BYTES);
        let mut bytes = Aligned([0x55; 4096]);
        assert_eq!(dev.read_at(&mut bytes.0, 0).unwrap(), 4096);
        assert_eq!(bytes.0, [0; 4096]);
        bytes.0.fill(0x55);
        assert_eq!(dev.read_at(&mut bytes.0, block * 4096).unwrap_err().raw_os_error(), Some(libc::EIO));
        assert_eq!(bytes.0, [0x55; 4096]);
    });
    let socket = timeout(WAIT, listener.accept()).await.unwrap().unwrap().0.into_std().unwrap();
    socket.set_nonblocking(false).unwrap();
    let prepared = tokio::task::block_in_place(|| {
        let demand = IncomingDemand::accept(&source_identity, socket, &pair.sink().1).unwrap();
        demand.prepare_witnessed_send(&DemandEndpoint {
            holder: &s, pair: &pair, identity: &source_identity, gids,
        }, reference, |frame| {
            let bytes = vec![0; reference.payload_len as usize];
            assert_eq!(encode_into(reference.key, &bytes, frame), Ok(reference));
            Ok(())
        }).unwrap()
    });
    // Hold the prepared but unsubmitted SEND until the sink times out.
    timeout(WAIT, read).await.unwrap().unwrap();
    deadlines.recv_timeout(WAIT).unwrap();
    assert!(possible().is_empty(), "Linux device still exists after stop");
    assert!(matches!(rc.poll_recall(id, r, reader.serial).await.unwrap(), RecallPoll::NoRecall));
    drop(prepared);
    let seq = Nz::MIN;
    let queued = wc.queue_writer(id, w, seq).await.unwrap();
    let QueueResult::Waiting(ticket) = queued else {
        panic!("expected a waiting writer while the reader is pinned, got {queued:?}")
    };
    assert!(matches!(rc.poll_recall(id, r, reader.serial).await.unwrap(), RecallPoll::Draining));
    let RecallPoll::Ready(p) = sc.poll_recall(id, &s, source.serial).await.unwrap() else {
        panic!("source has no live SEND")
    };
    let source_return = sc.finish_return(id, &p).await.unwrap();
    assert_eq!(wc.queue_writer(id, w, seq).await.unwrap(), QueueResult::Waiting(ticket));
    resume.send(()).unwrap();
    confirmation.recv_timeout(WAIT).unwrap();
    assert!(matches!(rc.poll_recall(id, r, reader.serial).await.unwrap(), RecallPoll::Draining));
    confirm.send(()).unwrap();
    server.join().unwrap().unwrap();
    let RecallPoll::Ready(p) = rc.poll_recall(id, r, reader.serial).await.unwrap() else {
        panic!("provider and consumer drain did not settle the reader")
    };
    assert_eq!(wc.queue_writer(id, w, seq).await.unwrap(), QueueResult::Waiting(ticket));
    let reader_return = rc.finish_return(id, &p).await.unwrap();
    let QueueResult::Granted(next) = wc.queue_writer(id, w, seq).await.unwrap() else {
        panic!("writer still blocked after both returns")
    };
    assert!(ticket < source_return && source_return < reader_return);
    assert!(reader_return < next.view.applied_index);
    assert_eq!(next.view.root_digest, reader.view.root_digest);
    println!("canonical ublk: unchanged EIO; two expired discard waits retained ticket {ticket}; writer followed source return {source_return} and reader return {reader_return}");
}
