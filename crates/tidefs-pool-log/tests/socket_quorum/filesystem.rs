// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_delegation_rpc::authority::WriteStatus;
use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, MemberReader};
use tidefs_pool_log::{
    write_rpc::{Client, Enrollment, FilesystemObservation as Observe, Server, TryGrant},
    FilesystemEnrollment,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn authenticated_filesystem_rename_needs_committed_write_grant_and_majority() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (roots, c, _) = credentials();
    let dataset = DatasetId([4; 16]);
    let pool_id = [7; 16];
    let identities: [_; 3] = std::array::from_fn(|i| MemberIdentity {
        pool: pool_id,
        member: [i as u8 + 1; 16],
    });
    let paths = identities.map(|id| tmp.path().join(format!("member-{}", id.member[0])));
    let journals: [_; 3] = std::array::from_fn(|i| tmp.path().join(format!("journal-{i}")));
    let mut seeds = [None; 3];
    let oracle_path = tmp.path().join("oracle");
    let make = |path: &std::path::Path, member| {
        let mut pool = LocalPool::create_new(
            path,
            member,
            2 * tidefs_local_member::LABEL_AREA_BYTES
                + 96 * tidefs_canonical_frame::FRAME_BYTES as u64,
        )
        .unwrap();
        pool.create_filesystem(dataset).unwrap();
        pool.create_file(dataset, b"a", b"verified inode content")
            .unwrap();
        pool
    };
    let seed = |path: &std::path::Path, member| {
        MemberReader::open(path, member)
            .unwrap()
            .recover_pool(0)
            .unwrap()
            .verified_filesystem_seed(dataset)
            .unwrap()
    };
    for (i, &id) in identities.iter().enumerate() {
        drop(make(&paths[i], id));
        let root = seed(&paths[i], id);
        FilesystemEnrollment::create(&paths[i], id, &journals[i], dataset, root, i as u64 + 1)
            .unwrap();
        seeds[i] = Some(root);
    }
    let root = seeds[0].unwrap();
    assert!(seeds.iter().all(|s| *s == Some(root)));
    let mut oracle = make(&oracle_path, identities[0]);
    oracle.rename_file(dataset, b"a", b"b").unwrap();
    drop(oracle);
    let next = seed(&oracle_path, identities[0]);
    let domain = Domain {
        pool: pool_id,
        dataset: dataset.0,
        root,
        filesystem: true,
        volume_bytes: 0,
        peer_cache_slots: None,
        peer_disk_slots: None,
        disk_surrender: false,
    };
    let scope = |k| Scope {
        pool: pool_id,
        dataset: dataset.0,
        holder: [k; 16],
        incarnation: Nz::MIN,
    };
    let start_holder = |k: usize| {
        let dir = tmp.path().join(format!("holder-{k}"));
        std::fs::create_dir(&dir).unwrap();
        Holder::start(
            &dir,
            scope(k as u8),
            roots.clone(),
            vec![c[k].cert.clone()],
            c[k].key.clone_key(),
        )
        .unwrap()
    };
    let first = start_holder(6);
    let replacement = start_holder(7);
    let stranger = start_holder(8);
    let start = |bootstrap: bool| {
        let (paths, journals, domain, roots, c) = (&paths, &journals, &domain, &roots, &c);
        async move {
            let mut ls = vec![];
            let mut hs = vec![];
            for _ in 0..3 {
                ls.push(TcpListener::bind("127.0.0.1:0").await.unwrap());
                hs.push(TcpListener::bind("127.0.0.1:0").await.unwrap());
            }
            let pin = |i: usize, k: usize, l: &TcpListener| Peer {
                addr: l.local_addr().unwrap(),
                name: "localhost".try_into().unwrap(),
                incarnation: Nz::new(i as u64 + 1).unwrap(),
                leaf: c[k].cert.clone(),
            };
            let peers: [_; 3] = std::array::from_fn(|i| pin(i, i, &ls[i]));
            let holders: [_; 3] = std::array::from_fn(|i| pin(i, 3 + i, &hs[i]));
            let mut nodes = BTreeMap::new();
            let mut tasks = BTreeMap::new();
            for (i, (l, h)) in ls.into_iter().zip(hs).enumerate() {
                let slot = i as u64 + 1;
                let net = VoterNet::new(
                    domain.clone(),
                    slot,
                    peers.clone(),
                    roots.clone(),
                    vec![c[i].cert.clone()],
                    c[i].key.clone_key(),
                )
                .unwrap();
                let v = Voter::open_filesystem(
                    &journals[i],
                    domain.clone(),
                    slot,
                    net.clone(),
                    &paths[i],
                    identities[i].member,
                    bootstrap && slot == 1,
                )
                .await
                .unwrap();
                let server = Server::new(
                    domain.clone(),
                    slot,
                    holders[i].incarnation,
                    roots.clone(),
                    vec![c[i + 3].cert.clone()],
                    c[i + 3].key.clone_key(),
                )
                .unwrap()
                .with_enrollment(
                    [6, 7]
                        .into_iter()
                        .map(|k| Enrollment {
                            holder: EnrolledHolder {
                                scope: scope(k),
                                leaf: c[k as usize].cert.clone(),
                            },
                            maximum: Access::Write,
                        })
                        .collect(),
                )
                .unwrap();
                nodes.insert(slot, v.clone());
                let service = v.clone();
                tasks.insert(
                    slot,
                    (
                        tokio::spawn(async move { net.serve(l, v).await }),
                        tokio::spawn(async move { server.serve(h, service).await }),
                    ),
                );
            }
            if bootstrap {
                nodes[&1].bootstrap().await.unwrap();
            }
            (nodes, tasks, holders)
        }
    };
    let client = |k: usize, peers: &[Peer; 3]| {
        Client::new(
            domain.clone(),
            peers.clone(),
            roots.clone(),
            vec![c[k].cert.clone()],
            c[k].key.clone_key(),
        )
        .unwrap()
    };
    let (mut nodes, mut tasks, peers) = start(true).await;
    let l = leader(&nodes).await;
    let c6 = client(6, &peers);
    let TryGrant::Granted(grant) = c6
        .try_acquire(l, &first, Access::Write, Nz::MIN)
        .await
        .unwrap()
    else {
        panic!("writer not granted")
    };
    first.offer(grant).unwrap();
    let observed = c6
        .observe_filesystem(l, &first, grant.serial, root, Observe::Lookup(b"a"), |r| r)
        .await
        .unwrap()
        .unwrap()
        .0;
    assert_eq!(observed.size, 22);
    let pin = first.begin(grant.serial, Access::Write).unwrap();
    assert!(client(8, &peers)
        .rename_filesystem(l, &stranger, grant.serial, Nz::MIN, root, b"a", b"b")
        .await
        .is_err());
    assert!(client(7, &peers)
        .rename_filesystem(l, &replacement, grant.serial, Nz::MIN, root, b"a", b"b")
        .await
        .is_err());
    let done = c6
        .rename_filesystem(l, &first, grant.serial, Nz::MIN, root, b"a", b"b")
        .await
        .unwrap();
    assert_eq!(
        (done.status, done.root, done.count),
        (WriteStatus::Written, next, 1)
    );
    let same = c6
        .rename_filesystem(l, &first, grant.serial, Nz::MIN, root, b"a", b"b")
        .await
        .unwrap();
    assert_eq!(same, done);
    assert!(c6
        .rename_filesystem(l, &first, grant.serial, Nz::MIN, root, b"a", b"other")
        .await
        .is_err());
    pin.complete().unwrap();
    assert!(c6
        .observe_filesystem(
            l,
            &first,
            grant.serial,
            root,
            Observe::Lookup(b"a"),
            |_| panic!("stale root published")
        )
        .await
        .is_err());
    assert!(client(7, &peers)
        .observe_filesystem(
            l,
            &replacement,
            grant.serial,
            next,
            Observe::Lookup(b"b"),
            |_| panic!("foreign use published")
        )
        .await
        .is_err());
    assert!(c6
        .observe_filesystem(l, &first, grant.serial, next, Observe::Lookup(b"a"), |r| r)
        .await
        .unwrap()
        .is_none());
    let (at_new_name, data) = c6
        .observe_filesystem(l, &first, grant.serial, next, Observe::Lookup(b"b"), |r| r)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(at_new_name, observed);
    assert!(data.is_empty());
    let (inode, bytes) = c6
        .observe_filesystem(
            l,
            &first,
            grant.serial,
            next,
            Observe::Inode {
                inode: observed.inode,
                offset: 9,
                size: 1024,
            },
            |r| r,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inode, observed);
    assert_eq!(bytes, b"inode content");
    assert_eq!(
        c6.observe_filesystem(
            l,
            &first,
            grant.serial,
            next,
            Observe::Inode {
                inode: observed.inode,
                offset: u64::MAX,
                size: 16
            },
            |r| r
        )
        .await
        .unwrap()
        .unwrap()
        .1,
        b""
    );

    timeout(Duration::from_secs(8), async {
        while nodes.values().any(|v| {
            v.metrics()
                .last_applied
                .is_none_or(|p| p.index < done.index.get())
        }) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    for other in (1..=3).filter(|slot| *slot != l) {
        let (p, h) = tasks.remove(&other).unwrap();
        p.abort();
        h.abort();
        let _ = p.await;
        let _ = h.await;
        nodes.remove(&other).unwrap().stop().await.unwrap();
    }
    assert!(
        c6.rename_filesystem(l, &first, grant.serial, Nz::MIN, root, b"a", b"b")
            .await
            .is_err(),
        "minority returned historical success"
    );
    assert!(c6
        .observe_filesystem(
            l,
            &first,
            grant.serial,
            next,
            Observe::Lookup(b"b"),
            |_| panic!("minority published filesystem data")
        )
        .await
        .is_err());
    let (p, h) = tasks.remove(&l).unwrap();
    p.abort();
    h.abort();
    let _ = p.await;
    let _ = h.await;
    nodes.remove(&l).unwrap().stop().await.unwrap();
    let bytes = paths.each_ref().map(|path| std::fs::read(path).unwrap());
    for (i, &id) in identities.iter().enumerate() {
        FilesystemEnrollment::verify(&paths[i], id, &journals[i], dataset, root, i as u64 + 1)
            .unwrap();
    }
    let (nodes, tasks, peers) = start(false).await;
    let leader = leader(&nodes).await;
    let fresh = client(6, &peers);
    assert_eq!(
        fresh
            .observe_filesystem(
                leader,
                &first,
                grant.serial,
                next,
                Observe::Inode {
                    inode: observed.inode,
                    offset: 0,
                    size: 1024
                },
                |r| r
            )
            .await
            .unwrap()
            .unwrap()
            .1,
        b"verified inode content"
    );

    assert_eq!(
        client(6, &peers)
            .rename_filesystem(leader, &first, grant.serial, Nz::MIN, root, b"a", b"b")
            .await
            .unwrap(),
        done
    );
    assert_eq!(
        client(7, &peers)
            .try_acquire(leader, &replacement, Access::Write, Nz::MIN)
            .await
            .unwrap(),
        TryGrant::Busy
    );
    assert_eq!(
        paths.each_ref().map(|path| std::fs::read(path).unwrap()),
        bytes
    );
    for (_, (p, h)) in tasks {
        p.abort();
        h.abort();
        let _ = p.await;
        let _ = h.await;
    }
    for (_, v) in nodes {
        v.stop().await.unwrap();
    }
}
