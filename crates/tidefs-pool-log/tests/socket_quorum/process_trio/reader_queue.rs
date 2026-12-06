// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{reader_process::retry, *};
use tidefs_canonical_frame::MAX_PAYLOAD;
use tidefs_delegation_rpc::VolumeCache;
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
    let mut write = domain()
        .prepare_write(
            &w,
            wo.serial,
            Nz::MIN,
            wo.view.root_digest,
            0,
            &[0x91; 4096],
        )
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
            assert!(q
                .read(0, &mut dst, |f| {
                    assert_eq!(f.key.ordinal, 1);
                    rt.block_on(async {
                        rc.prepare_read(id, &cache, &r, o.serial, MAX_PAYLOAD as u64, 1)
                            .await
                            .unwrap()
                            .publish(&mut [0])
                            .unwrap();
                        assert!(retry(async |id| rc.prepare_return(id, &r, o.serial).await)
                            .await
                            .1
                            .is_none())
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
    let (_, p) = retry(async |id| rc.prepare_return(id, &r, o.serial).await).await;
    let p = p.unwrap();
    retry(async |id| rc.finish_return(id, &p).await).await;
}
