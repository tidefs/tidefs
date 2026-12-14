// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use openraft::{storage::RaftLogStorageExt, CommittedLeaderId, EntryPayload, Membership};
use std::fs;
use tidefs_delegation_rpc::{
    authority::{EnrolledHolder, WriteStatus},
    Access, Scope,
};
use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, MemberReader};

#[tokio::test]
async fn committed_filesystem_rename_replays_once_and_ignores_durable_suffix() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let dir = t.path().join("journal");
    let id = MemberIdentity {
        pool: [1; 16],
        member: [2; 16],
    };
    let dataset = DatasetId([4; 16]);
    let mut pool = LocalPool::create_new(
        &path,
        id,
        2 * tidefs_local_member::LABEL_AREA_BYTES + 96 * tidefs_canonical_frame::FRAME_BYTES as u64,
    )
    .unwrap();
    pool.create_filesystem(dataset).unwrap();
    pool.create_file(dataset, b"a", b"verified inode content")
        .unwrap();
    drop(pool);
    let seed = |path| {
        MemberReader::open(path, id)
            .unwrap()
            .recover_pool(0)
            .unwrap()
            .verified_filesystem_seed(dataset)
            .unwrap()
    };
    let root = seed(&path);
    let oracle = t.path().join("oracle");
    fs::copy(&path, &oracle).unwrap();
    let mut oracle_writer = LocalPool::import(&oracle, id, 0).unwrap();
    oracle_writer.rename_file(dataset, b"a", b"b").unwrap();
    drop(oracle_writer);
    let successor = seed(&oracle);
    FilesystemEnrollment::create(&path, id, &dir, dataset, root, 1).unwrap();
    let d = Domain {
        pool: id.pool,
        dataset: dataset.0,
        root,
        filesystem: true,
        volume_bytes: 0,
        peer_cache_slots: None,
        peer_disk_slots: None,
        disk_surrender: false,
    };
    let owner = EnrolledHolder {
        scope: Scope {
            pool: d.pool,
            dataset: d.dataset,
            holder: [7; 16],
            incarnation: Nz::MIN,
        },
        leaf: vec![8; 64].into(),
    };
    let log_id = |index| Id::new(CommittedLeaderId::new(u64::from(index != 0), 1), index);
    let normal = |index, payload| E {
        log_id: log_id(index),
        payload: EntryPayload::Normal(Record {
            domain: d.clone(),
            payload,
        }),
    };
    let (mut store, binding) = filesystem_enrollment::open_journal(id, &dir, &d, 1).unwrap();
    let machine = Machine::new(d.clone(), None);
    // Exactly two successful five-frame renames, including the final
    // committed suffix. A second charge for a retry would strand it.
    let seat = |journal| {
        LogNode::Filesystem(FilesystemSeat {
            journal,
            frames: Some(10),
        })
    };
    let nodes = std::collections::BTreeMap::from([
        (1, seat(binding.journal)),
        (2, seat([2; 32])),
        (3, seat([3; 32])),
    ]);
    let genesis = E {
        log_id: log_id(0),
        payload: EntryPayload::Membership(Membership::new(vec![BTreeSet::from([1, 2, 3])], nodes)),
    };
    // An empty, truncated or duplicated slot must not be interpreted as
    // a reclaimable member. Exercise the shared wire and journal codec.
    let mut raw = Vec::new();
    transport::wire::put_entry(&d, &genesis, &mut raw).unwrap();
    let decode = |row: &[u8]| transport::wire::decode_entry(&d, row);
    assert!(decode(&raw).is_ok());
    let header = raw.len() - 3 * FilesystemSeat::LEN;
    assert!(decode(&raw[..header]).is_err());
    assert!(decode(&raw[..raw.len() - 1]).is_err());
    let mut bad = raw.clone();
    bad[header..header + 32].fill(0);
    assert!(decode(&bad).is_err());
    bad.copy_from_slice(&raw);
    bad.copy_within(header..header + 32, header + FilesystemSeat::LEN);
    assert!(decode(&bad).is_err());
    bad.copy_from_slice(&raw);
    bad[header + 32..header + FilesystemSeat::LEN].copy_from_slice(&(u64::MAX - 1).to_le_bytes());
    assert!(decode(&bad).is_err());
    machine.project([genesis.clone()]).unwrap();
    let acquire = normal(
        1,
        machine.inspect(|t| {
            t.acquire(owner.clone(), Access::Write)
                .unwrap()
                .log_payload()
        }),
    );
    let [Decision::Waiting(ticket)] = machine.project([acquire.clone()]).unwrap()[..] else {
        panic!("writer not queued")
    };
    let activate = normal(
        2,
        machine.inspect(|t| t.activate_writer(ticket).log_payload()),
    );
    let [Decision::Offered(offer)] = machine.project([activate.clone()]).unwrap()[..] else {
        panic!("writer not activated")
    };
    let payload = |op: u64, old, new, from, to| {
        let mut bytes = b"TFSRENA1".to_vec();
        bytes.extend(d.pool);
        bytes.extend(d.dataset);
        bytes.extend(owner.scope.holder);
        for n in [owner.scope.incarnation.get(), offer.serial.get(), op] {
            bytes.extend(n.to_le_bytes());
        }
        bytes.extend(blake3::hash(&owner.leaf).as_bytes());
        bytes.extend(old);
        bytes.extend(new);
        bytes.extend([1, 0, 1, 0, from, to]);
        bytes
    };
    let first = normal(3, payload(1, root, successor, b'a', b'b'));
    let retry = normal(4, payload(1, root, successor, b'a', b'b'));
    let conflict = normal(5, payload(1, successor, root, b'b', b'a'));
    let mut full = payload(2, successor, successor, b'b', b'a');
    full[0] = b'N';
    let mut invalid = full.clone();
    invalid[144..176].copy_from_slice(&root);
    assert!(!d.valid_entry(&normal(6, invalid)));
    let refusal = normal(6, full.clone());
    let chosen_differently = normal(7, payload(2, successor, root, b'b', b'a'));
    full[181] = b'c';
    let changed_request = normal(8, full);
    // Put the second real edit in a different replay batch. A retry in
    // either batch reports Written at index 3 but costs no extra frames.
    let last = 9 + crate::MAX_BATCH as u64;
    let suffix = normal(last, payload(3, successor, root, b'b', b'a'));
    let mut entries = vec![
        genesis,
        acquire,
        activate,
        first,
        retry.clone(),
        conflict.clone(),
        refusal.clone(),
        chosen_differently.clone(),
        changed_request.clone(),
    ];
    entries.extend((9..last).map(|i| normal(i, payload(1, root, successor, b'a', b'b'))));
    entries.push(suffix);
    store.blocking_append(entries).await.unwrap();
    store.save_committed(Some(log_id(2))).await.unwrap();
    drop(store);
    let before = fs::read(&path).unwrap();
    let (mut store, mut m) = recover_filesystem(&dir, &d, 1, &path, id, false).unwrap();
    replay_canonical(&mut store, &mut m).await.unwrap();
    assert_eq!(m.filesystem_cursor().count(), 0);
    assert_eq!(fs::read(&path).unwrap(), before);
    drop(m);
    store.save_committed(Some(log_id(3))).await.unwrap();
    drop(store);
    let (mut store, mut m) = recover_filesystem(&dir, &d, 1, &path, id, false).unwrap();
    replay_canonical(&mut store, &mut m).await.unwrap();
    assert_eq!(m.filesystem_cursor().root(), successor);
    assert_eq!(m.filesystem_cursor().count(), 1);
    let applied = fs::read(&path).unwrap();
    store.save_committed(Some(log_id(5))).await.unwrap();
    let decisions = m.project([retry, conflict]).unwrap();
    assert!(
        matches!(decisions[0], Decision::Write(r) if r.status == WriteStatus::Written && r.index.get() == 3 && r.root == successor)
    );
    assert!(matches!(decisions[1], Decision::Write(r) if r.status == WriteStatus::Conflict));
    assert_eq!(fs::read(&path).unwrap(), applied);
    drop(m);
    drop(store);
    let (mut store, mut m) = recover_filesystem(&dir, &d, 1, &path, id, false).unwrap();
    assert_eq!(m.applied_state().await.unwrap().0, Some(log_id(3)));
    assert_eq!(m.filesystem_cursor().root(), successor);
    replay_canonical(&mut store, &mut m).await.unwrap();
    assert_eq!(m.applied_state().await.unwrap().0, Some(log_id(5)));
    assert_eq!(m.filesystem_cursor().count(), 1);
    assert_eq!(m.filesystem_cursor().root(), successor);
    assert_eq!(fs::read(&path).unwrap(), applied);
    drop(m);
    drop(store);
    FilesystemEnrollment::verify(&path, id, &dir, dataset, root, 1).unwrap();
    assert_eq!(fs::read(&path).unwrap(), applied);

    let (mut store, mut m) = recover_filesystem(&dir, &d, 1, &path, id, false).unwrap();
    replay_canonical(&mut store, &mut m).await.unwrap();
    store.save_committed(Some(log_id(8))).await.unwrap();
    let decisions = m.project([refusal, chosen_differently, changed_request]).unwrap();
    let [Decision::Write(refused), Decision::Write(repeated), Decision::Write(changed)] = decisions[..] else {
        panic!("expected capacity decisions");
    };
    assert_eq!((refused.index.get(), refused.count, refused.root, refused.status),
        (6, 0, successor, WriteStatus::NoSpace));
    assert_eq!(refused, repeated);
    assert_eq!(changed.status, WriteStatus::Conflict);
    assert_eq!(m.suffix_charge(5).unwrap(), 0);
    assert_eq!(m.filesystem_cursor().count(), 1);
    assert_eq!(fs::read(&path).unwrap(), applied);
    drop(m);
    drop(store);

    let (mut store, mut m) = recover_filesystem(&dir, &d, 1, &path, id, false).unwrap();
    store.save_committed(Some(log_id(last))).await.unwrap();
    assert_eq!(m.applied_state().await.unwrap().0, Some(log_id(3)));
    replay_canonical(&mut store, &mut m).await.unwrap();
    assert_eq!(m.applied_state().await.unwrap().0, Some(log_id(last)));
    assert_eq!(m.filesystem_cursor().count(), 2);
    assert_eq!(m.filesystem_cursor().root(), root);
    assert_eq!(m.suffix_charge(5).unwrap(), 5);
    drop(m);
    drop(store);
    FilesystemEnrollment::verify(&path, id, &dir, dataset, root, 1).unwrap();

    // Also start before genesis with the entire suffix still owed. The
    // exact ten-frame enrollment limit must cover both original decisions.
    let cold = t.path().join("cold");
    fs::write(&cold, before).unwrap();
    let (mut store, mut m) = recover_filesystem(&dir, &d, 1, &cold, id, false).unwrap();
    assert_eq!(m.applied_state().await.unwrap().0, None);
    replay_canonical(&mut store, &mut m).await.unwrap();
    assert_eq!(m.applied_state().await.unwrap().0, Some(log_id(last)));
    assert_eq!(m.filesystem_cursor().count(), 2);
    assert_eq!(m.filesystem_cursor().root(), root);
    assert_eq!(m.suffix_charge(0).unwrap(), 10);
}
