// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{reader_process::retry, *};
use tidefs_canonical_frame::MAX_PAYLOAD;
use tidefs_delegation_rpc::{
    authority::pairing::{Lookup, Side},
    CacheReadError, GateError, VolumeCache,
};
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_or_recalled_frame_never_publishes_partial_block() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let d = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (domain, _) = canonical::seed(d.path(), [42; 16]);
    let t = Trio::start_fixture(d.path(), 1, &ca, &c, false, Some(&domain));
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
    let w = holder(scope_for(&domain), 6);
    let r = holder(reader_scope_for(&domain), 7);
    let wc = t.client(&roots, &c[6]);
    let rc = t.client(&roots, &c[7]);
    let (_, wo) = t.writer(&wc, &w).await;
    let data: [u8; 4096] = std::array::from_fn(|i| (i as u8).wrapping_add((i / 256) as u8));
    let mut write = domain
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
    let block = 0;
    assert_eq!(
        wc.canonical_block_witness(id, &r, o, block)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    let refs = rc.canonical_block_witness(id, &r, o, block).await.unwrap();
    assert!(rc
        .read_pair_outcome(
            id,
            Lookup {
                own: o,
                other: second_scope_for(&domain),
                side: Side::Sink,
            }
        )
        .await
        .unwrap()
        .is_none());

    let cache = VolumeCache::default();
    let fetch = |f: tidefs_canonical_frame::FrameRef, dst: &mut [u8]| {
        let at = (f.key.ordinal - 2 * block) as usize * MAX_PAYLOAD;
        dst.copy_from_slice(&data[at..at + dst.len()]);
        Ok::<(), CacheReadError>(())
    };
    let mut dst = [0x55; 4096];
    let mut calls = Vec::new();
    let incomplete = cache.prepare_witnessed_block(&r, o, refs, |f, part| {
        calls.push(f);
        if f == refs[1] {
            // Checked no-pair outcome above: there is no other authorized source.
            return Err(CacheReadError::NotCached);
        }
        fetch(f, part)
    });
    assert!(matches!(incomplete, Err(CacheReadError::NotCached)));
    assert_eq!(calls, refs);
    assert_eq!(dst, [0x55; 4096]);

    let mut calls = Vec::new();
    let corrupt = cache.prepare_witnessed_block::<CacheReadError>(&r, o, refs, |f, part| {
        calls.push(f);
        fetch(f, part)?;
        part[0] ^= 1;
        Ok(())
    });
    assert!(matches!(corrupt, Err(CacheReadError::InvalidFrame)));
    assert_eq!(
        calls,
        [refs[0]],
        "the failed second fragment cached its head"
    );
    assert_eq!(dst, [0x55; 4096]);

    // Hold a fully verified but unpublished read across recall; both the read
    // and its cache fills must stay private until the grant still permits it.
    let staged = cache.prepare_witnessed_block(&r, o, refs, fetch).unwrap();
    assert!(rc.prepare_return(id, &r, o.serial).await.unwrap().is_none());
    assert!(matches!(
        staged.publish(&mut dst),
        Err(CacheReadError::Gate(GateError::Retired))
    ));
    assert_eq!(dst, [0x55; 4096]);
    let p = rc.prepare_return(id, &r, o.serial).await.unwrap().unwrap();
    rc.finish_return(id, &p).await.unwrap();

    let (id, TryGrant::Granted(fresh)) =
        retry(async |i| rc.try_acquire(i, &r, Access::Read, inc(2)).await).await
    else {
        panic!("reader did not drain")
    };
    assert_eq!(fresh.view.root_digest, o.view.root_digest);
    let fresh_refs = rc
        .canonical_block_witness(id, &r, fresh, block)
        .await
        .unwrap();
    assert_eq!(fresh_refs, refs);
    let mut calls = Vec::new();
    cache
        .prepare_witnessed_block(&r, fresh, refs, |f, part| {
            calls.push(f);
            fetch(f, part)
        })
        .unwrap()
        .publish(&mut dst)
        .unwrap();
    assert_eq!(calls, refs, "recall published private fills");
    assert_eq!(dst, data);

    // Evict the head, keeping the tail warm. When the head's transport fails,
    // the still-cached tail can't turn the block into a successful read.
    cache.set_frame_limit(1).unwrap();
    dst.fill(0x55);
    assert!(matches!(
        cache.prepare_witnessed_block::<CacheReadError>(&r, fresh, refs, |f, _| {
            assert_eq!(f, refs[0]);
            Err(CacheReadError::NotCached)
        }),
        Err(CacheReadError::NotCached)
    ));
    assert_eq!(dst, [0x55; 4096]);
    cache
        .prepare_witnessed_block(&r, fresh, refs, |f, part| {
            assert_eq!(f, refs[0]);
            fetch(f, part)
        })
        .unwrap()
        .publish(&mut dst)
        .unwrap();
    assert_eq!(dst, data);

    // Warm both fragments before changing a different block. Old bytes alone
    // cannot satisfy a read under a new committed root.
    cache.set_frame_limit(4).unwrap();
    cache
        .prepare_witnessed_block(&r, fresh, refs, fetch)
        .unwrap()
        .publish(&mut dst)
        .unwrap();
    cache
        .prepare_witnessed_block::<CacheReadError>(&r, fresh, refs, |_, _| {
            panic!("both old-root fragments should be warm")
        })
        .unwrap()
        .publish(&mut dst)
        .unwrap();
    assert_eq!(dst, data);
    let (_, p) = retry(async |i| rc.prepare_return(i, &r, fresh.serial).await).await;
    retry(async |i| rc.finish_return(i, p.as_ref().unwrap()).await).await;
    let (_, TryGrant::Granted(next)) =
        retry(async |i| wc.try_acquire(i, &w, Access::Write, inc(2)).await).await
    else {
        panic!("writer did not acquire after the reader returned")
    };
    let mut write = domain
        .prepare_write(
            &w,
            next.serial,
            Nz::MIN,
            next.view.root_digest,
            4096,
            &[0xa9; 4096],
        )
        .unwrap();
    let (_, ack) = retry(async |i| wc.write(i, write.request()).await).await;
    let result = write.resolve(&ack).unwrap();
    assert_eq!(result.status, WriteStatus::Written);
    assert_ne!(result.root, fresh.view.root_digest);
    let (_, p) = retry(async |i| wc.prepare_return(i, &w, next.serial).await).await;
    retry(async |i| wc.finish_return(i, p.as_ref().unwrap()).await).await;
    let (id, TryGrant::Granted(changed)) =
        retry(async |i| rc.try_acquire(i, &r, Access::Read, inc(3)).await).await
    else {
        panic!("reader did not acquire after the writer returned")
    };
    assert_eq!(changed.view.root_digest, result.root);
    let changed_refs = rc
        .canonical_block_witness(id, &r, changed, block)
        .await
        .unwrap();
    let mut calls = Vec::new();
    dst.fill(0x55);
    let staged = cache
        .prepare_witnessed_block(&r, changed, changed_refs, |f, part| {
            calls.push(f);
            fetch(f, part)
        })
        .unwrap();
    assert_eq!(calls, changed_refs, "the old root supplied a cache hit");
    assert_eq!(dst, [0x55; 4096]);
    staged.publish(&mut dst).unwrap();
    assert_eq!(
        dst, data,
        "changing a different block must preserve this block"
    );
}
