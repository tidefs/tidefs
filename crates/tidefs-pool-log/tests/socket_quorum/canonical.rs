// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{
    fs,
    path::{Path, PathBuf},
};
use tidefs_canonical_frame::{encode_into, FRAME_BYTES, MAX_PAYLOAD};
use tidefs_dataset_catalog::DatasetId;
use tidefs_delegation_rpc::{authority::WriteStatus, CacheReadError, GateError, VolumeCache};
use tidefs_pool_log::write_rpc::{Client, Enrollment, MaintenanceOp, MaintenanceReply, RecallPoll, Server, TryGrant, READ_ALPN};
use tidefs_pool_log::BlockLearner;
use tidefs_pool_runtime::CommittedVolumeWrite;

pub(super) use crate::volume::{copy_member, seed};
use crate::volume::owner;

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn canonical_voter_reopens_exact_writes_and_refuses_a_foreign_receipt() {
    canonical_journey(false, None).await;
}

#[cfg(all(
    target_os = "linux",
    feature = "delegated-frame-source",
    feature = "delegated-frame-sink"
))]
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
#[ignore = "requires an active native RC provider on port 1; run inside the private RXE guest"]
async fn canonical_block_crosses_native_rdma() {
    canonical_journey(true, None).await;
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires the private witness-gate preload and scratch directory"]
fn canonical_witness_executor_progress() {
    let workers = std::env::var("TIDEFS_TEST_VOTER_THREADS")
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert!(matches!(workers, 2 | 4));
    assert!(std::env::var_os("TIDEFS_TEST_WITNESS_GATE").is_some());
    let runtime = |threads| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(threads)
            .enable_all()
            .build()
            .unwrap()
    };
    // Keep all three voters independent and let the client drive the gate
    // even if both workers of the selected voter cease polling.
    let voters = std::array::from_fn(|_| runtime(workers));
    runtime(2).block_on(canonical_journey(false, Some(&voters)));
}

