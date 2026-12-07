// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "guest five: block reader; no voter or source private key, no block payload"]
async fn read() {
    let dir = tempfile::tempdir().unwrap();
    let mut input = Input::open(5);
    let sink = input.node(dir.path(), reader_scope());
    let expected: [u8; 32] = input.last().try_into().unwrap();
    let mut ctl = timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(s) = TcpStream::connect(addr(4, CTRL)).await {
                break s;
            }
            sleep(Duration::from_millis(40)).await
        }
    })
    .await
    .unwrap();
    let cache = VolumeCache::default();
    cache.set_frame_limit(1).unwrap();
    let o = prepare(&sink, &cache).await;
    let queue = sink.c.attach_reader_queue(&sink.h, o, &cache).unwrap();
    signal(&mut ctl, b'M').await;
    let mut dst = [0x55; 4096];
    let mut slots = vec![];
    let mut ords = vec![];
    // Use the same on-demand peer path for the first reads and the last
    // private read that will race recall. No client buffer reaches the peer.
    let mut pending = None;
    let mut fetch = |r: tidefs_canonical_frame::FrameRef| -> std::io::Result<()> {
        tokio::runtime::Handle::current().block_on(async {
            if pending.is_some() {
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            expect(&mut ctl, b'P').await;
            let (id, pair) = sink
                .c
                .locate_read_pair(
                    *slots.last().unwrap_or(&1),
                    Lookup {
                        own: o,
                        other: second_scope(),
                        side: Role::Sink,
                    },
                )
                .await?;
            slots.push(id);
            ords.push(r.key.ordinal);
            let peer = DemandPeer {
                holder: &sink.h,
                pair: &pair,
                identity: &sink.identity,
                gids: gates(),
                cache: &cache,
            };
            peer.fetch(
                socket(TcpStream::connect(addr(4, DATA)).await?),
                "localhost".try_into().unwrap(),
                r.key.ordinal,
            )
            .map_err(|e| {
                let (cause, drain) = e.into_parts();
                pending = drain;
                cause
            })?;
            signal(&mut ctl, b'F').await;
            Ok(())
        })
    };
    // With one resident frame the first read requires two peer receives; the
    // repeat snapshots its resident tail before fetching its evicted head.
    for limit in [1, 1, 2] {
        cache.set_frame_limit(limit).unwrap();
        dst.fill(0x55);

        tokio::task::block_in_place(|| queue.read(0, &mut dst, &mut fetch)).unwrap();

        assert_eq!(blake3::hash(&dst).as_bytes(), &expected);
    }
    dst.fill(0);
    queue
        .read(0, &mut dst, |_| panic!("repeat needed a frame"))
        .unwrap();
    assert_eq!(blake3::hash(&dst).as_bytes(), &expected);
    let InlineLookup::Hit(staged) = cache.inline(&sink.h, o.serial, 0, 4096).unwrap() else {
        panic!("no cached read")
    };
    cache.set_frame_limit(1).unwrap();
    let InlineLookup::Miss(m) = cache.inline(&sink.h, o.serial, 0, 4096).unwrap() else {
        panic!("shrinking retained both frames")
    };
    assert_eq!(
        m.missing_frames()
            .unwrap()
            .iter()
            .map(|r| r.key.ordinal)
            .collect::<Vec<_>>(),
        [0]
    );
    let mut assembly = m.assemble().unwrap();
    let need = assembly.next_frame().unwrap().expect("missing head");
    assert_eq!(need.key.ordinal, 0);
    tokio::task::block_in_place(|| fetch(need)).unwrap();
    assembly.capture().unwrap();
    let assembled = assembly.finish().unwrap();
    assert_eq!(ords, [0, 1, 0, 1, 0]);
    // This sink still has its local grant and a previously valid pair. A queued
    // writer will close the authority rows after the frame request arrives.
    let (_, early) = sink
        .c
        .locate_read_pair(
            slots[1],
            Lookup {
                own: o,
                other: second_scope(),
                side: Role::Sink,
            },
        )
        .await
        .unwrap();
    signal(&mut ctl, b'V').await;
    let s = TcpStream::connect(addr(4, DATA)).await.unwrap();
    let req = DemandPeer {
        holder: &sink.h,
        pair: &early,
        identity: &sink.identity,
        gids: gates(),
        cache: &cache,
    };
    let (cause, drain) =
        tokio::task::block_in_place(|| req.fetch(socket(s), "localhost".try_into().unwrap(), 0))
            .unwrap_err()
            .into_parts();
    assert!(
        drain.is_none(),
        "source refused only after our receive post: {cause}"
    );
    expect(&mut ctl, b'R').await;
    let id = slots[1];
    assert!(matches!(
        live(&ALL, async |id| sink
            .c
            .poll_recall(id, &sink.h, o.serial)
            .await)
        .await
        .1,
        RecallPoll::Draining
    ));
    dst.fill(0x55);
    assert!(matches!(
        staged.publish(&mut dst),
        Err(CacheReadError::Gate(_))
    ));
    assert_eq!(dst, [0x55; 4096]);
    assert!(matches!(
        assembled.publish(&mut dst),
        Err(CacheReadError::Gate(_))
    ));
    assert_eq!(dst, [0x55; 4096]);
    assert!(sink
        .c
        .locate_read_pair(
            id,
            Lookup {
                own: o,
                other: second_scope(),
                side: Role::Sink
            }
        )
        .await
        .is_err());
    queue
        .finish_quiesced(|| {
            if let Some(drain) = pending.as_mut() {
                drain.wait_until(std::time::Instant::now() + Duration::from_secs(3))?;
            }
            Ok(())
        })
        .unwrap();
    let (_, RecallPoll::Ready(p)) = live(&ALL, async |id| {
        sink.c.poll_recall(id, &sink.h, o.serial).await
    })
    .await
    else {
        panic!("still pinned")
    };
    let (_, idx) = live(&ALL, async |id| sink.c.finish_return(id, &p).await).await;
    println!("S9-SINK-RETURNED");
    std::io::stdout().flush().unwrap();
    println!("five guests: verified full reads with one resident frame and after growth; fetched {ords:?}, peer authorities {slots:?}, recalled cached read refused; sink returned at {idx}");
}
