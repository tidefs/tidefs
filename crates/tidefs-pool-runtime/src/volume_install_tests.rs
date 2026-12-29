// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

fn provider(dir: &Path, pool: &Pool) -> HostIo {
    // Same disposable claim fixture as the paid-prefix test below. These
    // cases exercise live handoff, not import-lock recovery after owner loss.
    let fence = std::fs::File::create(dir.join("host-claim")).unwrap();
    pool.admit_fixture_host(fence).unwrap();
    pool.join_host_io(Some(1)).unwrap()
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
    let host = provider(dir.path(), runtime.pool());
    let mut file_claim = funded_file(&runtime);
    let file_cost = file_claim.reserved_bytes();
    let mut newcomer = runtime.payload_claim();
    let mut volume = runtime.open_volume_export("volume-first").unwrap();
    let before = runtime.dataset_root(id).unwrap();
    let data = [0x73; volume_ranges::BLOCK];
    volume.write_blocks(&runtime, 0, &data).unwrap();
    let volume_cost = volume.claim.reserved_bytes();
    let plan = volume.prepare_local_flush().unwrap();
    let HostVolumeTurn::Posted(mut pending) = plan.post_volume_install(&mut runtime, &host, false, &mut || {}).unwrap() else {
        panic!("small funded singleton must use the provider");
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    assert!(pending.checkpoint_readiness().is_some(), "an idle flush must publish the entire closure");
    assert!(!host.transactions().installing());
    assert_eq!(runtime.dataset_root(id).unwrap(), before);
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
        assert_eq!(runtime.dataset_root(id).unwrap(), before);
        assert_eq!(runtime.pending_payload.total(), charged);
        assert_eq!(pending.flush.as_ref().unwrap().volume.claim.reserved_bytes(), volume_cost);
        assert_eq!(runtime.pool.raw_member_next_records(), frontier);
        assert!(runtime.pool.raw_primary_store().location_of(file_key).is_none());
        if pending.collect(&mut runtime, &mut || panic!("no guarded fallback")).unwrap() { break; }
        pending.wait_ready(deadline).unwrap();
    }
    assert!(!runtime.hosted_volume_checkpoint_active());
    assert_ne!(runtime.dataset_root(id).unwrap(), before);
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
    let host = provider(dir.path(), runtime.pool());
    let mut volume = runtime.open_volume_export("paid-over-file").unwrap();
    let before = runtime.dataset_root(id).unwrap();
    let data = [0x54; volume_ranges::BLOCK];
    volume.write_blocks(&runtime, 0, &data).unwrap();
    let barrier = host.reserve(tidefs_local_object_store::host_io::Lane::Barrier).unwrap().unwrap();
    let plan = volume.prepare_local_flush().unwrap();
    let HostVolumeTurn::Posted(mut pending) = plan.post_volume_install(&mut runtime, &host, false, &mut || {}).unwrap() else {
        panic!("small funded singleton must use the provider");
    };
    drop(barrier);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pending.join_body(&mut runtime).unwrap() {
        assert!(Instant::now() < deadline);
        pending.wait_ready(deadline).unwrap();
    }
    let InstallPhase::Paid(receipt) = &pending.phase else { panic!("expected a paid graph") };
    let parent = receipt.last().unwrap().object_key;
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

    assert!(host.transactions().installing() && !host.transactions().checkpoint_active());
    assert!(!pending.collect(&mut runtime, &mut || panic!("reverse cuts may not fall back")).unwrap());
    assert!(matches!(pending.phase, InstallPhase::Checking(_)));
    // The dependency loan excludes publication but does not close the
    // selected read view. It owes the very same primary and receipt.
    let prior = runtime.pool.raw_member_next_records();
    let refused = runtime.pool_mut().raw_primary_store_mut().put_named(b"unrelated", b"busy");
    assert!(matches!(refused, Err(tidefs_local_object_store::StoreError::Io { source, .. })
        if source.kind() == std::io::ErrorKind::WouldBlock));
    assert_eq!(runtime.pool.raw_member_next_records(), prior);
    assert_eq!(runtime.pool.raw_receipt_identity(DeviceIoClass::Data, parent),
        runtime.pool.hosted_prior_receipt_identity(DeviceIoClass::Data, parent));
    while pending.checkpoint_readiness().is_none() {
        assert!(Instant::now() < deadline);
        assert!(file.waiting_on_selector());
        pending.wait_ready(deadline).unwrap();
        assert!(!pending.collect(&mut runtime, &mut || panic!("lost paid prior-file cut")).unwrap());
    }
    assert!(!runtime.volume_covers_file(&file_claim), "a reverse cut cannot admit a second file");
    loop {
        assert!(Instant::now() < deadline);
        assert!(file.waiting_on_selector());
        assert!(!file.drain().unwrap());
        assert_eq!(runtime.dataset_root(id).unwrap(), before);
        assert!(runtime.pool.raw_primary_store().location_of(file_key).is_none());
        if pending.collect(&mut runtime, &mut || panic!("no guarded fallback")).unwrap() { break; }
        pending.wait_ready(deadline).unwrap();
    }
    assert_eq!(runtime.pool.raw_protection_identity(DeviceIoClass::Data, parent), Some(birth));
    assert_ne!(runtime.dataset_root(id).unwrap(), before);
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
        let host = provider(dir.path(), runtime.pool());
        let mut volume = runtime.open_volume_export("held-volume").unwrap();
        let before = runtime.dataset_root(id).unwrap();
        let data = [0x9b; volume_ranges::BLOCK];
        volume.write_blocks(&runtime, 0, &data).unwrap();
        let debit = volume.claim.reserved_bytes();
        let barrier = host.reserve(tidefs_local_object_store::host_io::Lane::Barrier).unwrap().unwrap();
        let plan = volume.prepare_local_flush().unwrap();
        let mut pending = match if standalone {
            plan.post_standalone_volume_install(&mut runtime, &host)
        } else {
            plan.post_volume_install(&mut runtime, &host, false, &mut || {})
        }.unwrap() {
            HostVolumeTurn::Posted(pending) => pending,
            _ => panic!("small funded singleton must use hosted placement"),
        };
        drop(barrier);
        assert_eq!(pending.standalone, standalone);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pending.join_body(&mut runtime).unwrap() {
            pending.wait_ready(deadline).unwrap();
        }
        assert!(!host.transactions().installing(), "paid stage must return its original host turn");
        let InstallPhase::Paid(receipt) = &pending.phase else { panic!("expected a paid graph") };
        let parent = receipt.last().unwrap().object_key;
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
            // Only one candidate can borrow the selected table bases.
            // Compare the projection, not two simultaneous publishers.
            let RootClosure { next, entries: whole_entries } = whole.closure.unwrap();
            drop(next);
            let suffix = flush.quote(&runtime, seal, paid).unwrap().unwrap();
            let suffix_entries = &suffix.closure.as_ref().unwrap().entries;
            assert_eq!(whole_entries[paid..], suffix_entries[..]);
            assert_eq!(whole_entries[paid - 1].0, parent);
            assert_eq!((whole.floor, whole.protected), (suffix.floor, suffix.protected));
            let installed: u64 = whole_entries[..paid].iter().map(|(_, bytes)| {
                runtime.pool.data_object_append_cost(bytes.len() as u64).unwrap()
            }).sum();
            assert!(installed > 0);
            assert_eq!(whole.unspent, suffix.unspent.checked_add(installed).unwrap());
            assert!(suffix.unspent >= runtime.canonical_root_append_cost());
            assert_eq!(suffix.floor - suffix.protected, debit);
            assert_eq!(flush.volume.claim.reserved_bytes(), debit);
            assert_eq!(runtime.pool.raw_member_next_records(), frontier);
        }
        let cut = host.transactions().try_checkpoint().unwrap();
        for _ in 0..2 {
            assert!(!pending.collect(&mut runtime, &mut || panic!("busy is not withdrawal")).unwrap());
            assert_eq!(runtime.pool.raw_member_next_records(), frontier);
            assert_eq!(runtime.dataset_root(id).unwrap(), before);
        }
        if cancel {
            assert!(pending.cancel_at_deadline().is_volume_selector_busy());
            assert!(!host.lost() && !runtime.publication_requires_reopen());
            drop(cut);
            assert_eq!(volume.claim.reserved_bytes(), debit);
            assert_eq!(runtime.dataset_root(id).unwrap(), before);
            assert_eq!(volume.read_blocks(&runtime, 0, 1).unwrap(), data);
        } else {
            drop(cut);
            while !pending.collect(&mut runtime, &mut || {}).unwrap() {
                assert!(Instant::now() < deadline);
                assert_eq!(runtime.dataset_root(id).unwrap(), before);
                assert_eq!(pending.flush.as_ref().unwrap().volume.claim.reserved_bytes(), debit);
                pending.wait_ready(deadline).unwrap();
            }
            assert_eq!(runtime.pool.raw_protection_identity(DeviceIoClass::Data, parent), Some(birth));
            assert_ne!(runtime.dataset_root(id).unwrap(), before);
            drop(pending);
            assert_eq!(volume.claim.reserved_bytes(), 0);
            assert_eq!(volume.read_blocks(&runtime, 0, 1).unwrap(), data);
        }
    }
}


