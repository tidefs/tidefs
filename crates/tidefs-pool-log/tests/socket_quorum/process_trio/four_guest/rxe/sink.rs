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
    let o = prepare(&sink, &cache).await;
    let queue = sink.c.attach_reader_queue(&sink.h, o, &cache).unwrap();
    signal(&mut ctl, b'M').await;
    let mut dst = [0x55; 4096];
    let mut slots = vec![];
    let mut ords = vec![];
    tokio::task::block_in_place(|| {
        queue.read(0, &mut dst, |r| {
            tokio::runtime::Handle::current().block_on(async {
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
                )?;
                signal(&mut ctl, b'F').await;
                Ok(())
            })
        })
    })
    .unwrap();
    assert_eq!(ords, [0, 1]);
    assert_eq!(blake3::hash(&dst).as_bytes(), &expected);
    dst.fill(0);
    queue
        .read(0, &mut dst, |_| panic!("repeat needed a frame"))
        .unwrap();
    assert_eq!(blake3::hash(&dst).as_bytes(), &expected);
    let InlineLookup::Hit(staged) = cache.inline(&sink.h, o.serial, 0, 4096).unwrap() else {
        panic!("no cached read")
    };
    signal(&mut ctl, b'V').await;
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
    queue.finish_quiesced(|| Ok(())).unwrap();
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
    println!("five guests: read and repeated full block, peer authorities {slots:?}, recalled cached read refused; sink returned at {idx}");
}
