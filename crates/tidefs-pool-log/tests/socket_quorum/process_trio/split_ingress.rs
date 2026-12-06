// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One admitted application call, one dedicated recall slot. Keep an actual
//! writer retry pending across release, then read its correlated grant reply.
use super::*;
use tidefs_pool_log::write_rpc::{QueueResult, RecallPoll, ACQUIRE_ALPN};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
// A closed response stream does not promise that the server has reaped its
// single worker. Retry only an idempotent request. The held ordinary stream
// below must still produce its original reply before its unchanged deadline.
async fn exact<T>(mut call: impl AsyncFnMut() -> std::io::Result<T>) -> T {
    timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(v) = call().await {
                return v;
            }
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .expect("exact call did not complete")
}
fn queue_retry(id: u64, inc: Nz, round: Nz) -> Vec<u8> {
    let s = scope();
    let mut b = b"TDRP\x01\0\0\0\x05\x03\0\0".to_vec();
    b.extend(84u32.to_le_bytes());
    b.extend(41u32.to_le_bytes());
    b.extend(s.pool);
    b.extend(s.holder);
    for n in [s.incarnation.get(), round.get(), 0, 1] {
        b.extend(n.to_le_bytes())
    }
    b.extend(s.dataset);
    for n in [id, inc.get(), 1] {
        b.extend(n.to_le_bytes())
    }
    b.push(3);
    b
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn committed_return_can_pass_one_occupied_data_slot() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let trio = Trio::start_mode(dir.path(), 1, &ca, &c, true);
    let wc = trio.client(&roots, &c[6]);
    let rc = trio.client(&roots, &c[7]);
    let holder = |scope, i: usize| {
        Holder::start(
            dir.path(),
            scope,
            roots.clone(),
            vec![c[i].cert.clone()],
            c[i].key.clone_key(),
        )
        .unwrap()
    };
    let w = holder(scope(), 6);
    let r = holder(reader_scope(), 7);
    let (id, o) = timeout(Duration::from_secs(16), async {
        loop {
            for id in 1..=3 {
                match rc.try_acquire(id, &r, Access::Read, Nz::MIN).await {
                    Ok(TryGrant::Granted(o)) => return (id, o),
                    Ok(d) => panic!("initial reader: {d:?}"),
                    Err(_) => (),
                }
            }
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    let target = &trio.service[id as usize - 1];
    let addrs = trio.recall.unwrap();
    // The separate routing option cannot replace a slot's authenticated identity.
    let make = |peers, cred: &Cred| {
        Client::new(
            domain(),
            peers,
            roots.clone(),
            vec![cred.cert.clone()],
            cred.key.clone_key(),
        )
        .unwrap()
    };
    let shared = make(trio.service.clone(), &c[7]);
    assert!(
        shared.poll_recall(id, &r, o.serial).await.is_err(),
        "data listener negotiated recall"
    );
    let swapped = make(trio.service.clone(), &c[7])
        .with_recall_addresses([addrs[1], addrs[2], addrs[0]])
        .unwrap();
    assert!(swapped.poll_recall(id, &r, o.serial).await.is_err());
    let on_recall = make(
        std::array::from_fn(|i| Peer {
            addr: addrs[i],
            ..trio.service[i].clone()
        }),
        &c[7],
    );
    assert!(
        on_recall
            .try_acquire(id, &r, Access::Read, Nz::MIN)
            .await
            .is_err(),
        "recall listener negotiated acquisition"
    );
    assert!(matches!(
        exact(async || rc.poll_recall(id, &r, o.serial).await).await,
        RecallPoll::NoRecall
    ));
    let QueueResult::Waiting(ticket) = exact(async || wc.queue_writer(id, &w, Nz::MIN).await).await
    else {
        panic!("writer bypassed reader")
    };
    let pin = r.begin(o.serial, Access::Read).unwrap();
    // Hold final authenticated EOF of an otherwise valid queue retry. It owns
    // the single data worker and cannot activate until the reader's row is gone.
    let round = inc(71);
    let b = queue_retry(id, target.incarnation, round);
    let mut s = exact(async || test_stream(target, (&roots, &c[6]), ACQUIRE_ALPN).await).await;
    s.write_all(&b).await.unwrap();
    s.flush().await.unwrap();
    assert!(
        wc.queue_writer(id, &w, Nz::MIN).await.is_err(),
        "ordinary admission was not full"
    );
    assert!(matches!(
        exact(async || rc.poll_recall(id, &r, o.serial).await).await,
        RecallPoll::Draining
    ));
    assert!(r.begin(o.serial, Access::Read).is_err());
    pin.complete().unwrap();
    let RecallPoll::Ready(p) = exact(async || rc.poll_recall(id, &r, o.serial).await).await else {
        panic!("did not drain")
    };
    let released = exact(async || rc.finish_return(id, &p).await).await;
    assert!(released > ticket);
    // The original data worker must still be alive, not freed by its deadline.
    s.shutdown().await.unwrap();
    let mut reply = vec![];
    s.read_to_end(&mut reply).await.unwrap();
    assert_eq!(reply.len(), 84 + 81);
    let mut h = b[..84].to_vec();
    h[8..10].copy_from_slice(&0x0306u16.to_le_bytes());
    h[16..20].copy_from_slice(&81u32.to_le_bytes());
    h[36..52].copy_from_slice(&(id as u128).to_le_bytes());
    h[52..60].copy_from_slice(&target.incarnation.get().to_le_bytes());
    assert_eq!(reply[..84], h);
    let mut hash = blake3::Hasher::new();
    hash.update(b"TIDEFS:TRY-GRANT:v1\0");
    hash.update(&b);
    assert_eq!(&reply[84..116], hash.finalize().as_bytes());
    assert_eq!(reply[116], 1);
    let applied = u64::from_le_bytes(reply[125..133].try_into().unwrap());
    assert!(applied > released.get());
    let QueueResult::Granted(g) = exact(async || wc.queue_writer(id, &w, Nz::MIN).await).await
    else {
        panic!("grant not replayable")
    };
    assert_eq!(g.view.applied_index.get(), applied);
    assert_eq!(&reply[117..125], &g.serial.get().to_le_bytes());
    assert_eq!(&reply[133..], &g.view.root_digest);
    let mut write = domain()
        .prepare_write(&w, g.serial, Nz::MIN, g.view.root_digest, 0, b"lane")
        .unwrap();
    let ack = exact(async || wc.write(id, write.request()).await).await;
    let out = write.resolve(&ack).unwrap();
    assert_eq!(out.status, WriteStatus::Written);
    let mut dst = [0; 4];
    exact(async || {
        wc.read_writer(id, &w, g.serial, out.root, 0, &mut dst)
            .await
    })
    .await;
    assert_eq!(&dst, b"lane");
}
