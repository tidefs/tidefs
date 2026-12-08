// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Scripted pinned peers isolate worker recovery from the quorum implementation.
use super::*;
use std::sync::Arc;
use tidefs_delegation_rpc::{BoundView, GrantOffer, Recall};
use tidefs_pool_log::write_rpc::{Client, CLOSE_ALPN};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{server::TlsStream, TlsAcceptor};
type Stream = TlsStream<tokio::net::TcpStream>;
async fn accept(l: &TcpListener, a: TlsAcceptor) -> (Stream, Vec<u8>) {
    let mut s = a.accept(l.accept().await.unwrap().0).await.unwrap();
    let mut b = vec![];
    s.read_to_end(&mut b).await.unwrap();
    (s, b)
}
fn header(req: &[u8], id: u128, kind: u16, len: u32) -> Vec<u8> {
    let mut h = req[..84].to_vec();
    h[8..10].copy_from_slice(&kind.to_le_bytes());
    h[16..20].copy_from_slice(&len.to_le_bytes());
    h[36..52].copy_from_slice(&id.to_le_bytes());
    h[68..76].fill(0);
    h
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_ack_resumes_exact_return_with_ordinary_admission_full() {
    let dir = tempfile::tempdir().unwrap();
    let (d, _) = canonical::seed(dir.path(), [89; 16]);
    let (roots, c, _) = credentials();
    let l = [
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
    ];
    let peers = std::array::from_fn(|i| Peer {
        addr: l[i].local_addr().unwrap(),
        name: "localhost".try_into().unwrap(),
        incarnation: Nz::MIN,
        leaf: c[i].cert.clone(),
    });
    let scope = Scope {
        pool: d.pool,
        dataset: d.dataset,
        holder: [90; 16],
        incarnation: Nz::MIN,
    };
    let h = Arc::new(
        Holder::start(
            dir.path(),
            scope,
            roots.clone(),
            vec![c[3].cert.clone()],
            c[3].key.clone_key(),
        )
        .unwrap(),
    );
    let offer = GrantOffer {
        scope,
        serial: Nz::MIN,
        mode: Access::Read,
        view: BoundView {
            applied_index: Nz::MIN,
            root_digest: d.root,
        },
    };
    h.offer(offer).unwrap();
    let client = Arc::new(
        Client::new(
            d,
            peers,
            roots.clone(),
            vec![c[3].cert.clone()],
            c[3].key.clone_key(),
        )
        .unwrap(),
    );
    let mut w = client.recall_worker(&h, offer, 1).unwrap();
    // Each accepted TCP connection comes from a distinct, still-incomplete
    // authenticated acquire. No Tokio scheduler timing guesses to fill the cap.
    let mut calls = tokio::task::JoinSet::new();
    let mut held = Vec::new();
    for _ in 0..12 {
        let (c, h) = (client.clone(), h.clone());
        calls.spawn(async move { c.try_acquire(1, &h, Access::Read, Nz::MIN).await });
        held.push(l[0].accept().await.unwrap().0)
    }
    assert_eq!(
        client
            .try_acquire(1, &h, Access::Read, Nz::MIN)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    let recall = Recall {
        scope,
        grant: Nz::MIN,
        term: Nz::MIN,
        config: Nz::MIN,
        correlation: Nz::new(5).unwrap(),
    };
    let expected = recall.return_record();
    let first = async {
        let (mut s, b) = accept(&l[0], scripted_service(roots.clone(), &c[0], CLOSE_ALPN)).await;
        assert_eq!(b.len(), 124);
        assert_eq!(&b[8..10], &0x030bu16.to_le_bytes());
        let mut reply = header(&b, 1, 0x030c, 56);
        let mut digest = blake3::Hasher::new();
        digest.update(b"TIDEFS:SELF-CLOSE:v1\0");
        digest.update(&b);
        reply.extend(digest.finalize().as_bytes());
        for x in [1u64, 1, 5] {
            reply.extend(x.to_le_bytes())
        }
        s.write_all(&reply).await.unwrap();
        s.shutdown().await.unwrap();
        let (s, b) = accept(
            &l[0],
            scripted_service(roots.clone(), &c[0], tidefs_delegation_rpc::ALPN),
        )
        .await;
        assert_eq!(b, expected);
        s
    };
    let mut run = Box::pin(w.run());
    let first = timeout(Duration::from_secs(3), async {
        tokio::select! {s=first=>s,r=&mut run=>panic!("reported before ACK: {r:?}")}
    })
    .await
    .unwrap();
    drop(run);
    drop(first);
    assert!(h.begin(offer.serial, Access::Read).is_err());
    // Script a subsequent local offer while the old sender's ACK is unknown.
    // The old worker retains its saved permit, not the next grant's observer slot.
    let next = GrantOffer {
        serial: Nz::new(2).unwrap(),
        mode: Access::Write,
        ..offer
    };
    h.offer(next).unwrap();
    // All twelve ordinary calls are still outstanding. Admission refuses
    // this otherwise valid read before touching the writer's fresh-use bit.
    let mut dst = [0x55; 4096];
    assert_eq!(
        client
            .read_writer(1, &h, next.serial, next.view.root_digest, 0, &mut dst)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(dst, [0x55; 4096]);
    let queue = client
        .attach_block_queue(&h, next)
        .expect("full RPC budget consumed the fresh writer");
    let current = client.recall_worker(&h, next, 1).unwrap();
    assert!(client.recall_worker(&h, next, 1).is_err());
    calls.abort_all();
    while calls.join_next().await.is_some() {}
    drop(held);
    // The second peer returns a clean but mismatched ACK, then no poll response.
    // Neither permits a report nor erases the prior return. The third peer must
    // receive the same canonical bytes before returning a matching receipt.
    let rest = async {
        for i in [1usize, 2] {
            let (mut s, b) = accept(
                &l[i],
                scripted_service(roots.clone(), &c[i], tidefs_delegation_rpc::ALPN),
            )
            .await;
            assert_eq!(b, expected);
            let mut reply = header(&b, i as u128 + 1, 0x0104, 40);
            let mut hash = *blake3::hash(&b).as_bytes();
            if i == 1 {
                hash[0] ^= 1
            }
            reply.extend(hash);
            reply.extend(9u64.to_le_bytes());
            s.write_all(&reply).await.unwrap();
            s.shutdown().await.unwrap();
            if i == 1 {
                let (s, b) =
                    accept(&l[i], scripted_service(roots.clone(), &c[i], CLOSE_ALPN)).await;
                assert_eq!(&b[8..10], &0x030bu16.to_le_bytes());
                assert!(client.recall_worker(&h, next, 1).is_err()); // mismatched ACK
                drop(s)
            }
        }
    };
    let ((), receipt) = timeout(Duration::from_secs(5), async {
        tokio::join!(rest, w.run())
    })
    .await
    .unwrap();
    assert_eq!(receipt.recall, recall);
    assert_eq!(receipt.index.get(), 9);
    assert_eq!(w.run().await, receipt);
    assert!(client.recall_worker(&h, next, 1).is_err());
    drop(current);
    assert!(client.recall_worker(&h, next, 1).is_ok());
    queue.finish_quiesced(|| Ok(())).unwrap();
}

#[tokio::test]
async fn pinned_pair_reply_must_match_call_and_end_cleanly() {
    use tidefs_delegation_rpc::authority::pairing::{Lookup, Side, ALPN};
    let (roots, c, _) = credentials();
    let dir = tempfile::tempdir().unwrap();
    let (d, _) = canonical::seed(dir.path(), [89; 16]);
    let l = [
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
    ];
    let peers = std::array::from_fn(|i| Peer {
        addr: l[i].local_addr().unwrap(),
        name: "localhost".try_into().unwrap(),
        incarnation: Nz::MIN,
        leaf: c[i].cert.clone(),
    });
    let scope = Scope {
        pool: d.pool,
        dataset: d.dataset,
        holder: [51; 16],
        incarnation: Nz::MIN,
    };
    let q = Lookup {
        own: GrantOffer {
            scope,
            serial: Nz::MIN,
            mode: Access::Read,
            view: BoundView {
                applied_index: Nz::MIN,
                root_digest: d.root,
            },
        },
        other: Scope {
            holder: [52; 16],
            ..scope
        },
        side: Side::Sink,
    };
    let client = Client::new(
        d,
        peers,
        roots.clone(),
        vec![c[3].cert.clone()],
        c[3].key.clone_key(),
    )
    .unwrap();
    let acceptor = scripted_service(roots, &c[0], ALPN);
    for absent in [false, true] {
        let mut last = None;
        for case in [
            "valid",
            "old call",
            "other side",
            "wrong requester",
            "wrong slot",
            "oversize",
            "trailing",
            "short",
            "no close",
        ] {
            let server = async {
                let (mut s, call) = accept(&l[0], acceptor.clone()).await;
                assert_eq!(call.len(), 189);
                let mut b = call.clone();
                match case {
                    "old call" => b = last.take().unwrap(),
                    "other side" => b[188] = 1,
                    _ => (),
                }
                last = Some(call.clone());
                // Mutate the bytes without changing the length: the leaf
                // comparison, rather than a length check, must catch this.
                let mut me = c[3].cert.to_vec();
                if case == "wrong requester" {
                    me[0] ^= 1;
                }
                if absent {
                    b.extend(me);
                } else {
                    b.extend(2u64.to_le_bytes());
                    b.extend(2u64.to_le_bytes());
                    b.extend((me.len() as u16).to_le_bytes());
                    b.extend(me);
                    b.extend(c[4].cert.as_ref());
                }
                let mut h = header(
                    &call,
                    if case == "wrong slot" { 2 } else { 1 },
                    if absent { 0x0311 } else { 0x030e },
                    if case == "oversize" {
                        u32::MAX
                    } else {
                        b.len() as u32
                    },
                );
                match case {
                    "short" => {
                        b.pop();
                    }
                    "trailing" => b.push(0),
                    _ => (),
                }
                h.extend(b);
                s.write_all(&h).await.unwrap();
                s.flush().await.unwrap();
                if case != "no close" {
                    s.shutdown().await.unwrap();
                }
            };
            let ((), result) = tokio::join!(server, client.read_pair_outcome(1, q));
            if case != "valid" {
                assert!(result.is_err(), "accepted {case}, absent={absent}");
            } else if absent {
                assert!(result.unwrap().is_none());
            } else {
                let p = result.unwrap().unwrap();
                assert_eq!(p.sink(), &(q.own, c[3].cert.clone()));
                assert_eq!(p.source().1, c[4].cert);
            }
        }
    }
}
