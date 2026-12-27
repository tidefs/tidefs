// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

fn provider(dir: &Path) -> HostIo {
    // Same disposable claim fixture as the paid-prefix test below. These
    // cases exercise live handoff, not import-lock recovery after owner loss.
    let fence = std::fs::File::create(dir.join("host-claim")).unwrap();
    HostIo::join(fence, Some(1), tidefs_local_object_store::worker_budget::WorkerBudget::unlimited()).unwrap()
}

fn funded_file(runtime: &PoolRuntime) -> PayloadClaim {
    let mut claim = runtime.payload_claim();
    let fixed = 64 << 10;
    claim.resize(runtime, 0, fixed + runtime.canonical_root_append_cost(), fixed, true).unwrap();
    claim
}

fn post_file(runtime: &mut PoolRuntime, host: &HostIo, key: ObjectKey, credit: u64) -> PendingHostBody {
    runtime.pool_mut().post_host_file_batch(host, &[], key, credit, |_| b"file manifest".to_vec()).unwrap().unwrap()
}

fn join_detached_file(runtime: &mut PoolRuntime, file: &mut PendingHostBody, key: ObjectKey) {
    let deadline = Instant::now() + Duration::from_secs(5);
    for selected in [false, false, false, true] {
        file.wait_volume_ready(deadline).unwrap();
        let receipt = runtime.pool_mut().collect_host_body(file).unwrap();
        assert_eq!(receipt.as_ref().map(|receipt| receipt.object_key), selected.then_some(key));
    }
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn volume_cut_admits_only_prepaid_file_placement_until_selection_joins() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = crate::tests::runtime(dir.path());
    let id = crate::tests::create_volume(&mut runtime, "volume-first", 80);
    assert!(runtime.warm_host_body().unwrap());
    let host = provider(dir.path());
    let mut file_claim = funded_file(&runtime);
    let file_cost = file_claim.reserved_bytes();
    let mut newcomer = runtime.payload_claim();
    let mut volume = runtime.open_volume_export("volume-first").unwrap();
    let before = *runtime.dataset_root(id).unwrap();
    let data = [0x73; volume_ranges::BLOCK];
    volume.write_blocks(&runtime, 0, &data).unwrap();
    let volume_cost = volume.claim.reserved_bytes();
    let plan = volume.prepare_local_flush().unwrap();
    let HostVolumeTurn::Posted(mut pending) = plan.post_volume_install(&mut runtime, &host, false).unwrap() else {
        panic!("small funded singleton must use the provider");
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pending.join_body(&mut runtime).unwrap() {
        assert!(Instant::now() < deadline);
        pending.wait_ready(deadline).unwrap();
    }
    assert!(matches!(pending.phase, InstallPhase::Paid(_)));
    assert!(!pending.collect(&mut runtime, &mut || panic!("must post the hosted volume checkpoint")).unwrap());
    assert!(pending.checkpoint_readiness().is_some());
    assert!(runtime.volume_covers_file(&file_claim));
    let seal = file_claim.pin_file(&runtime).unwrap().unwrap();
    assert!(!runtime.volume_covers_file(&file_claim), "the same debit cannot be pinned twice");
    assert!(file_claim.pin_file(&runtime).unwrap().is_none());
    assert!(!runtime.volume_covers_file(&newcomer));
    assert!(newcomer.resize(&runtime, 0, file_cost, 1, true).unwrap_err().is_volume_selector_busy());
    assert!(file_claim.resize(&runtime, 0, file_cost + 1, 1, true).unwrap_err().is_volume_selector_busy());
    let file_key = ObjectKey::from_name(b"file placed over a selecting volume");
    let charged = runtime.pending_payload.total();
    let frontier = runtime.pool.raw_member_next_records();
    let mut file = post_file(&mut runtime, &host, file_key, seal.file_prefix_credit(&file_claim).unwrap());
    file.wait_volume_ready(deadline).unwrap();
    loop {
        assert!(Instant::now() < deadline);
        assert!(file.waiting_on_selector());
        assert!(!file.drain().unwrap());
        assert_eq!(*runtime.dataset_root(id).unwrap(), before);
        assert_eq!(runtime.pending_payload.total(), charged);
        assert_eq!(pending.flush.as_ref().unwrap().volume.claim.reserved_bytes(), volume_cost);
        assert_eq!(runtime.pool.raw_member_next_records(), frontier);
        assert!(runtime.pool.raw_primary_store().location_of(file_key).is_none());
        if pending.collect(&mut runtime, &mut || panic!("no guarded fallback")).unwrap() { break; }
        pending.wait_ready(deadline).unwrap();
    }
    assert!(!runtime.hosted_volume_checkpoint_active());
    assert_ne!(*runtime.dataset_root(id).unwrap(), before);
    assert_eq!(runtime.pending_payload.total(), file_cost);
    assert_eq!(file_claim.reserved_bytes(), file_cost);
    assert!(runtime.pool.raw_primary_store().location_of(file_key).is_none());
    join_detached_file(&mut runtime, &mut file, file_key);
    drop(file);
    drop(seal);
    drop(pending);
    assert_eq!(volume.claim.reserved_bytes(), 0);
    assert_eq!(volume.read_blocks(&runtime, 0, 1).unwrap(), data);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn paid_volume_selects_over_sole_prior_file_without_reinstalling_the_volume_graph() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = crate::tests::runtime(dir.path());
    let id = crate::tests::create_volume(&mut runtime, "paid-over-file", 81);
    assert!(runtime.warm_host_body().unwrap());
    let host = provider(dir.path());
    let mut volume = runtime.open_volume_export("paid-over-file").unwrap();
    let before = *runtime.dataset_root(id).unwrap();
    let data = [0x54; volume_ranges::BLOCK];
    volume.write_blocks(&runtime, 0, &data).unwrap();
    let plan = volume.prepare_local_flush().unwrap();
    let HostVolumeTurn::Posted(mut pending) = plan.post_volume_install(&mut runtime, &host, false).unwrap() else {
        panic!("small funded singleton must use the provider");
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pending.join_body(&mut runtime).unwrap() {
        assert!(Instant::now() < deadline);
        pending.wait_ready(deadline).unwrap();
    }
    let InstallPhase::Paid(receipt) = &pending.phase else { panic!("expected a paid graph") };
    let parent = receipt.object_key;
    let birth = runtime.pool.raw_protection_identity(DeviceIoClass::Data, parent).unwrap();
    let mut prefix_claim = funded_file(&runtime);
    let mut file_claim = funded_file(&runtime);
    let prefix_seal = prefix_claim.pin_file(&runtime).unwrap().unwrap();
    let file_seal = file_claim.pin_file(&runtime).unwrap().unwrap();
    let prefix_key = ObjectKey::from_name(b"ordinary prefix before paid reverse cut");
    let file_key = ObjectKey::from_name(b"sole held file for paid reverse cut");
    let mut prefix = post_file(&mut runtime, &host, prefix_key, prefix_seal.file_prefix_credit(&prefix_claim).unwrap());
    assert!(runtime.pool.host_selector_busy());
    let mut file = post_file(&mut runtime, &host, file_key, file_seal.file_prefix_credit(&file_claim).unwrap());
    file.wait_volume_ready(deadline).unwrap();
    assert!(file.waiting_on_selector());
    let frontier = runtime.pool.raw_member_next_records();
    assert!(!pending.collect(&mut runtime, &mut || panic!("busy is not withdrawal")).unwrap());
    assert_eq!(runtime.pool.raw_member_next_records(), frontier);
    assert!(matches!(pending.phase, InstallPhase::Paid(_)));
    prefix.wait_volume_ready(deadline).unwrap();
    assert_eq!(runtime.pool_mut().collect_host_body(&mut prefix).unwrap().unwrap().object_key, prefix_key);
    drop(prefix);
    drop(prefix_seal);
    drop(prefix_claim); // The next quote must use the new peer balance.

    assert!(host.installing() && !host.checkpoint_active());
    assert!(!pending.collect(&mut runtime, &mut || panic!("reverse cuts may not fall back")).unwrap());
    assert!(pending.checkpoint_readiness().is_some(), "paid stage should post over the sole original WRITE");
    assert!(!runtime.volume_covers_file(&file_claim), "a reverse cut cannot admit a second file");
    loop {
        assert!(Instant::now() < deadline);
        assert!(file.waiting_on_selector());
        assert!(!file.drain().unwrap());
        assert_eq!(*runtime.dataset_root(id).unwrap(), before);
        assert!(runtime.pool.raw_primary_store().location_of(file_key).is_none());
        if pending.collect(&mut runtime, &mut || panic!("no guarded fallback")).unwrap() { break; }
        pending.wait_ready(deadline).unwrap();
    }
    assert_eq!(runtime.pool.raw_protection_identity(DeviceIoClass::Data, parent), Some(birth));
    assert_ne!(*runtime.dataset_root(id).unwrap(), before);
    assert!(runtime.pool.raw_primary_store().location_of(file_key).is_none());
    join_detached_file(&mut runtime, &mut file, file_key);
    drop(file);
    drop(file_seal);
    drop(pending);
    assert_eq!(volume.claim.reserved_bytes(), 0);
    assert_eq!(volume.read_blocks(&runtime, 0, 1).unwrap(), data);
}

// Exercise the real lower selector and the live Runtime debit. The external
// cut holds no Pool lock and does not invent a provider completion.
#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn paid_volume_prefix_survives_checkpoint_contention_without_reinstall() {
    for (standalone, cancel) in [(false, false), (false, true), (true, false), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = crate::tests::runtime(dir.path());
        let id = crate::tests::create_volume(&mut runtime, "held-volume", 79);
        assert!(runtime.warm_host_body().unwrap());
        let host = provider(dir.path());
        let mut volume = runtime.open_volume_export("held-volume").unwrap();
        let before = *runtime.dataset_root(id).unwrap();
        let data = [0x9b; volume_ranges::BLOCK];
        volume.write_blocks(&runtime, 0, &data).unwrap();
        let debit = volume.claim.reserved_bytes();
        let plan = volume.prepare_local_flush().unwrap();
        let issued = if standalone {
            plan.post_standalone_volume_install(&mut runtime, &host)
        } else {
            plan.post_volume_install(&mut runtime, &host, false)
        }.unwrap();
        let HostVolumeTurn::Posted(mut pending) = issued else {
            panic!("small funded singleton must use hosted placement");
        };
        assert_eq!(pending.standalone, standalone);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pending.join_body(&mut runtime).unwrap() {
            pending.wait_ready(deadline).unwrap();
        }
        assert!(!host.installing(), "paid stage must return its original host turn");
        let InstallPhase::Paid(receipt) = &pending.phase else { panic!("expected a paid graph") };
        let parent = receipt.object_key;
        let birth = runtime.pool.raw_protection_identity(DeviceIoClass::Data, parent).unwrap();
        let frontier = runtime.pool.raw_member_next_records();
        // Before parking, compare the two projections over this exact
        // graph. A paid quote prices only the suffix, without handing
        // back the original reservation or borrowing any peer credit.
        {
            let flush = pending.flush.as_ref().unwrap();
            let seal = pending.grant.as_ref().unwrap();
            let paid = pending.parent + 1;
            let whole = flush.quote(&runtime, seal, 0).unwrap().unwrap();
            let suffix = flush.quote(&runtime, seal, paid).unwrap().unwrap();
            assert_eq!(whole.unpaid[paid..], suffix.unpaid[..]);
            assert_eq!(whole.unpaid[paid - 1].0, parent);
            assert_eq!((whole.floor, whole.protected), (suffix.floor, suffix.protected));
            let installed: u64 = whole.unpaid[..paid].iter().map(|(_, bytes)| {
                runtime.pool.data_object_append_cost(bytes.len() as u64).unwrap()
            }).sum();
            assert!(installed > 0);
            assert_eq!(whole.unspent, suffix.unspent.checked_add(installed).unwrap());
            assert!(suffix.unspent >= runtime.canonical_root_append_cost());
            assert_eq!(suffix.floor - suffix.protected, debit);
            assert_eq!(flush.volume.claim.reserved_bytes(), debit);
            assert_eq!(runtime.pool.raw_member_next_records(), frontier);
        }
        let cut = host.try_checkpoint().unwrap();
        for _ in 0..2 {
            assert!(!pending.collect(&mut runtime, &mut || panic!("busy is not withdrawal")).unwrap());
            assert_eq!(runtime.pool.raw_member_next_records(), frontier);
            assert_eq!(*runtime.dataset_root(id).unwrap(), before);
        }
        if cancel {
            assert!(pending.cancel_at_deadline().is_volume_selector_busy());
            assert!(!host.lost() && !runtime.publication_requires_reopen());
            drop(cut);
            assert_eq!(volume.claim.reserved_bytes(), debit);
            assert_eq!(*runtime.dataset_root(id).unwrap(), before);
            assert_eq!(volume.read_blocks(&runtime, 0, 1).unwrap(), data);
        } else {
            drop(cut);
            while !pending.collect(&mut runtime, &mut || {}).unwrap() {
                assert!(Instant::now() < deadline);
                assert_eq!(*runtime.dataset_root(id).unwrap(), before);
                assert_eq!(pending.flush.as_ref().unwrap().volume.claim.reserved_bytes(), debit);
                pending.wait_ready(deadline).unwrap();
            }
            assert_eq!(runtime.pool.raw_protection_identity(DeviceIoClass::Data, parent), Some(birth));
            assert_ne!(*runtime.dataset_root(id).unwrap(), before);
            drop(pending);
            assert_eq!(volume.claim.reserved_bytes(), 0);
            assert_eq!(volume.read_blocks(&runtime, 0, 1).unwrap(), data);
        }
    }
}