async fn canonical_journey(_native: bool, voters: Option<&[tokio::runtime::Runtime; 3]>) {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (d, seed) = seed(dir, [32; 16]);
    let id = DatasetId::from_bytes(d.dataset);
    let members: [PathBuf; 3] = std::array::from_fn(|i| {
        let p = dir.join(format!("member-{i}"));
        copy_member(&seed, &p);
        p
    });
    let (roots, creds, _, writer_reissue) = make_credentials(true);
    let writer_reissue = writer_reissue.unwrap();
    let scope = Scope {
        pool: d.pool,
        dataset: d.dataset,
        holder: [91; 16],
        incarnation: Nz::MIN,
    };
    let h = Holder::start(
        dir,
        scope,
        roots.clone(),
        vec![creds[3].cert.clone()],
        creds[3].key.clone_key(),
    )
    .unwrap();
    let reader_scopes = [[92; 16], [93; 16]].map(|holder| Scope { holder, ..scope });
    let readers = std::array::from_fn::<_, 2, _>(|i| {
        Holder::start(
            dir,
            reader_scopes[i],
            roots.clone(),
            vec![creds[4 + i].cert.clone()],
            creds[4 + i].key.clone_key(),
        )
        .unwrap()
    });
    let open = |create, reject_last| {
        let (d, roots, creds, members) = (&d, &roots, &creds, &members);
        async move {
            let mut listeners = Vec::new();
            let mut holder_service = Vec::new();
            for _ in 0..3 {
                listeners.push(TcpListener::bind("127.0.0.1:0").await.unwrap());
                holder_service.push(TcpListener::bind("127.0.0.1:0").await.unwrap());
            }
            let hi = Nz::new(4).unwrap();
            let peer = |l: &TcpListener, key: usize, incarnation| Peer {
                addr: l.local_addr().unwrap(),
                name: "localhost".try_into().unwrap(),
                incarnation,
                leaf: creds[key].cert.clone(),
            };
            let peers = std::array::from_fn(|i| peer(&listeners[i], i, Nz::MIN));
            let services = std::array::from_fn(|i| peer(&holder_service[i], 6 + i, hi));
            let roster = tidefs_pool_log::BlockRoster::new(
                d.clone(), peers, services.clone(),
                [scope, reader_scopes[0], reader_scopes[1]]
                    .into_iter()
                    .enumerate()
                    .map(|(i, scope)| Enrollment {
                        holder: EnrolledHolder { scope, leaf: creds[3 + i].cert.clone() },
                        maximum: if i == 0 { Access::Write } else { Access::Read },
                    })
                    .collect(),
                Some(creds[9].cert.clone()),
            ).unwrap();
            let mut nodes = BTreeMap::new();
            let mut tasks = Vec::new();
            for (i, (l, s)) in listeners.into_iter().zip(holder_service).enumerate() {
                let slot = i as u64 + 1;
                let net = VoterNet::for_block(
                    &roster,
                    slot,
                    roots.clone(),
                    vec![creds[i].cert.clone()],
                    creds[i].key.clone_key(),
                    None,
                )
                .unwrap();
                let journal = dir.join(format!("voter-{i}"));
                let runtime = voters
                    .map_or_else(tokio::runtime::Handle::current, |v| v[i].handle().clone());
                let (domain, network) = (d.clone(), net.clone());
                let (pool_dir, member) = (dir.to_path_buf(), members[i].clone());
                let node = runtime
                    .spawn(async move {
                        Voter::open_canonical(
                            &journal, domain, slot, network,
                            |read_only| crate::volume::open_member(&pool_dir, &member, read_only),
                            "vol".to_owned(), create, None,
                        )
                        .await
                    })
                    .await
                    .unwrap();
                if reject_last && i == 2 {
                    let err = node.err().expect("foreign receipt did not fence the voter");
                    assert!(err.to_string().contains("history differs"), "{err}");
                    continue;
                }
                let v = node.unwrap();
                let server = Server::for_block(
                    roster.clone(),
                    net.clone(),
                    slot,
                    roots.clone(),
                    vec![creds[6 + i].cert.clone()],
                    creds[6 + i].key.clone_key(),
                )
                .unwrap();
                nodes.insert(slot, v.clone());
                let control = v.clone();
                tasks.push(runtime.spawn(async move { net.serve(l, control).await }));
                tasks.push(runtime.spawn(server.serve(s, v)));
            }
            let services_copy = services.clone();
            let client = Client::new(
                d.clone(),
                services,
                roots.clone(),
                vec![creds[3].cert.clone()],
                creds[3].key.clone_key(),
            )
            .unwrap();
            (nodes, tasks, client, services_copy, roster)
        }
    };
    let (nodes, tasks, client, service_peers, roster) = open(true, false).await;
    let seal = roster.seal();
    // Keep each voter's own bound pre-apply image, not one shared seed
    // binding copied between slots with different journals.
    let pre_apply = [1, 2].map(|i| {
        let target = dir.join(format!("pre-apply-{i}"));
        copy_member(&members[i], &target);
        target
    });
    nodes[&1].bootstrap().await.unwrap();
    let old = leader(&nodes).await;
    let operator_client = |i: usize| Client::new(
        d.clone(), service_peers.clone(), roots.clone(), vec![creds[i].cert.clone()],
        creds[i].key.clone_key(),
    ).unwrap();
    let tip = nodes[&old].metrics().last_log_index;
    assert!(client.volume_maintenance(old, seal, MaintenanceOp::Enter(0)).await.is_err());
    assert!(operator_client(10).volume_maintenance(old, seal, MaintenanceOp::Enter(0)).await.is_err());
    assert!(operator_client(9).volume_maintenance(old, [0; 32], MaintenanceOp::Enter(0)).await.is_err());
    assert_eq!(nodes[&old].metrics().last_log_index, tip);
    let operator = operator_client(9);
    assert!(operator_client(10).operator_volume_reservations(old, seal).await.is_err());
    assert!(operator.operator_volume_reservations(old, [0; 32]).await.is_err());
    assert!(operator_client(4).volume_reservations(old, reader_scopes[0], seal).await.is_err());
    let operator_wire_scope = Scope { holder: [0; 16], ..scope };
    let operator_handle = Holder::start(
        dir, operator_wire_scope, roots.clone(), vec![creds[9].cert.clone()], creds[9].key.clone_key(),
    ).unwrap();
    assert!(operator.try_acquire(old, &operator_handle, Access::Read, Nz::MIN).await.is_err());
    assert!(operator.try_acquire(old, &operator_handle, Access::Write, Nz::MIN).await.is_err());
    assert!(operator.retire_block_holder(old, operator_wire_scope, seal).await.is_err());
    assert!(operator.operator_volume_reservations(old, seal).await.unwrap().grants.blockers.is_empty());
    // Send real RPCs with a valid direct reissue, independently of any CLI
    // flag or attachment marker. A successful status proves it reached the voter.
    let reissued = Client::new(
        d.clone(), service_peers.clone(), roots.clone(), vec![writer_reissue.clone()],
        creds[3].key.clone_key(),
    ).unwrap();
    let reissued_dir = dir.join("reissued");
    fs::create_dir(&reissued_dir).unwrap();
    let reissued_handle = Holder::start(
        &reissued_dir, scope, roots.clone(), vec![writer_reissue], creds[3].key.clone_key(),
    ).unwrap();
    assert_eq!(reissued.volume_reservations(old, scope, seal).await.unwrap().own_pending_writer_ticket, None);
    assert!(reissued.volume_reservations(old, scope, [0; 32]).await.is_err());
    assert!(reissued.cancel_block_writer_ticket(old, scope, [0; 32], Nz::MIN).await.is_err());
    assert!(!reissued.cancel_block_writer_ticket(old, scope, seal, Nz::MIN).await.unwrap());
    assert!(reissued.try_acquire(old, &reissued_handle, Access::Read, Nz::MIN).await.is_err());
    assert!(reissued.try_acquire(old, &reissued_handle, Access::Write, Nz::MIN).await.is_err());
    assert!(reissued.queue_writer(old, &reissued_handle, Nz::MIN).await.is_err());
    assert!(reissued.cancel_writer(old, &reissued_handle, Nz::MIN).await.is_err());
    assert!(reissued.retire_block_holder(old, scope, seal).await.is_err());
    assert_eq!(nodes[&old].metrics().last_log_index, tip);

    let addr = "127.0.0.1:56001".parse().unwrap();
    let leaf = &creds[10].cert;
    let candidate = BlockLearner::verified(addr, "localhost".into(), leaf, &roster, roots.clone().into()).unwrap();
    assert!(client.admit_block_learner(old, seal, &candidate, leaf).await.is_err());
    assert!(operator_client(10).admit_block_learner(old, seal, &candidate, leaf).await.is_err());
    assert!(operator.admit_block_learner(old, [0; 32], &candidate, leaf).await.is_err());
    let unrelated_leaf = &credentials().1[10].cert;
    // Wire callers can supply their own DER. Reject it at the serving voter,
    // not only in the CLI; the invalid proposal must not enter the log.
    for wrong_leaf in [&creds[3].cert, unrelated_leaf, &CertificateDer::from(&[0x30, 0x00][..])] {
        assert!(operator.admit_block_learner(old, seal, &candidate, wrong_leaf).await.is_err());
    }
    assert_eq!(nodes[&old].metrics().last_log_index, tip);

    let MaintenanceReply::Status(_, state, tidefs_pool_log::write_rpc::ReplacementStatus::Original) = operator.volume_maintenance(old, seal, MaintenanceOp::Status).await.unwrap() else {
        panic!("operator did not receive current status")
    };
    assert_eq!(state, Default::default());
    let wrong = Client::new(
        Domain {
            filesystem: false,
            volume_bytes: d.volume_bytes + 4096,
            ..d.clone()
        },
        service_peers,
        roots.clone(),
        vec![creds[3].cert.clone()],
        creds[3].key.clone_key(),
    )
    .unwrap();
    let tip = nodes[&old].metrics().last_log_index;
    assert!(wrong
        .try_acquire(old, &h, Access::Write, Nz::MIN)
        .await
        .is_err());
    assert_eq!(nodes[&old].metrics().last_log_index, tip);

    let TryGrant::Granted(grant) = client
        .try_acquire(old, &h, Access::Write, Nz::MIN)
        .await
        .unwrap()
    else {
        panic!("writer not granted")
    };
    let last = nodes[&old].metrics().last_log_index;
    let observed = operator.operator_volume_reservations(old, seal).await.unwrap();
    assert_eq!(observed, client.volume_reservations(old, scope, seal).await.unwrap());
    let [blocker] = observed.grants.blockers.as_slice() else { panic!("expected one live writer") };
    assert_eq!((blocker.holder, blocker.incarnation, blocker.serial, blocker.mode),
        (scope.holder, scope.incarnation, grant.serial, Access::Write));
    assert_eq!(nodes[&old].metrics().last_log_index, last);
    let mut bytes = [0xcb; 4096];
    bytes[MAX_PAYLOAD..].fill(0x71);
    let at = (8 << 20) + 4096;
    let mut op = d
        .prepare_write(
            &h,
            grant.serial,
            Nz::MIN,
            grant.view.root_digest,
            at,
            &bytes,
        )
        .unwrap();
    let result = op
        .resolve(&client.write(old, op.request()).await.unwrap())
        .unwrap();
    assert_eq!(result.status, WriteStatus::Written);
    let term = nodes[&old].metrics().current_term;
    timeout(Duration::from_secs(8), async {
        while nodes.values().any(|v| {
            v.metrics()
                .last_applied
                .is_none_or(|p| p.index < result.index.get())
        }) {
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    stop(nodes, tasks).await;

    // Slot 1 already applied. Slot 2 has the same committed journal but the
    // Pool at the pre-apply cut. Slot 3 has a plausible index and identical
    // data, but its selected physical entry stamp is from a different write.
    copy_member(&pre_apply[0], &members[1]);
    copy_member(&pre_apply[1], &members[2]);
    let mut wrong = owner(dir, &members[2]);
    assert_eq!(
        wrong
            .apply_replicated_volume_write(
                "vol",
                CommittedVolumeWrite {
                    index: result.index.get(),
                    term,
                    entry: [17; 32],
                    before: d.root,
                },
                at / 4096,
                &bytes
            )
            .unwrap(),
        result.root
    );
    drop(wrong);
    let boundary = dir.join("voter-2/image");
    let before = fs::read(&boundary).unwrap();
    let (mut nodes, tasks, client, service_peers, same_roster) = open(false, true).await;
    assert_eq!(same_roster.seal(), seal);
    assert_eq!(fs::read(boundary).unwrap(), before);
    let new = leader(&nodes).await;
    assert_eq!(
        client.write(new, op.request()).await.unwrap().outcome(),
        result
    );
    let mut dst = [0; 4096];
    client
        .read_writer(new, &h, grant.serial, result.root, at, &mut dst)
        .await
        .unwrap();
    assert_eq!(dst, bytes);
    client
        .read_writer(
            new,
            &h,
            grant.serial,
            result.root,
            d.volume_bytes - 4096,
            &mut dst,
        )
        .await
        .unwrap();
    assert_eq!(dst, [0; 4096]);
    dst.fill(0x56);
    assert!(client
        .read_writer(new, &h, grant.serial, result.root, d.volume_bytes, &mut dst)
        .await
        .is_err());
    assert_eq!(dst, [0x56; 4096]);
    let permit = client
        .prepare_return(new, &h, grant.serial)
        .await
        .unwrap()
        .unwrap();
    client.finish_return(new, &permit).await.unwrap();
    let reader_client = |i: usize, domain: Domain| {
        Client::new(
            domain,
            service_peers.clone(),
            roots.clone(),
            vec![creds[4 + i].cert.clone()],
            creds[4 + i].key.clone_key(),
        )
        .unwrap()
    };
    let a = reader_client(0, d.clone());
    let b = reader_client(1, d.clone());
    let TryGrant::Granted(ra) = a
        .try_acquire(new, &readers[0], Access::Read, Nz::MIN)
        .await
        .unwrap()
    else {
        panic!("first reader not granted")
    };
    let TryGrant::Granted(rb) = b
        .try_acquire(new, &readers[1], Access::Read, Nz::MIN)
        .await
        .unwrap()
    else {
        panic!("second reader not granted")
    };
    assert_ne!(ra.view.applied_index, rb.view.applied_index);
    assert_eq!(ra.view.root_digest, result.root);
    let block = at / 4096;
    #[cfg(target_os = "linux")]
    if voters.is_some() {
        let gate = PathBuf::from(std::env::var_os("TIDEFS_TEST_WITNESS_GATE").unwrap());
        let expire = std::env::var_os("TIDEFS_TEST_WITNESS_EXPIRE").is_some();
        let expect_progress = match std::env::var("TIDEFS_TEST_WITNESS_PROGRESS").as_deref() {
            Ok("progress") => true,
            Ok("starved") => false,
            _ => panic!("expected TIDEFS_TEST_WITNESS_PROGRESS=progress or starved"),
        };
        let recall = || a.poll_recall(new, &readers[0], ra.serial);
        assert!(matches!(recall().await.unwrap(), RecallPoll::NoRecall));
        let term = nodes[&new].metrics().current_term;
        assert!(["held", "held2", "release"].iter().all(|p| !gate.join(p).exists()));
        for arm in ["armed", "armed2"] {
            fs::hard_link(&members[new as usize - 1], gate.join(arm)).unwrap();
        }
        let control = async {
            let held = timeout(Duration::from_secs(2), async {
                while !gate.join("held").exists() || !gate.join("held2").exists() {
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
            let mut poll = std::pin::pin!(recall());
            let early = if held.is_ok() {
                // Release well below the configured election floor; this is
                // a scheduling comparison, not a leader-change experiment.
                timeout(Duration::from_millis(250), &mut poll).await.ok()
            } else {
                None
            };
            if !expire || held.is_err() {
                fs::write(gate.join("release"), []).unwrap();
            }
            if held.is_err() {
                return None;
            }
            let progress = early.is_some();
            let outcome = match early {
                Some(result) => result,
                None => poll.await,
            };
            assert!(matches!(outcome.unwrap(), RecallPoll::NoRecall));
            assert_eq!(
                progress, expect_progress,
                "same-voter recall reply before releasing both reads"
            );
            println!("recall reply before releasing both witness reads: {progress}");
            Some(())
        };
        let second = async {
            timeout(Duration::from_secs(2), async {
                while !gate.join("held").exists() {
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .map_err(std::io::Error::other)?;
            b.canonical_block_witness(new, &readers[1], rb, block).await
        };
        let (one, two, control) = tokio::join!(
            a.canonical_block_witness(new, &readers[0], ra, block),
            second,
            control
        );
        assert!(
            control.is_some(),
            "both reads must reach the gate: {one:?}, {two:?}"
        );
        if expire {
            // Both caller deadlines passed while member I/O was held. Reuse
            // an arm to catch admission that wrongly refunded a live slot.
            let failed = one.is_err() && two.is_err();
            fs::remove_file(gate.join("held")).unwrap();
            fs::hard_link(&members[new as usize - 1], gate.join("armed")).unwrap();
            let mut third =
                std::pin::pin!(a.canonical_block_witness(new, &readers[0], ra, block));
            let early = timeout(Duration::from_millis(250), &mut third).await;
            let entered_early = gate.join("held").exists();
            fs::write(gate.join("release"), []).unwrap();
            assert!(failed, "a held witness replied after its deadline");
            assert!(
                early.is_err() && !entered_early,
                "expired RPC returned a live I/O slot"
            );
            assert_eq!(
                third.await.unwrap(),
                b.canonical_block_witness(new, &readers[1], rb, block).await.unwrap()
            );
            println!("expired witness RPCs kept both credits until release");
        } else {
            assert_eq!(one.unwrap(), two.unwrap());
        }
        assert_eq!(nodes[&new].metrics().current_term, term);
    } else if let Some(gate) = std::env::var_os("TIDEFS_TEST_WITNESS_GATE") {
        // The preloaded gate arms only this voter's exact member inode.
        // Both independently authenticated clients address the same voter.
        let gate = Path::new(&gate);
        assert!(!gate.join("held").exists() && !gate.join("release").exists());
        fs::hard_link(&members[new as usize - 1], gate.join("armed")).unwrap();
        let first = a.canonical_block_witness(new, &readers[0], ra, block);
        let probe = async {
            timeout(Duration::from_secs(2), async {
                while !gate.join("held").exists() {
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the selected voter payload pread did not reach the gate");
            let mut second =
                std::pin::pin!(b.canonical_block_witness(new, &readers[1], rb, block));
            let early = timeout(Duration::from_secs(1), &mut second).await;
            fs::write(gate.join("release"), []).unwrap();
            match early {
                Ok(result) => (true, result.unwrap()),
                Err(_) => (false, second.await.unwrap()),
            }
        };
        let (first, (progress, second)) = tokio::join!(first, probe);
        assert_eq!(first.unwrap(), second);
        let expected = match std::env::var("TIDEFS_TEST_WITNESS_PROGRESS").as_deref() {
            Ok("detached") => true,
            Ok("locked") => false,
            _ => panic!("expected TIDEFS_TEST_WITNESS_PROGRESS=detached or locked"),
        };
        assert_eq!(
            progress, expected,
            "same-voter progress while payload read held"
        );
        println!("same-voter witness completed before release: {progress}");
    }
    let refs = a
        .canonical_block_witness(new, &readers[0], ra, block)
        .await
        .unwrap();
    assert_eq!(
        b.canonical_block_witness(new, &readers[1], rb, block)
            .await
            .unwrap(),
        refs
    );
    let mut frame = [0; FRAME_BYTES];
    for (i, (r, part)) in refs.iter().zip(bytes.chunks(MAX_PAYLOAD)).enumerate() {
        assert_eq!(r.key.ordinal, 2 * block + i as u64);
        assert_eq!(*r, encode_into(r.key, part, &mut frame).unwrap());
    }
    let last = d.volume_bytes / 4096 - 1;
    let hole = a
        .canonical_block_witness(new, &readers[0], ra, last)
        .await
        .unwrap();
    for (i, (r, part)) in hole.iter().zip([0; 4096].chunks(MAX_PAYLOAD)).enumerate() {
        assert_eq!(r.key.ordinal, 2 * last + i as u64);
        assert_eq!(*r, encode_into(r.key, part, &mut frame).unwrap());
    }
    assert!(a
        .canonical_block_witness(new, &readers[0], ra, last + 1)
        .await
        .is_err());
    assert!(a
        .canonical_block_witness(new, &readers[0], rb, block)
        .await
        .is_err());
    let wrong = reader_client(
        0,
        Domain {
            filesystem: false,
            volume_bytes: d.volume_bytes + 4096,
            ..d.clone()
        },
    );
    assert!(wrong
        .canonical_block_witness(new, &readers[0], ra, block)
        .await
        .is_err());

    let peer = &service_peers[new as usize - 1];
    let raw = |q, key| witness_wire(&d, peer, new, &roots, &creds[key], q, block);
    let wire = raw(ra, 4).await;
    assert_eq!(
        wire.len(),
        84 + 96,
        "a witness reply contains two digests, not block bytes"
    );
    assert_eq!(&wire[116..148], &refs[0].digest);
    assert_eq!(&wire[148..180], &refs[1].digest);
    let mut bad = ra;
    bad.view.applied_index = rb.view.applied_index;
    assert!(raw(bad, 4).await.is_empty(), "wrong applied grant index");
    bad.view = ra.view;
    bad.view.root_digest = d.root;
    assert!(raw(bad, 4).await.is_empty(), "old Pool root");
    assert!(raw(ra, 5).await.is_empty(), "other enrolled leaf");
    #[cfg(all(
        target_os = "linux",
        feature = "delegated-frame-source",
        feature = "delegated-frame-sink"
    ))]
    if _native {
        // Both readers have independent keys and grants. The source is on
        // the surviving follower, using its own applied Pool under its owner.
        // Metadata authority is still routed through the elected leader.
        use std::{net::Ipv6Addr, time::Instant};
        use tidefs_pool_log::write_rpc::{CanonicalFrameSource, FrameSourceError, PeerSource, QueueResult};
        use tidefs_delegation_rpc::authority::pairing::Lookup;
        use tidefs_rdma_stage::peer::{DemandEndpoint, Identity, IncomingDemand, Role};
        let gid: Ipv6Addr = std::env::var("TIDEFS_TEST_LOCAL_RC_GID")
            .unwrap()
            .parse()
            .unwrap();
        let gids = [gid.octets(); 2];
        let identity = |i: usize| {
            Identity::new(
                roots.clone(),
                vec![creds[i].cert.clone()],
                creds[i].key.clone_key(),
            )
            .unwrap()
        };
        let replica = nodes.iter().find(|(&id, _)| id != new).unwrap().1.clone();
        timeout(Duration::from_secs(3), async {
            while replica.inspect(|t| t.read_pair(ra, rb)).is_none() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let src_id = identity(4);
        let dst_id = identity(5);
        let listen = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listen.local_addr().unwrap();
        drop(listen);
        let rt = tokio::runtime::Handle::current();
        tokio::task::block_in_place(|| {
            let bg = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let cache = VolumeCache::default();
            let mut sink = b
                .canonical_frame_sink(
                    new,
                    &readers[1],
                    rb,
                    &cache,
                    PeerSource {
                        scope: ra.scope,
                        addr,
                        name: "localhost",
                        gids,
                        local_identity: &dst_id,
                    },
                )
                .unwrap();
            assert_eq!(
                std::net::TcpStream::connect(addr).unwrap_err().kind(),
                std::io::ErrorKind::ConnectionRefused
            );
            // No listener, no receive and no partial block. Both refusals
            // leave this sink usable for the exact cold read below.
            for _ in 0..2 {
                assert!(sink.prepare_block(&bg, block).unwrap().is_none());
            }
            sink.drain().unwrap();
            let listen = std::net::TcpListener::bind(addr).unwrap();
            listen.set_nonblocking(true).unwrap();
            let accept = || {
                let end = Instant::now() + Duration::from_secs(8);
                loop {
                    match listen.accept() {
                        Ok((socket, _)) => break socket,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < end =>
                            std::thread::sleep(Duration::from_millis(1)),
                        Err(e) => panic!("expected authenticated demand: {e}"),
                    }
                }
            };
            let (_, pair) = bg.block_on(b.locate_read_pair(new, Lookup {
                own: rb, other: ra.scope, side: Role::Sink,
            })).unwrap();
            for write_invalid_frame in [false, true] {
                std::thread::scope(|t| {
                    let source = t.spawn(|| {
                        let demand = IncomingDemand::accept(&src_id, accept(), &creds[5].cert).unwrap();
                        assert_eq!(demand.ordinal(), refs[0].key.ordinal);
                        let ep = DemandEndpoint {
                            holder: &readers[0], pair: &pair, identity: &src_id, gids,
                        };
                        let mut called = false;
                        let result = demand.prepare_witnessed_send(&ep, refs[0], |frame| {
                            called = true;
                            if write_invalid_frame {
                                encode_into(refs[0].key, &[0; MAX_PAYLOAD], frame).unwrap();
                            }
                            Ok(())
                        });
                        assert!(called);
                        assert!(matches!(result, Err(e) if e.kind() == std::io::ErrorKind::InvalidData));
                    });
                    let mut out = [0x55; MAX_PAYLOAD];
                    let (_, drain) = DemandEndpoint {
                        holder: &readers[1], pair: &pair, identity: &dst_id, gids,
                    }.try_receive_witnessed(
                        || std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(3)),
                        "localhost".try_into().unwrap(), refs[0], &mut out,
                    ).expect_err("loader did not prove the expected payload").into_parts();
                    assert!(drain.is_none(), "invalid source bytes allowed a receive post");
                    assert_eq!(out, [0x55; MAX_PAYLOAD]);
                    source.join().unwrap();
                });
                let mut missing = vec![];
                let prepared = cache.prepare_witnessed_block::<CacheReadError>(
                    &readers[1], rb, refs, |reference, _| {
                        missing.push(reference);
                        Err(CacheReadError::NotCached)
                    },
                );
                assert!(matches!(prepared, Err(CacheReadError::NotCached)));
                assert_eq!(missing, [refs[0]]);
            }
            println!("canonical RXE: successful loaders with missing or wrong bytes posted neither SEND nor receive");
            let transfer = |sink: &mut tidefs_pool_log::write_rpc::FrameSink<'_>, block, refs: &[tidefs_canonical_frame::FrameRef; 2], interrupt_tail, expected| {
                std::thread::scope(|t| {
                    let worker = t.spawn(|| {
                        let src = CanonicalFrameSource {
                            client: &a, holder: &readers[0], offer: ra, sink: rb.scope,
                            voter: &replica, identity: &src_id, gids,
                        };
                        for (n, want) in refs.iter().enumerate() {
                            let demand = IncomingDemand::accept(&src_id, accept(), &creds[5].cert).unwrap();
                            assert_eq!(demand.ordinal(), want.key.ordinal);
                            if n == 1 && interrupt_tail {
                                drop(demand);
                                return;
                            }
                            let mut sent = src.start_send(&rt, new, demand).unwrap();
                            assert_eq!(sent.ordinal, want.key.ordinal);
                            if n == 0 && interrupt_tail {
                                assert_eq!(sent.flight.wait_send_until(Instant::now()).unwrap_err().kind(),
                                    std::io::ErrorKind::TimedOut);
                            }
                            sent.flight.wait_send_until(Instant::now() + Duration::from_secs(3)).unwrap();
                            println!("canonical block {block} fragment {n}: SEND completion at ordinal {}", sent.ordinal);
                        }
                    });
                    let mut out = [0xaa; 4096];
                    let result = sink.prepare_block(&bg, block).and_then(|p| {
                        p.expect("control lookup reached a voter").publish(&mut out)
                            .map_err(|e| std::io::Error::other(format!("publish: {e:?}")))
                    });
                    if interrupt_tail {
                        assert!(result.is_err());
                        assert_eq!(out, [0xaa; 4096]);
                    } else {
                        result.unwrap();
                        assert_eq!(out, expected);
                    }
                    worker.join().unwrap();
                });
                sink.drain().unwrap();
            };
            transfer(&mut sink, block, &refs, true, bytes);
            transfer(&mut sink, block, &refs, false, bytes);

            // Both native endpoints share this process's limit. The cold hole
            // still needs authenticated zero fragments; the warm block needs none.
            let mut held: Vec<_> = (0..8)
                .map(|_| tidefs_rdma_stage::Lane::local_pair().unwrap())
                .collect();
            assert!(matches!(tidefs_rdma_stage::Lane::local_pair(),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
            let mut out = [0xaa; 4096];
            assert!(sink.prepare_block(&bg, last).unwrap().is_none());
            sink.prepare_block(&bg, block)
                .unwrap()
                .expect("retained frame must survive slot pressure")
                .publish(&mut out)
                .unwrap();
            assert_eq!(out, bytes);
            assert_eq!(listen.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
            // Release one pair: the sink and source each need one slot.
            drop(held.pop().unwrap());
            transfer(&mut sink, last, &hole, false, [0; 4096]);
            drop(held);
            println!("canonical RXE: exhausted slots refused cold without dialing, warm bytes intact, same sink restored with exact zero fragments");
            println!("canonical block {block}: cold and warm exact 4096 bytes");

            // Use the exact pair while it is valid, then keep it only in the
            // sink. Queue the successor after the source authenticates demand.
            let (_, early) = bg.block_on(b.locate_read_pair(new, Lookup {
                own: rb, other: ra.scope, side: Role::Sink,
            })).unwrap();
            let staged = sink.prepare_block(&bg, block).unwrap().unwrap();
            let source_pin = readers[0].begin(ra.serial, Access::Read).unwrap();
            let seq = Nz::new(2).unwrap();
            let ticket = std::thread::scope(|t| {
                let worker = t.spawn(|| {
                    let demand = IncomingDemand::accept(&src_id, accept(), &creds[5].cert).unwrap();
                    assert_eq!(demand.ordinal(), refs[0].key.ordinal);
                    let QueueResult::Waiting(ticket) = rt.block_on(client.queue_writer(new, &h, seq)).unwrap() else {
                        panic!("writer bypassed both readers")
                    };
                    // Neither holder has consumed a recall. Local admission
                    // alone must not replace the source's fresh quorum check.
                    readers[0].begin(ra.serial, Access::Read).unwrap().complete().unwrap();
                    readers[1].begin(rb.serial, Access::Read).unwrap().complete().unwrap();
                    let src = CanonicalFrameSource {
                        client: &a, holder: &readers[0], offer: ra, sink: rb.scope,
                        voter: &replica, identity: &src_id, gids,
                    };
                    assert!(matches!(src.start_send(&rt, new, demand),
                        Err(FrameSourceError::NoPair { voter }) if voter == new));
                    ticket
                });
                let mut out = [0x55; MAX_PAYLOAD];
                let (_, drain) = DemandEndpoint {
                    holder: &readers[1], pair: &early, identity: &dst_id, gids,
                }.try_receive_witnessed(
                    || std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(3)),
                    "localhost".try_into().unwrap(), refs[0], &mut out,
                ).expect_err("recalled request must not submit a receive").into_parts();
                assert!(drain.is_none(), "source refused only after the receive post");
                assert_eq!(out, [0x55; MAX_PAYLOAD]);
                worker.join().unwrap()
            });
            bg.block_on(async {
                assert!(matches!(b.poll_recall(new, &readers[1], rb.serial).await.unwrap(), RecallPoll::Draining));
                let mut out = [0x55; 4096];
                assert!(matches!(staged.publish(&mut out), Err(CacheReadError::Gate(_))));
                assert_eq!(out, [0x55; 4096]);
                let RecallPoll::Ready(permit) = b.poll_recall(new, &readers[1], rb.serial).await.unwrap() else {
                    panic!("sink has no pending receive")
                };
                let sink_return = b.finish_return(new, &permit).await.unwrap();
                assert!(matches!(a.poll_recall(new, &readers[0], ra.serial).await.unwrap(), RecallPoll::Draining));
                assert_eq!(client.queue_writer(new, &h, seq).await.unwrap(), QueueResult::Waiting(ticket));
                source_pin.complete().unwrap();
                let RecallPoll::Ready(permit) = a.poll_recall(new, &readers[0], ra.serial).await.unwrap() else {
                    panic!("source did not drain")
                };
                assert_eq!(client.queue_writer(new, &h, seq).await.unwrap(), QueueResult::Waiting(ticket));
                let source_return = a.finish_return(new, &permit).await.unwrap();
                let QueueResult::Granted(next) = client.queue_writer(new, &h, seq).await.unwrap() else {
                    panic!("writer not granted after both returns")
                };
                assert!(ticket < sink_return && sink_return < source_return);
                assert!(source_return < next.view.applied_index);
                assert_eq!(next.view.root_digest, rb.view.root_digest);
                let permit = client.prepare_return(new, &h, next.serial).await.unwrap().unwrap();
                client.finish_return(new, &permit).await.unwrap();
                println!("canonical RXE: authenticated stale pair refused before receive; unchanged cached read; writer followed both returns");
            });
        });
        stop(nodes, tasks).await;
        return;
    }
    // Stage both authenticated fragments. The sibling's clean close must
    // close this local publication gate even while quorum has no recall.
    let cache = VolumeCache::default();
    let sibling = a.attach_reader_queue(&readers[0], ra).unwrap();
    let fill = |reference, dst: &mut [u8]| {
        let offset = if reference == refs[0] { 0 } else { MAX_PAYLOAD };
        dst.copy_from_slice(&bytes[offset..offset + dst.len()]);
        Ok::<(), CacheReadError>(())
    };
    let staged = cache
        .prepare_witnessed_block(&readers[0], ra, refs, fill)
        .unwrap();
    sibling.finish_quiesced(|| Ok(())).unwrap();
    assert!(matches!(
        a.poll_recall(new, &readers[0], ra.serial).await.unwrap(),
        RecallPoll::NoRecall
    ));
    let mut dst = [0x55; 4096];
    assert!(matches!(
        staged.publish(&mut dst),
        Err(CacheReadError::Gate(GateError::Retired))
    ));
    assert_eq!(dst, [0x55; 4096]);
    let mut missing = Vec::new();
    cache
        .prepare_witnessed_block(&readers[1], rb, refs, |reference, dst| {
            missing.push(reference);
            fill(reference, dst)
        })
        .unwrap()
        .publish(&mut dst)
        .unwrap();
    assert_eq!(missing, refs, "the refused read must not warm either fragment");
    assert_eq!(dst, bytes);
    let permit = a
        .prepare_return(new, &readers[0], ra.serial)
        .await
        .unwrap()
        .unwrap();
    assert!(
        raw(ra, 4).await.is_empty(),
        "recalling row must not serve a witness"
    );
    assert!(a
        .canonical_block_witness(new, &readers[0], ra, block)
        .await
        .is_err());
    a.finish_return(new, &permit).await.unwrap();
    assert!(
        raw(ra, 4).await.is_empty(),
        "returned row must not serve a witness"
    );
    assert_eq!(
        b.canonical_block_witness(new, &readers[1], rb, block)
            .await
            .unwrap(),
        refs
    );
    // Two members after replay are still a majority of the fixed three.
    // Stop the only other live voter without stopping the holder listener.
    let follower = *nodes.keys().find(|&&id| id != new).unwrap();
    nodes.remove(&follower).unwrap().stop().await.unwrap();
    assert!(timeout(
        Duration::from_secs(4),
        b.canonical_block_witness(new, &readers[1], rb, block),
    )
    .await
    .expect("a minority read must end within the holder RPC budget")
    .is_err());
    stop(nodes, tasks).await;
    for member in &members[..2] {
        let pool = owner(dir, member);
        assert_eq!(pool.replicated_volume_history().unwrap().len(), 1);
        assert_eq!(pool.dataset_root(id).unwrap().digest, result.root);
    }
}

// Bypass the honest client's local gate so the test exercises the voter
// authority check over the actual mutually authenticated TLS interface.
async fn witness_wire(
    d: &Domain,
    peer: &Peer,
    slot: u64,
    roots: &RootCertStore,
    key: &Cred,
    offer: tidefs_delegation_rpc::GrantOffer,
    block: u64,
) -> Vec<u8> {
    use tidefs_delegation_rpc::envelope::header;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };
    use tokio_rustls::{rustls::ClientConfig, TlsConnector};
    timeout(Duration::from_secs(3), async {
        let mut cfg = ClientConfig::builder()
            .with_root_certificates(roots.clone())
            .with_client_auth_cert(vec![key.cert.clone()], key.key.clone_key())
            .unwrap();
        cfg.alpn_protocols = vec![READ_ALPN.to_vec()];
        let mut s = TlsConnector::from(std::sync::Arc::new(cfg))
            .connect(
                peer.name.clone(),
                TcpStream::connect(peer.addr).await.unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(s.get_ref().1.peer_certificates().unwrap()[0], peer.leaf);
        let h = header(
            d.pool,
            offer.scope.holder,
            offer.scope.incarnation,
            Nz::MIN,
            0x0313,
            120,
        );
        let mut request = d.dataset.to_vec();
        for value in [
            slot,
            peer.incarnation.get(),
            offer.serial.get(),
            offer.view.applied_index.get(),
        ] {
            request.extend(value.to_le_bytes());
        }
        request.extend(offer.view.root_digest);
        request.extend(block.to_le_bytes());
        let mut domain = blake3::Hasher::new_derive_key("TideFS authenticated voter volume domain");
        domain.update(&d.root);
        domain.update(&d.volume_bytes.to_le_bytes());
        request.extend(domain.finalize().as_bytes());
        s.write_all(&h).await.unwrap();
        s.write_all(&request).await.unwrap();
        s.shutdown().await.unwrap();
        let mut response = Vec::new();
        if let Err(e) = s.read_to_end(&mut response).await {
            assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof, "{e}");
        }
        response
    })
    .await
    .unwrap()
}

async fn stop(
    nodes: BTreeMap<u64, Voter>,
    tasks: Vec<tokio::task::JoinHandle<std::io::Result<()>>>,
) {
    for task in tasks {
        task.abort();
        let _ = task.await;
    }
    for v in nodes.into_values() {
        v.stop().await.unwrap();
    }
}
