// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{
    fs,
    path::{Path, PathBuf},
};
use tidefs_dataset_catalog::{DatasetFlags, DatasetId, SyncGuarantee};
use tidefs_delegation_rpc::authority::WriteStatus;
use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
use tidefs_pool_log::write_rpc::{Client, Enrollment, Server, TryGrant};
use tidefs_pool_runtime::{CommittedVolumeWrite, PoolRuntime};

fn owner(dir: &Path, file: &Path) -> PoolRuntime {
    PoolRuntime::open_block_devices(
        dir,
        &[file.to_owned()],
        "tank",
        PoolRedundancyPolicy::default(),
        &StoreOptions::default(),
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn canonical_voter_reopens_exact_writes_and_refuses_a_foreign_receipt() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let id = DatasetId::from_bytes([32; 16]);
    let seed = dir.join("seed");
    fs::File::create(&seed).unwrap().set_len(96 << 20).unwrap();
    let mut pool = owner(dir, &seed);
    pool.create_volume(
        "vol",
        id,
        64 << 20,
        vec![],
        DatasetFlags::NONE,
        SyncGuarantee::Local,
    )
    .unwrap();
    let d = Domain {
        pool: pool.pool().pool_guid(),
        dataset: *id.as_bytes(),
        root: pool.dataset_root(id).unwrap().digest,
        volume_bytes: 64 << 20,
    };
    pool.bind_replicated_volume("vol", d.dataset, d.root)
        .unwrap();
    drop(pool);
    let members: [PathBuf; 3] = std::array::from_fn(|i| {
        let p = dir.join(format!("member-{i}"));
        fs::copy(&seed, &p).unwrap();
        p
    });
    let (roots, creds, _) = credentials();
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
    let open = |create, reject_last| {
        let (d, roots, creds, members) = (&d, &roots, &creds, &members);
        async move {
            let mut listeners = Vec::new();
            let mut holder_service = Vec::new();
            for _ in 0..3 {
                listeners.push(TcpListener::bind("127.0.0.1:0").await.unwrap());
                holder_service.push(TcpListener::bind("127.0.0.1:0").await.unwrap());
            }
            let (pi, hi) = if create {
                (Nz::MIN, Nz::new(4).unwrap())
            } else {
                (Nz::new(2).unwrap(), Nz::new(5).unwrap())
            };
            let peer = |l: &TcpListener, key: usize, incarnation| Peer {
                addr: l.local_addr().unwrap(),
                name: "localhost".try_into().unwrap(),
                incarnation,
                leaf: creds[key].cert.clone(),
            };
            let peers = std::array::from_fn(|i| peer(&listeners[i], i, pi));
            let services = std::array::from_fn(|i| peer(&holder_service[i], 6 + i, hi));
            let mut nodes = BTreeMap::new();
            let mut tasks = Vec::new();
            for (i, (l, s)) in listeners.into_iter().zip(holder_service).enumerate() {
                let slot = i as u64 + 1;
                let net = VoterNet::new(
                    d.clone(),
                    slot,
                    peers.clone(),
                    roots.clone(),
                    vec![creds[i].cert.clone()],
                    creds[i].key.clone_key(),
                )
                .unwrap();
                let journal = dir.join(format!("voter-{i}"));
                let node = Voter::open_canonical(
                    &journal,
                    d.clone(),
                    slot,
                    net.clone(),
                    owner(dir, &members[i]),
                    "vol".to_owned(),
                    create,
                )
                .await;
                if reject_last && i == 2 {
                    let err = node.err().expect("foreign receipt did not fence the voter");
                    assert!(err.to_string().contains("history differs"), "{err}");
                    continue;
                }
                let v = node.unwrap();
                let server = Server::new(
                    d.clone(),
                    slot,
                    hi,
                    roots.clone(),
                    vec![creds[6 + i].cert.clone()],
                    creds[6 + i].key.clone_key(),
                )
                .unwrap()
                .with_enrollment(vec![Enrollment {
                    holder: EnrolledHolder {
                        scope,
                        leaf: creds[3].cert.clone(),
                    },
                    maximum: Access::Write,
                }])
                .unwrap();
                nodes.insert(slot, v.clone());
                let control = v.clone();
                tasks.push(tokio::spawn(async move { net.serve(l, control).await }));
                tasks.push(tokio::spawn(server.serve(s, v)));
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
            (nodes, tasks, client, services_copy)
        }
    };
    let (nodes, tasks, client, service_peers) = open(true, false).await;
    nodes[&1].bootstrap().await.unwrap();
    let old = leader(&nodes).await;
    let wrong = Client::new(
        Domain {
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
    let bytes = [0xcb; 4096];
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
    fs::copy(&seed, &members[1]).unwrap();
    fs::copy(&seed, &members[2]).unwrap();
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
    let (nodes, tasks, client, _) = open(false, true).await;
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
    stop(nodes, tasks).await;
    for member in &members[..2] {
        let pool = owner(dir, member);
        assert_eq!(pool.replicated_volume_history().unwrap().len(), 1);
        assert_eq!(pool.dataset_root(id).unwrap().digest, result.root);
    }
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
