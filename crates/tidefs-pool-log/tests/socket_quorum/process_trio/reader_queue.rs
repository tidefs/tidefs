// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{reader_process::retry, *};
use tidefs_canonical_frame::MAX_PAYLOAD;
use tidefs_delegation_rpc::{
    authority::pairing::{Lookup, Side},
    VolumeCache,
};
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_or_recalled_frame_never_publishes_partial_block() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let d = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let t = Trio::start(d.path(), 1, &ca, &c);
    let holder = |scope, i: usize| {
        Holder::start(
            d.path(),
            scope,
            roots.clone(),
            vec![c[i].cert.clone()],
            c[i].key.clone_key(),
        )
        .unwrap()
    };
    let w = holder(scope(), 6);
    let r = holder(reader_scope(), 7);
    let wc = t.client(&roots, &c[6]);
    let rc = t.client(&roots, &c[7]);
    let (_, wo) = t.writer(&wc, &w).await;
    let data: [u8; 4096] = std::array::from_fn(|i| (i as u8).wrapping_add((i / 256) as u8));
    let mut write = domain()
        .prepare_write(&w, wo.serial, Nz::MIN, wo.view.root_digest, 0, &data)
        .unwrap();
    let (_, ack) = retry(async |id| wc.write(id, write.request()).await).await;
    assert_eq!(write.resolve(&ack).unwrap().status, WriteStatus::Written);
    let (_, p) = retry(async |id| wc.prepare_return(id, &w, wo.serial).await).await;
    let p = p.unwrap();
    retry(async |id| wc.finish_return(id, &p).await).await;
    let (id, TryGrant::Granted(o)) =
        retry(async |id| rc.try_acquire(id, &r, Access::Read, Nz::MIN).await).await
    else {
        panic!("missing reader")
    };
    // Hold a verified map-only reply private in a separate, cold cache.
    let delayed_cache = VolumeCache::default();
    let delayed_map = rc
        .prepare_read(id, &delayed_cache, &r, o.serial, 0, 0)
        .await
        .unwrap();
    let cache = VolumeCache::default();
    assert!(wc.attach_reader_queue(&r, o, &cache).is_err());
    let q = rc.attach_reader_queue(&r, o, &cache).unwrap();
    let mut dst = [0x55; 4096];
    assert!(q.read(0, &mut dst, |_| panic!("no map")).is_err());
    assert_eq!(dst, [0x55; 4096]);
    rc.prepare_read(id, &cache, &r, o.serial, 0, 0)
        .await
        .unwrap()
        .publish(&mut [])
        .unwrap();
    let mut ords = vec![];
    assert_eq!(
        q.read(0, &mut dst, |f| {
            ords.push(f.key.ordinal);
            Ok(())
        })
        .unwrap_err()
        .kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(ords, [0]); // No verified first frame: stop before requesting its neighbour.
    assert_eq!(dst, [0x55; 4096]);
    // The first cache fill really succeeded. Failure of its neighbour is not a
    // successful short block. The callback never owns the application's output.
    let rt = tokio::runtime::Handle::current();
    std::thread::scope(|s| {
        s.spawn(|| {
            assert!(q
                .read(0, &mut dst, |f| {
                    if f.key.ordinal == 1 {
                        return Err(std::io::ErrorKind::BrokenPipe.into());
                    }
                    rt.block_on(async {
                        let mut wrong = f;
                        wrong.digest[0] ^= 1;
                        // A different enrolled client must be refused before
                        // inspecting even the map-selected identity.
                        for operand in [f, wrong] {
                            assert_eq!(
                                wc.warm_inline_frame(id, &cache, &r, o.serial, operand)
                                    .await
                                    .unwrap_err()
                                    .kind(),
                                std::io::ErrorKind::PermissionDenied,
                                "foreign client inspected the reader's frame reference"
                            );
                        }
                        assert!(rc
                            .warm_inline_frame(id, &cache, &r, o.serial, wrong)
                            .await
                            .is_err());
                        assert!(matches!(
                            cache.inline(&r, o.serial, 0, 1).unwrap(),
                            tidefs_delegation_rpc::InlineLookup::Miss(_)
                        ));
                        rc.warm_inline_frame(id, &cache, &r, o.serial, f)
                            .await
                            .unwrap();
                    });
                    Ok(())
                })
                .is_err());
            assert_eq!(dst, [0x55; 4096]);
            let no_source = || {
                let other = second_scope();
                assert!(rt
                    .block_on(rc.read_pair_outcome(
                        id,
                        Lookup {
                            own: o,
                            other,
                            side: Side::Sink
                        }
                    ))
                    .unwrap()
                    .is_none());
            };
            assert_eq!(
                q.read_if_available(0, &mut dst, |f| {
                    assert_eq!(f.key.ordinal, 1);
                    no_source();
                    Ok(())
                })
                .unwrap(),
                None
            );
            assert_eq!(dst, [0x55; 4096]);
            // A separate voter read has verified the tail but not published it.
            // Schedule its installation between demand selection and the checked
            // absence reaching the queue. No peer returns any payload here.
            let mut fill = Some(
                rt.block_on(rc.prepare_read(id, &cache, &r, o.serial, MAX_PAYLOAD as u64, 1))
                    .unwrap(),
            );
            let got = q
                .read_if_available(0, &mut dst, |f| {
                    assert_eq!(f.key.ordinal, 1);
                    no_source();
                    fill.take().unwrap().publish(&mut [0]).unwrap();
                    Ok(())
                })
                .unwrap();
            assert_eq!(
                got,
                Some(()),
                "checked absence masked a completed cache fill"
            );
            assert!(fill.is_none());
            assert_eq!(dst, data);
            // Keep the tail, then race a failed fetch with a verified head fill.
            // Even a complete block cannot hide an error from the active attempt.
            cache.set_frame_limit(1).unwrap();
            dst.fill(0x55);
            let err = q
                .read_if_available(0, &mut dst, |f| {
                    assert_eq!(f.key.ordinal, 0);
                    rt.block_on(rc.warm_inline_frame(id, &cache, &r, o.serial, f))?;
                    Err(std::io::ErrorKind::BrokenPipe.into())
                })
                .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
            assert_eq!(dst, [0x55; 4096]);
            // The head is now resident. Recall during the tail refill must
            // still stop publication under the original grant.
            assert!(q
                .read_if_available(0, &mut dst, |f| {
                    assert_eq!(f.key.ordinal, 1);
                    no_source();
                    rt.block_on(async {
                        rc.warm_inline_frame(id, &cache, &r, o.serial, f)
                            .await
                            .unwrap();
                        assert!(rc.prepare_return(id, &r, o.serial).await.unwrap().is_none());
                    });
                    Ok(())
                })
                .is_err());
            assert_eq!(dst, [0x55; 4096]);
        })
        .join()
        .unwrap()
    });
    q.finish_quiesced(|| Ok(())).unwrap();
    assert!(rc.prepare_return(id, &r, o.serial).await.unwrap().is_none());
    assert!(matches!(
        delayed_map.publish(&mut []),
        Err(tidefs_delegation_rpc::CacheReadError::Gate(
            tidefs_delegation_rpc::GateError::Retired
        ))
    ));
    let (_, p) = retry(async |id| rc.prepare_return(id, &r, o.serial).await).await;
    let p = p.unwrap();
    retry(async |id| rc.finish_return(id, &p).await).await;
    let (id, TryGrant::Granted(fresh)) =
        retry(async |i| rc.try_acquire(i, &r, Access::Read, inc(2)).await).await
    else {
        panic!("reader did not drain")
    };
    assert_eq!(fresh.view.root_digest, o.view.root_digest);
    // Same root: an early install would turn this zero-length probe into a hit.
    assert!(matches!(
        delayed_cache.inline(&r, fresh.serial, 0, 0).unwrap(),
        tidefs_delegation_rpc::InlineLookup::Miss(_)
    ));
    // Both frames are initially missing. An independent read stages the tail
    // before block assembly, then publishes it while the head is being fetched.
    rc.prepare_reader_map(id, &delayed_cache, &r, fresh.serial)
        .await
        .unwrap();
    let next = rc.attach_reader_queue(&r, fresh, &delayed_cache).unwrap();
    let mut tail = Some(
        rc.prepare_read(id, &delayed_cache, &r, fresh.serial, MAX_PAYLOAD as u64, 1)
            .await
            .unwrap(),
    );
    let mut calls = Vec::new();
    dst.fill(0x55);
    tokio::task::block_in_place(|| {
        next.read(0, &mut dst, |f| {
            calls.push(f.key.ordinal);
            if f.key.ordinal != 0 {
                return Err(std::io::Error::other(
                    "queued a peer demand for an already resident tail",
                ));
            }
            rt.block_on(rc.warm_inline_frame(id, &delayed_cache, &r, fresh.serial, f))?;
            tail.take().unwrap().publish(&mut [0]).unwrap();
            Ok(())
        })
    })
    .unwrap();
    assert_eq!(calls, [0]);
    assert_eq!(dst, data);
    next.finish_quiesced(|| Ok(())).unwrap();
}
