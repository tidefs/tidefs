// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use rustix::fs::{flock, FlockOperation};

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn scrub_put_uses_the_same_frame_and_live_bookkeeping_as_public_put() {
    let scratch = tempfile::tempdir().unwrap();
    let id = BlockStoreIdentity { pool_guid: [7; 16], device_guid: [19; 16] };
    let image = scratch.path().join("member.img");
    File::create(&image).unwrap().set_len(64 << 20).unwrap();
    LocalObjectStore::initialize_block_device_bootstrap(&image, id).unwrap();
    let opts = StoreOptions::default();
    let mut store = LocalObjectStore::open_block_device_writable_existing(&image, opts.clone(), id).unwrap();
    let gate = Arc::new(RawMutationGate::new(true));
    store.install_pool_raw_mutation_guard(Arc::clone(&gate));
    let key = ObjectKey::from_name(b"repair body fixture");
    let old = vec![0x31; 4096];
    let next = vec![0x62; 4096];
    store.put(key, &old).unwrap();
    store.sync_strict_pool_authority().unwrap();
    let old_at = store.location_of(key).unwrap();
    let target = store.current_receipt_bound_physical_lifetime_pool_internal(key).unwrap();
    let pending = DeadObjectEntry::new(target.reclaim_object_id, id.pool_guid, 2, true, 1);
    assert!(store.enqueue_pending_receipt_bound_dead_object_pool_internal(pending).unwrap());
    store.sync_strict_pool_authority().unwrap();
    assert!(store.raw_named_birth_held(key));
    let expected_birth = store.next_sequence;
    let expected_offset = store.current_offset;
    let old_tombstones = store.tombstone_count;
    let other_path = scratch.path().join("inline.img");
    std::fs::copy(&image, &other_path).unwrap();
    let mut inline = LocalObjectStore::open_block_device_writable_existing(&other_path, opts, id).unwrap();
    inline.install_pool_raw_mutation_guard(Arc::new(RawMutationGate::new(true)));
    let ordinary = inline.put(key, &next).unwrap();
    let claim = File::create(scratch.path().join("import-claim")).unwrap();
    flock(&claim, FlockOperation::LockShared).unwrap();
    gate.admit_host(claim).unwrap();
    let host = gate.join_host(Some(1), crate::worker_budget::WorkerBudget::unlimited()).unwrap();
    let _turn = host.transactions().try_checkpoint().unwrap();
    let wrong = DeadObjectEntry { death_commit_group: 3, ..pending };
    assert!(store.reserve_repair_body(&host, target, wrong, &next).is_err());
    let busy = host.reserve(crate::host_io::Lane::Scrub).unwrap().unwrap();
    assert!(matches!(store.reserve_repair_body(&host, target, pending, &next), Err(ref error)
        if crate::store::repair_body_is_backpressure(error)));
    assert_eq!(store.next_sequence, expected_birth);
    assert_eq!(store.location_of(key), Some(old_at));
    assert!(!gate.host_selecting());
    drop(busy);
    let mut work = store.reserve_repair_body(&host, target, pending, &next).unwrap().expect("funded raw repair");
    assert!(gate.host_selecting());
    assert_eq!(store.location_of(key), Some(old_at));
    assert_eq!(store.next_sequence, expected_birth);
    assert!(store.put_direct(key, b"refuse a competing direct write").is_err());
    work.run();
    assert_eq!(store.location_of(key), Some(old_at));
    assert_eq!(store.get(key).unwrap().unwrap(), old);
    let installed = store.join_repair_body(work, &next).unwrap();
    assert_eq!((installed.key, installed.sequence, installed.checksum, installed.len),
        (ordinary.key, ordinary.sequence, ordinary.checksum, ordinary.len));
    assert_eq!(store.next_sequence, expected_birth + 1);
    assert_eq!(store.tombstone_count, old_tombstones + 1);
    assert!(store.intent_log_tx_open && !store.commit_group.current_is_empty());
    assert!(!gate.host_selecting());
    assert_eq!(store.get(key).unwrap().unwrap(), next);
    assert_eq!(&*store.version_locations(key), &*inline.version_locations(key));
    let len = (store.current_offset - expected_offset) as usize + RECORD_HEADER_LEN;
    let mut detached = vec![0; len];
    let mut normal = vec![0; len];
    store.current_file.read_exact_at(&mut detached, expected_offset).unwrap();
    inline.current_file.read_exact_at(&mut normal, expected_offset).unwrap();
    assert!(detached == normal, "append wire and zero stop differ from ordinary Store::put");

    store.sync_strict_pool_authority().unwrap();
    // The old row cannot authorize a different birth. An earlier queued
    // version still excludes detachment even with the correct new row.
    assert!(store.reserve_repair_body(&host, target, pending, &old).is_err());
    let enqueue = |store: &mut LocalObjectStore, key| {
        let target = store.current_receipt_bound_physical_lifetime_pool_internal(key).unwrap();
        let pending = DeadObjectEntry::new(target.reclaim_object_id, id.pool_guid, 4, true, 3);
        assert!(store.enqueue_pending_receipt_bound_dead_object_pool_internal(pending).unwrap());
        store.sync_strict_pool_authority().unwrap();
        (target, pending)
    };
    let (target, pending) = enqueue(&mut store, key);
    assert!(store.reserve_repair_body(&host, target, pending, &old).unwrap().is_none());
    let key = ObjectKey::from_name(b"repair body readback");
    store.put(key, &next).unwrap();
    store.sync_strict_pool_authority().unwrap();
    let (target, pending) = enqueue(&mut store, key);
    let last = store.location_of(key).unwrap();
    let cursor = (store.current_offset, store.next_sequence);
    let mut broken = store.reserve_repair_body(&host, target, pending, &old).unwrap().unwrap();
    broken.run();
    store.current_file.write_all_at(&[old[0] ^ 1], cursor.0 + RECORD_HEADER_LEN_U64).unwrap();
    assert!(store.join_repair_body(broken, &old).is_err());
    assert!(gate.transition_requires_reopen());
    assert_eq!((store.current_offset, store.next_sequence), cursor);
    assert_eq!(store.location_of(key), Some(last));
    assert_eq!(store.get(key).unwrap().unwrap(), next);
}
