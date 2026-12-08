// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One aligned logical block is one decision, even at the short last frame.
use super::*;
use tidefs_canonical_frame::MAX_PAYLOAD;
use tidefs_delegation_rpc::{CacheReadError, VolumeCache, INLINE_BLOCK_BYTES as BLOCK};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_block_reply_survives_takeover_and_cold_read_handoff() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (d, _) = canonical::seed(dir.path(), [42; 16]);
    let mut trio = Trio::start_fixture(dir.path(), 1, &ca, &c, false, Some(&d));
    let wc = trio.client(&roots, &c[6]);
    let w = Holder::start(
        dir.path(),
        scope_for(&d),
        roots.clone(),
        vec![c[6].cert.clone()],
        c[6].key.clone_key(),
    )
    .unwrap();
    let (old, offer) = trio.writer(&wc, &w).await;
    let id = old as u64 + 1;
    let at = d.volume_bytes - BLOCK as u64;
    let data: [u8; BLOCK] = std::array::from_fn(|i| ((i * 19 + i / 127 + 3) % 251) as u8);
    for (off, n) in [
        (at - 1, BLOCK),
        (at, BLOCK - 1),
        (at + BLOCK as u64, BLOCK),
        (u64::MAX, BLOCK),
    ] {
        assert!(d
            .prepare_write(
                &w,
                offer.serial,
                Nz::MIN,
                offer.view.root_digest,
                off,
                &data[..n]
            )
            .is_err());
    }
    let mut pending = d
        .prepare_write(&w, offer.serial, Nz::MIN, offer.view.root_digest, at, &data)
        .unwrap();
    lose_write_reply(
        &d,
        (id, &trio.service[old]),
        (&roots, &c[6]),
        offer,
        at,
        &data,
    )
    .await;
    // A nonleader can witness an exact saved decision, never an uncommitted ACK.
    // Do not complete the holder pin from this observation. Lose the serving voter.
    let seen = timeout(Duration::from_secs(8), async {
        loop {
            for slot in 1..=3 {
                if slot != id {
                    if let Ok(r) = wc.write(slot, pending.request()).await {
                        return r.outcome();
                    }
                }
            }
            sleep(Duration::from_millis(15)).await
        }
    })
    .await
    .unwrap();
    assert_eq!(
        (seen.status, seen.count),
        (WriteStatus::Written, BLOCK as u32)
    );
    assert!(w.begin(offer.serial, Access::Write).is_err());
    trio.workers[old].kill();
    let (new, again) = trio.writer(&wc, &w).await;
    assert_ne!(old, new);
    assert_eq!(offer, again);
    let id = new as u64 + 1;
    let replay = wc.write(id, pending.request()).await.unwrap();
    assert_eq!(pending.resolve(&replay).unwrap(), seen);
    let mut dst = [0x55; BLOCK];
    wc.read_writer(id, &w, offer.serial, seen.root, at, &mut dst)
        .await
        .unwrap();
    assert_eq!(dst, data);
    let other = [0xed; BLOCK];
    let adjacent = at - BLOCK as u64;
    let mut next = d
        .prepare_write(&w, offer.serial, inc(2), seen.root, adjacent, &other)
        .unwrap();
    let reply = wc.write(id, next.request()).await.unwrap();
    let final_write = next.resolve(&reply).unwrap();
    assert_eq!(
        (final_write.status, final_write.count),
        (WriteStatus::Written, BLOCK as u32)
    );
    assert!(final_write.index > seen.index);
    for v in &mut trio.workers {
        if v.0.is_some() {
            v.kill()
        }
    }
    drop(trio);
    let cold = Trio::start_fixture(dir.path(), 2, &ca, &c, false, Some(&d));
    let wc = cold.client(&roots, &c[6]);
    let (slot, o) = cold.writer(&wc, &w).await;
    assert_eq!(offer, o);
    let id = slot as u64 + 1;
    assert_eq!(
        wc.write(id, pending.request()).await.unwrap().outcome(),
        seen
    );
    assert_eq!(
        wc.write(id, next.request()).await.unwrap().outcome(),
        final_write
    );
    let permit = wc.prepare_return(id, &w, o.serial).await.unwrap().unwrap();
    wc.finish_return(id, &permit).await.unwrap();
    let r = Holder::start(
        dir.path(),
        Scope {
            holder: [44; 16],
            ..scope_for(&d)
        },
        roots.clone(),
        vec![c[7].cert.clone()],
        c[7].key.clone_key(),
    )
    .unwrap();
    let rc = cold.client(&roots, &c[7]);
    let TryGrant::Granted(o) = rc.try_acquire(id, &r, Access::Read, Nz::MIN).await.unwrap() else {
        panic!("reader not granted")
    };
    assert_eq!(o.view.root_digest, final_write.root);
    let cache = VolumeCache::default();
    for (off, expected) in [(adjacent, &other), (at, &data)] {
        let block = off / BLOCK as u64;
        let refs = rc.canonical_block_witness(id, &r, o, block).await.unwrap();
        cache
            .prepare_witnessed_block::<CacheReadError>(&r, o, refs, |part, dst| {
                let offset = (part.key.ordinal - 2 * block) as usize * MAX_PAYLOAD;
                dst.copy_from_slice(&expected[offset..offset + dst.len()]);
                Ok(())
            })
            .unwrap()
            .publish(&mut dst)
            .unwrap();
        assert_eq!(&dst, expected)
    }
    let refs = rc
        .canonical_block_witness(id, &r, o, at / BLOCK as u64)
        .await
        .unwrap();
    let late = cache
        .prepare_witnessed_block::<CacheReadError>(&r, o, refs, |_, _| {
            panic!("expected a hit on the final block's verified frames")
        })
        .unwrap();
    assert!(rc.prepare_return(id, &r, o.serial).await.unwrap().is_none());
    dst.fill(0x55);
    assert!(late.publish(&mut dst).is_err());
    assert_eq!(dst, [0x55; BLOCK]);
    let p = rc.prepare_return(id, &r, o.serial).await.unwrap().unwrap();
    assert!(rc.finish_return(id, &p).await.unwrap() > final_write.index);
}