#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn expired_or_occupied_standalone_cut_returns_the_original_pack() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = crate::tests::runtime(dir.path());
    let id = crate::tests::create_volume(&mut runtime, "deadline-volume", 81);
    assert!(runtime.warm_host_body().unwrap());
    let host = provider(dir.path(), runtime.pool());
    let mut volume = runtime.open_volume_export("deadline-volume").unwrap();
    let before = runtime.dataset_root(id).unwrap();
    volume.write_blocks(&runtime, 0, &[0x35; volume_ranges::BLOCK]).unwrap();
    let prepared = volume.prepare_local_flush().unwrap();
    let HostVolumeTurn::Deferred(prepared) = prepared.post_standalone_volume_install_until(
        &mut runtime, &host, Instant::now()).unwrap() else { panic!("expired pack started work"); };
    assert_eq!(runtime.dataset_root(id).unwrap(), before);
    assert!(!host.transactions().installing());
    let maintenance = host.transactions().try_maintenance().unwrap();
    let HostVolumeTurn::Deferred(prepared) = prepared.post_standalone_volume_install_until(
        &mut runtime, &host, Instant::now() + Duration::from_secs(5)).unwrap()
        else { panic!("standalone admitted over a maintenance cut"); };
    assert_eq!(runtime.dataset_root(id).unwrap(), before);
    drop(maintenance);
    drop(prepared);
    assert!(!runtime.publication_requires_reopen());
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn volume_deadline_returns_private_terminal_without_reacquiring_the_owner() {
    for reaped in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = crate::tests::runtime(dir.path());
        let id = crate::tests::create_volume(&mut runtime, "private-timeout", 86);
        assert!(runtime.warm_host_body().unwrap());
        let host = provider(dir.path(), runtime.pool());
        let mut volume = runtime.open_volume_export("private-timeout").unwrap();
        let before = runtime.dataset_root(id).unwrap();
        let data = [0x49; volume_ranges::BLOCK];
        volume.write_blocks(&runtime, 0, &data).unwrap();
        let debit = volume.claim.reserved_bytes();
        let barrier = host.reserve(tidefs_local_object_store::host_io::Lane::Barrier).unwrap().unwrap();
        let prepared = volume.prepare_local_flush().unwrap();
        let HostVolumeTurn::Posted(mut pending) = prepared.post_standalone_volume_install(
            &mut runtime, &host).unwrap() else { panic!("expected a hosted install"); };
        drop(barrier);
        let InstallPhase::Installing(body) = &mut pending.phase else {
            panic!("a canonical selector cannot take the private timeout path");
        };
        assert!(body.install_readiness().is_some());
        body.wait_volume_ready(Instant::now() + Duration::from_secs(5)).unwrap();
        if reaped { assert!(body.reap_install().unwrap()); }
        assert!(host.transactions().installing());
        assert!(!host.transactions().checkpoint_active());
        let runtime = std::sync::Mutex::new(runtime);
        let owner = runtime.lock().unwrap();
        let result = pending.drive_until(Instant::now(), |error| error,
            |_| panic!("expired request must never collect or select"), |flight| {
                assert!(matches!(runtime.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
                flight.cancel_at_deadline()
            });
        assert!(result.unwrap_err().is_volume_selector_busy());
        assert!(!host.lost() && !owner.publication_requires_reopen());
        assert!(!host.transactions().installing());
        assert!(host.transactions().try_checkpoint().is_some());
        assert_eq!(owner.dataset_root(id).unwrap(), before);
        assert_eq!(volume.claim.reserved_bytes(), debit);
        assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), data);
    }
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn abandoning_a_body_choice_fences_before_releasing_the_export() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = crate::tests::runtime(dir.path());
    let id = crate::tests::create_volume(&mut runtime, "abandoned-body", 82);
    assert!(runtime.warm_host_body().unwrap());
    let host = provider(dir.path(), runtime.pool());
    let mut volume = runtime.open_volume_export("abandoned-body").unwrap();
    let before = runtime.dataset_root(id).unwrap();
    volume.write_blocks(&runtime, 0, &[0x36; volume_ranges::BLOCK]).unwrap();
    let barrier = host.reserve(tidefs_local_object_store::host_io::Lane::Barrier).unwrap().unwrap();
    let prepared = volume.prepare_local_flush().unwrap();
    let HostVolumeTurn::Posted(mut pending) = prepared.post_standalone_volume_install(
        &mut runtime, &host).unwrap() else { panic!("expected a hosted body"); };
    drop(barrier);
    pending.wait_for_progress(Instant::now() + Duration::from_secs(5)).unwrap();
    assert!(!pending.join_body(&mut runtime).unwrap());
    assert!(runtime.pool.host_selector_busy());
    let observer = runtime.import_dependencies();
    assert!(matches!(pending.cancel_at_deadline(), PoolRuntimeError::PublicationRequiresReopen));
    assert!(observer.fenced());
    assert!(host.lost());
    assert!(runtime.publication_requires_reopen());
    assert_eq!(runtime.dataset_root(id).unwrap(), before);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn volume_write_input_on_either_side_of_a_parked_file_cut_does_not_publish() {
    use tidefs_local_object_store::pool::prepare_hosted_volume_write;

    for prepare_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = crate::tests::runtime(dir.path());
        let id = crate::tests::create_volume(&mut runtime, "write-sibling", 84);
        assert!(runtime.warm_host_body().unwrap());
        let host = provider(dir.path(), runtime.pool());
        runtime.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
        ).unwrap();
        let mut volume = runtime.open_volume_export("write-sibling").unwrap();
        let data = [0x6a; volume_ranges::BLOCK];
        let original_root = runtime.dataset_root(id).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let mut image = None;
        let prepare = |volume: &PoolVolume, runtime: &PoolRuntime| {
            assert!(volume.hosted_write_can_prepare_private(0, data.len()));
            volume.check_hosted_write(runtime, 0, data.len()).unwrap();
            prepare_hosted_volume_write(&host, &data, until).unwrap()
        };
        if prepare_first { image = Some(prepare(&volume, &runtime)); }
        let turn = host.transactions().try_checkpoint().unwrap();
        let update = DatasetRootUpdate {
            dataset_id: ROOT_DATASET_ID, kind: DatasetRootKind::Filesystem,
            semantic_generation: 2, bytes: b"next", unwritten_bytes: 0,
        };
        let crate::FilesystemIssue::Posted(mut file) = runtime.issue_combined_filesystem_checkpoint(
            crate::FilesystemCut::live(&turn), &update, None, &[], crate::FilesystemFallback::Ordinary,
        ).unwrap() else { panic!("expected a parked and funded file selector"); };
        assert_eq!(runtime.volume_staging_route(true), std::task::Poll::Ready(true));
        assert_eq!(runtime.volume_staging_route(false), std::task::Poll::Pending);
        let held_frontier = runtime.pool.raw_member_next_records();
        if !prepare_first { image = Some(prepare(&volume, &runtime)); }
        let input = image.as_deref().unwrap();
        let mut write = volume.plan_local_write(0, ClassifiedVolumeWrite::classify_bounded_local(input));
        assert!(write.can_stage_file_sibling());
        assert!(write.stage_file_sibling(&runtime, |owner| *owner).unwrap());
        drop(write);
        assert_eq!(runtime.pool.raw_member_next_records(), held_frontier);
        assert_eq!(runtime.dataset_root(id).unwrap(), original_root);
        assert!(matches!(runtime.guarded_volume_turn(Some(&host)), Err(error) if error.is_volume_selector_busy()));
        assert_eq!(volume.read_blocks(&runtime, 0, 1).unwrap(), data);
        while !runtime.finish_combined_filesystem_checkpoint(&mut file).unwrap() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(file);
        drop(turn);
        drop(image);
        volume.flush(&mut runtime).unwrap();
        assert_ne!(runtime.dataset_root(id).unwrap(), original_root);
        assert!(!volume.hosted_write_can_prepare_private(0, data.len()), "the committed leaf now requires a real read");
        let until = Instant::now() + Duration::from_secs(5);
        let turn = host.transactions().try_checkpoint().unwrap();
        let update = DatasetRootUpdate { semantic_generation: 3, bytes: b"next again", ..update };
        let crate::FilesystemIssue::Posted(mut file) = runtime.issue_combined_filesystem_checkpoint(
            crate::FilesystemCut::live(&turn), &update, None, &[], crate::FilesystemFallback::Ordinary,
        ).unwrap() else { panic!("expected a second parked file turn"); };
        let before = runtime.pool.raw_member_next_records();
        let debit = volume.claim.reserved_bytes();
        let mut write = volume.plan_local_write(0, ClassifiedVolumeWrite::classify_bounded_local(&data));
        assert!(!write.can_stage_file_sibling());
        assert!(!write.stage_file_sibling(&runtime, |owner| *owner).unwrap());
        drop(write);
        assert_eq!(runtime.pool.raw_member_next_records(), before);
        assert_eq!(volume.claim.reserved_bytes(), debit);
        while !runtime.finish_combined_filesystem_checkpoint(&mut file).unwrap() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn private_volume_write_uses_the_exact_parked_file_group_without_borrowing_its_turn() {
    use std::task::Poll;
    use crate::FileVersion;
    use tidefs_local_object_store::pool::{prepare_hosted_volume_write, PrepublicationParent};

    let dir = tempfile::tempdir().unwrap();
    let mut runtime = crate::tests::runtime(dir.path());
    let id = crate::tests::create_volume(&mut runtime, "group-sibling", 86);
    runtime.create_dataset_with_root(
        "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
        DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
    ).unwrap();
    assert!(runtime.warm_host_body().unwrap());
    let host = provider(dir.path(), runtime.pool());
    let mut claims = [funded_file(&runtime), funded_file(&runtime)];
    let rows = claims.iter().enumerate().map(|(i, claim)| Some((FileVersion {
        inode: i as u64 + 1, birth: 1, version: 2, base: 1,
    }, claim)));
    let drain = runtime.begin_file_drain(*ROOT_DATASET_ID.as_bytes(), None, rows).unwrap().unwrap();
    let seals = claims.each_mut().map(|claim| claim.pin_file(&runtime).unwrap().unwrap());
    let paid: [u64; 2] = std::array::from_fn(|i| seals[i].file_prefix_credit(&claims[i]).unwrap());
    let parents = [b"group first".as_slice(), b"group second"].map(|name| PrepublicationParent {
        key: ObjectKey::from_name(name), leaves: 0..0,
    });
    let mut volume = runtime.open_volume_export("group-sibling").unwrap();
    let root = runtime.dataset_root(id).unwrap();
    let mut group = runtime.pool_mut().post_host_file_group(&host, &[], &parents, &paid,
        |i, _| vec![i as u8; 128]).unwrap().unwrap();
    assert!(runtime.publisher.idle(), "a group body is not an issued semantic root");
    assert_eq!(runtime.volume_staging_route(true), Poll::Pending, "unrelated physical hold is not a private grant");
    drain.place(Some(&group));
    assert_eq!(runtime.volume_staging_route(true), Poll::Ready(true));
    assert_eq!(runtime.volume_staging_route(false), Poll::Pending);
    let frontier = runtime.pool.raw_member_next_records();
    let data = [0x6c; volume_ranges::BLOCK];
    let until = Instant::now() + Duration::from_secs(5);
    assert!(volume.hosted_write_can_prepare_private(0, data.len()));
    volume.check_hosted_write(&runtime, 0, data.len()).unwrap();
    let input = prepare_hosted_volume_write(&host, &data, until).unwrap();
    let mut edit = volume.plan_local_write(0, ClassifiedVolumeWrite::classify_bounded_local(&input));
    assert!(edit.stage_file_sibling(&runtime, |owner| *owner).unwrap());
    drop(edit);
    assert_eq!(runtime.dataset_root(id).unwrap(), root);
    assert_eq!(runtime.pool.raw_member_next_records(), frontier);
    assert_eq!(volume.read_blocks(&runtime, 0, 1).unwrap(), data);
    assert!(matches!(runtime.guarded_volume_turn(Some(&host)), Err(error) if error.is_volume_selector_busy()));
    assert_eq!(claims.each_ref().map(|claim| claim.reserved_bytes()), paid.map(|bytes| bytes + runtime.canonical_root_append_cost()));
    drain.place(None);
    assert_eq!(runtime.volume_staging_route(true), Poll::Pending);
    let receipts = loop {
        group.wait_volume_ready(until).unwrap();
        if let Some(receipts) = runtime.pool_mut().collect_host_graph(&mut group).unwrap() { break receipts; }
    };
    assert_eq!(receipts.len(), 2);
    assert_eq!(runtime.dataset_root(id).unwrap(), root);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn volume_flush_can_verify_map_before_publication_but_not_across_pin_drain() {
    use std::task::Poll;
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = crate::tests::runtime(dir.path());
    let id = crate::tests::create_volume(&mut runtime, "pinned-flush", 87);
    let mut volume = runtime.open_volume_export("pinned-flush").unwrap();
    volume.write_blocks(&runtime, 0, &[0x21; volume_ranges::BLOCK]).unwrap();
    volume.flush(&mut runtime).unwrap();
    assert!(runtime.warm_host_body().unwrap());
    let host = provider(dir.path(), runtime.pool());
    volume.write_blocks(&runtime, 1, &[0x52; volume_ranges::BLOCK]).unwrap();
    let root = runtime.dataset_root(id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let admission = runtime.standalone_checkpoint_admission();
    let drain = admission.reserve().unwrap();
    assert!(matches!(volume.pin_hosted_flush_map(&runtime, &host).unwrap(), Poll::Pending));
    drop(drain);

    let foreign_cut = host.transactions().try_checkpoint().unwrap();
    assert!(runtime.volume_publication_waiting(&host, true));
    let Poll::Ready(Some(pin)) = volume.pin_hosted_flush_map(&runtime, &host).unwrap()
        else { panic!("the committed map does not borrow the canonical turn"); };
    let read = pin.read_hosted_until(&host, deadline).unwrap();
    let prepared = read.prepare(&mut volume).unwrap();
    let HostVolumeTurn::Deferred(prepared) = prepared.post_standalone_volume_install_until(&mut runtime, &host, deadline).unwrap()
        else { panic!("a verified map is not a publication grant"); };
    assert_eq!(runtime.dataset_root(id).unwrap(), root);
    drop(foreign_cut);

    match prepared.post_standalone_volume_install_until(&mut runtime, &host, deadline).unwrap() {
        HostVolumeTurn::Complete => (),
        HostVolumeTurn::Posted(mut pending) => {
            while !pending.collect_until(&mut runtime, deadline, &mut || {}).unwrap() {
                pending.wait_ready(deadline).unwrap();
            }
        }
        HostVolumeTurn::Deferred(_) => panic!("the same verified pack should use the released cut"),
    }
    assert_ne!(runtime.dataset_root(id).unwrap(), root);
    assert_eq!(volume.read_blocks(&runtime, 1, 1).unwrap(), [0x52; volume_ranges::BLOCK]);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn stale_detached_flush_map_cannot_trigger_guarded_capture_or_selection() {
    use std::task::Poll;
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = crate::tests::runtime(dir.path());
    let id = crate::tests::create_volume(&mut runtime, "stale-pinned-flush", 88);
    let mut volume = runtime.open_volume_export("stale-pinned-flush").unwrap();
    volume.write_blocks(&runtime, 0, &[0x21; volume_ranges::BLOCK]).unwrap();
    volume.flush(&mut runtime).unwrap();
    assert!(runtime.warm_host_body().unwrap());
    let host = provider(dir.path(), runtime.pool());
    let data = [0x43; volume_ranges::BLOCK];
    volume.write_blocks(&runtime, 1, &data).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let root = runtime.dataset_root(id).unwrap();
    let frontier = runtime.pool.raw_member_next_records();
    let debit = volume.claim.reserved_bytes();
    let Poll::Ready(Some(pin)) = volume.pin_hosted_flush_map(&runtime, &host).unwrap()
        else { panic!("expected a detachable map"); };
    let read = pin.read_hosted_until(&host, deadline).unwrap();
    let mut prepared = read.prepare(&mut volume).unwrap();
    // Negative control: invalidate the retained map witness, not the live
    // map. A fallback to synchronous capture would otherwise still succeed.
    prepared.map_predecessor.as_mut().unwrap().key = ObjectKey::from_name(b"different-map-birth");
    assert!(matches!(prepared.post_standalone_volume_install_until(&mut runtime, &host, deadline),
        Err(error) if error.is_volume_selector_busy()));
    assert_eq!(runtime.dataset_root(id).unwrap(), root);
    assert_eq!(runtime.pool.raw_member_next_records(), frontier);
    assert_eq!(volume.claim.reserved_bytes(), debit);
    assert_eq!(volume.read_blocks(&runtime, 1, 1).unwrap(), data);
}
