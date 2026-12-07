// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{reader_process::*, *};
use tidefs_delegation_rpc::authority::{
    pairing::{Lookup, Side},
    ReadPair,
};
fn describe(p: &ReadPair) -> String {
    let mut fields = Vec::new();
    for (o, leaf) in [p.source(), p.sink()] {
        fields.push(format!("{o:?} {}", blake3::hash(leaf)))
    }
    fields.join("\n")
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "private source process for the reader pairing test"]
async fn source() {
    assert_eq!(std::env::var("TIDEFS_TEST_PAIR_SOURCE").as_deref(), Ok("1"));
    let (h, c) = configured_reader();
    let (_, TryGrant::Granted(o)) =
        retry(async |id| c.try_acquire(id, &h, Access::Read, Nz::MIN).await).await
    else {
        panic!("missing source grant")
    };
    let q = Lookup {
        own: o,
        other: second_scope(),
        side: Side::Source,
    };
    let (_, pair) = retry(async |id| c.read_pair(id, q).await).await;
    assert_eq!(pair.source().0, o);
    report("plan", describe(&pair));
    // The parent signals after querying the successor leader. It does not send an
    // offer, counterpart certificate, pair, recall permit or authority handle.
    let mut signal = [0];
    std::io::stdin().read_exact(&mut signal).unwrap();
    assert_eq!(signal, [1]);
    let (_, receipt) = retry(async |id| c.prepare_return(id, &h, o.serial).await).await;
    let permit = receipt.expect("planning must not pin the grant");
    assert!(h.begin(pair.source().0.serial, Access::Read).is_err());
    report("closing", o.serial.to_string());
    std::io::stdin().read_exact(&mut signal).unwrap();
    assert_eq!(signal, [2]);
    let (_, n) = retry(async |id| c.finish_return(id, &permit).await).await;
    report("released", n.to_string());
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_readers_get_same_pair_but_recall_blocks_rediscovery() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let mut trio = Trio::start(dir.path(), 1, &ca, &c);
    let sink = Holder::start(
        dir.path(),
        second_scope(),
        roots.clone(),
        vec![c[8].cert.clone()],
        c[8].key.clone_key(),
    )
    .unwrap();
    let client = trio.client(&roots, &c[8]);
    let (_, TryGrant::Granted(o)) =
        retry(async |id| client.try_acquire(id, &sink, Access::Read, Nz::MIN).await).await
    else {
        panic!("missing sink grant")
    };
    let q = Lookup {
        own: o,
        other: reader_scope(),
        side: Side::Sink,
    };
    let d = dir.path().join("reader");
    fs::create_dir(&d).unwrap();
    let mut child = spawn_reader(
        &d,
        "process_trio::pair::source",
        "TIDEFS_TEST_PAIR_SOURCE",
        &ca,
        &c[7],
        &trio.service,
    );
    let ch = child.0.as_mut().unwrap();
    let report = report_from(&d.join("plan"), ch).await;
    let (id, p) = retry(async |id| client.read_pair(id, q).await).await;
    assert_eq!(describe(&p), report);
    assert_eq!(p.sink(), &(o, c[8].cert.clone()));
    assert_eq!(p.source().1, c[7].cert);
    assert_eq!(p.source().0.scope, reader_scope());
    let foreign = trio.client(&roots, &c[6]);
    assert!(foreign.locate_read_pair_outcome(id, q).await.is_err());
    assert!(client.locate_read_pair_outcome(0, q).await.is_err());
    let mut wrong = q;
    wrong.other.incarnation = inc(2);
    assert!(client.read_pair_outcome(id, wrong).await.unwrap().is_none());
    wrong = q;
    wrong.own.view.root_digest[0] ^= 1;
    assert!(client.read_pair_outcome(id, wrong).await.unwrap().is_none());
    trio.workers[id as usize - 1].kill();
    let (new, p2) = retry(async |id| client.read_pair(id, q).await).await;
    let (found, rediscovered) = client.locate_read_pair(id, q).await.unwrap();
    assert_ne!(found, id);
    assert_eq!(describe(&rediscovered), report);
    assert_ne!(new, id);
    assert_eq!(describe(&p2), report);
    ch.stdin.as_mut().unwrap().write_all(&[1]).unwrap();
    assert_eq!(
        report_from(&d.join("closing"), ch).await,
        p.source().0.serial.to_string()
    );
    let (answer, pair) = client.locate_read_pair_outcome(new, q).await.unwrap();
    assert_eq!(answer, new);
    assert!(pair.is_none());
    assert!(matches!(
        client.poll_recall(new, &sink, o.serial).await.unwrap(),
        tidefs_pool_log::write_rpc::RecallPoll::NoRecall
    ));
    ch.stdin.as_mut().unwrap().write_all(&[2]).unwrap();
    let idx = report_from(&d.join("released"), ch)
        .await
        .parse::<Nz>()
        .unwrap();
    assert!(idx > p.source().0.view.applied_index);
    assert!(ch.wait().unwrap().success());
    let (answer, pair) = client.locate_read_pair_outcome(new, q).await.unwrap();
    assert_eq!(answer, new);
    assert!(pair.is_none());
    // The sink grant is still open. Keep one verified empty-volume map, but
    // do not let an isolated voter certify that same map for a cold cache.
    use tidefs_delegation_rpc::{CacheReadError, InlineLookup, VolumeCache};
    let warm = VolumeCache::default();
    assert_eq!(
        client
            .prepare_reader_map(id, &warm, &sink, o.serial)
            .await
            .unwrap(),
        new
    );
    // Same request and same negative local table, but no surviving majority.
    let last_follower = 6 - id - new;
    trio.workers[last_follower as usize - 1].kill();
    assert!(
        client.read_pair_outcome(new, q).await.is_err(),
        "isolated voter certified absence"
    );
    assert!(
        client.locate_read_pair_outcome(new, q).await.is_err(),
        "transport failure became a negative decision"
    );
    let cold = VolumeCache::default();
    assert!(client
        .prepare_reader_map(new, &cold, &sink, o.serial)
        .await
        .is_err());
    let InlineLookup::Miss(fill) = cold.inline(&sink, o.serial, 0, 1).unwrap() else {
        panic!("unknown map treated as a hole")
    };
    assert!(matches!(
        fill.missing_frames(),
        Err(CacheReadError::WrongView)
    ));
    drop(fill);
    // Reusing the already verified map needs the local read grant, but not
    // a network round. Even a reaped slot is a valid hint on that path.
    assert_eq!(
        client
            .prepare_reader_map(id, &warm, &sink, o.serial)
            .await
            .unwrap(),
        id
    );
    let InlineLookup::Hit(hole) = warm.inline(&sink, o.serial, 0, 1).unwrap() else {
        panic!("lost verified empty map")
    };
    let mut dst = [0x55];
    hole.publish(&mut dst).unwrap();
    assert_eq!(dst, [0]);
}
