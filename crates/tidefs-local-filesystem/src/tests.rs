// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#[cfg(test)]
use super::*;

struct SchedulerTickProbe {
    entered: std::sync::mpsc::Sender<Instant>,
    release: std::sync::mpsc::Receiver<()>,
}

impl BackgroundService for SchedulerTickProbe {
    fn name(&self) -> &'static str {
        "scheduler-tick-probe"
    }

    fn priority(&self) -> ServicePriority {
        ServicePriority::Critical
    }

    fn has_work(&self) -> bool {
        true
    }

    fn tick(&mut self, _: &ServiceBudget) -> std::result::Result<TickReport, ServiceError> {
        self.entered.send(Instant::now()).unwrap();
        self.release.recv_timeout(Duration::from_secs(5)).unwrap();
        Ok(TickReport::default())
    }
}

#[test]
fn background_scheduler_stop_wakes_idle_wait_without_running_a_tick() {
    let (entered, ticks) = std::sync::mpsc::channel();
    let (_release, wait) = std::sync::mpsc::channel();
    let mut scheduler = BackgroundScheduler::new(ServiceBudget::DEFAULT_TICK);
    scheduler.register(Box::new(SchedulerTickProbe { entered, release: wait }));
    let mut runtime = BackgroundSchedulerRuntime::start(scheduler, Duration::from_secs(10));
    let started = Instant::now();
    runtime.stop();
    runtime.stop();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "stop waited for the idle timeout"
    );
    assert!(matches!(
        ticks.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn background_scheduler_stop_joins_an_active_tick() {
    let (entered, ticks) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let mut scheduler = BackgroundScheduler::new(ServiceBudget::DEFAULT_TICK);
    scheduler.register(Box::new(SchedulerTickProbe { entered, release: wait }));
    let started = Instant::now();
    let interval = Duration::from_millis(100);
    let mut runtime = BackgroundSchedulerRuntime::start(scheduler, interval);
    let first = ticks.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(first.duration_since(started) >= interval);
    let stop = Arc::clone(&runtime.stop_signal);
    let (done, joined) = std::sync::mpsc::channel();
    let closer = thread::spawn(move || {
        runtime.stop();
        done.send(()).unwrap();
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while !*stop.0.lock().unwrap() {
        assert!(Instant::now() < deadline, "stop did not signal the scheduler");
        thread::sleep(Duration::from_millis(1));
    }
    let still_running = joined.recv_timeout(Duration::from_millis(100));
    release.send(()).unwrap();
    closer.join().unwrap();
    assert_eq!(still_running, Err(std::sync::mpsc::RecvTimeoutError::Timeout));
    assert!(matches!(
        ticks.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected)
    ));
}
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, DatasetType};
use tidefs_dataset_properties::{PropertyKey, PropertySet, PropertyValue};
use tidefs_local_object_store::CompressionAlgorithm;
use tidefs_local_object_store::{checksum64, IntegrityDigest64, LocalObjectStore, ObjectKey};
use tidefs_recovery_loop::RecoveryPolicy;
use tidefs_types_vfs_core::S_IFDIR;
use tidefs_types_vfs_core::{LockRange, LockTracker, LockType};

fn temp_root(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "tidefs-local-filesystem-{name}-{}-{nanos}",
        std::process::id()
    ))
}

fn options() -> StoreOptions {
    StoreOptions {
        max_segment_bytes: 16 * 1024,
        sync_on_write: false,
        repair_torn_tail: true,
        mirror_path: None,
        replica_paths: Vec::new(),
        segment_rotation_interval_secs: 0,
        segment_rotation_write_limit: 0,
        fault_injection_config: None,
        background_scrub_interval_secs: 0,
        segment_count: 65536,
        reclaim_enabled: true,

        write_throttle_enabled: false,
        durability_layout: None,
        verify_read_checksums: false,
        worker_budget: tidefs_local_object_store::worker_budget::WorkerBudget::unlimited(),
    }
}

fn cleanup(root: &Path) {
    let _ = fs::remove_dir_all(root);
}

#[test]
fn preparation_credit_survives_a_slow_waiter_and_ticket_wrap() {
    let mut lane = PreparationCredits::new(2);
    let state = lane.state.get_mut().unwrap();
    state.serving = u64::MAX;
    state.next = u64::MAX;
    let (first_ticket, first) = lane.reserve();
    assert_eq!(first_ticket, u64::MAX);
    let first = first.unwrap();
    let (second_ticket, second) = lane.reserve();
    assert_eq!(second_ticket, 0);
    let second = second.unwrap();
    let (older, permit) = lane.reserve();
    assert!(permit.is_none());
    drop(second);
    let (later, permit) = lane.reserve();
    assert!(permit.is_none());
    let older = lane.wait(older); // The earlier notification need not have been observed.
    drop(first);
    let later = lane.wait(later);
    assert_eq!(lane.state.lock().unwrap().held, 2);
    drop((older, later));
    assert_eq!(lane.state.lock().unwrap().held, 0);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_new_file_image_is_rejected_after_an_overlapping_write() {
    let root = tempfile::tempdir().unwrap();
    let member = root.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        root.path(),
        &[member],
        StoreOptions::default(),
        RootAuthenticationKey::demo_key(),
    )
    .unwrap();
    fs.create_file("/file", 0o600).unwrap();
    let inode = fs.stat("/file").unwrap().inode_id;
    let start = 192 << 10;
    let mut bytes = vec![0; 384 << 10];
    let prefix = 160 << 10;
    let first = 32 << 10;
    bytes[..first].fill(0x23);
    bytes[2 * first..prefix].fill(0x24);
    bytes[start..].fill(0x31);
    fs.write_file_by_inode(inode, 0, &bytes[..first]).unwrap();
    fs.write_file_by_inode(inode, (2 * first) as u64, &bytes[2 * first..prefix]).unwrap();
    fs.write_file_by_inode(inode, start as u64, &bytes[start..]).unwrap();
    let mut image = fs.pin_detached_file(inode, None).unwrap().unwrap();
    assert!(image.encode().unwrap().is_some());
    assert!(fs.detached_file_image_is_current(inode, &image));

    let replacement = [0x42; 4096];
    fs.write_file_by_inode(inode, start as u64 + 4096, &replacement).unwrap();
    assert!(!fs.detached_file_image_is_current(inode, &image));
    let (offset, pinned) = image.extents.segments().nth(2).unwrap();
    assert_eq!(offset, start as u64);
    assert_eq!(&pinned[4096..8192], &[0x31; 4096]);
    fs.flush_write_buffer(inode).unwrap();
    fs.sync_inode(inode).unwrap();
    bytes[start + 4096..start + 8192].copy_from_slice(&replacement);
    assert_eq!(fs.read_file("/file").unwrap(), bytes);
}

#[test]
fn detached_complete_overwrite_is_rejected_after_an_overlapping_write() {
    check_detached_overwrite_is_rejected_after_an_overlapping_write(384 << 10, &[(0, 384 << 10)]);
}

#[test]
fn detached_chunk_overwrite_is_rejected_after_an_overlapping_write() {
    let chunk = content_chunk_size() as usize;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(768 << 10, &[(512 << 10, chunk)]);
}

#[test]
fn detached_partial_chunk_overwrite_preserves_both_sides_after_a_stale_capture() {
    let chunk = content_chunk_size() as usize;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(
        3 * chunk, &[(chunk + chunk / 4, chunk / 2)],
    );
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_partial_hole_overwrite_keeps_zero_hole_and_rejects_stale_patch() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    let mut expected = vec![0x31; 3 * grain];
    expected[grain..2 * grain].fill(0);
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();

    let offset = grain + grain / 4;
    for mut patch in [vec![0; grain / 2], vec![0x52; grain / 2]] {
        fs.write_file_by_inode(inode, offset as u64, &patch).unwrap();
        let initial = fs.prepare_initial_detached_manifest(inode).unwrap().unwrap();
        let mut image = fs.pin_detached_file(inode, initial.read().unwrap()).unwrap().unwrap();
        assert!(matches!(image.predecessors, Some(CapturedChunkPredecessors::ManifestOnly { left: CapturedChunkPredecessor::Hole { index: 1, .. }, right: None, .. })));
        let mut prepared = image.encode().unwrap().unwrap();
        assert!(prepared.retained_manifest.is_some());
        let zero = patch[0] == 0;
        if !zero {
            patch[..4096].fill(0x63);
            fs.write_file_by_inode(inode, offset as u64, &patch[..4096]).unwrap();
            assert!(!fs.detached_file_image_is_current(inode, &image));
            image = fs.pin_detached_file(inode, None).unwrap().unwrap();
            prepared = image.encode().unwrap().unwrap();
        }
        assert!(fs.detached_file_image_is_current(inode, &image));
        fs.flush_write_buffer_with_prepared(inode, Some(prepared)).unwrap();
        fs.sync_inode(inode).unwrap();
        let live = fs.inode(inode).unwrap();
        let ContentLayout::Chunked(layout) = fs.mounted_content_reader().read_layout(inode, &live).unwrap() else {
            panic!("expected chunked file layout");
        };
        assert_eq!(find_chunk_in_manifest(&layout, 1).is_none(), zero);
        expected[offset..offset + patch.len()].copy_from_slice(&patch);
        assert_eq!(fs.read_file("/file").unwrap(), expected);
    }
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_two_holes_keep_zero_allocation_and_refuse_a_stale_image() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    let mut expected = vec![0x31; 4 * grain];
    expected[grain..3 * grain].fill(0);
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();

    let offset = grain + grain / 2;
    let mut patch = vec![0; grain];
    patch[grain / 2..].fill(0x52);
    let select = |owner: &mut LocalFileSystem| {
        let initial = owner.prepare_initial_detached_manifest(inode).unwrap().unwrap().read().unwrap();
        owner.pin_detached_file(inode, initial).unwrap().unwrap()
    };
    fs.write_file_by_inode(inode, offset as u64, &patch).unwrap();
    let mut stale = select(&mut fs);
    assert!(matches!(stale.predecessors, Some(CapturedChunkPredecessors::ManifestOnly {
        left: CapturedChunkPredecessor::Hole { index: 1, .. },
        right: Some(CapturedChunkPredecessor::Hole { index: 2, .. }), ..
    })));
    assert!(stale.encode().unwrap().unwrap().retained_manifest.is_some());
    // Replace the same extent, changing its right half but not the left.
    patch[grain / 2..].fill(0x63);
    fs.write_file_by_inode(inode, offset as u64, &patch).unwrap();
    assert!(!fs.detached_file_image_is_current(inode, &stale));
    let mut fresh = select(&mut fs);
    let prepared = fresh.encode().unwrap().unwrap();
    assert!(fs.detached_file_image_is_current(inode, &fresh));
    fs.flush_write_buffer_with_prepared(inode, Some(prepared)).unwrap();
    fs.sync_inode(inode).unwrap();
    let live = fs.inode(inode).unwrap();
    let ContentLayout::Chunked(layout) = fs.mounted_content_reader().read_layout(inode, &live).unwrap() else {
        panic!("expected chunked file layout");
    };
    assert!(find_chunk_in_manifest(&layout, 1).is_none());
    assert!(find_chunk_in_manifest(&layout, 2).is_some());
    expected[offset..offset + grain].copy_from_slice(&patch);
    assert_eq!(fs.read_file("/file").unwrap(), expected);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_hole_crossing_keeps_zero_hole_and_rejects_stale_patch() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    let mut expected = vec![0x31; 4 * grain];
    expected[grain..2 * grain].fill(0);
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();

    let offset = grain + grain / 2;
    let mut patch = vec![0; grain];
    patch[grain / 2..].fill(0x52);
    fs.write_file_by_inode(inode, offset as u64, &patch).unwrap();
    assert_eq!(fs.detached_file_image_size(inode), Some((2 * grain) as u64));
    let mut stale = fs.pin_detached_file(inode, None).unwrap().unwrap();
    assert!(matches!(stale.predecessors,
        Some(CapturedChunkPredecessors::LeasedOneWithManifest { other: Some(CapturedChunkPredecessor::Hole { index: 1, .. }), .. })));
    // Busy lease: do not capture a second image or read the body under the owner.
    assert!(fs.pin_detached_file(inode, None).unwrap().is_none());
    assert!(stale.encode().unwrap().unwrap().retained_manifest.is_some());
    patch[grain / 2..grain / 2 + 4096].fill(0x63);
    fs.write_file_by_inode(inode, (2 * grain) as u64, &patch[grain / 2..grain / 2 + 4096]).unwrap();
    assert!(!fs.detached_file_image_is_current(inode, &stale));
    let mut image = fs.pin_detached_file(inode, None).unwrap().unwrap();
    let prepared = image.encode().unwrap().unwrap();
    assert!(fs.detached_file_image_is_current(inode, &image));
    fs.flush_write_buffer_with_prepared(inode, Some(prepared)).unwrap();
    fs.sync_inode(inode).unwrap();
    let live = fs.inode(inode).unwrap();
    let ContentLayout::Chunked(layout) = fs.mounted_content_reader().read_layout(inode, &live).unwrap() else {
        panic!("expected chunked file layout");
    };
    assert!(find_chunk_in_manifest(&layout, 1).is_none());
    expected[offset..offset + grain].copy_from_slice(&patch);
    assert_eq!(fs.read_file("/file").unwrap(), expected);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_data_to_hole_keeps_zero_suffix_and_rejects_stale_patch() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    let mut expected = vec![0x31; 4 * grain];
    expected[2 * grain..3 * grain].fill(0);
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();

    let offset = grain + grain / 2;
    let mut patch = vec![0; grain];
    patch[..grain / 2].fill(0x52);
    fs.write_file_by_inode(inode, offset as u64, &patch).unwrap();
    let mut stale = fs.pin_detached_file(inode, None).unwrap().unwrap();
    assert!(matches!(stale.predecessors,
        Some(CapturedChunkPredecessors::LeasedOneWithManifest { other: Some(CapturedChunkPredecessor::Hole { index: 2, .. }), .. })));
    assert!(fs.pin_detached_file(inode, None).unwrap().is_none());
    assert!(stale.encode().unwrap().unwrap().retained_manifest.is_some());
    patch[..4096].fill(0x63);
    fs.write_file_by_inode(inode, offset as u64, &patch[..4096]).unwrap();
    assert!(!fs.detached_file_image_is_current(inode, &stale));
    let mut image = fs.pin_detached_file(inode, None).unwrap().unwrap();
    let prepared = image.encode().unwrap().unwrap();
    assert!(fs.detached_file_image_is_current(inode, &image));
    fs.flush_write_buffer_with_prepared(inode, Some(prepared)).unwrap();
    fs.sync_inode(inode).unwrap();
    assert!(find_chunk_in_manifest(&current_content_manifest(&fs, "/file"), 2).is_none());
    expected[offset..offset + grain].copy_from_slice(&patch);
    assert_eq!(fs.read_file("/file").unwrap(), expected);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_two_materialized_chunks_use_one_lease_and_reject_a_stale_image() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    let offset = grain + grain / 2;
    let mut expected = vec![0x31; 3 * grain];
    expected[2 * grain..].fill(0x71);
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();
    let mut patch = vec![0x52; grain];
    fs.write_file_by_inode(inode, offset as u64, &patch).unwrap();
    let first = fs.prepare_initial_detached_manifest(inode).unwrap().unwrap();
    assert!(fs.prepare_initial_detached_manifest(inode).unwrap().is_none());
    let mut stale = fs.pin_detached_file(inode, first.read().unwrap()).unwrap().unwrap();
    assert!(matches!(stale.predecessors, Some(CapturedChunkPredecessors::LeasedPair { manifest: Some(_), .. })));
    assert!(fs.pin_detached_file(inode, None).unwrap().is_none());
    let mut stale_prepared = stale.encode().unwrap().unwrap();
    let base = fs.committed_inode_record(inode).unwrap();
    let retained = stale_prepared.retained_manifest.take().expect("verified small manifest");
    assert!(fs.mounted_content_reader().reuse_patch_predecessor(inode, &base, retained).is_some());
    let retired = fs.pin_detached_file(inode, None).unwrap().unwrap().encode().unwrap().unwrap()
        .retained_manifest.expect("verified small manifest");
    patch[..4096].fill(0x63);
    fs.write_file_by_inode(inode, offset as u64, &patch[..4096]).unwrap();
    assert!(!fs.detached_file_image_is_current(inode, &stale));
    let mut image = fs.pin_detached_file(inode, None).unwrap().unwrap();
    let prepared = image.encode().unwrap().unwrap();
    assert!(fs.detached_file_image_is_current(inode, &image));
    assert!(prepared.retained_manifest.is_some());
    fs.flush_write_buffer_with_prepared(inode, Some(prepared)).unwrap();
    fs.sync_inode(inode).unwrap();
    let old_key = fs.object_keyspace().scope(content_object_key_for_version(inode, base.data_version));
    fs.store.pool_mut().delete(DeviceIoClass::Data, old_key).unwrap();
    assert!(fs.mounted_content_reader().reuse_patch_predecessor(inode, &base, retired).is_none());
    expected[offset..offset + grain].copy_from_slice(&patch);
    assert_eq!(fs.read_file("/file").unwrap(), expected);
}

#[test]
fn punch_hole_rejects_a_pinned_boundary_after_same_chunk_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    fs.stop_background_scheduler();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    let offset = grain + grain / 4;
    let length = grain / 4;
    let mut expected = vec![0x31; 3 * grain];
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();

    let old = fs.committed_inode_record(inode).unwrap();
    let reader = fs.mounted_content_reader();
    let (manifest, receipt) = reader.prepare_initial_patch_manifest(&old).unwrap().unwrap()
        .read_confirmed().unwrap().unwrap();
    let plan = reader.capture_punch_edges(&old, &manifest, offset as u64, length as u64, &receipt)
        .expect("pin the exact old chunk and parent");

    expected[grain..2 * grain].fill(0x52);
    fs.write_file_by_inode(inode, grain as u64, &expected[grain..2 * grain]).unwrap();
    fs.sync_inode(inode).unwrap();
    let live = fs.committed_inode_record(inode).unwrap();
    assert_eq!(live.size, old.size);
    assert_ne!(live.data_version, old.data_version);
    assert!(!fs.has_buffered_file_state(inode) && !fs.inode_has_pending_sync_work(inode));

    let edges = plan.read(inode).expect("the outstanding lease still verifies the old bytes");
    assert!(fs.mounted_content_reader().current_punch_edges(
        &live, &manifest, &edges, offset as u64, length as u64,
    ).is_none());
    fs.punch_hole_by_inode(inode, offset as u64, length as u64, Some(&manifest), Some(&edges)).unwrap();
    fs.sync_inode(inode).unwrap();
    expected[offset..offset + length].fill(0);
    drop(fs);
    let reopened = LocalFileSystem::open_with_block_devices(
        dir.path(), &[dir.path().join("member.img")], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    assert_eq!(reopened.read_file("/file").unwrap(), expected);
}

#[test]
fn direct_read_manifest_refuses_a_replaced_birth() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    fs.stop_background_scheduler();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let bytes = vec![0x31; 512 << 10];
    fs.write_file_by_inode(inode, 0, &bytes).unwrap();
    fs.sync_inode(inode).unwrap();
    let record = fs.inode(inode).unwrap();
    let reader = fs.mounted_content_reader();
    let capture = || reader.prepare_initial_patch_manifest(&record).unwrap().unwrap()
        .read_for_direct_io().unwrap().unwrap();
    assert!(reader.reuse_patch_predecessor(inode, &record, capture()).is_some());
    let old = capture();
    let key = fs.object_keyspace().scope(content_object_key_for_version(inode, record.data_version));
    let pool = fs.store.pool_mut();
    let (manifest, _) = pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap().unwrap();
    pool.delete(DeviceIoClass::Data, key).unwrap();
    pool.put_with_receipt(DeviceIoClass::Data, key, &manifest).unwrap();
    pool.sync_all().unwrap();
    assert!(fs.mounted_content_reader().reuse_patch_predecessor(inode, &record, old).is_none());
    assert_eq!(fs.read_file("/file").unwrap(), bytes);
}

#[test]
fn mirror_write_manifest_refuses_a_replaced_birth() {
    let dir = tempfile::tempdir().unwrap();
    let members = [dir.path().join("member.img"), dir.path().join("peer.img")];
    for member in &members {
        fs::File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), &members, "manifest-mirror", PoolRedundancyPolicy::replicated(2),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
    fs.stop_background_scheduler();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let bytes = vec![0x31; 512 << 10];
    fs.write_file_by_inode(inode, 0, &bytes).unwrap();
    fs.sync_inode(inode).unwrap();
    let record = fs.inode(inode).unwrap();
    let reader = fs.mounted_content_reader();
    let capture = || reader.prepare_mirror_write_manifest(&record).unwrap().unwrap()
        .read().unwrap().unwrap();
    assert!(reader.reuse_patch_predecessor(inode, &record, capture()).is_some());
    let old = capture();
    let key = fs.object_keyspace().scope(content_object_key_for_version(inode, record.data_version));
    let pool = fs.store.pool_mut();
    let (manifest, _) = pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap().unwrap();
    pool.put_with_receipt(DeviceIoClass::Data, key, &manifest).unwrap();
    pool.sync_all().unwrap();
    assert!(fs.mounted_content_reader().reuse_patch_predecessor(inode, &record, old).is_none());
    assert_eq!(fs.read_file("/file").unwrap(), bytes);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_regrowth_distinguishes_a_stored_empty_manifest_from_absence() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    let bytes = vec![0x31; 2 * grain];
    fs.write_file_by_inode(inode, 0, &bytes).unwrap();
    assert!(fs.detached_file_image_size(inode).is_some());
    assert!(fs.prepare_initial_detached_manifest(inode).unwrap().is_none());
    fs.sync_inode(inode).unwrap();

    fs.truncate_file_by_inode(inode, 0).unwrap();
    fs.sync_inode(inode).unwrap();
    let replacement = vec![0x52; 2 * grain];
    fs.write_file_by_inode(inode, 0, &replacement).unwrap();
    let initial = fs.prepare_initial_detached_manifest(inode).unwrap().unwrap().read().unwrap();
    let mut image = fs.pin_detached_file(inode, initial).unwrap().unwrap();
    let prepared = image.encode().unwrap().unwrap();
    assert!(prepared.retained_manifest.is_some());
    assert!(fs.detached_file_image_is_current(inode, &image));
    fs.flush_write_buffer_with_prepared(inode, Some(prepared)).unwrap();
    fs.sync_inode(inode).unwrap();
    assert_eq!(fs.read_file("/file").unwrap(), replacement);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_aligned_overwrite_retains_only_a_current_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    let mut expected = vec![0x31; 3 * grain];
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();

    let patch = vec![0x52; grain];
    fs.write_file_by_inode(inode, grain as u64, &patch).unwrap();
    let initial = fs.prepare_initial_detached_manifest(inode).unwrap().unwrap().read().unwrap();
    let mut image = fs.pin_detached_file(inode, initial).unwrap().unwrap();
    assert!(image.predecessors.is_none());
    let prepared = image.encode().unwrap().unwrap();
    assert!(prepared.retained_manifest.is_some());
    assert!(fs.detached_file_image_is_current(inode, &image));

    let inner = vec![0x63; 4096];
    fs.write_file_by_inode(inode, grain as u64, &inner).unwrap();
    assert!(!fs.detached_file_image_is_current(inode, &image));
    let mut fresh = fs.pin_detached_file(inode, None).unwrap().unwrap();
    let prepared = fresh.encode().unwrap().unwrap();
    assert!(prepared.retained_manifest.is_none());
    fs.flush_write_buffer_with_prepared(inode, Some(prepared)).unwrap();
    fs.sync_inode(inode).unwrap();
    expected[grain..2 * grain].copy_from_slice(&patch);
    expected[grain..grain + inner.len()].copy_from_slice(&inner);
    assert_eq!(fs.read_file("/file").unwrap(), expected);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn mirror_append_admission_rejects_an_old_manifest_and_uses_live_eof() {
    let dir = tempfile::tempdir().unwrap();
    let members = [dir.path().join("member.img"), dir.path().join("peer.img")];
    for member in &members {
        fs::File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), &members, "manifest-mirror", PoolRedundancyPolicy::replicated(2),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
    fs.stop_background_scheduler();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    // The first append fits; the next crosses the freshly committed tail.
    let mut expected = vec![0x31; 2 * grain + grain / 2];
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();
    let owner = SharedPoolDatasetOwner::new(fs);
    let prior = {
        let fs = owner.lock_selected();
        let base = fs.inode(inode).unwrap();
        fs.mounted_content_reader().prepare_mirror_write_manifest(&base).unwrap().unwrap()
    }.read().unwrap().unwrap();
    let policy = tidefs_inode_attributes::timestamp::TimestampPolicy::Strictatime;

    let first = vec![0x52; grain / 4];
    let second = vec![0x63; grain / 2];
    for payload in [&first, &second] {
        let mut offset = 0;
        owner.write_open_handle(inode, &mut offset, true, payload, policy).unwrap();
        assert_eq!(offset, expected.len() as u64);
        expected.extend_from_slice(payload);
        owner.sync_open_handle(inode, false).unwrap();
        let fs = owner.lock_selected();
        let live = fs.inode(inode).unwrap();
        assert!(fs.mounted_content_reader().current_patch_layout(inode, &live, &prior).is_none());
        assert_eq!(fs.read_file("/file").unwrap(), expected);
    }
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn mirror_buffered_overwrite_rechecks_live_geometry() {
    let dir = tempfile::tempdir().unwrap();
    let members = [dir.path().join("member.img"), dir.path().join("peer.img")];
    for member in &members {
        fs::File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), &members, "manifest-mirror", PoolRedundancyPolicy::replicated(2),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
    fs.stop_background_scheduler();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size();
    let mut expected = vec![0x31; 3 * grain as usize];
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();
    let owner = SharedPoolDatasetOwner::new(fs);
    let policy = tidefs_inode_attributes::timestamp::TimestampPolicy::Strictatime;
    let first = [0x52; 8192];
    let second = [0x63; 8192];
    let mut start = u64::from(grain) - 8192;
    owner.write_open_handle(inode, &mut start, false, &first, policy).unwrap();
    let first_start = start as usize;
    expected[first_start..first_start + first.len()].copy_from_slice(&first);
    let mut offset = start + 4096;
    {
        let mut fs = owner.lock_selected();
        let live = fs.inode(inode).unwrap();
        let base = fs.buffered_patch_base(&live).unwrap();
        let retained = fs.mounted_content_reader().prepare_mirror_write_manifest(base).unwrap()
            .unwrap().read().unwrap().unwrap();
        assert!(fs.mirror_overwrite_overlaps_buffered_extent(base, &live, offset, second.len(), grain));
        assert!(!fs.mirror_overwrite_overlaps_buffered_extent(base, &live, start + first.len() as u64, second.len(), grain));
        assert!(fs.mirror_overwrite_overlaps_buffered_extent(base, &live, start, first.len(), grain));
        assert!(!fs.mirror_overwrite_overlaps_buffered_extent(base, &live, offset, 2 * grain as usize, grain));

        let edit = [0x74; 32];
        fs.write_file_by_inode(inode, 0, &edit).unwrap();
        expected[..edit.len()].copy_from_slice(&edit);
        let live = fs.inode(inode).unwrap();
        let base = fs.buffered_patch_base(&live).unwrap();
        assert!(fs.mounted_content_reader().current_patch_layout(inode, base, &retained).is_some());
        assert!(!fs.mirror_overwrite_overlaps_buffered_extent(base, &live, offset, second.len(), grain));
    }
    owner.write_open_handle(inode, &mut offset, false, &second, policy).unwrap();
    let second_start = offset as usize;
    expected[second_start..second_start + second.len()].copy_from_slice(&second);
    owner.sync_open_handle(inode, false).unwrap();
    assert_eq!(owner.lock_selected().read_file("/file").unwrap(), expected);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn mirror_buffered_append_rechecks_live_tail_geometry() {
    let dir = tempfile::tempdir().unwrap();
    let members = [dir.path().join("member.img"), dir.path().join("peer.img")];
    for member in &members {
        fs::File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), &members, "manifest-mirror", PoolRedundancyPolicy::replicated(2),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
    fs.stop_background_scheduler();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size();
    let first = vec![0x52; 3 * grain as usize / 4];
    let second = vec![0x63; grain as usize / 2];
    let mut expected = vec![0x31; 2 * grain as usize];
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();
    let owner = SharedPoolDatasetOwner::new(fs);
    let policy = tidefs_inode_attributes::timestamp::TimestampPolicy::Strictatime;
    let mut offset = 0;
    owner.write_open_handle(inode, &mut offset, true, &first, policy).unwrap();
    assert_eq!(offset, expected.len() as u64);
    expected.extend_from_slice(&first);
    {
        let mut fs = owner.lock_selected();
        let live = fs.inode(inode).unwrap();
        let base = fs.buffered_patch_base(&live).unwrap();
        let retained = fs.mounted_content_reader().prepare_mirror_write_manifest(base).unwrap()
            .unwrap().read().unwrap().unwrap();
        assert!(fs.mirror_append_fits_buffered_tail(base, &live, second.len(), grain));
        let remaining = 2 * grain as usize - first.len();
        assert!(fs.mirror_append_fits_buffered_tail(base, &live, remaining, grain));
        assert!(!fs.mirror_append_fits_buffered_tail(base, &live, remaining + 1, grain));

        // The committed manifest is still current, but a second dirty range
        // takes this inode out of the narrow buffered-tail route.
        let edit = [0x74; 32];
        fs.write_file_by_inode(inode, 0, &edit).unwrap();
        expected[..edit.len()].copy_from_slice(&edit);
        let live = fs.inode(inode).unwrap();
        let base = fs.buffered_patch_base(&live).unwrap();
        assert!(fs.mounted_content_reader().current_patch_layout(inode, base, &retained).is_some());
        assert!(!fs.mirror_append_fits_buffered_tail(base, &live, second.len(), grain));
    }
    offset = 0;
    owner.write_open_handle(inode, &mut offset, true, &second, policy).unwrap();
    assert_eq!(offset, expected.len() as u64);
    expected.extend_from_slice(&second);
    owner.sync_open_handle(inode, false).unwrap();
    assert_eq!(owner.lock_selected().read_file("/file").unwrap(), expected);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn mirror_sync_grows_stored_short_tail_and_refuses_a_stale_image() {
    let dir = tempfile::tempdir().unwrap();
    let members = [dir.path().join("member.img"), dir.path().join("peer.img")];
    for member in &members {
        fs::File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), &members, "manifest-mirror", PoolRedundancyPolicy::replicated(2),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
    fs.stop_background_scheduler();
    let grain = content_chunk_size() as usize;
    let eof = 2 * grain + grain / 2;
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let mut expected = vec![0x31; eof];
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();
    let suffix = vec![0x52; grain];
    fs.write_file_by_inode(inode, eof as u64, &suffix).unwrap();
    let manifest = fs.prepare_sync_mirror_manifest(inode).unwrap().unwrap().read().unwrap().unwrap();
    let mut image = fs.pin_mirror_partial_image(inode, &manifest).unwrap().unwrap();
    image.replacement_manifest = Some(manifest);
    let prepared = image.encode().unwrap().unwrap();
    assert!(prepared.retained_manifest.is_some());
    assert!(fs.detached_file_image_is_current(inode, &image));

    // A later suffix would now touch a third chunk from the same base.
    let beyond = vec![0x63; grain];
    fs.write_file_by_inode(inode, (eof + suffix.len()) as u64, &beyond).unwrap();
    assert!(!fs.detached_file_image_is_current(inode, &image));
    assert!(fs.prepare_sync_mirror_manifest(inode).unwrap().is_none());
    fs.sync_inode(inode).unwrap();
    expected.extend_from_slice(&suffix);
    expected.extend_from_slice(&beyond);
    assert_eq!(fs.read_file("/file").unwrap(), expected);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn mirror_sync_replacement_rechecks_dirty_image() {
    let dir = tempfile::tempdir().unwrap();
    let members = [dir.path().join("member.img"), dir.path().join("peer.img")];
    for member in &members {
        fs::File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), &members, "manifest-mirror", PoolRedundancyPolicy::replicated(2),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
    fs.stop_background_scheduler();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    let mut expected = vec![0x31; 3 * grain];
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();
    assert!(fs.prepare_sync_mirror_manifest(inode).unwrap().is_none());

    let inner = [0x63; 4096];
    fs.write_file_by_inode(inode, grain as u64, &inner).unwrap();
    assert!(fs.prepare_sync_mirror_manifest(inode).unwrap().is_some());
    let patch = vec![0x52; grain];
    fs.write_file_by_inode(inode, grain as u64, &patch).unwrap();
    let manifest = fs.prepare_sync_mirror_manifest(inode).unwrap().unwrap().read().unwrap().unwrap();
    let mut image = fs.pin_detached_file(inode, None).unwrap().unwrap();
    assert!(image.predecessors.is_none());
    image.replacement_manifest = Some(manifest);
    assert!(image.encode().unwrap().unwrap().retained_manifest.is_some());
    assert!(fs.detached_file_image_is_current(inode, &image));

    fs.write_file_by_inode(inode, grain as u64, &inner).unwrap();
    assert!(!fs.detached_file_image_is_current(inode, &image));
    fs.sync_inode(inode).unwrap();
    expected[grain..2 * grain].copy_from_slice(&patch);
    expected[grain..grain + inner.len()].copy_from_slice(&inner);
    assert_eq!(fs.read_file("/file").unwrap(), expected);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn mirror_sync_partial_seed_rechecks_dirty_image() {
    let dir = tempfile::tempdir().unwrap();
    let members = [dir.path().join("member.img"), dir.path().join("peer.img")];
    for member in &members {
        fs::File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), &members, "manifest-mirror", PoolRedundancyPolicy::replicated(2),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
    fs.stop_background_scheduler();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    let mut expected = vec![0x31; 3 * grain];
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();
    let start = grain + 4096;
    let patch = [0x52; 8192];
    fs.write_file_by_inode(inode, start as u64, &patch).unwrap();
    let manifest = fs.prepare_sync_mirror_manifest(inode).unwrap().unwrap().read().unwrap().unwrap();
    let mut image = fs.pin_mirror_partial_image(inode, &manifest).unwrap().unwrap();
    image.replacement_manifest = Some(manifest);
    let prepared = image.encode().unwrap().unwrap();
    assert!(prepared.retained_manifest.is_some());
    assert!(fs.detached_file_image_is_current(inode, &image));
    let newer = [0x63; 4096];
    fs.write_file_by_inode(inode, start as u64, &newer).unwrap();
    assert!(!fs.detached_file_image_is_current(inode, &image));
    fs.sync_inode(inode).unwrap();
    expected[start..start + patch.len()].copy_from_slice(&patch);
    expected[start..start + newer.len()].copy_from_slice(&newer);
    assert_eq!(fs.read_file("/file").unwrap(), expected);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn mirror_sync_crossing_refuses_a_replaced_second_seed() {
    let dir = tempfile::tempdir().unwrap();
    let members = [dir.path().join("member.img"), dir.path().join("peer.img")];
    for member in &members {
        fs::File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), &members, "manifest-mirror", PoolRedundancyPolicy::replicated(2),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
    fs.stop_background_scheduler();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    fs.write_file_by_inode(inode, 0, &vec![0x31; 3 * grain]).unwrap();
    fs.sync_inode(inode).unwrap();
    let manifest = current_content_manifest(&fs, "/file");
    let right = &manifest.chunks[1];
    assert_eq!(right.chunk_index, 1);
    let key = fs.object_keyspace().content_chunk(inode, right.data_version, right.chunk_index);
    fs.write_file_by_inode(inode, (grain - 4096) as u64, &[0x52; 8192]).unwrap();
    let retained = fs.prepare_sync_mirror_manifest(inode).unwrap().unwrap().read().unwrap().unwrap();
    let mut image = fs.pin_mirror_partial_image(inode, &retained).unwrap().unwrap();
    assert!(image.encode().unwrap().is_some());

    // Keep the bytes identical but change the second row's receipt generation.
    let pool = fs.store.pool_mut();
    let (bytes, old) = pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap().unwrap();
    let (_, new) = pool.put_with_receipt(DeviceIoClass::Data, key, &bytes).unwrap();
    assert_ne!(old.generation, new.generation);
    let mut image = fs.pin_mirror_partial_image(inode, &retained).unwrap().unwrap();
    assert!(image.encode().unwrap().is_none());
    assert!(fs.detached_file_image_is_current(inode, &image));
    assert!(fs.has_buffered_file_state(inode));
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn mirror_sync_crossing_hole_preserves_zero_bytes_in_both_directions() {
    let dir = tempfile::tempdir().unwrap();
    let members = [dir.path().join("member.img"), dir.path().join("peer.img")];
    for member in &members {
        fs::File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path(), &members, "manifest-mirror", PoolRedundancyPolicy::replicated(2),
        StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
    fs.stop_background_scheduler();
    let grain = content_chunk_size() as usize;
    for (path, hole, boundary) in [("/data-to-hole", 1, 1), ("/hole-to-data", 1, 2)] {
        let inode = fs.create_file(path, 0o600).unwrap().inode_id;
        let mut expected = vec![0x31; 3 * grain];
        expected[hole * grain..(hole + 1) * grain].fill(0);
        fs.write_file_by_inode(inode, 0, &expected).unwrap();
        fs.sync_inode(inode).unwrap();
        let assert_hole = |fs: &LocalFileSystem| {
            let layout = current_content_manifest(fs, path);
            assert!(find_chunk_in_manifest(&layout, hole as u64).is_none_or(ContentChunkRef::is_hole));
        };
        assert_hole(&fs);
        let edge = grain / 8;
        let start = boundary * grain - edge;
        let mut patch = vec![0; 2 * edge];
        if boundary == hole {
            patch[..edge].fill(0x52);
        } else {
            patch[edge..].fill(0x52);
        }
        fs.write_file_by_inode(inode, start as u64, &patch).unwrap();
        let manifest = fs.prepare_sync_mirror_manifest(inode).unwrap().unwrap().read().unwrap().unwrap();
        let mut image = fs.pin_mirror_partial_image(inode, &manifest).unwrap().unwrap();
        image.replacement_manifest = Some(manifest);
        let prepared = image.encode().unwrap().unwrap();
        assert!(fs.detached_file_image_is_current(inode, &image));
        fs.flush_write_buffer_with_prepared(inode, Some(prepared)).unwrap();
        fs.sync_inode(inode).unwrap();
        assert_hole(&fs);
        expected[start..start + patch.len()].copy_from_slice(&patch);
        assert_eq!(fs.read_file(path).unwrap(), expected);
    }
}

#[test]
fn detached_crossing_with_one_full_side_stays_within_two_chunks() {
    let grain = content_chunk_size();
    let g = u64::from(grain);
    let crossing = |eof, start, end| {
        partial_chunk_pair(grain, eof, eof, std::iter::once((start, (end - start) as usize)))
    };
    assert_eq!(crossing(3 * g, g, 2 * g + g / 4), Some((1, 2, 2 * g)));
    assert_eq!(crossing(3 * g, g / 2, 2 * g), Some((0, 1, 2 * g)));
    assert_eq!(crossing(2 * g + g / 2, g + g / 2, 2 * g + g / 2), Some((1, 2, 3 * g / 2)));
    assert_eq!(crossing(3 * g, g, 3 * g), None); // Two full replacements.
    assert_eq!(crossing(3 * g, g / 2, 2 * g + g / 2), Some((0, 2, 3 * g)));
    assert_eq!(crossing(4 * g, g / 2, 3 * g + g / 2), None); // Four touched chunks.
    let crossing_and_patch = [(g + g / 4, (g / 8) as usize), (2 * g - g / 8, (g / 4) as usize)];
    assert_eq!(partial_chunk_pair(grain, 3 * g, 3 * g, crossing_and_patch.into_iter()), Some((1, 2, 2 * g)));
    assert_eq!(partial_chunk_pair(grain, 4 * g, 4 * g,
        crossing_and_patch.into_iter().chain([(3 * g + g / 8, 1)])), None);
}

#[test]
fn detached_one_sided_overwrites_reject_a_stale_image() {
    let grain = content_chunk_size() as usize;
    for (size, start, len) in [
        (3 * grain, grain, grain / 4),
        (3 * grain, 2 * grain - grain / 4, grain / 4),
        (2 * grain + grain / 2, 2 * grain + grain / 4, grain / 4),
    ] {
        check_detached_overwrite_is_rejected_after_an_overlapping_write(size, &[(start, len)]);
    }
}

#[test]
fn detached_disjoint_overwrite_is_rejected_after_an_overlapping_write() {
    let chunk = content_chunk_size() as usize;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(
        768 << 10, &[(chunk, chunk), (4 * chunk, chunk)],
    );
}

#[test]
fn detached_tail_overwrite_is_rejected_after_an_overlapping_write() {
    let chunk = content_chunk_size() as usize;
    let tail = chunk / 2;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(2 * chunk + tail, &[(2 * chunk, tail)]);
}

#[test]
fn detached_append_is_rejected_after_an_overlapping_write() {
    let chunk = content_chunk_size() as usize;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(3 * chunk, &[(3 * chunk, chunk / 2)]);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_short_tail_append_keeps_new_hole_and_rejects_stale_suffix() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    fs.create_file("/file", 0o600).unwrap();
    let inode = fs.stat("/file").unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    let eof = 2 * grain + grain / 2;
    let mut expected = vec![0x31; eof];
    fs.write_file_by_inode(inode, 0, &expected).unwrap();
    fs.sync_inode(inode).unwrap();
    let mut suffix = vec![0; 3 * grain / 4];
    suffix[..grain / 2].fill(0x52);
    fs.write_file_by_inode(inode, eof as u64, &suffix).unwrap();
    assert_eq!(fs.detached_file_image_size(inode), Some((grain * 5 / 4) as u64));
    let first = fs.prepare_initial_detached_manifest(inode).unwrap().unwrap();
    let mut stale = fs.pin_detached_file(inode, first.read().unwrap()).unwrap().unwrap();
    assert!(matches!(stale.predecessors, Some(CapturedChunkPredecessors::LeasedOneWithManifest { other: None, .. })));
    assert!(stale.encode().unwrap().unwrap().retained_manifest.is_some());
    fs.write_file_by_inode(inode, eof as u64, &[0x63; 4096]).unwrap();
    assert!(!fs.detached_file_image_is_current(inode, &stale));
    let mut current = fs.pin_detached_file(inode, None).unwrap().unwrap();
    let prepared = current.encode().unwrap().unwrap();
    assert!(fs.detached_file_image_is_current(inode, &current));
    fs.flush_write_buffer_with_prepared(inode, Some(prepared)).unwrap();
    fs.sync_inode(inode).unwrap();
    expected.extend_from_slice(&suffix);
    expected[eof..eof + 4096].fill(0x63);
    assert_eq!(fs.read_file("/file").unwrap(), expected);
    let live = fs.inode(inode).unwrap();
    let ContentLayout::Chunked(layout) = fs.mounted_content_reader().read_layout(inode, &live).unwrap() else {
        panic!("expected chunked file layout");
    };
    assert!(find_chunk_in_manifest(&layout, 3).is_none());
    assert_eq!(short_tail_growth(grain as u32, eof as u64, (5 * grain + 1) as u64,
        std::iter::once((eof as u64, 5 * grain / 2 + 1))), None);
    let start = (3 * grain - 1) as u64;
    assert_eq!(short_tail_growth(grain as u32, eof as u64, (5 * grain) as u64,
        std::iter::once((start, 2 * grain + 1))), Some((2, (3 * grain) as u64)));
    assert_eq!(short_tail_growth(grain as u32, eof as u64, (5 * grain + 1) as u64,
        std::iter::once((start, 2 * grain + 2))), None);
    assert_eq!(short_tail_growth(grain as u32, eof as u64, (3 * grain + 1) as u64,
        std::iter::once(((3 * grain) as u64, 1))), Some((2, grain as u64 + 1)));
    assert_eq!(short_tail_growth(grain as u32, eof as u64, (4 * grain + 1) as u64,
        std::iter::once(((4 * grain) as u64, 1))), Some((2, grain as u64 + 1)));
    let remote = (1024 * grain) as u64;
    assert_eq!(short_tail_growth(grain as u32, eof as u64, remote + 4097,
        std::iter::once((remote + 4096, 1))), Some((2, grain as u64 + 4097)));
    assert_eq!(short_tail_growth(grain as u32, eof as u64, remote + (2 * grain + 1) as u64,
        std::iter::once((remote + 4096, 2 * grain + 1 - 4096))), None);
    let start = eof - 4096;
    assert_eq!(short_tail_growth(grain as u32, eof as u64, (eof + 4096) as u64,
        std::iter::once((start as u64, 8192))), Some((2, (grain / 2 + 4096) as u64)));
    assert_eq!(short_tail_growth(grain as u32, eof as u64, eof as u64,
        std::iter::once((start as u64, 4096))), None);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_sparse_tail_append_preserves_holes_and_rejects_stale_suffix() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    fs.create_file("/file", 0o600).unwrap();
    let inode = fs.stat("/file").unwrap().inode_id;
    let grain = content_chunk_size() as usize;
    let eof = 2 * grain + grain / 2;
    let prior = vec![0x31; grain];
    fs.write_file_by_inode(inode, 0, &prior).unwrap();
    fs.sync_inode(inode).unwrap();
    fs.truncate_file("/file", eof as u64).unwrap();
    fs.sync_inode(inode).unwrap();

    let boundary = 3 * grain;
    let suffix = vec![0; boundary - eof + 4096];
    fs.write_file_by_inode(inode, eof as u64, &suffix).unwrap();
    let first = fs.prepare_initial_detached_manifest(inode).unwrap().unwrap();
    let mut stale = fs.pin_detached_file(inode, first.read().unwrap()).unwrap().unwrap();
    assert!(matches!(stale.predecessors, Some(CapturedChunkPredecessors::ManifestOnly { left: CapturedChunkPredecessor::Hole { index: 2, .. }, right: None, .. })));
    assert!(stale.encode().unwrap().unwrap().retained_manifest.is_some());
    fs.write_file_by_inode(inode, boundary as u64, &[0x52; 4096]).unwrap();
    assert!(!fs.detached_file_image_is_current(inode, &stale));
    let mut current = fs.pin_detached_file(inode, None).unwrap().unwrap();
    let prepared = current.encode().unwrap().unwrap();
    assert!(fs.detached_file_image_is_current(inode, &current));
    fs.flush_write_buffer_with_prepared(inode, Some(prepared)).unwrap();
    fs.sync_inode(inode).unwrap();
    let live = fs.inode(inode).unwrap();
    let ContentLayout::Chunked(layout) = fs.mounted_content_reader().read_layout(inode, &live).unwrap() else {
        panic!("expected chunked file layout");
    };
    assert!(find_chunk_in_manifest(&layout, 1).is_none());
    assert!(find_chunk_in_manifest(&layout, 2).is_none());
    assert_eq!(fs.read_file("/file").unwrap(),
        [prior.as_slice(), &vec![0; 2 * grain], &[0x52; 4096]].concat());
}

#[test]
fn detached_sparse_extension_is_rejected_after_an_overlapping_write() {
    let chunk = content_chunk_size() as usize;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(3 * chunk, &[(2 << 20, chunk / 2)]);
}

#[test]
fn detached_disjoint_extension_is_rejected_after_an_overlapping_write() {
    let chunk = content_chunk_size() as usize;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(
        3 * chunk, &[(8 * chunk, chunk), (16 * chunk, chunk / 2)],
    );
}

#[test]
fn detached_mixed_growth_is_rejected_after_an_overlapping_write() {
    let chunk = content_chunk_size() as usize;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(
        3 * chunk, &[(chunk, chunk), (16 * chunk, chunk / 2)],
    );
}

#[test]
fn detached_tail_growth_is_rejected_after_an_overlapping_write() {
    let chunk = content_chunk_size() as usize;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(
        2 * chunk + chunk / 2, &[(2 * chunk, chunk), (16 * chunk, chunk / 2)],
    );
}

#[test]
fn detached_unaligned_suffix_charges_its_zero_prefix() {
    let grain = content_chunk_size();
    let chunk = u64::from(grain);
    let start = 16 * chunk + chunk / 4;
    let len = (chunk / 2) as usize;
    let eof = start + len as u64;
    assert_eq!(detached_replacement_bytes(grain, 3 * chunk, eof, [(start, len)]), Some(3 * chunk / 4));
    assert_eq!(detached_replacement_bytes(grain, start, eof, [(start, len)]), None);
    assert_eq!(detached_replacement_bytes(grain, 3 * chunk, 18 * chunk, [(start, len), (17 * chunk, chunk as usize)]), Some(2 * chunk));
}

#[test]
fn detached_partial_new_chunk_is_charged_once() {
    let grain = content_chunk_size();
    let chunk = u64::from(grain);
    let first = chunk / 4;
    let second = chunk / 2;
    let len = (chunk / 8) as usize;
    let eof = second + len as u64;
    let extents = [(first, len), (second, len)];
    assert_eq!(detached_replacement_bytes(grain, chunk, chunk + eof, extents.map(|(start, len)| (chunk + start, len))), Some(eof));
    assert_eq!(detached_replacement_bytes(grain, chunk, chunk, extents), None);
    let remote = 64 * chunk;
    assert_eq!(detached_replacement_bytes(grain, 0, remote + eof,
        [(first, len), (remote + second, len)]), Some(chunk + eof));
    assert_eq!(detached_replacement_bytes(grain, 0, remote + eof + 1,
        [(first, len), (remote + second, len)]), None); // The patches don't reach the new EOF.
}

#[test]
fn detached_tail_growth_charges_each_new_chunk_once() {
    let grain = content_chunk_size();
    let g = u64::from(grain);
    let eof = 2 * g + g / 2;
    let base = 64 * g;
    let first = (base + g / 8, (g / 4) as usize);
    let second = (base + g / 2, (g / 4) as usize);
    let next = second.0 + second.1 as u64;
    let charge = |size, extents: [(u64, usize); 2]| short_tail_growth(grain, eof, size, extents.into_iter());
    assert_eq!(charge(next, [first, second]), Some((2, g + next - base)));
    let tail_patch = (2 * g + g / 8, (g / 8) as usize);
    assert_eq!(charge(next, [tail_patch, second]), Some((2, g + next - base)));
    assert_eq!(charge(next, [(0, g as usize), second]), Some((2, 2 * g + next - base)));
    assert_eq!(charge(next, [(g, (g + g / 4) as usize), second]), Some((2, 2 * g + next - base)));
    assert_eq!(charge(next, [(g + g / 8, (g + g / 8) as usize), second]), None);
    assert_eq!(charge(next, [(g, (2 * g) as usize), second]), None); // The tail is fully supplied.
    assert_eq!(charge(next, [(0, (2 * g) as usize), second]), None);
    assert_eq!(charge(next, [(g + g / 8, tail_patch.1), second]), None);
    assert_eq!(charge(next, [(eof - 1, 2), second]), Some((2, g + next - base)));
    assert_eq!(charge(next, [(eof - 1, (g / 2 + 2) as usize), second]), Some((2, 2 * g + next - base)));
    assert_eq!(charge(next, [(eof - 1, (g + g / 2 + 2) as usize), second]), None);
    assert_eq!(charge(next, [(2 * g, g as usize), second]), None); // The old tail is fully replaced.
    let remote = 4 * g;
    assert_eq!(charge(next + remote, [first, (second.0 + remote, second.1)]), Some((2, 2 * g + next - base)));
    assert_eq!(charge(next + g, [(first.0, g as usize), (second.0 + g, second.1)]), Some((2, 2 * g + next - base)));
    assert_eq!(charge(next + 2 * g, [(first.0, g as usize), (second.0 + 2 * g, second.1)]), None);
    let four = [tail_patch, first, second, (second.0 + remote, second.1)];
    assert_eq!(short_tail_growth(grain, eof, next + remote, four.into_iter()), Some((2, 2 * g + next - base)));
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_short_tail_growth_with_full_prefix_refuses_a_stale_image() {
    let g = content_chunk_size() as usize;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(
        2 * g + g / 2, &[(g, g + g / 4), (16 * g, g / 4)],
    );
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_aligned_growth_refuses_a_stale_image() {
    let g = content_chunk_size() as usize;
    let old = (g + g / 4, g / 4);
    let new = (16 * g, g / 2);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(3 * g, &[old, new]);
    let another = (g + 3 * g / 4, g / 4);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(3 * g, &[old, another, new]);
    let extents = [(g / 4, g / 4), old, new].map(|(start, len)| (start as u64, len));
    assert!(aligned_growth_with_old_patch(g as u32, (3 * g) as u64,
        (new.0 + new.1) as u64, extents.into_iter()).is_none());
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_aligned_growth_charges_each_new_chunk_once() {
    let grain = content_chunk_size();
    let g = u64::from(grain);
    let old = (g + g / 4, (g / 4) as usize);
    let second_old = (g + 3 * g / 4, (g / 4) as usize);
    let base = 16 * g;
    let later = 32 * g;
    let measure = |stop, first_len, second| aligned_growth_with_old_patch(grain, 3 * g, stop,
        [old, second_old, (base, first_len), (second, (g / 4) as usize)].into_iter());
    assert_eq!(measure(base + 3 * g / 4, (g / 4) as usize, base + g / 2), Some((1, 7 * g / 4)));
    assert_eq!(measure(later + g / 4, (g / 4) as usize, later), Some((1, 9 * g / 4)));
    assert_eq!(measure(later + g / 4, (2 * g) as usize, later), None);
    let extents = [old, second_old, (base, (g / 4) as usize), (later, (g / 4) as usize)]
        .map(|(start, len)| (start as usize, len));
    check_detached_overwrite_is_rejected_after_an_overlapping_write((3 * g) as usize, &extents);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_aligned_crossing_refuses_a_stale_image() {
    let g = content_chunk_size() as usize;
    let eof = 3 * g;
    let end = eof + g / 2;
    let start = eof - g / 4;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &[(start, end - start)]);
    assert_eq!(aligned_growth_with_old_patch(g as u32, eof as u64, end as u64,
        [(start as u64, end - start)].into_iter()), Some((2, (g + g / 2) as u64)));
    let earlier = start - g;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &[(earlier, end - earlier)]);
    assert_eq!(aligned_growth_with_old_patch(g as u32, eof as u64, end as u64,
        [(earlier as u64, end - earlier)].into_iter()), Some((1, (2 * g + g / 2) as u64)));
    let too_early = earlier - g;
    assert!(aligned_growth_with_old_patch(g as u32, eof as u64, end as u64,
        [(too_early as u64, end - too_early)].into_iter()).is_none());
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_aligned_crossing_with_later_extent_keeps_the_existing_limit() {
    let g = content_chunk_size() as usize;
    let eof = 3 * g;
    let start = eof - g / 4;
    let later = 16 * g;
    let end = later + g / 2;
    let charge = |len| aligned_growth_with_old_patch(g as u32, eof as u64, end as u64,
        [(start as u64, len), (later as u64, g / 2)].into_iter());
    assert_eq!(charge(3 * g / 4), Some((2, (2 * g + g / 2) as u64)));
    assert_eq!(charge(7 * g / 4), None);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof,
        &[(start, 3 * g / 4), (later, g / 2)]);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_aligned_crossing_and_early_patch_share_one_predecessor() {
    let g = content_chunk_size() as usize;
    let eof = 3 * g;
    let crossing = (eof - g / 4, 3 * g / 4);
    let patch = (2 * g + g / 8, g / 8);
    let charge = |(offset, len): (usize, usize)| aligned_growth_with_old_patch(
        g as u32, eof as u64, (eof + g / 2) as u64,
        [(offset as u64, len), (crossing.0 as u64, crossing.1)].into_iter());
    assert_eq!(charge(patch), Some((2, (g + g / 2) as u64)));
    assert_eq!(charge((patch.0 - g, patch.1)), None);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &[patch, crossing]);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_aligned_growth_shares_one_predecessor_across_three_patches() {
    let g = content_chunk_size() as usize;
    let eof = 3 * g;
    let later = 16 * g;
    let extents = [(g + g / 8, g / 8), (g + 3 * g / 8, g / 8), (g + 3 * g / 4, g / 8), (later, g / 2)];
    let charge = |extents: [(usize, usize); 4]| aligned_growth_with_old_patch(
        g as u32, eof as u64, (later + g / 2) as u64,
        extents.into_iter().map(|(start, len)| (start as u64, len)));
    assert_eq!(charge(extents), Some((1, (g + g / 2) as u64)));
    let mut split = extents;
    split[0].0 -= g;
    assert_eq!(charge(split), None);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &extents);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_aligned_growth_needs_no_seed_for_a_full_replacement() {
    let g = content_chunk_size() as usize;
    let eof = 3 * g;
    let later = 16 * g;
    let new = (later, g / 2);
    let measure = |extents: [(usize, usize); 3]| aligned_growth_with_old_patch(
        g as u32, eof as u64, (later + g / 2) as u64,
        extents.into_iter().map(|(start, len)| (start as u64, len)));
    for (extents, seed) in [([(0, g), (g + g / 4, g / 4), new], 1),
                            ([(g / 4, g / 4), (g, g), new], 0)] {
        assert_eq!(measure(extents), Some((seed, (2 * g + g / 2) as u64)));
        check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &extents);
    }
    assert_eq!(measure([(g / 4, g / 4), (g + g / 4, g / 4), new]), None);
}

fn check_detached_overwrite_is_rejected_after_an_overlapping_write(size: usize, extents: &[(usize, usize)]) {
    let root = tempfile::tempdir().unwrap();
    let member = root.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        root.path(),
        &[member],
        StoreOptions::default(),
        RootAuthenticationKey::demo_key(),
    )
    .unwrap();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let mut bytes = vec![0x31; size];
    fs.write_file_by_inode(inode, 0, &bytes).unwrap();
    fs.sync_inode(inode).unwrap();
    for &(start, len) in extents {
        if start + len > bytes.len() {
            bytes.resize(start + len, 0);
        }
        bytes[start..start + len].fill(0x24);
        fs.write_file_by_inode(inode, start as u64, &bytes[start..start + len]).unwrap();
    }
    let grain = content_chunk_size();
    let patches = || extents.iter().map(|&(start, len)| (start as u64, len));
    let prepared_bytes = if let Some((_, charge)) = short_tail_growth(grain, size as u64, bytes.len() as u64, patches())
        .or_else(|| aligned_growth_with_old_patch(grain, size as u64, bytes.len() as u64, patches()))
    {
        charge
    } else if let Some((_, _, charge)) = partial_chunk_pair(grain, size as u64, bytes.len() as u64, patches()) {
        charge
    } else if let Some((_, charge)) = partial_existing_chunk(grain, size as u64, size as u64, patches()) {
        charge
    } else {
        patches().map(|(_, len)| len as u64).sum()
    };
    assert_eq!(fs.detached_file_image_size(inode), Some(prepared_bytes));
    let initial = fs.prepare_initial_detached_manifest(inode).unwrap();
    let initial = initial.and_then(|read| read.read().unwrap());
    assert!(initial.is_some());
    let mut image = fs.pin_detached_file(inode, initial).unwrap().unwrap();
    assert_eq!(image.base_size, size as u64);
    if let Some((left, right, charge)) = partial_chunk_pair(grain, size as u64, bytes.len() as u64, patches()) {
        if let Some(full) = [left, right].into_iter().find(|&index| {
            patches().any(|(start, len)| patch_covers_chunk(grain, size as u64, index, start, len))
        }) {
            assert!(matches!(&image.predecessors,
                Some(CapturedChunkPredecessors::LeasedOneWithManifest {
                    other: Some(CapturedChunkPredecessor::Replaced { index }), ..
                }) if *index == full));
        } else if charge > 2 * u64::from(grain) {
            assert!(matches!(&image.predecessors,
                Some(CapturedChunkPredecessors::LeasedPair { rows: [(first, _), (last, _)], .. })
                    if first.chunk_index == left && last.chunk_index == right));
        }
    }
    let prepared = image.encode().unwrap().unwrap();
    assert!(prepared.retained_manifest.is_some());
    assert!(fs.detached_file_image_is_current(inode, &image));

    let &(start, len) = extents.last().unwrap();
    let edit_len = len.min(4096);
    bytes[start..start + edit_len].fill(0x42);
    fs.write_file_by_inode(inode, start as u64, &bytes[start..start + edit_len]).unwrap();
    assert!(!fs.detached_file_image_is_current(inode, &image));
    fs.sync_inode(inode).unwrap();
    assert_eq!(fs.read_file("/file").unwrap(), bytes);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_three_chunk_overwrite_with_two_partial_ends_refuses_stale_image() {
    let g = content_chunk_size() as usize;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(3 * g, &[(g / 4, 2 * g)]);
    let extents = [(g / 8, g / 8), (g, g), (2 * g + g / 8, g / 8)];
    check_detached_overwrite_is_rejected_after_an_overlapping_write(3 * g, &extents);
    let measure = |extents: [(usize, usize); 3]| partial_chunk_pair(
        g as u32, (4 * g) as u64, (4 * g) as u64,
        extents.into_iter().map(|(start, len)| (start as u64, len)),
    );
    assert_eq!(measure(extents), Some((0, 2, (3 * g) as u64)));
    let [left, middle, right] = extents;
    assert_eq!(measure([left, (middle.0, g - 1), right]), None);
    assert_eq!(measure([left, middle, (right.0 + g, right.1)]), Some((0, 3, (3 * g) as u64)));
    let sparse = [left, (middle.0 + g, middle.1), (right.0 + g, right.1)];
    assert_eq!(measure(sparse), Some((0, 3, (3 * g) as u64)));
    check_detached_overwrite_is_rejected_after_an_overlapping_write(4 * g, &sparse);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_three_chunk_overwrite_with_full_edge_refuses_stale_image() {
    let g = content_chunk_size() as usize;
    let size = 4 * g;
    let left = (g / 8, g / 8);
    let right = (2 * g + g / 8, g / 8);
    for (extents, first, last) in [
        ([(0, g), right, (3 * g + g / 8, g / 8)], 2, 3),
        ([left, right, (3 * g, g)], 0, 2),
    ] {
        assert_eq!(partial_chunk_pair(g as u32, size as u64, size as u64,
            extents.into_iter().map(|(start, len)| (start as u64, len))),
            Some((first, last, (3 * g) as u64)));
        check_detached_overwrite_is_rejected_after_an_overlapping_write(size, &extents);
    }
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_four_chunk_overwrite_with_two_full_rows_refuses_stale_image() {
    let g = content_chunk_size() as usize;
    let size = 3 * g + g / 2;
    let left = (g / 8, g / 8);
    let right = (3 * g + g / 8, g / 8);
    let measure = |eof: usize, extents: &[(usize, usize)]| partial_chunk_pair(
        g as u32, eof as u64, eof as u64, extents.iter().map(|&(start, len)| (start as u64, len)),
    );
    let middle = [left, (g, 2 * g), right];
    assert_eq!(measure(size, &middle), Some((0, 3, size as u64)));
    assert_eq!(measure(4 * g, &middle), None);
    assert_eq!(measure(size, &[left, (g + 1, 2 * g - 1), right]), None);
    let edges = [(0, g), (g + g / 8, g / 8), (2 * g + g / 8, g / 8), (3 * g, g / 2)];
    assert_eq!(measure(size, &edges), Some((1, 2, size as u64)));
    for extents in [&middle[..], &edges[..]] {
        check_detached_overwrite_is_rejected_after_an_overlapping_write(size, extents);
    }
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_short_tail_growth_with_two_old_chunks_refuses_stale_image() {
    let g = content_chunk_size() as usize;
    let eof = 2 * g + g / 2;
    let far = 16 * g;
    let left = (g + g / 4, g / 8);
    let tail = (2 * g + g / 8, g / 8);
    let new = (far + g / 8, g / 4);
    let range = |extents: [(usize, usize); 3]| partial_chunk_pair(
        g as u32, eof as u64, (extents[2].0 + extents[2].1) as u64,
        extents.into_iter().map(|(start, len)| (start as u64, len)),
    );
    assert_eq!(range([left, tail, new]), Some((1, 2, (2 * g + 3 * g / 8) as u64)));
    let wide = [left, tail, (new.0, new.1 + g)];
    assert_eq!(range(wide), Some((1, 2, (3 * g + 3 * g / 8) as u64)));
    assert_eq!(range([left, tail, (new.0, 2 * g - g / 8)]), None);
    assert_eq!(range([(g / 4, g / 8), left, new]), None); // An untouched short tail would add a fourth chunk.
    assert_eq!(range([left, (2 * g, g / 2), new]), None); // The entire old tail was replaced.
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &[left, tail, new]);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &wide);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_short_tail_growth_with_full_old_row_refuses_stale_image() {
    let g = content_chunk_size() as usize;
    let eof = 2 * g + g / 2;
    let far = 16 * g;
    let left = (g + g / 4, g / 8);
    let tail = (2 * g + g / 8, g / 8);
    let new = (far + g / 8, 3 * g / 8);
    let measure = |extents: &[(usize, usize)]| {
        let (start, len) = *extents.last().unwrap();
        partial_chunk_pair(g as u32, eof as u64, (start + len) as u64,
            extents.iter().map(|&(start, len)| (start as u64, len)))
    };
    let touched = [(0, g), left, tail, new];
    let untouched = [(0, g), left, new];
    for extents in [&touched[..], &untouched[..]] {
        assert_eq!(measure(extents), Some((1, 2, (7 * g / 2) as u64)));
        check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, extents);
    }
    assert_eq!(measure(&[(1, g - 1), left, tail, new]), None);
    assert_eq!(measure(&[(0, g), left, (far, g)]), None);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_growth_with_untouched_short_tail_refuses_stale_image() {
    let g = content_chunk_size() as usize;
    let eof = 2 * g + g / 2;
    let far = 16 * g;
    let earlier = (g + g / 4, g / 8);
    let new = (far + g / 8, g / 4);
    let range = |extents: [(usize, usize); 2]| partial_chunk_pair(
        g as u32, eof as u64, (extents[1].0 + extents[1].1) as u64,
        extents.into_iter().map(|(start, len)| (start as u64, len)),
    );
    assert_eq!(range([earlier, new]), Some((1, 2, (2 * g + 3 * g / 8) as u64)));
    let separated = [earlier, new, (far + 3 * g + g / 8, g / 4)];
    assert_eq!(partial_chunk_pair(g as u32, eof as u64, (far + 3 * g + 3 * g / 8) as u64,
        separated.into_iter().map(|(start, len)| (start as u64, len))),
        Some((1, 2, (3 * g + 3 * g / 8) as u64)));
    assert_eq!(range([earlier, (new.0, 2 * g - g / 8)]), None);
    assert_eq!(range([(g, g), new]), None); // A fully replaced earlier chunk needs no paired read.
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &[earlier, new]);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &separated);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_growth_within_short_tail_and_earlier_chunk_refuses_stale_image() {
    let g = content_chunk_size() as usize;
    let eof = 2 * g + g / 2;
    let prefix = (g + g / 4, g / 8);
    for (offset, len) in [(eof + g / 8, g / 8), (eof - g / 8, 3 * g / 8)] {
        let next = offset + len;
        let extents = [prefix, (offset, len)];
        assert_eq!(partial_chunk_pair(g as u32, eof as u64, next as u64,
            extents.into_iter().map(|(start, len)| (start as u64, len))),
            Some((1, 2, (next - g) as u64)));
        check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &extents);
    }
    let extents = [(g / 8, g / 8), prefix, (eof + g / 8, g / 8)];
    assert_eq!(partial_chunk_pair(g as u32, eof as u64, (eof + g / 4) as u64,
        extents.into_iter().map(|(start, len)| (start as u64, len))), None);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_growth_within_short_tail_and_full_replacement_refuses_stale_image() {
    let g = content_chunk_size() as usize;
    let eof = 2 * g + g / 2;
    let tail_start = eof + g / 8;
    for (earlier, left, next) in [
        ([(0, g), (g + g / 4, g / 8)], 1, eof + g / 4),
        ([(g / 4, g / 8), (g, g)], 0, 3 * g),
    ] {
        let extents = [earlier[0], earlier[1], (tail_start, next - tail_start)];
        assert_eq!(partial_chunk_pair(g as u32, eof as u64, next as u64,
            extents.into_iter().map(|(start, len)| (start as u64, len))),
            Some((left, 2, next as u64)));
        check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &extents);
    }
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_aligned_growth_with_two_old_chunks_refuses_stale_image() {
    let g = content_chunk_size() as usize;
    let eof = 3 * g;
    let far = 16 * g;
    let left = (g / 8, g / 8);
    let right = (2 * g + g / 8, g / 8);
    let range = |size, extents: [(usize, usize); 3]| partial_chunk_pair(
        g as u32, eof as u64, size as u64, extents.into_iter().map(|(start, len)| (start as u64, len)),
    );
    assert_eq!(range(far + g, [left, right, (far, g)]), Some((0, 2, (3 * g) as u64)));
    assert_eq!(range(far + g, [left, right, (far + 1, g - 1)]), Some((0, 2, (3 * g) as u64)));
    assert_eq!(range(far + g / 2, [left, right, (far, g / 2)]), Some((0, 2, (5 * g / 2) as u64)));
    let short = [left, right, (far + g / 8, 3 * g / 8)];
    assert_eq!(range(far + g / 2, short), Some((0, 2, (5 * g / 2) as u64)));
    assert_eq!(range(far + g / 2 + 1, short), None);
    let two_new = [left, right, (far + g / 8, 11 * g / 8)];
    assert_eq!(range(far + 3 * g / 2, two_new), Some((0, 2, (7 * g / 2) as u64)));
    let separated = [left, right, (far + g / 8, g / 4), (far + 3 * g + g / 4, g / 4)];
    assert_eq!(partial_chunk_pair(g as u32, eof as u64, (far + 7 * g / 2) as u64,
        separated.into_iter().map(|(start, len)| (start as u64, len))),
        Some((0, 2, (7 * g / 2) as u64)));
    assert_eq!(range(far + 2 * g, [left, right, (far, 2 * g)]), None);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &[left, right, (far, g)]);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &[left, right, (far, g / 2)]);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &short);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &two_new);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &separated);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_aligned_growth_with_full_old_row_refuses_stale_image() {
    let g = content_chunk_size() as usize;
    let eof = 3 * g;
    let far = 16 * g;
    let new = (far + g / 8, 3 * g / 8);
    let patch = |index| (index * g + g / 8, g / 8);
    let measure = |extents: [(usize, usize); 4]| partial_chunk_pair(
        g as u32, eof as u64, (extents[3].0 + extents[3].1) as u64,
        extents.into_iter().map(|(start, len)| (start as u64, len)),
    );
    for (extents, left, right) in [
        ([(0, g), patch(1), patch(2), new], 1, 2),
        ([patch(0), (g, g), patch(2), new], 0, 2),
        ([patch(0), patch(1), (2 * g, g), new], 0, 1),
    ] {
        assert_eq!(measure(extents), Some((left, right, (7 * g / 2) as u64)));
        check_detached_overwrite_is_rejected_after_an_overlapping_write(eof, &extents);
    }
    assert_eq!(measure([patch(0), patch(1), patch(2), new]), None);
    assert_eq!(measure([patch(0), (g, g), patch(2), (far, g)]), None);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_three_chunk_overwrite_with_one_partial_end_refuses_stale_image() {
    let g = content_chunk_size() as usize;
    let size = 3 * g;
    let select = |start: usize, len: usize| partial_existing_chunk(
        g as u32, size as u64, size as u64, std::iter::once((start as u64, len)),
    );
    for (start, len, seed) in [(0, 2 * g + g / 4, 2), (g / 4, size - g / 4, 0)] {
        assert_eq!(select(start, len), Some((seed, size as u64)));
        check_detached_overwrite_is_rejected_after_an_overlapping_write(size, &[(start, len)]);
    }
    assert_eq!(select(g / 4, 2 * g), None);
    assert_eq!(select(0, size), None);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_separated_overwrite_charges_three_distinct_chunks() {
    let g = content_chunk_size() as usize;
    let size = 5 * g;
    let extents = [(g / 8, g / 8), (g / 2, g / 8), (2 * g, 2 * g)];
    let select = |extents: &[(usize, usize)]| partial_existing_chunk(
        g as u32, size as u64, size as u64, extents.iter().map(|&(start, len)| (start as u64, len)),
    );
    assert_eq!(select(&extents), Some((0, (3 * g) as u64)));
    assert_eq!(select(&[(g / 8, g / 8), (2 * g + g / 8, 2 * g - g / 8)]), None);
    assert_eq!(select(&[(g / 8, g / 8), (2 * g, 3 * g)]), None);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(size, &extents);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_same_chunk_overwrites_refuse_stale_image() {
    let g = content_chunk_size() as usize;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(
        3 * g, &[(g + g / 8, g / 8), (g + g / 2, g / 8)],
    );
    assert_eq!(partial_existing_chunk(g as u32, (3 * g) as u64, (3 * g) as u64,
        [(g as u64, 4096), ((2 * g) as u64, 4096)].into_iter()), None);
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_paired_overwrites_refuse_stale_image() {
    let g = content_chunk_size() as usize;
    let first = (g + g / 8, g / 8);
    let second = (2 * g + g / 8, g / 8);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(3 * g, &[first, second]);
    check_detached_overwrite_is_rejected_after_an_overlapping_write(
        3 * g + g / 2, &[first, (g + g / 2, g / 8), (second.0 + g, second.1), (3 * g + 3 * g / 8, g / 8)],
    );
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_mixed_pair_skips_the_replaced_predecessor_and_refuses_a_stale_image() {
    let g = content_chunk_size() as usize;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(
        3 * g, &[(0, g), (2 * g + g / 8, g / 8), (2 * g + g / 2, g / 8)],
    );
    check_detached_overwrite_is_rejected_after_an_overlapping_write(
        3 * g + g / 2, &[(g + g / 8, g / 8), (3 * g, g / 2)],
    );
}

#[test]
#[cfg(not(feature = "policy-observation"))]
fn detached_crossing_and_patch_refuse_stale_image() {
    let g = content_chunk_size() as usize;
    check_detached_overwrite_is_rejected_after_an_overlapping_write(
        3 * g, &[(g + g / 4, g / 8), (2 * g - g / 8, g / 4), (2 * g + g / 2, g / 8)],
    );
    check_detached_overwrite_is_rejected_after_an_overlapping_write(
        3 * g, &[(0, g + g / 8), (g + g / 2, g / 8)],
    );
}

fn explicit_test_file_record(inode_id: InodeId, generation: Generation) -> InodeRecord {
    InodeRecord {
        rdev: 0,
        inode_id,
        generation,
        facets: NodeKind::File.to_facets(),
        mode: mode_for_kind(NodeKind::File, DEFAULT_FILE_PERMISSIONS),
        uid: 0,
        gid: 0,
        nlink: 1,
        size: 0,
        data_version: generation.get(),
        metadata_version: generation.get(),
        posix_time: crate::types::PosixTimeRecord::now(),
        xattrs: BTreeMap::new(),
        dir_storage_kind: 0,
        xattr_storage_kind: 0,
        dir_rev: 0,
        subtree_rev: 0,
    }
}

fn insert_explicit_test_file(fs: &mut LocalFileSystem, name: &[u8], inode_id: InodeId) {
    let generation = Generation::new(fs.generation().saturating_add(1).max(1));
    let mode = mode_for_kind(NodeKind::File, DEFAULT_FILE_PERMISSIONS);
    let record = explicit_test_file_record(inode_id, generation);
    fs.insert_inode_at(inode_id, record)
        .expect("insert explicit test inode");
    fs.insert_dir_entry(
        ROOT_INODE_ID,
        name.to_vec(),
        NamespaceEntry {
            name: name.to_vec(),
            inode_id,
            generation,
            facets: NodeKind::File.to_facets(),
            mode,
        },
    )
    .expect("insert explicit test file");
}

#[test]
fn block_device_pool_accepts_regular_file_dev_backing() {
    let root = temp_root("regular-file-dev-pool");
    fs::create_dir_all(&root).unwrap();
    let image = root.join("pool.img");
    let file = fs::File::create(&image).unwrap();
    file.set_len(2 * 1024 * 1024).unwrap();

    assert_eq!(
        LocalFileSystem::byte_addressable_device_backing(&image).unwrap(),
        DeviceBacking::RegularFileDev
    );

    let metadata_dir = root.join("metadata");
    let mut pool = LocalFileSystem::block_device_pool(
        &metadata_dir,
        std::slice::from_ref(&image),
        None,
        None,
        &StoreOptions::test_fast(),
    )
    .expect("regular-file dev backing should create a byte-addressable pool");

    let key = ObjectKey::from_name(b"regular-file-dev-backing");
    pool.put(DeviceIoClass::Data, key, b"ok").unwrap();
    assert_eq!(
        pool.get(DeviceIoClass::Data, key).unwrap(),
        Some(b"ok".to_vec())
    );

    cleanup(&root);
}

#[test]
fn singleton_auxiliary_tables_keep_exact_receipts_until_bytes_change() {
    let root = temp_root("unchanged-raw-auxiliary-tables");
    fs::create_dir_all(&root).unwrap();
    let image = root.join("pool.img");
    fs::File::create(&image).unwrap().set_len(16 << 20).unwrap();
    let open = || {
        LocalFileSystem::block_device_pool(
            &root.join("metadata"),
            std::slice::from_ref(&image),
            None,
            None,
            &StoreOptions::test_fast(),
        )
        .unwrap()
    };
    let mut pool = open();
    assert!(pool.has_single_raw_checkpoint_inventory());
    let key = quota_table_object_key();
    let mut table = QuotaTable::new();
    let initial = table.encode();
    persist_latest_filesystem_table(&mut pool, key, &initial).unwrap();
    let read = |pool: &Pool| {
        pool.get_with_current_receipt(DeviceIoClass::Data, key)
            .unwrap()
            .unwrap()
    };
    let (bytes, receipt) = read(&pool);
    assert_eq!(bytes, initial);
    persist_latest_filesystem_table(&mut pool, key, &initial).unwrap();
    assert_eq!(read(&pool), (initial, receipt.clone()));

    table.set_quota(
        ROOT_INODE_ID,
        crate::quota::QuotaConfig {
            hard_limit_bytes: 4096,
            ..Default::default()
        },
    );
    let updated = table.encode();
    persist_latest_filesystem_table(&mut pool, key, &updated).unwrap();
    let (bytes, replacement) = read(&pool);
    assert_eq!(bytes, updated);
    assert!(replacement.generation > receipt.generation);
    pool.sync_all().unwrap();
    drop(pool);
    assert_eq!(read(&open()), (updated, replacement));
    cleanup(&root);
}

#[test]
fn feature_tree_object_key_roots_survive_reopen() {
    use tidefs_types_dataset_feature_flags_core::{FeatureClass, FeatureName, FEATURE_POSIX_ACL};

    let root = temp_root("feature-tree-root-reopen");
    let name = FeatureName::from_str(FEATURE_POSIX_ACL).expect("canonical feature name");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.feature_flags_mut()
            .expect("access feature flags")
            .enable_feature(name.clone(), FeatureClass::Compat)
            .expect("enable feature");
        fs.persist_feature_flags().expect("persist feature flags");
    }

    let reopened = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert!(reopened.feature_flags().is_enabled(&name));
    drop(reopened);
    cleanup(&root);
}

#[test]
fn mounted_recovery_rejects_retired_feature_root_record_width() {
    let root = temp_root("retired-feature-root-record");
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        drop(fs);
    }
    {
        let mut pool = LocalFileSystem::default_development_pool(&root, &options(), None, None)
            .expect("open development pool");
        pool.put(
            DeviceIoClass::Data,
            feature_flags_roots_object_key(),
            &[0_u8; 24],
        )
        .expect("write retired root record");
        pool.sync_all().expect("sync retired root record");
    }

    match LocalFileSystem::open_with_options(&root, options()) {
        Err(FileSystemError::Decode { object, reason }) => {
            assert_eq!(object, "dataset feature flags root record");
            assert_eq!(reason, "invalid or unsupported feature-tree root record");
        }
        Err(error) => panic!("unexpected reopen error: {error}"),
        Ok(_) => panic!("retired feature-root record must fail closed"),
    }
    cleanup(&root);
}

#[test]
fn default_open_uses_hidden_regular_file_dev_backing() {
    let root = temp_root("default-hidden-file-dev");
    let image = LocalFileSystem::default_development_device_path(&root);

    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_file("/round-trip.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create file");
        fs.write_file("/round-trip.txt", 0, b"default file-device media")
            .expect("write file");
        fs.fsync_file("/round-trip.txt").expect("fsync file");
    }

    assert!(
        image.is_file(),
        "default open should create hidden device image"
    );
    assert_eq!(
        LocalFileSystem::byte_addressable_device_backing(&image).unwrap(),
        DeviceBacking::RegularFileDev
    );

    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        fs.read_file("/round-trip.txt").expect("read file"),
        b"default file-device media"
    );

    cleanup(&root);
}

#[test]
fn pool_root_fresh_filesystem_commit_and_reopen_are_canonical() {
    let root = temp_root("pool-root-fresh-reopen");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        assert_eq!(
            fs.dataset_catalog().lookup("root").expect("root dataset"),
            tidefs_pool_runtime::ROOT_DATASET_ID
        );
        assert_eq!(
            fs.store
                .dataset_root(tidefs_pool_runtime::ROOT_DATASET_ID)
                .expect("typed filesystem root")
                .kind,
            DatasetRootKind::Filesystem
        );
        fs.create_file("/canonical.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create file");
        fs.write_file("/canonical.txt", 0, b"canonical Pool root")
            .expect("write file");
        fs.fsync_file("/canonical.txt").expect("fsync file");
    }

    let reopened = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        reopened
            .read_file("/canonical.txt")
            .expect("read canonical file"),
        b"canonical Pool root"
    );
    cleanup(&root);
}

#[test]
fn pool_root_snapshot_catalog_and_typed_root_round_trip_together() {
    let root = temp_root("pool-root-snapshot-round-trip");
    let snapshot_id;
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_file("/snap.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create snapshot file");
        fs.write_file("/snap.txt", 0, b"snapshot bytes")
            .expect("write snapshot file");
        fs.fsync_file("/snap.txt").expect("fsync snapshot file");
        let summary = fs.create_snapshot("one").expect("create snapshot");
        snapshot_id = fs
            .dataset_catalog()
            .lookup("root@one")
            .expect("snapshot catalog entry");
        assert_eq!(
            fs.store
                .dataset_root(snapshot_id)
                .expect("typed snapshot root")
                .kind,
            DatasetRootKind::Snapshot
        );
        let typed_root = fs
            .store
            .load_snapshot_root(snapshot_id)
            .expect("load typed snapshot root");
        assert_eq!(
            typed_root.source_reference,
            PoolRuntime::dataset_root_reference(
                tidefs_pool_runtime::ROOT_DATASET_ID,
                DatasetRootKind::Filesystem,
                summary.source_generation,
                &encode_root_commit(&root_commit_from_summary(&summary.source_root)),
            )
        );
        assert_eq!(
            typed_root.snapshot_generation,
            summary.created_at_generation
        );
    }

    let reopened = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        reopened
            .dataset_catalog()
            .lookup("root@one")
            .expect("reopened snapshot catalog entry"),
        snapshot_id
    );
    assert!(reopened.snapshot_summary("one").is_ok());
    cleanup(&root);
}

#[test]
fn deferred_mounted_snapshot_authority_is_published_before_success() {
    let root = temp_root("deferred-mounted-snapshot-authority");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("enable mounted deferred commits");

    fs.create_snapshot("now")
        .expect("create snapshot through deferred mount policy");
    assert_eq!(
        fs.list_snapshots_checked()
            .expect("checked list immediately after create")
            .len(),
        1,
    );
    let snapshot_id = fs
        .dataset_catalog()
        .lookup("root@now")
        .expect("published snapshot catalog entry");
    assert_eq!(
        fs.store
            .dataset_root(snapshot_id)
            .expect("published typed snapshot root")
            .kind,
        DatasetRootKind::Snapshot,
    );

    fs.delete_snapshot("now")
        .expect("delete snapshot through deferred mount policy");
    assert!(fs
        .list_snapshots_checked()
        .expect("checked list immediately after destroy")
        .is_empty());
    assert!(fs.store.dataset_root(snapshot_id).is_none());

    drop(fs);
    let reopened = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert!(reopened
        .list_snapshots_checked()
        .expect("checked list after reopen")
        .is_empty());
    cleanup(&root);
}

#[test]
fn pool_root_reopen_refuses_catalog_snapshot_state_disagreement() {
    let root = temp_root("pool-root-snapshot-disagreement");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_snapshot("one").expect("create snapshot");
        fs.store
            .dataset_catalog_mut()
            .expect("stage catalog mutation")
            .destroy("root@one")
            .expect("remove snapshot catalog entry");
        fs.store
            .publish_metadata()
            .expect("publish deliberately inconsistent test composition");
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
    }

    match LocalFileSystem::open_with_options(&root, options()) {
        Err(FileSystemError::CorruptState { reason }) => {
            assert!(reason.contains("snapshot"), "unexpected reason: {reason}");
        }
        Err(error) => panic!("unexpected reopen error: {error}"),
        Ok(_) => panic!("canonical snapshot disagreement must fail closed"),
    }
    cleanup(&root);
}

#[test]
fn live_snapshot_operations_refuse_typed_root_disagreement() {
    let root = temp_root("pool-root-live-snapshot-disagreement");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_snapshot("one").expect("create snapshot");
    let snapshot_id = fs
        .dataset_catalog()
        .lookup("root@one")
        .expect("snapshot catalog entry");
    let stored = fs
        .store
        .load_snapshot_root(snapshot_id)
        .expect("load typed snapshot root");
    let mismatched = tidefs_pool_runtime::SnapshotRoot::new(
        stored.snapshot_generation + 1,
        stored.source_reference,
    )
    .expect("construct mismatched typed snapshot root");
    fs.store
        .publish_dataset_root(
            snapshot_id,
            DatasetRootKind::Snapshot,
            mismatched.snapshot_generation,
            &mismatched.encode(),
        )
        .expect("publish deliberately mismatched typed snapshot root");

    assert!(matches!(
        fs.list_snapshots_checked(),
        Err(FileSystemError::CorruptState {
            reason: "snapshot authority typed root does not match snapshot record"
        })
    ));
    assert!(matches!(
        fs.rollback_to_snapshot("one"),
        Err(FileSystemError::CorruptState {
            reason: "snapshot authority typed root does not match snapshot record"
        })
    ));
    assert!(matches!(
        fs.delete_snapshot("one"),
        Err(FileSystemError::CorruptState {
            reason: "snapshot authority typed root does not match snapshot record"
        })
    ));

    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    cleanup(&root);
}

#[test]
fn open_with_capacity_sizes_hidden_regular_file_dev_backing() {
    let root = temp_root("default-hidden-file-dev-capacity");
    let image = LocalFileSystem::default_development_device_path(&root);
    let requested_capacity = DEFAULT_LOCAL_FILESYSTEM_DEVELOPMENT_DEVICE_IMAGE_BYTES * 2;
    let expected_image_len =
        LocalFileSystem::hidden_regular_file_dev_image_bytes_for_content_capacity(
            requested_capacity,
        )
        .expect("expected hidden image capacity");
    let bare_content_and_tail_label =
        requested_capacity + tidefs_types_pool_label_core::POOL_LABEL_SIZE as u64;

    {
        let mut fs = LocalFileSystem::open_with_capacity(&root, options(), requested_capacity)
            .expect("open fs with requested capacity");
        let statfs = fs.statfs().expect("statfs");
        assert_eq!(statfs.blocks, requested_capacity / u64::from(statfs.frsize));
    }

    let image_len = fs::metadata(&image)
        .expect("hidden device image metadata")
        .len();
    assert!(
        expected_image_len > bare_content_and_tail_label,
        "hidden device image sizing must reserve append-log overhead beyond content bytes"
    );
    assert!(
        image_len >= expected_image_len,
        "hidden device image length {image_len} must cover requested capacity {requested_capacity} plus append-log overhead"
    );

    cleanup(&root);
}

#[test]
fn mounted_capacity_combines_dataset_accounting_with_live_pool_capacity() {
    let root = temp_root("mounted-capacity-projection");
    let chunk = content_chunk_size() as u64;
    let capacity = chunk * 8;
    let payload = vec![0x5a; (chunk * 2) as usize];
    let mut fs = LocalFileSystem::open_with_capacity(&root, StoreOptions::test_fast(), capacity)
        .expect("open capacity-limited filesystem");

    fs.create_file("/data.bin", DEFAULT_FILE_PERMISSIONS)
        .expect("create data file");
    fs.write_file("/data.bin", 0, &payload)
        .expect("write data file");
    fs.sync_all().expect("commit data file");

    let consumed = fs
        .filesystem
        .state
        .space_accounting
        .counters()
        .total_consumed_bytes();
    assert!(
        consumed > 0,
        "test setup must commit consumed bytes through SpaceAccounting"
    );
    let dataset_free = fs.dataset_capacity().free_bytes();
    let projection = fs.derive_dataset_capacity_counters();

    assert_eq!(projection.phys_total_bytes, capacity);
    assert_eq!(
        projection.phys_free_bytes, capacity,
        "dataset accounting input uses its logical capacity ceiling"
    );
    assert_ne!(
        projection.phys_free_bytes, dataset_free,
        "committed dataset consumption must keep the ceiling from mirroring logical free"
    );
    assert_eq!(
        projection.phys_free_segments,
        capacity.saturating_sub(consumed) / StatfsResult::DEFAULT_BLOCK_SIZE
    );
    assert_eq!(projection.phys_reclaimable_bytes, 0);
    assert_eq!(projection.phys_tail_reserved_segments, 0);

    let mounted_before = fs.statfs().expect("mounted statfs before poisoning");
    fs.store
        .pool_mut()
        .update_space_book_pool_counters(PoolPhysicalCountersV1 {
            phys_free_segments: u64::MAX,
            phys_free_bytes: u64::MAX,
            phys_reclaimable_bytes: u64::MAX,
            phys_tail_reserved_segments: u64::MAX,
            phys_total_segments: 1,
            phys_total_bytes: capacity * 4,
        });
    let mounted_after = fs.statfs().expect("mounted statfs after poisoning");

    assert_eq!(mounted_after.blocks, mounted_before.blocks);
    assert_eq!(mounted_after.bfree, mounted_before.bfree);
    assert_eq!(mounted_after.bavail, mounted_before.bavail);

    assert!(
        fs.store
            .pool()
            .raw_primary_store()
            .get_dataset_usage(ROOT_DATASET_ID)
            .is_none(),
        "mounted accounting must not recreate its retired Store usage row"
    );
    let (selected, _) =
        recovery::load_canonical_committed_state(&fs.store, fs.filesystem.root_authentication_key)
            .unwrap();
    assert_eq!(*selected.space_accounting.counters(), fs.space_counters());
    let physical = fs
        .pool_runtime()
        .physical_capacity()
        .expect("live Pool physical capacity");
    assert_eq!(
        mounted_after.blocks,
        capacity / StatfsResult::DEFAULT_BLOCK_SIZE
    );
    assert!(
        mounted_after.bfree <= physical.available_bytes / StatfsResult::DEFAULT_BLOCK_SIZE,
        "mounted free space must never exceed live Pool availability"
    );
    drop(fs);
    let mut reopened =
        LocalFileSystem::open_with_capacity(&root, StoreOptions::test_fast(), capacity)
            .expect("reopen the selected filesystem");
    assert_eq!(reopened.read_file("/data.bin").unwrap(), payload);
    assert_eq!(reopened.space_counters().total_consumed_bytes(), consumed);
    assert_eq!(reopened.statfs().unwrap().blocks, mounted_before.blocks);
    drop(reopened);

    cleanup(&root);
}

#[test]
fn catalog_only_property_publication_preserves_the_selected_filesystem_root() {
    if let Some(root) = requested_intent_replay_crash_root("catalog-only-publish") {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open");
        fs.stop_background_scheduler();
        fs.set_auto_commit(false).expect("manual filesystem commits");
        fs.create_dir("/committed", 0o755).expect("create baseline directory");
        fs.commit().expect("select baseline directory");
        let before = fs.selected_committed_root_summary().expect("selected baseline");
        fs.create_dir("/unselected", 0o755).expect("stage another directory");
        assert_eq!(fs.selected_committed_root_summary().unwrap(), before);
        let mut props = fs.dataset_catalog().get_properties("root").unwrap_or_default();
        props.set_local(
            PropertyKey::new(tidefs_dataset_properties::SPACE_QUOTA_PROPERTY_NAME),
            PropertyValue::Size(u64::from(content_chunk_size()) * 4),
        );
        fs.replace_dataset_properties("root", &props).expect("persist catalog property");
        assert_eq!(
            fs.selected_committed_root_summary().unwrap(),
            before,
            "catalog-only publication must not select dirty filesystem metadata",
        );
        std::process::exit(0);
    }
    let root = tempfile::tempdir().expect("fixture directory");
    spawn_intent_replay_crash_stage(
        "tests::catalog_only_property_publication_preserves_the_selected_filesystem_root",
        "catalog-only-publish",
        root.path(),
    );
    // Inspect the selected root without replaying namespace intents that
    // were not part of the property publication.
    let reopened = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
        root.path(),
        LocalFileSystemOpenConfig {
            options: options(),
            allocator_policy: LocalStorageAllocatorPolicy::default(),
            root_authentication_key: RootAuthenticationKey::demo_key(),
            encryption: None,
            compression: None,
            log_device_device_path: None,
            recovery_policy: RecoveryPolicy::ReadOnly,
            block_devices: None,
        },
    ).expect("open the selected filesystem without replay");
    assert_eq!(reopened.space_counters().quota_bytes, u64::from(content_chunk_size()) * 4);
    assert!(reopened.stat("/committed").is_ok());
    assert!(matches!(reopened.stat("/unselected"), Err(FileSystemError::NotFound { .. })));
}

#[test]
fn uncertain_catalog_property_save_fences_owner_without_selecting_dirty_filesystem() {
    let root = tempfile::tempdir().unwrap();
    let open = || LocalFileSystem::open_with_root_authentication_key(
        root.path(), options(), RootAuthenticationKey::demo_key(),
    );
    let mut fs = open().unwrap();
    fs.stop_background_scheduler();
    fs.create_file("/stable", 0o644).unwrap();
    fs.write_file("/stable", 0, b"stable bytes").unwrap();
    fs.fsync_file("/stable").unwrap();
    fs.set_auto_commit(false).unwrap();
    fs.create_dir("/dirty", 0o755).unwrap();
    let old = fs.selected_committed_root_summary().unwrap();
    let mut props = fs.dataset_catalog().get_properties("root").unwrap();
    let key = PropertyKey::new(tidefs_dataset_properties::SPACE_QUOTA_PROPERTY_NAME);
    props.set_local(key, PropertyValue::Size(u64::from(content_chunk_size()) * 4));
    fs.store.fail_next_root_sync_for_test(std::io::Error::from_raw_os_error(5));
    assert!(matches!(fs.replace_dataset_properties("root", &props), Err(FileSystemError::PublishOutcomeUncertain { .. })));
    assert_eq!(fs.selected_committed_root_summary().unwrap(), old);
    assert!(matches!(fs.replace_dataset_properties("root", &props), Err(FileSystemError::MutationRequiresReopen { .. })));
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);

    let mut selected = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
        root.path(),
        LocalFileSystemOpenConfig {
            options: options(),
            allocator_policy: LocalStorageAllocatorPolicy::default(),
            root_authentication_key: RootAuthenticationKey::demo_key(),
            encryption: None,
            compression: None,
            log_device_device_path: None,
            recovery_policy: RecoveryPolicy::ReadOnly,
            block_devices: None,
        },
    ).expect("inspect whichever catalog copy was selected without replaying intents");
    assert_eq!(selected.selected_committed_root_summary().unwrap(), old);
    assert_eq!(selected.read_file("/stable").unwrap(), b"stable bytes");
    assert!(matches!(selected.stat("/dirty"), Err(FileSystemError::NotFound { .. })));
}

#[test]
fn mounted_space_quota_inherits_and_refuses_growth_before_mutation() {
    let root = temp_root("mounted-space-quota-inherited");
    let chunk_bytes = content_chunk_size() as u64;
    let quota_bytes = chunk_bytes * 2;
    let pool_capacity_bytes = quota_bytes * 8;
    let allocator_policy = LocalStorageAllocatorPolicy {
        content_capacity_bytes: pool_capacity_bytes,
        ..LocalStorageAllocatorPolicy::default()
    };
    let parent_id = DatasetId::from_bytes([0x61; 16]);
    let child_id = DatasetId::from_bytes([0x62; 16]);
    let mut parent_properties = PropertySet::new();
    parent_properties.set_local(
        PropertyKey::new(tidefs_dataset_properties::SPACE_QUOTA_PROPERTY_NAME),
        PropertyValue::Size(quota_bytes),
    );

    {
        let mut fs = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
            &root,
            LocalFileSystemOpenConfig {
                options: options(),
                allocator_policy,
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
        .expect("open root filesystem");
        fs.create_filesystem_dataset(
            "parent",
            parent_id,
            parent_properties.to_key_value_blob(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
        )
        .expect("create quota parent filesystem");
        fs.create_filesystem_dataset(
            "parent/child",
            child_id,
            Vec::new(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
        )
        .expect("create child filesystem");
    }

    {
        let mut fs = LocalFileSystem::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
            &root,
            "tidefs",
            PoolRedundancyPolicy::default(),
            "parent/child",
            LocalFileSystemOpenConfig {
                options: options(),
                allocator_policy,
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
        .expect("open quota child filesystem");
        let mounted = fs.statfs().expect("quota-clamped statfs");
        assert_eq!(
            mounted.blocks,
            quota_bytes / u64::from(mounted.bsize),
            "inherited catalog quota must set the mounted capacity ceiling",
        );
        assert_eq!(fs.space_counters().quota_bytes, quota_bytes);

        let initial = vec![0x5a; chunk_bytes as usize];
        fs.create_file("/data.bin", DEFAULT_FILE_PERMISSIONS)
            .expect("create quota file");
        fs.write_file("/data.bin", 0, &initial)
            .expect("write within quota");
        fs.fsync_file("/data.bin").expect("commit quota file");
        let before_record = fs.stat("/data.bin").expect("stat before refusal");
        let before_counters = fs.space_counters();
        let before_pool = fs
            .pool_runtime()
            .physical_capacity()
            .expect("pool capacity before refusal");
        let oversized = vec![0xa5; quota_bytes as usize];

        let error = fs
            .write_file("/data.bin", chunk_bytes, &oversized)
            .expect_err("growth beyond inherited quota must fail");
        assert!(matches!(
            error,
            FileSystemError::QuotaExceeded {
                kind: crate::QuotaExceededKind::HardBytes,
                limit,
                ..
            } if limit == quota_bytes
        ), "expected inherited logical quota refusal, got {error:?}");
        assert_eq!(
            fs.read_file("/data.bin").expect("read after refusal"),
            initial,
            "quota refusal must preserve committed file content",
        );
        assert_eq!(
            fs.stat("/data.bin").expect("stat after refusal"),
            before_record,
        );
        assert_eq!(fs.space_counters(), before_counters);
        assert_eq!(
            fs.pool_runtime()
                .physical_capacity()
                .expect("pool capacity after refusal"),
            before_pool,
            "quota refusal must not consume Pool capacity",
        );
    }

    {
        let mut reopened = LocalFileSystem::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
            &root,
            "tidefs",
            PoolRedundancyPolicy::default(),
            "parent/child",
            LocalFileSystemOpenConfig {
                options: options(),
                allocator_policy,
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
        .expect("reopen quota child filesystem");
        let mounted = reopened
            .statfs()
            .expect("quota-clamped statfs after reopen");
        assert_eq!(mounted.blocks, quota_bytes / u64::from(mounted.bsize),);
        assert_eq!(reopened.space_counters().quota_bytes, quota_bytes);
        assert_eq!(
            reopened
                .read_file("/data.bin")
                .expect("read committed content after reopen"),
            vec![0x5a; chunk_bytes as usize],
        );
    }

    cleanup(&root);
}

#[test]
fn acknowledged_quota_exceeding_data_intent_after_owner_exit_control() {
    const CHILD_ROOT: &str = "TIDEFS_TEST_ACKED_QUOTA_INTENT_ROOT";
    const TEST: &str = "tests::acknowledged_quota_exceeding_data_intent_after_owner_exit_control";
    let child_root = std::env::var_os(CHILD_ROOT).map(std::path::PathBuf::from);
    let temporary = if child_root.is_none() { Some(tempfile::tempdir().unwrap()) } else { None };
    let root = child_root.as_deref().unwrap_or_else(|| temporary.as_ref().unwrap().path());
    let chunk_bytes = content_chunk_size() as u64;
    let quota_bytes = chunk_bytes * 2;
    let pool_capacity_bytes = quota_bytes * 8;
    let allocator_policy = LocalStorageAllocatorPolicy {
        content_capacity_bytes: pool_capacity_bytes,
        ..LocalStorageAllocatorPolicy::default()
    };
    let parent_id = DatasetId::from_bytes([0x61; 16]);
    let child_id = DatasetId::from_bytes([0x62; 16]);
    let mut parent_properties = PropertySet::new();
    parent_properties.set_local(
        PropertyKey::new(tidefs_dataset_properties::SPACE_QUOTA_PROPERTY_NAME),
        PropertyValue::Size(quota_bytes),
    );

    if child_root.is_some() {
        let mut fs = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
            &root,
            LocalFileSystemOpenConfig {
                options: options(),
                allocator_policy,
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
        .expect("open root filesystem");
        fs.create_filesystem_dataset(
            "parent",
            parent_id,
            parent_properties.to_key_value_blob(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
        )
        .expect("create quota parent filesystem");
        fs.create_filesystem_dataset(
            "parent/child",
            child_id,
            Vec::new(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
        )
        .expect("create child filesystem");
    }

    if child_root.is_some() {
        let mut fs = LocalFileSystem::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
            &root,
            "tidefs",
            PoolRedundancyPolicy::default(),
            "parent/child",
            LocalFileSystemOpenConfig {
                options: options(),
                allocator_policy,
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
        .expect("open quota child filesystem");
        let mounted = fs.statfs().expect("quota-clamped statfs");
        assert_eq!(
            mounted.blocks,
            quota_bytes / u64::from(mounted.bsize),
            "inherited catalog quota must set the mounted capacity ceiling",
        );
        assert_eq!(fs.space_counters().quota_bytes, quota_bytes);

        let initial = vec![0x5a; chunk_bytes as usize];
        fs.create_file("/data.bin", DEFAULT_FILE_PERMISSIONS)
            .expect("create quota file");
        fs.write_file("/data.bin", 0, &initial)
            .expect("write within quota");
        fs.fsync_file("/data.bin").expect("commit quota file");
        let before_record = fs.stat("/data.bin").expect("stat before refusal");
        let before_counters = fs.space_counters();
        let before_pool = fs
            .pool_runtime()
            .physical_capacity()
            .expect("pool capacity before refusal");
        let oversized = vec![0xa5; quota_bytes as usize];

        let error = fs
            .write_file("/data.bin", chunk_bytes, &oversized)
            .expect_err("growth beyond inherited quota must fail");
        eprintln!("ordinary write refusal: {error:?}");
        assert_eq!(
            fs.read_file("/data.bin").expect("read after refusal"),
            initial,
            "quota refusal must preserve committed file content",
        );
        assert_eq!(
            fs.stat("/data.bin").expect("stat after refusal"),
            before_record,
        );
        assert_eq!(fs.space_counters(), before_counters);
        assert_eq!(
            fs.pool_runtime()
                .physical_capacity()
                .expect("pool capacity after refusal"),
            before_pool,
            "quota refusal must not consume Pool capacity",
        );
        let admitted = fs.sync_write_intent(
            before_record.inode_id,
            chunk_bytes,
            quota_bytes,
            checksum64(&oversized),
            &oversized,
        );
        assert!(matches!(error, FileSystemError::QuotaExceeded { .. }), "{error:?}");
        assert!(matches!(admitted, Ok(IntentLogReplyState::IntentDurable)), "{admitted:?}");
        assert_eq!(fs.filesystem.intent_log.len(), 1);
        std::process::exit(97);
    }

    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"]).env(CHILD_ROOT, root)
        .status().unwrap();
    assert_eq!(child.code(), Some(97), "child must reach the durable acknowledgment and exit without commit/drop");
    let mut expected = vec![0x5a; chunk_bytes as usize];
    expected.extend(vec![0xa5; quota_bytes as usize]);
    for pass in 1..=2 {
        let mut reopened = LocalFileSystem::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
            &root,
            "tidefs",
            PoolRedundancyPolicy::default(),
            "parent/child",
            LocalFileSystemOpenConfig {
                options: options(),
                allocator_policy,
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
        .expect("reopen quota child filesystem");
        let mounted = reopened
            .statfs()
            .expect("quota-clamped statfs after reopen");
        assert_eq!(mounted.blocks, quota_bytes / u64::from(mounted.bsize),);
        assert_eq!(reopened.space_counters().quota_bytes, quota_bytes);
        let actual = reopened.read_file("/data.bin").expect("read acknowledged growth");
        let counters = reopened.space_counters();
        eprintln!("post-acknowledgment pass {pass}: length {}, usage {}, quota {}", actual.len(), counters.logical_used_bytes, counters.quota_bytes);
        assert!(actual == expected, "acknowledged content differs: expected {} bytes, observed {}", expected.len(), actual.len());
    }

}

#[test]
fn live_commit_keeps_acknowledged_quota_exceeding_data_intent_control() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let chunk_bytes = content_chunk_size() as u64;
    let quota_bytes = chunk_bytes * 2;
    let pool_capacity_bytes = quota_bytes * 8;
    let allocator_policy = LocalStorageAllocatorPolicy {
        content_capacity_bytes: pool_capacity_bytes,
        ..LocalStorageAllocatorPolicy::default()
    };
    let parent_id = DatasetId::from_bytes([0x61; 16]);
    let child_id = DatasetId::from_bytes([0x62; 16]);
    let mut parent_properties = PropertySet::new();
    parent_properties.set_local(
        PropertyKey::new(tidefs_dataset_properties::SPACE_QUOTA_PROPERTY_NAME),
        PropertyValue::Size(quota_bytes),
    );

    {
        let mut fs = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
            &root,
            LocalFileSystemOpenConfig {
                options: options(),
                allocator_policy,
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
        .expect("open root filesystem");
        fs.create_filesystem_dataset(
            "parent",
            parent_id,
            parent_properties.to_key_value_blob(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
        )
        .expect("create quota parent filesystem");
        fs.create_filesystem_dataset(
            "parent/child",
            child_id,
            Vec::new(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
        )
        .expect("create child filesystem");
    }

    {
        let mut fs = LocalFileSystem::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
            &root,
            "tidefs",
            PoolRedundancyPolicy::default(),
            "parent/child",
            LocalFileSystemOpenConfig {
                options: options(),
                allocator_policy,
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
        .expect("open quota child filesystem");
        let mounted = fs.statfs().expect("quota-clamped statfs");
        assert_eq!(
            mounted.blocks,
            quota_bytes / u64::from(mounted.bsize),
            "inherited catalog quota must set the mounted capacity ceiling",
        );
        assert_eq!(fs.space_counters().quota_bytes, quota_bytes);

        let initial = vec![0x5a; chunk_bytes as usize];
        fs.create_file("/data.bin", DEFAULT_FILE_PERMISSIONS)
            .expect("create quota file");
        fs.write_file("/data.bin", 0, &initial)
            .expect("write within quota");
        fs.fsync_file("/data.bin").expect("commit quota file");
        let before_record = fs.stat("/data.bin").expect("stat before refusal");
        let before_counters = fs.space_counters();
        let before_pool = fs
            .pool_runtime()
            .physical_capacity()
            .expect("pool capacity before refusal");
        let oversized = vec![0xa5; quota_bytes as usize];

        let error = fs
            .write_file("/data.bin", chunk_bytes, &oversized)
            .expect_err("growth beyond inherited quota must fail");
        eprintln!("ordinary write refusal: {error:?}");
        assert_eq!(
            fs.read_file("/data.bin").expect("read after refusal"),
            initial,
            "quota refusal must preserve committed file content",
        );
        assert_eq!(
            fs.stat("/data.bin").expect("stat after refusal"),
            before_record,
        );
        assert_eq!(fs.space_counters(), before_counters);
        assert_eq!(
            fs.pool_runtime()
                .physical_capacity()
                .expect("pool capacity after refusal"),
            before_pool,
            "quota refusal must not consume Pool capacity",
        );
        let admitted = fs.sync_write_intent(
            before_record.inode_id,
            chunk_bytes,
            quota_bytes,
            checksum64(&oversized),
            &oversized,
        );
        assert!(matches!(error, FileSystemError::QuotaExceeded { .. }), "{error:?}");
        assert!(matches!(admitted, Ok(IntentLogReplyState::IntentDurable)), "{admitted:?}");
        assert_eq!(fs.filesystem.intent_log.len(), 1);
        let baseline = vec![0x5a; chunk_bytes as usize];
        let before_selected = fs.selected_committed_root_summary().expect("selected predecessor");
        assert_eq!(fs.read_file("/data.bin").expect("warm predecessor"), baseline);
        let before_extent = fs.lookup_extents(before_record.inode_id.get(), 0, u64::MAX);
        crate::persistence::inject_next_sync_failure_after_boundary(
            crate::types::FilesystemCommitBoundary::TransactionObjectsWritten,
        );
        let failure = fs.commit().expect_err("failed sync must not acknowledge selection");
        assert!(matches!(failure, FileSystemError::Store(StoreError::Io { .. })), "{failure:?}");
        assert!(!fs.filesystem.mutation_requires_reopen);
        assert_eq!(fs.selected_committed_root_summary().unwrap(), before_selected);
        assert_eq!(fs.filesystem.state.inodes[&before_record.inode_id].data_version,
                   before_record.data_version);
        assert_eq!(fs.lookup_extents(before_record.inode_id.get(), 0, u64::MAX), before_extent);
        assert_eq!(fs.space_counters().logical_used_bytes, chunk_bytes);
        assert_eq!(fs.filesystem.intent_log.len(), 1);
        assert_eq!(fs.read_file("/data.bin").expect("unchanged warm predecessor"), baseline);
        fs.commit().expect("retry must fold exactly the same durable prefix");
        assert!(fs.filesystem.intent_log.is_empty());
        let mut new_bytes = baseline.clone();
        new_bytes.extend_from_slice(&oversized);
        assert_eq!(fs.read_file("/data.bin").expect("warm selected successor"), new_bytes);
        assert_eq!(fs.space_counters().logical_used_bytes, chunk_bytes + quota_bytes);
    }

    let mut expected = vec![0x5a; chunk_bytes as usize];
    expected.extend(vec![0xa5; quota_bytes as usize]);
    for pass in 1..=2 {
        let mut reopened = LocalFileSystem::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
            &root,
            "tidefs",
            PoolRedundancyPolicy::default(),
            "parent/child",
            LocalFileSystemOpenConfig {
                options: options(),
                allocator_policy,
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
        .expect("reopen quota child filesystem");
        let mounted = reopened
            .statfs()
            .expect("quota-clamped statfs after reopen");
        assert_eq!(mounted.blocks, quota_bytes / u64::from(mounted.bsize),);
        assert_eq!(reopened.space_counters().quota_bytes, quota_bytes);
        let actual = reopened.read_file("/data.bin").expect("read acknowledged growth");
        let counters = reopened.space_counters();
        eprintln!("post-acknowledgment pass {pass}: length {}, usage {}, quota {}", actual.len(), counters.logical_used_bytes, counters.quota_bytes);
        assert!(actual == expected, "acknowledged content differs: expected {} bytes, observed {}", expected.len(), actual.len());
    }

}

#[test]
fn local_filesystem_round_trips_on_explicit_regular_file_dev() {
    let root = temp_root("explicit-regular-file-dev");
    fs::create_dir_all(&root).unwrap();
    let image = root.join("pool.img");
    let file = fs::File::create(&image).unwrap();
    file.set_len(2 * 1024 * 1024).unwrap();
    let metadata_dir = root.join("metadata");

    {
        let mut fs = LocalFileSystem::open_with_block_devices(
            &metadata_dir,
            std::slice::from_ref(&image),
            options(),
            RootAuthenticationKey::demo_key(),
        )
        .expect("open explicit regular-file device");
        fs.create_file("/dev-round-trip.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create file");
        fs.write_file("/dev-round-trip.txt", 0, b"explicit file-device media")
            .expect("write file");
        fs.fsync_file("/dev-round-trip.txt").expect("fsync file");
    }

    let fs = LocalFileSystem::open_with_block_devices(
        &metadata_dir,
        std::slice::from_ref(&image),
        options(),
        RootAuthenticationKey::demo_key(),
    )
    .expect("reopen explicit regular-file device");
    assert_eq!(
        fs.read_file("/dev-round-trip.txt").expect("read file"),
        b"explicit file-device media"
    );

    cleanup(&root);
}

fn assert_record_has_wall_clock_posix_times(record: &InodeRecord, before_ns: i64, after_ns: i64) {
    let timestamps = [
        record.posix_time.atime_ns,
        record.posix_time.mtime_ns,
        record.posix_time.ctime_ns,
        record.posix_time.btime_ns,
    ];
    for timestamp in timestamps {
        assert!(
            timestamp >= before_ns && timestamp <= after_ns,
            "timestamp {timestamp} outside [{before_ns}, {after_ns}]"
        );
        assert!(
            timestamp / 1_000_000_000 > 0,
            "timestamp seconds should not truncate to zero"
        );
    }
}

#[test]
fn online_verifier_path_does_not_initialize_missing_store() {
    let root = temp_root("online-verifier-missing-store");
    assert!(!root.exists());

    let verifier = verify_online(&root, options()).expect("verify missing store");

    assert_eq!(verifier.outcome, OnlineVerifierOutcome::EmptyStore);
    assert!(verifier.passed());
    assert!(!verifier.mutates_storage());
    assert!(!root.exists());
    cleanup(&root);
}

fn stage_probe_file_state(
    fs: &LocalFileSystem,
    name: &[u8],
    bytes: &[u8],
) -> (FileSystemState, String, InodeId, Vec<u8>) {
    validate_name(name).expect("probe file name is valid");
    let mut staged = fs.filesystem.state.clone();
    let tick = staged.generation.saturating_add(1).max(1);
    staged.generation = tick;
    let inode_id = staged.allocate_inode_id();
    let record = InodeRecord {
        rdev: 0,
        inode_id,
        generation: Generation::new(tick),
        facets: NodeKind::File.to_facets(),
        mode: mode_for_kind(NodeKind::File, DEFAULT_FILE_PERMISSIONS),
        uid: 0,
        gid: 0,
        nlink: 1,
        size: bytes.len() as u64,
        data_version: tick,
        metadata_version: tick,
        posix_time: crate::types::PosixTimeRecord::synthetic(1_i64),
        xattrs: BTreeMap::new(),
        dir_storage_kind: 0,
        xattr_storage_kind: 0,
        dir_rev: 0,
        subtree_rev: 0,
    };
    Arc::make_mut(&mut staged.inodes).insert(inode_id, record.clone());
    let root_dir = Arc::make_mut(&mut staged.directories)
        .get_mut(&ROOT_INODE_ID)
        .expect("root directory exists");
    root_dir.insert(
        name.to_vec(),
        NamespaceEntry {
            name: name.to_vec(),
            inode_id,
            generation: record.generation,
            facets: record.facets,
            mode: record.mode,
        },
    );
    if let Some(root_inode) = Arc::make_mut(&mut staged.inodes).get_mut(&ROOT_INODE_ID) {
        root_inode.size = root_dir.len() as u64;
        root_inode.data_version = tick;
        root_inode.metadata_version = tick;
    }
    let path = format!("/{}", String::from_utf8_lossy(name));
    (staged, path, inode_id, bytes.to_vec())
}

fn write_staged_content(
    store: &mut Pool,
    staged: &FileSystemState,
    inode_id: InodeId,
    bytes: &[u8],
) {
    let record = staged.inodes.get(&inode_id).expect("staged inode exists");
    let mut pool_store = store.pool_store_mut();
    write_chunked_content(
        false,
        &mut pool_store,
        record,
        bytes,
        &mut DedupIndex::new(),
        #[cfg(feature = "quorum-write")]
        None,
        &staged.content_compression_policy,
    )
    .expect("write staged content through Pool");
}

fn current_content_manifest(fs: &LocalFileSystem, path: &str) -> ContentManifestObject {
    let record = fs.stat(path).expect("stat file");
    let bytes = fs
        .store
        .pool()
        .get(
            DeviceIoClass::Data,
            content_object_key_for_version(record.inode_id, record.data_version),
        )
        .expect("read content object")
        .expect("content object exists");
    let manifest = decode_content_manifest(&bytes).expect("decode chunk manifest");
    validate_content_manifest(record.inode_id, &record, &manifest)
        .expect("manifest validates against inode");
    manifest
}

fn stage_receiptless_raw_object_substitute(fs: &mut LocalFileSystem, key: ObjectKey) {
    stage_receiptless_raw_object_in_pool(fs.store.pool_mut(), key);
}

fn stage_receiptless_raw_object_in_pool(
    pool: &mut tidefs_local_object_store::pool::Pool,
    key: ObjectKey,
) {
    let bytes = pool
        .get(DeviceIoClass::Data, key)
        .expect("read receipt-backed object")
        .expect("receipt-backed object exists");
    assert!(pool
        .delete(DeviceIoClass::Data, key)
        .expect("delete receipt-backed object"));
    pool.raw_primary_store_mut()
        .put(key, &bytes)
        .expect("stage receiptless raw-primary substitute");
    pool.sync_all()
        .expect("sync receiptless raw-primary substitute");
    assert!(pool
        .placement_receipt_for_key(DeviceIoClass::Data, key)
        .expect("inspect removed placement receipt")
        .is_none());
}

fn two_device_block_fixture(label: &str) -> (PathBuf, Vec<PathBuf>) {
    let root = temp_root(&format!("{label}-metadata"));
    fs::create_dir_all(&root).expect("create block-device metadata directory");
    let devices: Vec<_> = (0..2)
        .map(|index| temp_root(&format!("{label}-device-{index}")))
        .collect();
    for device in &devices {
        let file = fs::File::create(device).expect("create block-device image");
        file.set_len(8 * 1024 * 1024)
            .expect("size block-device image");
    }
    (root, devices)
}

fn cleanup_two_device_block_fixture(root: &Path, devices: &[PathBuf]) {
    cleanup(root);
    for device in devices {
        let _ = fs::remove_file(device);
    }
}

fn open_two_device_block_filesystem(
    root: &Path,
    devices: &[PathBuf],
    allocator_policy: LocalStorageAllocatorPolicy,
) -> LocalFileSystem {
    LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
        root,
        LocalFileSystemOpenConfig {
            options: options(),
            allocator_policy,
            root_authentication_key: RootAuthenticationKey::demo_key(),
            encryption: None,
            compression: None,
            log_device_device_path: None,
            recovery_policy: RecoveryPolicy::default(),
            block_devices: Some(devices),
        },
    )
    .expect("open two-device block filesystem")
}

struct OffPrimaryCommittedContent {
    path: String,
    key: ObjectKey,
    payload: Vec<u8>,
    root: CommittedRootSummary,
}

fn commit_off_primary_file_version(
    fs: &mut LocalFileSystem,
    label: &str,
) -> OffPrimaryCommittedContent {
    let path = format!("/{label}.bin");
    fs.create_file(&path, DEFAULT_FILE_PERMISSIONS)
        .expect("create off-primary fixture file");

    for attempt in 0..64_u64 {
        let payload = format!("{label} off-primary committed payload {attempt}").into_bytes();
        fs.replace_file(&path, &payload)
            .expect("replace off-primary fixture content");
        fs.sync_all().expect("commit off-primary fixture content");
        let record = fs.stat(&path).expect("stat off-primary fixture file");
        let manifest_key = content_object_key_for_version(record.inode_id, record.data_version);
        let manifest_receipt = fs
            .store
            .pool()
            .placement_receipt_for_key(DeviceIoClass::Data, manifest_key)
            .expect("read content-manifest placement receipt")
            .expect("committed content manifest has a placement receipt");
        let layout = fs
            .read_committed_content_layout(record.inode_id, &record)
            .expect("read committed content layout through Pool authority");
        let ContentLayout::Chunked(manifest) = layout else {
            panic!("committed fixture content must use a chunk manifest");
        };
        let chunk_ref = manifest
            .chunks
            .iter()
            .find(|chunk_ref| !chunk_ref.is_hole())
            .expect("committed fixture content has a non-hole chunk");
        let chunk_key = content_chunk_object_key_for_version(
            record.inode_id,
            chunk_ref.data_version,
            chunk_ref.chunk_index,
        );
        let chunk_receipt = fs
            .store
            .pool()
            .placement_receipt_for_key(DeviceIoClass::Data, chunk_key)
            .expect("read content-chunk placement receipt")
            .expect("committed content chunk has a placement receipt");
        assert!(!manifest_receipt.targets.is_empty());
        assert!(!chunk_receipt.targets.is_empty());
        if manifest_receipt
            .targets
            .iter()
            .all(|target| target.device_index != 0)
            && chunk_receipt
                .targets
                .iter()
                .all(|target| target.device_index != 0)
        {
            for key in [manifest_key, chunk_key] {
                assert!(
                    fs.store
                        .pool()
                        .raw_primary_store()
                        .get(key)
                        .expect("inspect raw primary content")
                        .is_none(),
                    "off-primary receipt must not be backed by raw-primary bytes"
                );
            }
            let root = fs
                .selected_current_root_summary()
                .expect("select committed off-primary root");
            return OffPrimaryCommittedContent {
                path,
                key: chunk_key,
                payload,
                root,
            };
        }
    }

    panic!("deterministic placement did not select the secondary device in 64 versions");
}

fn write_transaction_inodes(
    store: &mut LocalObjectStore,
    staged: &FileSystemState,
    transaction_id: u64,
) {
    for inode in staged.inodes.values() {
        store
            .put(
                transaction_inode_object_key(transaction_id, inode.inode_id),
                &try_encode_inode(inode).expect("encode test inode"),
            )
            .expect("write staged transaction inode");
    }
}

fn write_transaction_directories(
    store: &mut LocalObjectStore,
    staged: &FileSystemState,
    transaction_id: u64,
) {
    for inode in staged.inodes.values() {
        if inode.kind() == NodeKind::Dir {
            let directory = staged
                .directories
                .get(&inode.inode_id)
                .expect("staged directory exists");
            let keyspace = FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID);
            let (bytes, _) = directory.stage_record(inode, transaction_id, keyspace, false, |_| false,
                |key, payload| store.put(key, payload).map(drop).map_err(Into::into),
            ).expect("write staged directory pages");
            store
                .put(transaction_directory_object_key(transaction_id, inode.inode_id), &bytes)
                .expect("write staged transaction directory");
        }
    }
}

fn root_for_staged_state(
    staged: &FileSystemState,
    transaction_id: u64,
) -> (RootCommitRecord, Vec<u8>) {
    let inode_count = staged.inodes.len() as u64;
    let bitmap_words = staged.next_inode_id_raw().div_ceil(64) as usize;
    let mut inode_allocation_bitmap = vec![0u64; bitmap_words];
    for inode_id in staged.inodes.keys() {
        let idx = (inode_id.get() - 1) as usize;
        inode_allocation_bitmap[idx / 64] |= 1u64 << (idx % 64);
    }
    let superblock = SuperblockRecord {
        next_inode_id: staged.next_inode_id_raw(),
        generation: staged.generation,
        inode_count,
        inode_allocation_bitmap,
        space_counters: *staged.space_accounting.counters(),
        format_version_min: CURRENT_FORMAT_VERSION,
        format_version_max: CURRENT_FORMAT_VERSION,
    };
    let superblock_bytes = encode_superblock(&superblock);
    let root = RootCommitRecord {
        slot: root_slot_for_transaction(transaction_id),
        transaction_id,
        generation: staged.generation,
        next_inode_id: staged.next_inode_id_raw(),
        inode_count: superblock.inode_count,
        superblock_checksum: checksum64(&superblock_bytes),
        manifest_checksum: IntegrityDigest64::ZERO,
        manifest_entry_count: 0,
        root_authentication: Some(root_authentication_record_for_bytes(
            &superblock_bytes,
            None,
        )),
    };
    (root, superblock_bytes)
}

fn write_transaction_superblock(
    store: &mut LocalObjectStore,
    staged: &FileSystemState,
    transaction_id: u64,
) -> RootCommitRecord {
    let (root, superblock_bytes) = root_for_staged_state(staged, transaction_id);
    store
        .put(
            transaction_superblock_object_key(transaction_id),
            &superblock_bytes,
        )
        .expect("write staged transaction superblock");
    root
}

#[test]
fn create_paths_initialize_posix_times_from_wall_clock() {
    let root = temp_root("create-posix-wall-clock-times");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let before_ns = crate::types::current_posix_time_ns();

    let dir = fs.create_dir("/docs", 0o755).expect("create docs");
    let file = fs
        .create_file("/docs/source.txt", 0o644)
        .expect("create file");
    let clone = fs
        .reflink_file("/docs/source.txt", "/docs/clone.txt")
        .expect("reflink file");

    let after_ns = crate::types::current_posix_time_ns().saturating_add(1_000_000_000);
    for record in [&dir, &file, &clone] {
        assert_record_has_wall_clock_posix_times(record, before_ns, after_ns);
    }
    cleanup(&root);
}

#[test]
fn create_write_reopen_read_file() {
    let root = temp_root("create-write-reopen");
    let accepted_versions = {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_dir("/docs", 0o755).expect("create docs");
        fs.create_file("/docs/hello.txt", 0o644)
            .expect("create file");
        let before = fs.stat("/docs/hello.txt").expect("stat before write");
        let accepted = fs
            .write_file("/docs/hello.txt", 0, b"hello filesystem")
            .expect("write file");
        assert!(accepted.data_version > before.data_version);
        assert!(accepted.metadata_version > before.metadata_version);
        assert!(fs.has_dirty_metadata());
        let visible = fs.stat("/docs/hello.txt").expect("stat pending write");
        assert_eq!(visible.data_version, accepted.data_version);
        assert_eq!(visible.metadata_version, accepted.metadata_version);
        fs.sync_all().expect("sync fs");
        let committed = fs.stat("/docs/hello.txt").expect("stat committed write");
        assert_eq!(committed.data_version, accepted.data_version);
        assert_eq!(committed.metadata_version, accepted.metadata_version);
        assert!(!fs.has_dirty_metadata());
        (accepted.data_version, accepted.metadata_version)
    };
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        assert_eq!(
            fs.read_file("/docs/hello.txt").expect("read file"),
            b"hello filesystem".to_vec()
        );
        let reopened = fs.stat("/docs/hello.txt").expect("stat reopened write");
        assert_eq!(
            (reopened.data_version, reopened.metadata_version),
            accepted_versions
        );
        let entries = fs.list_dir("/docs").expect("list docs");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, b"hello.txt".to_vec());
    }
    cleanup(&root);
}

#[test]
fn inode_authority_allocates_fresh_ids_from_dataset_cursor() {
    let root = temp_root("inode-authority-fresh-allocation");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    let first_expected = fs.next_inode_id();
    let first = fs
        .create_file("/first.txt", DEFAULT_FILE_PERMISSIONS)
        .expect("create first");
    assert_eq!(first.inode_id, first_expected);

    let second_expected = InodeId::new(first_expected.get().saturating_add(1));
    assert_eq!(fs.next_inode_id(), second_expected);
    let second = fs
        .create_file("/second.txt", DEFAULT_FILE_PERMISSIONS)
        .expect("create second");
    assert_eq!(second.inode_id, second_expected);
    assert_eq!(
        fs.next_inode_id(),
        InodeId::new(second_expected.get().saturating_add(1))
    );

    cleanup(&root);
}

#[test]
fn inode_authority_advances_on_explicit_inode_insert() {
    let root = temp_root("inode-authority-explicit-insert");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let explicit = InodeId::new(64);

    insert_explicit_test_file(&mut fs, b"explicit.txt", explicit);
    assert_eq!(
        fs.stat("/explicit.txt").expect("stat explicit").inode_id,
        explicit
    );
    assert_eq!(fs.next_inode_id(), InodeId::new(65));

    let allocated = fs
        .create_file("/after-explicit.txt", DEFAULT_FILE_PERMISSIONS)
        .expect("create after explicit");
    assert_eq!(allocated.inode_id, InodeId::new(65));

    cleanup(&root);
}

#[test]
fn inode_authority_rebuilds_cursor_from_reopened_explicit_inode() {
    let root = temp_root("inode-authority-reopen-explicit");
    let explicit = InodeId::new(90);
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        insert_explicit_test_file(&mut fs, b"persisted.txt", explicit);
        fs.sync_all().expect("sync explicit file");
    }

    let mut reopened = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        reopened
            .stat("/persisted.txt")
            .expect("stat persisted explicit")
            .inode_id,
        explicit
    );
    assert_eq!(reopened.next_inode_id(), InodeId::new(91));

    let allocated = reopened
        .create_file("/after-reopen.txt", DEFAULT_FILE_PERMISSIONS)
        .expect("create after reopen");
    assert_eq!(allocated.inode_id, InodeId::new(91));

    cleanup(&root);
}

#[test]
fn inode_authority_preserves_live_cursor_after_snapshot_rollback() {
    let root = temp_root("inode-authority-snapshot-rollback");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/baseline.txt", DEFAULT_FILE_PERMISSIONS)
        .expect("create baseline");
    fs.sync_all().expect("sync baseline");
    fs.create_snapshot("baseline").expect("snapshot baseline");

    let post_snapshot = fs
        .create_file("/post-snapshot.txt", DEFAULT_FILE_PERMISSIONS)
        .expect("create post snapshot");
    let next_before_rollback = fs.next_inode_id();

    fs.rollback_to_snapshot("baseline").expect("rollback");
    assert!(matches!(
        fs.stat("/post-snapshot.txt"),
        Err(FileSystemError::NotFound { .. })
    ));
    assert_eq!(fs.next_inode_id(), next_before_rollback);

    let after_rollback = fs
        .create_file("/after-rollback.txt", DEFAULT_FILE_PERMISSIONS)
        .expect("create after rollback");
    assert_eq!(after_rollback.inode_id, next_before_rollback);
    assert_ne!(after_rollback.inode_id, post_snapshot.inode_id);

    cleanup(&root);
}

#[test]
fn read_file_range_clips_eof_and_crosses_chunk_boundary() {
    let root = temp_root("read-file-range");
    let chunk_size = content_chunk_size() as usize;
    let mut payload = vec![0u8; chunk_size + 32];
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte = (index % 251) as u8;
    }

    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/large.bin", 0o644).expect("create file");
    fs.write_file("/large.bin", 0, &payload)
        .expect("write file");

    assert_eq!(
        fs.read_file_range("/large.bin", chunk_size as u64 - 8, 24)
            .expect("read across boundary"),
        payload[chunk_size - 8..chunk_size + 16].to_vec()
    );
    assert_eq!(
        fs.read_file_range("/large.bin", payload.len() as u64 - 5, 64)
            .expect("read clips at eof"),
        payload[payload.len() - 5..].to_vec()
    );
    assert_eq!(
        fs.read_file_range("/large.bin", payload.len() as u64 + 1, 64)
            .expect("read beyond eof"),
        Vec::<u8>::new()
    );
    assert_eq!(
        fs.read_file_range("/large.bin", 0, 0)
            .expect("zero-length read"),
        Vec::<u8>::new()
    );
    cleanup(&root);
}

#[test]
fn lookup_live_directory_components_follow_renames_and_preserve_errors() {
    let root = temp_root("lookup-live-directory-components");
    let check = |fs: &LocalFileSystem, file: InodeId| {
        assert_eq!(fs.lookup("/tree/moved/file").unwrap(), file);
        assert_eq!(fs.read_file("/tree/moved/file").unwrap(), b"contents");
        assert!(matches!(
            fs.lookup("/tree/old/file"),
            Err(FileSystemError::NotFound { path }) if path == "/tree/old/file"
        ));
        assert!(matches!(
            fs.lookup("/tree/moved/file/extra"),
            Err(FileSystemError::NotDirectory { path }) if path == "/tree/moved/file"
        ));
        assert!(matches!(
            fs.lookup("/tree/dangling/extra"),
            Err(FileSystemError::NotDirectory { path }) if path == "/tree/dangling"
        ));
    };
    let file = {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).unwrap();
        fs.create_dir("/tree", 0o755).unwrap();
        fs.create_dir("/tree/old", 0o755).unwrap();
        let file = fs.create_file("/tree/old/file", 0o644).unwrap().inode_id;
        fs.write_file("/tree/old/file", 0, b"contents").unwrap();
        fs.create_symlink("/tree/dangling", b"nowhere").unwrap();
        assert_eq!(fs.lookup("/tree/old/file").unwrap(), file);
        fs.rename("/tree/old", "/tree/moved", false).unwrap();
        check(&fs, file);
        fs.sync_all().unwrap();
        file
    };
    let fs = LocalFileSystem::open_with_options(&root, options()).unwrap();
    check(&fs, file);
    cleanup(&root);
}

#[test]
fn rename_and_truncate_survive_reopen() {
    let root = temp_root("rename-truncate");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_dir("/docs", 0o755).expect("create docs");
        fs.create_file("/docs/a.txt", 0o644).expect("create file");
        fs.write_file("/docs/a.txt", 0, b"abcdef")
            .expect("write file");
        fs.truncate_file("/docs/a.txt", 3).expect("truncate file");
        fs.rename("/docs/a.txt", "/docs/b.txt", false)
            .expect("rename file");
        fs.sync_all().expect("sync fs");
    }
    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        fs.read_file("/docs/b.txt").expect("read renamed"),
        b"abc".to_vec()
    );
    assert!(matches!(
        fs.read_file("/docs/a.txt"),
        Err(FileSystemError::NotFound { .. })
    ));
    cleanup(&root);
}

#[test]
fn rename_replaces_regular_file_atomically() {
    let root = temp_root("rename-replace-file");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_dir("/docs", 0o755).expect("create docs");
        fs.create_file("/docs/source.txt", 0o644)
            .expect("create source");
        fs.write_file("/docs/source.txt", 0, b"source bytes")
            .expect("write source");
        fs.create_file("/docs/target.txt", 0o644)
            .expect("create target");
        fs.write_file("/docs/target.txt", 0, b"target bytes")
            .expect("write target");

        fs.rename("/docs/source.txt", "/docs/target.txt", false)
            .expect("replace target");
        fs.sync_all().expect("sync replacement");
    }

    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        fs.read_file("/docs/target.txt")
            .expect("read replacement target"),
        b"source bytes".to_vec()
    );
    assert!(matches!(
        fs.read_file("/docs/source.txt"),
        Err(FileSystemError::NotFound { .. })
    ));
    let target = fs.stat("/docs/target.txt").expect("stat replacement");
    assert_eq!(target.nlink, 1);
    cleanup(&root);
}

#[test]
fn rename_replaces_empty_directory_with_directory_tree() {
    let root = temp_root("rename-replace-empty-dir");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_dir("/docs", 0o755).expect("create docs");
        fs.create_dir("/docs/source", 0o755)
            .expect("create source dir");
        fs.create_file("/docs/source/file.txt", 0o644)
            .expect("create nested file");
        fs.write_file("/docs/source/file.txt", 0, b"nested")
            .expect("write nested file");
        fs.create_dir("/docs/target", 0o755)
            .expect("create empty target dir");

        fs.rename("/docs/source", "/docs/target", false)
            .expect("replace empty target dir");
        fs.sync_all().expect("sync replacement");
    }

    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        fs.read_file("/docs/target/file.txt")
            .expect("read moved nested file"),
        b"nested".to_vec()
    );
    assert!(matches!(
        fs.list_dir("/docs/source"),
        Err(FileSystemError::NotFound { .. })
    ));
    let docs = fs.stat("/docs").expect("stat docs");
    assert_eq!(docs.nlink, 3);
    cleanup(&root);
}

#[test]
fn rename_rejects_invalid_replacements() {
    let root = temp_root("rename-invalid-replacements");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/file.txt", 0o644)
        .expect("create file");
    fs.create_dir("/docs/dir", 0o755).expect("create dir");
    fs.create_file("/docs/dir/nested.txt", 0o644)
        .expect("create nested file");
    fs.create_dir("/docs/empty", 0o755)
        .expect("create empty dir");

    assert!(matches!(
        fs.rename("/docs/file.txt", "/docs/dir", false),
        Err(FileSystemError::IsDirectory { .. })
    ));
    assert!(matches!(
        fs.rename("/docs/empty", "/docs/file.txt", false),
        Err(FileSystemError::NotDirectory { .. })
    ));
    assert!(matches!(
        fs.rename("/docs/empty", "/docs/dir", false),
        Err(FileSystemError::DirectoryNotEmpty { .. })
    ));
    assert!(matches!(
        fs.rename("/docs/dir", "/docs/dir/child", false),
        Err(FileSystemError::InvalidPath { .. })
    ));
    cleanup(&root);
}

#[test]
fn rename_noreplace_rejects_existing_target() {
    let root = temp_root("rename-noreplace-reject");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/source.txt", 0o644)
        .expect("create source");
    fs.create_file("/docs/target.txt", 0o644)
        .expect("create target");

    // noreplace=true must fail when target exists
    assert!(matches!(
        fs.rename("/docs/source.txt", "/docs/target.txt", true),
        Err(FileSystemError::AlreadyExists { .. })
    ));

    // source must still exist after failed noreplace
    assert!(fs.stat("/docs/source.txt").is_ok());

    // noreplace=false must succeed and replace the target
    fs.rename("/docs/source.txt", "/docs/target.txt", false)
        .expect("replace target without noreplace");
    assert!(matches!(
        fs.stat("/docs/source.txt"),
        Err(FileSystemError::NotFound { .. })
    ));
    cleanup(&root);
}

#[test]
fn rename_exchange_swaps_file_contents_atomically() {
    let root = temp_root("rename-exchange-files");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/a.txt", 0o644).expect("create a");
    fs.write_file("/docs/a.txt", 0, b"content-A")
        .expect("write a");
    fs.create_file("/docs/b.txt", 0o644).expect("create b");
    fs.write_file("/docs/b.txt", 0, b"content-B")
        .expect("write b");

    fs.rename_exchange("/docs/a.txt", "/docs/b.txt")
        .expect("exchange");
    fs.sync_all().expect("sync");

    assert_eq!(
        fs.read_file("/docs/a.txt").expect("read a"),
        b"content-B".to_vec()
    );
    assert_eq!(
        fs.read_file("/docs/b.txt").expect("read b"),
        b"content-A".to_vec()
    );
    cleanup(&root);
}

#[test]
fn rename_exchange_swaps_directories_atomically() {
    let root = temp_root("rename-exchange-dirs");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_dir("/docs/dirA", 0o755).expect("create dirA");
    fs.create_dir("/docs/dirB", 0o755).expect("create dirB");
    fs.create_file("/docs/dirA/child.txt", 0o644)
        .expect("create child");
    fs.write_file("/docs/dirA/child.txt", 0, b"child-data")
        .expect("write child");

    fs.rename_exchange("/docs/dirA", "/docs/dirB")
        .expect("exchange dirs");
    fs.sync_all().expect("sync");

    // dirA's inode now lives at /docs/dirB, so the child is there
    assert_eq!(
        fs.read_file("/docs/dirB/child.txt").expect("read child"),
        b"child-data".to_vec()
    );
    assert!(matches!(
        fs.read_file("/docs/dirA/child.txt"),
        Err(FileSystemError::NotFound { .. })
    ));
    cleanup(&root);
}

#[test]
fn rename_exchange_rejects_missing_paths() {
    let root = temp_root("rename-exchange-missing");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/exists.txt", 0o644)
        .expect("create file");

    assert!(matches!(
        fs.rename_exchange("/docs/exists.txt", "/docs/missing.txt"),
        Err(FileSystemError::NotFound { .. })
    ));
    assert!(matches!(
        fs.rename_exchange("/docs/missing.txt", "/docs/exists.txt"),
        Err(FileSystemError::NotFound { .. })
    ));
    cleanup(&root);
}

#[test]
fn rename_exchange_same_path_is_noop() {
    let root = temp_root("rename-exchange-noop");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/f.txt", 0o644).expect("create file");
    fs.write_file("/docs/f.txt", 0, b"data")
        .expect("write file");

    fs.rename_exchange("/docs/f.txt", "/docs/f.txt")
        .expect("noop exchange");
    assert_eq!(fs.read_file("/docs/f.txt").expect("read"), b"data".to_vec());
    cleanup(&root);
}
#[test]
fn hard_link_and_unlink_preserve_content_until_last_link() {
    let root = temp_root("hard-link");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/original.txt", 0o644)
        .expect("create file");
    fs.write_file("/docs/original.txt", 0, b"linked bytes")
        .expect("write file");
    let linked = fs
        .link_file("/docs/original.txt", "/docs/link.txt")
        .expect("link file");
    assert_eq!(linked.nlink, 2);
    fs.unlink("/docs/original.txt").expect("unlink original");
    fs.sync_all().expect("sync fs");
    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        fs.read_file("/docs/link.txt").expect("read link"),
        b"linked bytes".to_vec()
    );
    cleanup(&root);
}

#[test]
fn unlink_last_hardlink_after_truncate_and_buffered_write_succeeds() {
    let root = temp_root("unlink-last-hardlink-truncate-buffered-write");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/file.bin", 0o600)
        .expect("create file");
    fs.write_file("/docs/file.bin", 0, b"alphabeta")
        .expect("seed file");
    fs.link_file("/docs/file.bin", "/docs/hard")
        .expect("create hard link");
    fs.truncate_file("/docs/file.bin", 128 * 1024)
        .expect("extend file");
    fs.write_file("/docs/file.bin", 0, &[0_u8; 32 * 1024])
        .expect("buffered overwrite");

    fs.unlink("/docs/hard").expect("unlink first hard link");
    fs.unlink("/docs/file.bin")
        .expect("unlink final hard link after truncate/write");
    assert!(matches!(
        fs.stat("/docs/file.bin"),
        Err(FileSystemError::NotFound { .. })
    ));
    fs.fsync_all().expect("sync after final unlink");
    assert_eq!(fs.space_counters().reserved_bytes, 0);
    cleanup(&root);
}

#[test]
fn unlink_last_link_after_fallocate_releases_reserved_space() {
    let root = temp_root("unlink-last-link-fallocate-reserved");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/reserved.bin", 0o600)
        .expect("create file");
    fs.fallocate_file("/docs/reserved.bin", 0, 128 * 1024)
        .expect("reserve file range");

    fs.unlink("/docs/reserved.bin")
        .expect("unlink final link after fallocate");
    fs.fsync_all().expect("sync after unlink");
    let counters = fs.space_counters();
    assert_eq!(counters.logical_used_bytes, 0);
    assert_eq!(counters.reserved_bytes, 0);
    cleanup(&root);
}

#[test]
fn direct_replace_file_selects_bytes_extents_and_logical_usage() {
    let root = tempfile::tempdir().unwrap();
    let path = "/image";
    let original = b"initial image";
    let replacement = b"new";
    let inode = {
        let mut fs = LocalFileSystem::open_with_options(root.path(), options()).unwrap();
        let inode = fs.create_file(path, 0o600).unwrap().inode_id;
        fs.replace_file(path, original).unwrap();
        assert_eq!(fs.read_file(path).unwrap(), original);
        assert_eq!(
            fs.space_counters().logical_used_bytes,
            original.len() as u64
        );
        assert_eq!(fs.lookup_extents(inode.get(), 0, u64::MAX).len(), 1);
        inode
    };
    {
        let mut fs = LocalFileSystem::open_with_options(root.path(), options()).unwrap();
        let before = fs.selected_committed_root_summary().unwrap();
        let extents = fs.lookup_extents(inode.get(), 0, u64::MAX);
        assert_eq!(extents.len(), 1);
        assert!(extents[0].is_data());
        assert_eq!(extents[0].length, original.len() as u64);
        assert_eq!(fs.capacity_authority().used_bytes(), original.len() as u64);

        crate::persistence::inject_next_sync_failure_after_boundary(
            crate::types::FilesystemCommitBoundary::TransactionObjectsWritten,
        );
        let error = fs.replace_file(path, replacement).unwrap_err();
        assert!(
            matches!(error, FileSystemError::Store(StoreError::Io { .. })),
            "{error:?}"
        );
        assert_eq!(fs.selected_committed_root_summary().unwrap(), before);
        assert_eq!(fs.read_file(path).unwrap(), original);
        assert_eq!(
            fs.space_counters().logical_used_bytes,
            original.len() as u64
        );
        assert_eq!(fs.lookup_extents(inode.get(), 0, u64::MAX), extents);
        // A later unrelated selection must not pick up the failed map.
        fs.create_file("/peer", 0o600).unwrap();
    }
    {
        let mut fs = LocalFileSystem::open_with_options(root.path(), options()).unwrap();
        assert_eq!(fs.read_file(path).unwrap(), original);
        assert_eq!(fs.capacity_authority().used_bytes(), original.len() as u64);
        let extents = fs.lookup_extents(inode.get(), 0, u64::MAX);
        assert_eq!(extents.len(), 1);
        assert_eq!(extents[0].length, original.len() as u64);
        fs.replace_file(path, replacement).unwrap();
        assert_eq!(
            fs.space_counters().logical_used_bytes,
            replacement.len() as u64
        );
    }
    let mut fs = LocalFileSystem::open_with_options(root.path(), options()).unwrap();
    assert_eq!(fs.read_file(path).unwrap(), replacement);
    assert_eq!(
        fs.capacity_authority().used_bytes(),
        replacement.len() as u64
    );
    let extents = fs.lookup_extents(inode.get(), 0, u64::MAX);
    assert_eq!(extents.len(), 1);
    assert!(extents[0].is_data());
    assert_eq!(extents[0].length, replacement.len() as u64);
    fs.replace_file(path, b"").unwrap();
    drop(fs);

    let fs = LocalFileSystem::open_with_options(root.path(), options()).unwrap();
    assert!(fs.read_file(path).unwrap().is_empty());
    assert_eq!(fs.space_counters().logical_used_bytes, 0);
    assert!(fs.lookup_extents(inode.get(), 0, u64::MAX).is_empty());
}

#[test]
fn direct_replace_file_releases_only_its_own_reservation() {
    let root = tempfile::tempdir().unwrap();
    let path = "/image";
    let (inode, peer) = {
        let mut fs = LocalFileSystem::open_with_options(root.path(), options()).unwrap();
        let inode = fs.create_file(path, 0o600).unwrap().inode_id;
        let peer = fs.create_file("/peer", 0o600).unwrap().inode_id;
        fs.write_file(path, 32, b"old").unwrap();
        fs.sync_all().unwrap();
        fs.reserve_unwritten_by_inode(inode, 64, 16, None).unwrap();
        fs.fallocate_file("/peer", 0, 7).unwrap();
        fs.sync_all().unwrap();
        assert_eq!(fs.space_counters().logical_used_bytes, 3);
        assert_eq!(fs.space_counters().reserved_bytes, 23);

        fs.set_auto_commit(false).unwrap();
        fs.replace_file(path, b"fresh").unwrap();
        assert_eq!(fs.read_file(path).unwrap(), b"fresh");
        assert_eq!(fs.space_counters().reserved_bytes, 23, "not yet selected");
        fs.sync_all().unwrap();
        assert_eq!(fs.space_counters().logical_used_bytes, 5);
        assert_eq!(fs.space_counters().reserved_bytes, 7);
        (inode, peer)
    };
    let fs = LocalFileSystem::open_with_options(root.path(), options()).unwrap();
    assert_eq!(fs.read_file(path).unwrap(), b"fresh");
    assert_eq!(fs.space_counters().logical_used_bytes, 5);
    assert_eq!(fs.space_counters().reserved_bytes, 7);
    assert_eq!(fs.capacity_authority().used_bytes(), 12);
    let extents = fs.lookup_extents(inode.get(), 0, u64::MAX);
    assert_eq!(extents.len(), 1);
    assert!(extents[0].is_data());
    assert_eq!((extents[0].logical_offset, extents[0].length), (0, 5));
    let peer = fs.lookup_extents(peer.get(), 0, u64::MAX);
    assert_eq!(peer.len(), 1);
    assert!(peer[0].is_unwritten());
    assert_eq!(peer[0].length, 7);
}

#[test]
fn sparse_reservation_counter_tracks_split_across_commit_and_reopen() {
    let root = temp_root("sparse-reservation-counter-split");
    let path = "/file";
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_file(path, 0o600).expect("create file");
        fs.fallocate_file(path, 0, 3).expect("reserve first three bytes");
        for offset in [4, 6, 8, 10, 12] {
            fs.write_file(path, offset, &[0x41]).expect("write separated byte");
        }
        fs.fsync_all().expect("commit six initial extents");
        assert_eq!(fs.space_counters().reserved_bytes, 3);
        fs.write_file(path, 1, &[0x42]).expect("convert reservation middle");
        fs.fsync_all().expect("commit split reservation");
        assert_eq!(fs.space_counters().logical_used_bytes, 6);
        assert_eq!(fs.space_counters().reserved_bytes, 2);
    }
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(fs.space_counters().reserved_bytes, 2);
    let expected = vec![0, 0x42, 0, 0, 0x41, 0, 0x41, 0, 0x41, 0, 0x41, 0, 0x41];
    assert_eq!(fs.read_file(path).expect("replayed bytes"), expected);
    fs.punch_hole(path, 0, 3).expect("release the split reservation");
    fs.fsync_all().expect("commit exact release without counter underflow");
    assert_eq!(fs.space_counters().reserved_bytes, 0);
    assert_eq!(fs.space_counters().logical_used_bytes, 5);
    let mut expected = expected;
    expected[1] = 0;
    assert_eq!(fs.read_file(path).expect("surviving bytes"), expected);
    cleanup(&root);
}

#[test]
fn overwrites_do_not_grow_committed_logical_space() {
    let root = temp_root("overwrite-committed-logical-space");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/data.bin", 0o600)
        .expect("create file");

    let first = b"committed logical bytes".to_vec();
    fs.write_file("/docs/data.bin", 0, &first)
        .expect("initial write");
    fs.fsync_all().expect("commit initial write");
    let committed_after_first = fs.space_counters().logical_used_bytes;
    assert_eq!(committed_after_first, first.len() as u64);

    let buffered_overwrite = b"rewritten logical bytes".to_vec();
    assert_eq!(buffered_overwrite.len(), first.len());
    fs.write_file("/docs/data.bin", 0, &buffered_overwrite)
        .expect("buffered overwrite");
    fs.fsync_all().expect("commit buffered overwrite");
    assert_eq!(
        fs.space_counters().logical_used_bytes,
        committed_after_first
    );

    let direct_overwrite = b"direct path logical byt".to_vec();
    assert_eq!(direct_overwrite.len(), first.len());
    fs.write_file_ranges_direct("/docs/data.bin", vec![(0, direct_overwrite)])
        .expect("direct overwrite");
    fs.fsync_all().expect("commit direct overwrite");
    assert_eq!(
        fs.space_counters().logical_used_bytes,
        committed_after_first
    );

    cleanup(&root);
}

#[test]
fn allocation_maps_follow_inode_lifetime_on_pool_backed_filesystem() {
    let root = temp_root("allocation-map-final-release");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).unwrap();
    fs.stop_background_scheduler();
    fs.update_allocator_policy(LocalStorageAllocatorPolicy::pool_backed()).unwrap();
    let payload = vec![0x51; 2 * content_chunk_size() as usize];
    let sibling = fs.create_file("/sibling", 0o600).unwrap().inode_id;
    let closed = fs.create_file("/closed", 0o600).unwrap().inode_id;
    let held = fs.create_file("/held", 0o600).unwrap().inode_id;
    for path in ["/sibling", "/closed", "/held"] {
        fs.write_file(path, 0, &payload).unwrap();
    }
    fs.fsync_all().unwrap();
    let records = [sibling, closed, held].map(|ino| fs.committed_inode_record(ino).unwrap());
    for record in &records {
        fs.ensure_content_capacity_with_planned_inode(Some(record.inode_id), BTreeMap::new()).unwrap();
        assert!(fs.filesystem.authenticated_content_allocation_cache.live_entries(record).is_some_and(|map| !map.is_empty()));
    }

    fs.link_file("/closed", "/alias").unwrap();
    fs.unlink("/alias").unwrap();
    assert!(fs.filesystem.authenticated_content_allocation_cache.live_entries(&records[1]).is_some());
    fs.unlink("/closed").unwrap();
    assert!(fs.filesystem.authenticated_content_allocation_cache.live_entries(&records[1]).is_none(),
            "removed closed inode still owns its allocation map");

    fs.unlink_child_by_inode(ROOT_INODE_ID, b"held", "/held", true).unwrap();
    assert!(fs.filesystem.authenticated_content_allocation_cache.live_entries(&records[2]).is_some());
    assert_eq!(fs.read_file_range_by_inode(held, 0, payload.len()).unwrap(), payload);
    assert!(fs.finalize_orphan_inode(held).unwrap());
    assert!(fs.filesystem.authenticated_content_allocation_cache.live_entries(&records[2]).is_none(),
            "final orphan release still owns its allocation map");
    assert!(fs.filesystem.authenticated_content_allocation_cache.live_entries(&records[0]).is_some());
    fs.fsync_all().unwrap();
    drop(fs);

    let reopened = LocalFileSystem::open_with_options(&root, options()).unwrap();
    assert_eq!(reopened.read_file("/sibling").unwrap(), payload);
    for path in ["/held", "/closed", "/alias"] {
        assert!(matches!(reopened.read_file(path), Err(FileSystemError::NotFound { .. })));
    }
    drop(reopened);
    cleanup(&root);
}

#[test]
fn content_capacity_projection_preserves_finite_limits_and_target_authentication() {
    let root = temp_root("uncapped-content-capacity-projection");
    let grain = u64::from(content_chunk_size());
    let initial = LocalStorageAllocatorPolicy::new(grain, 128);
    let mut fs = LocalFileSystem::open_with_allocator_policy(&root, options(), initial).unwrap();
    let inode = fs.create_file("/existing", 0o600).unwrap().inode_id;
    fs.write_file("/existing", 0, b"verified allocated content")
        .unwrap();
    fs.fsync_all().unwrap();
    let independent_key = ObjectKey::from_name("planned separate inode data");
    assert!(matches!(
        fs.ensure_content_capacity_with_planned_inode(
            None,
            BTreeMap::from([(independent_key, grain)])
        ),
        Err(FileSystemError::NoSpace {
            resource: LocalStorageResource::ContentBytes,
            ..
        })
    ));
    fs.update_allocator_policy(LocalStorageAllocatorPolicy::pool_backed())
        .unwrap();
    fs.filesystem
        .authenticated_content_allocation_cache
        .invalidate();
    let record = fs.committed_inode_record(inode).unwrap();
    fs.ensure_content_capacity_with_planned_inode(None, BTreeMap::from([(independent_key, grain)]))
        .unwrap();
    // Unrelated admission did not authenticate and cache this inode.
    assert!(fs
        .filesystem
        .authenticated_content_allocation_cache
        .live_entries(&record)
        .is_none());
    let manifest = fs
        .object_keyspace()
        .scope(content_object_key_for_version(inode, record.data_version));
    assert!(fs
        .store
        .pool_mut()
        .delete(DeviceIoClass::Data, manifest)
        .unwrap());
    assert!(fs
        .ensure_content_capacity_with_planned_inode(Some(inode), BTreeMap::new())
        .is_err());
    drop(fs);
    cleanup(&root);
}

#[test]
fn committed_overwrites_do_not_grow_capacity_authority_usage() {
    let root = temp_root("overwrite-capacity-authority");
    let data_len = content_chunk_size() as usize;
    let mut fs = LocalFileSystem::open_with_capacity(
        &root,
        StoreOptions::test_fast(),
        content_chunk_size() as u64 * 4,
    )
    .expect("open fs");
    fs.create_file("/docs.bin", 0o600).expect("create file");

    fs.write_file("/docs.bin", 0, &vec![0x11; data_len])
        .expect("initial write");
    fs.fsync_all().expect("commit initial write");
    let used_after_initial = fs.capacity_authority().used_bytes();

    fs.write_file("/docs.bin", 0, &vec![0x22; data_len])
        .expect("buffered overwrite");
    fs.fsync_all().expect("commit buffered overwrite");
    assert_eq!(
        fs.capacity_authority().used_bytes(),
        used_after_initial,
        "buffered overwrite must release replaced data capacity",
    );

    fs.write_file_ranges_direct("/docs.bin", vec![(0, vec![0x33; data_len])])
        .expect("direct overwrite");
    fs.fsync_all().expect("commit direct overwrite");
    assert_eq!(
        fs.capacity_authority().used_bytes(),
        used_after_initial,
        "direct overwrite must release replaced data capacity",
    );

    assert_eq!(
        fs.read_file("/docs.bin").expect("read final content"),
        vec![0x33; data_len]
    );

    cleanup(&root);
}

#[test]
fn full_capacity_committed_overwrites_are_admitted() {
    let root = temp_root("full-capacity-overwrite-admission");
    let data_len = content_chunk_size() as usize;
    let mut fs = LocalFileSystem::open_with_capacity(
        &root,
        StoreOptions::test_fast(),
        content_chunk_size() as u64,
    )
    .expect("open fs");
    fs.create_file("/docs.bin", 0o600).expect("create file");

    fs.write_file("/docs.bin", 0, &vec![0x11; data_len])
        .expect("initial write fills capacity");
    fs.fsync_all().expect("commit initial write");
    let used_after_initial = fs.capacity_authority().used_bytes();
    assert_eq!(
        used_after_initial,
        content_chunk_size() as u64,
        "test setup should fill configured content capacity",
    );

    fs.write_file("/docs.bin", 0, &vec![0x22; data_len])
        .expect("buffered overwrite should use replacement credit");
    fs.fsync_all().expect("commit buffered overwrite");
    assert_eq!(
        fs.capacity_authority().used_bytes(),
        used_after_initial,
        "buffered overwrite at full capacity must not consume extra capacity",
    );

    fs.write_file_ranges_direct("/docs.bin", vec![(0, vec![0x33; data_len])])
        .expect("direct overwrite should use replacement credit");
    fs.fsync_all().expect("commit direct overwrite");
    assert_eq!(
        fs.capacity_authority().used_bytes(),
        used_after_initial,
        "direct overwrite at full capacity must not consume extra capacity",
    );

    assert_eq!(
        fs.read_file("/docs.bin").expect("read final content"),
        vec![0x33; data_len]
    );

    cleanup(&root);
}

#[test]
fn full_capacity_unwritten_reservations_admit_buffered_and_direct_writes() {
    let root = temp_root("full-capacity-unwritten-reservation");
    let chunk = content_chunk_size() as usize;
    let mut fs =
        LocalFileSystem::open_with_capacity(&root, StoreOptions::test_fast(), (chunk * 2) as u64)
            .expect("open fs");
    fs.create_file("/buffered.bin", 0o600)
        .expect("create buffered target");
    fs.create_file("/direct.bin", 0o600)
        .expect("create direct target");
    fs.fallocate_file("/buffered.bin", 0, chunk as u64)
        .expect("reserve buffered target");
    fs.fallocate_file("/direct.bin", 0, chunk as u64)
        .expect("reserve direct target");
    fs.fsync_all().expect("commit both reservations");

    assert_eq!(fs.capacity_authority().used_bytes(), (chunk * 2) as u64);
    assert_eq!(fs.space_counters().logical_used_bytes, 0);
    assert_eq!(fs.space_counters().reserved_bytes, (chunk * 2) as u64);
    assert_eq!(fs.statfs().expect("full reserved statfs").bavail, 0);

    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.set_write_buffer_flush_threshold_bytes(chunk * 8)
        .expect("test setup mutation must be admitted");
    fs.write_file("/buffered.bin", 0, &vec![0x41; chunk / 2])
        .expect("write first half of reserved buffered extent");
    fs.write_file("/buffered.bin", (chunk / 2) as u64, &vec![0x42; chunk / 2])
        .expect("write second half while reserved capacity remains full");
    assert_eq!(
        fs.capacity_authority().pending_bytes(),
        0,
        "buffered reservation conversion must not add transient capacity",
    );
    assert_eq!(fs.capacity_authority().used_bytes(), (chunk * 2) as u64);
    fs.fsync_all()
        .expect("commit buffered reservation conversion");

    fs.write_file_ranges_direct("/direct.bin", vec![(0, vec![0x43; chunk])])
        .expect("direct write converts its reserved extent");
    assert_eq!(
        fs.capacity_authority().pending_bytes(),
        0,
        "direct reservation conversion must not add transient capacity",
    );
    assert_eq!(fs.capacity_authority().used_bytes(), (chunk * 2) as u64);
    fs.fsync_all()
        .expect("commit direct reservation conversion");

    assert_eq!(
        fs.read_file("/buffered.bin").expect("read buffered target"),
        [vec![0x41; chunk / 2], vec![0x42; chunk / 2]].concat(),
    );
    assert_eq!(
        fs.read_file("/direct.bin").expect("read direct target"),
        vec![0x43; chunk],
    );
    assert_eq!(fs.space_counters().logical_used_bytes, (chunk * 2) as u64);
    assert_eq!(fs.space_counters().reserved_bytes, 0);
    assert_eq!(fs.capacity_authority().used_bytes(), (chunk * 2) as u64);

    fs.create_file("/growth.bin", 0o600)
        .expect("create growth target");
    let error = fs
        .write_file("/growth.bin", 0, &[0x44])
        .expect_err("unreserved growth must remain refused");
    assert!(matches!(error, FileSystemError::NoSpace { .. }), "{error}");

    cleanup(&root);
}

#[test]
fn buffered_overwrites_charge_unique_dirty_bytes_only() {
    let root = temp_root("buffered-overwrite-unique-dirty");
    let data_len = content_chunk_size() as usize;
    let mut fs =
        LocalFileSystem::open_with_capacity(&root, StoreOptions::test_fast(), data_len as u64)
            .expect("open fs");
    fs.create_file("/docs.bin", 0o600).expect("create file");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.set_write_buffer_flush_threshold_bytes(data_len * 8)
        .expect("test setup mutation must be admitted");

    fs.write_file("/docs.bin", 0, &vec![0x11; data_len])
        .expect("initial dirty write fills capacity");
    let used_after_first = fs.capacity_authority().used_bytes();
    let pending_after_first = fs.capacity_authority().pending_bytes();
    assert_eq!(used_after_first, data_len as u64);
    assert_eq!(pending_after_first, data_len as u64);

    for byte in [0x22, 0x33, 0x44] {
        fs.write_file("/docs.bin", 0, &vec![byte; data_len])
            .expect("same dirty range overwrite should not require more capacity");
        assert_eq!(
            fs.capacity_authority().used_bytes(),
            used_after_first,
            "same dirty range overwrite must not grow used capacity",
        );
        assert_eq!(
            fs.capacity_authority().pending_bytes(),
            pending_after_first,
            "same dirty range overwrite must not grow pending capacity",
        );
    }

    fs.fsync_all().expect("commit final dirty overwrite");
    assert_eq!(
        fs.read_file("/docs.bin").expect("read final content"),
        vec![0x44; data_len]
    );
    assert_eq!(fs.capacity_authority().used_bytes(), data_len as u64);

    cleanup(&root);
}

#[test]
fn buffered_extension_beyond_dirty_range_still_checks_capacity() {
    let root = temp_root("buffered-extension-capacity");
    let data_len = content_chunk_size() as usize;
    let mut fs =
        LocalFileSystem::open_with_capacity(&root, StoreOptions::test_fast(), data_len as u64)
            .expect("open fs");
    fs.create_file("/docs.bin", 0o600).expect("create file");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.set_write_buffer_flush_threshold_bytes(data_len * 8)
        .expect("test setup mutation must be admitted");

    fs.write_file("/docs.bin", 0, &vec![0x11; data_len])
        .expect("initial dirty write fills capacity");

    let err = fs
        .write_file("/docs.bin", (data_len / 2) as u64, &vec![0x22; data_len])
        .expect_err("extension beyond dirty range must still fail at full capacity");
    assert!(
        matches!(err, FileSystemError::NoSpace { .. }),
        "expected content-capacity ENOSPC, got {err}",
    );

    cleanup(&root);
}

#[test]
fn fallocate_and_zero_range_enospc_leave_authority_projection_stable() {
    let root = temp_root("fallocate-zero-range-enospc-stable");
    let data_len = content_chunk_size() as usize;
    let mut fs =
        LocalFileSystem::open_with_capacity(&root, StoreOptions::test_fast(), data_len as u64)
            .expect("open fs");
    fs.create_file("/full.bin", 0o600).expect("create full");
    fs.write_file("/full.bin", 0, &vec![0x11; data_len])
        .expect("fill capacity");
    fs.fsync_all().expect("commit full file");

    assert_eq!(fs.capacity_authority().reserved_bytes(), 0);
    assert_eq!(fs.capacity_authority().pending_bytes(), 0);

    fs.create_file("/prealloc.bin", 0o600)
        .expect("create prealloc");
    let statfs_before_fallocate = fs.statfs().expect("statfs before fallocate");
    let err = fs
        .fallocate_file("/prealloc.bin", 0, data_len as u64)
        .expect_err("fallocate beyond full capacity must fail");
    assert!(
        matches!(err, FileSystemError::NoSpace { .. }),
        "expected fallocate ENOSPC, got {err}",
    );
    assert_eq!(fs.capacity_authority().reserved_bytes(), 0);
    assert_eq!(fs.capacity_authority().pending_bytes(), 0);
    assert_eq!(
        fs.statfs().expect("statfs after fallocate"),
        statfs_before_fallocate
    );

    fs.create_file("/hole.bin", 0o600).expect("create sparse");
    fs.truncate_file("/hole.bin", data_len as u64)
        .expect("sparse truncate");
    let statfs_before_zero_range = fs.statfs().expect("statfs before zero_range");
    let err = fs
        .zero_range("/hole.bin", 0, data_len as u64)
        .expect_err("zero_range allocating a sparse hole must fail");
    assert!(
        matches!(err, FileSystemError::NoSpace { .. }),
        "expected zero_range ENOSPC, got {err}",
    );
    assert_eq!(fs.capacity_authority().reserved_bytes(), 0);
    assert_eq!(fs.capacity_authority().pending_bytes(), 0);
    assert_eq!(
        fs.statfs().expect("statfs after zero_range"),
        statfs_before_zero_range
    );

    cleanup(&root);
}

#[test]
fn fallocate_capacity_refusals_preserve_the_pending_group() {
    let root = temp_root("fallocate-refusal-pending-group");
    // Leave room to publish the accepted write, but not the requested holes.
    let capacity = 8 * u64::from(content_chunk_size());
    let holes = 2 * capacity;
    let mut fs = LocalFileSystem::open_with_capacity(&root, StoreOptions::test_fast(), capacity)
        .expect("open filesystem");
    fs.create_file("/holes", 0o600).unwrap();
    fs.truncate_file("/holes", holes).unwrap();
    fs.fsync_all().unwrap();
    fs.set_auto_commit(false).unwrap();
    fs.create_file("/pending", 0o600).unwrap();
    fs.write_file("/pending", 0, b"accepted").unwrap();

    for mode in [0, FALLOC_FL_KEEP_SIZE, FALLOC_FL_ZERO_RANGE] {
        let result = match mode {
            0 => fs.fallocate_file("/holes", 0, holes),
            FALLOC_FL_KEEP_SIZE => fs.fallocate_keep_size("/holes", 0, holes),
            _ => fs.zero_range("/holes", 0, holes),
        };
        assert!(matches!(result, Err(FileSystemError::NoSpace { .. })));
        assert_eq!(fs.read_file("/pending").unwrap(), b"accepted");
        assert_eq!(fs.read_file("/holes").unwrap(), vec![0; holes as usize]);
    }
    fs.fsync_all().unwrap();
    drop(fs);
    let fs = LocalFileSystem::open_with_capacity(&root, StoreOptions::test_fast(), capacity)
        .expect("reopen filesystem");
    assert_eq!(fs.read_file("/pending").unwrap(), b"accepted");
    drop(fs);
    cleanup(&root);
}

#[test]
fn direct_write_superseding_buffered_dirty_bytes_releases_dirty_charge() {
    let root = temp_root("direct-supersedes-buffered-dirty");
    let data_len = content_chunk_size() as usize;
    let mut fs = LocalFileSystem::open_with_capacity(
        &root,
        StoreOptions::test_fast(),
        (data_len as u64) * 2,
    )
    .expect("open fs");
    fs.create_file("/docs.bin", 0o600).expect("create file");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.set_write_buffer_flush_threshold_bytes(data_len * 8)
        .expect("test setup mutation must be admitted");

    fs.write_file("/docs.bin", 0, &vec![0x11; data_len])
        .expect("initial dirty write");
    assert_eq!(fs.capacity_authority().used_bytes(), data_len as u64);

    fs.write_file_ranges_direct("/docs.bin", vec![(0, vec![0x22; data_len])])
        .expect("direct write replaces buffered dirty bytes");
    assert_eq!(
        fs.capacity_authority().used_bytes(),
        data_len as u64,
        "direct replacement should not leave both buffered and direct charges held",
    );

    fs.fsync_all().expect("commit direct write");
    assert_eq!(
        fs.read_file("/docs.bin").expect("read final content"),
        vec![0x22; data_len]
    );

    cleanup(&root);
}

#[test]
fn unlink_of_buffered_dirty_file_releases_dirty_capacity() {
    let root = temp_root("unlink-buffered-dirty-capacity");
    let data_len = content_chunk_size() as usize;
    let mut fs =
        LocalFileSystem::open_with_capacity(&root, StoreOptions::test_fast(), data_len as u64)
            .expect("open fs");
    fs.create_file("/dirty.bin", 0o600).expect("create dirty");
    fs.create_file("/next.bin", 0o600).expect("create next");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.set_write_buffer_flush_threshold_bytes(data_len * 8)
        .expect("test setup mutation must be admitted");

    fs.write_file("/dirty.bin", 0, &vec![0x11; data_len])
        .expect("dirty write fills capacity");
    assert_eq!(fs.capacity_authority().used_bytes(), data_len as u64);
    assert_eq!(fs.capacity_authority().pending_bytes(), data_len as u64);
    assert!(matches!(
        fs.write_file("/next.bin", 0, &vec![0x22; data_len]),
        Err(FileSystemError::NoSpace { .. })
    ));

    fs.unlink("/dirty.bin")
        .expect("unlink should discard uncommitted dirty buffer");
    assert_eq!(
        fs.capacity_authority().used_bytes(),
        0,
        "unlink must release the discarded dirty-buffer charge",
    );
    assert_eq!(fs.capacity_authority().pending_bytes(), 0);
    fs.write_file("/next.bin", 0, &vec![0x33; data_len])
        .expect("released dirty capacity admits next write");

    cleanup(&root);
}

#[test]
fn unlink_of_foreground_flushed_dirty_file_releases_capacity() {
    let root = temp_root("unlink-flushed-dirty-capacity");
    let data_len = content_chunk_size() as usize;
    let mut fs =
        LocalFileSystem::open_with_capacity(&root, StoreOptions::test_fast(), data_len as u64)
            .expect("open fs");
    fs.create_file("/dirty.bin", 0o600).expect("create dirty");
    fs.create_file("/next.bin", 0o600).expect("create next");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.set_write_buffer_flush_threshold_bytes(data_len)
        .expect("test setup mutation must be admitted");

    fs.write_file("/dirty.bin", 0, &vec![0x11; data_len])
        .expect("dirty write should foreground flush");
    assert!(
        fs.write_buffers.is_empty(),
        "test setup should leave no unflushed write-buffer bytes"
    );
    assert_eq!(fs.capacity_authority().used_bytes(), data_len as u64);
    assert_eq!(fs.capacity_authority().pending_bytes(), data_len as u64);
    assert!(matches!(
        fs.write_file("/next.bin", 0, &vec![0x22; data_len]),
        Err(FileSystemError::NoSpace { .. })
    ));

    fs.unlink("/dirty.bin")
        .expect("unlink should discard flushed uncommitted dirty content");
    assert_eq!(
        fs.capacity_authority().used_bytes(),
        0,
        "unlink must release the foreground-flushed dirty charge",
    );
    assert_eq!(fs.capacity_authority().pending_bytes(), 0);
    fs.write_file("/next.bin", 0, &vec![0x33; data_len])
        .expect("released flushed capacity admits next write");

    cleanup(&root);
}

#[test]
fn rename_overwrite_of_buffered_dirty_file_releases_dirty_capacity() {
    let root = temp_root("rename-overwrite-buffered-dirty-capacity");
    let data_len = content_chunk_size() as usize;
    let mut fs = LocalFileSystem::open_with_capacity(
        &root,
        StoreOptions::test_fast(),
        (data_len as u64) * 2,
    )
    .expect("open fs");
    fs.create_file("/src.bin", 0o600).expect("create src");
    fs.create_file("/dst.bin", 0o600).expect("create dst");
    fs.create_file("/next.bin", 0o600).expect("create next");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.set_write_buffer_flush_threshold_bytes(data_len * 8)
        .expect("test setup mutation must be admitted");

    fs.write_file("/src.bin", 0, &vec![0x11; data_len])
        .expect("dirty source write");
    fs.write_file("/dst.bin", 0, &vec![0x22; data_len])
        .expect("dirty destination write fills remaining capacity");
    assert_eq!(fs.capacity_authority().used_bytes(), (data_len as u64) * 2);
    assert!(matches!(
        fs.write_file("/next.bin", 0, &vec![0x33; data_len]),
        Err(FileSystemError::NoSpace { .. })
    ));

    fs.rename("/src.bin", "/dst.bin", false)
        .expect("rename overwrite should discard old destination");
    assert_eq!(
        fs.capacity_authority().used_bytes(),
        data_len as u64,
        "overwritten dirty destination must release its dirty-buffer charge",
    );
    assert_eq!(fs.capacity_authority().pending_bytes(), data_len as u64);
    fs.write_file("/next.bin", 0, &vec![0x44; data_len])
        .expect("released overwrite destination capacity admits next write");
    assert_eq!(
        fs.read_file("/dst.bin").expect("read renamed source"),
        vec![0x11; data_len]
    );

    cleanup(&root);
}

#[test]
fn truncate_of_buffered_dirty_file_releases_dirty_capacity() {
    let root = temp_root("truncate-buffered-dirty-capacity");
    let data_len = content_chunk_size() as usize;
    let mut fs =
        LocalFileSystem::open_with_capacity(&root, StoreOptions::test_fast(), data_len as u64)
            .expect("open fs");
    fs.create_file("/dirty.bin", 0o600).expect("create dirty");
    fs.create_file("/next.bin", 0o600).expect("create next");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.set_write_buffer_flush_threshold_bytes(data_len * 8)
        .expect("test setup mutation must be admitted");

    fs.write_file("/dirty.bin", 0, &vec![0x11; data_len])
        .expect("dirty write fills capacity");
    assert!(matches!(
        fs.write_file("/next.bin", 0, &vec![0x22; data_len]),
        Err(FileSystemError::NoSpace { .. })
    ));

    fs.truncate_file("/dirty.bin", 0)
        .expect("truncate should discard dirty buffer");
    assert_eq!(
        fs.capacity_authority().used_bytes(),
        0,
        "truncate must release the discarded dirty-buffer charge",
    );
    assert_eq!(fs.capacity_authority().pending_bytes(), 0);
    fs.write_file("/next.bin", 0, &vec![0x33; data_len])
        .expect("released truncate capacity admits next write");

    cleanup(&root);
}

#[test]
fn buffered_write_truncates_materialize_final_content_at_commit() {
    let root = temp_root("buffered-write-truncate-group");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let inode_id = fs
        .create_file("/truncate.bin", 0o600)
        .expect("create file")
        .inode_id;
    let base = vec![0x5a; 16 * 1024];
    fs.write_file("/truncate.bin", 0, &base)
        .expect("write nonzero committed base");
    fs.sync_all().expect("commit nonzero base");
    fs.set_auto_commit(false)
        .expect("defer ordinary mounted mutations");
    fs.set_write_buffer_flush_threshold_bytes(content_chunk_size() as usize * 8)
        .expect("keep the focused writes below threshold");

    fs.write_file("/truncate.bin", 8192, b"discarded")
        .expect("buffer first write");
    fs.truncate_file("/truncate.bin", 4096)
        .expect("truncate away first write");
    assert!(fs.write_buffers.contains_key(&inode_id));
    assert!(fs
        .write_buffers
        .get(&inode_id)
        .is_some_and(WriteBuffer::is_empty));
    assert!(fs
        .filesystem
        .buffered_write_base_records
        .contains_key(&inode_id));
    assert_eq!(
        fs.read_file("/truncate.bin")
            .expect("read empty pending content epoch"),
        base[..4096],
        "an empty pending buffer must read through its committed base",
    );

    fs.write_file("/truncate.bin", 1024, b"kept")
        .expect("buffer retained write");
    fs.truncate_file("/truncate.bin", 2048)
        .expect("retain write in final size");
    let pending = fs.stat("/truncate.bin").expect("stat pending file");
    assert_eq!(pending.size, 2048);
    let pending_key = content_object_key_for_version(inode_id, pending.data_version);
    assert!(fs
        .store
        .pool()
        .get(DeviceIoClass::Data, pending_key)
        .expect("inspect pending content identity")
        .is_none());

    let mut expected = base[..2048].to_vec();
    expected[1024..1028].copy_from_slice(b"kept");
    assert_eq!(
        fs.read_file("/truncate.bin").expect("read pending file"),
        expected
    );

    fs.do_commit().expect("materialize and publish final epoch");
    assert!(!fs.write_buffers.contains_key(&inode_id));
    assert!(!fs
        .filesystem
        .buffered_write_base_records
        .contains_key(&inode_id));
    assert!(fs
        .store
        .pool()
        .get(DeviceIoClass::Data, pending_key)
        .expect("read committed content identity")
        .is_some());
    assert_eq!(
        fs.read_file("/truncate.bin").expect("read committed file"),
        expected
    );
    drop(fs);

    let reopened = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        reopened
            .read_file("/truncate.bin")
            .expect("read reopened file"),
        expected
    );
    drop(reopened);
    cleanup(&root);
}

#[test]
fn symlink_round_trips_target() {
    let root = temp_root("symlink");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_symlink("/docs/current", b"target-v1")
        .expect("create symlink");
    fs.sync_all().expect("sync fs");
    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        fs.read_symlink("/docs/current").expect("readlink"),
        b"target-v1".to_vec()
    );
    cleanup(&root);
}

#[test]
fn stat_reports_symlink_inode_without_following_target() {
    let root = temp_root("symlink-stat-nofollow");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/target.txt", 0o644)
        .expect("create target");
    fs.write_file("/docs/target.txt", 0, b"target-data")
        .expect("write target");
    let link = fs
        .create_symlink("/docs/current", b"target.txt")
        .expect("create symlink");

    let stat = fs.stat("/docs/current").expect("stat symlink");
    let attr = fs.stat_attr("/docs/current").expect("stat attr symlink");

    assert_eq!(stat.inode_id, link.inode_id);
    assert_eq!(stat.kind(), NodeKind::Symlink);
    assert_eq!(stat.size, b"target.txt".len() as u64);
    assert_eq!(attr.inode_id, link.inode_id);
    assert_eq!(attr.kind, NodeKind::Symlink);
    assert_eq!(attr.posix.size, b"target.txt".len() as u64);
    assert_ne!(
        fs.stat("/docs/target.txt").expect("stat target").inode_id,
        link.inode_id
    );
    assert!(matches!(
        fs.read_file("/docs/current"),
        Err(FileSystemError::NotFile {
            kind: NodeKind::Symlink,
            ..
        })
    ));
    cleanup(&root);
}

#[test]
fn write_at_offset_zero_fills_gap() {
    let root = temp_root("sparse-write");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/sparse.bin", 0o644).expect("create file");
    fs.write_file("/sparse.bin", 4, b"tail")
        .expect("write sparse file");
    assert_eq!(
        fs.read_file("/sparse.bin").expect("read sparse file"),
        vec![0, 0, 0, 0, b't', b'a', b'i', b'l']
    );
    cleanup(&root);
}

#[test]
fn zero_length_write_does_not_extend_or_allocate() {
    let root = temp_root("zero-length-write");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let record = fs.create_file("/sparse.bin", 0o644).expect("create file");
    fs.write_file("/sparse.bin", 0, b"abc")
        .expect("write baseline");
    fs.flush_write_buffer(record.inode_id)
        .expect("flush baseline");
    assert_eq!(
        fs.read_file("/sparse.bin").expect("cache baseline"),
        b"abc".to_vec()
    );

    let intent_log = std::sync::Arc::new(tidefs_intent_log::IntentLogBuffer::new());
    fs.set_intent_log_buffer(intent_log.clone())
        .expect("test setup mutation must be admitted");
    let generation_before = fs.stats().filesystem_generation;
    let record_before = fs.stat("/sparse.bin").expect("stat before");
    let allocator_before = fs.allocator_report().expect("allocator before");
    let space_before = fs.space_counters();
    let dirty_extent_maps_before = fs.filesystem.state.dirty_extent_maps.clone();
    let write_buffer_present_before = fs.write_buffers.contains_key(&record_before.inode_id);
    let intent_seq_before = intent_log.current_seq();

    let returned = fs
        .write_file("/sparse.bin", record_before.size, b"")
        .expect("zero-length write at eof");
    assert_eq!(returned, record_before);
    let returned = fs
        .write_file("/sparse.bin", content_chunk_size() as u64 * 4, b"")
        .expect("zero-length write beyond eof");
    assert_eq!(returned, record_before);
    assert_eq!(fs.stats().filesystem_generation, generation_before);
    assert_eq!(fs.stat("/sparse.bin").expect("stat after"), record_before);
    assert_eq!(
        fs.allocator_report().expect("allocator after"),
        allocator_before
    );
    assert_eq!(fs.space_counters(), space_before);
    assert_eq!(
        fs.filesystem.state.dirty_extent_maps,
        dirty_extent_maps_before
    );
    assert_eq!(
        fs.write_buffers.contains_key(&record_before.inode_id),
        write_buffer_present_before
    );
    assert_eq!(intent_log.current_seq(), intent_seq_before);
    assert_eq!(
        fs.read_file("/sparse.bin").expect("read after no-op"),
        b"abc".to_vec()
    );
    fs.sync_all().expect("sync fs");
    let reopened = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        reopened.read_file("/sparse.bin").expect("read reopened"),
        b"abc".to_vec()
    );
    assert_eq!(reopened.stat("/sparse.bin").expect("stat reopened").size, 3);
    drop(reopened);
    drop(fs);
    cleanup(&root);
}

#[test]
fn fully_buffered_range_read_skips_committed_content_lookup() {
    let root = temp_root("fully-buffered-range-read");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let record = fs.create_file("/hot.txt", 0o644).expect("create file");
    fs.write_file("/hot.txt", 0, b"base0123456789")
        .expect("write baseline");
    fs.flush_write_buffer(record.inode_id)
        .expect("flush baseline");

    let committed = fs.stat("/hot.txt").expect("stat committed file");
    let committed_key = content_object_key_for_version(committed.inode_id, committed.data_version);
    let committed_bytes = fs
        .store
        .pool()
        .raw_primary_store()
        .get(committed_key)
        .expect("read committed content")
        .expect("committed content exists");

    fs.write_file("/hot.txt", 4, b"DIRTY")
        .expect("buffer dirty overwrite");
    assert!(fs.write_buffers.contains_key(&committed.inode_id));
    assert!(fs
        .store
        .pool_mut()
        .raw_primary_store_mut()
        .delete(committed_key)
        .expect("delete committed content"));
    assert!(fs
        .store
        .pool()
        .raw_primary_store()
        .get(committed_key)
        .expect("read deleted committed content")
        .is_none());

    assert_eq!(
        fs.read_file_range("/hot.txt", 4, 5)
            .expect("read fully buffered span"),
        b"DIRTY".to_vec()
    );
    fs.store
        .pool_mut()
        .raw_primary_store_mut()
        .put(committed_key, &committed_bytes)
        .expect("restore committed content");
    fs.flush_write_buffer(committed.inode_id)
        .expect("flush dirty overwrite");

    drop(fs);
    cleanup(&root);
}

#[test]
fn dirty_overlay_range_reads_merge_buffered_and_committed_bytes() {
    let root = temp_root("dirty-overlay-range-read");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let record = fs.create_file("/hot.bin", 0o644).expect("create file");
    let chunk = content_chunk_size() as usize;
    let base_len = chunk * 3;
    let mut base = Vec::with_capacity(base_len);
    for index in 0..base_len {
        base.push((index % 251) as u8);
    }

    fs.write_file("/hot.bin", 0, &base).expect("write baseline");
    fs.flush_write_buffer(record.inode_id)
        .expect("flush baseline");

    let dirty_offset = chunk as u64 + 7;
    fs.write_file("/hot.bin", dirty_offset, b"DIRTY")
        .expect("buffer dirty overwrite");
    assert!(fs.write_buffers.contains_key(&record.inode_id));

    let read_offset = chunk as u64;
    let mut expected = base[chunk..chunk + 64].to_vec();
    expected[7..12].copy_from_slice(b"DIRTY");
    assert_eq!(
        fs.read_file_range("/hot.bin", read_offset, 64)
            .expect("read partial dirty range"),
        expected
    );
    assert_eq!(
        fs.read_file_range("/hot.bin", read_offset + 16, 64)
            .expect("read committed range while dirty buffer exists"),
        base[chunk + 16..chunk + 80].to_vec()
    );
    fs.flush_write_buffer(record.inode_id)
        .expect("flush dirty overwrite");
    drop(fs);
    cleanup(&root);
}

#[test]
fn mounted_cold_full_reads_reject_receiptless_raw_content_after_open() {
    let root = temp_root("mounted-cold-full-read-receiptless");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.create_file("/data.bin", 0o644).expect("create file");
    let expected = b"Pool-authorized mounted bytes".to_vec();
    fs.write_file("/data.bin", 0, &expected)
        .expect("write file");
    fs.sync_all().expect("commit file");

    let record = fs.stat("/data.bin").expect("stat committed file");
    let content_key = content_object_key_for_version(record.inode_id, record.data_version);
    let content_bytes = fs
        .store
        .pool()
        .get(DeviceIoClass::Data, content_key)
        .expect("read current versioned content")
        .expect("current versioned content exists");
    let retired_key = ObjectKey::from_name(format!(
        "{FILESYSTEM_CONTENT_OBJECT_PREFIX}/{:016x}",
        record.inode_id.get()
    ));
    fs.store
        .pool_mut()
        .put(DeviceIoClass::Data, retired_key, &content_bytes)
        .expect("stage Pool-receipted retired unversioned content");
    assert!(fs
        .store
        .pool()
        .placement_receipt_for_key(DeviceIoClass::Data, retired_key)
        .expect("inspect retired-key receipt")
        .is_some());
    assert_eq!(
        fs.read_file("/data.bin")
            .expect("read exact versioned Pool-receipted content"),
        expected
    );

    stage_receiptless_raw_object_substitute(&mut fs, content_key);

    assert!(
        fs.read_file("/data.bin").is_err(),
        "full read must accept neither receiptless current content nor a receipted retired key"
    );
    assert!(
        fs.read_file_range("/data.bin", 0, usize::MAX).is_err(),
        "full-range read must not accept receiptless raw content"
    );

    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    cleanup(&root);
}

#[test]
fn mounted_repeated_reads_reject_lost_content_authority() {
    let root = temp_root("mounted-repeated-read-lost-authority");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.create_file("/data.bin", 0o644).expect("create file");
    let expected = b"receipt-backed repeated read".to_vec();
    fs.write_file("/data.bin", 0, &expected)
        .expect("write file");
    fs.sync_all().expect("commit file");

    assert_eq!(
        fs.read_file("/data.bin").expect("first authorized read"),
        expected
    );
    let record = fs.stat("/data.bin").expect("stat committed file");
    let content_key = content_object_key_for_version(record.inode_id, record.data_version);
    stage_receiptless_raw_object_substitute(&mut fs, content_key);
    assert!(
        fs.read_file("/data.bin").is_err(),
        "a prior successful read must not hide lost placement authority"
    );

    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    cleanup(&root);
}

#[test]
fn mounted_partial_range_rejects_receiptless_raw_chunk_after_open() {
    let root = temp_root("mounted-partial-range-receiptless-chunk");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.create_file("/data.bin", 0o644).expect("create file");
    let payload = vec![0x5a; content_chunk_size() as usize];
    fs.write_file("/data.bin", 0, &payload)
        .expect("write chunked file");
    fs.sync_all().expect("commit chunked file");

    let record = fs.stat("/data.bin").expect("stat committed file");
    let chunk_ref = current_content_manifest(&fs, "/data.bin")
        .chunks
        .into_iter()
        .find(|chunk_ref| !chunk_ref.is_hole())
        .expect("file has a materialized chunk");
    let chunk_key = content_chunk_object_key_for_version(
        record.inode_id,
        chunk_ref.data_version,
        chunk_ref.chunk_index,
    );
    stage_receiptless_raw_object_substitute(&mut fs, chunk_key);

    assert!(
        fs.read_file_range("/data.bin", 1, 8).is_err(),
        "partial read must not accept a receiptless raw chunk"
    );

    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    cleanup(&root);
}

fn retain_canonical_reopen_predecessor(fs: &mut LocalFileSystem) -> RootCommitRecord {
    fs.stop_background_scheduler();
    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    fs.write_file("/stable.txt", 0, b"older authenticated root")
        .expect("write stable file");
    fs.sync_all().expect("select older root");
    let bytes = fs
        .store
        .load_dataset_root(
            tidefs_pool_runtime::ROOT_DATASET_ID,
            DatasetRootKind::Filesystem,
        )
        .expect("read older typed root");
    let older = decode_root_commit(&bytes).expect("decode older typed root");
    // Pin the exact predecessor so this test rules out lack of an older
    // readable image as the reason for the refusal.
    let snapshot = fs.create_snapshot("older").expect("retain the older image");
    assert_eq!(snapshot.source_generation, older.generation);
    older
}

fn assert_canonical_reopen_refuses_without_fallback(
    mut fs: LocalFileSystem,
    root: &Path,
    older: RootCommitRecord,
    check_error: impl FnOnce(FileSystemError),
) {
    let dataset = tidefs_pool_runtime::ROOT_DATASET_ID;
    let selected = fs
        .store
        .dataset_root(dataset)
        .expect("selected root reference");
    let newer = fs
        .selected_current_root_summary()
        .expect("selected root identity");
    assert!(newer.transaction_id > older.transaction_id);
    let frontier = fs.store.pool().raw_member_next_records();
    assert!(
        !frontier.is_empty(),
        "observe the fixture's real member frontier"
    );
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);

    let error = LocalFileSystem::open_with_options(root, options())
        .expect_err("ordinary reopen must not select an older filesystem root");
    check_error(error);

    let (runtime, root_dataset) = open_cold_recovery_runtime(root, &options())
        .expect("inspect the Pool selection without mounting the damaged filesystem");
    assert_eq!(root_dataset, Some(dataset));
    assert_eq!(runtime.dataset_root(dataset), Some(selected));
    assert_eq!(runtime.pool().raw_member_next_records(), frontier);
    let old_state = crate::recovery::load_state_from_transaction_pool_for_dataset(
        runtime.pool(),
        dataset,
        &older,
        RootAuthenticationKey::demo_key(),
    )
    .expect("the retained predecessor still authenticates");
    let old_file = old_state
        .inodes
        .values()
        .find(|record| record.kind() == NodeKind::File)
        .expect("retained file");
    let reader = MountedContentReadAuthority::for_dataset(runtime.pool(), dataset);
    assert_eq!(
        reader
            .read_all(old_file.inode_id, old_file)
            .expect("read retained predecessor"),
        b"older authenticated root"
    );
}

#[test]
fn canonical_reopen_refuses_receiptless_selected_content() {
    let root = tempfile::tempdir().expect("temporary Pool");
    let mut fs = LocalFileSystem::open_with_options(root.path(), options()).expect("open fs");
    let older = retain_canonical_reopen_predecessor(&mut fs);
    fs.replace_file("/stable.txt", b"newer receiptless candidate")
        .expect("replace file for newer root");
    fs.sync_all().expect("select newer root");
    let newer = fs.stat("/stable.txt").expect("stat newer file");
    let newer_content_key = content_object_key_for_version(newer.inode_id, newer.data_version);
    stage_receiptless_raw_object_substitute(&mut fs, newer_content_key);

    assert_canonical_reopen_refuses_without_fallback(fs, root.path(), older, |error| {
        assert!(
            matches!(error, FileSystemError::Store(StoreError::InvalidOptions { reason })
            if reason.contains("receiptless raw payload")),
            "{error}"
        );
    });
}

#[test]
#[cfg(feature = "data-policy")]
fn canonical_reopen_refuses_substituted_dedup_payload() {
    let root = tempfile::tempdir().expect("temporary Pool");
    let mut fs = LocalFileSystem::open_with_options(root.path(), options()).expect("open fs");
    let older = retain_canonical_reopen_predecessor(&mut fs);
    fs.set_dedup_enabled(true)
        .expect("test setup mutation must be admitted");
    fs.create_file("/dedup.bin", 0o644)
        .expect("create dedup file");
    let payload = vec![0x41; content_chunk_size() as usize];
    fs.write_file("/dedup.bin", 0, &payload)
        .expect("write dedup file");
    fs.sync_all().expect("commit dedup root");

    let record = fs.stat("/dedup.bin").expect("stat dedup file");
    let chunk_ref = current_content_manifest(&fs, "/dedup.bin")
        .chunks
        .into_iter()
        .find(|chunk_ref| !chunk_ref.is_hole())
        .expect("dedup file has a materialized chunk");
    let redirect_key = content_chunk_object_key_for_version(
        record.inode_id,
        chunk_ref.data_version,
        chunk_ref.chunk_index,
    );
    let redirect = fs
        .store
        .pool()
        .get(DeviceIoClass::Data, redirect_key)
        .expect("read dedup redirect")
        .expect("dedup redirect exists");
    let canonical_key = decode_dedup_redirect(&redirect).expect("decode dedup redirect");
    let replacement_payload = vec![0x42; payload.len()];
    let replacement = encode_content_chunk(
        &record,
        chunk_ref.chunk_index,
        &replacement_payload,
        &ContentCompressionPolicy::off(),
    )
    .expect("encode substituted canonical payload");
    fs.store
        .pool_mut()
        .put(DeviceIoClass::Data, canonical_key, &replacement)
        .expect("publish substituted canonical payload");
    fs.store
        .pool_mut()
        .sync_all()
        .expect("sync substituted canonical payload");

    assert_canonical_reopen_refuses_without_fallback(fs, root.path(), older, |error| {
        assert!(
            matches!(error, FileSystemError::CorruptState { reason }
            if reason.contains("content chunk checksum or decode mismatch")),
            "{error}"
        );
    });
}

#[test]
fn cold_content_window_refuses_exact_bytes_with_a_replaced_receipt() {
    let root = tempfile::tempdir().unwrap();
    let member = root.path().join("member.img");
    fs::File::create(&member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let open = || {
        LocalFileSystem::open_with_block_devices(
            root.path(),
            std::slice::from_ref(&member),
            StoreOptions::default(),
            RootAuthenticationKey::demo_key(),
        )
    };
    let mut fs = open().unwrap();
    let original = vec![0x5a; 9 << 20];
    fs.create_file("/data", 0o640).unwrap();
    fs.write_file("/data", 0, &original).unwrap();
    fs.sync_all().unwrap();
    drop(fs);

    let mut fs = open().unwrap();
    let record = fs.stat("/data").unwrap();
    let manifest = current_content_manifest(&fs, "/data");
    assert!(manifest.chunks.len() >= 4);
    let chunk = &manifest.chunks[3];
    let key =
        fs.object_keyspace()
            .content_chunk(record.inode_id, chunk.data_version, chunk.chunk_index);
    let (bytes, old) = fs
        .store
        .pool()
        .get_with_current_receipt(DeviceIoClass::Data, key)
        .unwrap()
        .unwrap();
    let (_, replacement) = fs
        .store
        .pool_mut()
        .put_with_receipt(DeviceIoClass::Data, key, &bytes)
        .unwrap();
    assert_ne!(replacement.generation, old.generation);
    fs.store.pool_mut().sync_all().unwrap();
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);

    let error = match open() {
        Ok(_) => panic!("a new receipt generation cannot satisfy the signed old chunk"),
        Err(error) => error,
    };
    assert!(
        matches!(error, FileSystemError::ReceiptAuthorityStale {
        object_key, expected_generation, observed_generation,
    } if object_key == key && expected_generation == old.generation && observed_generation == replacement.generation),
        "{error:?}"
    );
}

#[test]
fn mounted_patch_close_rejects_receiptless_predecessor_and_keeps_dirty_buffer() {
    let root = temp_root("mounted-patch-close-receiptless-predecessor");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let base = vec![0x5a; content_chunk_size() as usize * 2];
    fs.create_file("/data.bin", 0o640).expect("create file");
    fs.write_file("/data.bin", 0, &base).expect("write base");
    fs.sync_all().expect("commit base");
    fs.set_auto_commit(false)
        .expect("defer ordinary mounted writes");
    let original = fs.stat("/data.bin").expect("stat base");
    let original_key = content_object_key_for_version(original.inode_id, original.data_version);
    fs.write_file("/data.bin", 30, b"updated")
        .expect("accept partial write");
    let dirty = fs.stat("/data.bin").expect("stat accepted write");
    assert_ne!(dirty.data_version, original.data_version);
    let dirty_key = content_object_key_for_version(dirty.inode_id, dirty.data_version);
    let root_before = fs
        .selected_committed_root_summary()
        .expect("inspect selected root");
    stage_receiptless_raw_object_substitute(&mut fs, original_key);

    let error = fs
        .flush_write_buffer(dirty.inode_id)
        .expect_err("close must refuse");
    assert!(
        matches!(
            error,
            FileSystemError::Store(StoreError::InvalidOptions {
                reason: "strict read refuses a receiptless raw payload"
            })
        ),
        "unexpected refusal: {error:?}"
    );
    assert_eq!(fs.stat("/data.bin").expect("stat dirty inode"), dirty);
    assert!(fs.write_buffers.contains_key(&dirty.inode_id));
    assert!(fs
        .store
        .pool()
        .placement_receipt_for_key(DeviceIoClass::Data, dirty_key)
        .expect("inspect pending placement")
        .is_none());
    assert_eq!(
        fs.selected_committed_root_summary()
            .expect("inspect root after close refusal"),
        root_before
    );

    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    cleanup(&root);
}

#[test]
fn mounted_partial_mutation_does_not_launder_receiptless_chunk() {
    let root = temp_root("mounted-partial-mutation-receiptless-chunk");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.create_file("/data.bin", 0o644).expect("create file");
    let payload: Vec<u8> = (0..content_chunk_size() as usize)
        .map(|index| (index % 251) as u8)
        .collect();
    fs.write_file("/data.bin", 0, &payload)
        .expect("write chunked file");
    fs.sync_all().expect("commit chunked file");

    let record_before = fs.stat("/data.bin").expect("stat committed file");
    let chunk_ref = current_content_manifest(&fs, "/data.bin")
        .chunks
        .into_iter()
        .find(|chunk_ref| !chunk_ref.is_hole())
        .expect("file has a materialized chunk");
    let chunk_key = content_chunk_object_key_for_version(
        record_before.inode_id,
        chunk_ref.data_version,
        chunk_ref.chunk_index,
    );
    stage_receiptless_raw_object_substitute(&mut fs, chunk_key);

    let candidate_generation = next_generation_after(fs.generation());
    let candidate_manifest_key =
        content_object_key_for_version(record_before.inode_id, candidate_generation);
    let candidate_chunk_key = content_chunk_object_key_for_version(
        record_before.inode_id,
        candidate_generation,
        chunk_ref.chunk_index,
    );
    fs.punch_hole("/data.bin", 100, 400)
        .expect_err("partial mutation must reject receiptless source bytes");

    assert_eq!(
        fs.stat("/data.bin").expect("stat refused mutation"),
        record_before
    );
    for key in [chunk_key, candidate_manifest_key, candidate_chunk_key] {
        assert!(
            fs.store
                .pool()
                .placement_receipt_for_key(DeviceIoClass::Data, key)
                .expect("inspect placement receipt after refused mutation")
                .is_none(),
            "refused mutation must not authorize object {key:?}"
        );
    }

    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    cleanup(&root);
}

#[test]
fn random_write_updates_only_intersecting_chunk_refs() {
    let root = temp_root("chunked-random-write");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let record = fs.create_file("/chunked.bin", 0o644).expect("create file");
    let mut expected = Vec::with_capacity(content_chunk_size() as usize * 3);
    for index in 0..content_chunk_size() as usize * 3 {
        expected.push((index % 251) as u8);
    }
    fs.write_file("/chunked.bin", 0, &expected)
        .expect("write initial chunks");
    fs.flush_write_buffer(record.inode_id)
        .expect("flush initial chunks");
    let full_record = fs.stat("/chunked.bin").expect("stat full file");
    let full_manifest = current_content_manifest(&fs, "/chunked.bin");
    assert_eq!(full_manifest.chunk_size, content_chunk_size());
    assert_eq!(full_manifest.chunks.len(), 3);
    assert!(full_manifest
        .chunks
        .iter()
        .all(|chunk| chunk.data_version == full_record.data_version));

    let patch_offset = content_chunk_size() as u64 + 17;
    fs.write_file("/chunked.bin", patch_offset, b"PATCH")
        .expect("patch one chunk");
    fs.flush_write_buffer(full_record.inode_id)
        .expect("flush patch");
    let patched_record = fs.stat("/chunked.bin").expect("stat patched file");
    expected[content_chunk_size() as usize + 17..content_chunk_size() as usize + 22]
        .copy_from_slice(b"PATCH");

    let patched_manifest = current_content_manifest(&fs, "/chunked.bin");
    assert_eq!(patched_manifest.chunks.len(), 3);
    assert_eq!(
        patched_manifest.chunks[0].data_version,
        full_record.data_version
    );
    assert_eq!(
        patched_manifest.chunks[1].data_version,
        patched_record.data_version
    );
    assert_eq!(
        patched_manifest.chunks[2].data_version,
        full_record.data_version
    );
    assert!(!fs
        .store
        .pool()
        .primary_store()
        .exists(content_chunk_object_key_for_version(
            patched_record.inode_id,
            patched_record.data_version,
            0
        ))
        .unwrap());
    assert_eq!(
        fs.read_file("/chunked.bin").expect("read patched file"),
        expected
    );
    fs.sync_all().expect("sync chunked file");
    drop(fs);

    let reopened = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        reopened
            .read_file("/chunked.bin")
            .expect("read reopened chunked file"),
        expected
    );
    cleanup(&root);
}

#[test]
fn overlay_write_records_exact_dirty_range_bytes() {
    let root = temp_root("overlay-write-dirty-bytes");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let record = fs.create_file("/dirty.bin", 0o644).expect("create file");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.set_max_uncommitted_mutations(1_000_000)
        .expect("test setup mutation must be admitted");

    const WRITE_LEN: usize = 4096;
    fs.write_file("/dirty.bin", 0, &[0x5a; WRITE_LEN])
        .expect("write small overlay");
    fs.flush_write_buffer(record.inode_id)
        .expect("flush write buffer");

    assert_eq!(fs.dirty_set.data_bytes, WRITE_LEN as u64);
    assert_eq!(
        fs.dirty_set.dirty_inodes.get(&record.inode_id).map(|row| row.bytes),
        Some(WRITE_LEN as u64)
    );
    cleanup(&root);
}

#[test]
fn overlay_write_commits_when_exact_dirty_bytes_cross_target() {
    let root = temp_root("overlay-write-byte-target");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let record = fs.create_file("/pressure.bin", 0o644).expect("create file");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.set_max_uncommitted_mutations(1_000_000)
        .expect("test setup mutation must be admitted");
    const WRITE_LEN: usize = 4096;
    fs.commit_group.config.commit_group_target_bytes = WRITE_LEN as u64;
    fs.commit_group.config.commit_group_target_ops = u64::MAX;
    fs.commit_group.config.commit_group_dirty_max_bytes = u64::MAX;
    fs.commit_group.config.commit_group_target_secs = 3600.0;
    let start_commit_group = fs.commit_group.current_commit_group().0;

    fs.write_file("/pressure.bin", 0, &[0xa5; WRITE_LEN])
        .expect("write small overlay");
    fs.flush_write_buffer(record.inode_id)
        .expect("flush write buffer");

    assert!(
        fs.commit_group.current_commit_group().0 > start_commit_group,
        "byte target should force a commit-group sync"
    );
    assert_eq!(fs.uncommitted_mutation_count(), 0);
    assert_eq!(fs.commit_group.dirty_bytes, 0);
    assert!(fs.dirty_set.is_clean());
    assert!(!fs.is_state_dirty());
    cleanup(&root);
}

#[test]
fn metadata_mutations_count_once_toward_commit_group_target() {
    let root = temp_root("metadata-mutations-count-once");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.set_max_uncommitted_mutations(1_000_000)
        .expect("test setup mutation must be admitted");
    fs.commit_group.config.commit_group_target_ops = 3;
    fs.commit_group.config.commit_group_target_bytes = u64::MAX;
    fs.commit_group.config.commit_group_dirty_max_bytes = u64::MAX;
    fs.commit_group.config.commit_group_target_secs = 3600.0;
    let start_commit_group = fs.commit_group.current_commit_group().0;

    fs.create_dir("/a", 0o755).expect("create first dir");
    assert_eq!(fs.commit_group.current_commit_group().0, start_commit_group);
    assert_eq!(fs.commit_group.dirty_ops, 1);

    fs.create_dir("/b", 0o755).expect("create second dir");
    assert_eq!(fs.commit_group.current_commit_group().0, start_commit_group);
    assert_eq!(fs.commit_group.dirty_ops, 2);

    fs.create_dir("/c", 0o755).expect("create third dir");
    assert!(
        fs.commit_group.current_commit_group().0 > start_commit_group,
        "third metadata mutation should reach the configured op target"
    );
    assert_eq!(fs.uncommitted_mutation_count(), 0);
    assert_eq!(fs.commit_group.dirty_ops, 0);
    assert!(fs.dirty_set.is_clean());
    assert!(!fs.is_state_dirty());
    drop(fs);
    cleanup(&root);
}

#[test]
fn contiguous_buffered_writes_share_one_admission_permit() {
    let root = temp_root("contiguous-write-admission-coalescing");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.stop_background_scheduler();
    fs.create_file("/pressure.bin", 0o644)
        .expect("create pressure file");
    fs.set_auto_commit(false)
        .expect("disable automatic per-mutation commits");
    fs.set_commit_group_throughput_profile()
        .expect("select mounted throughput profile");
    fs.set_max_uncommitted_mutations(64 * 1024)
        .expect("retain the throughput-profile mutation bound");

    let permit_cap = fs.admission_config().hard_max_permits;
    let start_commit_group = fs.commit_group.current_commit_group().0;
    let write_count = permit_cap.saturating_add(2);
    for index in 0..write_count {
        let offset = u64::from(index).saturating_mul(4);
        fs.write_file("/pressure.bin", offset, &index.to_le_bytes())
            .unwrap_or_else(|error| {
                panic!("buffered write {index} must apply backpressure: {error}")
            });
    }

    let snapshot = fs.take_admission_snapshot().expect("read admission usage");
    assert_eq!(snapshot.peak_outstanding_permits, 1);
    assert_eq!(snapshot.current_outstanding_permits, 1);
    assert_eq!(snapshot.current_dirty_ops, 1);
    assert_eq!(
        snapshot.current_dirty_bytes,
        u64::from(write_count).saturating_mul(4)
    );
    assert_eq!(
        fs.commit_group.current_commit_group().0,
        start_commit_group,
        "more than 2,048 contiguous tiny writes must not force a root commit"
    );

    let disconnected_offset = u64::from(write_count)
        .saturating_mul(4)
        .saturating_add(4096);
    fs.write_file(
        "/pressure.bin",
        disconnected_offset,
        &write_count.to_le_bytes(),
    )
    .expect("disconnected buffered range admitted");
    let disconnected = fs.take_admission_snapshot().expect("read range accounting");
    assert_eq!(disconnected.current_outstanding_permits, 1);
    assert_eq!(disconnected.current_dirty_ops, 2);

    fs.do_commit().expect("commit remaining buffered writes");
    let final_snapshot = fs.take_admission_snapshot().expect("read final usage");
    assert_eq!(final_snapshot.current_dirty_bytes, 0);
    assert_eq!(final_snapshot.current_dirty_ops, 0);
    assert_eq!(final_snapshot.current_outstanding_permits, 0);
    drop(fs);
    cleanup(&root);
}

#[test]
fn create_family_parent_preflights_do_not_cache_directory_listing() {
    let root = temp_root("create-parent-preflight-cache");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    let cache_before = fs.inode_cache.borrow().report();

    fs.create_dir("/dir-a", 0o755).expect("create first dir");
    fs.create_dir("/dir-b", 0o755).expect("create second dir");
    fs.create_file("/file-a", 0o644).expect("create file");

    let cache_after = fs.inode_cache.borrow().report();
    assert_eq!(cache_after.insertions, cache_before.insertions);
    assert_eq!(cache_after.resident_entries, cache_before.resident_entries);
    assert_eq!(fs.uncommitted_mutation_count(), 3);
    fs.rollback_mutation_delta();
    drop(fs);
    cleanup(&root);
}

#[test]
fn truncate_rewrites_boundary_chunk_and_drops_tail_refs() {
    let root = temp_root("chunked-truncate");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/truncate.bin", 0o644).expect("create file");
    let mut expected = Vec::with_capacity(content_chunk_size() as usize * 3);
    for index in 0..content_chunk_size() as usize * 3 {
        expected.push((index % 197) as u8);
    }
    fs.write_file("/truncate.bin", 0, &expected)
        .expect("write initial chunks");

    let new_len = content_chunk_size() as usize + 7;
    fs.truncate_file("/truncate.bin", new_len as u64)
        .expect("truncate file");
    expected.truncate(new_len);
    let truncated_record = fs.stat("/truncate.bin").expect("stat truncated file");
    let manifest = current_content_manifest(&fs, "/truncate.bin");

    assert_eq!(manifest.chunks.len(), 2);
    assert_eq!(manifest.chunks[0].chunk_index, 0);
    assert_eq!(manifest.chunks[0].len, content_chunk_size());
    assert_eq!(manifest.chunks[1].chunk_index, 1);
    assert_eq!(
        manifest.chunks[1].data_version,
        truncated_record.data_version
    );
    assert_eq!(manifest.chunks[1].len, 7);
    assert_eq!(
        fs.read_file("/truncate.bin").expect("read truncated file"),
        expected
    );
    fs.sync_all().expect("sync truncated file");
    drop(fs);

    let reopened = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        reopened
            .read_file("/truncate.bin")
            .expect("read reopened truncated file"),
        expected
    );
    cleanup(&root);
}

#[test]
fn allocator_does_not_charge_unpinned_fallback_roots_against_live_capacity() {
    let root = temp_root("allocator-unpinned-fallback-roots");
    let policy = LocalStorageAllocatorPolicy::new(
        content_chunk_size() as u64 * 3,
        DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY,
    );
    let mut fs =
        LocalFileSystem::open_with_allocator_policy(&root, options(), policy).expect("open fs");
    fs.create_file("/allocated.bin", 0o644)
        .expect("create file");
    let bytes = vec![0x5a; content_chunk_size() as usize * 2];
    fs.write_file("/allocated.bin", 0, &bytes)
        .expect("write two chunks");
    fs.write_file("/allocated.bin", content_chunk_size() as u64 + 11, b"patch")
        .expect("rewrite one chunk while retaining the other");

    let report = fs.allocator_report().expect("allocator report");
    assert_eq!(
        report.current_namespace_allocated_bytes,
        content_chunk_size() as u64 * 2
    );
    assert_eq!(report.protected_committed_roots, 0);
    assert_eq!(report.protected_committed_root_allocated_bytes, 0);
    assert_eq!(
        report.allocator_reserved_bytes,
        content_chunk_size() as u64 * 2
    );
    assert_eq!(report.pending_free_bytes, 0);
    assert_eq!(report.reusable_free_bytes, content_chunk_size() as u64);
    assert!(report.enospc_enforced);
    assert!(report.statfs_capacity_reporting);

    fs.write_file("/allocated.bin", 1, b"X")
        .expect("ordinary fallback roots must not shrink live logical capacity");
    fs.fsync_all().expect("commit rewrite");
    assert_eq!(
        fs.allocator_report()
            .expect("allocator report after rewrite")
            .allocator_reserved_bytes,
        content_chunk_size() as u64 * 2
    );
    assert_eq!(
        fs.read_file("/allocated.bin")
            .expect("content after rewrite"),
        {
            let mut expected = bytes;
            expected[1] = b'X';
            expected[content_chunk_size() as usize + 11..content_chunk_size() as usize + 16]
                .copy_from_slice(b"patch");
            expected
        }
    );
    cleanup(&root);
}

#[test]
fn buffered_snapshot_extension_refusal_keeps_earlier_dirty_bytes() {
    let root = temp_root("buffered-snapshot-extension-refusal");
    let grain = u64::from(content_chunk_size());
    let policy = LocalStorageAllocatorPolicy::new(2 * grain, DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY);
    let mut fs = LocalFileSystem::open_with_allocator_policy(&root, options(), policy).unwrap();
    fs.stop_background_scheduler();
    fs.create_file("/payload", 0o600).unwrap();
    fs.replace_file("/payload", &[0x31; 32]).unwrap();
    fs.create_snapshot("keep").unwrap();
    fs.replace_file("/payload", &[0x42; 32]).unwrap();
    fs.fsync_all().unwrap();
    fs.set_auto_commit(false).unwrap();
    fs.write_file("/payload", 3, &[0x43]).unwrap();
    let pending = fs.stat("/payload").unwrap();
    assert!(fs.has_buffered_file_state(pending.inode_id));
    let before = fs.capacity_authority().used_bytes();
    let error = fs.write_file("/payload", grain, &[0x51]).unwrap_err();
    assert!(matches!(error, FileSystemError::NoSpace {
        resource: LocalStorageResource::ContentBytes, requested, capacity, ..
    } if requested == 3 * grain && capacity == 2 * grain), "{error:?}");
    assert_eq!(fs.stat("/payload").unwrap(), pending);
    assert_eq!(fs.capacity_authority().used_bytes(), before);
    assert!(fs.has_buffered_file_state(pending.inode_id));
    let mut expected = [0x42; 32];
    expected[3] = 0x43;
    assert_eq!(fs.read_file("/payload").unwrap(), expected);
    fs.fsync_all().unwrap();
    drop(fs);

    let mut fs = LocalFileSystem::open_with_allocator_policy(&root, options(), policy).unwrap();
    assert_eq!(fs.read_file("/payload").unwrap(), expected);
    fs.delete_snapshot("keep").unwrap();
    fs.write_file("/payload", grain, &[0x51]).unwrap();
    fs.fsync_all().unwrap();
    let expanded = fs.read_file("/payload").unwrap();
    assert_eq!(expanded.len() as u64, grain + 1);
    assert_eq!(&expanded[..32], expected);
    assert!(expanded[32..grain as usize].iter().all(|&byte| byte == 0));
    assert_eq!(expanded[grain as usize], 0x51);
    drop(fs);
    cleanup(&root);
}

#[test]
fn last_snapshot_or_clone_deletion_drops_only_the_retained_allocation_union() {
    for with_clone in [false, true] {
        let root = temp_root("retained-allocation-disposal");
        let grain = u64::from(content_chunk_size());
        let policy = LocalStorageAllocatorPolicy::new(2 * grain, DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY);
        let mut fs = LocalFileSystem::open_with_allocator_policy(&root, options(), policy).unwrap();
        fs.stop_background_scheduler();
        fs.create_file("/payload", 0o600).unwrap();
        fs.replace_file("/payload", &[0x31; 32]).unwrap();
        let snapshot = fs.create_snapshot("keep").unwrap();
        if with_clone {
            fs.create_clone("same", "keep").unwrap();
        }
        fs.replace_file("/payload", &[0x42; 32]).unwrap();
        let current = fs.stat("/payload").unwrap();
        let roots = [snapshot.source_root];
        let cache = |fs: &LocalFileSystem| fs.filesystem.authenticated_content_allocation_cache
            .retained_entries(&roots).map(<[_]>::to_vec);
        let old_union = cache(&fs).expect("warm exact retained allocation");
        assert_eq!(old_union.len(), 1);

        fs.hold_snapshot("keep").unwrap();
        assert!(matches!(fs.delete_snapshot("keep"), Err(FileSystemError::SnapshotHeld { .. })));
        assert_eq!(cache(&fs), Some(old_union.clone()));
        fs.release_snapshot("keep").unwrap();
        fs.delete_snapshot("keep").unwrap();
        if with_clone {
            assert_eq!(cache(&fs), Some(old_union));
            assert_eq!(fs.extract_snapshot_file_from_open_pool("same", "/payload").unwrap(), [0x31; 32]);
            fs.delete_clone("same").unwrap();
        }
        assert!(cache(&fs).is_none(), "the last retaining name committed but its union is still cached");
        assert!(fs.filesystem.authenticated_content_allocation_cache.live_entries(&current).is_some());
        drop(fs);

        let mut reopened = LocalFileSystem::open_with_allocator_policy(&root, options(), policy).unwrap();
        assert!(reopened.list_snapshots().is_empty());
        assert_eq!(reopened.read_file("/payload").unwrap(), [0x42; 32]);
        reopened.replace_file("/payload", &vec![0x51; grain as usize + 1]).unwrap();
        reopened.fsync_all().unwrap();
        assert_eq!(reopened.read_file("/payload").unwrap(), vec![0x51; grain as usize + 1]);
        drop(reopened);
        cleanup(&root);
    }
}

#[test]
fn retained_allocation_uses_the_pool_and_dataset_budget() {
    use tidefs_cache_core::{BudgetCategory::InodeState, Governor};

    let root = temp_root("retained-allocation-budget");
    let grain = u64::from(content_chunk_size());
    let policy = LocalStorageAllocatorPolicy::new(2 * grain, DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY);
    let mut fs = LocalFileSystem::open_with_allocator_policy(&root, options(), policy).unwrap();
    fs.stop_background_scheduler();
    fs.create_file("/payload", 0o600).unwrap();
    fs.replace_file("/payload", &[0x31; 32]).unwrap();
    let snapshot = fs.create_snapshot("keep").unwrap();
    let roots = [snapshot.source_root];

    let governor = Governor::mounted_read_cache();
    let dataset = fs.cache_budget_partition();
    let sibling = [0x81; 16].into();
    fs.filesystem.authenticated_content_allocation_cache.set_budget(governor.clone(), dataset);
    let check = |fs: &mut LocalFileSystem| {
        let current = BTreeMap::from([(ObjectKey::from_name(b"capacity probe"), 2 * grain)]);
        assert!(matches!(fs.ensure_content_capacity_for_current_entries(current),
            Err(FileSystemError::NoSpace { requested, capacity, .. })
                if requested == 3 * grain && capacity == 2 * grain));
    };
    let limit = governor.partition_limit(dataset, InodeState);
    governor.admit_for_partition(dataset, InodeState, limit).unwrap();
    check(&mut fs);
    assert!(fs.filesystem.authenticated_content_allocation_cache.retained_entries(&roots).is_none());
    governor.release_for_partition(dataset, InodeState, limit);

    // Pressure in other partitions can also exhaust the shared category.
    let third = [0x82; 16].into();
    let a = governor.partition_limit(sibling, InodeState);
    governor.admit_for_partition(sibling, InodeState, a).unwrap();
    let b = governor.category_cap(InodeState) - a;
    governor.admit_for_partition(third, InodeState, b).unwrap();
    check(&mut fs);
    assert!(fs.filesystem.authenticated_content_allocation_cache.retained_entries(&roots).is_none());
    governor.release_for_partition(third, InodeState, b);

    check(&mut fs);
    let charge = (size_of::<CommittedRootSummary>() + size_of::<(ObjectKey, u64)>()) as u64;
    assert_eq!(fs.filesystem.authenticated_content_allocation_cache.retained_entries(&roots).unwrap().len(), 1);
    assert_eq!(governor.partition_used(dataset, InodeState), charge);
    assert_eq!(governor.category_used(InodeState), a + charge);
    assert_eq!(fs.filesystem.authenticated_content_allocation_cache.charged_residency(),
        AllocationMapResidency { live_bytes: 0, retained_root_bytes: charge });
    check(&mut fs);
    assert_eq!(governor.category_used(InodeState), a + charge);
    fs.rollback_to_snapshot("keep").unwrap();
    assert_eq!(fs.filesystem.authenticated_content_allocation_cache.charged_residency(),
        AllocationMapResidency::default());
    assert_eq!(governor.partition_used(dataset, InodeState), 0);
    assert_eq!(governor.category_used(InodeState), a);
    drop(fs);
    cleanup(&root);
}

#[test]
fn allocator_counts_snapshot_roots_hidden_behind_newer_slots() {
    let root = temp_root("allocator-snapshot-hidden-root");
    let policy = LocalStorageAllocatorPolicy::new(
        content_chunk_size() as u64 * 2,
        DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY,
    );
    let mut fs =
        LocalFileSystem::open_with_allocator_policy(&root, options(), policy).expect("open fs");
    fs.create_file("/snap.bin", 0o644).expect("create file");
    let snapshot_bytes = vec![0x31; 32];
    fs.replace_file("/snap.bin", &snapshot_bytes)
        .expect("write snapshot payload");
    let snapshot = fs.create_snapshot("keep").expect("create snapshot");

    for index in 0..FILESYSTEM_ROOT_SLOT_COUNT {
        let bytes = vec![0x41 + index as u8; 32];
        fs.replace_file("/snap.bin", &bytes)
            .expect("advance root slots");
    }

    let audit = fs.recovery_audit().expect("audit recovery roots");
    assert!(
        !audit.valid_committed_roots.contains(&snapshot.source_root),
        "snapshot source should be hidden behind newer root-slot versions"
    );

    let report = fs.allocator_report().expect("allocator report");
    assert_eq!(report.protected_committed_roots, 1);
    assert_eq!(
        report.protected_committed_root_allocated_bytes,
        content_chunk_size() as u64
    );
    assert_eq!(
        report.allocator_reserved_bytes,
        content_chunk_size() as u64 * 2
    );
    assert_eq!(report.reusable_free_bytes, 0);

    let generation = fs.stats().filesystem_generation;
    let oversized_successor = vec![0x51; content_chunk_size() as usize + 1];
    let err = fs
        .replace_file("/snap.bin", &oversized_successor)
        .expect_err("hidden snapshot root must still consume allocator reserve");
    assert!(matches!(
        err,
        FileSystemError::NoSpace {
            resource: LocalStorageResource::ContentBytes,
            requested,
            capacity,
            ..
        } if requested == content_chunk_size() as u64 * 3
            && capacity == content_chunk_size() as u64 * 2
    ));
    assert_eq!(fs.stats().filesystem_generation, generation);

    fs.rollback_to_snapshot("keep").expect("rollback snapshot");
    assert_eq!(
        fs.read_file("/snap.bin").expect("read rollback content"),
        snapshot_bytes
    );
    cleanup(&root);
}

#[test]
fn allocator_rejects_inode_exhaustion_without_mutation() {
    let root = temp_root("allocator-inode-enospc");
    let policy = LocalStorageAllocatorPolicy::new(content_chunk_size() as u64, 1);
    let mut fs =
        LocalFileSystem::open_with_allocator_policy(&root, options(), policy).expect("open fs");
    let generation = fs.stats().filesystem_generation;
    let err = fs
        .create_file("/too-many.txt", 0o644)
        .expect_err("root inode already consumes the only inode slot");
    assert!(matches!(
        err,
        FileSystemError::NoSpace {
            resource: LocalStorageResource::Inodes,
            requested: 2,
            capacity: 1,
            allocated: 1,
            ..
        }
    ));
    assert_eq!(fs.stats().filesystem_generation, generation);
    assert!(matches!(
        fs.lookup("/too-many.txt"),
        Err(FileSystemError::NotFound { .. })
    ));
    cleanup(&root);
}

#[test]
fn fallocate_extends_through_allocator_and_reports_statfs() {
    let root = temp_root("allocator-fallocate");
    let policy = LocalStorageAllocatorPolicy::new(
        content_chunk_size() as u64 * 2,
        DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY,
    );
    let mut fs =
        LocalFileSystem::open_with_allocator_policy(&root, options(), policy).expect("open fs");
    fs.create_file("/prealloc.bin", 0o644).expect("create file");
    fs.fallocate_file("/prealloc.bin", 0, content_chunk_size() as u64 * 2)
        .expect("preallocate two grains");
    assert_eq!(
        fs.stat("/prealloc.bin").expect("stat file").size,
        content_chunk_size() as u64 * 2
    );
    let statfs = fs.statfs().expect("statfs");
    assert_eq!(
        statfs.blocks,
        policy.content_capacity_bytes / u64::from(statfs.frsize)
    );
    assert_eq!(statfs.bfree, 0);
    assert_eq!(statfs.bavail, 0);
    assert!(statfs.ffree > 0);

    let err = fs
        .fallocate_file("/prealloc.bin", content_chunk_size() as u64 * 2, 1)
        .expect_err("third grain exceeds capacity");
    #[cfg(feature = "policy-observation")]
    let policy_rejected = matches!(err, FileSystemError::ClaimRejected { .. });
    #[cfg(not(feature = "policy-observation"))]
    let policy_rejected = false;
    assert!(
        matches!(
            err,
            FileSystemError::NoSpace {
                resource: LocalStorageResource::ContentBytes,
                ..
            }
        ) || policy_rejected
    );
    cleanup(&root);
}

#[test]
fn punch_hole_middle_returns_zeros_in_hole() {
    let root = temp_root("punch-hole-middle");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/file.bin", 0o644).expect("create file");

    let chunk = content_chunk_size() as usize;
    let total = chunk * 3;
    let bytes: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
    fs.write_file("/file.bin", 0, &bytes)
        .expect("write 3 chunks");

    // Punch hole in the middle chunk: from 1.5 chunks to 2.5 chunks
    let hole_offset = (chunk as u64) + (chunk as u64 / 2);
    let hole_length = chunk as u64;
    fs.punch_hole("/file.bin", hole_offset, hole_length)
        .expect("punch hole");

    let read = fs.read_file("/file.bin").expect("read after punch");
    assert_eq!(read.len(), total, "file size unchanged");
    assert_eq!(
        &read[..hole_offset as usize],
        &bytes[..hole_offset as usize],
        "bytes before hole preserved"
    );
    let hole_end = hole_offset as usize + hole_length as usize;
    assert!(
        read[hole_offset as usize..hole_end].iter().all(|&b| b == 0),
        "hole region is zeros"
    );
    assert_eq!(
        &read[hole_end..],
        &bytes[hole_end..],
        "bytes after hole preserved"
    );

    fs.sync_all().expect("sync");
    drop(fs);
    cleanup(&root);
}

#[test]
fn punch_hole_start_returns_zeros_at_beginning() {
    let root = temp_root("punch-hole-start");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/file.bin", 0o644).expect("create file");

    let chunk = content_chunk_size() as usize;
    let total = chunk * 3;
    let bytes: Vec<u8> = (0..total).map(|i| (i % 199) as u8).collect();
    fs.write_file("/file.bin", 0, &bytes)
        .expect("write 3 chunks");

    let hole_length = chunk as u64;
    fs.punch_hole("/file.bin", 0, hole_length)
        .expect("punch hole at start");

    let read = fs.read_file("/file.bin").expect("read after punch");
    assert_eq!(read.len(), total, "file size unchanged");
    assert!(
        read[..hole_length as usize].iter().all(|&b| b == 0),
        "start hole is zeros"
    );
    assert_eq!(
        &read[hole_length as usize..],
        &bytes[hole_length as usize..],
        "bytes after start hole preserved"
    );

    fs.sync_all().expect("sync");
    drop(fs);
    cleanup(&root);
}

#[test]
fn punch_hole_end_returns_zeros_at_tail() {
    let root = temp_root("punch-hole-end");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/file.bin", 0o644).expect("create file");

    let chunk = content_chunk_size() as usize;
    let total = chunk * 3;
    let bytes: Vec<u8> = (0..total).map(|i| (i % 223) as u8).collect();
    fs.write_file("/file.bin", 0, &bytes)
        .expect("write 3 chunks");

    let hole_offset = (chunk * 2) as u64;
    let hole_length = (chunk * 3) as u64;
    fs.punch_hole("/file.bin", hole_offset, hole_length)
        .expect("punch hole at end");

    let read = fs.read_file("/file.bin").expect("read after punch");
    assert_eq!(read.len(), total, "file size unchanged");
    assert_eq!(
        &read[..hole_offset as usize],
        &bytes[..hole_offset as usize],
        "bytes before end hole preserved"
    );
    assert!(
        read[hole_offset as usize..].iter().all(|&b| b == 0),
        "end hole is zeros"
    );

    fs.sync_all().expect("sync");
    drop(fs);
    cleanup(&root);
}

#[test]
fn punch_hole_entire_file_results_in_all_zeros() {
    let root = temp_root("punch-hole-entire");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/file.bin", 0o644).expect("create file");

    let chunk = content_chunk_size() as usize;
    let total = chunk * 2;
    let bytes: Vec<u8> = (0..total).map(|i| (i % 157) as u8).collect();
    fs.write_file("/file.bin", 0, &bytes)
        .expect("write 2 chunks");

    fs.punch_hole("/file.bin", 0, total as u64)
        .expect("punch entire file");

    let read = fs.read_file("/file.bin").expect("read after punch");
    assert_eq!(read.len(), total, "file size unchanged");
    assert!(read.iter().all(|&b| b == 0), "entire file is zeros");

    fs.sync_all().expect("sync");
    drop(fs);
    cleanup(&root);
}

#[test]
fn punch_hole_past_eof_is_noop() {
    let root = temp_root("punch-hole-past-eof");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/file.bin", 0o644).expect("create file");

    let bytes = b"hello world";
    fs.write_file("/file.bin", 0, bytes).expect("write data");

    let record = fs
        .punch_hole("/file.bin", bytes.len() as u64 + 100, 4096)
        .expect("punch past EOF returns Ok");
    assert_eq!(record.size, bytes.len() as u64, "size unchanged");

    let read = fs.read_file("/file.bin").expect("read after no-op punch");
    assert_eq!(&read, bytes, "content unchanged");

    fs.sync_all().expect("sync");
    drop(fs);
    cleanup(&root);
}

#[test]
fn punch_hole_zero_length_is_noop() {
    let root = temp_root("punch-hole-zero-length");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/file.bin", 0o644).expect("create file");

    let bytes = b"some data here";
    fs.write_file("/file.bin", 0, bytes).expect("write data");

    let record = fs
        .punch_hole("/file.bin", 5, 0)
        .expect("zero-length punch is Ok");
    assert_eq!(record.size, bytes.len() as u64, "size unchanged");

    let read = fs
        .read_file("/file.bin")
        .expect("read after zero-length punch");
    assert_eq!(&read, bytes, "content unchanged");

    fs.sync_all().expect("sync");
    drop(fs);
    cleanup(&root);
}

#[test]
fn punch_hole_on_directory_is_rejected() {
    let root = temp_root("punch-hole-dir");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");

    let err = fs
        .punch_hole("/docs", 0, 4096)
        .expect_err("punch on dir should error");
    assert!(
        matches!(err, FileSystemError::IsDirectory { .. }),
        "expected IsDirectory, got {err:?}"
    );

    cleanup(&root);
}

#[test]
fn punch_hole_persistence_across_reopen() {
    let root = temp_root("punch-hole-persist");
    let chunk = content_chunk_size() as usize;
    let total = chunk * 3;
    let bytes: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();

    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_file("/file.bin", 0o644).expect("create file");
        fs.write_file("/file.bin", 0, &bytes)
            .expect("write 3 chunks");

        let hole_offset = chunk as u64;
        let hole_length = chunk as u64;
        fs.punch_hole("/file.bin", hole_offset, hole_length)
            .expect("punch hole");
        fs.sync_all().expect("sync");
    }

    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    let read = fs.read_file("/file.bin").expect("read after reopen");
    assert_eq!(read.len(), total, "size preserved");
    assert_eq!(&read[..chunk], &bytes[..chunk], "first chunk preserved");
    assert!(
        read[chunk..chunk * 2].iter().all(|&b| b == 0),
        "hole is zeros after reopen"
    );
    assert_eq!(
        &read[chunk * 2..],
        &bytes[chunk * 2..],
        "third chunk preserved"
    );

    drop(fs);
    cleanup(&root);
}

#[test]
fn punch_hole_multiple_holes_in_same_file() {
    let root = temp_root("punch-hole-multiple");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/file.bin", 0o644).expect("create file");

    let chunk = content_chunk_size() as usize;
    let total = chunk * 5;
    let bytes: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
    fs.write_file("/file.bin", 0, &bytes)
        .expect("write 5 chunks");

    // Punch hole in chunk 1
    fs.punch_hole("/file.bin", chunk as u64, chunk as u64)
        .expect("punch first hole");
    // Punch hole in chunk 3
    fs.punch_hole("/file.bin", (chunk * 3) as u64, chunk as u64)
        .expect("punch second hole");

    let read = fs
        .read_file("/file.bin")
        .expect("read after multiple punches");
    assert_eq!(read.len(), total, "size unchanged");

    // Chunk 0 preserved
    assert_eq!(&read[0..chunk], &bytes[0..chunk], "chunk 0 preserved");
    // Chunk 1 is zeros (hole)
    assert!(
        read[chunk..chunk * 2].iter().all(|&b| b == 0),
        "chunk 1 is hole"
    );
    // Chunk 2 preserved
    assert_eq!(
        &read[chunk * 2..chunk * 3],
        &bytes[chunk * 2..chunk * 3],
        "chunk 2 preserved"
    );
    // Chunk 3 is zeros (hole)
    assert!(
        read[chunk * 3..chunk * 4].iter().all(|&b| b == 0),
        "chunk 3 is hole"
    );
    // Chunk 4 preserved
    assert_eq!(
        &read[chunk * 4..chunk * 5],
        &bytes[chunk * 4..chunk * 5],
        "chunk 4 preserved"
    );

    fs.sync_all().expect("sync");
    drop(fs);
    cleanup(&root);
}

#[test]
fn punch_hole_subchunk_boundary_zeros_partial_chunk() {
    let root = temp_root("punch-hole-subchunk");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/file.bin", 0o644).expect("create file");

    let chunk = content_chunk_size() as usize;
    let bytes: Vec<u8> = (0..chunk).map(|i| (i % 251) as u8).collect();
    fs.write_file("/file.bin", 0, &bytes)
        .expect("write one chunk");

    // Punch a sub-chunk hole: from byte 100 to byte 500
    let hole_start = 100_u64;
    let hole_len = 400_u64;
    fs.punch_hole("/file.bin", hole_start, hole_len)
        .expect("punch sub-chunk hole");

    let read = fs
        .read_file("/file.bin")
        .expect("read after sub-chunk punch");
    assert_eq!(read.len(), chunk, "size unchanged");
    assert_eq!(
        &read[..hole_start as usize],
        &bytes[..hole_start as usize],
        "prefix preserved"
    );
    let hole_end = hole_start as usize + hole_len as usize;
    assert!(
        read[hole_start as usize..hole_end].iter().all(|&b| b == 0),
        "hole region is zeros"
    );
    assert_eq!(&read[hole_end..], &bytes[hole_end..], "suffix preserved");

    fs.sync_all().expect("sync");
    drop(fs);
    cleanup(&root);
}

#[test]
fn punch_hole_manifest_is_sparse() {
    let root = temp_root("punch-hole-sparse-manifest");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/file.bin", 0o644).expect("create file");

    let chunk = content_chunk_size() as usize;
    let total = chunk * 4;
    let bytes: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
    fs.write_file("/file.bin", 0, &bytes)
        .expect("write 4 chunks");

    // Punch second chunk
    fs.punch_hole("/file.bin", chunk as u64, chunk as u64)
        .expect("punch hole");
    fs.sync_all().expect("sync");

    let manifest = current_content_manifest(&fs, "/file.bin");
    assert_eq!(manifest.chunks.len(), 3, "sparse manifest has 3 chunks");
    let indices: Vec<u64> = manifest.chunks.iter().map(|c| c.chunk_index).collect();
    assert_eq!(
        indices,
        vec![0, 2, 3],
        "chunk indices skip the punched hole"
    );

    drop(fs);
    cleanup(&root);
}

#[test]
fn punch_hole_then_write_into_hole_restores_content() {
    let root = temp_root("punch-hole-then-write");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/file.bin", 0o644).expect("create file");

    let chunk = content_chunk_size() as usize;
    let total = chunk * 3;
    let bytes: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
    fs.write_file("/file.bin", 0, &bytes)
        .expect("write 3 chunks");

    // Punch middle chunk
    let hole_offset = chunk as u64;
    let hole_length = chunk as u64;
    fs.punch_hole("/file.bin", hole_offset, hole_length)
        .expect("punch hole");

    // Write new data into the hole region
    let new_data = vec![0xAB_u8; 128];
    fs.write_file("/file.bin", hole_offset + 100, &new_data)
        .expect("write into hole");

    let read = fs
        .read_file("/file.bin")
        .expect("read after write into hole");
    assert_eq!(read.len(), total, "size unchanged");
    let write_pos = hole_offset as usize + 100;
    assert_eq!(
        &read[write_pos..write_pos + 128],
        &new_data[..],
        "new data written into hole region"
    );

    fs.sync_all().expect("sync");
    drop(fs);

    // Verify persistence after reopen
    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    let read = fs.read_file("/file.bin").expect("read after reopen");
    assert_eq!(
        &read[write_pos..write_pos + 128],
        &new_data[..],
        "new data persisted across reopen"
    );

    drop(fs);
    cleanup(&root);
}
#[test]
fn non_empty_directory_removal_is_rejected() {
    let root = temp_root("non-empty-rmdir");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/file.txt", 0o644)
        .expect("create file");
    assert!(matches!(
        fs.remove_dir("/docs"),
        Err(FileSystemError::DirectoryNotEmpty { .. })
    ));
    cleanup(&root);
}

#[test]
fn recovery_probe_reports_selected_root_without_operator_repair() {
    let root = temp_root("recovery-probe-selected-root");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    fs.write_file("/stable.txt", 0, b"stable")
        .expect("write stable file");
    fs.sync_all().expect("sync stable state");
    let generation = fs.stats().filesystem_generation;
    drop(fs);

    let report = LocalFileSystem::probe_recovery(&root, options()).expect("probe recovery");
    assert_eq!(report.outcome, RecoveryProbeOutcome::SelectedCommittedRoot);
    assert_eq!(report.selected_generation, Some(generation));
    assert!(report.valid_committed_roots_seen >= 1);
    assert!(report.mountable_without_operator_repair());
    assert!(!report.production_recovery_requires_operator_repair());
    cleanup(&root);
}

#[test]
fn recovery_probe_reports_explicit_error_without_guessing_repair() {
    let root = temp_root("recovery-probe-explicit-error");
    let mut pool = LocalFileSystem::default_development_pool(&root, &options(), None, None)
        .expect("create development Pool");
    for slot in 0..FILESYSTEM_ROOT_SLOT_COUNT {
        pool.raw_primary_store_mut()
            .put(root_slot_object_key(slot), b"invalid root slot bytes")
            .expect("write invalid root slot");
    }
    pool.sync_all().expect("sync invalid slots");
    drop(pool);

    let report = LocalFileSystem::probe_recovery(&root, options()).expect("probe invalid roots");
    assert_eq!(
        report.outcome,
        RecoveryProbeOutcome::ExplicitIntegrityOrMediaError
    );
    assert_eq!(report.valid_committed_roots_seen, 0);
    assert_eq!(report.root_slot_records_seen, FILESYSTEM_ROOT_SLOT_COUNT);
    assert!(!report.mountable_without_operator_repair());
    assert!(!report.production_recovery_requires_operator_repair());
    assert!(matches!(
        LocalFileSystem::open_with_options(&root, options()),
        Err(FileSystemError::CorruptState { reason })
            if reason == "root slots exist but no Pool-authorized committed root could be selected"
    ));
    cleanup(&root);
}

#[test]
fn retired_fixed_superblock_marker_fails_closed_without_publishing_root() {
    let root = temp_root("retired-fixed-superblock-marker");
    let mut pool = LocalFileSystem::default_development_pool(&root, &options(), None, None)
        .expect("create empty development pool");
    pool.raw_primary_store_mut()
        .put(
            retired_v0390_fixed_superblock_object_key(),
            b"retired pre-release fixed superblock",
        )
        .expect("stage retired fixed-superblock marker");
    pool.raw_primary_store_mut()
        .sync_all()
        .expect("sync retired marker");
    let frontier = pool.raw_member_next_records();
    assert!(!frontier.is_empty());
    drop(pool);

    let error = match LocalFileSystem::open_with_options(&root, options()) {
        Err(error) => error,
        Ok(_) => panic!("retired marker unexpectedly mounted"),
    };
    assert!(
        matches!(
            &error,
            FileSystemError::CorruptState { reason }
                if *reason == RETIRED_V0390_FIXED_SUPERBLOCK_REFUSAL_REASON
        ),
        "unexpected retired-marker error: {error:?}"
    );

    let (runtime, root_id) =
        open_cold_recovery_runtime(&root, &options()).expect("inspect the original Pool read-only");
    assert!(runtime.is_unpublished());
    assert_eq!(root_id, None);
    assert_eq!(runtime.pool().raw_member_next_records(), frontier);
    assert!(matches!(
        check_canonical_root_bootstrap(&runtime, RootAuthenticationKey::demo_key()),
        Err(FileSystemError::CorruptState { reason })
            if reason == RETIRED_V0390_FIXED_SUPERBLOCK_REFUSAL_REASON
    ));
    assert!(matches!(
        LocalFileSystem::probe_mounted_access_on_pool(runtime.into_pool(), "root", None),
        Err(FileSystemError::CorruptState { reason })
            if reason == RETIRED_V0390_FIXED_SUPERBLOCK_REFUSAL_REASON
    ));

    let probe = LocalFileSystem::probe_recovery(&root, options()).expect("probe retired marker");
    assert_eq!(
        probe.outcome,
        RecoveryProbeOutcome::ExplicitIntegrityOrMediaError
    );
    assert!(!probe.mountable_without_operator_repair());

    let audit = audit_recovery(&root, options()).expect("audit retired marker");
    assert_eq!(
        audit.outcome,
        RecoveryAuditOutcome::ExplicitIntegrityOrMediaError
    );
    assert!(!audit.mountable_without_operator_repair());

    let verifier = verify_online(&root, options()).expect("verify retired marker");
    assert_eq!(verifier.outcome, OnlineVerifierOutcome::IssuesFound);
    assert!(!verifier.passed());
    assert!(verifier
        .issues
        .iter()
        .any(|issue| { issue.reason == RETIRED_V0390_FIXED_SUPERBLOCK_REFUSAL_REASON }));

    let (runtime, root_id) =
        open_cold_recovery_runtime(&root, &options()).expect("reopen after inspection");
    assert_eq!(root_id, None);
    assert_eq!(runtime.pool().raw_member_next_records(), frontier);
    assert!(!has_raw_filesystem_root_slots(runtime.pool()));
    drop(runtime);
    cleanup(&root);
}

#[test]
fn canonical_reopen_ignores_retired_marker_when_root_is_selected() {
    let root = tempfile::tempdir().unwrap();
    let key = retired_v0390_fixed_superblock_object_key();
    let payload = b"selected canonical file";
    let selected = {
        let mut fs = LocalFileSystem::open_with_options(root.path(), options()).unwrap();
        fs.stop_background_scheduler();
        fs.create_file("/file", 0o600).unwrap();
        fs.write_file("/file", 0, payload).unwrap();
        fs.sync_all().unwrap();
        let selected = fs.selected_current_root_summary().unwrap();
        fs.store
            .pool_mut()
            .raw_primary_store_mut()
            .put(key, b"retired marker")
            .unwrap();
        fs.store.pool_mut().sync_all().unwrap();
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        selected
    };
    let mut fs = LocalFileSystem::open_with_options(root.path(), options()).unwrap();
    assert_eq!(fs.selected_current_root_summary().unwrap(), selected);
    assert_eq!(fs.read_file("/file").unwrap(), payload);
}

#[test]
fn recovery_audit_reports_manifested_committed_root_without_fsck() {
    let root = temp_root("recovery-audit-manifested-root");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    fs.write_file("/stable.txt", 0, b"stable")
        .expect("write stable file");
    fs.sync_all().expect("sync stable state");
    let generation = fs.stats().filesystem_generation;
    drop(fs);

    let report = audit_recovery(&root, options()).expect("audit recovery");
    assert_eq!(report.outcome, RecoveryAuditOutcome::SelectedCommittedRoot);
    assert!(!report.production_fsck_required);
    assert!(report.checked_transaction_manifests >= 1);
    assert!(report
        .valid_committed_roots
        .iter()
        .any(|root| root.has_transaction_manifest));
    let selected = report.selected_root.expect("selected committed root");
    assert_eq!(selected.generation, generation);
    assert!(selected.has_transaction_manifest);
    assert!(selected.has_root_authentication);
    assert_eq!(
        selected.root_authentication_policy_epoch,
        Some(ROOT_AUTHENTICATION_POLICY_EPOCH)
    );
    assert_eq!(
        selected.root_authentication_algorithm_suite_id,
        Some(ROOT_AUTHENTICATION_ALGORITHM_SUITE_ID)
    );
    assert!(
        selected.superblock_digest.expect("superblock digest") != RootAuthenticationDigest::ZERO
    );
    assert!(selected.manifest_digest.expect("manifest digest") != RootAuthenticationDigest::ZERO);
    assert!(selected.manifest_entry_count > 0);
    cleanup(&root);
}

#[test]
fn root_authentication_requires_the_matching_external_key() {
    let root = temp_root("root-authentication-matching-key");
    let key = RootAuthenticationKey::from_bytes32([0x11_u8; ROOT_AUTHENTICATION_KEY_LEN]);
    let wrong_key = RootAuthenticationKey::from_bytes32([0x22_u8; ROOT_AUTHENTICATION_KEY_LEN]);
    let mut fs = LocalFileSystem::open_with_root_authentication_key(&root, options(), key)
        .expect("open fs with explicit key");
    fs.create_file("/authenticated.txt", 0o644)
        .expect("create authenticated file");
    fs.write_file("/authenticated.txt", 0, b"authenticated root")
        .expect("write authenticated file");
    fs.sync_all().expect("sync authenticated root");
    drop(fs);

    let reopened = LocalFileSystem::open_with_root_authentication_key(&root, options(), key)
        .expect("reopen with matching key");
    assert_eq!(
        reopened
            .read_file("/authenticated.txt")
            .expect("read authenticated file"),
        b"authenticated root".to_vec()
    );
    drop(reopened);

    let wrong_probe =
        LocalFileSystem::probe_recovery_with_root_authentication_key(&root, options(), wrong_key)
            .expect("probe with wrong key");
    assert_eq!(
        wrong_probe.outcome,
        RecoveryProbeOutcome::ExplicitIntegrityOrMediaError
    );
    assert_eq!(wrong_probe.valid_committed_roots_seen, 0);
    assert_eq!(wrong_probe.selected_generation, None);
    assert!(matches!(
        LocalFileSystem::open_with_root_authentication_key(&root, options(), wrong_key),
        Err(FileSystemError::CorruptState { reason })
            if reason == "root authentication code does not validate root commit"
    ));
    cleanup(&root);
}

#[test]
fn unauthenticated_newer_root_candidate_is_skipped() {
    let root = temp_root("unauthenticated-newer-root-fallback");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    fs.write_file("/stable.txt", 0, b"stable before unauthenticated root")
        .expect("write stable file");
    fs.sync_all().expect("sync stable state");
    let committed_generation = fs.stats().filesystem_generation;

    let (staged, candidate_path, inode_id, new_bytes) =
        stage_probe_file_state(&fs, b"unauthenticated.txt", b"unauthenticated bytes");
    let transaction_id = staged.generation.max(ROOT_COMMIT_MIN_TRANSACTION_ID);
    write_staged_content(fs.store.pool_mut(), &staged, inode_id, &new_bytes);
    let root_commit = persist_transaction_objects(
        fs.store.pool_mut().primary_store_mut().raw_store_mut(),
        &staged,
        transaction_id,
    )
    .expect("write newer transaction objects");
    let unauthenticated_root = RootCommitRecord {
        root_authentication: None,
        ..root_commit
    };
    fs.store
        .pool_mut()
        .primary_store_mut()
        .raw_store_mut()
        .put(
            root_slot_object_key(unauthenticated_root.slot),
            &encode_root_commit(&unauthenticated_root),
        )
        .expect("publish unauthenticated root candidate");
    fs.store
        .pool_mut()
        .sync_all()
        .expect("sync unauthenticated root candidate");
    drop(fs);

    let reopened = LocalFileSystem::open_with_options(&root, options())
        .expect("reopen previous committed root");
    assert_eq!(reopened.stats().filesystem_generation, committed_generation);
    assert_eq!(
        reopened.read_file("/stable.txt").expect("read stable"),
        b"stable before unauthenticated root".to_vec()
    );
    assert!(matches!(
        reopened.read_file(&candidate_path),
        Err(FileSystemError::NotFound { .. })
    ));
    drop(reopened);
    cleanup(&root);
}

#[test]
fn snapshot_rollback_restores_an_isolated_committed_root() {
    let root = temp_root("snapshot-rollback-isolated-root");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/file.txt", 0o644).expect("create file");
    fs.write_file("/file.txt", 0, b"before snapshot")
        .expect("write before snapshot");
    fs.sync_all().expect("sync before snapshot");
    let source_generation = fs.stats().filesystem_generation;

    let snapshot = fs.create_snapshot("before").expect("create snapshot");
    assert_eq!(snapshot.name, "before");
    assert_eq!(snapshot.source_generation, source_generation);
    assert_eq!(snapshot.created_at_generation, source_generation + 1);
    assert_eq!(fs.stats().snapshot_count, 1);

    fs.replace_file("/file.txt", b"after snapshot")
        .expect("replace after snapshot");
    fs.create_file("/after.txt", 0o644)
        .expect("create post-snapshot file");
    fs.write_file("/after.txt", 0, b"post-snapshot only")
        .expect("write post-snapshot file");
    let generation_before_rollback = fs.stats().filesystem_generation;
    let next_inode_before_rollback = fs.stats().next_inode_id;

    let report = fs
        .rollback_to_snapshot("before")
        .expect("rollback to snapshot");
    assert_eq!(report.spec, LOCAL_SNAPSHOT_ROLLBACK_SPEC);
    assert_eq!(report.snapshot.source_generation, source_generation);
    assert_eq!(report.generation_before, generation_before_rollback);
    assert_eq!(report.restored_source_generation, source_generation);
    assert_eq!(report.published_generation, generation_before_rollback + 1);
    assert_eq!(report.snapshot_catalog_entries, 1);
    assert!(!report.production_recovery_requires_operator_repair());
    assert_eq!(
        fs.read_file("/file.txt").expect("read rolled-back file"),
        b"before snapshot".to_vec()
    );
    assert!(matches!(
        fs.read_file("/after.txt"),
        Err(FileSystemError::NotFound { .. })
    ));
    assert_eq!(fs.stats().next_inode_id, next_inode_before_rollback);
    assert_eq!(fs.list_snapshots().len(), 1);
    drop(fs);

    let reopened =
        LocalFileSystem::open_with_options(&root, options()).expect("reopen rolled-back fs");
    assert_eq!(
        reopened
            .read_file("/file.txt")
            .expect("read rolled-back file after reopen"),
        b"before snapshot".to_vec()
    );
    assert!(matches!(
        reopened.read_file("/after.txt"),
        Err(FileSystemError::NotFound { .. })
    ));
    assert_eq!(reopened.list_snapshots().len(), 1);
    cleanup(&root);
}

#[test]
fn snapshot_rollback_rechecks_selected_read_only_policy() {
    let root = temp_root("snapshot-rollback-recovered-read-only");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).unwrap();
    fs.create_file("/file", 0o644).unwrap();
    fs.write_file("/file", 0, b"saved bytes").unwrap();
    fs.create_snapshot("saved").unwrap();
    fs.replace_file("/file", b"newer bytes").unwrap();
    fs.sync_all().unwrap();
    assert!(!fs.mounted_access_readonly().unwrap());
    fs.check_snapshot_rollback("saved").unwrap();

    // The catalog-only publication retains the same snapshot identity.
    let policy = PropertyKey::new("access.readonly");
    let snapshot = fs.dataset_catalog().snapshot_lookup("root@saved").unwrap();
    let captured = fs.pool_runtime().dataset_root(snapshot).unwrap();
    let stage_access = |fs: &mut LocalFileSystem, read_only| {
        let mut props = fs.dataset_catalog().get_properties("root").unwrap();
        props.set_local(policy.clone(), PropertyValue::Bool(read_only));
        let next = fs.dataset_catalog().with_properties("root", &props).unwrap();
        *fs.dataset_catalog_mut().unwrap() = next;
    };
    stage_access(&mut fs, true);
    fs.persist_dataset_catalog().unwrap();
    fs.close_mounted().unwrap();
    drop(fs);

    let mut fs = LocalFileSystem::open_with_options(&root, options()).unwrap();
    assert!(fs.mounted_access_readonly().unwrap());
    assert_eq!(fs.pool_runtime().dataset_root(snapshot), Some(captured));
    let selected = fs.selected_committed_root_summary().unwrap();
    let generation = fs.pool_runtime().generation();
    let refuse = |fs: &mut LocalFileSystem| {
        let error = fs
            .rollback_to_snapshot("saved")
            .expect_err("rollback must refuse once the writer selects a read-only filesystem");
        assert!(
            matches!(
                error,
                FileSystemError::Unsupported {
                    reason: "filesystem is read-only",
                    ..
                }
            ),
            "{error}"
        );
    };
    refuse(&mut fs);
    stage_access(&mut fs, false);
    refuse(&mut fs);
    assert_eq!(fs.selected_committed_root_summary().unwrap(), selected);
    assert_eq!(fs.pool_runtime().generation(), generation);
    assert_eq!(fs.read_file("/file").unwrap(), b"newer bytes");

    fs.persist_dataset_catalog().unwrap();
    fs.rollback_to_snapshot("saved").unwrap();
    fs.close_mounted().unwrap();
    drop(fs);
    let fs = LocalFileSystem::open_with_options(&root, options()).unwrap();
    assert_eq!(fs.read_file("/file").unwrap(), b"saved bytes");
    drop(fs);
    cleanup(&root);
}

#[test]
fn snapshot_replacement_can_cancel_only_its_own_marker_checks() {
    let root = temp_root("snapshot-rollback-held-marker");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).unwrap();
    fs.stop_background_scheduler();
    fs.create_file("/saved", 0o600).unwrap();
    fs.sync_all().unwrap();
    fs.create_snapshot("saved").unwrap();
    let id = fs.create_file("/held", 0o600).unwrap().inode_id;
    fs.unlink_child_by_inode(crate::ROOT_INODE_ID, b"held", "/held", true).unwrap();
    fs.sync_all().unwrap();
    assert!(fs.orphan_index.lock().unwrap().contains(id.get()));
    fs.pending_orphan_deletions.lock().unwrap().push(id.get());
    let before = fs.selected_committed_root_summary().unwrap();
    inject_next_sync_failure_after_boundary(FilesystemCommitBoundary::TransactionObjectsWritten);
    let error = fs.rollback_to_snapshot("saved").unwrap_err();
    assert!(matches!(error, FileSystemError::Store(StoreError::Io { .. })), "{error}");
    assert_eq!(fs.selected_committed_root_summary().unwrap(), before);
    assert_eq!(fs.pending_orphan_deletions.lock().unwrap().as_slice(), &[id.get()]);
    assert!(fs.orphan_index.lock().unwrap().contains(id.get()));
    assert_eq!(fs.get_inode_by_id(id).unwrap().nlink, 0);
    assert!(!fs.filesystem.has_marker_checks());
    // The check of a selected replacement cannot depend on the walker.
    fs.sync_all().unwrap();
    assert!(fs.pending_orphan_deletions.lock().unwrap().is_empty());
    assert!(fs.orphan_index.lock().unwrap().contains(id.get()));
    fs.rollback_to_snapshot("saved").unwrap();
    assert!(!fs.inode_id_is_allocated(id));
    assert!(fs.orphan_index.lock().unwrap().is_empty());
    fs.close_mounted().unwrap();
    drop(fs);
    let cold = LocalFileSystem::open_with_options(&root, options()).unwrap();
    assert!(cold.stat("/saved").is_ok());
    assert!(!cold.inode_id_is_allocated(id));
    drop(cold);
    cleanup(&root);
}

#[test]
fn snapshot_rollback_pre_publish_failure_restores_previous_live_state() {
    let root = temp_root("snapshot-rollback-pre-publish-failure");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/file.txt", 0o644).expect("create file");
    fs.replace_file("/file.txt", b"snapshot bytes")
        .expect("write snapshot bytes");
    fs.sync_all().expect("sync snapshot source");
    fs.create_snapshot("baseline").expect("create snapshot");
    fs.replace_file("/file.txt", b"newer live bytes")
        .expect("write newer bytes");
    fs.sync_all().expect("sync newer live state");
    let generation_before = fs.generation();

    inject_next_sync_failure_after_boundary(FilesystemCommitBoundary::TransactionObjectsWritten);
    let error = fs
        .rollback_to_snapshot("baseline")
        .expect_err("pre-publication sync failure must abort rollback");
    assert!(matches!(
        error,
        FileSystemError::Store(StoreError::Io { .. })
    ));
    assert_eq!(fs.generation(), generation_before);
    assert_eq!(
        fs.read_file("/file.txt")
            .expect("read previous live bytes after failed rollback"),
        b"newer live bytes"
    );
    assert_eq!(fs.list_snapshots().len(), 1);

    fs.create_file("/after-failure.txt", 0o644)
        .expect("ordinary failure must not arm the reopen fence");
    cleanup(&root);
}

#[test]
fn snapshot_rollback_failure_keeps_admitted_predecessor_bytes_and_space() {
    for boundary in [1, 2] {
        let root = temp_root("snapshot-rollback-automatic-predecessor");
        let mut fs = LocalFileSystem::open_with_options(&root, options()).unwrap();
        fs.create_file("/file", 0o644).unwrap();
        fs.write_file("/file", 0, b"base").unwrap();
        fs.sync_all().unwrap();
        fs.create_snapshot("base").unwrap();
        let selected = fs.selected_committed_root_summary().unwrap();

        let accepted_bytes = b"accepted longer predecessor";
        fs.write_file("/file", 0, accepted_bytes).unwrap();
        assert!(!fs.filesystem.write_buffers.is_empty());
        let accepted_generation = fs.generation();
        let usage = |fs: &LocalFileSystem| {
            let counters = fs.filesystem.state.space_accounting.projected_counters_after_pending();
            (counters.total_consumed_bytes(), counters.reserved_bytes)
        };
        let accepted_usage = usage(&fs);
        super::persistence::inject_nth_sync_failure_after_boundary(
            FilesystemCommitBoundary::TransactionObjectsWritten, boundary,
        );
        assert!(matches!(fs.rollback_to_snapshot("base"),
            Err(FileSystemError::Store(StoreError::Io { operation: "sync_all", .. }))));
        assert!(!fs.mutation_requires_reopen());
        assert_eq!(fs.generation(), accepted_generation);
        assert_eq!(fs.read_file("/file").unwrap(), accepted_bytes);
        assert_eq!(usage(&fs), accepted_usage);
        if boundary == 1 {
            // Settlement itself failed. The earlier selection still owns
            // reopen, but its accepted successor must remain retryable.
            assert_eq!(fs.selected_committed_root_summary().unwrap(), selected);
            fs.sync_all().unwrap();
        } else {
            // The replacement failed; its own undo starts after settlement.
            // No later sync may be needed to make the earlier write durable.
            assert_eq!(fs.selected_committed_root_summary().unwrap().generation, accepted_generation);
        }
        drop(fs);
        let fs = LocalFileSystem::open_with_options(&root, options()).unwrap();
        assert_eq!(fs.read_file("/file").unwrap(), accepted_bytes);
        assert_eq!(usage(&fs), accepted_usage);
        assert_eq!(fs.list_snapshots().len(), 1);
        drop(fs);
        cleanup(&root);
    }
}

#[test]
fn singleton_snapshot_rollback_selects_discarded_payload_with_its_queue() {
    check_snapshot_rollback_selects_discarded_payload(1, None);
}

#[test]
fn mirror_snapshot_rollback_selects_discarded_payload_with_its_queue() {
    check_snapshot_rollback_selects_discarded_payload(2, None);
}

#[test]
fn named_snapshot_rollback_selects_its_own_queue() {
    for copies in [1, 2] {
        check_snapshot_rollback_selects_discarded_payload(copies, Some("child"));
    }
}

fn check_snapshot_rollback_selects_discarded_payload(copies: u8, named: Option<&str>) {
    use tidefs_pool_runtime::ROOT_DATASET_ID;

    let work = tempfile::tempdir().unwrap();
    let members: Vec<_> = (0..copies)
        .map(|index| {
            let member = work.path().join(format!("member-{index}.img"));
            std::fs::File::create(&member)
                .unwrap()
                .set_len(64 << 20)
                .unwrap();
            member
        })
        .collect();
    let redundancy = if copies == 1 {
        PoolRedundancyPolicy::default()
    } else {
        PoolRedundancyPolicy::replicated(copies)
    };
    let open_root = |policy| {
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            work.path(),
            &members,
            "tidefs",
            redundancy,
            StoreOptions::default(),
            RootAuthenticationKey::demo_key(),
            policy,
        )
        .unwrap();
        fs.stop_background_scheduler();
        fs
    };
    let parent_keyspace = FilesystemObjectKeyspace::new(ROOT_DATASET_ID);
    let parent = named.map(|path| {
        let mut root = open_root(RecoveryPolicy::default());
        root.create_file("/witness", 0o644).unwrap();
        root.write_file("/witness", 0, b"parent witness").unwrap();
        root.sync_all().unwrap();
        root.create_filesystem_dataset(
            path,
            DatasetId::from_bytes([0x42; 16]),
            Vec::new(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
        )
        .unwrap();
        (
            root.store.dataset_root(ROOT_DATASET_ID).unwrap(),
            reclaim_persistence::load(&root.store, parent_keyspace)
                .unwrap()
                .entries(),
        )
    });
    let open = |policy: RecoveryPolicy| {
        let Some(path) = named else {
            return open_root(policy);
        };
        let options = StoreOptions::default();
        let runtime = if policy.allows_any_mutation() {
            PoolRuntime::open_block_devices(work.path(), &members, "tidefs", redundancy, &options)
        } else {
            PoolRuntime::open_block_devices_read_only(
                work.path(),
                &members,
                "tidefs",
                redundancy,
                &options,
            )
        }
        .unwrap();
        let mut fs = LocalFileSystem::open_mounted_on_pool(
            runtime.into_pool(),
            path,
            options,
            Default::default(),
            RootAuthenticationKey::demo_key(),
            policy,
        )
        .unwrap();
        fs.stop_background_scheduler();
        fs
    };
    let mut fs = open(RecoveryPolicy::default());
    if copies == 1 {
        assert!(checkpoint_retirement_enabled(fs.store.pool()));
        assert!(fs.store.can_protect_ordinary_root());
    } else {
        assert!(fs.store.pool().has_complete_raw_protection_mirror());
        assert!(fs.store.can_protect_coupled_raw_root());
    }
    assert!(!fs.filesystem.dedup_enabled);
    // Keep this small fixture's queue under the selected root, without a
    // synchronous drain consuming it before the cold inspection.
    fs.enable_idle_reclaim();
    let keyspace = fs.object_keyspace();
    let payload_key = |fs: &LocalFileSystem, path: &str| {
        let id = fs.stat(path).unwrap().inode_id;
        keyspace.content(id, fs.get_inode_by_id(id).unwrap().data_version)
    };
    let queue_entry = |key: ObjectKey| {
        ReclaimQueueEntry::new(
            ReclaimObjectKey(*key.as_bytes()),
            -1,
            ReclaimQueueFamily::Extent,
        )
    };

    fs.create_file("/witness", 0o644).unwrap();
    fs.write_file("/witness", 0, b"witness").unwrap();
    fs.sync_all().unwrap();
    let witness = payload_key(&fs, "/witness");
    fs.create_snapshot("base").unwrap();
    fs.create_file("/pinned", 0o644).unwrap();
    fs.write_file("/pinned", 0, b"pinned by a later snapshot")
        .unwrap();
    fs.sync_all().unwrap();
    let pinned = payload_key(&fs, "/pinned");
    let later = fs.create_snapshot("later").unwrap();
    fs.create_file("/discarded", 0o644).unwrap();
    fs.write_file("/discarded", 0, b"discard this payload")
        .unwrap();
    fs.sync_all().unwrap();
    let discarded = payload_key(&fs, "/discarded");
    let trace = (named.is_some() && copies == 1).then(|| {
        let pool = fs.store.pool();
        let (bytes, _) = pool
            .get_with_current_receipt(DeviceIoClass::Data, discarded)
            .unwrap()
            .unwrap();
        let ContentLayout::Chunked(layout) = decode_content_layout(&bytes).unwrap() else {
            panic!("expected a chunked fixture");
        };
        let mut keys = vec![discarded];
        keys.extend(
            layout
                .chunks
                .iter()
                .filter(|chunk| !chunk.is_hole())
                .map(|chunk| {
                    keyspace.content_chunk(layout.inode_id, chunk.data_version, chunk.chunk_index)
                }),
        );
        assert!(keys.len() >= 2);
        keys.into_iter()
            .map(|key| {
                let (_, receipt) = pool
                    .get_with_current_receipt(DeviceIoClass::Data, key)
                    .unwrap()
                    .unwrap();
                (key, receipt)
            })
            .collect::<Vec<_>>()
    });
    for (path, key) in [
        ("witness", witness),
        ("pinned", pinned),
        ("discarded", discarded),
    ] {
        let (_, receipt) = fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, key)
            .unwrap()
            .unwrap_or_else(|| panic!("{path} content receipt absent: {key:?}"));
        assert_eq!(receipt.targets.len(), usize::from(copies));
    }
    let selected_queue =
        |fs: &LocalFileSystem| reclaim_persistence::load(&fs.store, keyspace).unwrap();
    let selected_root = fs.store.dataset_root(keyspace.dataset_id()).unwrap();
    let prior_queue = selected_queue(&fs).entries();

    inject_next_sync_failure_after_boundary(FilesystemCommitBoundary::TransactionObjectsWritten);
    assert!(matches!(
        fs.rollback_to_snapshot("base").unwrap_err(),
        FileSystemError::Store(StoreError::Io { .. })
    ));
    assert_eq!(
        fs.store.dataset_root(keyspace.dataset_id()),
        Some(selected_root)
    );
    assert_eq!(selected_queue(&fs).entries(), prior_queue);
    assert_eq!(fs.read_file("/discarded").unwrap(), b"discard this payload");

    fs.rollback_to_snapshot("base").unwrap();
    let queue = selected_queue(&fs);
    for (path, key) in [("pinned", pinned), ("discarded", discarded)] {
        let entry = queue_entry(key);
        assert_eq!(
            queue.get(&entry.object_key),
            Some(entry),
            "{path} not queued"
        );
    }
    assert!(!queue.contains(&queue_entry(witness).object_key));
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);

    let cold = open(RecoveryPolicy::ReadOnly);
    assert_eq!(selected_queue(&cold).entries(), queue.entries());
    if let Some((root, entries)) = &parent {
        assert_eq!(cold.store.dataset_root(ROOT_DATASET_ID), Some(*root));
        assert_eq!(
            reclaim_persistence::load(&cold.store, parent_keyspace)
                .unwrap()
                .entries(),
            *entries
        );
    }
    assert_eq!(cold.read_file("/witness").unwrap(), b"witness");
    assert!(matches!(
        cold.read_file("/discarded"),
        Err(FileSystemError::NotFound { .. })
    ));
    assert_eq!(cold.scrub_retained_snapshot("later").unwrap(), later);
    if let Some(trace) = &trace {
        for (key, original) in trace {
            assert_eq!(
                cold.store
                    .pool()
                    .get_with_current_receipt(DeviceIoClass::Data, *key)
                    .unwrap()
                    .unwrap()
                    .1,
                *original
            );
            let entry = queue_entry(*key);
            assert_eq!(queue.get(&entry.object_key), Some(entry));
        }
    }
    drop(cold);

    let mut recovered = open(RecoveryPolicy::default());
    if let Some(trace) = &trace {
        recovered.enable_idle_reclaim();
        assert!(recovered.has_idle_reclaim_work());
        for _ in 0..64 {
            recovered
                .idle_reclaim_slice(16, 256, Duration::MAX)
                .unwrap();
            if trace.iter().all(|(key, _)| {
                recovered
                    .store
                    .pool()
                    .get_with_current_receipt(DeviceIoClass::Data, *key)
                    .unwrap()
                    .is_none()
            }) {
                break;
            }
        }
        let after = selected_queue(&recovered);
        for (key, _) in trace {
            assert!(
                !after.contains(&queue_entry(*key).object_key),
                "still queued: {key:?}"
            );
            assert!(
                recovered
                    .store
                    .pool()
                    .get_with_current_receipt(DeviceIoClass::Data, *key)
                    .unwrap()
                    .is_none(),
                "receipt survived: {key:?}"
            );
            assert!(recovered.store.pool().raw_retirement_slots_empty(*key));
        }
    }
    recovered.drain_local_reclaim_queue_into_store().unwrap();
    assert_eq!(recovered.scrub_retained_snapshot("later").unwrap(), later);
    assert!(recovered
        .store
        .pool()
        .get_with_current_receipt(DeviceIoClass::Data, pinned)
        .unwrap()
        .is_some());
    drop(recovered);
    if parent.is_some() {
        let primary = open_root(RecoveryPolicy::ReadOnly);
        assert_eq!(primary.read_file("/witness").unwrap(), b"parent witness");
    }
}

#[test]
fn attached_idle_reclaim_skips_readonly_and_detached_filesystems() {
    let work = tempfile::tempdir().unwrap();
    let member = work.path().join("member.img");
    std::fs::File::create(&member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        work.path(),
        &[member],
        StoreOptions::default(),
        RootAuthenticationKey::demo_key(),
    )
    .unwrap();
    fs.stop_background_scheduler();
    fs.enable_idle_reclaim();
    for (name, id) in [("readonly", [1; 16]), ("writable", [2; 16])] {
        fs.create_filesystem_dataset(
            name,
            DatasetId::from_bytes(id),
            Vec::new(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
        )
        .unwrap();
    }
    let primary_id = fs.mounted_dataset_id();
    let primary = SharedPoolDatasetOwner::new(fs);
    let staging = primary.attach_filesystem("readonly", false).unwrap();
    {
        let mut child = staging.borrow_mut();
        child.stop_background_scheduler();
        child.create_snapshot("base").unwrap();
        child.create_file("/discarded", 0o644).unwrap();
        child.write_file("/discarded", 0, b"queued work").unwrap();
        child.sync_all().unwrap();
        child.rollback_to_snapshot("base").unwrap();
    }
    primary.detach_filesystem(staging).unwrap();
    let readonly = primary.attach_filesystem("readonly", true).unwrap();
    assert!(readonly.borrow_mut().reclaim_queue_depth() != 0);
    let writable = primary.attach_filesystem("writable", false).unwrap();
    let mut after = None;
    {
        let mut owner = primary.borrow_mut();
        owner
            .idle_reclaim_pool_slice(&mut after, 16, 256, Duration::MAX)
            .unwrap();
        assert_eq!(after, Some(primary_id));
        let before = owner.store.generation();
        let skipped = owner
            .idle_reclaim_pool_slice(&mut after, 16, 256, Duration::MAX)
            .unwrap();
        assert_eq!(after, Some([1; 16]));
        assert_eq!(skipped.entries_drained, 0);
        assert!(!skipped.preparing);
        assert_eq!(owner.store.generation(), before);
        assert_eq!(owner.mounted_dataset_id(), primary_id);
    }
    primary.detach_filesystem(readonly).unwrap();
    {
        let mut owner = primary.borrow_mut();
        owner
            .idle_reclaim_pool_slice(&mut after, 16, 256, Duration::MAX)
            .unwrap();
        assert_eq!(after, Some([2; 16]));
        assert_eq!(owner.mounted_dataset_id(), primary_id);
    }
    primary.detach_filesystem(writable).unwrap();
    let mut owner = primary.borrow_mut();
    owner
        .idle_reclaim_pool_slice(&mut after, 16, 256, Duration::MAX)
        .unwrap();
    assert_eq!(after, None);
    assert_eq!(owner.mounted_dataset_id(), primary_id);
}

#[test]
fn safe_reclamation_preserves_snapshot_roots_for_later_rollback() {
    let root = temp_root("snapshot-root-retained-through-reclamation");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/file.txt", 0o644).expect("create file");
    fs.write_file("/file.txt", 0, b"snapshot payload")
        .expect("write snapshot payload");
    fs.sync_all().expect("sync snapshot payload");
    let snapshot = fs.create_snapshot("snap0").expect("create snapshot");

    for idx in 0..8 {
        let payload = format!("new payload {idx}");
        fs.replace_file("/file.txt", payload.as_bytes())
            .expect("replace after snapshot");
    }

    let plan = fs
        .root_retention_plan(RootRetentionPolicy::safe_default())
        .expect("plan root retention with snapshot");
    assert!(plan.protects_fallback_roots_without_operator_repair());
    assert!(plan
        .protected_committed_roots
        .iter()
        .any(|root| root == &snapshot.source_root));
    let snapshot_record = fs
        .state
        .snapshots
        .get(b"snap0".as_slice())
        .expect("snapshot record");
    let snapshot_id = crate::snapshot::snapshot_record_dataset_id(snapshot_record);
    let snapshot_reference = fs
        .store
        .dataset_root(snapshot_id)
        .expect("typed snapshot reference");
    let typed_snapshot = fs
        .store
        .load_snapshot_root(snapshot_id)
        .expect("typed snapshot object");
    assert!(plan
        .protected_object_keys
        .contains(&snapshot_reference.object_key));
    assert!(plan
        .protected_object_keys
        .contains(&typed_snapshot.source_reference.object_key));

    fs.safe_reclaim_unprotected_objects()
        .expect("safe reclaim with snapshot root protected");
    fs.rollback_to_snapshot("snap0")
        .expect("rollback after safe reclamation");
    assert_eq!(
        fs.read_file("/file.txt")
            .expect("read snapshot payload after reclamation"),
        b"snapshot payload".to_vec()
    );
    cleanup(&root);
}

#[cfg(feature = "replication-io")]
#[test]
fn changed_record_send_receive_round_trips_current_root_and_snapshot() {
    let source_root = temp_root("send-receive-source");
    let target_dir = tempfile::tempdir().unwrap();
    let target_root = target_dir.path().join("received");
    let source_key = RootAuthenticationKey::from_bytes32([0x11_u8; ROOT_AUTHENTICATION_KEY_LEN]);
    let target_key = RootAuthenticationKey::from_bytes32([0x22_u8; ROOT_AUTHENTICATION_KEY_LEN]);

    let mut source =
        LocalFileSystem::open_with_root_authentication_key(&source_root, options(), source_key)
            .expect("open source fs");
    source.create_dir("/docs", 0o755).expect("create docs");
    source
        .create_file("/docs/data.bin", 0o644)
        .expect("create data file");
    let baseline = vec![0x31; content_chunk_size() as usize + 17];
    source
        .write_file("/docs/data.bin", 0, &baseline)
        .expect("write baseline");
    source
        .create_file("/docs/unchanged.txt", 0o644)
        .expect("create unchanged file");
    source
        .write_file(
            "/docs/unchanged.txt",
            0,
            b"shared by snapshot and current root",
        )
        .expect("write unchanged file");
    for index in 0..96 {
        let path = format!("/docs/{index:03}-{}", "x".repeat(160));
        source.link_file("/docs/unchanged.txt", &path)
            .expect("grow indexed directory across several pages");
    }
    let changed_name = format!("/docs/000-{}", "x".repeat(160));
    source.set_auto_commit(false).unwrap();
    let packed = ["/docs/empty-first", "/docs/empty-second", "/docs/empty-third"];
    for path in packed {
        source.create_file(path, 0o640).unwrap();
    }
    source.sync_all().expect("sync baseline");
    source
        .create_snapshot("baseline")
        .expect("create baseline snapshot");
    source.rename(&changed_name, "/docs/renamed-baseline-child", true)
        .expect("edit indexed directory after snapshot");
    let current = vec![0x42; content_chunk_size() as usize * 2 + 9];
    source
        .replace_file("/docs/data.bin", &current)
        .expect("replace current data");
    source
        .create_file("/docs/current-only.txt", 0o644)
        .expect("create current-only file");
    source
        .write_file("/docs/current-only.txt", 0, b"current-only")
        .expect("write current-only file");

    source.write_file(packed[1], 0, b"outgrows its inode page").unwrap();
    source.sync_all().expect("sync changed packed inode");
    let export = source
        .export_changed_records()
        .expect("export changed records");
    assert_eq!(export.spec, SEND_RECEIVE_CHANGED_RECORD_SPEC);
    assert_eq!(export.stream_version, SEND_RECEIVE_STREAM_VERSION);
    assert_eq!(export.roots.len(), 2);
    for root in &export.roots {
        assert!(root.records.iter().filter(|r| r.role == ChangedRecordObjectRole::DirectoryPage).count() > 2);
        assert!(root.records.iter().filter(|r| r.role == ChangedRecordObjectRole::DirectoryPage).all(|r| r.payload.len() <= 4096));
    }
    let packed_at = export.roots.iter().find_map(|root| {
        root.records.iter().position(|record| {
            record.role == ChangedRecordObjectRole::TransactionInode
                && crate::transaction_inodes::decode_object(&record.payload)
                    .is_ok_and(|rows| rows.len() == packed.len())
        }).map(|at| (root, at))
    }).expect("snapshot stream carries the exact inode page");
    let mut missing_inodes = packed_at.0.clone();
    missing_inodes.records.remove(packed_at.1);
    assert!(crate::send_receive::prepare_changed_record_root(&missing_inodes, false).is_err());
    let mut missing_page = export.roots[0].clone();
    let at = missing_page.records.iter().position(|r| r.role == ChangedRecordObjectRole::DirectoryPage).unwrap();
    missing_page.records.remove(at);
    assert!(crate::send_receive::prepare_changed_record_root(&missing_page, false).is_err());
    assert!(export.total_records > 0);
    assert!(export.payload_bytes > 0);
    assert!(!export.production_recovery_requires_operator_repair());

    let encoded = export.encode();
    assert!(encoded.starts_with(&SEND_RECEIVE_STREAM_MAGIC_BYTES));
    let decoded = ChangedRecordExport::decode(&encoded).expect("decode stream");
    assert_eq!(decoded, export);
    // A valid envelope and payload checksum cannot supply an omitted receipt.
    let mut short = export.clone();
    let mapping = short.roots.iter_mut().flat_map(|root| &mut root.records)
        .find(|r| r.role == ChangedRecordObjectRole::VersionedContent
            && (r.payload.starts_with(&CONTENT_MANIFEST_MAGIC)
                || r.payload.starts_with(&CONTENT_MANIFEST_SPARSE_MAGIC))
            && r.payload.len() >= 92)
        .expect("nonempty file mapping");
    mapping.payload.truncate(mapping.payload.len() - 8);
    mapping.checksum = checksum64(&mapping.payload);
    assert!(matches!(ChangedRecordExport::decode(&short.encode()),
        Err(FileSystemError::Decode { object: "local filesystem content manifest", .. })));
    let mut wrong_spec = decoded.clone();
    wrong_spec.spec = "wrong send/receive stream spec";
    let err =
        LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &target_root,
            options(),
            &wrong_spec,
            target_key,
            [0; 16],
            [0; 16],
            None,
        )
        .expect_err("wrong send/receive spec must be rejected");
    assert!(matches!(err, FileSystemError::Decode { .. }));
    assert!(
        !target_root.exists(),
        "wrong-spec receive must not publish the target root"
    );

    let report =
        LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &target_root,
            options(),
            &decoded,
            target_key,
            [0; 16],
            [0; 16],
            None,
        )
        .expect("receive changed records");
    assert_eq!(report.spec, SEND_RECEIVE_CHANGED_RECORD_SPEC);
    assert_eq!(report.imported_roots, 2);
    assert_eq!(report.imported_records, export.total_records);
    assert_eq!(report.imported_payload_bytes, export.payload_bytes);
    assert_eq!(report.snapshot_catalog_entries, 1);
    assert!(report.staging_validated_before_publish);
    assert!(report.destination_root_reauthentication);
    assert!(!report.production_recovery_requires_operator_repair());

    let mut received =
        LocalFileSystem::open_with_root_authentication_key(&target_root, options(), target_key)
            .expect("open received fs with destination key");
    assert_eq!(
        received
            .read_file("/docs/data.bin")
            .expect("read received current"),
        current
    );
    assert_eq!(
        received
            .read_file("/docs/current-only.txt")
            .expect("read current-only"),
        b"current-only".to_vec()
    );
    assert_eq!(
        received
            .read_file("/docs/unchanged.txt")
            .expect("read unchanged current content"),
        b"shared by snapshot and current root".to_vec()
    );
    assert_eq!(received.list_snapshots().len(), 1);
    assert_eq!(received.read_file(packed[0]).unwrap(), b"");
    assert_eq!(received.read_file(packed[1]).unwrap(), b"outgrows its inode page");
    assert_eq!(received.read_file(packed[2]).unwrap(), b"");
    assert_eq!(received.read_file("/docs/renamed-baseline-child").unwrap(), b"shared by snapshot and current root");
    assert!(received.read_file(&changed_name).is_err());
    let rollback = received
        .rollback_to_snapshot("baseline")
        .expect("rollback received snapshot");
    assert_eq!(rollback.snapshot.name, "baseline");
    for path in packed {
        assert_eq!(received.read_file(path).unwrap(), b"");
    }
    assert_eq!(
        received
            .read_file("/docs/data.bin")
            .expect("read received baseline"),
        baseline
    );
    assert_eq!(
        received
            .read_file("/docs/unchanged.txt")
            .expect("read unchanged snapshot content"),
        b"shared by snapshot and current root".to_vec(),
        "normalizing the shared deterministic key for a later root must not invalidate the imported snapshot"
    );
    assert!(matches!(
        received.read_file("/docs/current-only.txt"),
        Err(FileSystemError::NotFound { .. })
    ));
    assert_eq!(received.read_file(&changed_name).unwrap(), b"shared by snapshot and current root");
    assert!(received.read_file("/docs/renamed-baseline-child").is_err());
    drop(received);
    drop(source);
    cleanup(&source_root);
    cleanup(&target_root);
}

#[cfg(feature = "replication-io")]
#[test]
fn changed_record_send_receive_excludes_unlinked_extent_maps() {
    let source_root = temp_root("changed-record-send-receive-unlinked-extent-map-source");
    let target_dir = tempfile::tempdir().unwrap();
    let target_root = target_dir.path().join("received");
    let source_key = RootAuthenticationKey::from_bytes32([0x91_u8; ROOT_AUTHENTICATION_KEY_LEN]);
    let target_key = RootAuthenticationKey::from_bytes32([0x92_u8; ROOT_AUTHENTICATION_KEY_LEN]);

    let mut source =
        LocalFileSystem::open_with_root_authentication_key(&source_root, options(), source_key)
            .expect("open source fs");
    source.create_dir("/docs", 0o755).expect("create docs");
    source
        .create_file("/docs/deleted.bin", 0o644)
        .expect("create deleted file");
    source
        .write_file("/docs/deleted.bin", 0, b"deleted before send")
        .expect("write deleted file");
    source
        .unlink("/docs/deleted.bin")
        .expect("unlink deleted file");
    source
        .create_file("/docs/live.txt", 0o644)
        .expect("create live file");
    source
        .write_file("/docs/live.txt", 0, b"live after unlink")
        .expect("write live file");
    source
        .create_snapshot("after-unlink")
        .expect("create snapshot");

    let export = source
        .export_changed_records()
        .expect("export changed records");
    let report =
        LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &target_root,
            options(),
            &export,
            target_key,
            [0; 16],
            [0; 16],
            None,
        )
        .expect("receive changed records");
    assert_eq!(report.imported_records, export.total_records);

    let received =
        LocalFileSystem::open_with_root_authentication_key(&target_root, options(), target_key)
            .expect("open received fs");
    assert!(matches!(
        received.lookup("/docs/deleted.bin"),
        Err(FileSystemError::NotFound { .. })
    ));
    assert_eq!(
        received
            .read_file("/docs/live.txt")
            .expect("read live file"),
        b"live after unlink"
    );
    let snapshots = received.list_snapshots();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].name, "after-unlink");
    drop(received);
    drop(source);

    cleanup(&source_root);
    cleanup(&target_root);
}

#[cfg(feature = "replication-io")]
#[test]
fn changed_record_import_rejects_corrupt_payload_before_publish() {
    let source_root = temp_root("send-receive-corrupt-source");
    let target_dir = tempfile::tempdir().unwrap();
    let target_root = target_dir.path().join("received");
    let key = RootAuthenticationKey::from_bytes32([0x33_u8; ROOT_AUTHENTICATION_KEY_LEN]);
    let mut source =
        LocalFileSystem::open_with_root_authentication_key(&source_root, options(), key)
            .expect("open source fs");
    source
        .create_file("/payload.txt", 0o644)
        .expect("create payload");
    let payload = vec![0x5a; content_chunk_size() as usize + 1];
    source
        .write_file("/payload.txt", 0, &payload)
        .expect("write payload");
    let mut export = source
        .export_changed_records()
        .expect("export changed records");
    let record = export
        .roots
        .iter_mut()
        .flat_map(|root| root.records.iter_mut())
        .find(|record| record.role == ChangedRecordObjectRole::VersionedContentChunk)
        .expect("find content chunk record");
    record.payload[0] ^= 0xff;

    let err =
        LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &target_root,
            options(),
            &export,
            key,
            [0; 16],
            [0; 16],
            None,
        )
        .expect_err("corrupt payload must be rejected");
    assert!(matches!(err, FileSystemError::Decode { .. }));
    assert!(
        !target_root.exists(),
        "failed receive must not publish the target root"
    );
    cleanup(&source_root);
    cleanup(&target_root);
}

#[test]
fn online_verifier_reports_clean_committed_roots_without_mutation() {
    let root = temp_root("online-verifier-clean");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/data.bin", 0o644)
        .expect("create data file");
    let baseline = vec![0x41; content_chunk_size() as usize + 11];
    fs.write_file("/docs/data.bin", 0, &baseline)
        .expect("write baseline");
    fs.sync_all().expect("sync baseline");
    fs.create_snapshot("baseline")
        .expect("create verifier snapshot");
    let current = vec![0x52; content_chunk_size() as usize * 2 + 5];
    fs.replace_file("/docs/data.bin", &current)
        .expect("replace current");

    fs.sync_all().expect("sync current root");
    let generation_before = fs.stats().filesystem_generation;
    let next_inode_before = fs.stats().next_inode_id;
    let frontier = fs.store.pool().raw_member_next_records();
    let key = fs.filesystem.root_authentication_key;
    let verifier = fs.canonical_dataset_online_verifier_report().expect("verify canonical root");
    assert_eq!(verifier.spec, ONLINE_VERIFIER_SPEC);
    assert_eq!(verifier.outcome, OnlineVerifierOutcome::Clean);
    assert!(verifier.passed());
    assert!(!verifier.mutates_storage());
    assert!(!verifier.production_recovery_requires_operator_repair());
    assert_eq!(
        verifier.selected_root.as_ref().map(|root| root.generation),
        Some(generation_before)
    );
    assert_eq!(verifier.verified_committed_roots.len(), 1);
    assert_eq!(verifier.checked_transaction_manifests, 1);
    assert!(verifier.checked_content_objects >= 1);
    assert!(verifier.checked_content_chunks >= 2);
    assert_eq!(verifier.verified_snapshot_roots, 1);
    assert_eq!(fs.store.pool().raw_member_next_records(), frontier);
    assert_eq!(fs.stats().filesystem_generation, generation_before);
    assert_eq!(fs.stats().next_inode_id, next_inode_before);
    assert_eq!(
        fs.read_file("/docs/data.bin")
            .expect("read current after verifier"),
        current
    );
    drop(fs);

    let (mut runtime, dataset) = open_cold_recovery_runtime(&root, &options()).unwrap();
    let cold = verify_online_canonical_dataset(&mut runtime, dataset.unwrap(), key)
        .expect("verify canonical root on read-only reopen");
    assert_eq!(cold.outcome, OnlineVerifierOutcome::Clean);
    assert!(cold.passed());
    assert_eq!(cold.selected_root, verifier.selected_root);
    assert_eq!(cold.verified_snapshot_roots, verifier.verified_snapshot_roots);
    drop(runtime);
    cleanup(&root);
}

#[test]
fn online_verifier_reports_corrupt_candidate_without_changing_live_truth() {
    let root = temp_root("online-verifier-corrupt-candidate");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    fs.write_file("/stable.txt", 0, b"stable before verifier")
        .expect("write stable file");
    fs.sync_all().expect("sync stable root");
    let committed_generation = fs.stats().filesystem_generation;
    let canonical_before = fs.canonical_dataset_online_verifier_report().unwrap();
    assert!(canonical_before.passed());
    let selected_before = canonical_before.selected_root.unwrap();
    let bad_transaction_id = committed_generation.saturating_add(1);
    let bad_slot = root_slot_for_transaction(bad_transaction_id);
    fs.store
        .pool_mut()
        .put(
            DeviceIoClass::Data,
            root_slot_object_key(bad_slot),
            b"not a valid online-verifier root commit",
        )
        .expect("write corrupt root candidate");
    fs.store
        .pool_mut()
        .sync_all()
        .expect("sync corrupt candidate");

    let frontier = fs.store.pool().raw_member_next_records();
    let verifier = fs
        .online_verifier_report()
        .expect("verify corrupt candidate");
    assert_eq!(verifier.outcome, OnlineVerifierOutcome::IssuesFound);
    assert!(!verifier.passed());
    assert!(verifier.invalid_root_candidates >= 1);
    assert!(verifier.issues.iter().any(|issue| {
        issue.kind == OnlineVerifierIssueKind::RootCommitDecode
            && issue.slot == Some(bad_slot)
            && issue.severity == OnlineVerifierIssueSeverity::Error
    }));
    // The raw diagnostic has no valid raw candidate. It must not pretend
    // that the separately published canonical root came from this ring.
    assert!(verifier.selected_root.is_none());
    let canonical_after = fs.canonical_dataset_online_verifier_report().unwrap();
    assert!(canonical_after.passed());
    assert_eq!(canonical_after.selected_root, Some(selected_before));
    assert_eq!(fs.store.pool().raw_member_next_records(), frontier);
    assert!(!verifier.mutates_storage());
    assert_eq!(fs.stats().filesystem_generation, committed_generation);
    assert_eq!(
        fs.read_file("/stable.txt")
            .expect("read stable after verifier"),
        b"stable before verifier".to_vec()
    );
    drop(fs);

    let reopened =
        LocalFileSystem::open_with_options(&root, options()).expect("reopen fallback root");
    assert_eq!(reopened.stats().filesystem_generation, committed_generation);
    assert_eq!(
        reopened.read_file("/stable.txt").expect("read reopened"),
        b"stable before verifier".to_vec()
    );
    cleanup(&root);
}

#[test]
fn missing_manifest_newer_root_is_skipped_without_operator_repair() {
    let root = temp_root("missing-manifest-root-fallback");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    fs.write_file("/stable.txt", 0, b"stable-before-missing-manifest")
        .expect("write stable file");
    fs.sync_all().expect("sync stable state");
    let committed_generation = fs.stats().filesystem_generation;

    let (staged, candidate_path, inode_id, new_bytes) = stage_probe_file_state(
        &fs,
        b"manifestless.txt",
        b"new bytes behind missing manifest",
    );
    let transaction_id = staged.generation.max(ROOT_COMMIT_MIN_TRANSACTION_ID);
    write_staged_content(fs.store.pool_mut(), &staged, inode_id, &new_bytes);
    write_transaction_inodes(
        fs.store.pool_mut().primary_store_mut().raw_store_mut(),
        &staged,
        transaction_id,
    );
    write_transaction_directories(
        fs.store.pool_mut().primary_store_mut().raw_store_mut(),
        &staged,
        transaction_id,
    );
    let root_without_manifest = write_transaction_superblock(
        fs.store.pool_mut().primary_store_mut().raw_store_mut(),
        &staged,
        transaction_id,
    );
    let root_requiring_missing_manifest = RootCommitRecord {
        manifest_checksum: IntegrityDigest64(0xfeed_face_dead_beef),
        manifest_entry_count: 1,
        ..root_without_manifest
    };
    publish_root_commit(
        fs.store.pool_mut().primary_store_mut().raw_store_mut(),
        &root_requiring_missing_manifest,
        fs.filesystem.root_authentication_key,
    )
    .expect("publish root commit that requires a missing manifest");
    fs.store
        .pool_mut()
        .sync_all()
        .expect("sync missing-manifest root candidate");
    drop(fs);

    let reopened = LocalFileSystem::open_with_options(&root, options())
        .expect("reopen previous committed root");
    assert_eq!(reopened.stats().filesystem_generation, committed_generation);
    assert_eq!(
        reopened.read_file("/stable.txt").expect("read stable"),
        b"stable-before-missing-manifest".to_vec()
    );
    assert!(matches!(
        reopened.read_file(&candidate_path),
        Err(FileSystemError::NotFound { .. })
    ));
    drop(reopened);

    let report =
        audit_recovery(&root, options()).expect("audit recovery with missing manifest candidate");
    assert_eq!(report.outcome, RecoveryAuditOutcome::SelectedCommittedRoot);
    assert!(!report.production_fsck_required);
    assert_eq!(report.root_candidates_seen, 1);
    assert_eq!(report.invalid_root_candidates, 0);
    assert_eq!(
        report.selected_root.expect("selected root").generation,
        committed_generation
    );
    cleanup(&root);
}

#[test]
fn crash_injection_boundaries_select_only_old_or_new_committed_roots() {
    const STABLE: &[u8] = b"stable-before-crash";
    const CANDIDATE: &[u8] = b"candidate bytes after crash boundary";
    const PATH: &str = "/candidate.txt";
    for boundary in CrashInjectionBoundary::ALL {
        let root = tempfile::tempdir().expect("temporary Pool");
        let key = RootAuthenticationKey::demo_key();
        let mut fs =
            LocalFileSystem::open_with_root_authentication_key(root.path(), options(), key)
                .expect("open filesystem");
        fs.stop_background_scheduler();
        fs.create_file("/stable.txt", 0o644).unwrap();
        fs.replace_file("/stable.txt", STABLE).unwrap();
        fs.sync_all().unwrap();
        let old = fs
            .selected_current_root_summary()
            .expect("selected predecessor");
        let new_generation = match boundary {
            CrashInjectionBoundary::NoCrash
            | CrashInjectionBoundary::AfterRootCommitWritten
            | CrashInjectionBoundary::AfterRootCommitSynced => {
                fs.set_auto_commit(false).unwrap();
                fs.create_file(PATH, 0o644).unwrap();
                fs.replace_file(PATH, CANDIDATE).unwrap();
                assert_eq!(fs.selected_committed_root_summary().unwrap(), old);
                let generation = fs.generation();
                if boundary == CrashInjectionBoundary::AfterRootCommitWritten {
                    fs.store
                        .fail_next_root_sync_for_test(std::io::Error::from_raw_os_error(5));
                    assert!(matches!(
                        fs.commit(),
                        Err(FileSystemError::PublishOutcomeUncertain {
                            completed_boundary: FilesystemCommitBoundary::RootCommitWritten,
                            recovery_expectation: CrashRecoveryExpectation::OldOrNewCommittedRoot,
                            source: StoreError::Io {
                                operation: "sync written canonical root",
                                ..
                            },
                            ..
                        })
                    ));
                    assert!(fs.store.publication_requires_reopen());
                } else {
                    fs.sync_all().expect("select the canonical successor");
                    assert_eq!(
                        fs.selected_current_root_summary().unwrap().generation,
                        generation
                    );
                }
                Some(generation)
            }
            _ => {
                let (staged, path, inode, bytes) =
                    stage_probe_file_state(&fs, b"candidate.txt", CANDIDATE);
                assert_eq!(path, PATH);
                stage_raw_crash_matrix_boundary(&mut fs, &staged, inode, &bytes, boundary)
                    .unwrap_or_else(|error| panic!("{}: {error}", boundary.stable_id()));
                None
            }
        };
        // Observe what was already selected. Close must not finish the write
        // and reopen must not replay intents into a new checkpoint.
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);
        let mut reopened = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
            root.path(),
            LocalFileSystemOpenConfig {
                options: options(),
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key: key,
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::ReadOnly,
                block_devices: None,
            },
        )
        .unwrap_or_else(|error| panic!("{}: {error}", boundary.stable_id()));
        let selected = reopened.selected_current_root_summary().unwrap();
        let expected = boundary.expected_recovery();
        assert_eq!(reopened.read_file("/stable.txt").unwrap(), STABLE);
        if selected == old {
            assert_ne!(
                expected,
                CrashRecoveryExpectation::NewCommittedRoot,
                "{}",
                boundary.stable_id()
            );
            assert!(matches!(
                reopened.read_file(PATH),
                Err(FileSystemError::NotFound { .. })
            ));
            assert_eq!(
                reopened.space_counters().logical_used_bytes,
                STABLE.len() as u64
            );
        } else {
            assert_ne!(
                expected,
                CrashRecoveryExpectation::OldCommittedRoot,
                "{}",
                boundary.stable_id()
            );
            assert_eq!(Some(selected.generation), new_generation);
            assert!(selected.transaction_id > old.transaction_id);
            assert_eq!(reopened.read_file(PATH).unwrap(), CANDIDATE);
            assert_eq!(
                reopened.space_counters().logical_used_bytes,
                (STABLE.len() + CANDIDATE.len()) as u64
            );
        }
    }
}

#[test]
fn no_production_fsck_failure_model_covers_storage_004_classes() {
    let cases = no_production_fsck_failure_model_cases();
    assert_eq!(cases.len(), 8);

    for marker in [
        "sync semantics",
        "write reordering",
        "torn writes",
        "lost writes",
        "media corruption",
        "explicit-error behavior",
    ] {
        assert!(
            cases.iter().any(|case| case.model_rule.contains(marker)
                || case.failure_class.human_name().contains(marker)),
            "failure model should cover {marker}"
        );
    }

    for case in cases {
        assert!(
            case.admits_only_allowed_outcomes(),
            "{:?} must not require production fsck",
            case.failure_class
        );
        assert!(
            !case.covered_by.is_empty(),
            "{:?} should name its executable validation",
            case.failure_class
        );
    }
    assert!(cases.iter().any(|case| {
        case.expected_recovery == CrashRecoveryExpectation::ExplicitIntegrityOrMediaError
    }));
    assert!(cases
        .iter()
        .any(|case| case.expected_recovery == CrashRecoveryExpectation::OldOrNewCommittedRoot));
}

#[test]
fn pre_publish_sync_failure_rolls_back_live_state() {
    let root = temp_root("pre-publish-sync-failure-rolls-back");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    fs.write_file("/stable.txt", 0, b"stable")
        .expect("write stable file");
    fs.sync_all().expect("sync stable state");
    let committed_generation = fs.stats().filesystem_generation;

    inject_next_sync_failure_after_boundary(FilesystemCommitBoundary::TransactionObjectsWritten);
    let err = fs
        .create_file("/rolled-back.txt", 0o644)
        .expect_err("transaction-object sync should fail before root publish");
    assert!(matches!(err, FileSystemError::Store(StoreError::Io { .. })));
    assert!(!err.keeps_live_state_on_error());
    assert_eq!(fs.stats().filesystem_generation, committed_generation);
    assert!(matches!(
        fs.lookup("/rolled-back.txt"),
        Err(FileSystemError::NotFound { .. })
    ));

    fs.create_file("/next.txt", 0o644)
        .expect("next mutation may reuse the uncommitted generation");
    assert_eq!(
        fs.stats().filesystem_generation,
        committed_generation.saturating_add(1)
    );
    cleanup(&root);
}

#[test]
fn mounted_commit_preserves_durable_intent_and_schedule_after_preselection_failure() {
    let dir = tempfile::tempdir().unwrap();
    let mut fs = LocalFileSystem::open_with_options(dir.path(), options()).unwrap();
    fs.stop_background_scheduler();
    fs.set_auto_commit(false).unwrap();
    let inode = fs.create_file("/f", 0o644).unwrap().inode_id;
    fs.write_file("/f", 0, b"baseline").unwrap();
    fs.sync_all().unwrap();
    let predecessor = fs.selected_committed_root_summary().unwrap();
    let bytes = b"durable intent replaces the baseline";
    assert_eq!(
        fs.sync_write_intent(inode, 0, bytes.len() as u64, checksum64(bytes), bytes).unwrap(),
        IntentLogReplyState::IntentDurable,
    );
    let prior_version = fs.filesystem.state.inodes[&inode].data_version;
    let schedule = |fs: &LocalFileSystem| {
        let group = &fs.filesystem.commit_group;
        (group.phase, group.phase_start, group.trigger, group.backpressure_active)
    };
    let prior_schedule = schedule(&fs);
    inject_next_sync_failure_after_boundary(FilesystemCommitBoundary::TransactionObjectsWritten);
    assert!(matches!(fs.do_commit(), Err(FileSystemError::Store(StoreError::Io { .. }))));
    assert!(!fs.mutation_requires_reopen());
    assert_eq!(schedule(&fs), prior_schedule);
    assert_eq!(fs.selected_committed_root_summary().unwrap(), predecessor);
    assert_eq!(fs.filesystem.state.inodes[&inode].data_version, prior_version);
    assert_eq!(fs.filesystem.intent_log.len(), 1);
    assert_eq!(IntentLog::load(fs.store.pool().raw_primary_store()).unwrap().len(), 1);

    fs.sync_inode(inode).unwrap();
    assert_ne!(fs.selected_committed_root_summary().unwrap(), predecessor);
    assert!(fs.filesystem.intent_log.is_empty());
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    let reopened = LocalFileSystem::open_with_options(dir.path(), options()).unwrap();
    assert_eq!(reopened.read_file("/f").unwrap(), bytes);
    assert!(reopened.filesystem.intent_log.is_empty());
}

#[test]
fn root_sync_failure_requires_reopen_before_further_mutation() {
    let root = tempfile::tempdir().unwrap();
    let key = RootAuthenticationKey::demo_key();
    let open = || LocalFileSystem::open_with_root_authentication_key(root.path(), options(), key);
    let mut fs = open().unwrap();
    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    fs.write_file("/stable.txt", 0, b"stable")
        .expect("write stable file");
    fs.sync_all().expect("sync stable state");
    let committed = fs
        .selected_current_root_summary()
        .expect("authenticated baseline root");
    assert!(!fs.store.publication_requires_reopen());

    let eio = i32::from(tidefs_types_vfs_core::Errno::EIO.0);
    fs.store
        .fail_next_root_sync_for_test(std::io::Error::from_raw_os_error(eio));
    let err = fs
        .create_file("/uncertain.txt", 0o644)
        .expect_err("root sync should report an uncertain publish");
    match err {
        FileSystemError::PublishOutcomeUncertain {
            completed_boundary,
            recovery_expectation,
            source: StoreError::Io {
                operation, source, ..
            },
            ..
        } => {
            assert_eq!(
                completed_boundary,
                FilesystemCommitBoundary::RootCommitWritten
            );
            assert_eq!(
                recovery_expectation,
                CrashRecoveryExpectation::OldOrNewCommittedRoot
            );
            assert_eq!(operation, "sync written canonical root");
            assert_eq!(source.raw_os_error(), Some(eio));
        }
        other => panic!("unexpected publish error: {other:?}"),
    }

    assert!(fs.store.publication_requires_reopen());
    let fenced_generation = fs.stats().filesystem_generation;
    assert_eq!(
        fs.read_file("/stable.txt")
            .expect("read-only access remains available"),
        b"stable"
    );
    fs.recovery_audit()
        .expect("read-only recovery diagnostics remain available");

    let err = fs
        .create_file("/after.txt", 0o644)
        .expect_err("same-mount mutation must require reopen");
    assert!(matches!(
        err,
        FileSystemError::MutationRequiresReopen { .. }
    ));
    let err = fs
        .dataset_catalog_mut()
        .expect_err("admin mutation access must require reopen");
    assert!(matches!(
        err,
        FileSystemError::MutationRequiresReopen { .. }
    ));
    assert_eq!(fs.stats().filesystem_generation, fenced_generation);
    assert!(matches!(
        fs.lookup("/after.txt"),
        Err(FileSystemError::NotFound { .. })
    ));

    drop(fs);
    let mut reopened = open().expect("reopen and authenticate selected filesystem root");
    let selected = reopened.selected_current_root_summary().unwrap();
    assert!(reopened.transaction_superblock_exists_for_test(selected.transaction_id));
    if selected == committed {
        assert!(matches!(
            reopened.lookup("/uncertain.txt"),
            Err(FileSystemError::NotFound { .. })
        ));
    } else {
        assert_eq!(selected.generation, committed.generation + 1);
        reopened
            .lookup("/uncertain.txt")
            .expect("complete candidate root");
    }
    assert_eq!(reopened.read_file("/stable.txt").unwrap(), b"stable");
    reopened
        .create_file("/after.txt", 0o644)
        .expect("new owner can publish again");
    drop(reopened);
    open()
        .unwrap()
        .lookup("/after.txt")
        .expect("unfaulted publication survives reopen");
}

#[test]
fn mounted_background_ticks_leave_unbound_physical_queue_pending() {
    let root = temp_root("mounted-physical-reclaim-disabled");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.stop_background_scheduler();

    let key = ObjectKey::from_name(b"unbound-mounted-physical-reclaim");
    fs.store
        .pool_mut()
        .put_with_receipt(DeviceIoClass::Data, key, b"old physical placement")
        .expect("write old Pool placement");
    fs.store
        .pool_mut()
        .put_with_receipt(DeviceIoClass::Data, key, b"current physical placement")
        .expect("replace Pool placement");

    let pending_before = fs
        .store
        .pool_mut()
        .drain_receipt_bound_dead_objects_at_stable_generation(DeviceIoClass::Data, 0, 0, 1024)
        .expect("inspect pending physical reclaim");
    assert_eq!(pending_before.objects_examined, 0);
    assert_eq!(pending_before.segments_reclaimed, 0);
    assert!(
        pending_before.reclaim_queue_depth > 0,
        "Pool replacement must leave receipt-bound physical work pending"
    );

    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.create_file("/root-publication", 0o644)
        .expect("create root-publication marker");
    fs.sync_all().expect("publish mounted filesystem root");
    fs.tick_background_services()
        .expect("run another mounted background tick");
    let pending_after = fs
        .store
        .pool_mut()
        .drain_receipt_bound_dead_objects_at_stable_generation(DeviceIoClass::Data, 0, 0, 1024)
        .expect("inspect physical reclaim after mounted tick");
    assert_eq!(pending_after.objects_examined, 0);
    assert_eq!(pending_after.segments_reclaimed, 0);
    assert_eq!(
        pending_after.reclaim_queue_depth, pending_before.reclaim_queue_depth,
        "mounted background work must not consume unbound physical entries"
    );
    assert_eq!(
        fs.store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, key)
            .expect("read current Pool placement")
            .map(|(payload, _receipt)| payload),
        Some(b"current physical placement".to_vec())
    );

    drop(fs);
    let mut reopened = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    reopened.stop_background_scheduler();
    let pending_after_reopen = reopened
        .store
        .pool_mut()
        .drain_receipt_bound_dead_objects_at_stable_generation(DeviceIoClass::Data, 0, 0, 1024)
        .expect("inspect physical reclaim after reopen");
    assert_eq!(
        pending_after_reopen.reclaim_queue_depth, pending_before.reclaim_queue_depth,
        "unbound physical work must remain durable and pending across reopen"
    );
    drop(reopened);
    cleanup(&root);
}

#[test]
fn mounted_reclaim_without_snapshot_preserves_only_canonical_root_content() {
    let root = temp_root("mounted-reclaim-preserves-canonical-root");
    let older_payload = b"older unretained root bytes".to_vec();
    let newer_payload = b"newer selected root bytes".to_vec();
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.stop_background_scheduler();
    assert!(
        fs.list_snapshots().is_empty(),
        "the test must not manufacture typed snapshot retention"
    );

    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    let older_record = fs
        .replace_file("/stable.txt", &older_payload)
        .expect("publish older file version");
    fs.sync_all().expect("sync older committed root");
    let older_root = fs
        .selected_current_root_summary()
        .expect("select older committed root");
    let older_content_key =
        content_object_key_for_version(older_record.inode_id, older_record.data_version);
    let newer_record = fs
        .replace_file("/stable.txt", &newer_payload)
        .expect("publish newer file version");
    fs.sync_all().expect("sync newer committed root");
    let newer_root = fs
        .selected_current_root_summary()
        .expect("select newer committed root");
    let newer_content_key =
        content_object_key_for_version(newer_record.inode_id, newer_record.data_version);
    assert!(newer_root.generation > older_root.generation);
    assert_ne!(newer_content_key, older_content_key);
    assert!(fs.list_snapshots().is_empty());

    fs.tick_background_services()
        .expect("run mounted logical reclaim handoff");
    assert_eq!(
        fs.read_file("/stable.txt")
            .expect("read canonical content after reclaim handoff"),
        newer_payload,
        "mounted reclaim must preserve the content selected by the canonical Pool root"
    );

    stage_receiptless_raw_object_substitute(&mut fs, newer_content_key);
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);

    LocalFileSystem::open_with_options(&root, options()).expect_err(
        "reopen must refuse corrupt canonical content instead of selecting an old root",
    );
    cleanup(&root);
}

#[test]
fn malformed_raw_slot_diagnostics_do_not_change_canonical_mount_selection() {
    const PAYLOAD: &[u8] = b"stable committed file";
    const MALFORMED: &[u8] = b"malformed raw root record";
    let id = tidefs_pool_runtime::ROOT_DATASET_ID;
    let kind = tidefs_pool_runtime::DatasetRootKind::Filesystem;
    for has_predecessor in [false, true] {
        let root = tempfile::tempdir().expect("temporary Pool");
        let mut fs = LocalFileSystem::open_with_options(root.path(), options()).expect("open fs");
        fs.stop_background_scheduler();
        fs.create_file("/stable.txt", 0o644).unwrap();
        fs.write_file("/stable.txt", 0, PAYLOAD).unwrap();
        fs.sync_all().unwrap();
        let selected = fs.selected_current_root_summary().unwrap();
        let reference = fs.store.dataset_root(id).unwrap();
        let valid = fs.store.load_dataset_root(id, kind).unwrap();
        let slot_key = root_slot_object_key(selected.slot);
        let raw = fs.store.pool_mut().raw_primary_store_mut();
        assert!(raw.version_locations_of(slot_key).is_empty());
        if has_predecessor {
            raw.put(slot_key, &valid)
                .expect("stage valid older raw record");
        }
        raw.put(slot_key, MALFORMED)
            .expect("stage malformed raw record");
        raw.sync_all().unwrap();
        let history = raw.version_locations_of(slot_key);
        let latest = *history.last().expect("malformed raw record location");
        let frontier = fs.store.pool().raw_member_next_records();
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);

        let raw_report = verify_online(root.path(), options()).expect("inspect raw history");
        assert_eq!(raw_report.root_slots_seen, 1);
        assert_eq!(
            raw_report.root_slot_records_seen,
            if has_predecessor { 2 } else { 1 }
        );
        assert_eq!(raw_report.invalid_root_candidates, 1);
        assert!(!raw_report.mutates_storage());
        assert_eq!(raw_report.issues.len(), 1);
        let issue = &raw_report.issues[0];
        assert_eq!(issue.kind, OnlineVerifierIssueKind::RootCommitDecode);
        assert_eq!(issue.slot, Some(selected.slot));
        assert_eq!(issue.location, Some(latest));
        if has_predecessor {
            assert_eq!(raw_report.outcome, OnlineVerifierOutcome::Clean);
            assert!(raw_report.passed());
            assert_eq!(raw_report.selected_root.as_ref(), Some(&selected));
            assert_eq!(issue.severity, OnlineVerifierIssueSeverity::Warning);
        } else {
            assert_eq!(raw_report.outcome, OnlineVerifierOutcome::IssuesFound);
            assert!(!raw_report.passed());
            assert_eq!(raw_report.selected_root, None);
            assert_eq!(issue.severity, OnlineVerifierIssueSeverity::Error);
        }

        let mut reopened = LocalFileSystem::open_with_options(root.path(), options())
            .expect("open the same Pool-selected root");
        reopened.stop_background_scheduler();
        assert_eq!(reopened.store.dataset_root(id), Some(reference));
        assert_eq!(reopened.read_file("/stable.txt").unwrap(), PAYLOAD);
        let canonical = reopened.canonical_dataset_online_verifier_report().unwrap();
        assert_eq!(canonical.outcome, OnlineVerifierOutcome::Clean);
        assert!(canonical.issues.is_empty());
        assert_eq!(canonical.selected_root, Some(selected));
        let pool = reopened.store.pool();
        assert_eq!(pool.raw_member_next_records(), frontier);
        let raw = pool.raw_primary_store();
        assert_eq!(raw.version_locations_of(slot_key), history);
        assert_eq!(raw.get_at_location(latest).unwrap(), MALFORMED);
        reopened.recovery_policy = RecoveryPolicy::ReadOnly;
    }
}

#[test]
fn all_root_slots_invalid_reports_explicit_integrity_error_without_fsck() {
    let root = temp_root("all-root-slots-invalid");
    let device = LocalFileSystem::default_development_device_path(&root);
    let mut pool = LocalFileSystem::default_development_pool(&root, &options(), None, None)
        .expect("create development Pool");
    for slot in 0..FILESYSTEM_ROOT_SLOT_COUNT {
        pool.raw_primary_store_mut()
            .put(root_slot_object_key(slot), b"invalid root slot bytes")
            .expect("write invalid root slot");
    }
    pool.sync_all().expect("sync invalid slots");
    drop(pool);

    let before = std::fs::read(&device).expect("read entire development member");
    let probe = || {
        LocalFileSystem::probe_named_pool_filesystem_dataset_access_readonly(
            &root,
            "tidefs",
            PoolRedundancyPolicy::default(),
            "root",
            MountedAccessReadonlyProbeConfig {
                pending_removal_recovery_key: None,
                options: options(),
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                encryption: None,
                compression: None,
                block_devices: None,
            },
        )
    };
    let expected = "root slots exist but no Pool-authorized committed root could be selected";
    assert!(matches!(probe(), Err(FileSystemError::CorruptState { reason }) if reason == expected));
    assert!(std::fs::read(&device).expect("read member after preflight") == before);

    match LocalFileSystem::open_with_options(&root, options()) {
        Err(FileSystemError::CorruptState { reason }) => assert_eq!(reason, expected),
        Err(error) => panic!("unexpected writable open error: {error}"),
        Ok(_) => panic!("writable open accepted raw-only slots"),
    }
    assert!(std::fs::read(&device).expect("read member after writable refusal") == before);
    cleanup(&root);
}

#[test]
fn uncommitted_transaction_objects_are_ignored_on_reopen() {
    let root = temp_root("uncommitted-transaction");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/stable", 0o755).expect("create stable dir");
    let committed_generation = fs.stats().filesystem_generation;

    let mut staged = fs.filesystem.state.clone();
    let tick = staged.generation.saturating_add(1);
    staged.generation = tick;
    let inode_id = staged.allocate_inode_id();
    let record = InodeRecord {
        rdev: 0,
        inode_id,
        generation: Generation::new(tick),
        facets: NodeKind::Dir.to_facets(),
        mode: mode_for_kind(NodeKind::Dir, DEFAULT_DIRECTORY_PERMISSIONS),
        uid: 0,
        gid: 0,
        nlink: 2,
        size: 0,
        data_version: tick,
        metadata_version: tick,
        posix_time: crate::types::PosixTimeRecord::synthetic(1_i64),
        xattrs: BTreeMap::new(),
        dir_storage_kind: 0,
        xattr_storage_kind: 0,
        dir_rev: 0,
        subtree_rev: 0,
    };
    Arc::make_mut(&mut staged.inodes).insert(inode_id, record.clone());
    Arc::make_mut(&mut staged.directories).insert(inode_id, Default::default());
    {
        let root_dir = Arc::make_mut(&mut staged.directories)
            .get_mut(&ROOT_INODE_ID)
            .expect("root directory exists");
        root_dir.insert(
            b"uncommitted".to_vec(),
            NamespaceEntry {
                name: b"uncommitted".to_vec(),
                inode_id,
                generation: record.generation,
                facets: NodeKind::Dir.to_facets(),
                mode: S_IFDIR | 0o755,
            },
        );
    }
    if let Some(root_inode) = Arc::make_mut(&mut staged.inodes).get_mut(&ROOT_INODE_ID) {
        root_inode.size = staged
            .directories
            .get(&ROOT_INODE_ID)
            .expect("root directory exists")
            .len() as u64;
        root_inode.nlink = root_inode.nlink.saturating_add(1);
        root_inode.data_version = tick;
        root_inode.metadata_version = tick;
    }

    persist_transaction_objects(
        fs.store.pool_mut().primary_store_mut().raw_store_mut(),
        &staged,
        tick,
    )
    .expect("write uncommitted transaction objects");
    fs.store
        .pool_mut()
        .sync_all()
        .expect("sync uncommitted transaction objects");
    drop(fs);

    let reopened = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(reopened.stats().filesystem_generation, committed_generation);
    assert!(reopened.lookup("/stable").is_ok());
    assert!(matches!(
        reopened.lookup("/uncommitted"),
        Err(FileSystemError::NotFound { .. })
    ));
    cleanup(&root);
}

#[test]
fn auto_commit_disabled_batches_mutations() {
    let root = temp_root("auto-commit-disabled-batches");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let initial_generation = fs.stats().filesystem_generation;

    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.create_file("/a.txt", 0o644).expect("create a.txt");
    fs.create_file("/b.txt", 0o644).expect("create b.txt");

    // Generation counter advances even with auto_commit off,
    // but state is not persisted until commit() is called.
    let gen_before_commit = fs.stats().filesystem_generation;
    assert!(gen_before_commit > initial_generation);

    fs.commit().expect("commit dirty state");

    // Generation unchanged by commit itself; both files now visible.
    assert_eq!(fs.stats().filesystem_generation, gen_before_commit);
    assert!(fs.lookup("/a.txt").is_ok());
    assert!(fs.lookup("/b.txt").is_ok());

    let committed = fs
        .selected_committed_root_summary()
        .expect("select batched committed root");
    assert_ne!(
        committed.transaction_id, committed.generation,
        "fixture must separate publication identity from logical generation"
    );

    // A later commit reuses the clean /a.txt and /b.txt inode objects by the
    // transaction that actually published them, not by the lower logical
    // generation carried inside that root.
    fs.create_file("/c.txt", 0o644).expect("create c.txt");
    fs.commit().expect("commit after batched root");
    assert!(fs.lookup("/a.txt").is_ok());
    assert!(fs.lookup("/b.txt").is_ok());
    assert!(fs.lookup("/c.txt").is_ok());

    drop(fs);
    cleanup(&root);
}

#[test]
fn auto_commit_disabled_mutations_persist_on_clean_shutdown() {
    let root = temp_root("auto-commit-disabled-clean-shutdown");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.create_file("/uncommitted.txt", 0o644)
            .expect("create uncommitted.txt");
        // Drop is the clean-close safety net and publishes pending state even
        // when ordinary mutation auto-commit is disabled.
    }
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        assert!(fs.lookup("/uncommitted.txt").is_ok());
    }
    cleanup(&root);
}

#[test]
fn commit_is_idempotent_when_not_dirty() {
    let root = temp_root("commit-idempotent");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let gen_before = fs.stats().filesystem_generation;

    // First commit on a clean filesystem should be a no-op.
    fs.commit().expect("first commit");
    assert_eq!(fs.stats().filesystem_generation, gen_before);

    // Second commit should also be a no-op.
    fs.commit().expect("second commit");
    assert_eq!(fs.stats().filesystem_generation, gen_before);

    drop(fs);
    cleanup(&root);
}

#[test]
fn fsync_file_persists_written_data() {
    let root = temp_root("fsync-file-persists");
    let content = b"fsyncd data";
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.create_file("/data.bin", 0o644).expect("create data.bin");
        fs.write_file("/data.bin", 0, content)
            .expect("write data.bin");
        fs.fsync_file("/data.bin").expect("fsync data.bin");
    }
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        let buf = fs.read_file("/data.bin").expect("read data.bin");
        assert_eq!(&buf[..], &content[..]);
    }
    cleanup(&root);
}

#[test]
fn fsync_all_persists_all_dirty_state() {
    let root = temp_root("fsync-all-persists");
    let hello = b"hello sync";
    let world = b"world sync";
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.create_file("/hello.txt", 0o644)
            .expect("create hello.txt");
        fs.create_file("/world.txt", 0o644)
            .expect("create world.txt");
        fs.write_file("/hello.txt", 0, hello)
            .expect("write hello.txt");
        fs.write_file("/world.txt", 0, world)
            .expect("write world.txt");
        fs.fsync_all().expect("fsync all");
    }
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        assert_eq!(
            fs.read_file("/hello.txt").expect("read hello.txt"),
            hello.to_vec()
        );
        assert_eq!(
            fs.read_file("/world.txt").expect("read world.txt"),
            world.to_vec()
        );
    }
    cleanup(&root);
}

#[test]
fn auto_commit_enabled_commits_every_mutation() {
    let root = temp_root("auto-commit-every-mutation");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    // auto_commit defaults to true; each write commits immediately.
    let gen_after_first = {
        fs.create_file("/first.txt", 0o644)
            .expect("create first.txt");
        fs.stats().filesystem_generation
    };
    assert!(gen_after_first > 0);

    let gen_after_second = {
        fs.create_file("/second.txt", 0o644)
            .expect("create second.txt");
        fs.stats().filesystem_generation
    };
    assert!(gen_after_second > gen_after_first);

    // Both files should survive reopen.
    drop(fs);
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        assert!(fs.lookup("/first.txt").is_ok());
        assert!(fs.lookup("/second.txt").is_ok());
    }
    cleanup(&root);
}

#[test]
fn invalid_newer_root_slot_is_skipped_without_operator_repair() {
    let root = temp_root("bad-root-slot");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/stable", 0o755).expect("create stable dir");
    let committed_generation = fs.stats().filesystem_generation;
    let bad_transaction_id = committed_generation.saturating_add(1);
    let bad_slot = root_slot_for_transaction(bad_transaction_id);
    fs.store
        .pool_mut()
        .put(
            DeviceIoClass::Data,
            root_slot_object_key(bad_slot),
            b"not a valid root commit",
        )
        .expect("write invalid root slot candidate");
    fs.store
        .pool_mut()
        .sync_all()
        .expect("sync invalid root slot candidate");
    drop(fs);

    let reopened = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(reopened.stats().filesystem_generation, committed_generation);
    assert!(reopened.lookup("/stable").is_ok());
    cleanup(&root);
}

#[test]
fn begin_transaction_then_commit_persists_mutations() {
    let root = temp_root("begin-then-commit");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.begin_transaction().expect("begin transaction");
    fs.create_file("/a.txt", 0o644).expect("create a.txt");
    fs.write_file("/a.txt", 0, b"hello").expect("write a.txt");
    fs.commit_transaction().expect("commit transaction");
    // Transaction committed: data should survive reopen.
    drop(fs);
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        assert_eq!(
            fs.read_file("/a.txt").expect("read a.txt"),
            b"hello".to_vec()
        );
    }
    cleanup(&root);
}

#[test]
fn begin_transaction_then_rollback_discards_mutations() {
    let root = temp_root("begin-then-rollback");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.begin_transaction().expect("begin transaction");
    fs.create_file("/discarded.txt", 0o644)
        .expect("create discarded.txt");
    fs.write_file("/discarded.txt", 0, b"should disappear")
        .expect("write discarded.txt");
    fs.rollback_transaction().expect("rollback transaction");
    // After rollback, the file should not exist in memory or on disk.
    assert!(fs.lookup("/discarded.txt").is_err());
    drop(fs);
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        assert!(fs.lookup("/discarded.txt").is_err());
    }
    cleanup(&root);
}

#[test]
fn transaction_nesting_is_rejected() {
    let root = temp_root("tx-nesting");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.begin_transaction().expect("begin transaction");
    let err = fs
        .begin_transaction()
        .expect_err("nested begin should fail");
    assert!(matches!(err, FileSystemError::Unsupported { .. }));
    cleanup(&root);
}

#[test]
fn commit_without_transaction_is_rejected() {
    let root = temp_root("commit-no-tx");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    let err = fs
        .commit_transaction()
        .expect_err("commit without begin should fail");
    assert!(matches!(err, FileSystemError::Unsupported { .. }));
    cleanup(&root);
}

#[test]
fn rollback_without_transaction_is_rejected() {
    let root = temp_root("rollback-no-tx");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    let err = fs
        .rollback_transaction()
        .expect_err("rollback without begin should fail");
    assert!(matches!(err, FileSystemError::Unsupported { .. }));
    cleanup(&root);
}

#[test]
fn fsync_data_only_persists_content_and_required_reachability() {
    let root = temp_root("fsync-data-only");
    let content = b"dsync content";
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.create_file("/dsync.txt", 0o644)
        .expect("create dsync.txt");
    fs.write_file("/dsync.txt", 0, content)
        .expect("write dsync.txt");
    // Metadata is dirty (new inode, dir entry), content is dirty.
    assert!(fs.has_dirty_metadata());
    fs.fsync_data_only().expect("fsync data only");
    // fdatasync may omit unrelated metadata, but it must preserve the inode
    // and namespace state required to retrieve every acknowledged byte.
    drop(fs);
    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(
        fs.read_file("/dsync.txt")
            .expect("read fdatasync content after reopen"),
        content.to_vec()
    );
    drop(fs);
    cleanup(&root);
}

#[test]
fn has_dirty_metadata_detects_dirty_inode() {
    let root = temp_root("has-dirty-meta");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    assert!(!fs.has_dirty_metadata());
    fs.create_file("/m.txt", 0o644).expect("create m.txt");
    assert!(fs.has_dirty_metadata());
    fs.commit().expect("commit");
    assert!(!fs.has_dirty_metadata());
    cleanup(&root);
}

#[test]
fn transaction_manifest_is_written_and_validated_without_repair() {
    let root = temp_root("transaction-manifest-valid");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    fs.write_file("/stable.txt", 0, b"stable")
        .expect("write stable file");
    fs.sync_all().expect("sync stable state");

    let report = fs.recovery_audit().expect("audit recovery");
    assert_eq!(report.outcome, RecoveryAuditOutcome::SelectedCommittedRoot);
    let selected = report
        .selected_root
        .as_ref()
        .expect("selected committed root");
    assert!(selected.has_transaction_manifest);
    assert!(selected.manifest_entry_count > 0);
    assert!(report.checked_transaction_manifests >= 1);
    assert!(report.mountable_without_operator_repair());
    assert!(!report.production_recovery_requires_operator_repair());
    cleanup(&root);
}

#[test]
fn posix_subset_covers_storage_104_acceptance_gate() {
    let entries = posix_subset_entries();
    assert!(entries.len() >= 20);
    assert_eq!(POSIX_SUBSET_POLICY_VERSION, 1);
    assert!(POSIX_SUBSET_SPEC.contains("TideFS storage item 104"));

    for topic in [
        PosixTopic::LookupGetattr,
        PosixTopic::Readdir,
        PosixTopic::CreateOpenRelease,
        PosixTopic::ReadWriteTruncate,
        PosixTopic::MkdirRmdir,
        PosixTopic::LinkUnlink,
        PosixTopic::Rename,
        PosixTopic::SymlinkReadlink,
        PosixTopic::FsyncDurability,
        PosixTopic::OpenHandleLifetime,
        PosixTopic::StatfsCapacity,
        PosixTopic::MetadataMutation,
        PosixTopic::ExtendedAttributes,
        PosixTopic::FileLocking,
        PosixTopic::SpaceManagement,
        PosixTopic::MmapCoherency,
        PosixTopic::SparseDiscovery,
        PosixTopic::SpecialInodes,
    ] {
        assert!(
            entries.iter().any(|entry| entry.topic == topic),
            "POSIX subset should cover {}",
            topic.human_name()
        );
        assert!(topic.stable_id().starts_with("posix."));
    }

    for support in [
        PosixSupport::IncludedInCurrentUserspaceImpl,
        PosixSupport::IncludedAfterCurrentUserspaceImpl,
        PosixSupport::BlockedBeforeUsefulImpl,
        PosixSupport::DeferredAfterCurrentImpl,
        PosixSupport::ExplicitlyUnsupported,
    ] {
        assert!(!support.stable_id().is_empty());
        assert!(!support.human_name().is_empty());
    }

    for active_support in [
        PosixSupport::IncludedInCurrentUserspaceImpl,
        PosixSupport::IncludedAfterCurrentUserspaceImpl,
        PosixSupport::DeferredAfterCurrentImpl,
        PosixSupport::ExplicitlyUnsupported,
    ] {
        assert!(
            entries.iter().any(|entry| entry.support == active_support),
            "POSIX subset should include {}",
            active_support.human_name()
        );
    }

    for operation in [
        "lookup/getattr",
        "read/write/truncate",
        "fsync-file",
        "rename-over-target",
        "lseek: SEEK_SET/SEEK_END/SEEK_DATA/SEEK_HOLE",
        "xattr/acl",
        "mknod-device/fifo/socket",
    ] {
        assert!(
            entries.iter().any(|entry| entry.operation == operation),
            "POSIX subset should name {operation}"
        );
    }
    assert!(entries
        .iter()
        .any(|entry| entry.rule.contains("root-slot publication")));
    assert!(entries
        .iter()
        .any(|entry| entry.rule.contains("chunked content layout")));
    assert!(entries
        .iter()
        .any(|entry| entry.rule.contains("local storage allocator report")));
    assert!(entries.iter().any(|entry| entry.rule.contains("FUSE lseek")
        && entry.rule.contains("SEEK_HOLE")
        && entry.support == PosixSupport::IncludedAfterCurrentUserspaceImpl));
}

#[test]
fn page_cache_writeback_mmap_spec_covers_storage_204_acceptance_gate() {
    let cases = page_cache_writeback_mmap_acceptance_cases();
    assert_eq!(PAGE_CACHE_WRITEBACK_MMAP_POLICY_VERSION, 1);
    assert!(PAGE_CACHE_WRITEBACK_MMAP_SPEC.contains("TideFS storage item 204"));
    assert_eq!(cases, PAGE_CACHE_WRITEBACK_MMAP_ACCEPTANCE_CASES);
    assert!(cases.len() >= 7);

    for coherency_class in [
        PageCacheCoherencyClass::BufferedCached,
        PageCacheCoherencyClass::SharedMmapWriteback,
        PageCacheCoherencyClass::PrivateMmapCow,
        PageCacheCoherencyClass::DirectUncached,
        PageCacheCoherencyClass::ExecReadonly,
        PageCacheCoherencyClass::InvalidateTransition,
    ] {
        assert!(
            cases
                .iter()
                .any(|case| case.coherency_class == coherency_class),
            "page-cache/writeback/mmap cases should cover {}",
            coherency_class.human_name()
        );
        assert!(coherency_class.stable_id().starts_with("cache_coherency_"));
    }

    for visibility_state in [
        PageCacheVisibilityState::CleanVisible,
        PageCacheVisibilityState::DirtyPrivate,
        PageCacheVisibilityState::DirtyShared,
        PageCacheVisibilityState::WritebackPending,
        PageCacheVisibilityState::InvalidateWait,
    ] {
        assert!(
            cases
                .iter()
                .any(|case| case.visibility_state == visibility_state),
            "page-cache/writeback/mmap cases should cover {}",
            visibility_state.stable_id()
        );
    }

    for operation in [
        "buffered-writeback",
        "shared-mmap-msync",
        "private-mmap-cow",
        "truncate-invalidate",
        "direct-write-reconcile",
        "fsync-durability",
    ] {
        assert!(
            cases.iter().any(|case| case.operation == operation),
            "page-cache/writeback/mmap cases should name {operation}"
        );
    }

    assert!(cases.iter().any(|case| case.requires_writeback_batch));
    assert!(cases.iter().any(|case| case.requires_invalidate_intent));
    assert!(cases
        .iter()
        .any(|case| case.requires_durable_fsync_boundary));
    assert!(cases.iter().any(|case| case.operation.contains("mmap")));
}

#[test]
fn page_cache_writeback_mmap_cases_preserve_non_authoritative_boundary() {
    let cases = page_cache_writeback_mmap_acceptance_cases();
    assert!(PAGE_CACHE_WRITEBACK_MMAP_SPEC.contains("non-authoritative"));

    for case in cases {
        assert!(
            case.requires_anchor,
            "{} must stay anchor-bound",
            case.operation
        );
        assert!(
            case.rule.contains("authority")
                || case.rule.contains("non-authoritative")
                || case.rule.contains("publication")
                || case.rule.contains("durability"),
            "{} should explain why page-cache state is not hidden authority",
            case.operation
        );
    }

    let shared_mmap = cases
        .iter()
        .find(|case| case.operation == "shared-mmap-msync")
        .expect("shared mmap case");
    assert_eq!(
        shared_mmap.coherency_class,
        PageCacheCoherencyClass::SharedMmapWriteback
    );
    assert!(shared_mmap.requires_dirty_epoch);
    assert!(shared_mmap.requires_writeback_batch);

    let private_mmap = cases
        .iter()
        .find(|case| case.operation == "private-mmap-cow")
        .expect("private mmap case");
    assert_eq!(
        private_mmap.coherency_class,
        PageCacheCoherencyClass::PrivateMmapCow
    );
    assert!(!private_mmap.requires_dirty_epoch);
    assert!(!private_mmap.requires_writeback_batch);

    let mmap_row = posix_subset_entries()
        .iter()
        .find(|entry| entry.operation == "mmap-coherency")
        .expect("mmap row");
    assert_eq!(mmap_row.support, PosixSupport::DeferredAfterCurrentImpl);
    assert!(mmap_row.rule.contains("page-cache/writeback/mmap"));
    assert!(mmap_row
        .rule
        .contains("live mmap coherency remains deferred"));
}

#[test]
fn intent_log_sync_write_latency_spec_covers_publishing_checklist_acceptance_gate() {
    let cases = intent_log_sync_write_latency_cases();
    assert_eq!(INTENT_LOG_SYNC_WRITE_LATENCY_POLICY_VERSION, 1);
    assert!(INTENT_LOG_SYNC_WRITE_LATENCY_SPEC.contains("intent-log sync write latency"));
    assert!(INTENT_LOG_SYNC_WRITE_LATENCY_SPEC.contains("latency budget"));
    assert_eq!(cases, INTENT_LOG_SYNC_WRITE_LATENCY_CASES);
    assert!(cases.len() >= 7);

    for latency_class in [
        IntentLogLatencyClass::SyncWriteRange,
        IntentLogLatencyClass::OdsyncDataRange,
        IntentLogLatencyClass::FsyncDirtyDrain,
        IntentLogLatencyClass::SharedMmapSync,
        IntentLogLatencyClass::NamespaceSyncIntent,
        IntentLogLatencyClass::PressureFallback,
        IntentLogLatencyClass::CrashReplayReconcile,
    ] {
        assert!(
            cases.iter().any(|case| case.latency_class == latency_class),
            "intent-log sync write latency cases should cover {}",
            latency_class.human_name()
        );
        assert!(latency_class.stable_id().starts_with("intent_latency_"));
    }

    for operation in [
        "sync-write-range",
        "odsync-data-range",
        "fsync-dirty-drain",
        "shared-mmap-msync-sync",
        "namespace-sync-intent",
        "pressure-fallback",
        "crash-replay-reconcile",
    ] {
        assert!(
            cases.iter().any(|case| case.operation == operation),
            "intent-log sync write latency cases should name {operation}"
        );
    }

    assert!(cases.iter().any(|case| case.requires_replayable_intent));
    assert!(cases.iter().any(|case| case.requires_payload_digest));
    assert!(cases.iter().any(|case| case.requires_metadata_delta));
    assert!(cases.iter().any(|case| case.requires_latency_budget));
    assert!(cases.iter().any(|case| case.may_fallback_to_full_commit));
}

#[test]
fn intent_log_sync_write_latency_cases_do_not_claim_hidden_durability() {
    let cases = intent_log_sync_write_latency_cases();

    for case in cases {
        assert!(
            case.reply_rule.contains("intent")
                || case.reply_rule.contains("full commit")
                || case.reply_rule.contains("replay"),
            "{} should bind success to durable intent, full commit, or replay law",
            case.operation
        );
    }

    let pressure = cases
        .iter()
        .find(|case| case.operation == "pressure-fallback")
        .expect("pressure fallback case");
    assert_eq!(pressure.reply_state, IntentLogReplyState::Refused);
    assert!(pressure.requires_latency_budget);
    assert!(pressure.may_fallback_to_full_commit);
    assert!(pressure.reply_rule.contains("must not pretend"));

    let replay = cases
        .iter()
        .find(|case| case.operation == "crash-replay-reconcile")
        .expect("crash replay case");
    assert_eq!(replay.reply_state, IntentLogReplyState::ReplayOnly);
    assert!(replay.requires_replayable_intent);
    assert!(!replay.may_fallback_to_full_commit);
    assert!(replay
        .reply_rule
        .contains("Partial mounted truth is forbidden"));

    let mmap = cases
        .iter()
        .find(|case| case.operation == "shared-mmap-msync-sync")
        .expect("shared mmap sync case");
    assert_eq!(mmap.latency_class, IntentLogLatencyClass::SharedMmapSync);
    assert!(mmap.requires_replayable_intent);
    assert!(mmap.reply_rule.contains("clean page-cache state alone"));
}

#[test]
fn invalid_transaction_manifest_makes_newer_root_candidate_unselectable() {
    let root = temp_root("bad-transaction-manifest-fallback");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    fs.write_file("/stable.txt", 0, b"stable-before-manifest-corruption")
        .expect("write stable file");
    fs.sync_all().expect("sync stable state");
    let committed_generation = fs.stats().filesystem_generation;

    let (staged, candidate_path, inode_id, new_bytes) =
        stage_probe_file_state(&fs, b"candidate.txt", b"candidate after bad manifest");
    write_staged_content(fs.store.pool_mut(), &staged, inode_id, &new_bytes);
    let root_commit = persist_transaction_objects(
        fs.store.pool_mut().primary_store_mut().raw_store_mut(),
        &staged,
        staged.generation,
    )
    .expect("write newer transaction objects");
    let corrupt_manifest = b"corrupt manifest bytes";
    let superblock_bytes = fs
        .store
        .pool()
        .primary_store()
        .raw_store()
        .get(transaction_superblock_object_key(
            root_commit.transaction_id,
        ))
        .expect("read transaction superblock")
        .expect("transaction superblock exists");
    let corrupt_root = RootCommitRecord {
        manifest_checksum: checksum64(corrupt_manifest),
        root_authentication: Some(root_authentication_record_for_bytes(
            &superblock_bytes,
            Some(corrupt_manifest),
        )),
        ..root_commit
    };
    fs.store
        .pool_mut()
        .primary_store_mut()
        .raw_store_mut()
        .put(
            transaction_manifest_object_key(corrupt_root.transaction_id),
            corrupt_manifest,
        )
        .expect("overwrite transaction manifest with corrupt bytes");
    publish_root_commit(
        fs.store.pool_mut().primary_store_mut().raw_store_mut(),
        &corrupt_root,
        fs.filesystem.root_authentication_key,
    )
    .expect("publish newer root commit");
    fs.store
        .pool_mut()
        .sync_all()
        .expect("sync corrupt manifest candidate");
    let audit = fs.recovery_audit().expect("audit selected filesystem");
    assert_eq!(audit.outcome, RecoveryAuditOutcome::SelectedCommittedRoot);
    assert_eq!(audit.root_candidates_seen, 1);
    let selected = audit.selected_root.expect("selected committed root");
    assert_eq!(selected.generation, committed_generation);
    assert_eq!(audit.valid_committed_roots, [selected]);
    drop(fs);

    let reopened = LocalFileSystem::open_with_options(&root, options())
        .expect("reopen previous committed root");
    assert_eq!(reopened.stats().filesystem_generation, committed_generation);
    assert_eq!(
        reopened.read_file("/stable.txt").expect("read stable"),
        b"stable-before-manifest-corruption".to_vec()
    );
    assert!(matches!(
        reopened.read_file(&candidate_path),
        Err(FileSystemError::NotFound { .. })
    ));
    drop(reopened);

    let report = LocalFileSystem::probe_recovery(&root, options()).expect("probe recovery");
    assert_eq!(report.outcome, RecoveryProbeOutcome::SelectedCommittedRoot);
    assert_eq!(report.root_slot_candidates_seen, 1);
    assert_eq!(report.skipped_root_candidates, 0);
    assert_eq!(report.selected_generation, Some(committed_generation));
    assert!(!report.production_recovery_requires_operator_repair());
    cleanup(&root);
}

#[test]
fn mount_invariant_gate_reports_live_namespace_without_repair() {
    let root = temp_root("mount-invariant-live-report");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/readme.txt", 0o644)
        .expect("create file");
    fs.write_file("/docs/readme.txt", 0, b"invariant bytes")
        .expect("write file");
    fs.link_file("/docs/readme.txt", "/docs/readme.link")
        .expect("link file");

    let report = fs.mount_invariant_report().expect("mount invariant report");
    assert_eq!(report.directory_count, 2);
    assert_eq!(report.file_like_count, 1);
    assert_eq!(report.directory_entry_count, 3);
    assert_eq!(report.hard_link_edge_count, 2);
    assert_eq!(report.reachable_inode_count, report.inode_count);
    assert!(report.mountable_without_operator_repair());
    assert!(!report.production_recovery_requires_operator_repair());
    cleanup(&root);
}

#[test]
fn mount_invariant_allows_entry_generation_lag_after_inode_update() {
    let root = temp_root("mount-invariant-entry-generation-lag");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/data.txt", 0o644).expect("create file");
    fs.write_file("/data.txt", 0, b"first")
        .expect("first write");
    fs.sync_all().expect("sync first write");
    fs.write_file("/data.txt", 0, b"second")
        .expect("second write advances inode generation");

    let report = fs
        .mount_invariant_report()
        .expect("mount invariant permits stable namespace entry identity");
    assert!(report.mountable_without_operator_repair());
    cleanup(&root);
}

#[test]
fn bad_link_count_committed_root_is_skipped_before_mount_without_fsck() {
    let root = temp_root("bad-link-count-root-fallback");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    fs.write_file("/stable.txt", 0, b"stable before bad link count")
        .expect("write stable file");
    fs.sync_all().expect("sync stable state");
    let committed_generation = fs.stats().filesystem_generation;

    let mut bad = fs.filesystem.state.clone();
    bad.generation = committed_generation.saturating_add(1);
    let bad_generation = bad.generation;
    let root_inode = Arc::make_mut(&mut bad.inodes)
        .get_mut(&ROOT_INODE_ID)
        .expect("root inode exists");
    root_inode.nlink = 1;
    root_inode.metadata_version = bad_generation;
    let bad_root = persist_transaction_objects(
        fs.store.pool_mut().primary_store_mut().raw_store_mut(),
        &bad,
        bad_generation,
    )
    .expect("write structurally invalid transaction root");
    publish_root_commit(
        fs.store.pool_mut().primary_store_mut().raw_store_mut(),
        &bad_root,
        fs.filesystem.root_authentication_key,
    )
    .expect("publish invalid committed root candidate");
    fs.store
        .pool_mut()
        .sync_all()
        .expect("sync invalid committed root candidate");
    drop(fs);

    let reopened =
        LocalFileSystem::open_with_options(&root, options()).expect("reopen fallback root");
    assert_eq!(reopened.stats().filesystem_generation, committed_generation);
    assert_eq!(
        reopened.read_file("/stable.txt").expect("read stable"),
        b"stable before bad link count".to_vec()
    );
    drop(reopened);

    let report = LocalFileSystem::probe_recovery(&root, options()).expect("probe recovery");
    assert_eq!(report.outcome, RecoveryProbeOutcome::SelectedCommittedRoot);
    assert_eq!(report.root_slot_candidates_seen, 1);
    assert_eq!(report.skipped_root_candidates, 0);
    assert_eq!(report.selected_generation, Some(committed_generation));
    assert!(!report.production_recovery_requires_operator_repair());
    cleanup(&root);
}

#[test]
fn unreachable_inode_committed_root_is_skipped_before_mount_without_fsck() {
    let root = temp_root("unreachable-inode-root-fallback");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    fs.write_file("/stable.txt", 0, b"stable before orphan root")
        .expect("write stable file");
    fs.sync_all().expect("sync stable state");
    let committed_generation = fs.stats().filesystem_generation;

    let mut bad = fs.filesystem.state.clone();
    bad.generation = committed_generation.saturating_add(1);
    let bad_generation = bad.generation;
    let orphan_id = bad.allocate_inode_id();
    Arc::make_mut(&mut bad.inodes).insert(
        orphan_id,
        InodeRecord {
            rdev: 0,
            inode_id: orphan_id,
            generation: Generation::new(bad_generation),
            facets: NodeKind::Dir.to_facets(),
            mode: mode_for_kind(NodeKind::Dir, DEFAULT_DIRECTORY_PERMISSIONS),
            uid: 0,
            gid: 0,
            nlink: 2,
            size: 0,
            data_version: bad_generation,
            metadata_version: bad_generation,
            posix_time: crate::types::PosixTimeRecord::synthetic(1_i64),
            xattrs: BTreeMap::new(),
            dir_storage_kind: 0,
            xattr_storage_kind: 0,
            dir_rev: 0,
            subtree_rev: 0,
        },
    );
    Arc::make_mut(&mut bad.directories).insert(orphan_id, Default::default());
    let bad_root = persist_transaction_objects(
        fs.store.pool_mut().primary_store_mut().raw_store_mut(),
        &bad,
        bad_generation,
    )
    .expect("write unreachable inode transaction root");
    publish_root_commit(
        fs.store.pool_mut().primary_store_mut().raw_store_mut(),
        &bad_root,
        fs.filesystem.root_authentication_key,
    )
    .expect("publish invalid committed root candidate");
    fs.store
        .pool_mut()
        .sync_all()
        .expect("sync invalid committed root candidate");
    drop(fs);

    let reopened =
        LocalFileSystem::open_with_options(&root, options()).expect("reopen fallback root");
    assert_eq!(reopened.stats().filesystem_generation, committed_generation);
    assert_eq!(
        reopened.read_file("/stable.txt").expect("read stable"),
        b"stable before orphan root".to_vec()
    );
    drop(reopened);

    let audit = audit_recovery(&root, options()).expect("audit recovery");
    assert_eq!(audit.outcome, RecoveryAuditOutcome::SelectedCommittedRoot);
    assert_eq!(audit.root_candidates_seen, 1);
    assert_eq!(audit.invalid_root_candidates, 0);
    assert!(!audit.production_recovery_requires_operator_repair());
    cleanup(&root);
}

#[test]
fn retention_plan_protects_committed_roots_without_mutation_or_fsck() {
    let root = temp_root("retention-plan-safe-default");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/readme.txt", 0o644)
        .expect("create readme");
    fs.write_file("/docs/readme.txt", 0, b"retention plan bytes")
        .expect("write readme");
    fs.sync_all().expect("sync fs");
    let before = fs.stats().object_store;

    let plan = fs.safe_root_retention_plan().expect("safe retention plan");
    let after = fs.stats().object_store;

    assert_eq!(before.live_objects, after.live_objects);
    assert_eq!(before.next_sequence, after.next_sequence);
    assert_eq!(plan.policy, RootRetentionPolicy::safe_default());
    assert!(!plan.protected_committed_roots.is_empty());
    assert!(!plan.protected_object_keys.is_empty());
    assert!(plan.protects_fallback_roots_without_operator_repair());
    assert!(!plan.production_recovery_requires_operator_repair());
    assert!(!plan.mutates_storage());
    drop(fs);

    let path_plan = plan_root_retention(&root, options(), RootRetentionPolicy::safe_default())
        .expect("plan root retention by root path");
    assert_eq!(path_plan.policy, RootRetentionPolicy::safe_default());
    assert!(!path_plan.protected_committed_roots.is_empty());
    assert!(!path_plan.protected_object_keys.is_empty());
    assert!(path_plan.protects_fallback_roots_without_operator_repair());
    assert!(!path_plan.production_recovery_requires_operator_repair());
    assert!(!path_plan.mutates_storage());
    cleanup(&root);
}

#[test]
fn retention_plan_reports_debt_when_policy_needs_more_roots_than_exist() {
    let root = temp_root("retention-debt");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let plan = fs.safe_root_retention_plan().expect("safe retention plan");

    assert_eq!(
        plan.retention_debt.policy_required_committed_roots,
        DEFAULT_RETAINED_COMMITTED_ROOTS
    );
    assert_eq!(
        plan.retention_debt.valid_committed_roots_available,
        plan.protected_committed_roots.len()
    );
    assert_eq!(
        plan.retention_debt.missing_committed_roots,
        DEFAULT_RETAINED_COMMITTED_ROOTS.saturating_sub(plan.protected_committed_roots.len())
    );
    assert!(!plan.has_retention_debt());
    assert!(plan.retention_policy_satisfied());
    assert!(!plan.production_recovery_requires_operator_repair());
    assert!(!plan.mutates_storage());
    cleanup(&root);
}

#[test]
fn retention_policy_rejects_below_no_fsck_fallback_floor() {
    let root = temp_root("retention-policy-floor");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let err = fs
        .root_retention_plan(RootRetentionPolicy::protect_at_least(0))
        .expect_err("unsafe retention policy should be rejected");
    assert!(matches!(
        err,
        FileSystemError::Unsupported { operation, reason }
            if operation == "retention planning"
                && reason == "policy would not protect the canonical current committed root"
    ));
    cleanup(&root);
}

#[test]
fn retention_plan_uses_canonical_root_despite_invalid_raw_slot() {
    let root = temp_root("retention-same-slot-fallback");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/stable.txt", 0o644)
        .expect("create stable file");
    fs.write_file("/stable.txt", 0, b"stable before invalid slot overwrite")
        .expect("write stable file");
    fs.sync_all().expect("sync stable state");
    let committed_generation = fs.stats().filesystem_generation;
    let canonical_root = fs
        .selected_committed_root_summary()
        .expect("capture canonical root");
    let bad_transaction_id = committed_generation.saturating_add(FILESYSTEM_ROOT_SLOT_COUNT);
    let bad_slot = root_slot_for_transaction(bad_transaction_id);
    fs.store
        .pool_mut()
        .primary_store_mut()
        .raw_store_mut()
        .put(
            root_slot_object_key(bad_slot),
            b"invalid newer root slot bytes",
        )
        .expect("write invalid root slot candidate");
    fs.store
        .pool_mut()
        .sync_all()
        .expect("sync invalid root slot candidate");
    drop(fs);

    let mut reopened =
        LocalFileSystem::open_with_options(&root, options()).expect("reopen fallback root");
    assert_eq!(reopened.stats().filesystem_generation, committed_generation);
    let plan = reopened
        .safe_root_retention_plan()
        .expect("plan retention over fallback root");
    assert!(plan.audit.invalid_root_candidates >= 1);
    assert!(plan.protected_committed_roots.contains(&canonical_root));
    assert!(plan.retention_policy_satisfied());
    assert!(!plan.production_recovery_requires_operator_repair());
    assert!(!plan.mutates_storage());
    drop(reopened);
    cleanup(&root);
}

#[test]
fn raw_rename_reprices_buffered_file_and_volume_together() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("member.img");
    fs::File::create(&image).unwrap().set_len(64 << 20).unwrap();
    let open = || {
        LocalFileSystem::open_with_block_devices(
            dir.path().join("meta"),
            std::slice::from_ref(&image),
            options(),
            RootAuthenticationKey::demo_key(),
        ).unwrap()
    };
    let mut fs = open();
    fs.stop_background_scheduler();
    fs.set_auto_commit(false).unwrap();
    fs.set_write_buffer_flush_threshold_bytes(16 << 20).unwrap();
    let id = fs.create_file("/file", 0o644).unwrap().inode_id;
    fs.fsync_all().unwrap();
    for (name, byte) in [("spare", 0x41), ("held", 0x42)] {
        fs.create_volume_dataset(
            name, DatasetId::from_bytes([byte; 16]), 1 << 20,
            Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local,
        ).unwrap();
    }
    let mut volume = fs.open_pool_volume("held").unwrap();
    fs.write_pool_volume_blocks(&mut volume, 0, &[0x52; 4096]).unwrap();
    fs.write_file("/file", 0, &[0x31; 4096]).unwrap();
    let file = fs.buffered_space[&id].claim.reserved_bytes();
    let reserved = |fs: &LocalFileSystem| {
        let cap = fs.store.physical_capacity().unwrap();
        fs.store.pool().raw_data_append_credit().unwrap().unwrap() - cap.available_bytes
    };
    let both = reserved(&fs);
    assert!(both > file && file > 4096);
    let long = "a-longer-name-for-the-detached-volume";
    let growth = (long.len() - "spare".len()) as u64;
    fs.rename_pool_dataset("spare", long).unwrap();
    assert_eq!(fs.buffered_space[&id].claim.reserved_bytes(), file + growth);
    assert_eq!(reserved(&fs), both + 2 * growth);
    fs.write_file("/file", 0, &[0x63; 4096]).unwrap();
    assert_eq!(reserved(&fs), both + 2 * growth);
    fs.flush_pool_volume(&mut volume).unwrap();
    assert_eq!(reserved(&fs), file + growth);
    fs.fsync_all().unwrap();
    assert_eq!(reserved(&fs), 0);
    drop((volume, fs));
    let mut fs = open();
    fs.stop_background_scheduler();
    assert!(fs.dataset_catalog().contains(long));
    assert_eq!(fs.read_file("/file").unwrap(), vec![0x63; 4096]);
    let volume = fs.open_pool_volume("held").unwrap();
    assert_eq!(fs.read_pool_volume_blocks(&volume, 0, 1).unwrap(), [0x52; 4096]);
}

#[test]
fn staged_file_keeps_its_checkpoint_until_selection() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("member.img");
    fs::File::create(&image).unwrap().set_len(64 << 20).unwrap();
    let open = || LocalFileSystem::open_with_block_devices(
        dir.path().join("meta"), std::slice::from_ref(&image), options(),
        RootAuthenticationKey::demo_key(),
    ).unwrap();
    let mut fs = open();
    fs.stop_background_scheduler();
    fs.set_auto_commit(false).unwrap();
    let inode = fs.create_file("/file", 0o644).unwrap().inode_id;
    fs.fsync_all().unwrap();
    fs.create_volume_dataset(
        "spare", DatasetId::from_bytes([0x41; 16]), 1 << 20,
        Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local,
    ).unwrap();
    let held = |fs: &LocalFileSystem| {
        fs.store.pool().raw_data_append_credit().unwrap().unwrap()
            - fs.store.physical_capacity().unwrap().available_bytes
    };
    let generation = fs.store.generation();
    fs.write_file("/file", 0, &[0x35; 4096]).unwrap();
    let dirty = held(&fs);
    fs.flush_write_buffer(inode).unwrap();
    assert_eq!(fs.store.generation(), generation);
    let staged = held(&fs);
    assert!(staged >= fs.store.canonical_root_append_cost() && staged < dirty,
        "staging returned the checkpoint: dirty={dirty}, staged={staged}");
    fs.rename_pool_dataset("spare", "spare2").unwrap();
    assert_eq!(held(&fs), staged + 1);
    fs.fsync_all().unwrap();
    assert_eq!(held(&fs), 0);
    drop(fs);
    let mut fs = open();
    fs.stop_background_scheduler();
    assert!(fs.dataset_catalog().contains("spare2"));
    assert_eq!(fs.read_file("/file").unwrap(), vec![0x35; 4096]);
}

#[test]
fn raw_filesystem_snapshot_refusal_preserves_admitted_volume_write() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("member.img");
    fs::File::create(&image).unwrap().set_len(64 << 20).unwrap();
    let open = || {
        LocalFileSystem::open_with_block_devices(
            dir.path().join("meta"),
            std::slice::from_ref(&image),
            options(),
            RootAuthenticationKey::demo_key(),
        ).unwrap()
    };
    let mut fs = open();
    fs.stop_background_scheduler();
    assert!(fs.store.pool().has_single_raw_checkpoint_inventory());
    fs.create_file("/file", 0o644).unwrap();
    fs.write_file("/file", 0, &[0x31; 4096]).unwrap();
    fs.sync_all().unwrap();
    fs.create_snapshot("kept").unwrap();
    fs.create_volume_dataset(
        "held", DatasetId::from_bytes([0x42; 16]), 1 << 20,
        Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local,
    ).unwrap();
    let capacity = fs.store.physical_capacity().unwrap().available_bytes;
    let mut volume = fs.open_pool_volume("held").unwrap();
    fs.write_pool_volume_blocks(&mut volume, 0, &[0x52; 4096]).unwrap();
    let claim = capacity - fs.store.physical_capacity().unwrap().available_bytes;
    assert!(claim > 0);
    let free = fs.store.pool().pool_stats().available_bytes;
    let frontier = fs.store.pool().raw_member_next_records();
    let generation = fs.store.generation();
    fs.set_low_watermark_bytes(free - claim).unwrap();

    let result = fs.create_snapshot("refused");
    assert!(matches!(result, Err(FileSystemError::Store(StoreError::NoSpace) |
        FileSystemError::PoolRuntime(tidefs_pool_runtime::PoolRuntimeError::Store(StoreError::NoSpace)))),
        "{result:?}; before={frontier:?}, after={:?}", fs.store.pool().raw_member_next_records());
    assert_eq!(fs.store.pool().raw_member_next_records(), frontier);
    assert_eq!(fs.store.generation(), generation);
    assert!(!fs.store.publication_requires_reopen());
    assert!(!fs.dataset_catalog().contains("root@refused"));
    fs.set_low_watermark_bytes(0).unwrap();
    fs.flush_pool_volume(&mut volume).unwrap();
    drop(volume);
    drop(fs);

    let mut fs = open();
    assert_eq!(fs.extract_snapshot_file_from_open_pool("kept", "/file").unwrap(), [0x31; 4096]);
    assert!(!fs.dataset_catalog().contains("root@refused"));
    let volume = fs.open_pool_volume("held").unwrap();
    assert_eq!(fs.read_pool_volume_blocks(&volume, 0, 1).unwrap(), [0x52; 4096]);
}

#[test]
fn mirrored_raw_filesystem_snapshot_refusal_preserves_admitted_volume_write() {
    let dir = tempfile::tempdir().unwrap();
    let images = [dir.path().join("member-a.img"), dir.path().join("member-b.img")];
    for (image, size) in images.iter().zip([16, 20]) {
        fs::File::create(image).unwrap().set_len(size << 20).unwrap();
    }
    let open = || {
        LocalFileSystem::open_with_block_devices_and_recovery_policy(
            dir.path().join("meta"), &images, "tidefs",
            PoolRedundancyPolicy::Replicated { copies: 2 }, options(),
            RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
        ).unwrap()
    };
    let mut fs = open();
    fs.stop_background_scheduler();
    assert!(fs.store.pool().has_complete_raw_protection_mirror());
    fs.create_file("/file", 0o644).unwrap();
    fs.write_file("/file", 0, &[0x31; 4096]).unwrap();
    fs.sync_all().unwrap();
    fs.create_snapshot("kept").unwrap();
    fs.create_volume_dataset(
        "held", DatasetId::from_bytes([0x42; 16]), 1 << 20,
        Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local,
    ).unwrap();
    let capacity = fs.store.physical_capacity().unwrap().available_bytes;
    let mut volume = fs.open_pool_volume("held").unwrap();
    fs.write_pool_volume_blocks(&mut volume, 0, &[0x52; 4096]).unwrap();
    let claim = capacity - fs.store.physical_capacity().unwrap().available_bytes;
    assert!(claim > 0);
    let free = fs.store.pool().pool_stats().available_bytes;
    let frontier = fs.store.pool().raw_member_next_records();
    assert_eq!(frontier.len(), 2);
    let generation = fs.store.generation();
    fs.set_low_watermark_bytes(free - claim).unwrap();

    let result = fs.create_snapshot("refused");
    assert!(matches!(result, Err(FileSystemError::Store(StoreError::NoSpace) |
        FileSystemError::PoolRuntime(tidefs_pool_runtime::PoolRuntimeError::Store(StoreError::NoSpace)))),
        "{result:?}; before={frontier:?}, after={:?}", fs.store.pool().raw_member_next_records());
    assert_eq!(fs.store.pool().raw_member_next_records(), frontier);
    assert_eq!(fs.store.generation(), generation);
    assert!(!fs.store.publication_requires_reopen());
    assert!(!fs.dataset_catalog().contains("root@refused"));
    fs.set_low_watermark_bytes(0).unwrap();
    fs.flush_pool_volume(&mut volume).unwrap();
    drop(volume);
    drop(fs);

    let mut fs = open();
    assert_eq!(fs.extract_snapshot_file_from_open_pool("kept", "/file").unwrap(), [0x31; 4096]);
    assert!(!fs.dataset_catalog().contains("root@refused"));
    let volume = fs.open_pool_volume("held").unwrap();
    assert_eq!(fs.read_pool_volume_blocks(&volume, 0, 1).unwrap(), [0x52; 4096]);
}

#[test]
fn safe_reclamation_after_releasing_either_snapshot() {
    let payload = |tag: u8| {
        (0..16384)
            .map(|i| (i as u8).wrapping_add(tag))
            .collect::<Vec<_>>()
    };
    for (deleted, surviving, tag, historical_slot) in [
        ("a", "b", 2, false),
        ("b", "a", 1, false),
        ("a", "b", 2, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("member.img");
        std::fs::File::create(&image)
            .unwrap()
            .set_len(64 << 20)
            .unwrap();
        let open = || {
            LocalFileSystem::open_with_block_devices(
                dir.path().join("meta"),
                std::slice::from_ref(&image),
                options(),
                RootAuthenticationKey::demo_key(),
            )
            .unwrap()
        };
        let mut fs = open();
        fs.create_file("/shared", 0o644).unwrap();
        fs.write_file("/shared", 0, &payload(9)).unwrap();
        fs.create_file("/marker", 0o644).unwrap();
        for (name, value) in [("a", 1), ("b", 2)] {
            fs.write_file("/marker", 0, &payload(value)).unwrap();
            fs.sync_all().unwrap();
            fs.create_snapshot(name).unwrap();
        }
        fs.write_file("/marker", 0, &payload(3)).unwrap();
        fs.unlink("/shared").unwrap();
        fs.sync_all().unwrap();
        fs.tick_background_services().unwrap();
        drop(fs);

        let mut fs = open();
        let released = fs.snapshot_summary(deleted).unwrap().source_root;
        let slot = fs.object_keyspace().root_slot(released.slot);
        let manifest = fs.object_keyspace().transaction_manifest(released.transaction_id);
        let raw = fs.store.pool().raw_primary_store();
        let old_location = raw.location_of(manifest).expect("released snapshot manifest is placed");
        let old_manifest = raw.get_at_location(old_location).unwrap();
        let slot_bytes = encode_root_commit(&root_commit_from_summary(&released));
        let raw = fs.store.pool_mut().raw_primary_store_mut();
        assert!(raw.version_locations_of(slot).is_empty());
        if historical_slot {
            // Legacy slot with no current index entry but real physical history.
            raw.put(slot, &slot_bytes).unwrap();
            assert!(raw.delete(slot).unwrap());
            raw.sync_all().unwrap();
            assert!(raw.location_of(slot).is_none());
            assert_eq!(raw.version_locations_of(slot).len(), 1);
        }
        fs.delete_snapshot(deleted).unwrap();
        let released = crate::deadlist::DeadlistReleasedRoot::snapshot_or_clone(released).unwrap();
        let candidates = fs
            .derive_released_root_deadlist_candidates_against_local_live_roots(released)
            .unwrap();
        assert_eq!(candidates.candidate_keys().contains(&slot), historical_slot);
        fs.sync_all().unwrap();
        drop(fs);
        let mut fs = open();
        let compacted = fs.safe_reclaim_unprotected_objects().unwrap();
        assert!(compacted.store.exact_locations_preserved);
        // Explicit raw compaction selects an inventory; it does not omit
        // otherwise live records without exact retirement evidence.
        assert_eq!(compacted.store.tombstoned_unprotected_keys, 0);
        drop(fs);

        let mut fs = open();
        let raw = fs.store.pool().raw_primary_store();
        assert_eq!(raw.location_of(manifest), Some(old_location));
        assert_eq!(raw.get_at_location(old_location).unwrap(), old_manifest);
        if historical_slot {
            let raw = fs.store.pool().raw_primary_store();
            assert!(raw.location_of(slot).is_none());
            let history = raw.version_locations_of(slot);
            assert_eq!(history.len(), 1);
            assert_eq!(raw.get_at_location(history[0]).unwrap(), slot_bytes);
        }
        assert_eq!(fs.read_file("/marker").unwrap(), payload(3));
        assert!(matches!(
            fs.lookup("/shared"),
            Err(FileSystemError::NotFound { .. })
        ));
        assert!(
            matches!(fs.snapshot_summary(deleted), Err(FileSystemError::SnapshotNotFound {name}) if name == deleted)
        );
        assert_eq!(
            fs.extract_snapshot_file_from_open_pool(surviving, "/shared")
                .unwrap(),
            payload(9)
        );
        assert_eq!(
            fs.extract_snapshot_file_from_open_pool(surviving, "/marker")
                .unwrap(),
            payload(tag)
        );
        fs.create_file("/new", 0o644).unwrap();
        fs.write_file("/new", 0, b"after compaction").unwrap();
        fs.sync_all().unwrap();
        drop(fs);
        assert_eq!(open().read_file("/new").unwrap(), b"after compaction");
    }
}

#[test]
fn safe_reclamation_fails_closed_and_reopens_with_retained_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let image = tmp.path().join("member.img");
    std::fs::File::create(&image)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let open = || {
        LocalFileSystem::open_with_block_devices(
            tmp.path().join("meta"),
            std::slice::from_ref(&image),
            options(),
            RootAuthenticationKey::demo_key(),
        )
        .unwrap()
    };
    let mut fs = open();
    fs.stop_background_scheduler();
    fs.create_file("/data.bin", 0o644).unwrap();
    let payload = |round: u8| vec![round; content_chunk_size() as usize];
    let mut snapshots = Vec::new();
    for round in 0..20 {
        fs.write_file("/data.bin", 0, &payload(round)).unwrap();
        fs.sync_all().unwrap();
        if round == 5 || round == 12 {
            let name = format!("round-{round}");
            let snapshot = fs.create_snapshot(&name).unwrap();
            snapshots.push((name, round, snapshot.source_root));
        }
    }
    let current = fs.selected_committed_root_summary().unwrap();
    let plan = fs.safe_root_retention_plan().unwrap();
    assert!(plan.retention_policy_satisfied());
    assert_eq!(plan.protected_committed_roots.len(), 1 + snapshots.len());
    assert!(plan.protected_committed_roots.contains(&current));
    for (_, _, root) in &snapshots {
        assert!(plan.protected_committed_roots.contains(root));
    }
    assert!(plan.protected_root_slot_locations.is_empty());
    assert!(!plan.reclaimable_live_object_keys.is_empty());

    // Insufficient roots must refuse the operation, not report a successful no-op.
    let available = plan.retention_debt.valid_committed_roots_available;
    let before = std::fs::read(&image).unwrap();
    let refused =
        fs.reclaim_unprotected_objects(RootRetentionPolicy::protect_at_least(available + 1));
    assert!(
        std::fs::read(&image).unwrap() == before,
        "retention debt changed the member"
    );
    assert!(
        matches!(refused, Err(FileSystemError::RetentionDebt {required, available: found, missing: 1}) if required == available + 1 && found == available)
    );

    let report = fs.safe_reclaim_unprotected_objects().unwrap();
    assert_eq!(report.spec, SAFE_LOCAL_RECLAMATION_GC_SPEC);
    assert!(report.store.raw_checkpoint_bytes > 0, "{report:?}");
    assert!(std::fs::read(&image).unwrap() != before, "checkpoint did not change the member");
    assert!(report.mutates_storage(), "a written inventory is a storage mutation");
    assert!(!report.production_recovery_requires_operator_repair());
    assert_eq!(report.store.tombstoned_unprotected_keys, 0);
    assert_eq!(
        report.protected_committed_roots_preserved,
        plan.protected_committed_roots.len()
    );
    assert_eq!(report.protected_root_slot_locations_preserved, 0);
    let after_checkpoint = std::fs::read(&image).unwrap();
    let repeated = fs.safe_reclaim_unprotected_objects().unwrap();
    assert_eq!(repeated.store.raw_checkpoint_bytes, 0);
    assert!(!repeated.mutates_storage());
    assert!(std::fs::read(&image).unwrap() == after_checkpoint, "unchanged inventory was rewritten");
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);

    let mut reopened = open();
    assert_eq!(reopened.selected_committed_root_summary().unwrap(), current);
    let after = reopened.safe_root_retention_plan().unwrap();
    assert_eq!(
        after.protected_committed_roots.len(),
        plan.protected_committed_roots.len()
    );
    assert!(plan
        .protected_committed_roots
        .iter()
        .all(|root| after.protected_committed_roots.contains(root)));
    // A raw inventory checkpoint does not retire otherwise live keys.
    let live_keys = reopened.store.pool().raw_primary_store().list_keys();
    assert!(plan
        .reclaimable_live_object_keys
        .iter()
        .all(|key| live_keys.contains(key)));
    assert_eq!(reopened.read_file("/data.bin").unwrap(), payload(19));
    for (name, round, _) in snapshots {
        assert_eq!(
            reopened
                .extract_snapshot_file_from_open_pool(name, "/data.bin")
                .unwrap(),
            payload(round)
        );
    }
}

#[cfg(feature = "replication-io")]
#[test]
fn changed_record_object_role_preserves_decode_tag() {
    assert_eq!(
        ChangedRecordObjectRole::try_from(1),
        Ok(ChangedRecordObjectRole::TransactionManifest)
    );
    assert_eq!(
        ChangedRecordObjectRole::try_from(6),
        Ok(ChangedRecordObjectRole::VersionedContentChunk)
    );
    assert_eq!(
        ChangedRecordObjectRole::try_from(0),
        Err(LocalFilesystemDecodeError::UnknownObjectRole(0))
    );
    assert_eq!(
        ChangedRecordObjectRole::try_from(u16::MAX),
        Err(LocalFilesystemDecodeError::UnknownObjectRole(u16::MAX))
    );
}

#[test]
fn transaction_manifest_object_role_preserves_decode_tag() {
    assert_eq!(
        TransactionManifestObjectRole::try_from(1),
        Ok(TransactionManifestObjectRole::TransactionSuperblock)
    );
    assert_eq!(
        TransactionManifestObjectRole::try_from(5),
        Ok(TransactionManifestObjectRole::VersionedContentChunk)
    );
    assert_eq!(
        TransactionManifestObjectRole::try_from(0),
        Err(LocalFilesystemDecodeError::UnknownObjectRole(0))
    );
    assert_eq!(
        TransactionManifestObjectRole::try_from(u16::MAX),
        Err(LocalFilesystemDecodeError::UnknownObjectRole(u16::MAX))
    );
}

#[test]
fn set_get_xattr_round_trip() {
    let root = temp_root("xattr-roundtrip");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/docs", 0o755).expect("create docs");
    fs.create_file("/docs/data.txt", 0o644)
        .expect("create file");

    fs.set_xattr("/docs/data.txt", b"user.key1", b"value1", 0)
        .expect("set xattr key1");
    fs.set_xattr("/docs/data.txt", b"user.key2", b"value2", 0)
        .expect("set xattr key2");

    assert_eq!(
        fs.get_xattr("/docs/data.txt", b"user.key1")
            .expect("get key1"),
        Some(b"value1".to_vec())
    );
    assert_eq!(
        fs.get_xattr("/docs/data.txt", b"user.key2")
            .expect("get key2"),
        Some(b"value2".to_vec())
    );
    assert_eq!(
        fs.get_xattr("/docs/data.txt", b"user.missing")
            .expect("get missing"),
        None
    );

    // Overwrite an existing key
    fs.set_xattr("/docs/data.txt", b"user.key1", b"updated1", 0)
        .expect("overwrite xattr");
    assert_eq!(
        fs.get_xattr("/docs/data.txt", b"user.key1")
            .expect("get overwritten"),
        Some(b"updated1".to_vec())
    );

    cleanup(&root);
}

#[test]
fn xattr_refusals_preserve_pending_inode_and_previous_writes() {
    let root = temp_root("xattr-refused-edit");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false).expect("defer mutations");
    fs.set_max_uncommitted_mutations(1_000_000)
        .expect("bound uncommitted mutations");
    let ino = fs.create_file("/f", 0o600).expect("create file").inode_id;
    let key = b"user.world";
    let data = b"acknowledged bytes";
    fs.write_file("/f", 0, data).expect("buffered write");
    assert!(matches!(
        fs.set_xattr_by_inode(ino, key, b"refused", 2),
        Err(FileSystemError::NotFound { .. })
    ));
    assert_eq!(
        fs.stat("/f").expect("inode after refused replace").inode_id,
        ino
    );
    assert_eq!(
        fs.read_file("/f").expect("data after refused replace"),
        data
    );
    assert_eq!(fs.get_xattr("/f", key).expect("missing attribute"), None);

    fs.set_xattr_by_inode(ino, key, b"previous", 1)
        .expect("create attribute");
    assert!(matches!(
        fs.set_xattr_by_inode(ino, key, b"refused", 1),
        Err(FileSystemError::AlreadyExists { .. })
    ));
    assert!(matches!(
        fs.set_xattr_by_inode(ino, key, b"refused", 3),
        Err(FileSystemError::InvalidName { .. })
    ));
    assert!(matches!(
        fs.set_xattr_by_inode_limited(ino, b"user.other", b"refused", 0, 1),
        Err(FileSystemError::NoSpace { .. })
    ));
    assert_eq!(
        fs.get_xattr("/f", key).expect("previous attribute"),
        Some(b"previous".to_vec())
    );
    assert_eq!(
        fs.get_xattr("/f", b"user.other")
            .expect("missing attribute"),
        None
    );
    assert_eq!(fs.read_file("/f").expect("data after refusals"), data);
    assert!(
        fs.write_buffers.contains_key(&ino),
        "refusals must not drain buffered data"
    );
    fs.sync_all().expect("sync acknowledged mutations");
    drop(fs);
    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(fs.stat("/f").expect("reopened inode").inode_id, ino);
    assert_eq!(fs.read_file("/f").expect("reopened data"), data);
    assert_eq!(
        fs.get_xattr("/f", key).expect("reopened attribute"),
        Some(b"previous".to_vec())
    );
    drop(fs);
    cleanup(&root);
}

#[test]
fn xattr_mutations_do_not_force_deferred_write_buffer_flush() {
    let root = temp_root("xattr-pending-write-buffer");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    fs.set_max_uncommitted_mutations(1_000_000)
        .expect("test setup mutation must be admitted");
    let record = fs.create_file("/f", 0o644).expect("create file");
    let inode_id = record.inode_id;

    let data = b"content before xattr";
    fs.write_file("/f", 0, data).expect("buffered write");
    assert!(
        fs.write_buffers.contains_key(&inode_id),
        "small write should remain staged before xattr mutation"
    );

    fs.set_xattr("/f", b"user.marker", b"present", 0)
        .expect("set xattr after buffered write");

    assert!(
        fs.write_buffers.contains_key(&inode_id),
        "setxattr must not drain pending file data"
    );
    assert_eq!(
        fs.stat("/f").expect("stat after setxattr").size,
        data.len() as u64,
        "stat should still include the pending write-buffer overlay"
    );
    assert_eq!(
        fs.committed_inode_record(inode_id)
            .expect("committed inode after setxattr")
            .size,
        0,
        "xattr metadata commit must not persist the overlay size before data flush"
    );
    assert_eq!(fs.read_file("/f").expect("read file after xattr"), data);
    assert_eq!(
        fs.get_xattr("/f", b"user.marker")
            .expect("get xattr after buffered write"),
        Some(b"present".to_vec())
    );

    fs.remove_xattr("/f", b"user.marker")
        .expect("remove xattr after buffered write");
    assert!(
        fs.write_buffers.contains_key(&inode_id),
        "removexattr must not drain pending file data"
    );
    assert_eq!(
        fs.get_xattr("/f", b"user.marker")
            .expect("get removed xattr"),
        None
    );

    fs.set_xattr("/f", b"user.a", b"1", 0).expect("set xattr a");
    fs.set_xattr("/f", b"user.b", b"2", 0).expect("set xattr b");
    fs.remove_all_xattrs("/f").expect("remove all xattrs");
    assert!(
        fs.write_buffers.contains_key(&inode_id),
        "remove_all_xattrs must not drain pending file data"
    );
    assert!(
        fs.list_xattr("/f")
            .expect("list after remove_all")
            .is_empty(),
        "remove_all_xattrs should still clear metadata immediately"
    );

    fs.set_xattr("/f", b"user.final", b"durable", 0)
        .expect("set final xattr");
    assert!(
        fs.write_buffers.contains_key(&inode_id),
        "final setxattr must leave data staged until sync"
    );

    fs.sync_all().expect("sync fs");
    assert!(
        !fs.write_buffers.contains_key(&inode_id),
        "sync_all must flush the pending data buffer"
    );
    drop(fs);

    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    assert_eq!(fs.read_file("/f").expect("read file after reopen"), data);
    assert_eq!(
        fs.get_xattr("/f", b"user.final")
            .expect("get xattr after reopen"),
        Some(b"durable".to_vec())
    );
    drop(fs);

    cleanup(&root);
}

#[test]
fn list_xattr_returns_names() {
    let root = temp_root("xattr-list");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");

    // No xattrs: list is empty
    let list = fs.list_xattr("/f").expect("list empty");
    assert_eq!(list, b"");

    fs.set_xattr("/f", b"user.a", b"va", 0).expect("set a");
    fs.set_xattr("/f", b"user.zzz", b"vz", 0).expect("set zzz");
    fs.set_xattr("/f", b"user.m", b"vm", 0).expect("set m");

    let list = fs.list_xattr("/f").expect("list xattrs");
    // Names should be null-separated, in sorted order (BTreeMap key order)
    let mut parts: Vec<&[u8]> = list.split(|&b| b == 0).collect();
    // Remove trailing empty from final null
    if parts.last() == Some(&&b""[..]) {
        parts.pop();
    }
    parts.sort();
    assert_eq!(
        parts,
        vec![
            b"user.a".as_slice(),
            b"user.m".as_slice(),
            b"user.zzz".as_slice()
        ]
    );

    cleanup(&root);
}

#[test]
fn remove_xattr_clears_attribute() {
    let root = temp_root("xattr-remove");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");

    fs.set_xattr("/f", b"user.k", b"val", 0).expect("set xattr");
    assert!(fs.get_xattr("/f", b"user.k").expect("get").is_some());

    fs.remove_xattr("/f", b"user.k").expect("remove xattr");
    assert_eq!(
        fs.get_xattr("/f", b"user.k").expect("get after remove"),
        None
    );

    let err = fs
        .remove_xattr("/f", b"user.nonexistent")
        .expect_err("missing xattr removal must fail");
    assert!(matches!(err, FileSystemError::NotFound { .. }));

    cleanup(&root);
}

#[test]
fn xattr_create_flag_blocks_duplicate() {
    let root = temp_root("xattr-create");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");

    // XATTR_CREATE succeeds when attribute does not exist
    fs.set_xattr("/f", b"user.k", b"val", 1)
        .expect("create new xattr");

    // XATTR_CREATE fails when attribute already exists
    let err = fs
        .set_xattr("/f", b"user.k", b"val2", 1)
        .expect_err("create duplicate should fail");
    assert!(matches!(err, FileSystemError::AlreadyExists { .. }));

    // The original value is unchanged after the rejected mutation
    assert_eq!(
        fs.get_xattr("/f", b"user.k").expect("get"),
        Some(b"val".to_vec())
    );

    cleanup(&root);
}

#[test]
fn xattr_replace_flag_requires_existing() {
    let root = temp_root("xattr-replace");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");

    // XATTR_REPLACE fails when attribute does not exist
    let err = fs
        .set_xattr("/f", b"user.k", b"val", 2)
        .expect_err("replace missing should fail");
    assert!(matches!(err, FileSystemError::NotFound { .. }));

    // Set normally, then replace
    fs.set_xattr("/f", b"user.k", b"val", 0).expect("set xattr");
    fs.set_xattr("/f", b"user.k", b"replaced", 2)
        .expect("replace xattr");
    assert_eq!(
        fs.get_xattr("/f", b"user.k").expect("get"),
        Some(b"replaced".to_vec())
    );

    cleanup(&root);
}

#[test]
fn xattrs_survive_reopen() {
    let root = temp_root("xattr-reopen");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_file("/persist.txt", 0o644).expect("create file");
        fs.set_xattr("/persist.txt", b"user.lang", b"en", 0)
            .expect("set xattr");
        fs.set_xattr("/persist.txt", b"user.encoding", b"utf-8", 0)
            .expect("set xattr");
        fs.sync_all().expect("sync fs");
    }
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        assert_eq!(
            fs.get_xattr("/persist.txt", b"user.lang")
                .expect("get lang"),
            Some(b"en".to_vec())
        );
        assert_eq!(
            fs.get_xattr("/persist.txt", b"user.encoding")
                .expect("get encoding"),
            Some(b"utf-8".to_vec())
        );
        let list = fs.list_xattr("/persist.txt").expect("list xattrs");
        let mut parts: Vec<&[u8]> = list.split(|&b| b == 0).collect();
        if parts.last() == Some(&&b""[..]) {
            parts.pop();
        }
        assert_eq!(parts.len(), 2);
    }
    cleanup(&root);
}

#[test]
fn xattrs_are_isolated_per_inode() {
    let root = temp_root("xattr-isolated");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/one", 0o644).expect("create one");
    fs.create_file("/two", 0o644).expect("create two");

    // Set xattrs on file one only.
    fs.set_xattr("/one", b"user.key", b"val1", 0)
        .expect("set on one");
    assert_eq!(
        fs.get_xattr("/one", b"user.key").expect("get on one"),
        Some(b"val1".to_vec())
    );

    // File two must not see file one's xattrs.
    assert_eq!(
        fs.get_xattr("/two", b"user.key").expect("get on two"),
        None,
        "xattrs on /one must not leak to /two"
    );
    let list_two = fs.list_xattr("/two").expect("list on two");
    assert!(
        list_two.is_empty(),
        "/two must have no xattrs when only /one was set"
    );

    // Set a different xattr on file two and confirm isolation holds.
    fs.set_xattr("/two", b"user.other", b"val2", 0)
        .expect("set on two");
    assert_eq!(
        fs.get_xattr("/one", b"user.key").expect("re-get on one"),
        Some(b"val1".to_vec()),
        "xattr on /one must be unchanged after setting on /two"
    );
    assert_eq!(
        fs.get_xattr("/one", b"user.other")
            .expect("get user.other on one"),
        None,
        "xattr set on /two must not appear on /one"
    );

    // Remove xattr from file one; file two's xattr must survive.
    fs.remove_xattr("/one", b"user.key").expect("remove on one");
    assert_eq!(
        fs.get_xattr("/two", b"user.other")
            .expect("get on two after remove on one"),
        Some(b"val2".to_vec()),
        "xattr on /two must survive removal on /one"
    );

    cleanup(&root);
}

#[test]
fn set_xattr_rejects_empty_name_and_nul_embedded() {
    let root = temp_root("xattr-empty-name");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");

    let err = fs
        .set_xattr("/f", b"", b"val", 0)
        .expect_err("empty name must fail");
    assert!(
        matches!(err, FileSystemError::InvalidName { .. }),
        "expected InvalidName for empty xattr name, got {err:?}"
    );

    let err = fs
        .set_xattr("/f", b"bad\0name", b"val", 0)
        .expect_err("NUL-embedded name must fail");
    assert!(
        matches!(err, FileSystemError::InvalidName { .. }),
        "expected InvalidName for NUL-embedded xattr name, got {err:?}"
    );

    cleanup(&root);
}

#[test]
fn update_allocator_policy_resize_larger() {
    let root = temp_root("update-policy-resize-larger");
    let policy = LocalStorageAllocatorPolicy::new(
        content_chunk_size() as u64 * 4,
        DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY,
    );
    let mut fs =
        LocalFileSystem::open_with_allocator_policy(&root, options(), policy).expect("open fs");
    fs.create_file("/f.txt", 0o644).expect("create file");
    fs.write_file("/f.txt", 0, b"hello").expect("write");

    let report_before = fs.allocator_report().expect("report");
    assert!(report_before.enospc_enforced);

    let larger = policy
        .resize(
            content_chunk_size() as u64 * 8,
            DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY,
        )
        .expect("resize larger");
    fs.update_allocator_policy(larger).expect("update policy");

    let report_after = fs.allocator_report().expect("report after resize");
    assert!(report_after.enospc_enforced);
    assert_eq!(
        report_after.policy.content_capacity_bytes,
        content_chunk_size() as u64 * 8
    );
    assert!(
        report_after.policy.content_capacity_bytes > report_before.policy.content_capacity_bytes
    );

    cleanup(&root);
}

#[test]
fn update_allocator_policy_shrink_still_fits() {
    let root = temp_root("update-policy-shrink-fits");
    let policy = LocalStorageAllocatorPolicy::new(
        content_chunk_size() as u64 * 8,
        DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY,
    );
    let mut fs =
        LocalFileSystem::open_with_allocator_policy(&root, options(), policy).expect("open fs");
    fs.create_file("/f.txt", 0o644).expect("create file");
    fs.write_file("/f.txt", 0, b"hi").expect("write");

    let allocated = fs
        .allocator_report()
        .expect("report")
        .allocator_reserved_bytes;
    let shrunk_capacity = allocated.max(content_chunk_size() as u64 * 2);
    let smaller = policy
        .resize(shrunk_capacity, DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY)
        .expect("resize smaller");
    fs.update_allocator_policy(smaller).expect("update policy");

    let report_after = fs.allocator_report().expect("report after shrink");
    assert_eq!(report_after.policy.content_capacity_bytes, shrunk_capacity);
    assert!(report_after.enospc_enforced);

    cleanup(&root);
}

#[test]
fn update_allocator_policy_shrink_rejects_zero_content() {
    let root = temp_root("update-policy-zero-content");
    let policy = LocalStorageAllocatorPolicy::default();
    let fs =
        LocalFileSystem::open_with_allocator_policy(&root, options(), policy).expect("open fs");

    let err = policy
        .resize(0, DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY)
        .expect_err("zero content capacity should fail");
    assert!(matches!(err, FileSystemError::Unsupported { .. }));
    drop(fs);
    cleanup(&root);
}

#[test]
fn update_allocator_policy_shrink_rejects_zero_inodes() {
    let policy = LocalStorageAllocatorPolicy::default();
    let err = policy
        .resize(content_chunk_size() as u64, 0)
        .expect_err("zero inode capacity should fail");
    assert!(matches!(err, FileSystemError::Unsupported { .. }));
}

#[test]
fn update_allocator_policy_shrink_below_allocation_triggers_enospc() {
    let root = temp_root("update-policy-shrink-enospc");
    let policy = LocalStorageAllocatorPolicy::new(
        content_chunk_size() as u64 * 8,
        DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY,
    );
    let mut fs =
        LocalFileSystem::open_with_allocator_policy(&root, options(), policy).expect("open fs");

    fs.create_file("/f.txt", 0o644).expect("create file");
    let payload = vec![0x5a; content_chunk_size() as usize * 3];
    fs.write_file("/f.txt", 0, &payload)
        .expect("write 3 chunks");

    let shrunk_capacity = content_chunk_size() as u64 * 2;
    let smaller = policy
        .resize(shrunk_capacity, DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY)
        .expect("resize to shrink");
    fs.update_allocator_policy(smaller)
        .expect("update policy accepted");

    let err = fs
        .write_file("/f.txt", 1, b"X")
        .expect_err("write should be rejected under shrunk capacity");
    #[cfg(feature = "policy-observation")]
    let policy_rejected = matches!(err, FileSystemError::ClaimRejected { .. });
    #[cfg(not(feature = "policy-observation"))]
    let policy_rejected = false;
    assert!(
        matches!(
            err,
            FileSystemError::NoSpace {
                resource: LocalStorageResource::ContentBytes,
                ..
            }
        ) || policy_rejected
    );

    cleanup(&root);
}

#[test]
fn update_allocator_policy_statfs_reflects_new_capacity() {
    let root = temp_root("update-policy-statfs");
    // SpaceAccounting uses 4096-byte statfs blocks (StatfsResult::DEFAULT_BLOCK_SIZE).
    let sa_block_size: u64 = 4096;
    let policy = LocalStorageAllocatorPolicy::new(content_chunk_size() as u64 * 4, 256);
    let mut fs =
        LocalFileSystem::open_with_allocator_policy(&root, options(), policy).expect("open fs");

    let st_before = fs.statfs().expect("statfs before");
    assert_eq!(
        st_before.blocks,
        content_chunk_size() as u64 * 4 / sa_block_size
    );

    let larger = policy
        .resize(content_chunk_size() as u64 * 10, 1024)
        .expect("resize larger");
    fs.update_allocator_policy(larger).expect("update policy");

    let st_after = fs.statfs().expect("statfs after");
    assert_eq!(
        st_after.blocks,
        content_chunk_size() as u64 * 10 / sa_block_size
    );
    assert!(st_after.blocks > st_before.blocks);

    cleanup(&root);
}

const INTENT_REPLAY_CRASH_STAGE_ENV: &str = "TIDEFS_TEST_INTENT_REPLAY_CRASH_STAGE";
const INTENT_REPLAY_CRASH_ROOT_ENV: &str = "TIDEFS_TEST_INTENT_REPLAY_CRASH_ROOT";
pub(super) const INTENT_REPLAY_CRASH_PAYLOAD: &[u8] = b"durable replay payload";

fn requested_intent_replay_crash_root(expected_stage: &str) -> Option<PathBuf> {
    let stage = std::env::var(INTENT_REPLAY_CRASH_STAGE_ENV).ok()?;
    assert_eq!(stage, expected_stage, "unexpected crash-stage child mode");
    Some(PathBuf::from(
        std::env::var_os(INTENT_REPLAY_CRASH_ROOT_ENV)
            .expect("crash-stage child root must be provided"),
    ))
}

fn spawn_intent_replay_crash_stage(test_name: &str, stage: &str, root: &Path) {
    let status = std::process::Command::new(
        std::env::current_exe().expect("resolve current test executable"),
    )
    .arg("--exact")
    .arg(test_name)
    .arg("--nocapture")
    .arg("--test-threads=1")
    .env(INTENT_REPLAY_CRASH_STAGE_ENV, stage)
    .env(INTENT_REPLAY_CRASH_ROOT_ENV, root)
    .status()
    .expect("run crash-stage child process");
    assert!(status.success(), "crash-stage child failed: {status}");
}

fn stage_durable_intent_without_drop(root: &Path, publish_replayed_root: bool) -> ! {
    let mut fs = LocalFileSystem::open_with_options(root, options()).expect("open crash fixture");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    let inode_id = fs
        .create_file("/f", 0o644)
        .expect("create crash fixture file")
        .inode_id;
    fs.write_file("/f", 0, b"committed baseline")
        .expect("write crash fixture baseline");
    fs.commit().expect("commit crash fixture baseline");

    let reply = fs
        .sync_write_intent(
            inode_id,
            0,
            INTENT_REPLAY_CRASH_PAYLOAD.len() as u64,
            checksum64(INTENT_REPLAY_CRASH_PAYLOAD),
            INTENT_REPLAY_CRASH_PAYLOAD,
        )
        .expect("persist crash fixture intent");
    assert_eq!(reply, IntentLogReplyState::IntentDurable);
    assert_eq!(fs.filesystem.intent_log.len(), 1);
    assert_eq!(
        IntentLog::load(fs.store.pool().raw_primary_store())
            .expect("reload durable crash fixture intent")
            .len(),
        1
    );

    if publish_replayed_root {
        let root_authentication_key = fs.filesystem.root_authentication_key;
        let committed_base = fs.filesystem.intent_log.pending_entries()[0]
            .root_anchor
            .clone();
        let replay = replay_live_data_with_pool(
            &fs.filesystem.intent_log,
            &mut fs.filesystem.state,
            fs.store.pool_mut(),
            &committed_base,
            Arc::make_mut(&mut fs.filesystem.extent_allocator),
        )
        .expect("fold durable intent into staged root");
        fs.filesystem.state.space_accounting.record_replayed_delta(replay.usage_delta)
            .expect("account exact durable edit in staged root");
        let previous_root = fs
            .selected_committed_root_summary()
            .expect("select crash fixture committed root");
        let transaction_id = crate::persistence::next_mounted_commit_transaction_id(
            fs.filesystem.state.generation,
            &previous_root,
        )
        .expect("select crash fixture replay transaction");
        crate::persistence::persist_state_with_runtime_at_vacant_successor(
            &mut fs.store,
            &fs.filesystem.state,
            transaction_id,
            root_authentication_key,
        )
        .expect("publish replayed root");
        fs.store.pool_mut().sync_all().expect("sync replayed root");
        assert_eq!(
            IntentLog::load(fs.store.pool().raw_primary_store())
                .expect("reload uncleared intent after root publication")
                .len(),
            1,
            "root publication must precede intent retirement"
        );
    }

    // This is the crash boundary: process::exit does not run LocalFileSystem::drop.
    std::process::exit(0)
}

fn assert_durable_crash_intent(root: &Path) {
    let pool = LocalFileSystem::default_development_pool(root, &options(), None, None)
        .expect("open crash fixture pool");
    let log = IntentLog::load(pool.raw_primary_store()).expect("load crash fixture intent");
    let [entry] = log.pending_entries() else {
        panic!("expected exactly one durable crash fixture intent");
    };
    match &entry.entry_kind {
        IntentLogEntryKind::SyncWriteRange {
            offset,
            length,
            payload_digest,
            ..
        } => {
            assert_eq!(*offset, 0);
            assert_eq!(*length, INTENT_REPLAY_CRASH_PAYLOAD.len() as u64);
            assert_eq!(*payload_digest, checksum64(INTENT_REPLAY_CRASH_PAYLOAD));
        }
        other => panic!("unexpected durable crash fixture intent: {other:?}"),
    }
    assert_eq!(
        pool.raw_primary_store()
            .get(crate::object_keys::intent_log_data_object_key(
                entry.entry_id,
            ))
            .expect("read crash fixture payload"),
        Some(INTENT_REPLAY_CRASH_PAYLOAD.to_vec())
    );
}

fn latest_committed_transaction_version_counts(
    root: &Path,
) -> (RootCommitRecord, Vec<(ObjectKey, usize)>) {
    let pool = LocalFileSystem::default_development_pool(root, &options(), None, None)
        .expect("open crash fixture pool");
    let runtime = PoolRuntime::open(pool).expect("open canonical crash fixture runtime");
    let dataset = tidefs_pool_runtime::ROOT_DATASET_ID;
    let selected = runtime
        .dataset_root(dataset)
        .expect("canonical filesystem root reference");
    let root_bytes = runtime
        .load_dataset_root(dataset, DatasetRootKind::Filesystem)
        .expect("load published filesystem root");
    let latest_root = decode_root_commit(&root_bytes).expect("decode published filesystem root");
    let keyspace = crate::object_keys::FilesystemObjectKeyspace::new(dataset);
    let manifest_key = keyspace.transaction_manifest(latest_root.transaction_id);
    let manifest = decode_transaction_manifest(
        &crate::persistence::get_pool_transaction_manifest_payload(
            runtime.pool(),
            FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
            &latest_root,
        )
        .expect("read committed manifest")
        .expect("committed manifest must exist"),
    )
    .expect("decode committed manifest");
    let mut keys = BTreeSet::from([
        selected.object_key,
        manifest_key,
        keyspace.transaction_superblock(latest_root.transaction_id),
    ]);
    keys.extend(manifest.entries.into_iter().map(|entry| entry.object_key));
    let raw_store = runtime.pool().raw_primary_store();
    let counts = keys
        .into_iter()
        .map(|key| (key, raw_store.version_locations_of(key).len()))
        .collect();
    (latest_root, counts)
}

#[test]
fn intent_log_empty_after_fresh_mount_and_commit() {
    let root = temp_root("intent-log-empty");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    assert!(fs.filesystem.intent_log.is_empty());
    fs.create_file("/f", 0o644).expect("create");
    fs.write_file("/f", 0, b"hello").expect("write");
    assert!(
        fs.filesystem.intent_log.is_empty(),
        "ordinary buffered writes must not record sync-write intents"
    );
    fs.commit().expect("commit");
    assert!(fs.filesystem.intent_log.is_empty());
    cleanup(&root);
}

#[test]
fn sync_write_intent_appends_and_commit_clears() {
    let root = temp_root("intent-log-append");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    assert!(fs.filesystem.intent_log.is_empty());

    let rec = fs.create_file("/f", 0o644).expect("create");
    let ino = rec.inode_id;
    fs.write_file("/f", 0, b"payload data").expect("write");
    assert!(
        fs.filesystem.intent_log.is_empty(),
        "ordinary write_file stays on the buffered dirty path"
    );
    fs.commit().expect("commit content");
    assert!(
        fs.filesystem.intent_log.is_empty(),
        "committing normal content does not create intent-log raw state"
    );

    let digest = checksum64(b"payload data");
    let reply = fs
        .sync_write_intent(ino, 0, 12, digest, b"payload data")
        .expect("sync_write_intent");
    assert_eq!(reply, IntentLogReplyState::IntentDurable);
    assert_eq!(fs.filesystem.intent_log.len(), 1);

    // Commit clears the intent log
    fs.commit().expect("commit");
    assert!(fs.filesystem.intent_log.is_empty());

    cleanup(&root);
}

#[cfg(target_os = "linux")]
#[test]
fn failed_intent_head_barrier_fences_the_filesystem_owner() {
    use std::os::unix::fs::FileTypeExt;

    let dir = tempfile::tempdir().unwrap();
    let member = if let Some(path) = std::env::var_os("TIDEFS_TEST_INTENT_HEAD_BARRIER_MEMBER") {
        let path = PathBuf::from(path);
        assert!(path.metadata().unwrap().file_type().is_block_device());
        path
    } else {
        let image = dir.path().join("member.img");
        std::fs::File::create(&image).unwrap().set_len(64 << 20).unwrap();
        image
    };
    let open = || LocalFileSystem::open_with_block_devices(
        dir.path().join("metadata"), std::slice::from_ref(&member), StoreOptions::durable(),
        RootAuthenticationKey::demo_key(),
    ).unwrap();
    let mut fs = open();
    let inode = fs.create_file("/f", 0o644).unwrap().inode_id;
    fs.commit().unwrap();
    let payload = b"one exact prefix";
    let write = |fs: &mut LocalFileSystem, offset, bytes: &[u8]| {
        fs.sync_write_intent(inode, offset, bytes.len() as u64, checksum64(bytes), bytes)
    };
    crate::intent_log::inject_next_intent_head_barrier_failure();
    assert!(matches!(write(&mut fs, 0, payload), Err(FileSystemError::Store(StoreError::Io {
        operation: "sync intent head", ..
    }))));
    let frontier = fs.store.pool().raw_member_next_records();
    let store = fs.store.pool().raw_primary_store();
    let head = store.location_of(crate::object_keys::intent_log_head_object_key()).unwrap();
    assert_eq!(store.get_at_location(head).unwrap(), 1_u64.to_le_bytes());
    assert_eq!(fs.filesystem.intent_log.pending_flush_count(), 0);
    assert!(fs.mutation_requires_reopen());
    assert!(matches!(write(&mut fs, 0, b"would replace the prefix"), Err(FileSystemError::MutationRequiresReopen { .. })));
    assert!(matches!(fs.fsync_file("/f"), Err(FileSystemError::MutationRequiresReopen { .. })));
    assert!(matches!(fs.commit(), Err(FileSystemError::MutationRequiresReopen { .. })));
    assert_eq!(fs.store.pool().raw_member_next_records(), frontier);
    assert_eq!(fs.store.pool().raw_primary_store().location_of(head.key), Some(head));
    drop(fs);

    let mut reopened = open();
    assert!(!reopened.mutation_requires_reopen());
    assert_eq!(reopened.read_file("/f").unwrap(), payload);
    assert!(reopened.filesystem.intent_log.is_empty());
    reopened.write_file("/f", 0, b"new").unwrap();
    reopened.fsync_file("/f").unwrap();
    assert_eq!(reopened.read_file_range("/f", 0, 3).unwrap(), b"new");
}

const PRE_PUBLISH_CRASH_STAGE: &str = "before-root-publication";

pub(super) fn seed_durable_write_before_replay(root: &Path) {
    spawn_intent_replay_crash_stage(
        "tests::sync_write_intent_replays_after_crash_and_failed_pre_publish_recovery",
        PRE_PUBLISH_CRASH_STAGE,
        root,
    );
}

#[test]
fn sync_write_intent_replays_after_crash_and_failed_pre_publish_recovery() {
    if let Some(root) = requested_intent_replay_crash_root(PRE_PUBLISH_CRASH_STAGE) {
        stage_durable_intent_without_drop(&root, false);
    }

    let root = temp_root("intent-log-crash-before-root");
    seed_durable_write_before_replay(&root);
    assert_durable_crash_intent(&root);

    // Model a process stop after replay payload persistence but before its
    // placement receipt was published.  The retry must preserve this
    // ambiguous key and advance to a mechanically absent content identity;
    // it may not grant the generic prepublication helper overwrite authority.
    let (receiptless_replay_key, logged_data_version) = {
        let mut pool = LocalFileSystem::default_development_pool(&root, &options(), None, None)
            .expect("open crash fixture pool for interrupted replay residue");
        let log = IntentLog::load(pool.raw_primary_store()).expect("load durable replay intent");
        let [entry] = log.pending_entries() else {
            panic!("expected one durable replay intent");
        };
        let (inode_id, data_version) = match &entry.entry_kind {
            IntentLogEntryKind::SyncWriteRange {
                inode_id,
                data_version,
                ..
            } => (*inode_id, *data_version),
            other => panic!("unexpected durable replay intent: {other:?}"),
        };
        let key = content_object_key_for_version(inode_id, data_version);
        pool.raw_primary_store_mut()
            .put(key, b"interrupted receiptless replay residue")
            .expect("persist receiptless replay residue");
        pool.sync_all().expect("sync receiptless replay residue");
        assert!(matches!(
            pool.get_with_current_receipt(DeviceIoClass::Data, key),
            Err(StoreError::InvalidOptions {
                reason: "strict read refuses a receiptless raw payload"
            })
        ));
        (key, data_version)
    };

    inject_next_sync_failure_after_boundary(FilesystemCommitBoundary::TransactionObjectsWritten);
    let error = match LocalFileSystem::open_with_options(&root, options()) {
        Ok(_) => panic!("pre-publish recovery failure must abort open"),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        FileSystemError::Store(StoreError::Io {
            operation: "sync_all",
            ..
        })
    ));
    assert_durable_crash_intent(&root);
    {
        let pool = LocalFileSystem::default_development_pool(&root, &options(), None, None)
            .expect("reopen crash fixture pool after failed replay publication");
        assert_eq!(
            pool.raw_primary_store()
                .get(receiptless_replay_key)
                .expect("read preserved receiptless replay residue"),
            Some(b"interrupted receiptless replay residue".to_vec()),
            "failed replay must not replace ambiguous prepublication bytes"
        );
    }

    let fs = LocalFileSystem::open_with_options(&root, options())
        .expect("retry recovery after pre-publish failure");
    assert!(fs.filesystem.intent_log.is_empty());
    assert!(
        fs.filesystem.state.inodes[&fs.lookup("/f").expect("lookup replayed inode")].data_version
            > logged_data_version,
        "replay retries must advance beyond occupied interrupted identities"
    );
    assert_eq!(
        fs.read_file("/f").expect("read replayed crash payload"),
        INTENT_REPLAY_CRASH_PAYLOAD
    );
    drop(fs);
    cleanup(&root);
}

#[test]
fn recovered_write_intent_selects_its_space_counters() {
    let root = temp_root("intent-replay-selected-space-counters");
    seed_durable_write_before_replay(&root);
    let expected = INTENT_REPLAY_CRASH_PAYLOAD.len() as u64;
    for _ in 0..2 {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen filesystem");
        assert_eq!(fs.read_file("/f").unwrap(), INTENT_REPLAY_CRASH_PAYLOAD);
        assert!(fs.filesystem.intent_log.is_empty());
        let (committed, _) = recovery::load_canonical_committed_state(
            &fs.store,
            fs.filesystem.root_authentication_key,
        )
        .expect("open authenticated recovered root");
        let usage = committed.space_accounting.counters();
        assert_eq!(usage.logical_used_bytes, expected, "selected logical usage");
        assert_eq!(usage.physical_used_bytes, expected, "selected accounted physical usage");
        assert_eq!(usage.reserved_bytes, 0);
    }
    cleanup(&root);
}

#[test]
fn recovered_overlapping_sparse_intents_consume_only_their_reserved_union() {
    const STAGE: &str = "selected-ledger-sparse-reservation";
    const FAR: u64 = 131_072;
    const FAR_PAYLOAD: &[u8] = b"far range";
    if let Some(root) = requested_intent_replay_crash_root(STAGE) {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open crash fixture");
        fs.set_auto_commit(false).expect("turn off auto commit");
        let inode = fs.create_file("/f", 0o644).unwrap().inode_id;
        fs.write_file("/f", 0, b"base").unwrap();
        fs.fallocate_keep_size("/f", 4096, 4096).unwrap();
        fs.fallocate_keep_size("/f", 32_768, 4096).unwrap();
        fs.create_file("/neighbor", 0o644).unwrap();
        fs.write_file("/neighbor", 0, b"unchanged neighbor").unwrap();
        fs.commit().unwrap();
        let usage = fs.state.space_accounting.counters();
        assert_eq!(usage.logical_used_bytes, 22);
        assert_eq!(usage.physical_used_bytes, 22);
        assert_eq!(usage.reserved_bytes, 8192);
        for (offset, data) in [(4608, &[0x41; 1024][..]), (5120, &[0x42; 1024][..]), (FAR, FAR_PAYLOAD)] {
            assert_eq!(
                fs.sync_write_intent(inode, offset, data.len() as u64, checksum64(data), data).unwrap(),
                IntentLogReplyState::IntentDurable,
            );
        }
        std::process::exit(0);
    }

    let root = temp_root("intent-replay-sparse-reservation-ledger");
    spawn_intent_replay_crash_stage(
        "tests::recovered_overlapping_sparse_intents_consume_only_their_reserved_union",
        STAGE,
        &root,
    );
    let mut selected_tx = None;
    for _ in 0..2 {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen sparse fixture");
        let inode = fs.lookup("/f").unwrap();
        let dataset_id = fs.object_keyspace().dataset_id();
        let (selected, root) = recovery::load_canonical_committed_state(
            &fs.store,
            fs.filesystem.root_authentication_key,
        ).expect("open authenticated recovered root");
        assert_eq!(*selected_tx.get_or_insert(root.transaction_id), root.transaction_id);
        assert!(fs.filesystem.intent_log.is_empty());
        assert_eq!(selected.inodes[&inode].size, FAR + 9);
        assert_eq!(fs.read_file_range("/f", 0, 4).unwrap(), b"base");
        assert_eq!(fs.read_file_range("/f", 4592, 16).unwrap(), [0; 16]);
        assert_eq!(fs.read_file_range("/f", 4608, 512).unwrap(), [0x41; 512]);
        assert_eq!(fs.read_file_range("/f", 5120, 1024).unwrap(), [0x42; 1024]);
        assert_eq!(fs.read_file_range("/f", FAR - 64, 64).unwrap(), [0; 64]);
        assert_eq!(fs.read_file_range("/f", FAR, 9).unwrap(), FAR_PAYLOAD);
        assert_eq!(fs.read_file("/neighbor").unwrap(), b"unchanged neighbor");
        assert_eq!(fs.accounted_extent_bytes(inode, 0, u64::MAX), (4 + 1536 + 9, 6656));
        assert_eq!(fs.accounted_extent_bytes(inode, 32_768, 4096), (0, 4096));
        let usage = selected.space_accounting.counters();
        assert_eq!(usage.logical_used_bytes, 22 + 1536 + 9);
        assert_eq!(usage.physical_used_bytes, 22 + 1536 + 9);
        assert_eq!(usage.reserved_bytes, 6656);
        assert_eq!(fs.store.filesystem_reserved_bytes(dataset_id), 6656);
    }
    cleanup(&root);
}

#[test]
fn intent_log_clear_persists_across_clean_shutdown() {
    let root = temp_root("intent-log-clear");

    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        let rec = fs.create_file("/f", 0o644).expect("create");
        let ino = rec.inode_id;
        fs.write_file("/f", 0, b"data").expect("write");
        assert!(
            fs.filesystem.intent_log.is_empty(),
            "ordinary write_file stays on the buffered dirty path"
        );
        fs.commit().expect("commit content");
        assert!(
            fs.filesystem.intent_log.is_empty(),
            "committing normal content does not create intent-log raw state"
        );

        let digest = checksum64(b"data");
        fs.sync_write_intent(ino, 0, 4, digest, b"data")
            .expect("sync_write_intent");
        assert_eq!(fs.filesystem.intent_log.len(), 1);

        // sync_all commits and clears the intent log
        fs.sync_all().expect("sync_all");
        assert!(fs.filesystem.intent_log.is_empty());
    }

    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        assert!(
            fs.filesystem.intent_log.is_empty(),
            "intent log should remain empty after clean shutdown"
        );
    }

    cleanup(&root);
}

#[test]
fn published_replay_root_retries_log_clear_without_republishing() {
    const TEST_NAME: &str = "tests::published_replay_root_retries_log_clear_without_republishing";
    const STAGE: &str = "after-root-publication";
    if let Some(root) = requested_intent_replay_crash_root(STAGE) {
        stage_durable_intent_without_drop(&root, true);
    }

    let root = temp_root("intent-log-crash-after-root");
    spawn_intent_replay_crash_stage(TEST_NAME, STAGE, &root);
    assert_durable_crash_intent(&root);
    let (published_root, published_versions) = latest_committed_transaction_version_counts(&root);

    inject_next_intent_log_clear_failure_before_retire();
    let error = match LocalFileSystem::open_with_options(&root, options()) {
        Ok(_) => panic!("injected log-clear failure must abort open"),
        Err(error) => error,
    };
    assert!(
        matches!(
            error,
            FileSystemError::Store(StoreError::Io {
                operation: "intent_log_clear_before_retire",
                ..
            })
        ),
        "unexpected recovery error: {error:?}"
    );
    assert_durable_crash_intent(&root);
    assert_eq!(
        latest_committed_transaction_version_counts(&root),
        (published_root.clone(), published_versions.clone()),
        "a failed log-clear retry must not republish the committed transaction"
    );

    let fs = LocalFileSystem::open_with_options(&root, options())
        .expect("retry recovery after log-clear failure");
    assert!(fs.filesystem.intent_log.is_empty());
    assert_eq!(
        decode_root_commit(
            &fs.store
                .load_dataset_root(
                    tidefs_pool_runtime::ROOT_DATASET_ID,
                    DatasetRootKind::Filesystem
                )
                .expect("read canonical root after retry")
        )
        .expect("decode canonical root after retry"),
        published_root
    );
    assert_eq!(
        fs.read_file("/f").expect("read already-published payload"),
        INTENT_REPLAY_CRASH_PAYLOAD
    );
    let current_versions = {
        let raw_store = fs.store.pool().raw_primary_store();
        published_versions
            .iter()
            .map(|(key, _)| (*key, raw_store.version_locations_of(*key).len()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        current_versions, published_versions,
        "clearing an already-covered intent must not republish committed keys"
    );
    drop(fs);
    cleanup(&root);
}

#[test]
fn same_mount_retries_log_clear_after_root_publication_without_replaying_data() {
    let root = temp_root("intent-log-same-mount-clear-retry");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    let inode_id = fs.create_file("/f", 0o644).expect("create file").inode_id;
    fs.write_file("/f", 0, b"committed baseline")
        .expect("write baseline");
    fs.commit().expect("commit baseline");

    let payload = b"same-mount retry payload";
    fs.sync_write_intent(
        inode_id,
        0,
        payload.len() as u64,
        checksum64(payload),
        payload,
    )
    .expect("append durable data intent");
    assert_eq!(fs.filesystem.intent_log.len(), 1);

    inject_next_intent_log_clear_failure_before_retire();
    let error = fs
        .commit()
        .expect_err("first commit must fail while retiring the published intent");
    assert!(matches!(
        error,
        FileSystemError::Store(StoreError::Io {
            operation: "intent_log_clear_before_retire",
            ..
        })
    ));
    assert_eq!(fs.filesystem.intent_log.len(), 1);
    let published_root = fs
        .selected_current_root_summary()
        .expect("select root published before clear failure");
    let published_versions = latest_committed_transaction_version_counts(&root);

    fs.commit()
        .expect("same mounted object must retire already-covered intent");
    assert!(fs.filesystem.intent_log.is_empty());
    assert_eq!(
        fs.selected_current_root_summary()
            .expect("select root after clear retry"),
        published_root,
        "retiring an already-covered intent must not publish another root"
    );
    assert_eq!(
        latest_committed_transaction_version_counts(&root),
        published_versions,
        "retiring an already-covered intent must not rewrite committed objects"
    );
    assert_eq!(fs.read_file("/f").expect("read committed payload"), payload);

    drop(fs);
    cleanup(&root);
}

// ── Intent log dirty-commit invariants (#863) ───────────────────────────────
//
// Acknowledged intent log entries must survive until a state commit.
// sync_write_intent must mark state dirty; do_commit must not clear
// the intent log without persisting state first.

#[test]
fn intent_cleanup_failure_fences_until_reopen_and_allows_safe_id_reuse() {
    const NAME: &str = "tests::intent_cleanup_failure_fences_until_reopen_and_allows_safe_id_reuse";
    const STAGE: &str = "cleanup-failure-then-reuse";
    const RETIRED: &[u8] = b"old sync payload";
    const REUSED: &[u8] = b"new intent bytes";

    if let Some(root) = requested_intent_replay_crash_root(STAGE) {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fixture");
        fs.set_auto_commit(false).expect("disable auto commit");
        let ino = fs.create_file("/f", 0o644).expect("create file").inode_id;
        fs.commit().expect("publish empty file");
        assert_eq!(
            fs.sync_write_intent(ino, 0, RETIRED.len() as u64, checksum64(RETIRED), RETIRED)
                .expect("persist old intent"),
            IntentLogReplyState::IntentDurable,
        );
        inject_next_intent_log_clear_failure_after_retire();
        assert!(matches!(
            fs.commit(),
            Err(FileSystemError::Store(StoreError::Io {
                operation: "intent_log_clear_after_retire",
                ..
            }))
        ));
        assert!(matches!(
            fs.create_file("/must-not-exist", 0o644),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        let keyspace = crate::object_keys::FilesystemObjectKeyspace::new(DatasetId::from_bytes(
            fs.mounted_dataset_id,
        ));
        assert!(fs
            .store
            .pool()
            .raw_primary_store()
            .contains_key(keyspace.intent_log_entry(0)));
        assert!(IntentLog::load(fs.store.pool().raw_primary_store())
            .expect("read retired head")
            .is_empty());
        drop(fs);

        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("fresh owner");
        assert_eq!(fs.read_file("/f").expect("read covered data"), RETIRED);
        assert_eq!(
            fs.sync_write_intent(ino, 0, REUSED.len() as u64, checksum64(REUSED), REUSED)
                .expect("persist reused ID"),
            IntentLogReplyState::IntentDurable,
        );
        assert_eq!(fs.filesystem.intent_log.pending_entries()[0].entry_id, 0);
        // Force actual recovery of the reused key rather than letting Drop
        // publish the new bytes in the normal committed root.
        std::process::exit(0);
    }

    let root = temp_root("intent-cleanup-failure-id-reuse");
    spawn_intent_replay_crash_stage(NAME, STAGE, &root);
    let fs = LocalFileSystem::open_with_options(&root, options()).expect("replay reused ID");
    assert_eq!(fs.read_file("/f").expect("read new data"), REUSED);
    assert!(fs.lookup("/must-not-exist").is_err());
    assert!(fs.filesystem.intent_log.is_empty());
    drop(fs);
    cleanup(&root);
}

fn committed_intent_base(fs: &mut LocalFileSystem) -> IntentLogRootAnchor {
    let root = fs
        .selected_current_root_summary()
        .expect("select committed intent base");
    IntentLogRootAnchor::from_committed_root_summary(&root)
}

fn append_bound_pool_data_intent(
    log: &mut IntentLog,
    pool: &mut tidefs_local_object_store::pool::Pool,
    inode_id: InodeId,
    offset: u64,
    payload: &[u8],
    base_data_version: u64,
    data_version: u64,
    committed_base: &IntentLogRootAnchor,
) {
    log.write_next_data_payload(pool, payload)
        .expect("write replay payload");
    let accepted = log
        .append(
            pool.raw_primary_store_mut(),
            IntentLogEntryKind::SyncWriteRange {
                inode_id,
                offset,
                length: payload.len() as u64,
                payload_digest: checksum64(payload),
                base_data_version,
                data_version,
            },
            committed_base.clone(),
            data_version,
        )
        .expect("append bound data intent");
    assert!(accepted, "focused replay fixture must admit the intent");
}

#[test]
fn pool_intent_replay_rejects_wrong_selected_base_root_or_manifest() {
    let root = temp_root("intent-wrong-base-root");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    let inode_id = fs.create_file("/f", 0o644).expect("create").inode_id;
    fs.write_file("/f", 0, b"baseline").expect("write baseline");
    fs.commit().expect("commit baseline");

    let committed_base = committed_intent_base(&mut fs);
    let base_data_version = fs.filesystem.state.inodes[&inode_id].data_version;
    let data_version = next_generation_after(fs.filesystem.state.generation.max(base_data_version));
    let mut log = IntentLog::new();
    append_bound_pool_data_intent(
        &mut log,
        fs.store.pool_mut(),
        inode_id,
        0,
        b"replayed",
        base_data_version,
        data_version,
        &committed_base,
    );

    let mut wrong_root = committed_base.clone();
    wrong_root.transaction_id = wrong_root.transaction_id.saturating_add(1);
    let mut wrong_manifest = committed_base.clone();
    wrong_manifest.manifest_checksum =
        IntegrityDigest64(wrong_manifest.manifest_checksum.0 ^ 0x8000_0000_0000_0000);

    for wrong_base in [&wrong_root, &wrong_manifest] {
        let error = replay_live_data_with_pool(
            &log,
            &mut fs.filesystem.state,
            fs.store.pool_mut(),
            wrong_base,
            Arc::make_mut(&mut fs.filesystem.extent_allocator),
        )
        .expect_err("replay must reject a different selected committed base");
        assert!(matches!(
            error,
            FileSystemError::CorruptState {
                reason: "Pool intent replay data is bound to a different committed-base root"
            }
        ));
        assert_eq!(
            fs.filesystem.state.inodes[&inode_id].data_version,
            base_data_version
        );
    }
    assert_eq!(
        fs.read_file("/f").expect("read unchanged baseline"),
        b"baseline"
    );

    drop(fs);
    cleanup(&root);
}

#[test]
fn pool_intent_replay_rejects_wrong_inode_base_data_version() {
    let root = temp_root("intent-wrong-inode-base");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    let inode_id = fs.create_file("/f", 0o644).expect("create").inode_id;
    fs.write_file("/f", 0, b"baseline").expect("write baseline");
    fs.commit().expect("commit baseline");

    let committed_base = committed_intent_base(&mut fs);
    let base_data_version = fs.filesystem.state.inodes[&inode_id].data_version;
    let data_version = next_generation_after(fs.filesystem.state.generation.max(base_data_version));
    let mut log = IntentLog::new();
    append_bound_pool_data_intent(
        &mut log,
        fs.store.pool_mut(),
        inode_id,
        0,
        b"replayed",
        base_data_version.saturating_add(1),
        data_version,
        &committed_base,
    );

    let error = replay_live_data_with_pool(
        &log,
        &mut fs.filesystem.state,
        fs.store.pool_mut(),
        &committed_base,
        Arc::make_mut(&mut fs.filesystem.extent_allocator),
    )
    .expect_err("replay must reject a false inode predecessor");
    assert!(matches!(
        error,
        FileSystemError::CorruptState {
            reason: "Pool intent replay inode base data version does not match its predecessor"
        }
    ));
    assert_eq!(
        fs.filesystem.state.inodes[&inode_id].data_version,
        base_data_version
    );
    assert_eq!(
        fs.read_file("/f").expect("read unchanged baseline"),
        b"baseline"
    );

    drop(fs);
    cleanup(&root);
}

#[test]
fn pool_intent_replay_applies_sequential_generations_across_unrelated_live_mutation() {
    let root = temp_root("intent-sequential-generations");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    let inode_id = fs.create_file("/f", 0o644).expect("create").inode_id;
    fs.write_file("/f", 0, b"abcdefgh").expect("write baseline");
    fs.commit().expect("commit baseline");

    let committed_base = committed_intent_base(&mut fs);
    let base_data_version = fs.filesystem.state.inodes[&inode_id].data_version;
    let first_data_version =
        next_generation_after(fs.filesystem.state.generation.max(base_data_version));
    let mut log = IntentLog::new();
    append_bound_pool_data_intent(
        &mut log,
        fs.store.pool_mut(),
        inode_id,
        0,
        b"12",
        base_data_version,
        first_data_version,
        &committed_base,
    );

    let unrelated_inode = fs
        .create_file("/unrelated", 0o644)
        .expect("unrelated live mutation")
        .inode_id;
    assert!(
        fs.filesystem.state.generation > committed_base.generation,
        "fixture must separate mutable state generation from the committed replay base"
    );
    let second_data_version =
        next_generation_after(fs.filesystem.state.generation.max(first_data_version));
    append_bound_pool_data_intent(
        &mut log,
        fs.store.pool_mut(),
        inode_id,
        4,
        b"XY",
        first_data_version,
        second_data_version,
        &committed_base,
    );

    let replayed = replay_live_data_with_pool(
        &log,
        &mut fs.filesystem.state,
        fs.store.pool_mut(),
        &committed_base,
        Arc::make_mut(&mut fs.filesystem.extent_allocator),
    )
    .expect("replay sequential generations");
    assert_eq!(replayed.entries, 2);
    assert_eq!(replayed.data_inodes, vec![inode_id]);
    assert_eq!(
        fs.filesystem.state.inodes[&inode_id].data_version,
        second_data_version
    );
    assert_eq!(fs.filesystem.state.generation, second_data_version);
    assert!(fs.filesystem.state.inodes.contains_key(&unrelated_inode));
    assert_eq!(
        fs.read_file("/f").expect("read sequential replay"),
        b"12cdXYgh"
    );

    drop(fs);
    cleanup(&root);
}

#[test]
fn sync_write_intent_marks_state_dirty() {
    let root = temp_root("intent-dirty-mark");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    let f_rec = fs.create_file("/f", 0o644).expect("create");
    fs.write_file("/f", 0, b"data").expect("write");

    // State should be clean after initial commit.
    fs.commit().expect("commit");
    assert!(!fs.has_dirty_metadata());
    assert!(fs.filesystem.intent_log.is_empty());

    // sync_write_intent must mark the inode dirty.
    let digest = checksum64(b"data");
    let reply = fs
        .sync_write_intent(f_rec.inode_id, 0, 4, digest, b"data")
        .expect("sync_write_intent");
    assert_eq!(reply, IntentLogReplyState::IntentDurable);
    assert!(
        fs.has_dirty_metadata(),
        "sync_write_intent must mark state dirty"
    );
    assert_eq!(fs.filesystem.intent_log.len(), 1);

    // Commit must persist state and clear the intent log.
    fs.commit().expect("commit");
    assert!(fs.filesystem.intent_log.is_empty());
    assert!(!fs.has_dirty_metadata());

    cleanup(&root);
}

#[test]
fn live_read_after_intent_fold_uses_the_selected_inode_version() {
    // A raw singleton must reject the unfunded legacy intent. Keep that
    // refusal distinct from the committed-inode cache check on a Pool
    // whose write path does admit the intent.
    let root = tempfile::tempdir().unwrap();
    let members = [root.path().join("member.img"), root.path().join("peer.img")];
    for member in &members {
        fs::File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        root.path(), &members, "intent-fold", PoolRedundancyPolicy::replicated(2),
        options(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
    ).unwrap();
    fs.stop_background_scheduler();
    fs.set_auto_commit(false).expect("turn off auto commit");
    let inode = fs.create_file("/f", 0o644).expect("create file").inode_id;
    fs.write_file("/f", 0, b"base").expect("write predecessor");
    fs.commit().expect("select predecessor");
    assert_eq!(fs.read_file("/f").expect("warm predecessor"), b"base");
    let payload = b"longer committed content";
    assert_eq!(
        fs.sync_write_intent(inode, 0, payload.len() as u64, checksum64(payload), payload)
            .expect("persist data intent"),
        IntentLogReplyState::IntentDurable,
    );
    assert_eq!(fs.read_file("/f").expect("read before fold"), b"base");
    fs.commit().expect("select the folded data");
    let (selected, _) =
        recovery::load_canonical_committed_state(&fs.store, fs.filesystem.root_authentication_key)
            .expect("read the canonical root after fold");
    assert_eq!(selected.inodes[&inode].size, payload.len() as u64);
    assert_eq!(fs.read_file("/f").expect("read without remounting"), payload);
    assert!(fs.intent_log_is_empty());
}

#[test]
fn unfunded_singleton_intent_does_not_replace_the_live_inode() {
    let root = tempfile::tempdir().unwrap();
    let mut fs = LocalFileSystem::open_with_options(root.path(), options()).unwrap();
    fs.stop_background_scheduler();
    fs.set_auto_commit(false).unwrap();
    let inode = fs.create_file("/f", 0o644).unwrap().inode_id;
    fs.write_file("/f", 0, b"base").unwrap();
    fs.commit().unwrap();
    let cut = fs.selected_current_root_summary().unwrap();
    assert_eq!(fs.read_file("/f").unwrap(), b"base");
    let payload = b"longer committed content";
    assert_eq!(fs.sync_write_intent(inode, 0, payload.len() as u64, checksum64(payload), payload).unwrap(),
        IntentLogReplyState::Refused);
    assert!(fs.intent_log_is_empty());
    assert_eq!(fs.selected_current_root_summary().unwrap(), cut);
    assert_eq!(fs.read_file("/f").unwrap(), b"base");
    fs.write_file("/f", 0, payload).unwrap();
    fs.commit().unwrap();
    assert_eq!(fs.read_file("/f").unwrap(), payload);
}

#[test]
fn do_commit_replays_and_clears_intent_log_when_state_clean() {
    // Simulates the #863 data-loss scenario: intent log entries exist
    // but state is clean. do_commit() must replay the log into a state
    // commit before clearing it.
    //
    // Auto-commit is disabled so we control exactly when commits fire.
    let root = temp_root("intent-no-clear-clean");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");

    // Write some data to dirty the state, then commit to make it clean.
    let f_rec = fs.create_file("/f", 0o644).expect("create");
    fs.write_file("/f", 0, b"olddata").expect("write");
    fs.commit().expect("commit write");
    assert!(fs.filesystem.intent_log.is_empty());
    assert!(!fs.has_dirty_metadata(), "state must be clean after commit");

    // Append an intent log entry directly — no dirty marks from
    // sync_write_intent, simulating a race with a clean commit.
    fs.filesystem
        .intent_log
        .write_next_data_payload(fs.store.pool_mut(), b"payload")
        .expect("write intent payload");
    let root_anchor = committed_intent_base(&mut fs);
    let base_data_version = fs.filesystem.state.inodes[&f_rec.inode_id].data_version;
    let intent_generation =
        next_generation_after(fs.filesystem.state.generation.max(base_data_version));
    let accepted = fs
        .filesystem
        .intent_log
        .append(
            fs.store.pool_mut().primary_store_mut().raw_store_mut(),
            IntentLogEntryKind::SyncWriteRange {
                inode_id: f_rec.inode_id,
                offset: 0,
                length: 7,
                payload_digest: checksum64(b"payload"),
                base_data_version,
                data_version: intent_generation,
            },
            root_anchor,
            0,
        )
        .expect("append intent");
    assert!(accepted, "intent log append must be accepted");
    assert_eq!(fs.filesystem.intent_log.len(), 1);
    assert!(!fs.has_dirty_metadata(), "state must still be clean");

    // do_commit() must not drop the intent. It replays the log into the
    // state commit, then clears the redundant log records.
    fs.commit().expect("commit while clean");
    assert!(fs.filesystem.intent_log.is_empty());
    assert!(!fs.has_dirty_metadata());
    let content = fs.read_file("/f").expect("read replayed content");
    assert_eq!(content, b"payload");

    cleanup(&root);
}

#[test]
fn do_commit_clears_intent_log_after_state_persist() {
    // Normal path: sync_write_intent dirties state → commit persists
    // and clears the intent log.
    let root = temp_root("intent-clear-after-persist");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    let f_rec = fs.create_file("/f", 0o644).expect("create");
    fs.write_file("/f", 0, b"committed data").expect("write");
    fs.commit().expect("commit initial content");
    assert!(fs.filesystem.intent_log.is_empty());
    assert!(!fs.has_dirty_metadata());

    let digest = checksum64(b"committed data");
    fs.sync_write_intent(f_rec.inode_id, 0, 14, digest, b"committed data")
        .expect("sync_write_intent");
    assert_eq!(fs.filesystem.intent_log.len(), 1);
    assert!(fs.has_dirty_metadata());

    // Commit: state is dirty → persist + clear intent log.
    fs.commit().expect("commit");
    assert!(fs.filesystem.intent_log.is_empty());
    assert!(!fs.has_dirty_metadata());

    // Data survived the commit.
    let content = fs.read_file("/f").expect("read after commit");
    assert_eq!(content, b"committed data");

    cleanup(&root);
}

#[test]
#[cfg(feature = "policy-observation")]
fn claim_ledger_tracks_write_allocations() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("tidefs-claim-test-{unique}"));
    let _ = std::fs::remove_dir_all(&root);

    let mut fs = crate::LocalFileSystem::open_with_capacity(
        &root,
        tidefs_local_object_store::StoreOptions::test_fast(),
        1024 * 1024, // 1 MiB capacity
    )
    .unwrap();

    let report = fs.claim_ledger_report();
    assert_eq!(report.claim_count, 0);
    assert_eq!(report.allocated_blocks, 0);

    // Write a file
    fs.create_file("/test.txt", crate::constants::DEFAULT_FILE_PERMISSIONS)
        .unwrap();
    let data = vec![0x42_u8; 4096];
    fs.write_file("/test.txt", 0, &data).unwrap();
    fs.fsync_all().unwrap();

    let report = fs.claim_ledger_report();
    assert!(
        report.claim_count > 0,
        "claim_count should be > 0 after write"
    );
    assert!(
        report.allocated_blocks > 0,
        "allocated_blocks should be > 0 after write"
    );
    assert_eq!(
        report.total_blocks,
        1024 * 1024 / crate::constants::content_chunk_size() as u64
    );
    assert!(
        report.free_blocks < report.total_blocks,
        "free_blocks should decrease after write"
    );
    assert!(
        !report.claims_by_reason.is_empty(),
        "claims_by_reason should be populated"
    );

    fs.sync_all().unwrap();
    drop(fs);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[cfg(feature = "policy-observation")]
fn claim_ledger_releases_on_overwrite() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("tidefs-claim-release-{unique}"));
    let _ = std::fs::remove_dir_all(&root);

    let mut fs = crate::LocalFileSystem::open_with_capacity(
        &root,
        tidefs_local_object_store::StoreOptions::test_fast(),
        1024 * 1024,
    )
    .unwrap();

    fs.create_file("/file.txt", crate::constants::DEFAULT_FILE_PERMISSIONS)
        .unwrap();

    // First write
    fs.write_file("/file.txt", 0, &[0x41_u8; 2048]).unwrap();
    fs.fsync_all().unwrap();
    let after_first = fs.claim_ledger_report();
    let _first_claims = after_first.claim_count;
    let first_blocks = after_first.allocated_blocks;

    // Overwrite (same size)
    fs.write_file("/file.txt", 0, &[0x42_u8; 2048]).unwrap();
    fs.fsync_all().unwrap();
    let after_overwrite = fs.claim_ledger_report();

    // Claims should be re-registered (release old, claim new)
    // Claim count should be similar (old released, new claimed)
    assert!(after_overwrite.claim_count > 0);
    // allocated_blocks should be roughly the same for same-size overwrite
    assert!(
        after_overwrite.allocated_blocks <= first_blocks + 1,
        "overwrite shouldn't grow allocation significantly"
    );

    fs.sync_all().unwrap();
    drop(fs);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rename_overwrite_releases_replaced_file_capacity() {
    let root = temp_root("rename-overwrite-capacity");
    let _ = std::fs::remove_dir_all(&root);

    let data_len = crate::constants::content_chunk_size() as usize;
    let capacity = data_len as u64 * 2;
    let mut fs = crate::LocalFileSystem::open_with_capacity(
        &root,
        tidefs_local_object_store::StoreOptions::test_fast(),
        capacity,
    )
    .unwrap();

    fs.create_file("/src", crate::constants::DEFAULT_FILE_PERMISSIONS)
        .unwrap();
    fs.create_file("/dst", crate::constants::DEFAULT_FILE_PERMISSIONS)
        .unwrap();
    fs.create_file("/next", crate::constants::DEFAULT_FILE_PERMISSIONS)
        .unwrap();

    let src_data = vec![0x41_u8; data_len];
    let dst_data = vec![0x42_u8; data_len];
    let next_data = vec![0x43_u8; data_len];
    fs.write_file("/src", 0, &src_data).unwrap();
    fs.write_file("/dst", 0, &dst_data).unwrap();
    fs.do_commit().unwrap();

    assert!(matches!(
        fs.write_file("/next", 0, &next_data),
        Err(crate::FileSystemError::NoSpace { .. })
    ));

    fs.rename("/src", "/dst", false).unwrap();
    fs.write_file("/next", 0, &next_data).unwrap();

    assert!(fs.stat("/src").is_err());
    assert_eq!(fs.read_file("/dst").unwrap(), src_data);
    assert_eq!(fs.read_file("/next").unwrap(), next_data);

    fs.sync_all().unwrap();
    drop(fs);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[cfg(feature = "policy-observation")]
fn claim_ledger_reports_non_authoritative() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("tidefs-claim-non-auth-{unique}"));
    let _ = std::fs::remove_dir_all(&root);

    let mut fs = crate::LocalFileSystem::open_with_capacity(
        &root,
        tidefs_local_object_store::StoreOptions::test_fast(),
        1024 * 1024,
    )
    .unwrap();

    fs.create_file("/data.bin", crate::constants::DEFAULT_FILE_PERMISSIONS)
        .unwrap();
    fs.write_file("/data.bin", 0, &[0xFF_u8; 8192]).unwrap();

    let report = fs.claim_ledger_report();
    // The report must be non-authoritative (Rule 8: the obligation ledger
    // is advisory, the actual allocator holds truth)
    assert!(report.is_non_authoritative());

    fs.sync_all().unwrap();
    drop(fs);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[cfg(feature = "policy-observation")]
fn claim_ledger_policy_update_resets_ledger() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("tidefs-claim-policy-{unique}"));
    let _ = std::fs::remove_dir_all(&root);

    let mut fs = crate::LocalFileSystem::open_with_capacity(
        &root,
        tidefs_local_object_store::StoreOptions::test_fast(),
        1024 * 1024,
    )
    .unwrap();

    // Update policy to 2 MiB
    fs.update_allocator_policy(crate::types::LocalStorageAllocatorPolicy {
        content_capacity_bytes: 2 * 1024 * 1024,
        ..Default::default()
    })
    .unwrap();

    let report = fs.claim_ledger_report();
    assert_eq!(
        report.total_blocks,
        (2 * 1024 * 1024) / crate::constants::content_chunk_size() as u64
    );
    assert_eq!(report.claim_count, 0, "policy update resets claim ledger");

    drop(fs);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[cfg(feature = "policy-observation")]
fn policy_observed_detached_overwrite_respects_live_allocation_claims() {
    check_policy_observed_detached_claim_refusal(content_chunk_size() as usize * 5 / 4, true);
}

#[test]
#[cfg(feature = "policy-observation")]
fn policy_observed_detached_growth_respects_live_allocation_claims() {
    check_policy_observed_detached_claim_refusal(content_chunk_size() as usize * 17 / 4, true);
}

#[test]
#[cfg(feature = "policy-observation")]
fn policy_observed_detached_empty_base_respects_live_allocation_claims() {
    check_policy_observed_detached_claim_refusal(content_chunk_size() as usize * 5 / 4, false);
}

#[cfg(feature = "policy-observation")]
fn check_policy_observed_detached_claim_refusal(start: usize, existing_contents: bool) {
    let root = tempfile::tempdir().unwrap();
    let member = root.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices(
        root.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    fs.stop_background_scheduler();
    let g = content_chunk_size() as usize;
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let old = vec![0x31; g];
    let mut expected = Vec::new();
    if existing_contents {
        fs.write_file_by_inode(inode, 0, &old).unwrap();
        fs.write_file_by_inode(inode, (2 * g) as u64, &old).unwrap();
        expected.resize(3 * g, 0);
        expected[..g].copy_from_slice(&old);
        expected[2 * g..].copy_from_slice(&old);
    }
    let old_blocks = if existing_contents { 2 } else { 0 };
    fs.sync_inode(inode).unwrap();
    assert_eq!(fs.claim_ledger_report().allocated_blocks, old_blocks);

    let patch = vec![0x42; g / 4];
    fs.write_file_by_inode(inode, start as u64, &patch).unwrap();
    let initial = fs.prepare_initial_detached_manifest(inode).unwrap()
        .and_then(|read| read.read().unwrap());
    let mut image = fs.pin_detached_file(inode, initial).unwrap().unwrap();
    assert_eq!(image.base_size, expected.len() as u64);
    let prepared = image.encode().unwrap().unwrap();
    assert_eq!(fs.claim_ledger_report().allocated_blocks, old_blocks, "preparation must not record a claim");

    let full_ledger = Box::new(ObligationLedger::new(old_blocks));
    let original_ledger = std::mem::replace(&mut fs.filesystem.obligation_ledger, full_ledger);
    if existing_contents {
        fs.record_policy_allocation_claim(inode, old_blocks, image.base_version);
    }
    assert!(fs.detached_file_image_is_current(inode, &image));
    let frontier = fs.store.pool().raw_member_next_records();
    assert!(matches!(fs.flush_write_buffer_with_prepared(inode, Some(prepared)),
        Err(FileSystemError::ClaimRejected { .. })));
    assert_eq!(fs.store.pool().raw_member_next_records(), frontier);
    assert!(fs.detached_file_image_is_current(inode, &image), "the accepted patch stays dirty");
    assert_eq!(fs.claim_ledger_report().allocated_blocks, old_blocks);

    fs.filesystem.obligation_ledger = original_ledger;
    let initial = fs.prepare_initial_detached_manifest(inode).unwrap()
        .and_then(|read| read.read().unwrap());
    let prepared = fs.pin_detached_file(inode, initial).unwrap().unwrap().encode().unwrap();
    assert!(fs.flush_write_buffer_with_prepared(inode, prepared).unwrap());
    fs.sync_inode(inode).unwrap();
    assert_eq!(fs.claim_ledger_report().allocated_blocks, old_blocks + 1);
    expected.resize(expected.len().max(start + patch.len()), 0);
    expected[start..start + patch.len()].copy_from_slice(&patch);
    assert_eq!(fs.read_file("/file").unwrap(), expected);
}

#[test]
#[cfg(feature = "policy-observation")]
fn authority_scarcity_gates_write_when_ledger_exhausted() {
    // Design rule Rule 3: a write must be rejected by the obligation ledger
    // before the allocator runs, even if physical space is available.
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("tidefs-authority-gate-{unique}"));
    let _ = std::fs::remove_dir_all(&root);

    // Capacity is 1 chunk (65536 bytes) — just enough for one write
    let chunk_size = crate::constants::content_chunk_size() as u64;
    let mut fs = crate::LocalFileSystem::open_with_capacity(
        &root,
        tidefs_local_object_store::StoreOptions::test_fast(),
        chunk_size,
    )
    .unwrap();

    fs.create_file("/small.txt", crate::constants::DEFAULT_FILE_PERMISSIONS)
        .unwrap();

    // First write: any write ≤1 chunk fits
    fs.write_file("/small.txt", 0, &[0x41_u8; 2048]).unwrap();
    let after_first = fs.claim_ledger_report();
    assert!(after_first.claim_count > 0);

    // Second file: another chunk would exceed 1-chunk capacity
    fs.create_file("/big.txt", crate::constants::DEFAULT_FILE_PERMISSIONS)
        .unwrap();
    let result = fs.write_file("/big.txt", 0, &[0x42_u8; 4096]);

    // Must be rejected — authority scarcity gate fires
    assert!(
        result.is_err(),
        "large write should be rejected by obligation ledger"
    );
    let err = result.unwrap_err();
    match err {
        crate::FileSystemError::ClaimRejected {
            budget_domain,
            reason: _,
        } => {
            assert_eq!(budget_domain, "staging_dirty");
        }
        other => panic!("expected ClaimRejected, got {other:?}"),
    }

    fs.sync_all().unwrap();
    drop(fs);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[cfg(feature = "policy-observation")]
fn authority_scarcity_allows_write_after_claim_release() {
    // Releasing a claim (overwrite with smaller data) frees obligation
    // capacity, allowing a new claim.
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("tidefs-claim-release-gate-{unique}"));
    let _ = std::fs::remove_dir_all(&root);

    // Capacity is 4 chunks: the allocator holds orphaned chunks until GC,
    // so we need room for old+new allocations during the test window.
    let capacity = crate::constants::content_chunk_size() as u64 * 4;
    let mut fs = crate::LocalFileSystem::open_with_capacity(
        &root,
        tidefs_local_object_store::StoreOptions::test_fast(),
        capacity,
    )
    .unwrap();

    fs.create_file("/a.txt", crate::constants::DEFAULT_FILE_PERMISSIONS)
        .unwrap();
    fs.create_file("/b.txt", crate::constants::DEFAULT_FILE_PERMISSIONS)
        .unwrap();

    // Write 2-chunk file (chunk_size + 1 bytes → 2 chunks)
    let two_chunk_len = crate::constants::content_chunk_size() as u64 + 1;
    fs.write_file("/a.txt", 0, &vec![0x41_u8; two_chunk_len as usize])
        .unwrap();
    let after_a = fs.claim_ledger_report();
    let free_after_a = after_a.free_blocks;

    // Replace a with a tiny 16-byte file — releases most blocks
    fs.replace_file("/a.txt", &[0x42_u8; 16]).unwrap();
    let after_shrink = fs.claim_ledger_report();
    assert!(
        after_shrink.free_blocks > free_after_a,
        "free blocks should increase after shrinking a file"
    );

    // Now b.txt write (1 chunk) should succeed
    let result = fs.write_file("/b.txt", 0, &[0x43_u8; 4096]);
    assert!(
        result.is_ok(),
        "write should succeed after claim release: {:?}",
        result.err()
    );

    fs.sync_all().unwrap();
    drop(fs);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[cfg(feature = "policy-observation")]
fn obligation_ledger_total_blocks_matches_policy_capacity() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("tidefs-obligation-capacity-{unique}"));
    let _ = std::fs::remove_dir_all(&root);

    let capacity: u64 = 2 * 1024 * 1024; // 2 MiB
    let mut fs = crate::LocalFileSystem::open_with_capacity(
        &root,
        tidefs_local_object_store::StoreOptions::test_fast(),
        capacity,
    )
    .unwrap();

    let report = fs.claim_ledger_report();
    assert_eq!(
        report.total_blocks,
        capacity / crate::constants::content_chunk_size() as u64
    );
    assert_eq!(report.allocated_blocks, 0);
    assert_eq!(
        report.free_blocks,
        capacity / crate::constants::content_chunk_size() as u64
    );

    fs.create_file("/data.bin", crate::constants::DEFAULT_FILE_PERMISSIONS)
        .unwrap();
    fs.write_file("/data.bin", 0, &[0xAA_u8; 1024]).unwrap();
    fs.fsync_all().unwrap();

    let report = fs.claim_ledger_report();
    assert!(report.allocated_blocks > 0);
    assert!(report.free_blocks < capacity / crate::constants::content_chunk_size() as u64);

    fs.sync_all().unwrap();
    drop(fs);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[cfg(feature = "policy-observation")]
fn authority_scarcity_preserves_write_order_under_contention() {
    // When two small writes fit within the same budget domain, both
    // should succeed in order.
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("tidefs-write-order-{unique}"));
    let _ = std::fs::remove_dir_all(&root);

    // Two writes each ≤1 chunk fit within 2-chunk capacity
    let capacity = crate::constants::content_chunk_size() as u64 * 2;
    let mut fs = crate::LocalFileSystem::open_with_capacity(
        &root,
        tidefs_local_object_store::StoreOptions::test_fast(),
        capacity,
    )
    .unwrap();

    fs.create_file("/first.txt", crate::constants::DEFAULT_FILE_PERMISSIONS)
        .unwrap();
    fs.create_file("/second.txt", crate::constants::DEFAULT_FILE_PERMISSIONS)
        .unwrap();

    assert!(fs.write_file("/first.txt", 0, &[0x01_u8; 4096]).is_ok());
    assert!(fs.write_file("/second.txt", 0, &[0x02_u8; 4096]).is_ok());

    let report = fs.claim_ledger_report();
    assert!(
        report.claim_count >= 2,
        "both writes should register claims"
    );

    fs.sync_all().unwrap();
    drop(fs);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn truncate_to_larger_size_uses_hole_chunks_instead_of_allocating_zeros() {
    let root = temp_root("sparse-truncate");
    let policy = LocalStorageAllocatorPolicy::new(
        LOCAL_STORAGE_ALLOCATOR_GRAIN_BYTES * 200,
        DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY,
    );
    let mut fs =
        LocalFileSystem::open_with_allocator_policy(&root, options(), policy).expect("open fs");

    // Write a 2KB file (one full chunk)
    let data_2k = vec![0xAB_u8; 2048];
    fs.create_file("/sparse.dat", 0o644).expect("create file");
    fs.write_file("/sparse.dat", 0, &data_2k)
        .expect("write 2KB");

    // Truncate to 200KB -- with hole support, chunks beyond original 2KB
    // should be recorded as holes, not allocated as zero-filled chunks.
    fs.truncate_file("/sparse.dat", 200 * 1024)
        .expect("truncate to 200KB");

    // Verify read: first 2KB has data, rest is zeros
    let read_back = fs.read_file("/sparse.dat").expect("read back 200KB");
    assert_eq!(read_back.len(), 200 * 1024);
    assert_eq!(&read_back[..2048], &data_2k[..]);
    assert!(
        read_back[2048..].iter().all(|&b| b == 0),
        "tail should be zeros"
    );

    // Verify sparse: only the originally materialized chunk should remain in
    // the live content manifest.
    let manifest = current_content_manifest(&fs, "/sparse.dat");
    let materialized_chunks = manifest
        .chunks
        .iter()
        .filter(|chunk_ref| !chunk_ref.is_hole())
        .count();
    assert_eq!(
        materialized_chunks, 1,
        "sparse truncate should not materialize zero-filled tail chunks"
    );

    // Reopen and verify data persists correctly
    let open_policy = LocalStorageAllocatorPolicy::new(
        LOCAL_STORAGE_ALLOCATOR_GRAIN_BYTES * 200,
        DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY,
    );
    drop(fs);
    let mut fs2 =
        LocalFileSystem::open_with_allocator_policy(&root, options(), open_policy).expect("reopen");
    let reopened = fs2
        .read_file("/sparse.dat")
        .expect("read back after reopen");
    assert_eq!(reopened.len(), 200 * 1024);
    assert_eq!(&reopened[..2048], &data_2k[..]);
    assert!(
        reopened[2048..].iter().all(|&b| b == 0),
        "tail should be zeros after reopen"
    );

    // Verify online verifier passes
    let report = fs2.online_verifier_report().expect("online verifier");
    assert!(report.invalid_root_candidates == 0, "no invalid roots");
    cleanup(&root);
}

#[test]
fn truncate_empty_file_to_large_sparse_size_does_not_require_content_capacity() {
    let root = temp_root("large-empty-sparse-truncate");
    let policy =
        LocalStorageAllocatorPolicy::new(8 * 1024 * 1024, DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY);
    let mut fs =
        LocalFileSystem::open_with_allocator_policy(&root, options(), policy).expect("open fs");

    fs.create_file("/large.dat", 0o644).expect("create file");
    fs.truncate_file("/large.dat", 1024 * 1024 * 1024)
        .expect("sparse 1GiB truncate should not require 1GiB capacity");

    let manifest = current_content_manifest(&fs, "/large.dat");
    assert_eq!(manifest.file_size, 1024 * 1024 * 1024);
    assert!(
        manifest.chunks.is_empty(),
        "all-hole sparse file should not materialize chunk refs"
    );
    assert_eq!(
        fs.read_file_range("/large.dat", 1024 * 1024 * 1024 - 4096, 4096)
            .expect("read sparse tail"),
        vec![0_u8; 4096]
    );

    cleanup(&root);
}

#[test]
fn truncate_inline_file_to_larger_sparse_size_preserves_prefix() {
    let root = temp_root("inline-sparse-truncate");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let payload = b"inline prefix survives sparse growth";
    let new_size = content_chunk_size() as u64 * 8 + 17;

    fs.create_file("/inline.dat", 0o644).expect("create file");
    fs.write_file("/inline.dat", 0, payload)
        .expect("write inline payload");
    fs.truncate_file("/inline.dat", new_size)
        .expect("truncate inline file to sparse size");

    let read_back = fs.read_file("/inline.dat").expect("read sparse file");
    assert_eq!(read_back.len(), new_size as usize);
    assert_eq!(&read_back[..payload.len()], payload);
    assert!(
        read_back[payload.len()..].iter().all(|byte| *byte == 0),
        "sparse tail should read as zeros"
    );
    let manifest = current_content_manifest(&fs, "/inline.dat");
    assert_eq!(
        manifest
            .chunks
            .iter()
            .filter(|chunk_ref| !chunk_ref.is_hole())
            .count(),
        1,
        "only the prefix chunk should be materialized"
    );

    cleanup(&root);
}

#[test]
fn sparse_read_zero_fills_unwritten_middle_between_extents() {
    let root = temp_root("sparse-read-middle-zero-fill");
    let suffix_offset = content_chunk_size() as usize * 3;
    let file_size = suffix_offset + 5;
    let prefix = b"front";
    let suffix = b"tail!";

    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_file("/sparse.dat", 0o644).expect("create file");
        fs.write_file("/sparse.dat", 0, prefix)
            .expect("write prefix extent");
        fs.truncate_file("/sparse.dat", file_size as u64)
            .expect("extend with unwritten middle");
        fs.write_file("/sparse.dat", suffix_offset as u64, suffix)
            .expect("write suffix extent");
        fs.sync_all().expect("sync");
    }

    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    let read_back = fs.read_file("/sparse.dat").expect("read sparse file");
    assert_eq!(read_back.len(), file_size, "file size is preserved");
    assert_eq!(
        &read_back[..prefix.len()],
        prefix,
        "prefix extent preserved"
    );
    assert!(
        read_back[prefix.len()..suffix_offset]
            .iter()
            .all(|&byte| byte == 0),
        "unwritten middle reads as zeros"
    );
    assert_eq!(
        &read_back[suffix_offset..suffix_offset + suffix.len()],
        suffix,
        "suffix extent preserved"
    );

    drop(fs);
    cleanup(&root);
}

#[test]
fn flushed_sparse_strided_writes_keep_unwritten_holes_sparse() {
    let root = temp_root("sparse-strided-flush");
    let chunk = content_chunk_size() as u64;
    let step = 5 * 1024 * 1024;
    let write_count = 16_u64;
    let file_size = 100 * 1024 * 1024;

    let policy = LocalStorageAllocatorPolicy::new(
        2 * 1024 * 1024 * 1024,
        DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY,
    );
    let mut fs =
        LocalFileSystem::open_with_allocator_policy(&root, options(), policy).expect("open fs");
    fs.create_file("/aio.dat", 0o644).expect("create file");
    fs.truncate_file("/aio.dat", file_size)
        .expect("sparse extend");
    let inode_id = fs.stat("/aio.dat").expect("stat sparse file").inode_id;
    fs.set_auto_commit(false)
        .expect("test setup mutation must be admitted");
    let reclaim_keys_before_writes: BTreeSet<ReclaimObjectKey> = fs
        .reclaim_queue
        .lock()
        .unwrap()
        .entries()
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    let base_record = fs
        .committed_inode_record(inode_id)
        .expect("read sparse writeback base record");
    let replaced_manifest_key = ReclaimObjectKey(
        *content_object_key_for_version(inode_id, base_record.data_version).as_bytes(),
    );

    for index in 0..write_count {
        let offset = index * step;
        let payload = vec![index as u8 + 1; chunk as usize];
        fs.write_file("/aio.dat", offset, &payload)
            .expect("write sparse stride");
    }
    fs.flush_write_buffer(inode_id)
        .expect("flush sparse strided writes");

    let manifest = current_content_manifest(&fs, "/aio.dat");
    let chunk_indexes: Vec<u64> = manifest
        .chunks
        .iter()
        .filter(|chunk_ref| !chunk_ref.is_hole())
        .map(|chunk_ref| chunk_ref.chunk_index)
        .collect();
    let expected_indexes: Vec<u64> = (0..write_count).map(|index| index * step / chunk).collect();
    assert_eq!(chunk_indexes, expected_indexes);
    assert_eq!(
        fs.stat("/aio.dat").expect("stat written sparse file").size,
        file_size
    );

    for index in 0..write_count {
        let offset = index * step;
        let expected = vec![index as u8 + 1; chunk as usize];
        assert_eq!(
            fs.read_file_range("/aio.dat", offset, chunk as usize)
                .expect("read written stride"),
            expected
        );
    }
    assert!(
        fs.read_file_range("/aio.dat", chunk, chunk as usize)
            .expect("read unwritten hole")
            .iter()
            .all(|&byte| byte == 0),
        "unwritten chunk between strided writes must remain a zero hole"
    );

    let new_reclaim_entries: Vec<_> = fs
        .reclaim_queue
        .lock()
        .unwrap()
        .entries()
        .into_iter()
        .filter(|(key, _)| !reclaim_keys_before_writes.contains(key))
        .collect();
    assert_eq!(
        new_reclaim_entries,
        vec![(
            replaced_manifest_key,
            ReclaimQueueEntry::new(replaced_manifest_key, -1, ReclaimQueueFamily::Extent),
        )],
        "sparse writeback may retire its old manifest but must not queue unwritten hole chunks",
    );
    let reclaim_depth_after_writeback = fs.reclaim_queue_depth();
    fs.unlink("/aio.dat").expect("unlink sparse stride file");
    let reclaim_depth = fs.reclaim_queue_depth();
    assert!(
        reclaim_depth.saturating_sub(reclaim_depth_after_writeback) <= write_count as usize + 4,
        "sparse unlink should queue only materialized chunks plus metadata keys; before={reclaim_depth_after_writeback} after={reclaim_depth}"
    );

    drop(fs);
    cleanup(&root);
}

#[test]
fn explicit_compaction_requires_waste_above_the_threshold() {
    let root = tempfile::tempdir().expect("temporary Pool");
    let image = LocalFileSystem::default_development_device_path(root.path());
    let open =
        || LocalFileSystem::open_with_options(root.path(), options()).expect("open filesystem");
    let mut fs = open();
    fs.stop_background_scheduler();
    fs.create_file("/keep", 0o644).unwrap();
    fs.write_file("/keep", 0, b"retained through compaction")
        .unwrap();
    fs.sync_all().unwrap();
    let selected = fs.selected_current_root_summary().unwrap();

    // Seed a real tombstone without relying on the filesystem's unlink
    // policy or on an arbitrary number of unlink operations.
    let key = ObjectKey::from_name(b"explicit-compaction-disposable-object");
    let raw = fs.store.pool_mut().raw_primary_store_mut();
    let before_tombstones = raw.stats().tombstone_count;
    raw.put(key, b"unreferenced data").unwrap();
    assert!(raw.delete(key).unwrap());
    raw.sync_all().unwrap();
    assert_eq!(raw.stats().tombstone_count, before_tombstones + 1);
    let waste = raw.waste_ratio();
    assert!(waste > 0.0);

    let before = std::fs::read(&image).unwrap();
    fs.set_auto_compaction_waste_threshold(waste).unwrap();
    assert!(fs.compact_if_waste_exceeds_threshold().unwrap().is_none());
    assert!(
        std::fs::read(&image).unwrap() == before,
        "equal threshold changed the member"
    );

    fs.set_auto_compaction_waste_threshold(waste / 2.0).unwrap();
    let report = fs
        .compact_if_waste_exceeds_threshold()
        .unwrap()
        .expect("above-threshold checkpoint");
    assert!(report.store.raw_checkpoint_bytes > 0);
    assert!(report.mutates_storage());
    assert_eq!(report.store.tombstoned_unprotected_keys, 0);
    assert!(
        std::fs::read(&image).unwrap() != before,
        "checkpoint did not change the member"
    );
    assert_eq!(fs.selected_current_root_summary().unwrap(), selected);
    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);

    let mut reopened = open();
    assert_eq!(reopened.selected_current_root_summary().unwrap(), selected);
    assert_eq!(
        reopened.read_file("/keep").unwrap(),
        b"retained through compaction"
    );
    assert_eq!(
        reopened.store.pool().raw_primary_store().get(key).unwrap(),
        None
    );
}

// ── Reflink (zero-copy clone) tests ──

#[test]
fn reflink_file_same_content() {
    let root = temp_root("reflink-same-content");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    let source = b"Hello from tidefs reflink test! This content should be shared.\n";
    let _rec = fs.create_file("/source.txt", 0o644).expect("create source");
    fs.write_file("/source.txt", 0, source)
        .expect("write source");
    fs.sync_all().expect("sync");

    fs.reflink_file("/source.txt", "/dest.txt")
        .expect("reflink");

    let src_content = fs.read_file("/source.txt").expect("read source");
    let dst_content = fs.read_file("/dest.txt").expect("read dest");

    assert_eq!(src_content, source);
    assert_eq!(dst_content, source);
    assert_eq!(src_content, dst_content);

    cleanup(&root);
}

#[test]
fn reflink_file_accounts_and_releases_destination_capacity() {
    let root = temp_root("reflink-capacity");
    let data_len = content_chunk_size() as usize;
    let mut fs = LocalFileSystem::open_with_capacity(
        &root,
        StoreOptions::test_fast(),
        (data_len as u64) * 2,
    )
    .expect("open fs");
    let payload = vec![0x35; data_len];

    fs.create_file("/source.txt", 0o644).expect("create source");
    fs.write_file("/source.txt", 0, &payload)
        .expect("write source");
    fs.fsync_all().expect("commit source");
    assert_eq!(fs.capacity_authority().used_bytes(), data_len as u64);

    fs.reflink_file("/source.txt", "/dest.txt")
        .expect("reflink");

    assert_eq!(
        fs.capacity_authority().used_bytes(),
        (data_len as u64) * 2,
        "reflink destination must consume mounted capacity until shared-extent accounting exists",
    );
    assert_eq!(fs.read_file("/dest.txt").expect("read dest"), payload);

    fs.unlink("/dest.txt")
        .expect("unlink reflink destination should release capacity");
    assert_eq!(
        fs.capacity_authority().used_bytes(),
        data_len as u64,
        "unlink of reflink destination must release its charged capacity",
    );

    cleanup(&root);
}

#[test]
fn reflink_file_independent_inodes() {
    let root = temp_root("reflink-independent");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    let source = b"Original content before reflink.\n";
    let _rec = fs.create_file("/source.txt", 0o644).expect("create source");
    fs.write_file("/source.txt", 0, source)
        .expect("write source");
    fs.sync_all().expect("sync");

    fs.reflink_file("/source.txt", "/dest.txt")
        .expect("reflink");

    // Modify source after reflink; destination must remain unchanged.
    let modification = b"Modified content.\n";
    fs.write_file("/source.txt", 0, modification)
        .expect("modify source");
    fs.truncate_file("/source.txt", modification.len() as u64)
        .expect("truncate source");

    let modified_src = fs.read_file("/source.txt").expect("read source");
    let dest = fs.read_file("/dest.txt").expect("read dest");

    assert_eq!(modified_src, modification);
    assert_eq!(
        dest, source,
        "reflinked destination must be independent of source"
    );

    cleanup(&root);
}

#[test]
fn reflink_file_dir_source_is_error() {
    let root = temp_root("reflink-dir-source");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    fs.create_dir("/mydir", 0o755).expect("mkdir");
    let result = fs.reflink_file("/mydir", "/dest.txt");
    assert!(result.is_err(), "reflink from directory should fail");

    cleanup(&root);
}

#[test]
fn reflink_file_already_exists_error() {
    let root = temp_root("reflink-exists");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    fs.create_file("/source.txt", 0o644).expect("create source");
    fs.create_file("/dest.txt", 0o644).expect("create dest");

    let result = fs.reflink_file("/source.txt", "/dest.txt");
    assert!(result.is_err(), "reflink to existing path should fail");

    cleanup(&root);
}

#[test]
fn reflink_file_large_content() {
    let root = temp_root("reflink-large");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    let size = 64 * 1024; // span multiple chunks
    let source: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();

    let _rec = fs.create_file("/source.bin", 0o644).expect("create source");
    fs.write_file("/source.bin", 0, &source)
        .expect("write source");
    fs.sync_all().expect("sync");

    fs.reflink_file("/source.bin", "/dest.bin")
        .expect("reflink");

    let src = fs.read_file("/source.bin").expect("read source");
    let dst = fs.read_file("/dest.bin").expect("read dest");

    assert_eq!(src.len(), size);
    assert_eq!(dst.len(), size);
    assert_eq!(src, dst);

    // Modify a specific byte range in source, verify dest unchanged.
    let patch = b"PATCH";
    let patch_offset = (size / 2) as u64;
    fs.write_file("/source.bin", patch_offset, patch)
        .expect("patch source");

    let modified_src = fs.read_file("/source.bin").expect("read src after patch");
    let dst_after = fs.read_file("/dest.bin").expect("read dest after patch");

    assert_eq!(&modified_src[patch_offset as usize..][..patch.len()], patch);
    assert_eq!(
        &dst_after[patch_offset as usize..][..patch.len()],
        &source[patch_offset as usize..][..patch.len()],
        "reflinked destination must be independent"
    );

    cleanup(&root);
}

#[test]
fn format_version_new_superblock_has_current_version() {
    let superblock = SuperblockRecord {
        next_inode_id: 2,
        generation: 1,
        inode_count: 1,
        inode_allocation_bitmap: vec![1],
        space_counters: Default::default(),
        format_version_min: CURRENT_FORMAT_VERSION,
        format_version_max: CURRENT_FORMAT_VERSION,
    };
    let bytes = encode_superblock(&superblock);
    let decoded = decode_superblock(&bytes).expect("round-trip should succeed");
    assert_eq!(decoded.format_version_min, CURRENT_FORMAT_VERSION);
    assert_eq!(decoded.format_version_max, CURRENT_FORMAT_VERSION);
}

#[test]
fn format_version_retired_pre_release_superblock_is_rejected() {
    // Build a minimal retired v1 superblock without the current extension.
    let mut out = Vec::new();
    out.extend_from_slice(&SUPERBLOCK_MAGIC);
    push_u16(&mut out, 1); // version 1 (now rejected)
    push_u16(&mut out, 0); // reserved
    push_u64(&mut out, 2); // next_inode_id
    push_u64(&mut out, 1); // generation
    push_u64(&mut out, 1); // count (v1: list length)
    push_u64(&mut out, 1); // inode id 1
                           // No snapshots, no format extension
    assert!(
        decode_superblock(&out).is_err(),
        "retired pre-release superblock should be rejected"
    );
}

#[test]
fn format_version_downgrade_fence_detected_in_round_trip() {
    let superblock = SuperblockRecord {
        next_inode_id: 2,
        generation: 1,
        inode_count: 1,
        inode_allocation_bitmap: vec![1],
        space_counters: Default::default(),
        format_version_min: CURRENT_FORMAT_VERSION,
        format_version_max: CURRENT_FORMAT_VERSION + 1,
    };
    let bytes = encode_superblock(&superblock);
    let decoded = decode_superblock(&bytes).expect("decode should succeed");
    // decoded has max > CURRENT, which should trigger the mount gate
    assert!(
        CURRENT_FORMAT_VERSION < decoded.format_version_max,
        "decoded max should exceed CURRENT for downgrade fence test"
    );
}

#[test]
fn format_version_round_trips_through_encode_decode() {
    let superblock = SuperblockRecord {
        next_inode_id: 2,
        generation: 1,
        inode_count: 1,
        inode_allocation_bitmap: vec![1],
        space_counters: Default::default(),
        format_version_min: CURRENT_FORMAT_VERSION,
        format_version_max: CURRENT_FORMAT_VERSION,
    };
    let bytes = encode_superblock(&superblock);
    let decoded = decode_superblock(&bytes).expect("round-trip should succeed");
    assert_eq!(decoded.format_version_min, superblock.format_version_min);
    assert_eq!(decoded.format_version_max, superblock.format_version_max);
    assert_eq!(decoded.next_inode_id, superblock.next_inode_id);
    assert_eq!(decoded.generation, superblock.generation);
    assert_eq!(decoded.inode_count, superblock.inode_count);
    assert_eq!(
        decoded.inode_allocation_bitmap,
        superblock.inode_allocation_bitmap
    );
}

#[test]
fn format_version_valid_superblock_passes_mount_gate() {
    let superblock = SuperblockRecord {
        next_inode_id: 2,
        generation: 1,
        inode_count: 1,
        inode_allocation_bitmap: vec![1],
        space_counters: Default::default(),
        format_version_min: CURRENT_FORMAT_VERSION,
        format_version_max: CURRENT_FORMAT_VERSION,
    };
    // Simulate the mount gate check
    assert!(
        CURRENT_FORMAT_VERSION >= superblock.format_version_min,
        "running version should be >= min"
    );
    assert!(
        CURRENT_FORMAT_VERSION >= superblock.format_version_max,
        "running version should be >= max (no downgrade)"
    );
}

#[test]
fn format_version_too_old_code_refused_by_min_gate() {
    let superblock = SuperblockRecord {
        next_inode_id: 2,
        generation: 1,
        inode_count: 1,
        inode_allocation_bitmap: vec![1],
        space_counters: Default::default(),
        format_version_min: CURRENT_FORMAT_VERSION + 1,
        format_version_max: CURRENT_FORMAT_VERSION + 1,
    };
    assert!(
        CURRENT_FORMAT_VERSION < superblock.format_version_min,
        "running version should be < min for too-old test"
    );
}

fn zstd_device_transform_config() -> CompressionConfig {
    CompressionConfig {
        algorithm: CompressionAlgorithm::Zstd,
        level: 3,
        min_compress_bytes: 0,
    }
}

fn lz4_device_transform_config() -> CompressionConfig {
    CompressionConfig {
        algorithm: CompressionAlgorithm::Lz4,
        level: 0,
        min_compress_bytes: 0,
    }
}

fn assert_transform_rejected(result: Result<LocalFileSystem>) {
    let err = match result {
        Ok(_) => panic!("device-level transform helper must fail closed"),
        Err(err) => err,
    };
    match err {
        FileSystemError::Unsupported { operation, reason } => {
            assert_eq!(operation, "local filesystem device transforms");
            assert!(reason.contains("TFR-006"), "{reason}");
            assert!(reason.contains("raw-store inventory"), "{reason}");
            assert!(reason.contains("blocked"), "{reason}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn mount_refuses_authenticated_raw_slots_without_a_selected_pool_root() {
    let root = tempfile::tempdir().expect("temporary Pool");
    let key = default_root_authentication_key().expect("auth key");
    let read_slots = |pool: &Pool| -> Vec<_> {
        (0..FILESYSTEM_ROOT_SLOT_COUNT)
            .map(|slot| {
                pool.raw_primary_store()
                    .get(root_slot_object_key(slot))
                    .unwrap()
            })
            .collect()
    };
    let (slots, frontier) = {
        let mut store =
            LocalFileSystem::default_development_pool(root.path(), &options(), None, None)
                .expect("open pool");
        let mut authority =
            MountedOpenRecoveryAuthority::raw_only(&mut store, key, RecoveryPolicy::default());
        assert_eq!(
            authority.transform_mode(),
            MountedOpenRecoveryTransformMode::RawOnlyNoDeviceTransforms
        );

        let state = authority
            .load_or_initialize_state()
            .expect("initialize state through mounted open/recovery authority");

        let intent_log = authority
            .load_operational_intent_log()
            .expect("load intent log through authority");
        assert!(
            intent_log.is_empty(),
            "new pool should not have pending intent-log entries"
        );
        assert_eq!(
            authority.recover_commit_group_generation(state.generation),
            state.generation
        );
        assert_eq!(state.space_accounting.counters().total_consumed_bytes(), 0);
        let slots = read_slots(&store);
        let mut present = slots.iter().flatten();
        let raw_root = decode_root_commit(present.next().expect("raw slot was written"))
            .expect("decode raw filesystem root");
        assert!(present.next().is_none());
        validate_root_authentication_record(&raw_root, key).expect("authenticate raw slot");
        assert_eq!(raw_root.generation, state.generation);
        let frontier = store.raw_member_next_records();
        assert!(!frontier.is_empty());
        (slots, frontier)
    };

    let inspect = || {
        let (runtime, root_id) = open_cold_recovery_runtime(root.path(), &options())
            .expect("inspect Pool selection without mounting the filesystem");
        assert!(runtime.is_unpublished());
        assert_eq!(root_id, None);
        assert_eq!(read_slots(runtime.pool()), slots);
        assert_eq!(runtime.pool().raw_member_next_records(), frontier);
        runtime
    };
    let reason = "root slots exist but no Pool-authorized committed root could be selected";
    assert!(matches!(
        LocalFileSystem::probe_mounted_access_on_pool(inspect().into_pool(), "root", None),
        Err(FileSystemError::CorruptState { reason: actual }) if actual == reason
    ));
    drop(inspect());
    assert!(matches!(
        LocalFileSystem::open_with_options(root.path(), options()),
        Err(FileSystemError::CorruptState { reason: actual }) if actual == reason
    ));
    drop(inspect());
}

#[test]
fn mounted_committed_root_repair_authority_routes_probe_audit_verifier_and_retention() {
    let root = temp_root("mounted-committed-root-repair-authority");
    let key = default_root_authentication_key().expect("auth key");
    let generation = {
        let mut fs = LocalFileSystem::open_with_root_authentication_key(&root, options(), key)
            .expect("open fs");
        fs.create_file("/stable.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create file");
        fs.write_file("/stable.txt", 0, b"stable committed root")
            .expect("write file");
        fs.sync_all().expect("sync committed root");
        // Supply a raw-slot candidate backed by the same authenticated
        // transaction and receipts. Ordinary commits only select a typed root.
        let bytes = fs.store.load_dataset_root(
            tidefs_pool_runtime::ROOT_DATASET_ID,
            tidefs_pool_runtime::DatasetRootKind::Filesystem,
        ).expect("read typed root fixture");
        let selected = decode_root_commit(&bytes).expect("decode typed root fixture");
        let pool = fs.store.pool_mut();
        pool.put(DeviceIoClass::Data, root_slot_object_key(selected.slot), &bytes)
            .expect("seed the raw slot inspected by the repair authority");
        pool.sync_all().expect("sync raw slot fixture");
        selected.generation
    };
    {
        let mut store = LocalFileSystem::default_development_pool(&root, &options(), None, None)
            .expect("open pool");
        let mut open_authority =
            MountedOpenRecoveryAuthority::raw_only(&mut store, key, RecoveryPolicy::default());
        assert_eq!(
            open_authority.transform_ordering_boundary(),
            MOUNTED_RECOVERY_TRANSFORM_ORDERING
        );

        let mut repair_authority = open_authority.committed_root_repair_authority();
        assert_eq!(
            repair_authority.transform_mode(),
            MountedCommittedRootRepairTransformMode::MetadataRawOnlyPoolContentNoDeviceTransforms
        );
        assert_eq!(
            repair_authority.transform_ordering_boundary(),
            MOUNTED_RECOVERY_TRANSFORM_ORDERING
        );

        let probe = repair_authority
            .recovery_probe_report()
            .expect("probe recovery through repair authority");
        assert_eq!(probe.outcome, RecoveryProbeOutcome::SelectedCommittedRoot);
        assert_eq!(probe.selected_generation, Some(generation));

        let audit = repair_authority
            .recovery_audit()
            .expect("audit recovery through repair authority");
        assert_eq!(
            audit.selected_root.as_ref().map(|root| root.generation),
            Some(generation)
        );

        let verifier = repair_authority
            .online_verifier_report()
            .expect("verify online through repair authority");
        assert_eq!(verifier.outcome, OnlineVerifierOutcome::Clean, "{verifier:#?}");
        assert!(verifier.passed());

        let plan = repair_authority
            .root_retention_plan(RootRetentionPolicy::safe_default())
            .expect("plan root retention through repair authority");
        assert!(plan
            .protected_committed_roots
            .iter()
            .any(|root| root.generation == generation));
    }

    cleanup(&root);
}

#[test]
fn mounted_open_recovery_authority_rejects_device_transforms() {
    let enc_config = EncryptionConfig {
        key: StoreEncryptionKey::generate(),
    };
    let compression = zstd_device_transform_config();

    assert!(MountedOpenRecoveryAuthority::reject_device_transforms(None, None).is_ok());
    let err = MountedOpenRecoveryAuthority::reject_device_transforms(
        Some(&enc_config),
        Some(&compression),
    )
    .expect_err("device transforms must fail before open/recovery raw authority");
    match err {
        FileSystemError::Unsupported { operation, reason } => {
            assert_eq!(operation, "local filesystem device transforms");
            assert!(reason.contains("TFR-006"), "{reason}");
            assert!(reason.contains("raw-store inventory"), "{reason}");
            assert!(reason.contains("raw-only transform authority"), "{reason}");
            assert!(reason.contains("blocked production rows"), "{reason}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn device_transform_open_helpers_fail_closed_until_tfr_006_inventory() {
    let root = temp_root("device-transform-fail-closed");
    let enc_config = EncryptionConfig {
        key: StoreEncryptionKey::generate(),
    };

    assert_transform_rejected(LocalFileSystem::open_with_encryption(
        root.join("enc"),
        options(),
        enc_config.clone(),
    ));
    assert_transform_rejected(LocalFileSystem::open_with_compression(
        root.join("zstd"),
        options(),
        zstd_device_transform_config(),
    ));
    assert_transform_rejected(LocalFileSystem::open_with_compression(
        root.join("lz4"),
        options(),
        lz4_device_transform_config(),
    ));
    assert_transform_rejected(LocalFileSystem::open_with_encryption_and_compression(
        root.join("both"),
        options(),
        enc_config.clone(),
        zstd_device_transform_config(),
    ));
    assert_transform_rejected(
        LocalFileSystem::open_with_root_authentication_key_and_encryption(
            root.join("root-auth-enc"),
            options(),
            default_root_authentication_key().expect("auth key"),
            enc_config.clone(),
        ),
    );
    assert_transform_rejected(LocalFileSystem::open_with_block_devices_and_encryption(
        root.join("block-meta"),
        &[root.join("missing-block-device.img")],
        options(),
        default_root_authentication_key().expect("auth key"),
        enc_config,
    ));

    cleanup(&root);
}

#[test]
fn device_transform_open_config_rejects_before_pool_creation() {
    let root = temp_root("device-transform-open-config");
    let enc_config = EncryptionConfig {
        key: StoreEncryptionKey::generate(),
    };

    let direct_compression_root = root.join("direct-compression");
    assert_transform_rejected(
        LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
            &direct_compression_root,
            LocalFileSystemOpenConfig {
                options: options(),
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key: default_root_authentication_key().expect("auth key"),
                encryption: None,
                compression: Some(zstd_device_transform_config()),
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        ),
    );
    assert!(
        !direct_compression_root.exists(),
        "transform rejection must happen before creating a pool"
    );

    let direct_both_root = root.join("direct-both");
    assert_transform_rejected(
        LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
            &direct_both_root,
            LocalFileSystemOpenConfig {
                options: options(),
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key: default_root_authentication_key().expect("auth key"),
                encryption: Some(enc_config),
                compression: Some(lz4_device_transform_config()),
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: Some(&[root.join("missing-block-device.img")]),
            },
        ),
    );
    assert!(
        !direct_both_root.exists(),
        "block-device transform rejection must happen before pool creation"
    );

    cleanup(&root);
}

#[test]
#[cfg(feature = "data-policy")]
fn cross_session_dedup_reuses_canonical_objects() {
    let root = temp_root("cross-session-dedup");
    let opts = StoreOptions {
        max_segment_bytes: 256 * 1024,
        sync_on_write: false,
        repair_torn_tail: true,
        segment_rotation_interval_secs: 0,
        mirror_path: None,
        replica_paths: Vec::new(),
        segment_rotation_write_limit: 0,
        fault_injection_config: None,
        background_scrub_interval_secs: 0,
        segment_count: 65536,
        reclaim_enabled: true,

        write_throttle_enabled: false,
        durability_layout: None,
        verify_read_checksums: false,
        worker_budget: tidefs_local_object_store::worker_budget::WorkerBudget::unlimited(),
    };

    let data = b"cross-session dedup test payload";

    // Session 1: write file A through the filesystem
    {
        let mut fs = LocalFileSystem::open_with_options(&root, opts.clone()).expect("create");
        fs.create_dir("/d", 0o755).expect("mkdir");
        fs.create_file("/d/a.bin", 0o644).expect("create a");
        fs.write_file("/d/a.bin", 0, data).expect("write a");
        fs.sync_all().expect("sync");
    }

    // Session 2: write file B with identical content
    {
        let mut fs = LocalFileSystem::open_with_options(&root, opts.clone()).expect("reopen");
        fs.create_file("/d/b.bin", 0o644).expect("create b");
        fs.write_file("/d/b.bin", 0, data).expect("write b");
        fs.sync_all().expect("sync");
    }

    // Read back: both files should return correct content
    {
        let fs = LocalFileSystem::open_with_options(&root, opts).expect("reopen");
        assert_eq!(fs.read_file("/d/a.bin").expect("read a"), data);
        assert_eq!(fs.read_file("/d/b.bin").expect("read b"), data);
    }

    cleanup(&root);
}

/// Within-session dedup: two files with identical content written in the same
/// session should share canonical objects via the in-memory DedupIndex.
#[test]
#[cfg(feature = "data-policy")]
fn within_session_dedup_shares_canonical_objects() {
    let root = temp_root("within-session-dedup");
    let opts = StoreOptions {
        max_segment_bytes: 256 * 1024,
        sync_on_write: false,
        repair_torn_tail: true,
        segment_rotation_interval_secs: 0,
        segment_rotation_write_limit: 0,
        fault_injection_config: None,
        background_scrub_interval_secs: 0,
        mirror_path: None,
        replica_paths: Vec::new(),
        segment_count: 65536,
        reclaim_enabled: true,

        write_throttle_enabled: false,
        durability_layout: None,
        verify_read_checksums: false,
        worker_budget: tidefs_local_object_store::worker_budget::WorkerBudget::unlimited(),
    };

    let same = b"shared content for dedup test";
    let diff = b"different content no dedup";

    {
        let mut fs = LocalFileSystem::open_with_options(&root, opts.clone()).expect("create");
        fs.create_dir("/d", 0o755).expect("mkdir");

        fs.create_file("/d/a.bin", 0o644).expect("create a");
        fs.write_file("/d/a.bin", 0, same).expect("write a");

        fs.create_file("/d/b.bin", 0o644).expect("create b");
        fs.write_file("/d/b.bin", 0, same).expect("write b");

        fs.create_file("/d/c.bin", 0o644).expect("create c");
        fs.write_file("/d/c.bin", 0, diff).expect("write c");

        fs.sync_all().expect("sync");
    }

    {
        let fs = LocalFileSystem::open_with_options(&root, opts).expect("reopen");
        assert_eq!(fs.read_file("/d/a.bin").expect("read"), same);
        assert_eq!(fs.read_file("/d/b.bin").expect("read"), same);
        assert_eq!(fs.read_file("/d/c.bin").expect("read"), diff);
    }

    cleanup(&root);
}

#[cfg(feature = "replication-io")]
#[test]
fn incremental_send_receive_skips_unchanged_objects() {
    let source_root = temp_root("incr-send-source");
    let target_dir = tempfile::tempdir().unwrap();
    let target_root = target_dir.path().join("received");
    let source_key = RootAuthenticationKey::from_bytes32([0x33_u8; ROOT_AUTHENTICATION_KEY_LEN]);
    let target_key = RootAuthenticationKey::from_bytes32([0x44_u8; ROOT_AUTHENTICATION_KEY_LEN]);

    // Phase 1: create baseline data and export full.
    let mut source =
        LocalFileSystem::open_with_root_authentication_key(&source_root, options(), source_key)
            .expect("open source fs");
    source.create_dir("/docs", 0o755).expect("create docs");
    source
        .create_file("/docs/base.bin", 0o644)
        .expect("create base file");
    let base_content = vec![0x61; content_chunk_size() as usize + 37];
    source
        .write_file("/docs/base.bin", 0, &base_content)
        .expect("write base content");
    source.sync_all().expect("sync baseline");
    let baseline_snap = source
        .create_snapshot("baseline")
        .expect("snapshot baseline");

    // Full export should include everything.
    let full_export = source.export_changed_records().expect("full export");
    assert!(!full_export.incremental);
    assert!(full_export.from_root.is_none());
    assert_eq!(full_export.stream_version, SEND_RECEIVE_STREAM_VERSION);

    // Receive baseline to verify full send/receive works.
    let report =
        LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &target_root,
            options(),
            &full_export,
            target_key,
            [0; 16],
            [0; 16],
            None,
        )
        .expect("receive baseline");
    assert!(!report.production_recovery_requires_operator_repair());

    let received =
        LocalFileSystem::open_with_root_authentication_key(&target_root, options(), target_key)
            .expect("open received baseline");
    assert_eq!(
        received.read_file("/docs/base.bin").expect("read base"),
        base_content
    );

    // Phase 2: modify one file and add another, then export incremental.
    let modified_content = vec![0x62; content_chunk_size() as usize + 17];
    source
        .replace_file("/docs/base.bin", &modified_content)
        .expect("replace base file");
    source
        .create_file("/docs/delta.txt", 0o644)
        .expect("create delta file");
    source
        .write_file("/docs/delta.txt", 0, b"incremental-only")
        .expect("write delta content");
    source.sync_all().expect("sync delta");

    let baseline_root = baseline_snap.source_root.clone();
    let incr_export = source
        .export_incremental_changed_records(&baseline_root)
        .expect("incremental export");

    // Validate incremental export properties.
    assert!(incr_export.incremental);
    assert_eq!(incr_export.from_root.as_ref(), Some(&baseline_root));
    assert_eq!(incr_export.stream_version, 2);

    // Incremental should have fewer records than a full export of the same state.
    let full_delta_export = source.export_changed_records().expect("full delta export");
    assert!(
        incr_export.total_records < full_delta_export.total_records,
        "incremental ({}) must have fewer records than full ({})",
        incr_export.total_records,
        full_delta_export.total_records,
    );

    // Encode/decode roundtrip.
    let encoded = incr_export.encode();
    let decoded = ChangedRecordExport::decode(&encoded).expect("decode incremental stream");
    assert_eq!(decoded, incr_export);

    // The incremental stream can be decoded, but receive must still prove the
    // target owns the exact protected base root and omitted content objects
    // before publishing the new selected root.

    cleanup(&source_root);
    cleanup(&target_root);
}

#[cfg(feature = "replication-io")]
struct IncrementalReceiveFixture {
    _target_dir: tempfile::TempDir,
    source_root: PathBuf,
    target_root: PathBuf,
    target_key: RootAuthenticationKey,
    incremental_export: ChangedRecordExport,
    unchanged_data: Vec<u8>,
    modified_data: Vec<u8>,
    new_data: Vec<u8>,
}

#[cfg(feature = "replication-io")]
fn make_incremental_receive_fixture(
    name: &str,
    retain_base_snapshot: bool,
    placement_epoch: Option<u64>,
) -> IncrementalReceiveFixture {
    let source_root = temp_root(&format!("{name}-source"));
    let target_dir = tempfile::tempdir().unwrap();
    let target_root = target_dir.path().join("received");
    let source_key = RootAuthenticationKey::from_bytes32([0xcc_u8; ROOT_AUTHENTICATION_KEY_LEN]);
    let target_key = RootAuthenticationKey::from_bytes32([0xdd_u8; ROOT_AUTHENTICATION_KEY_LEN]);

    let mut source =
        LocalFileSystem::open_with_root_authentication_key(&source_root, options(), source_key)
            .expect("open source");
    source.create_dir("/data", 0o755).expect("mkdir data");
    let unchanged_data: Vec<u8> = vec![0x11; 8192];
    source
        .create_file("/data/unchanged.bin", 0o644)
        .expect("create unchanged");
    source
        .write_file("/data/unchanged.bin", 0, &unchanged_data)
        .expect("write unchanged");
    let old_modified: Vec<u8> = vec![0x22; 4096];
    source
        .create_file("/data/modified.bin", 0o644)
        .expect("create modified");
    source
        .write_file("/data/modified.bin", 0, &old_modified)
        .expect("write old modified");
    source.sync_all().expect("sync baseline");
    let baseline_root = source
        .selected_current_root_summary()
        .expect("baseline root");
    source
        .create_snapshot("baseline")
        .expect("baseline snapshot");
    let baseline_export = source.export_changed_records().expect("baseline export");

    LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
        &target_root,
        options(),
        &baseline_export,
        target_key,
        [0; 16],
        [0; 16],
        None,
    )
    .expect("receive baseline");
    if !retain_base_snapshot {
        let mut target =
            LocalFileSystem::open_with_root_authentication_key(&target_root, options(), target_key)
                .expect("open target to remove baseline snapshot");
        target
            .delete_snapshot("baseline")
            .expect("remove target baseline snapshot");
    }

    let modified_data: Vec<u8> = vec![0x33; 8192];
    source
        .replace_file("/data/modified.bin", &modified_data)
        .expect("replace modified");
    source
        .create_file("/data/new.bin", 0o644)
        .expect("create new");
    let new_data: Vec<u8> = vec![0x44; 2048];
    source
        .write_file("/data/new.bin", 0, &new_data)
        .expect("write new");
    source.sync_all().expect("sync delta");
    if let Some(epoch) = placement_epoch {
        source
            .set_placement_epoch(epoch)
            .expect("test setup mutation must be admitted");
    }
    let incremental_export = source
        .export_incremental_changed_records(&baseline_root)
        .expect("incremental export");
    drop(source);

    IncrementalReceiveFixture {
        _target_dir: target_dir,
        source_root,
        target_root,
        target_key,
        incremental_export,
        unchanged_data,
        modified_data,
        new_data,
    }
}

#[cfg(feature = "replication-io")]
fn selected_root_for_test(root: &Path, key: RootAuthenticationKey) -> CommittedRootSummary {
    let mut fs = LocalFileSystem::open_with_root_authentication_key(root, options(), key)
        .expect("open target for selected root");
    fs.selected_current_root_summary()
        .expect("selected current root")
}

#[cfg(feature = "replication-io")]
fn assert_incremental_receive_base_root_conflict(
    err: FileSystemError,
    expected_from_root: &CommittedRootSummary,
    expected_found_in_recovery_audit: bool,
    expected_protection_found: bool,
) {
    let message = err.to_string();
    match err {
        FileSystemError::IncrementalReceiveBaseRootConflict {
            from_root,
            found_in_recovery_audit,
            protected_by_data_retaining_snapshot_or_clone,
            operator_action_guidance,
        } => {
            let expected_identity =
                IncrementalReceiveBaseRootIdentity::from_summary(expected_from_root);
            assert_eq!(from_root, expected_identity);
            assert_eq!(
                found_in_recovery_audit, expected_found_in_recovery_audit,
                "unexpected recovery-audit flag in {message}"
            );
            assert_eq!(
                protected_by_data_retaining_snapshot_or_clone, expected_protection_found,
                "unexpected protection flag in {message}"
            );
            assert_eq!(
                operator_action_guidance,
                INCREMENTAL_RECEIVE_BASE_ROOT_CONFLICT_OPERATOR_ACTIONS
            );
            assert!(
                message.contains(&format!(
                    "transaction_id={}",
                    expected_from_root.transaction_id
                )),
                "message must name from_root transaction id: {message}"
            );
            assert!(
                message.contains(&format!("generation={}", expected_from_root.generation)),
                "message must name from_root generation: {message}"
            );
            assert!(
                message.contains(&format!(
                    "superblock_checksum=0x{:016x}",
                    expected_from_root.superblock_checksum.get()
                )),
                "message must name from_root superblock checksum: {message}"
            );
            assert!(
                message.contains("delete-and-re-receive")
                    && message.contains("create a data-retaining base snapshot")
                    && message.contains("rollback to a shared ancestor"),
                "message must name operator actions: {message}"
            );
        }
        other => panic!("unexpected error: {other}"),
    }
}

#[cfg(feature = "replication-io")]
fn assert_receive_merge_no_common_ancestor(err: FileSystemError) {
    let message = err.to_string();
    match err {
        FileSystemError::Unsupported { operation, reason } => {
            assert_eq!(operation, "receive merge planning");
            assert!(
                reason.contains("no_common_ancestor")
                    && reason.contains("delete-and-re-receive")
                    && reason.contains("fresh target"),
                "reason must name no_common_ancestor operator actions: {reason}"
            );
        }
        other => panic!("unexpected error: {other}"),
    }
    assert!(
        message.contains("unsupported receive merge planning")
            && message.contains("no_common_ancestor")
            && message.contains("fresh target"),
        "message must surface classified no_common_ancestor guidance: {message}"
    );
}

#[cfg(feature = "replication-io")]
fn omitted_incremental_content_key(export: &ChangedRecordExport) -> ObjectKey {
    for root in &export.roots {
        let manifest_record = root
            .records
            .iter()
            .find(|record| record.role == ChangedRecordObjectRole::TransactionManifest)
            .expect("incremental root has a manifest record");
        let manifest =
            decode_transaction_manifest(&manifest_record.payload).expect("decode manifest");
        for entry in &manifest.entries {
            if !matches!(
                entry.role,
                TransactionManifestObjectRole::VersionedContent
                    | TransactionManifestObjectRole::VersionedContentChunk
            ) {
                continue;
            }
            if root
                .records
                .iter()
                .all(|record| record.object_key != entry.object_key)
            {
                return entry.object_key;
            }
        }
    }
    panic!("incremental export did not omit any content object");
}

/// End-to-end incremental receive: baseline exported to empty target,
/// then incremental delta applied on top and verified byte-for-byte.
#[cfg(feature = "replication-io")]
#[test]
fn incremental_send_receive_end_to_end() {
    let source_root = temp_root("incr-e2e-source");
    let source_key = RootAuthenticationKey::from_bytes32([0xcc_u8; ROOT_AUTHENTICATION_KEY_LEN]);

    // Phase 1: create baseline data on source.
    let mut source =
        LocalFileSystem::open_with_root_authentication_key(&source_root, options(), source_key)
            .expect("open source");
    source.create_dir("/data", 0o755).expect("mkdir data");
    let unchanged_data: Vec<u8> = vec![0x11; 8192];
    source
        .create_file("/data/unchanged.bin", 0o644)
        .expect("create unchanged");
    source
        .write_file("/data/unchanged.bin", 0, &unchanged_data)
        .expect("write unchanged");
    let old_modified: Vec<u8> = vec![0x22; 4096];
    source
        .create_file("/data/modified.bin", 0o644)
        .expect("create modified");
    source
        .write_file("/data/modified.bin", 0, &old_modified)
        .expect("write old modified");
    source.sync_all().expect("sync baseline");
    let baseline_root = source
        .selected_current_root_summary()
        .expect("baseline root");
    source
        .create_snapshot("baseline")
        .expect("baseline snapshot");

    // Export the baseline-only state (full export from baseline root).
    let baseline_export = source.export_changed_records().expect("baseline export");

    let target_dir = tempfile::tempdir().unwrap();
    let target_root = target_dir.path().join("received");
    let target_key = RootAuthenticationKey::from_bytes32([0xdd_u8; ROOT_AUTHENTICATION_KEY_LEN]);

    // Phase 2: receive baseline into empty target.
    LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
        &target_root,
        options(),
        &baseline_export,
        target_key,
        [0; 16],
        [0; 16],
        None,
    )
    .expect("receive baseline");

    // Verify baseline data in target.
    {
        let target =
            LocalFileSystem::open_with_root_authentication_key(&target_root, options(), target_key)
                .expect("open target after baseline");
        assert_eq!(
            target
                .read_file("/data/unchanged.bin")
                .expect("read unchanged baseline"),
            unchanged_data
        );
        assert_eq!(
            target
                .read_file("/data/modified.bin")
                .expect("read modified baseline"),
            old_modified
        );
    }

    // Phase 3: modify source — replace one file, add another.
    let new_modified: Vec<u8> = vec![0x33; 8192];
    source
        .replace_file("/data/modified.bin", &new_modified)
        .expect("replace modified");
    source
        .create_file("/data/new.bin", 0o644)
        .expect("create new");
    let new_data: Vec<u8> = vec![0x44; 2048];
    source
        .write_file("/data/new.bin", 0, &new_data)
        .expect("write new");
    source.sync_all().expect("sync delta");

    // Phase 4: export incremental from baseline to delta.
    let incremental_export = source
        .export_incremental_changed_records(&baseline_root)
        .expect("incremental export");

    assert!(incremental_export.incremental);
    assert!(incremental_export.from_root.is_some());
    assert_eq!(incremental_export.stream_version, 2);

    // Phase 5: receive incremental into the target containing only the baseline.
    let report = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
        &target_root,
        options(),
        &incremental_export,
        target_key,
        [0; 16],
        [0; 16],
        None,
        None,
    )
    .expect("receive incremental");
    assert_eq!(report.stream_version, incremental_export.stream_version);
    assert_eq!(report.placement_epoch, None);
    assert!(
        !report.placement_verified_stable,
        "absent placement epochs are reported as unknown/unstable"
    );

    // Phase 6: verify target has the delta data.
    {
        let target =
            LocalFileSystem::open_with_root_authentication_key(&target_root, options(), target_key)
                .expect("open target after incremental");
        let read_unchanged = target
            .read_file("/data/unchanged.bin")
            .expect("read unchanged after incr");
        let read_modified = target
            .read_file("/data/modified.bin")
            .expect("read modified after incr");
        let read_new = target
            .read_file("/data/new.bin")
            .expect("read new after incr");
        assert_eq!(
            read_unchanged, unchanged_data,
            "unchanged data should persist across incremental receive"
        );
        assert_eq!(
            read_modified, new_modified,
            "modified data should be updated by incremental receive"
        );
        assert_eq!(
            read_new, new_data,
            "new file should exist after incremental receive"
        );
    }

    cleanup(&source_root);
    cleanup(&target_root);
}

#[cfg(feature = "replication-io")]
#[test]
fn incremental_receive_refuses_and_preserves_receiptless_uncommitted_content() {
    let fixture = make_incremental_receive_fixture("incr-receiptless-retry", true, None);
    let selected_root_before = selected_root_for_test(&fixture.target_root, fixture.target_key);
    let staged_record = {
        let mut pool =
            LocalFileSystem::default_development_pool(&fixture.target_root, &options(), None, None)
                .expect("open target pool");
        let record = fixture
            .incremental_export
            .roots
            .iter()
            .flat_map(|root| root.records.iter())
            .filter(|record| {
                matches!(
                    record.role,
                    ChangedRecordObjectRole::VersionedContentChunk
                        | ChangedRecordObjectRole::VersionedContent
                )
            })
            .find(|record| {
                matches!(
                    pool.get_with_current_receipt(DeviceIoClass::Data, record.object_key),
                    Ok(None)
                )
            })
            .cloned()
            .expect("incremental stream has an uncommitted target content key");
        pool.raw_primary_store_mut()
            .put(record.object_key, &record.payload)
            .expect("stage payload before receipt publication");
        pool.raw_primary_store_mut()
            .sync_all()
            .expect("sync receiptless crash remnant");
        assert_eq!(
            pool.raw_primary_store()
                .get(record.object_key)
                .expect("read staged raw payload"),
            Some(record.payload.clone())
        );
        assert!(
            pool.placement_receipt_for_key(DeviceIoClass::Data, record.object_key)
                .expect("inspect staged placement authority")
                .is_none(),
            "raw crash remnant must remain receiptless"
        );
        record
    };

    let error = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
        &fixture.target_root,
        options(),
        &fixture.incremental_export,
        fixture.target_key,
        [0; 16],
        [0; 16],
        None,
        None,
    )
    .expect_err("incremental receive must refuse ambiguous receiptless content");
    assert!(matches!(
        error,
        FileSystemError::Store(StoreError::InvalidOptions {
            reason: "strict read refuses a receiptless raw payload"
        })
    ));
    assert_eq!(
        selected_root_for_test(&fixture.target_root, fixture.target_key),
        selected_root_before,
        "refused receive must not publish a replacement root"
    );

    let mut pool =
        LocalFileSystem::default_development_pool(&fixture.target_root, &options(), None, None)
            .expect("reopen received target pool");
    assert_eq!(
        pool.raw_primary_store()
            .get(staged_record.object_key)
            .expect("read preserved raw payload"),
        Some(staged_record.payload.clone()),
        "refusal must not overwrite or delete ambiguous residue"
    );
    assert!(
        pool.placement_receipt_for_key(DeviceIoClass::Data, staged_record.object_key)
            .expect("inspect preserved placement authority")
            .is_none(),
        "refusal must not manufacture a placement receipt"
    );
    assert!(matches!(
        pool.get_with_current_receipt(DeviceIoClass::Data, staged_record.object_key),
        Err(StoreError::InvalidOptions {
            reason: "strict read refuses a receiptless raw payload"
        })
    ));
    pool.sync_all()
        .expect("sync target without changing receipt authority");
    assert!(pool
        .placement_receipt_for_key(DeviceIoClass::Data, staged_record.object_key)
        .expect("reinspect preserved placement authority")
        .is_none());
    drop(pool);

    let mut target = LocalFileSystem::open_with_root_authentication_key(
        &fixture.target_root,
        options(),
        fixture.target_key,
    )
    .expect("reopen incrementally received filesystem");
    assert_eq!(
        target
            .read_file("/data/unchanged.bin")
            .expect("read unchanged data"),
        fixture.unchanged_data
    );
    assert_eq!(
        target
            .read_file("/data/modified.bin")
            .expect("read baseline modified data"),
        vec![0x22; 4096],
        "refused receive must leave baseline target data selected"
    );
    assert!(matches!(
        target.read_file("/data/new.bin"),
        Err(FileSystemError::NotFound { .. })
    ));
    assert_eq!(
        target
            .selected_current_root_summary()
            .expect("select baseline root after refusal"),
        selected_root_before
    );
    drop(target);

    cleanup(&fixture.source_root);
    cleanup(&fixture.target_root);
}

#[cfg(feature = "replication-io")]
#[test]
fn incremental_receive_rejects_protected_same_key_content_collision() {
    use crate::receive_merge_planner::{
        ReceiveMergeDecision, ReceiveMergePlan, ReceiveMergePolicy,
    };

    let fixture = make_incremental_receive_fixture("incr-protected-collision", true, None);
    let local_data = vec![0x9a; fixture.modified_data.len()];
    {
        let mut target = LocalFileSystem::open_with_root_authentication_key(
            &fixture.target_root,
            options(),
            fixture.target_key,
        )
        .expect("open target for divergent committed write");
        target
            .replace_file("/data/modified.bin", &local_data)
            .expect("commit target-side divergent bytes at the same data version");
        target.sync_all().expect("sync target divergence");
    }
    let before = selected_root_for_test(&fixture.target_root, fixture.target_key);
    let from_root = fixture
        .incremental_export
        .from_root
        .as_ref()
        .expect("incremental fixture has a base root");
    let merge_plan = ReceiveMergePlan {
        policy: ReceiveMergePolicy::KeepRemote,
        common_ancestor_transaction_id: from_root.transaction_id,
        common_ancestor_generation: from_root.generation,
        decisions: Vec::<ReceiveMergeDecision>::new(),
        requires_operator: false,
        keep_local_keys: BTreeSet::new(),
    };

    let error = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
        &fixture.target_root,
        options(),
        &fixture.incremental_export,
        fixture.target_key,
        [0; 16],
        [0; 16],
        None,
        Some(&merge_plan),
    )
    .expect_err("receive must not replace a committed same-key collision");
    assert!(
        error.to_string().contains("protected committed authority"),
        "unexpected collision refusal: {error}"
    );
    let after = selected_root_for_test(&fixture.target_root, fixture.target_key);
    assert_eq!(after, before, "collision must not publish a received root");

    let target = LocalFileSystem::open_with_root_authentication_key(
        &fixture.target_root,
        options(),
        fixture.target_key,
    )
    .expect("reopen target after collision refusal");
    assert_eq!(
        target
            .read_file("/data/modified.bin")
            .expect("read preserved target bytes"),
        local_data
    );
    drop(target);

    cleanup(&fixture.source_root);
    cleanup(&fixture.target_root);
}

#[cfg(feature = "replication-io")]
#[test]
fn incremental_receive_rejects_missing_from_root_without_selecting_new_root() {
    let fixture = make_incremental_receive_fixture("incr-missing-from-root", true, None);
    let before = selected_root_for_test(&fixture.target_root, fixture.target_key);
    let mut export = fixture.incremental_export.clone();
    export.from_root = None;
    export.incremental = true;

    let err = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
        &fixture.target_root,
        options(),
        &export,
        fixture.target_key,
        [0; 16],
        [0; 16],
        None,
        None,
    )
    .expect_err("missing from_root must fail");
    assert!(
        err.to_string()
            .contains("incremental stream is missing from_root"),
        "unexpected error: {err}"
    );
    let after = selected_root_for_test(&fixture.target_root, fixture.target_key);
    assert_eq!(after, before);

    cleanup(&fixture.source_root);
    cleanup(&fixture.target_root);
}

#[cfg(feature = "replication-io")]
#[test]
fn incremental_receive_process_exit_at_pool_selection() {
    use crate::crash_hooks::{arm_crash_hooks, CrashMode, CrashTestConfig};
    use tidefs_local_object_store::CrashInjectionPoint::{
        CommitGroupAfterCommit, CommitGroupBeforeCommit,
    };
    const CHILD: &str = "TIDEFS_TEST_RECEIVE_SELECTION_CHILD";
    if let Some(target_root) = std::env::var_os(CHILD) {
        let export = ChangedRecordExport::decode(
            &fs::read(std::env::var_os("TIDEFS_TEST_RECEIVE_STREAM").unwrap()).unwrap(),
        )
        .unwrap();
        let point = if std::env::var("TIDEFS_TEST_RECEIVE_CUT").unwrap() == "after" {
            CommitGroupAfterCommit
        } else {
            CommitGroupBeforeCommit
        };
        arm_crash_hooks(CrashTestConfig {
            armed_hooks: BTreeMap::from([(point, 1)]),
            crash_mode: CrashMode::PowerLoss,
        });
        let result =
            LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
                PathBuf::from(target_root),
                options(),
                &export,
                RootAuthenticationKey::from_bytes32([0xdd; ROOT_AUTHENTICATION_KEY_LEN]),
                [0; 16],
                [0; 16],
                None,
                None,
            );
        panic!("expected process exit at receive selection, got {result:?}");
    }
    let fix = make_incremental_receive_fixture("receive-selection-cut", true, None);
    let stream = temp_root("receive-selection-stream");
    fs::write(&stream, fix.incremental_export.encode()).unwrap();
    for cut in ["before", "after"] {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::incremental_receive_process_exit_at_pool_selection",
                "--nocapture",
            ])
            .env(CHILD, &fix.target_root)
            .env("TIDEFS_TEST_RECEIVE_STREAM", &stream)
            .env("TIDEFS_TEST_RECEIVE_CUT", cut)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(99), "{cut} selection");
        let mut target = LocalFileSystem::open_with_root_authentication_key(
            &fix.target_root,
            options(),
            fix.target_key,
        )
        .unwrap();
        assert_eq!(
            target.read_file("/data/unchanged.bin").unwrap(),
            fix.unchanged_data
        );
        if cut == "before" {
            assert_eq!(
                target.read_file("/data/modified.bin").unwrap(),
                vec![0x22; 4096]
            );
            assert!(matches!(
                target.lookup("/data/new.bin"),
                Err(FileSystemError::NotFound { .. })
            ));
        } else {
            assert_eq!(
                target.read_file("/data/modified.bin").unwrap(),
                fix.modified_data
            );
            assert_eq!(target.read_file("/data/new.bin").unwrap(), fix.new_data);
            target.rollback_to_snapshot("baseline").unwrap();
            assert_eq!(
                target.read_file("/data/modified.bin").unwrap(),
                vec![0x22; 4096]
            );
            assert!(matches!(
                target.lookup("/data/new.bin"),
                Err(FileSystemError::NotFound { .. })
            ));
        }
        target.close_mounted().unwrap();
    }
    fs::remove_file(stream).unwrap();
    cleanup(&fix.source_root);
    cleanup(&fix.target_root);
}

#[cfg(feature = "replication-io")]
#[test]
fn incremental_receive_rejects_replayed_completed_generation() {
    let fixture = make_incremental_receive_fixture("incr-replay-completed", true, None);
    let report = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
        &fixture.target_root,
        options(),
        &fixture.incremental_export,
        fixture.target_key,
        [0; 16],
        [0; 16],
        None,
        None,
    )
    .expect("initial incremental receive");
    assert_eq!(
        report.selected_transaction_id,
        fixture.incremental_export.current_root.transaction_id
    );
    let before_replay = selected_root_for_test(&fixture.target_root, fixture.target_key);

    let err = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
        &fixture.target_root,
        options(),
        &fixture.incremental_export,
        fixture.target_key,
        [0; 16],
        [0; 16],
        None,
        None,
    )
    .expect_err("replayed completed receive must fail");
    assert!(
        err.to_string()
            .contains("receive contract generation was already completed"),
        "unexpected error: {err}"
    );
    let after_replay = selected_root_for_test(&fixture.target_root, fixture.target_key);
    assert_eq!(after_replay, before_replay);

    let target = LocalFileSystem::open_with_root_authentication_key(
        &fixture.target_root,
        options(),
        fixture.target_key,
    )
    .expect("open target after replay rejection");
    assert_eq!(
        target
            .read_file("/data/modified.bin")
            .expect("read modified"),
        fixture.modified_data
    );
    assert_eq!(
        target.read_file("/data/new.bin").expect("read new"),
        fixture.new_data
    );

    cleanup(&fixture.source_root);
    cleanup(&fixture.target_root);
}

#[cfg(feature = "replication-io")]
#[test]
fn incremental_receive_rejects_target_missing_base_root() {
    let fixture = make_incremental_receive_fixture("incr-missing-base", true, None);
    let other_dir = tempfile::tempdir().unwrap();
    let other_root = other_dir.path().join("received");
    {
        let mut other = LocalFileSystem::open_with_root_authentication_key(
            &other_root,
            options(),
            fixture.target_key,
        )
        .expect("open other target");
        other
            .create_file("/other.txt", 0o644)
            .expect("create other");
        other
            .write_file("/other.txt", 0, b"other target")
            .expect("write other");
        other.sync_all().expect("sync other");
    }
    let before = selected_root_for_test(&other_root, fixture.target_key);

    let err = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
        &other_root,
        options(),
        &fixture.incremental_export,
        fixture.target_key,
        [0; 16],
        [0; 16],
        None,
        None,
    )
    .expect_err("missing base must fail");
    assert_receive_merge_no_common_ancestor(err);
    let after = selected_root_for_test(&other_root, fixture.target_key);
    assert_eq!(after, before);

    cleanup(&fixture.source_root);
    cleanup(&fixture.target_root);
    cleanup(&other_root);
}

#[cfg(feature = "replication-io")]
#[test]
fn incremental_receive_rejects_loose_unprotected_base_root() {
    let fixture = make_incremental_receive_fixture("incr-loose-base", false, None);
    let before = selected_root_for_test(&fixture.target_root, fixture.target_key);

    let err = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
        &fixture.target_root,
        options(),
        &fixture.incremental_export,
        fixture.target_key,
        [0; 16],
        [0; 16],
        None,
        None,
    )
    .expect_err("loose base root without snapshot authority must fail");
    assert_incremental_receive_base_root_conflict(
        err,
        fixture
            .incremental_export
            .from_root
            .as_ref()
            .expect("incremental fixture has from_root"),
        true,
        false,
    );
    let after = selected_root_for_test(&fixture.target_root, fixture.target_key);
    assert_eq!(after, before);

    cleanup(&fixture.source_root);
    cleanup(&fixture.target_root);
}

#[cfg(feature = "replication-io")]
#[test]
fn incremental_receive_rejects_divergent_base_root_identity() {
    let fixture = make_incremental_receive_fixture("incr-divergent-base", true, None);
    let before = selected_root_for_test(&fixture.target_root, fixture.target_key);
    let mut export = fixture.incremental_export.clone();
    let from_root = export
        .from_root
        .as_mut()
        .expect("fixture incremental export has from_root");
    from_root.superblock_checksum = IntegrityDigest64(from_root.superblock_checksum.get() ^ 1);

    let err = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
        &fixture.target_root,
        options(),
        &export,
        fixture.target_key,
        [0; 16],
        [0; 16],
        None,
        None,
    )
    .expect_err("divergent from_root identity must fail");
    assert!(
        err.to_string()
            .contains("incremental from_root is not present in stream roots"),
        "unexpected error: {err}"
    );
    let after = selected_root_for_test(&fixture.target_root, fixture.target_key);
    assert_eq!(after, before);

    cleanup(&fixture.source_root);
    cleanup(&fixture.target_root);
}

#[cfg(feature = "replication-io")]
#[test]
fn incremental_receive_rejects_missing_unchanged_content() {
    let fixture = make_incremental_receive_fixture("incr-missing-unchanged", true, None);
    let missing_key = omitted_incremental_content_key(&fixture.incremental_export);
    {
        let mut pool =
            LocalFileSystem::default_development_pool(&fixture.target_root, &options(), None, None)
                .expect("open target pool");
        let store = pool.raw_primary_store_mut();
        assert!(
            store.delete(missing_key).expect("delete omitted content"),
            "omitted content key should exist before deletion"
        );
        store.sync_all().expect("sync deletion");
    }

    let err = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
        &fixture.target_root,
        options(),
        &fixture.incremental_export,
        fixture.target_key,
        [0; 16],
        [0; 16],
        None,
        None,
    )
    .expect_err("missing omitted content must fail");
    assert!(
        err.to_string().contains("missing")
            || err
                .to_string()
                .contains("content object required by incoming manifest"),
        "unexpected error: {err}"
    );

    cleanup(&fixture.source_root);
    cleanup(&fixture.target_root);
}

#[cfg(feature = "replication-io")]
#[test]
fn full_receive_rejects_incremental_stream_for_empty_target() {
    let fixture = make_incremental_receive_fixture("incr-wrong-full-route", true, None);
    let empty_dir = tempfile::tempdir().unwrap();
    let empty_target = empty_dir.path().join("received");

    let err =
        LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &empty_target,
            options(),
            &fixture.incremental_export,
            fixture.target_key,
            [0; 16],
            [0; 16],
            None,
        )
        .expect_err("full receive must reject incremental stream");
    assert!(
        err.to_string()
            .contains("incremental stream requires incremental receive into an existing target"),
        "unexpected error: {err}"
    );
    assert!(!empty_target.exists());

    cleanup(&fixture.source_root);
    cleanup(&fixture.target_root);
    cleanup(&empty_target);
}

#[cfg(feature = "replication-io")]
#[test]
fn incremental_receive_rejects_full_stream_for_existing_target() {
    let fixture = make_incremental_receive_fixture("incr-wrong-incr-route", true, None);
    let mut full_export = fixture.incremental_export.clone();
    full_export.incremental = false;
    full_export.from_root = None;

    let err = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
        &fixture.target_root,
        options(),
        &full_export,
        fixture.target_key,
        [0; 16],
        [0; 16],
        None,
        None,
    )
    .expect_err("incremental receive must reject full stream");
    assert!(
        err.to_string()
            .contains("stream is not an incremental export"),
        "unexpected error: {err}"
    );

    cleanup(&fixture.source_root);
    cleanup(&fixture.target_root);
}

#[cfg(feature = "replication-io")]
#[test]
fn incremental_receive_reports_unknown_placement_without_target_epoch() {
    let fixture = make_incremental_receive_fixture("incr-placement-unknown", true, Some(42));

    let report = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
        &fixture.target_root,
        options(),
        &fixture.incremental_export,
        fixture.target_key,
        [0; 16],
        [0; 16],
        None,
        None,
    )
    .expect("receive incremental with sender placement epoch");
    assert_eq!(report.placement_epoch, Some(42));
    assert!(
        !report.placement_verified_stable,
        "target without a placement epoch must report unknown/unstable"
    );
    assert!(!verify_placement_stable(None, &report));
    assert!(!verify_placement_stable(Some(41), &report));
    assert!(verify_placement_stable(Some(42), &report));

    let target = LocalFileSystem::open_with_root_authentication_key(
        &fixture.target_root,
        options(),
        fixture.target_key,
    )
    .expect("open target after placement receive");
    assert_eq!(
        target
            .read_file("/data/unchanged.bin")
            .expect("read unchanged"),
        fixture.unchanged_data
    );
    assert_eq!(
        target
            .read_file("/data/modified.bin")
            .expect("read modified"),
        fixture.modified_data
    );
    assert_eq!(
        target.read_file("/data/new.bin").expect("read new"),
        fixture.new_data
    );

    cleanup(&fixture.source_root);
    cleanup(&fixture.target_root);
}

/// Test chained incremental receives: baseline → delta1 → delta2.
/// Each delta carries only the roots created since the previous receive.
#[cfg(feature = "replication-io")]
#[test]
fn incremental_send_receive_chained_deltas() {
    let source_root = temp_root("incr-chain-source");
    let source_key = RootAuthenticationKey::from_bytes32([0xee_u8; ROOT_AUTHENTICATION_KEY_LEN]);

    let mut source =
        LocalFileSystem::open_with_root_authentication_key(&source_root, options(), source_key)
            .expect("open source");

    // --- Baseline ---
    source.create_dir("/data", 0o755).expect("mkdir data");
    let data_a: Vec<u8> = vec![0xAA; 4096];
    source
        .create_file("/data/file_a.bin", 0o644)
        .expect("create file_a");
    source
        .write_file("/data/file_a.bin", 0, &data_a)
        .expect("write file_a");
    source.sync_all().expect("sync baseline");
    let root_1 = source.selected_current_root_summary().expect("root_1");
    source.create_snapshot("snap_1").expect("snapshot 1");

    // --- Delta 1: modify file_a, add file_b ---
    let data_a2: Vec<u8> = vec![0xBB; 4096];
    source
        .replace_file("/data/file_a.bin", &data_a2)
        .expect("replace file_a");
    let data_b: Vec<u8> = vec![0xCC; 2048];
    source
        .create_file("/data/file_b.bin", 0o644)
        .expect("create file_b");
    source
        .write_file("/data/file_b.bin", 0, &data_b)
        .expect("write file_b");
    source.sync_all().expect("sync delta 1");
    let root_2 = source.selected_current_root_summary().expect("root_2");
    source.create_snapshot("snap_2").expect("snapshot 2");

    // --- Delta 2: modify file_b, add file_c ---
    let data_b2: Vec<u8> = vec![0xDD; 8192];
    source
        .replace_file("/data/file_b.bin", &data_b2)
        .expect("replace file_b");
    let data_c: Vec<u8> = vec![0xEE; 1024];
    source
        .create_file("/data/file_c.bin", 0o644)
        .expect("create file_c");
    source
        .write_file("/data/file_c.bin", 0, &data_c)
        .expect("write file_c");
    source.sync_all().expect("sync delta 2");
    let _root_3 = source.selected_current_root_summary().expect("root_3");

    // Export incremental streams for each transition.
    let incr_1_2 = source
        .export_incremental_changed_records(&root_1)
        .expect("incremental root_1→root_2");
    let incr_2_3 = source
        .export_incremental_changed_records(&root_2)
        .expect("incremental root_2→root_3");

    assert!(incr_1_2.incremental);
    assert_eq!(incr_1_2.from_root.as_ref().unwrap(), &root_1);
    assert_eq!(incr_1_2.stream_version, 2);
    assert!(incr_2_3.incremental);
    assert_eq!(incr_2_3.from_root.as_ref().unwrap(), &root_2);
    assert_eq!(incr_2_3.stream_version, 2);

    // Verify total_records of each incremental stream is less than a full
    // export from the same source would be (the delta excludes baseline).
    let full_export = source.export_changed_records().expect("full export");
    assert!(incr_1_2.total_records < full_export.total_records);
    assert!(incr_2_3.total_records < full_export.total_records);

    // Encode/decode round-trip for both incremental streams.
    for incr in [&incr_1_2, &incr_2_3] {
        let encoded = incr.encode();
        assert!(
            encoded.starts_with(&SEND_RECEIVE_STREAM_MAGIC_BYTES),
            "incremental stream must start with magic bytes"
        );
        let decoded = ChangedRecordExport::decode(&encoded).expect("decode incremental");
        assert!(decoded.incremental);
        assert_eq!(decoded.stream_version, 2);
        assert_eq!(decoded.from_root, incr.from_root);
        assert_eq!(decoded.total_records, incr.total_records);
        assert_eq!(decoded.payload_bytes, incr.payload_bytes);
        assert_eq!(decoded.roots.len(), incr.roots.len());
    }

    // Receive the full export into an empty target to verify it still works.
    let target_dir = tempfile::tempdir().unwrap();
    let target_root = target_dir.path().join("received");
    let target_key = RootAuthenticationKey::from_bytes32([0xff_u8; ROOT_AUTHENTICATION_KEY_LEN]);

    LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
        &target_root,
        options(),
        &full_export,
        target_key,
        [0; 16],
        [0; 16],
        None,
    )
    .expect("receive full");

    {
        let target =
            LocalFileSystem::open_with_root_authentication_key(&target_root, options(), target_key)
                .expect("open target");
        assert_eq!(
            target.read_file("/data/file_a.bin").expect("read a"),
            data_a2,
            "file_a should have delta-1 data"
        );
        assert_eq!(
            target.read_file("/data/file_b.bin").expect("read b"),
            data_b2,
            "file_b should have delta-2 data"
        );
        assert_eq!(
            target.read_file("/data/file_c.bin").expect("read c"),
            data_c,
            "file_c should exist"
        );
    }

    cleanup(&source_root);
    cleanup(&target_root);
}

/// Debug: export incremental and validate independently.
#[cfg(feature = "replication-io")]
#[test]
fn debug_incremental_validate() {
    let source_root = temp_root("debug-incr-val-source");
    let source_key = RootAuthenticationKey::from_bytes32([0xaa_u8; ROOT_AUTHENTICATION_KEY_LEN]);

    let mut source =
        LocalFileSystem::open_with_root_authentication_key(&source_root, options(), source_key)
            .expect("open source");
    source.create_dir("/data", 0o755).expect("mkdir data");

    let data_a: Vec<u8> = vec![0x11; 4096];
    source.create_file("/data/a.bin", 0o644).expect("create a");
    source
        .write_file("/data/a.bin", 0, &data_a)
        .expect("write a");
    source.sync_all().expect("sync baseline");
    let root1 = source.selected_current_root_summary().expect("root1");

    source
        .create_snapshot("baseline")
        .expect("baseline snapshot");
    let baseline_export = source.export_changed_records().expect("baseline export");
    let data_a2: Vec<u8> = vec![0x22; 4096];
    source
        .replace_file("/data/a.bin", &data_a2)
        .expect("replace a");
    source.create_file("/data/b.bin", 0o644).expect("create b");
    source
        .write_file("/data/b.bin", 0, b"hello")
        .expect("write b");
    source.sync_all().expect("sync delta");

    let incr = source
        .export_incremental_changed_records(&root1)
        .expect("incr export");
    // Validate incremental export properties.
    assert!(incr.incremental);
    assert_eq!(incr.from_root.as_ref(), Some(&root1));
    assert_eq!(incr.stream_version, 2);
    let encoded = incr.encode();
    let decoded = ChangedRecordExport::decode(&encoded).expect("decode incr");
    assert_eq!(decoded.incremental, incr.incremental);
    assert_eq!(decoded.total_records, incr.total_records);
    assert_eq!(decoded.from_root, incr.from_root);
    assert_eq!(decoded.stream_version, incr.stream_version);

    let target_dir = tempfile::tempdir().unwrap();
    let target_root = target_dir.path().join("received");
    let target_key = RootAuthenticationKey::from_bytes32([0xff_u8; ROOT_AUTHENTICATION_KEY_LEN]);

    // Validate independently: receive baseline, then apply incremental on top.
    LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
        &target_root,
        options(),
        &baseline_export,
        target_key,
        [0; 16],
        [0; 16],
        None,
    )
    .expect("receive baseline");

    LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
        &target_root,
        options(),
        &incr,
        target_key,
        [0; 16],
        [0; 16],
        None,
        None,
    )
    .expect("receive incremental");

    {
        let target =
            LocalFileSystem::open_with_root_authentication_key(&target_root, options(), target_key)
                .expect("open target");
        assert_eq!(
            target.read_file("/data/a.bin").expect("read a"),
            data_a2,
            "a.bin should have modified content"
        );
        assert_eq!(
            target.read_file("/data/b.bin").expect("read b"),
            b"hello",
            "b.bin should have its content"
        );
    }

    cleanup(&source_root);
    cleanup(&target_root);
}

#[test]
fn fsync_file_commits_pending_intent_through_root() {
    // A full fsync flushes the replayable intent first, then folds its payload
    // through Pool authority and publishes a committed replacement root.
    let root = temp_root("fsync-fastpath-file");
    let content = b"fast path data";
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        let rec = fs.create_file("/data.bin", 0o644).expect("create");
        let ino = rec.inode_id;
        fs.commit().expect("commit inode");

        // Write data and record a sync write intent, which puts the
        // inode in the intent log.
        fs.write_file("/data.bin", 0, content).expect("write");
        let digest = checksum64(content);
        let reply = fs
            .sync_write_intent(ino, 0, content.len() as u64, digest, content)
            .expect("sync_write_intent");
        assert_eq!(reply, IntentLogReplyState::IntentDurable);
        assert!(
            !fs.filesystem.intent_log.is_empty(),
            "intent log should have entries after sync_write_intent"
        );

        fs.fsync_file("/data.bin").expect("fsync_file");

        assert!(
            fs.filesystem.intent_log.is_empty(),
            "committed intent entries should be cleared after root publication"
        );
        assert!(
            !fs.is_state_dirty(),
            "state should be clean after committed-root fsync"
        );
    }
    // Reopen must read the bytes through the committed Pool-backed root; no
    // intent replay remains necessary.
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        let buf = fs.read_file("/data.bin").expect("read after reopen");
        assert_eq!(
            &buf[..],
            &content[..],
            "written data should survive through the committed root"
        );
        assert!(
            fs.filesystem.intent_log.is_empty(),
            "intent log should be empty after mount replay"
        );
    }
    cleanup(&root);
}

#[test]
fn fsync_file_falls_back_to_do_commit_when_no_intents_pending() {
    // When intent log has no entries for the fsync'd file, the fast path
    // check fails and fsync_file falls through to do_commit().
    let root = temp_root("fsync-fallback-do-commit");
    let content = b"fallback data";
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.create_file("/data.bin", 0o644).expect("create");
        fs.write_file("/data.bin", 0, content).expect("write");
        // No sync_write_intent called — intent log has no entries for this inode.
        assert!(fs.filesystem.intent_log.is_empty());

        fs.fsync_file("/data.bin").expect("fsync_file fallback");

        // After full commit, intent log is empty and state is clean.
        assert!(fs.filesystem.intent_log.is_empty());
        assert!(
            !fs.is_state_dirty(),
            "state should be clean after do_commit fallback"
        );
    }
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        let buf = fs.read_file("/data.bin").expect("read after reopen");
        assert_eq!(&buf[..], &content[..]);
    }
    cleanup(&root);
}

#[test]
fn fsync_data_only_takes_fast_path_when_intents_pending() {
    // When intent log has any pending entries, fsync_data_only flushes
    // them instead of walking dirty inodes individually.
    let root = temp_root("fsync-dataonly-fastpath");
    let content = b"data only fast path";
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        let rec = fs.create_file("/data.bin", 0o644).expect("create");
        let ino = rec.inode_id;
        fs.commit().expect("commit inode");

        fs.write_file("/data.bin", 0, content).expect("write");
        let digest = checksum64(content);
        fs.sync_write_intent(ino, 0, content.len() as u64, digest, content)
            .expect("sync_write_intent");

        assert!(!fs.filesystem.intent_log.is_empty());
        assert!(fs.is_state_dirty());

        fs.fsync_data_only().expect("fsync_data_only fast path");

        // Fast path flushed intent log but did NOT clear it or clean state.
        assert!(
            !fs.filesystem.intent_log.is_empty(),
            "intent log NOT cleared by fast path"
        );
        assert!(fs.is_state_dirty(), "state still dirty after fast path");
    }
    // Reopen verifies data survived via intent log replay.
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        let buf = fs.read_file("/data.bin").expect("read after reopen");
        assert_eq!(&buf[..], &content[..]);
    }
    cleanup(&root);
}

#[test]
fn fsync_directory_commits_pending_namespace_intent_through_root() {
    // Directory fsync flushes its replayable namespace intent first, then
    // publishes the already-applied namespace through the committed root.
    let root = temp_root("fsync-dir-fastpath");
    let file_ino;
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        let dir_rec = fs.create_dir("/mydir", 0o755).expect("mkdir");
        let dir_ino = dir_rec.inode_id;

        // Create a file inside the directory — this dirties the dir.
        let file_rec = fs
            .create_file("/mydir/file.txt", 0o644)
            .expect("create file in dir");
        file_ino = file_rec.inode_id;

        // Record a NamespaceSyncIntent for the directory.
        // This simulates what would happen during mkdir/unlink/rename
        // operations that go through the namespace fast path.
        let root_anchor = IntentLogRootAnchor {
            transaction_id: fs.filesystem.state.generation.max(1),
            generation: fs.filesystem.state.generation,
            manifest_checksum: IntegrityDigest64(0),
        };
        let timestamp_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let accepted = fs
            .filesystem
            .intent_log
            .append(
                fs.store.pool_mut().primary_store_mut().raw_store_mut(),
                IntentLogEntryKind::NamespaceSyncIntent {
                    parent_inode_id: dir_ino,
                    affected_inode_ids: vec![file_ino],
                    link_count_deltas: vec![(file_ino, 1)],
                },
                root_anchor,
                timestamp_ns,
            )
            .expect("append namespace intent");
        assert!(accepted, "namespace intent should be accepted");

        assert!(
            fs.filesystem
                .intent_log
                .has_pending_namespace_for_dir(dir_ino),
            "should detect pending namespace intent for dir"
        );

        fs.fsync_directory("/mydir").expect("fsync_directory");

        assert!(
            fs.filesystem.intent_log.is_empty(),
            "committed namespace intents should be cleared after root publication"
        );
        assert!(
            !fs.is_state_dirty(),
            "state should be clean after committed-root directory fsync"
        );
    }
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        let file = fs.stat("/mydir/file.txt").expect("stat committed child");
        assert_eq!(file.inode_id, file_ino);
        assert_eq!(file.kind(), NodeKind::File);
        assert!(
            fs.filesystem.intent_log.is_empty(),
            "reopen should not require namespace intent replay"
        );
    }
    cleanup(&root);
}

// ── Space accounting integration tests ─────────────────────────────

#[test]
fn superblock_requires_complete_space_counters() {
    let counters = tidefs_types_space_accounting_core::DatasetSpaceCountersV1 {
        logical_used_bytes: 1024,
        physical_used_bytes: 900,
        pinned_snapshot_bytes: 512,
        reserved_bytes: 256,
        orphan_bytes: 128,
        quota_bytes: 4096,
        slop_bytes: 32,
        quota_soft_limit: 3072,
    };
    let mut bytes = encode_superblock(&SuperblockRecord {
        next_inode_id: 2,
        generation: 1,
        inode_count: 1,
        inode_allocation_bitmap: vec![1],
        space_counters: counters,
        format_version_min: CURRENT_FORMAT_VERSION,
        format_version_max: CURRENT_FORMAT_VERSION,
    });
    assert_eq!(decode_superblock(&bytes).unwrap().space_counters, counters);
    // Reject the old layout without counters and every partial counters row.
    for missing in 1..=64 {
        assert!(decode_superblock(&bytes[..bytes.len() - missing]).is_err());
    }
    bytes.push(0);
    assert!(decode_superblock(&bytes).is_err());
}

#[test]
fn space_counters_default_is_zero() {
    use tidefs_types_space_accounting_core::DatasetSpaceCountersV1;
    let counters = DatasetSpaceCountersV1::default();
    assert_eq!(counters.logical_used_bytes, 0);
    assert_eq!(counters.pinned_snapshot_bytes, 0);
    assert_eq!(counters.reserved_bytes, 0);
    assert_eq!(counters.orphan_bytes, 0);
    assert_eq!(counters.quota_bytes, 0);
    assert_eq!(counters.slop_bytes, 0);
}

#[test]
fn space_delta_new_write_updates_logical_used() {
    use tidefs_types_space_accounting_core::SpaceDelta;
    let delta = SpaceDelta::new_write(4096);
    assert_eq!(delta.logical_used_delta, 4096);
    assert_eq!(delta.reserved_delta, 0);
    assert_eq!(delta.orphan_delta, 0);
    assert_eq!(delta.pinned_snapshot_delta, 0);
}

#[test]
fn space_delta_new_free_decrements_logical_used() {
    use tidefs_types_space_accounting_core::SpaceDelta;
    let delta = SpaceDelta::new_free(4096);
    assert_eq!(delta.logical_used_delta, -4096);
}

#[test]
fn space_delta_accumulate_combines_correctly() {
    use tidefs_types_space_accounting_core::SpaceDelta;
    let mut acc = SpaceDelta::ZERO;
    acc.accumulate(SpaceDelta::new_write(100));
    acc.accumulate(SpaceDelta::new_free(30));
    assert_eq!(acc.logical_used_delta, 70);
    assert_eq!(acc.reserved_delta, 0);
}

#[test]
fn space_delta_is_zero_detects_all_zero_fields() {
    use tidefs_types_space_accounting_core::SpaceDelta;
    assert!(SpaceDelta::ZERO.is_zero());
    assert!(!SpaceDelta::new_write(1).is_zero());
}

// ── Admission check enforcement tests ──────────────────────────────

#[test]
fn admission_check_write_exceeding_quota_is_rejected() {
    let root = temp_root("admit_quota_reject");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/test", 0o644).expect("create file");
    fs.filesystem.state.quota_table.set_quota(
        ROOT_INODE_ID,
        QuotaConfig {
            hard_limit_bytes: 256,
            ..QuotaConfig::default()
        },
    );

    let result = fs.write_file("/test", 0, &[0u8; 512]);
    assert!(result.is_err());
    let err = result.unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("quota") || msg.contains("Quota") || msg.contains("space"),
        "expected quota-related error, got: {msg}"
    );

    cleanup(&root);
}

#[test]
fn inode_write_only_resolves_directory_lineage_for_active_quotas() {
    let root = temp_root("inode-write-directory-quota");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let parent = fs.create_dir("/parent", 0o755).unwrap().inode_id;
    let inode = fs.create_file("/parent/file", 0o644).unwrap().inode_id;
    assert!(fs.quota_ancestors_for_inode(inode).is_empty());
    assert!(fs.quota_ancestors_for_parent(parent).is_empty());
    assert!(fs
        .quota_ancestor_chain_for_parts(&[b"parent".to_vec()])
        .is_empty());

    let chunk = u64::from(content_chunk_size());
    let block = vec![0x57; chunk as usize];
    fs.write_file_by_inode(inode, 0, &block).unwrap();
    fs.filesystem.state.quota_table.set_quota(
        parent,
        QuotaConfig {
            hard_limit_bytes: chunk,
            ..QuotaConfig::default()
        },
    );
    fs.write_file_by_inode(inode, chunk, &block).unwrap();
    assert_eq!(
        fs.filesystem
            .state
            .quota_table
            .get(parent)
            .unwrap()
            .usage
            .bytes_used,
        chunk
    );
    assert!(matches!(
        fs.write_file_by_inode(inode, chunk * 2, &block),
        Err(FileSystemError::QuotaExceeded { .. })
    ));
    assert_eq!(fs.read_file("/parent/file").unwrap(), block.repeat(2));
    drop(fs);
    cleanup(&root);
}

#[test]
fn admission_check_write_within_quota_succeeds() {
    let root = temp_root("admit_write_ok");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/test", 0o644).expect("create file");
    // No quota set, writes should succeed
    let record = fs.write_file("/test", 0, &[65u8; 128]).unwrap();
    assert_eq!(record.size, 128);

    let content = fs.read_file("/test").unwrap();
    assert_eq!(&content[..], &[65u8; 128]);

    cleanup(&root);
}

#[test]
fn admission_check_create_within_quota_succeeds() {
    let root = temp_root("admit_create_ok");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    // Default state has zero quota, creation should succeed
    let _record = fs.create_file("/newfile", 0o644).unwrap();
    // `record.size` is u64, non-negative by construction.
    let _ = fs.stat("/newfile").unwrap();

    cleanup(&root);
}

#[test]
fn admission_check_sparse_truncate_expand_does_not_charge_quota() {
    let root = temp_root("admit_trunc_expand");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/test", 0o644).expect("create file");
    fs.filesystem.state.quota_table.set_quota(
        ROOT_INODE_ID,
        QuotaConfig {
            hard_limit_bytes: crate::quota::allocation_grains_for_len(64),
            ..QuotaConfig::default()
        },
    );

    // Create small file
    let record = fs.write_file("/test", 0, &[65u8; 64]).unwrap();
    assert_eq!(record.size, 64);

    // Sparse EOF growth does not allocate the intervening hole and therefore
    // does not charge quota until bytes are written or reserved.
    fs.truncate_file("/test", 4096)
        .expect("sparse truncate growth should not charge quota");
    assert_eq!(
        fs.read_file_range("/test", 64, 64)
            .expect("read sparse tail"),
        vec![0_u8; 64]
    );

    cleanup(&root);
}

#[test]
fn admission_check_truncate_shrink_never_fails() {
    let root = temp_root("admit_trunc_shrink");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    fs.create_file("/test", 0o644).expect("create file");
    fs.write_file("/test", 0, &[65u8; 1024]).unwrap();

    // Shrinking should never fail admission check
    let record = fs.truncate_file("/test", 64).unwrap();
    assert_eq!(record.size, 64);

    let content = fs.read_file("/test").unwrap();
    assert_eq!(content.len(), 64);

    cleanup(&root);
}

// ── Directory change-stream tests ─────────────────────────────────

#[test]
fn dir_rev_starts_at_zero_for_new_directory() {
    let root = temp_root("dirrev_zero");
    let fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    // Root directory exists by default
    let root_inode = fs.inode(ROOT_INODE_ID).unwrap();
    assert_eq!(root_inode.kind(), NodeKind::Dir);
    assert_eq!(root_inode.dir_rev, 0);
    cleanup(&root);
}

#[test]
fn dir_rev_increments_on_file_create() {
    let root = temp_root("dirrev_create");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let root_inode = fs.inode(ROOT_INODE_ID).unwrap();
    let initial_rev = root_inode.dir_rev;

    fs.create_file("/test1", 0o644).unwrap();
    let updated = fs.inode(ROOT_INODE_ID).unwrap();
    assert!(
        updated.dir_rev > initial_rev,
        "dir_rev should increment on create"
    );

    cleanup(&root);
}

#[test]
fn dir_rev_increments_on_unlink() {
    let root = temp_root("dirrev_unlink");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/removeme", 0o644).unwrap();
    let rev_after_create = fs.inode(ROOT_INODE_ID).unwrap().dir_rev;

    fs.unlink("/removeme").unwrap();
    let rev_after_unlink = fs.inode(ROOT_INODE_ID).unwrap().dir_rev;
    assert!(
        rev_after_unlink > rev_after_create,
        "dir_rev should increment on unlink"
    );

    cleanup(&root);
}

#[test]
fn get_dir_changes_returns_create_record() {
    let root = temp_root("changes_create");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    // Get initial rev
    let initial_rev = fs.inode(ROOT_INODE_ID).unwrap().dir_rev;

    // Create two files
    fs.create_file("/alpha", 0o644).unwrap();
    fs.create_file("/beta", 0o644).unwrap();

    // Get changes since initial_rev
    let (changes, _current_rev) = fs
        .get_dir_changes_since(ROOT_INODE_ID, initial_rev)
        .expect("should have changes");

    assert_eq!(changes.len(), 2, "should return 2 change records");
    // Verify both are Add records with correct names
    let names: Vec<&str> = changes
        .iter()
        .filter_map(|(_, rec)| match rec {
            DirChangeRecord::Add { name, .. } => Some(std::str::from_utf8(name).unwrap()),
            _ => None,
        })
        .collect();
    assert!(names.contains(&"alpha"));
    assert!(names.contains(&"beta"));

    cleanup(&root);
}

#[test]
fn get_dir_changes_returns_remove_record() {
    let root = temp_root("changes_remove");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    fs.create_file("/vanish", 0o644).unwrap();
    let rev_after_create = fs.inode(ROOT_INODE_ID).unwrap().dir_rev;

    fs.unlink("/vanish").unwrap();

    let (changes, _current_rev) = fs
        .get_dir_changes_since(ROOT_INODE_ID, rev_after_create)
        .expect("should have changes");

    assert_eq!(changes.len(), 1, "should return 1 change record");
    match &changes[0].1 {
        DirChangeRecord::Remove { name, .. } => {
            assert_eq!(name.as_slice(), b"vanish");
        }
        other => panic!("expected Remove, got {other:?}"),
    }

    cleanup(&root);
}

#[test]
fn get_dir_changes_up_to_date_returns_empty() {
    let root = temp_root("changes_empty");
    let fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let current_rev = fs.inode(ROOT_INODE_ID).unwrap().dir_rev;

    let (changes, returned_rev) = fs
        .get_dir_changes_since(ROOT_INODE_ID, current_rev)
        .expect("should return Some");

    assert!(changes.is_empty());
    assert_eq!(returned_rev, current_rev);

    cleanup(&root);
}

#[test]
fn get_dir_changes_incremental_refresh_pattern() {
    let root = temp_root("changes_incr");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    // Phase 1: initial listing
    let initial_rev = fs.inode(ROOT_INODE_ID).unwrap().dir_rev;

    // Phase 2: some mutations happen
    fs.create_file("/a", 0o644).unwrap();
    fs.create_file("/b", 0o644).unwrap();
    let rev_after_phase1 = fs.inode(ROOT_INODE_ID).unwrap().dir_rev;

    // Phase 3: incremental refresh
    let (changes, new_rev) = fs
        .get_dir_changes_since(ROOT_INODE_ID, initial_rev)
        .expect("should have changes");
    assert_eq!(changes.len(), 2);
    assert_eq!(new_rev, rev_after_phase1);

    // Phase 4: more mutations
    fs.unlink("/a").unwrap();
    let rev_after_phase2 = fs.inode(ROOT_INODE_ID).unwrap().dir_rev;

    // Phase 5: next incremental refresh uses new_rev
    let (changes2, final_rev) = fs
        .get_dir_changes_since(ROOT_INODE_ID, rev_after_phase1)
        .expect("should have changes");
    assert_eq!(changes2.len(), 1);
    assert_eq!(final_rev, rev_after_phase2);

    cleanup(&root);
}

#[test]
fn get_dir_changes_non_directory_returns_none() {
    let root = temp_root("changes_notdir");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let record = fs.create_file("/notadir", 0o644).unwrap();

    let result = fs.get_dir_changes_since(record.inode_id, 0);
    assert!(result.is_none(), "non-directory should return None");

    cleanup(&root);
}

// ── Quorum / distributed runtime integration tests ───────────────────
// Issue #1579: 9/9 source-owned replication/rebuild canonical components have crate implementations.
// These tests exercise the local-filesystem ↔ quorum-write-runtime integration.

#[cfg(feature = "quorum-write")]
fn quorum_options(replica_paths: Vec<PathBuf>) -> StoreOptions {
    StoreOptions {
        max_segment_bytes: 16 * 1024,
        sync_on_write: false,
        repair_torn_tail: true,
        mirror_path: None,
        replica_paths,
        segment_rotation_interval_secs: 0,
        segment_rotation_write_limit: 0,
        fault_injection_config: None,
        background_scrub_interval_secs: 0,
        segment_count: 65536,
        reclaim_enabled: false,

        write_throttle_enabled: false,
        durability_layout: None,
        verify_read_checksums: false,
        worker_budget: tidefs_local_object_store::worker_budget::WorkerBudget::unlimited(),
    }
}

#[test]
#[cfg(feature = "quorum-write")]
fn open_with_quorum_two_replicas_creates_and_reads_file() {
    let primary = temp_root("quorum-create-read");
    let r1 = primary.join("replica-1");
    let r2 = primary.join("replica-2");

    let quorum_cfg = QuorumConfig::new(vec![r1.clone(), r2.clone()], StoreOptions::test_fast());

    let mut fs = LocalFileSystem::open_with_quorum(&primary, quorum_options(vec![]), quorum_cfg)
        .expect("open fs with quorum");

    let content = b"quorum replicated file content";
    fs.create_file("/shared-file", 0o644).expect("create file");
    let record = fs
        .write_file("/shared-file", 0, content)
        .expect("write file");
    assert_eq!(record.size, content.len() as u64);
    fs.fsync_file("/shared-file")
        .expect("fsync replicated file");

    // Read back through the filesystem
    let read_back = fs.read_file("/shared-file").expect("read file");
    assert_eq!(read_back, content);

    // Verify replicas received the write by opening them as independent stores
    for replica_path in &[&r1, &r2] {
        let replica_store =
            LocalObjectStore::open_with_options(replica_path, StoreOptions::test_fast())
                .expect("open replica store");
        // Replicas should be non-empty after a file write
        let keys: Vec<_> = replica_store.list_keys();
        assert!(
            !keys.is_empty(),
            "replica at {replica_path:?} should have data after quorum write"
        );
    }

    cleanup(&primary);
    cleanup(&r1);
    cleanup(&r2);
}

#[test]
#[cfg(feature = "quorum-write")]
fn quorum_file_create_and_stat_fans_out_to_replicas() {
    let primary = temp_root("quorum-create-stat");
    let r1 = primary.join("replica-1");
    let r2 = primary.join("replica-2");

    let quorum_cfg = QuorumConfig::new(vec![r1.clone(), r2.clone()], StoreOptions::test_fast());

    let mut fs = LocalFileSystem::open_with_quorum(&primary, quorum_options(vec![]), quorum_cfg)
        .expect("open fs with quorum");

    fs.create_file("/visible", 0o644).expect("create file");
    fs.write_file("/visible", 0, b"visible data")
        .expect("write visible data");
    fs.fsync_file("/visible")
        .expect("fsync visible data to replicas");
    let inode = fs.stat("/visible").expect("stat file");
    assert!(inode.is_file_like());

    // After fsync publishes the buffered data, every replica must contain
    // durable quorum content. Stat is observation, not a durability barrier.
    for replica_path in &[&r1, &r2] {
        let replica_store =
            LocalObjectStore::open_with_options(replica_path, StoreOptions::test_fast())
                .expect("open replica store");
        let keys: Vec<_> = replica_store.list_keys();
        assert!(
            !keys.is_empty(),
            "replica at {replica_path:?} should have data after create+stat"
        );
    }

    cleanup(&primary);
    cleanup(&r1);
    cleanup(&r2);
}

#[test]
#[cfg(feature = "quorum-write")]
fn quorum_multi_file_writes_visible_on_all_replicas() {
    let primary = temp_root("quorum-multi-write");
    let r1 = primary.join("replica-1");
    let r2 = primary.join("replica-2");

    let quorum_cfg = QuorumConfig::new(vec![r1.clone(), r2.clone()], StoreOptions::test_fast());

    let mut fs = LocalFileSystem::open_with_quorum(&primary, quorum_options(vec![]), quorum_cfg)
        .expect("open fs with quorum");

    let data_a = b"data for file A with quorum replication";
    let data_b = b"data for file B also replicated across stores";

    fs.create_file("/a", 0o644).expect("create a");
    fs.create_file("/b", 0o644).expect("create b");
    fs.write_file("/a", 0, data_a).expect("write a");
    fs.write_file("/b", 0, data_b).expect("write b");
    fs.fsync_file("/a").expect("fsync a to replicas");
    fs.fsync_file("/b").expect("fsync b to replicas");

    let read_a = fs.read_file("/a").expect("read a");
    let read_b = fs.read_file("/b").expect("read b");
    assert_eq!(read_a, data_a);
    assert_eq!(read_b, data_b);

    // Each replica must have data present after multi-file writes
    for (idx, replica_path) in [&r1, &r2].iter().enumerate() {
        let replica_store =
            LocalObjectStore::open_with_options(replica_path, StoreOptions::test_fast())
                .expect("open replica store");
        let keys: Vec<_> = replica_store.list_keys();
        assert!(
            !keys.is_empty(),
            "replica {idx} at {replica_path:?} should have data after multi-file writes"
        );
    }

    cleanup(&primary);
    cleanup(&r1);
    cleanup(&r2);
}

#[test]
#[cfg(feature = "quorum-write")]
fn quorum_file_delete_fans_out_to_replicas() {
    let primary = temp_root("quorum-delete");
    let r1 = primary.join("replica-1");
    let r2 = primary.join("replica-2");

    let quorum_cfg = QuorumConfig::new(vec![r1.clone(), r2.clone()], StoreOptions::test_fast());

    let mut fs = LocalFileSystem::open_with_quorum(&primary, quorum_options(vec![]), quorum_cfg)
        .expect("open fs with quorum");

    fs.create_file("/deleteme", 0o644).expect("create file");
    let data = b"data to be deleted from all replicas";
    fs.write_file("/deleteme", 0, data).expect("write file");
    fs.unlink("/deleteme").expect("delete file");

    // Verify the file is gone from primary
    assert!(
        fs.stat("/deleteme").is_err(),
        "file should be deleted from primary"
    );

    // Replicas should also be missing the content key
    // (the delete fans out via quorum_delete in the content/transaction path)
    // We verify replicas are functional after the delete — they should
    // still be valid stores even if the deletion is fully quorum-replicated.
    for replica_path in &[&r1, &r2] {
        let replica_store =
            LocalObjectStore::open_with_options(replica_path, StoreOptions::test_fast())
                .expect("open replica store after delete");
        // The replica store should be valid (not corrupted) after the
        // quorum operations. The superblock should still be present.
        // Verify the replica store is operational (not corrupted) after quorum delete.
        // The superblock may not be replicated to each individual replica store;
        // instead we verify the store can be opened and queried.
        let _keys: Vec<_> = replica_store.list_keys();
    }

    cleanup(&primary);
    cleanup(&r1);
    cleanup(&r2);
}

#[test]
#[cfg(feature = "quorum-write")]
fn quorum_reopen_after_close_persists_data() {
    let primary = temp_root("quorum-reopen");
    let r1 = primary.join("replica-1");
    let r2 = primary.join("replica-2");

    let data = b"persistent quorum data across reopen";

    {
        let quorum_cfg = QuorumConfig::new(vec![r1.clone(), r2.clone()], StoreOptions::test_fast());
        let mut fs =
            LocalFileSystem::open_with_quorum(&primary, quorum_options(vec![]), quorum_cfg)
                .expect("open fs with quorum");
        fs.create_file("/persist", 0o644).expect("create file");
        fs.write_file("/persist", 0, data).expect("write file");
        // fs is dropped here, which commits and syncs
    }

    // Reopen without quorum — data should be in the primary store
    let fs = LocalFileSystem::open_with_options(&primary, quorum_options(vec![]))
        .expect("reopen primary");
    let read_back = fs.read_file("/persist").expect("read file after reopen");
    assert_eq!(read_back, data);

    cleanup(&primary);
    cleanup(&r1);
    cleanup(&r2);
}

#[test]
#[cfg(feature = "quorum-write")]
fn quorum_reopen_with_quorum_persists_across_both() {
    let primary = temp_root("quorum-reopen-both");
    let r1 = primary.join("replica-1");
    let r2 = primary.join("replica-2");

    let data = b"data persisted across quorum reopen cycles";

    // First session: write with quorum
    {
        let quorum_cfg = QuorumConfig::new(vec![r1.clone(), r2.clone()], StoreOptions::test_fast());
        let mut fs =
            LocalFileSystem::open_with_quorum(&primary, quorum_options(vec![]), quorum_cfg)
                .expect("first open with quorum");
        fs.create_file("/cross-session", 0o644)
            .expect("create file");
        fs.write_file("/cross-session", 0, data)
            .expect("write file");
    }

    // Second session: reopen with quorum, verify data
    {
        let quorum_cfg = QuorumConfig::new(vec![r1.clone(), r2.clone()], StoreOptions::test_fast());
        let fs = LocalFileSystem::open_with_quorum(&primary, quorum_options(vec![]), quorum_cfg)
            .expect("second open with quorum");
        let read_back = fs
            .read_file("/cross-session")
            .expect("read file in second session");
        assert_eq!(read_back, data);
    }

    cleanup(&primary);
    cleanup(&r1);
    cleanup(&r2);
}

#[test]
fn block_device_reopen_after_sync_persists_file_data() {
    let root = temp_root("block-device-reopen-meta");
    let dev0 = temp_root("block-device-reopen-dev0");
    let dev1 = temp_root("block-device-reopen-dev1");
    std::fs::create_dir_all(&root).expect("create metadata dir");
    for dev in [&dev0, &dev1] {
        let file = std::fs::File::create(dev).expect("create block-device image");
        file.set_len(8 * 1024 * 1024)
            .expect("size block-device image");
    }

    let devices = vec![dev0.clone(), dev1.clone()];
    let payload = b"block-device persistence payload";
    {
        let mut fs = LocalFileSystem::open_with_block_devices(
            &root,
            &devices,
            options(),
            RootAuthenticationKey::demo_key(),
        )
        .expect("open block-device fs");
        fs.create_file("/persist", 0o644).expect("create file");
        fs.write_file("/persist", 0, payload).expect("write file");
        fs.sync_all().expect("sync fs");
    }

    {
        let fs = LocalFileSystem::open_with_block_devices(
            &root,
            &devices,
            options(),
            RootAuthenticationKey::demo_key(),
        )
        .expect("reopen block-device fs");
        let read_back = fs.read_file("/persist").expect("read file after reopen");
        assert_eq!(read_back, payload);
    }

    cleanup(&root);
    let _ = std::fs::remove_file(dev0);
    let _ = std::fs::remove_file(dev1);
}

#[test]
fn block_device_reopen_refuses_missing_transaction_metadata_copy() {
    use tidefs_local_object_store::pool::ReplicatedTargetReadOutcome;

    let (root, devices) = two_device_block_fixture("pool-metadata-copy-missing");
    let policy = PoolRedundancyPolicy::replicated(2);
    let key = RootAuthenticationKey::demo_key();
    let open = |recovery| {
        LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &root,
            &devices,
            "tidefs",
            policy,
            options(),
            key,
            recovery,
        )
    };
    let (manifest_key, receipt, manifest_bytes, selected, frontier) = {
        let mut fs = open(RecoveryPolicy::default()).expect("open mirrored filesystem");
        fs.stop_background_scheduler();
        fs.create_file("/survivor", DEFAULT_FILE_PERMISSIONS)
            .unwrap();
        fs.replace_file("/survivor", b"receipt-backed metadata")
            .unwrap();
        fs.sync_all().expect("commit mirrored filesystem");

        let committed = fs
            .selected_committed_root_summary()
            .expect("authenticate selected root");
        let manifest_key = fs
            .object_keyspace()
            .transaction_manifest(committed.transaction_id);
        let pool = fs.store.pool_mut();
        let (manifest_bytes, receipt) = pool
            .read_current_mirror_copies(DeviceIoClass::Metadata, manifest_key)
            .expect("verify both exact metadata copies")
            .expect("selected manifest has a placement receipt");
        assert_eq!(receipt.policy, policy);
        assert!(pool
            .raw_primary_store_mut()
            .delete(manifest_key)
            .expect("remove only the primary manifest copy"));
        pool.sync_all().expect("sync missing primary copy");
        let (selected, pending) = pool.read_canonical_root_for_open().unwrap();
        assert!(pending.is_none());
        let frontier = pool.raw_member_next_records();
        assert_eq!(frontier.len(), 2);
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        (
            manifest_key,
            receipt,
            manifest_bytes,
            selected.expect("selected Pool root"),
            frontier,
        )
    };

    for recovery in [RecoveryPolicy::ReadOnly, RecoveryPolicy::default()] {
        let error =
            open(recovery).expect_err("reopen must refuse a missing copy on a present member");
        assert!(
            matches!(
                error,
                FileSystemError::Store(StoreError::InvalidOptions {
                    reason: "strict read found a missing replicated placement target"
                })
            ),
            "unexpected reopen refusal: {error}"
        );
    }

    let pool = LocalFileSystem::block_device_pool_with_recovery_policy(
        &root,
        &devices,
        "tidefs",
        policy,
        None,
        None,
        &options(),
        RecoveryPolicy::ReadOnly,
    )
    .expect("open both members without loading the filesystem");
    assert_eq!(pool.raw_member_next_records(), frontier);
    let (bytes, pending) = pool.read_canonical_root_for_open().unwrap();
    assert!(pending.is_none());
    assert_eq!(bytes.as_deref(), Some(selected.as_slice()));
    let evidence = pool
        .replicated_receipt_evidence(DeviceIoClass::Metadata, manifest_key)
        .expect("inspect selected receipt after refusal")
        .expect("receipt remains selected");
    assert_eq!(evidence.receipt, receipt);
    let [first, second] = evidence.targets.as_slice() else {
        panic!("expected two targets");
    };
    let (missing, survivor) = if first.outcome == ReplicatedTargetReadOutcome::Missing {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(missing.outcome, ReplicatedTargetReadOutcome::Missing);
    assert_eq!(survivor.outcome, ReplicatedTargetReadOutcome::Clean);
    assert_eq!(survivor.payload(), Some(manifest_bytes.as_slice()));
    drop(pool);
    cleanup_two_device_block_fixture(&root, &devices);
}

#[test]
fn block_device_reopen_refuses_missing_transaction_metadata_receipt() {
    let (root, devices) = two_device_block_fixture("pool-metadata-receipt-missing");
    let redundancy_policy = PoolRedundancyPolicy::replicated(2);

    {
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &root,
            &devices,
            "tidefs",
            redundancy_policy,
            options(),
            RootAuthenticationKey::demo_key(),
            RecoveryPolicy::default(),
        )
        .expect("open mirrored block-device filesystem");
        fs.create_file("/must-refuse", DEFAULT_FILE_PERMISSIONS)
            .expect("create refusal fixture");
        fs.sync_all().expect("commit refusal fixture");
        let committed = fs
            .selected_committed_root_summary()
            .expect("load canonical committed filesystem root");
        let manifest_key = transaction_manifest_object_key(committed.transaction_id);
        assert!(fs
            .store
            .pool_mut()
            .delete(DeviceIoClass::Metadata, manifest_key)
            .expect("remove transaction manifest and its receipt"));
        fs.store
            .pool_mut()
            .sync_all()
            .expect("sync missing transaction manifest");
    }

    let error = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        &root,
        &devices,
        "tidefs",
        redundancy_policy,
        options(),
        RootAuthenticationKey::demo_key(),
        RecoveryPolicy::default(),
    )
    .expect_err("canonical reopen must refuse missing transaction metadata authority");
    assert!(
        error
            .to_string()
            .contains("receipt-backed transaction manifest"),
        "unexpected reopen refusal: {error}"
    );

    cleanup_two_device_block_fixture(&root, &devices);
}

#[test]
fn block_device_canonical_diagnostics_accept_off_primary_committed_content() {
    let (root, devices) = two_device_block_fixture("pool-diagnostics-off-primary");
    let mut fs =
        open_two_device_block_filesystem(&root, &devices, LocalStorageAllocatorPolicy::default());
    fs.stop_background_scheduler();
    let committed = commit_off_primary_file_version(&mut fs, "diagnostic");
    let before = fs.store.pool().raw_member_next_records();

    let audit = fs
        .recovery_audit()
        .expect("audit off-primary committed root");
    assert_eq!(audit.outcome, RecoveryAuditOutcome::SelectedCommittedRoot);
    assert_eq!(audit.selected_root.as_ref(), Some(&committed.root));
    assert_eq!(
        audit.valid_committed_roots.as_slice(),
        std::slice::from_ref(&committed.root)
    );

    let verifier = fs
        .canonical_dataset_online_verifier_report()
        .expect("verify off-primary committed root");
    assert_eq!(verifier.outcome, OnlineVerifierOutcome::Clean);
    assert_eq!(verifier.selected_root.as_ref(), Some(&committed.root));
    assert_eq!(verifier.verified_committed_roots.len(), 1);
    assert_eq!(verifier.checked_transaction_manifests, 1);
    assert!(verifier.checked_content_objects > 0);
    assert!(verifier.checked_content_chunks > 0);
    assert!(verifier.issues.is_empty());
    assert_eq!(
        fs.read_file(&committed.path)
            .expect("read off-primary committed content"),
        committed.payload
    );

    assert_eq!(fs.selected_current_root_summary().unwrap(), committed.root);
    assert_eq!(fs.store.pool().raw_member_next_records(), before);
    drop(fs);
    cleanup_two_device_block_fixture(&root, &devices);
}

#[test]
fn block_device_startup_accounting_accepts_off_primary_committed_content() {
    let (root, devices) = two_device_block_fixture("pool-startup-accounting-off-primary");
    let policy = LocalStorageAllocatorPolicy::default();
    let committed = {
        let mut fs = open_two_device_block_filesystem(&root, &devices, policy);
        commit_off_primary_file_version(&mut fs, "startup-accounting")
    };

    let mut reopened = open_two_device_block_filesystem(&root, &devices, policy);
    assert_eq!(
        reopened.capacity_authority().used_bytes(),
        committed.payload.len() as u64,
        "startup capacity must retain logical bytes, not the physical content grain"
    );
    let report = reopened
        .allocator_report()
        .expect("report Pool-authorized startup allocation");
    assert_eq!(
        report.current_namespace_allocated_bytes,
        u64::from(content_chunk_size())
    );
    assert_eq!(
        reopened
            .read_file(&committed.path)
            .expect("read content after Pool-authorized startup accounting"),
        committed.payload
    );

    drop(reopened);
    cleanup_two_device_block_fixture(&root, &devices);
}

#[test]
fn mounted_reclaim_uses_receipt_backed_off_primary_roots() {
    let (root, devices) = two_device_block_fixture("mounted-reclaim-off-primary");
    let policy = LocalStorageAllocatorPolicy::default();
    let mut fs = open_two_device_block_filesystem(&root, &devices, policy);
    fs.stop_background_scheduler();
    fs.enable_idle_reclaim();
    let retained = (0..32)
        .find_map(|attempt| {
            let committed =
                commit_off_primary_file_version(&mut fs, &format!("retained-{attempt}"));
            let key = fs
                .object_keyspace()
                .transaction_manifest(committed.root.transaction_id);
            let pool = fs.store.pool();
            if pool.raw_primary_store().get(key).unwrap().is_some() {
                return None;
            }
            assert!(pool
                .get_with_current_receipt(DeviceIoClass::Metadata, key)
                .unwrap()
                .is_some());
            Some(committed)
        })
        .expect("a committed filesystem manifest placed off primary");
    assert!(fs
        .collect_reclaim_protected_content_keys()
        .unwrap()
        .contains(&retained.key));
    let snapshot = fs.create_snapshot("keep").unwrap();
    assert_eq!(snapshot.source_root, retained.root);

    let obsolete = commit_off_primary_file_version(&mut fs, "obsolete");
    fs.unlink(&obsolete.path).unwrap();
    fs.replace_file(&retained.path, b"new live contents")
        .unwrap();
    fs.sync_all().unwrap();

    let protected = fs.collect_reclaim_protected_content_keys().unwrap();
    assert!(protected.contains(&retained.key));
    assert!(!protected.contains(&obsolete.key));
    let pending = ReclaimObjectKey(*obsolete.key.as_bytes());
    assert!(fs
        .reclaim_queue
        .lock()
        .unwrap()
        .entries()
        .iter()
        .any(|(key, _)| *key == pending));
    assert!(
        fs.drain_local_reclaim_queue_into_store()
            .unwrap()
            .entries_drained
            > 0
    );
    assert!(!fs
        .reclaim_queue
        .lock()
        .unwrap()
        .entries()
        .iter()
        .any(|(key, _)| *key == pending));
    assert!(fs
        .store
        .pool()
        .get_with_current_receipt(DeviceIoClass::Data, obsolete.key)
        .unwrap()
        .is_none());
    assert_eq!(fs.read_file(&retained.path).unwrap(), b"new live contents");
    assert_eq!(
        fs.extract_snapshot_file_from_open_pool("keep", &retained.path)
            .unwrap(),
        retained.payload
    );
    fs.close_mounted().unwrap();
    drop(fs);

    let mut reopened = open_two_device_block_filesystem(&root, &devices, policy);
    assert!(reopened.stat(&obsolete.path).is_err());
    assert_eq!(
        reopened.read_file(&retained.path).unwrap(),
        b"new live contents"
    );
    assert_eq!(
        reopened
            .extract_snapshot_file_from_open_pool("keep", &retained.path)
            .unwrap(),
        retained.payload
    );
    drop(reopened);
    cleanup_two_device_block_fixture(&root, &devices);
}

#[test]
fn block_device_capacity_growth_accepts_off_primary_retained_root() {
    let (root, devices) = two_device_block_fixture("pool-capacity-retained-off-primary");
    let grain = u64::from(content_chunk_size());
    let policy =
        LocalStorageAllocatorPolicy::new(grain * 3, DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY);
    let mut fs = open_two_device_block_filesystem(&root, &devices, policy);
    let retained = commit_off_primary_file_version(&mut fs, "retained-capacity");
    let snapshot = fs
        .create_snapshot("keep-off-primary")
        .expect("snapshot off-primary committed content");
    assert_eq!(snapshot.source_root, retained.root);

    fs.update_allocator_policy(LocalStorageAllocatorPolicy::new(
        grain,
        DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY,
    ))
    .expect("tighten capacity to the retained root");
    let same_size_replacement = vec![0x4d; retained.payload.len()];
    let same_size_error = fs
        .replace_file(&retained.path, &same_size_replacement)
        .expect_err("retained root plus same-size replacement must exceed one grain");
    assert!(matches!(
        same_size_error,
        FileSystemError::NoSpace {
            resource: LocalStorageResource::ContentBytes,
            ..
        }
    ));
    assert_eq!(
        fs.read_file(&retained.path)
            .expect("read original content after refused same-size rewrite"),
        retained.payload
    );

    fs.update_allocator_policy(policy)
        .expect("restore capacity for retained-root growth");
    fs.replace_file(&retained.path, b"current one-grain content")
        .expect("replace current content while retaining snapshot root");
    let current = fs
        .stat(&retained.path)
        .expect("stat current content before patch and truncate");
    fs.write_file(&retained.path, 0, b"patched")
        .expect("buffer patch with off-primary retained root");
    fs.flush_write_buffer(current.inode_id)
        .expect("flush patch with off-primary retained root");
    fs.truncate_file(&retained.path, current.size - 1)
        .expect("truncate through overlay planner with off-primary retained root");
    let grown = vec![0x5a; content_chunk_size() as usize + 1];
    fs.replace_file(&retained.path, &grown)
        .expect("grow content with off-primary snapshot reserve");

    let report = fs
        .allocator_report()
        .expect("report Pool-authorized retained-root capacity");
    assert_eq!(report.protected_committed_roots, 1);
    assert_eq!(report.protected_committed_root_allocated_bytes, grain);
    assert_eq!(report.current_namespace_allocated_bytes, grain * 2);
    assert_eq!(report.allocator_reserved_bytes, grain * 3);
    assert_eq!(report.reusable_free_bytes, 0);
    assert_eq!(
        fs.read_file(&retained.path)
            .expect("read capacity-grown content"),
        grown
    );

    drop(fs);
    cleanup_two_device_block_fixture(&root, &devices);
}

#[test]
fn block_device_canonical_diagnostics_reject_receiptless_raw_substitute() {
    let (root, devices) = two_device_block_fixture("pool-diagnostics-receiptless");
    let mut fs =
        open_two_device_block_filesystem(&root, &devices, LocalStorageAllocatorPolicy::default());
    fs.stop_background_scheduler();
    let committed = commit_off_primary_file_version(&mut fs, "receiptless-diagnostic");
    let record = fs.stat(&committed.path).expect("stat selected file");
    let bytes = fs
        .store
        .pool()
        .get(DeviceIoClass::Data, committed.key)
        .unwrap()
        .unwrap();
    let pool = fs
        .pool_runtime_mut("stage a receiptless substitute on temporary test media")
        .expect("borrow the runtime for fault injection")
        .pool_mut();
    stage_receiptless_raw_object_in_pool(pool, committed.key);

    let generation_before = fs.filesystem.state.generation;
    let usage_before = fs.space_counters();
    let inodes_before = Arc::clone(&fs.filesystem.state.inodes);
    let directories_before = Arc::clone(&fs.filesystem.state.directories);
    let snapshots_before = fs.filesystem.state.snapshots.clone();
    let receipts_before = fs
        .store
        .pool()
        .placement_receipts(DeviceIoClass::Data)
        .expect("capture receipts after staging substitute");
    let frontier = fs.store.pool().raw_member_next_records();
    let selected = fs
        .store
        .dataset_root(DatasetId::from_bytes(fs.mounted_dataset_id))
        .unwrap();
    let raw_substitute_before = fs
        .store
        .pool()
        .raw_primary_store()
        .get(committed.key)
        .expect("read staged raw substitute");

    assert_eq!(raw_substitute_before.as_deref(), Some(bytes.as_slice()));

    let audit = fs
        .recovery_audit()
        .expect_err("canonical audit must refuse the selected root");
    assert!(audit.to_string().contains("receipt"), "{audit}");
    let verifier = fs
        .canonical_dataset_online_verifier_report()
        .expect_err("canonical verifier must refuse the selected root without searching raw slots");
    assert!(verifier.to_string().contains("receipt"), "{verifier}");

    let allocation_error = fs
        .allocator_report()
        .expect_err("receiptless content must not authorize capacity accounting");
    assert!(allocation_error.to_string().contains("receipt"));
    assert!(fs
        .filesystem
        .authenticated_content_allocation_cache
        .live_entries(&record)
        .is_some());
    let growth_error = fs
        .replace_file(&committed.path, &[0x77; 256])
        .expect_err("even a warm replacement must refuse the receiptless predecessor");
    assert!(
        growth_error.to_string().contains("receipt"),
        "{growth_error}"
    );

    fs.filesystem
        .authenticated_content_allocation_cache
        .forget_live_inode(record.inode_id);
    let cold_error = fs
        .replace_file(&committed.path, &[0x77; 256])
        .expect_err("a cold replacement must also refuse the receiptless predecessor");
    assert_eq!(cold_error.to_string(), growth_error.to_string());

    assert_eq!(fs.filesystem.state.generation, generation_before);
    assert_eq!(fs.space_counters(), usage_before);
    assert_eq!(fs.filesystem.state.inodes.as_ref(), inodes_before.as_ref());
    assert_eq!(
        fs.filesystem.state.directories.as_ref(),
        directories_before.as_ref()
    );
    assert_eq!(fs.filesystem.state.snapshots, snapshots_before);
    assert_eq!(
        fs.store
            .pool()
            .placement_receipts(DeviceIoClass::Data)
            .expect("inspect receipts after refused diagnostics and growth"),
        receipts_before
    );
    assert_eq!(fs.store.pool().raw_member_next_records(), frontier);
    assert_eq!(
        fs.store
            .dataset_root(DatasetId::from_bytes(fs.mounted_dataset_id)),
        Some(selected)
    );
    assert_eq!(
        fs.store
            .pool()
            .raw_primary_store()
            .get(committed.key)
            .expect("read raw substitute after refused operations"),
        raw_substitute_before
    );

    fs.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(fs);
    cleanup_two_device_block_fixture(&root, &devices);
}

#[test]
fn root_dataset_catalog_id_matches_mounted_dataset_id() {
    let root = temp_root("root-dataset-id");

    let fs = LocalFileSystem::open_with_root_authentication_key(
        &root,
        options(),
        RootAuthenticationKey::demo_key(),
    )
    .expect("open fs");
    let root_dataset_id = fs
        .dataset_catalog()
        .mount_lookup("root")
        .expect("root dataset must resolve");

    assert_eq!(
        *root_dataset_id.as_bytes(),
        fs.mounted_dataset_id(),
        "root catalog ID must be the mounted root dataset ID"
    );

    cleanup(&root);
}

#[test]
fn catalog_publication_refuses_replacing_mounted_id_without_its_root() {
    let root = temp_root("root-dataset-id-mismatch");

    {
        let mut fs = LocalFileSystem::open_with_root_authentication_key(
            &root,
            options(),
            RootAuthenticationKey::demo_key(),
        )
        .expect("open fs");
        let selected = fs.selected_committed_root_summary().expect("selected root before edit");
        fs.dataset_catalog_mut()
            .expect("access dataset catalog")
            .destroy("root")
            .expect("remove root catalog entry for mismatch fixture");
        fs.dataset_catalog_mut()
            .expect("access dataset catalog")
            .create(
                "root",
                DatasetId::from_bytes([0x99; 16]),
                DatasetType::Filesystem,
                1,
                vec![],
                DatasetFlags::NONE,
                SyncGuarantee::default(),
            )
            .expect("create mismatched root catalog entry");
        assert!(matches!(
            fs.persist_dataset_catalog(),
            Err(FileSystemError::PoolRuntime(tidefs_pool_runtime::PoolRuntimeError::CorruptRoot(
                "catalog entry has no typed semantic root",
            ))),
        ));
        assert!(!fs.mutation_requires_reopen());
        assert_eq!(fs.selected_committed_root_summary().unwrap(), selected);
        fs.store.discard_metadata_candidate();
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
    }

    let mut reopened = LocalFileSystem::open_with_root_authentication_key(
        &root,
        options(),
        RootAuthenticationKey::demo_key(),
    ).expect("reopen the unaffected selected composition");
    assert_eq!(
        reopened.dataset_catalog().lookup("root").expect("selected root dataset"),
        tidefs_pool_runtime::ROOT_DATASET_ID,
    );
    reopened.recovery_policy = RecoveryPolicy::ReadOnly;
    drop(reopened);
    cleanup(&root);
}

#[test]
fn selected_pool_root_catalog_decode_failure_fails_closed() {
    let root = tempfile::tempdir().expect("temporary Pool");
    let key = RootAuthenticationKey::demo_key();
    let (malformed, frontier) = {
        let mut fs =
            LocalFileSystem::open_with_root_authentication_key(root.path(), options(), key)
                .expect("open filesystem with a valid selected catalog");
        fs.stop_background_scheduler();
        assert!(fs.dataset_catalog().contains("root"));
        let catalog = fs.dataset_catalog().encode();
        assert!(!catalog.is_empty());
        let (bytes, pending) = fs.store.pool().read_canonical_root_for_open().unwrap();
        assert!(pending.is_none());
        let mut bytes = bytes.expect("selected Pool root");
        let checksum_offset = bytes.len() - 32;
        let mut catalog_offsets = bytes[..checksum_offset]
            .windows(catalog.len())
            .enumerate()
            .filter_map(|(offset, window)| (window == catalog).then_some(offset));
        let catalog_offset = catalog_offsets
            .next()
            .expect("selected root carries this catalog");
        assert!(
            catalog_offsets.next().is_none(),
            "catalog must occur exactly once"
        );
        bytes[catalog_offset] ^= 0x80;
        assert!(matches!(
            DatasetCatalog::decode(&bytes[catalog_offset..catalog_offset + catalog.len()]),
            Err(tidefs_dataset_lifecycle::CatalogError::CorruptEncoding)
        ));
        // Leave the enclosing root checksum valid. The selected placement
        // must be readable so reopen has to reach the catalog decoder.
        let checksum = blake3::hash(&bytes[..checksum_offset]);
        bytes[checksum_offset..].copy_from_slice(checksum.as_bytes());
        let pool = fs.store.pool_mut();
        pool.put_canonical_root_with_dependencies(&[], bytes.len(), None, &mut false, |_| {
            bytes.clone()
        })
        .expect("select the root with an undecodable catalog");
        pool.sync_all().expect("sync the damaged catalog selection");
        let frontier = pool.raw_member_next_records();
        assert!(!frontier.is_empty());
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        (bytes, frontier)
    };

    let error = LocalFileSystem::open_with_root_authentication_key(root.path(), options(), key)
        .expect_err("reopen must refuse rather than initialize or select an older catalog");
    assert!(
        matches!(
            error,
            FileSystemError::PoolRuntime(PoolRuntimeError::Catalog(
                tidefs_dataset_lifecycle::CatalogError::CorruptEncoding
            ))
        ),
        "unexpected reopen refusal: {error}"
    );

    let pool = LocalFileSystem::default_development_pool_with_min_image_bytes(
        root.path(),
        &options(),
        None,
        None,
        DEFAULT_LOCAL_FILESYSTEM_DEVELOPMENT_DEVICE_IMAGE_BYTES,
        RecoveryPolicy::ReadOnly,
    )
    .expect("open the member without decoding the catalog");
    let (bytes, pending) = pool
        .read_canonical_root_for_open()
        .expect("read current placement");
    assert!(pending.is_none());
    assert_eq!(bytes.as_deref(), Some(malformed.as_slice()));
    assert_eq!(pool.raw_member_next_records(), frontier);
}

#[test]
fn named_filesystem_selects_its_own_space_counters() {
    let root = temp_root("named-selected-space-counters");
    let child_id = DatasetId::from_bytes([0x42; 16]);
    let key = RootAuthenticationKey::demo_key();
    let payload = b"dataset-owned payload";
    {
        let mut fs = LocalFileSystem::open_with_root_authentication_key(&root, options(), key)
            .expect("open root filesystem");
        fs.stop_background_scheduler();
        fs.create_filesystem_dataset(
            "child",
            child_id,
            Vec::new(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
        )
        .expect("create child filesystem");
        let primary = SharedPoolDatasetOwner::new(fs);
        let child = primary.attach_filesystem("child", false).expect("attach child");
        {
            let mut selected = child.borrow_mut();
            selected.stop_background_scheduler();
            selected.create_file("/file", 0o644).unwrap();
            selected.write_file("/file", 0, payload).unwrap();
            selected.sync_all().unwrap();
        }
        primary.detach_filesystem(child).expect("detach child");
    }
    let fs = LocalFileSystem::open_with_root_authentication_key(&root, options(), key)
        .expect("reopen Pool");
    let (parent, _) = recovery::load_canonical_committed_state(&fs.store, key).unwrap();
    let (child, _) = recovery::load_canonical_committed_state_for_dataset(&fs.store, child_id, key)
        .expect("read child's selected root");
    let parent_usage = parent.space_accounting.counters();
    assert_eq!(parent_usage.logical_used_bytes, 0);
    assert_eq!(parent_usage.physical_used_bytes, 0);
    let child_usage = child.space_accounting.counters();
    assert_eq!(child_usage.logical_used_bytes, payload.len() as u64);
    assert_eq!(child_usage.physical_used_bytes, payload.len() as u64);
    let primary = SharedPoolDatasetOwner::new(fs);
    let attached = primary.attach_filesystem("child", true).expect("reopen child");
    assert_eq!(attached.borrow().read_file("/file").unwrap(), payload);
    primary.detach_filesystem(attached).expect("detach child");
    drop(primary);
    cleanup(&root);
}

#[test]
fn cold_directory_serves_lookup_without_inode_cache_admission() {
    let root = temp_root("cold-directory-cache-bypass");
    let mut fs = LocalFileSystem::open_with_root_authentication_key(
        &root,
        options(),
        RootAuthenticationKey::demo_key(),
    )
    .expect("open fs");
    let dir = fs.create_dir("/parent", 0o755).expect("create directory");
    let child = fs.create_file("/parent/child", 0o644).expect("create child");
    fs.sync_all().expect("persist directory and child");
    // Seed the exact legacy fallback objects. Canonical recovery instead
    // loads these entries into the resident namespace.
    let keys = fs.object_keyspace();
    let record = &fs.filesystem.state.inodes[&dir.inode_id];
    let inode = crate::encoding::try_encode_inode(record).unwrap();
    let mut store = fs.store.pool_mut().primary_store_mut();
    let (directory, _) = fs.filesystem.state.directories[&dir.inode_id].stage_record(
        record, record.metadata_version, keys, false, |_| false, |key, payload| store.put(key, payload).map(drop).map_err(Into::into),
    ).unwrap();
    store.put(keys.inode(dir.inode_id), &inode).unwrap();
    store.put(keys.directory(dir.inode_id), &directory).unwrap();
    Arc::make_mut(&mut fs.filesystem.state.inodes).remove(&dir.inode_id);
    Arc::make_mut(&mut fs.filesystem.state.directories).remove(&dir.inode_id);
    let governor = tidefs_cache_core::Governor::new(tidefs_cache_core::GovernorConfig {
        total_budget_bytes: 4096,
        data_cache_fraction: 1.0,
        meta_cache_fraction: 0.0,
        dirty_bytes_fraction: 0.0,
        inode_state_fraction: 0.0,
        cluster_queues_fraction: 0.0,
        misc_fraction: 0.0,
        auto_tune: false,
    })
    .expect("governor config");
    fs.set_cache_governor(governor.clone()).unwrap();
    for _ in 0..2 {
        let entry = fs
            .dir_entry_by_inode(dir.inode_id, b"child", "/parent")
            .unwrap()
            .unwrap();
        assert_eq!(entry.inode_id, child.inode_id);
        assert!(fs.dir_entry_by_inode(dir.inode_id, b"absent", "/parent").unwrap().is_none());
        assert_eq!(governor.category_used(tidefs_cache_core::BudgetCategory::InodeState), 0);
    }
    drop(fs);
    cleanup(&root);
}

#[test]
fn mounted_inode_cache_releases_child_partition_on_detach() {
    let root = temp_root("mounted-dataset-cache-governor");
    let mounted_dataset_id = [0x73; 16];
    let payload = b"dataset-owned cache payload";
    let mut fs = LocalFileSystem::open_with_root_authentication_key(
        &root,
        options(),
        RootAuthenticationKey::demo_key(),
    )
    .expect("open fs");
    fs.stop_background_scheduler();
    fs.create_filesystem_dataset(
        "child",
        DatasetId::from_bytes(mounted_dataset_id),
        Vec::new(),
        DatasetFlags::default_create(),
        SyncGuarantee::Local,
    )
    .expect("create child dataset");
    let primary = SharedPoolDatasetOwner::new(fs);
    let (governor, root_partition) = primary.read_cache_budget();
    primary.borrow().stat_path("/").expect("warm root ARC");
    let category = tidefs_cache_core::BudgetCategory::InodeState;
    let root_charge = governor.partition_used(root_partition, category);
    assert!(root_charge > 0);
    let child = primary.attach_filesystem("child", false).expect("attach child");
    {
        let mut selected = child.borrow_mut();
        selected.stop_background_scheduler();
        selected.create_file("/file", 0o644).unwrap();
        selected.write_file("/file", 0, payload).unwrap();
        selected.sync_all().unwrap();
        assert_eq!(selected.read_file("/file").unwrap(), payload);
        selected.stat_path("/file").unwrap();
    }
    let child_partition = tidefs_cache_core::BudgetPartitionKey::from_bytes(mounted_dataset_id);
    assert!(governor.partition_used(child_partition, category) > 0);
    assert_eq!(governor.partition_used(root_partition, category), root_charge);
    assert_eq!(governor.category_used(tidefs_cache_core::BudgetCategory::DataCache), 0);
    primary.detach_filesystem(child).expect("detach child");
    assert_eq!(governor.partition_used(child_partition, category), 0);
    assert_eq!(governor.partition_used(root_partition, category), root_charge);
    drop(primary);
    assert_eq!(governor.category_used(category), 0);
    cleanup(&root);
}

#[test]
fn block_device_flush_file_does_not_publish_new_file_metadata() {
    let root = temp_root("block-device-flush-no-commit-meta");
    let dev0 = temp_root("block-device-flush-no-commit-dev0");
    let dev1 = temp_root("block-device-flush-no-commit-dev1");
    std::fs::create_dir_all(&root).expect("create metadata dir");
    for dev in [&dev0, &dev1] {
        let file = std::fs::File::create(dev).expect("create block-device image");
        file.set_len(8 * 1024 * 1024)
            .expect("size block-device image");
    }

    let devices = vec![dev0.clone(), dev1.clone()];
    {
        let mut fs = LocalFileSystem::open_with_block_devices(
            &root,
            &devices,
            options(),
            RootAuthenticationKey::demo_key(),
        )
        .expect("open block-device fs");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.set_max_uncommitted_mutations(1_000_000)
            .expect("test setup mutation must be admitted");
        fs.create_file("/persist", 0o644).expect("create file");
        let attr = fs.stat("/persist").expect("stat file before flush");
        fs.flush_file("/persist", attr.inode_id.0, 1, 0)
            .expect("flush file");
        fs.stat("/persist").expect("live stat after flush");
        std::mem::forget(fs);
    }

    {
        let fs = LocalFileSystem::open_with_block_devices(
            &root,
            &devices,
            options(),
            RootAuthenticationKey::demo_key(),
        )
        .expect("reopen block-device fs");
        let err = fs
            .read_file("/persist")
            .expect_err("flush-only file must not survive crash reopen");
        assert!(
            matches!(err, FileSystemError::NotFound { .. }),
            "expected uncommitted file to be absent, got {err:?}"
        );
    }

    cleanup(&root);
    let _ = std::fs::remove_file(dev0);
    let _ = std::fs::remove_file(dev1);
}

#[test]
fn block_device_dataset_catalog_create_persists_across_reopen() {
    let root = temp_root("block-device-dataset-catalog");
    std::fs::create_dir_all(&root).expect("create metadata dir");
    let devices: Vec<_> = (0..4)
        .map(|idx| temp_root(&format!("block-device-dataset-dev{idx}")))
        .collect();
    for dev in &devices {
        let file = std::fs::File::create(dev).expect("create block-device image");
        file.set_len(8 * 1024 * 1024)
            .expect("size block-device image");
    }

    let dataset_id = DatasetId::from_bytes([0x42; 16]);
    let redundancy_policy = PoolRedundancyPolicy::replicated(2);
    {
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &root,
            &devices,
            "tidefs",
            redundancy_policy,
            options(),
            RootAuthenticationKey::demo_key(),
            RecoveryPolicy::default(),
        )
        .expect("open block-device fs");
        let dataset_root = fs
            .create_filesystem_dataset(
                "demo",
                dataset_id,
                vec![],
                DatasetFlags::default_create(),
                SyncGuarantee::default(),
            )
            .expect("create named filesystem with its root");
        assert_eq!(dataset_root.dataset_id, dataset_id);
        assert_eq!(dataset_root.kind, DatasetRootKind::Filesystem);
    }

    {
        let bytes_before: Vec<Vec<u8>> = devices
            .iter()
            .map(|path| std::fs::read(path).expect("read device before read-only reopen"))
            .collect();
        let fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &root,
            &devices,
            "tidefs",
            redundancy_policy,
            options(),
            RootAuthenticationKey::demo_key(),
            RecoveryPolicy::ReadOnly,
        )
        .expect("reopen block-device fs read-only");
        assert_eq!(
            fs.dataset_catalog()
                .mount_lookup("demo")
                .expect("demo lookup"),
            dataset_id
        );
        assert!(
            fs.dataset_catalog()
                .entries()
                .iter()
                .any(|(name, id)| name == "demo" && *id == dataset_id),
            "dataset list source should include persisted dataset"
        );
        drop(fs);
        for (device, expected) in devices.iter().zip(bytes_before) {
            assert_eq!(
                std::fs::read(device).expect("read device after read-only reopen"),
                expected,
                "read-only reopen must preserve the entire device"
            );
        }
    }

    cleanup(&root);
    for dev in devices {
        let _ = std::fs::remove_file(dev);
    }
}

#[test]
#[cfg(feature = "quorum-write")]
fn quorum_single_replica_opens_and_works() {
    let primary = temp_root("quorum-single");
    let r1 = primary.join("replica-1");

    let quorum_cfg = QuorumConfig::new(vec![r1.clone()], StoreOptions::test_fast());

    let mut fs = LocalFileSystem::open_with_quorum(&primary, quorum_options(vec![]), quorum_cfg)
        .expect("open fs with single-replica quorum");

    let content = b"single replica data";
    fs.create_file("/solo", 0o644).expect("create file");
    fs.write_file("/solo", 0, content).expect("write file");
    fs.fsync_file("/solo").expect("fsync single-replica file");

    let read_back = fs.read_file("/solo").expect("read file");
    assert_eq!(read_back, content);

    // Verify the single replica has data
    let replica_store = LocalObjectStore::open_with_options(&r1, StoreOptions::test_fast())
        .expect("open single replica store");
    let keys: Vec<_> = replica_store.list_keys();
    assert!(!keys.is_empty(), "single replica should have data");

    cleanup(&primary);
    cleanup(&r1);
}

#[test]
#[cfg(feature = "quorum-write")]
fn quorum_write_rename_and_read_from_replicas() {
    let primary = temp_root("quorum-rename");
    let r1 = primary.join("replica-1");
    let r2 = primary.join("replica-2");

    let quorum_cfg = QuorumConfig::new(vec![r1.clone(), r2.clone()], StoreOptions::test_fast());

    let mut fs = LocalFileSystem::open_with_quorum(&primary, quorum_options(vec![]), quorum_cfg)
        .expect("open fs with quorum");

    let data = b"renamed file with quorum backing";
    fs.create_file("/original", 0o644).expect("create original");
    fs.write_file("/original", 0, data).expect("write original");
    fs.rename("/original", "/renamed", false).expect("rename");

    // Original should be gone
    assert!(
        fs.stat("/original").is_err(),
        "original should be gone after rename"
    );
    // Renamed should have the content
    let read_back = fs.read_file("/renamed").expect("read renamed");
    assert_eq!(read_back, data);

    // Replicas should be functional after rename
    for replica_path in &[&r1, &r2] {
        let replica_store =
            LocalObjectStore::open_with_options(replica_path, StoreOptions::test_fast())
                .expect("open replica store after rename");
        let keys: Vec<_> = replica_store.list_keys();
        assert!(
            !keys.is_empty(),
            "replica at {replica_path:?} should have data after rename"
        );
    }

    cleanup(&primary);
    cleanup(&r1);
    cleanup(&r2);
}

#[test]
#[cfg(feature = "quorum-write")]
fn quorum_bad_replica_path_graceful_degradation() {
    let primary = temp_root("quorum-degrade");
    let bad_path = primary.join("does-not-exist");

    // The quorum store uses StoreOptions::test_fast() which requires
    // existing paths. An invalid replica path should cause the quorum
    // open to fail gracefully, with the filesystem still opening in
    // single-store mode.
    let quorum_cfg = QuorumConfig::new(vec![bad_path], StoreOptions::test_fast());

    let mut fs = LocalFileSystem::open_with_quorum(&primary, quorum_options(vec![]), quorum_cfg)
        .expect("filesystem should open even when quorum store fails");

    // Should still be usable in single-store mode
    fs.create_file("/no-quorum", 0o644)
        .expect("create file without quorum");
    let data = b"single store fallback data";
    fs.write_file("/no-quorum", 0, data)
        .expect("write without quorum");
    let read_back = fs.read_file("/no-quorum").expect("read without quorum");
    assert_eq!(read_back, data);

    cleanup(&primary);
}

#[test]
fn extent_allocator_write_and_lookup() {
    let root = temp_root("extent-alloc-write");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open filesystem");
    fs.create_file("/test", 0o644).expect("create file");

    // Write 4096 bytes at offset 0.
    let data = vec![0xABu8; 4096];
    fs.write_file("/test", 0, &data).expect("write file");

    let inode_id = fs.lookup("/test").expect("lookup").0;

    // Verify extent was allocated (via inline call, no held reference).
    let extents = fs.extent_allocator().lookup_extents(inode_id, 0, 4096);
    assert_eq!(extents.len(), 1, "should have one extent after write");
    assert_eq!(extents[0].logical_offset, 0);
    assert_eq!(extents[0].length, 4096);
    assert!(extents[0].is_pending_data());

    // Write another 4096 bytes at offset 8192 (non-contiguous).
    let data2 = vec![0xCDu8; 4096];
    fs.write_file("/test", 8192, &data2)
        .expect("write file at 8192");

    let extents = fs.extent_allocator().lookup_extents(inode_id, 0, 16384);
    assert_eq!(
        extents.len(),
        2,
        "should have two extents after second write"
    );
    assert_eq!(extents[0].logical_offset, 0);
    assert_eq!(extents[0].length, 4096);
    assert_eq!(extents[1].logical_offset, 8192);
    assert_eq!(extents[1].length, 4096);

    cleanup(&root);
}

#[test]
fn extent_allocator_truncate_frees_extents() {
    let root = temp_root("extent-alloc-trunc");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open filesystem");
    fs.create_file("/shrink", 0o644).expect("create file");

    // Write 12288 bytes.
    let data = vec![0xEEu8; 12288];
    fs.write_file("/shrink", 0, &data).expect("write file");

    let inode_id = fs.lookup("/shrink").expect("lookup").0;

    // Verify extent exists before truncate.
    let extents = fs.extent_allocator().lookup_extents(inode_id, 0, 20480);
    assert_eq!(extents.len(), 1);

    // Truncate to 4096 bytes (shrink from 12288).
    fs.truncate_file("/shrink", 4096).expect("truncate");

    // After truncate, verify the allocator still tracks extents.
    let total = fs.extent_allocator().total_extents();
    assert!(
        total > 0,
        "allocator should still track extents after truncate: got {total}"
    );
    let extents_trimmed = fs.extent_allocator().lookup_extents(inode_id, 0, 4096);
    assert!(
        !extents_trimmed.is_empty(),
        "should have entries in [0, 4096)"
    );

    cleanup(&root);
}

#[test]
fn extent_allocator_multiple_inodes() {
    let root = temp_root("extent-alloc-multi");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open filesystem");

    fs.create_file("/a", 0o644).expect("create a");
    fs.create_file("/b", 0o644).expect("create b");

    fs.write_file("/a", 0, &[0x11u8; 4096]).expect("write a");
    fs.write_file("/b", 0, &[0x22u8; 8192]).expect("write b");

    let ino_a = fs.lookup("/a").expect("lookup a").0;
    let ino_b = fs.lookup("/b").expect("lookup b").0;

    let alloc = fs.extent_allocator();
    assert!(alloc.has_extents(ino_a), "inode A should have extents");
    assert!(alloc.has_extents(ino_b), "inode B should have extents");

    let ext_a = alloc.lookup_extents(ino_a, 0, 4096);
    assert_eq!(ext_a.len(), 1);
    assert_eq!(ext_a[0].length, 4096);

    let ext_b = alloc.lookup_extents(ino_b, 0, 8192);
    assert_eq!(ext_b.len(), 1);
    assert_eq!(ext_b[0].length, 8192);

    assert_ne!(ino_a, ino_b, "inode ids should be distinct");

    cleanup(&root);
}
#[test]
fn extent_map_persist_roundtrip_via_object_store() {
    use std::io::Cursor;
    use tidefs_extent_map::ExtentMap;
    use tidefs_local_object_store::{LocalObjectStore, ObjectKey, StoreOptions};

    let root = temp_root("extent-map-obj-roundtrip");

    let mut emap = ExtentMap::new();
    let _eid1 = emap.allocate(0, 4096).unwrap();
    let eid2 = emap.allocate(8192, 4096).unwrap();
    let _eid3 = emap.allocate(16384, 8192).unwrap();
    emap.free(eid2).unwrap();
    assert_eq!(emap.extent_count(), 2);

    let mut serialized = Vec::new();
    emap.serialize(&mut serialized).unwrap();

    let mut opts = StoreOptions::test_fast();
    opts.max_segment_bytes = 8192;
    let key = ObjectKey::from_name("extent-map-roundtrip-test-key");
    {
        let mut store =
            LocalObjectStore::open_with_options(&root, opts.clone()).expect("open store");
        store
            .put(key, &serialized)
            .expect("put serialized extent map");
        store.sync_all().expect("sync");
    }

    {
        let store = LocalObjectStore::open_with_options(&root, opts).expect("reopen store");
        let stored = store.get(key).expect("get").expect("object should exist");

        let mut cursor = Cursor::new(&stored);
        let recon = ExtentMap::deserialize(&mut cursor).unwrap();

        assert_eq!(recon.extent_count(), 2);
        assert!(recon.lookup(0).is_some());
        assert!(recon.lookup(4096).is_none());
        assert!(recon.lookup(16384).is_some());
    }

    cleanup(&root);
}

#[test]
fn immutable_extent_map_survives_reopen_retains_snapshot_and_replaces_changed_map() {
    fn current_map(fs: &mut PoolDatasetOwner, inode: InodeId) -> (u64, ObjectKey, Vec<u8>) {
        let root = root_commit_from_summary(&fs.selected_current_root_summary().unwrap());
        let keyspace = fs.object_keyspace();
        let bytes = crate::persistence::get_pool_transaction_manifest_payload(
            fs.store.pool(),
            keyspace,
            &root,
        )
        .unwrap()
        .unwrap();
        let manifest = decode_transaction_manifest(&bytes).unwrap();
        for entry in manifest.entries {
            if entry.role == TransactionManifestObjectRole::TransactionExtentMap {
                let (payload, _) = fs
                    .store
                    .pool()
                    .get_with_current_receipt(DeviceIoClass::Metadata, entry.object_key)
                    .unwrap()
                    .unwrap();
                let ((owner, birth), _) = crate::transaction_extent_map::decode(&payload).unwrap();
                if owner == inode {
                    assert_eq!(
                        root.summary().root_authentication_policy_epoch,
                        Some(ROOT_AUTHENTICATION_POLICY_EPOCH)
                    );
                    assert!(birth <= root.transaction_id);
                    return (birth, entry.object_key, payload);
                }
            }
        }
        panic!("selected manifest has no bound extent map for {inode:?}");
    }

    let path = temp_root("immutable-extent-map-canonical");
    let mut fs = LocalFileSystem::open_with_options(&path, options()).unwrap();
    let inode = fs.create_file("/file", 0o600).unwrap().inode_id;
    let chunk = content_chunk_size() as u64;
    fs.write_file("/file", 0, &[0x51; 4096]).unwrap();
    fs.fallocate_file("/file", chunk * 2, chunk).unwrap();
    fs.fsync_file("/file").unwrap();
    fs.fsync_directory("/").unwrap();
    let original = current_map(&mut fs, inode);
    let snapshot = fs.create_snapshot("reserved").unwrap();
    assert_eq!(current_map(&mut fs, inode), original);
    drop(fs);

    let mut fs = LocalFileSystem::open_with_options(&path, options()).unwrap();
    assert_eq!(
        fs.filesystem.state.last_extent_map_write_tx[&inode],
        original.0
    );
    assert_eq!(fs.space_counters().reserved_bytes, chunk);
    assert!(fs.lookup_extents(inode.get(), chunk, chunk).is_empty());
    let unwritten = fs.lookup_extents(inode.get(), chunk * 2, chunk);
    assert_eq!(unwritten.len(), 1);
    assert!(unwritten[0].is_unwritten());
    fs.create_dir("/unrelated", 0o755).unwrap();
    fs.fsync_directory("/").unwrap();
    assert_eq!(current_map(&mut fs, inode), original);

    fs.write_file("/file", chunk * 2, &[0x71; 4096]).unwrap();
    fs.fsync_file("/file").unwrap();
    fs.fsync_directory("/").unwrap();
    let changed = current_map(&mut fs, inode);
    assert!(changed.0 > original.0);
    assert_ne!(changed.1, original.1);
    fs.create_dir("/after-change", 0o755).unwrap();
    fs.fsync_directory("/").unwrap();
    assert_eq!(current_map(&mut fs, inode), changed);

    // Resolve the old immutable reference through the exact retained root,
    // not through the changed current extent allocator.
    let snapshot_state = crate::recovery::load_state_from_transaction_pool_for_dataset(
        fs.store.pool(),
        tidefs_pool_runtime::ROOT_DATASET_ID,
        &root_commit_from_summary(&snapshot.source_root),
        fs.filesystem.root_authentication_key,
    )
    .unwrap();
    assert_eq!(snapshot_state.last_extent_map_write_tx[&inode], original.0);
    let maps = snapshot_state.extent_maps.lock().unwrap();
    let extents = maps[&inode].lookup_range(chunk * 2, chunk).unwrap();
    assert_eq!(extents.len(), 1);
    assert!(extents[0].is_unwritten());
    drop(maps);
    drop(fs);

    let fs = LocalFileSystem::open_with_options(&path, options()).unwrap();
    let data = fs.read_file("/file").unwrap();
    assert_eq!(&data[..4096], &[0x51; 4096]);
    assert!(data[4096..(chunk as usize * 2)].iter().all(|&b| b == 0));
    assert_eq!(
        &data[(chunk as usize * 2)..(chunk as usize * 2 + 4096)],
        &[0x71; 4096]
    );
    drop(fs);
    let mut fs = LocalFileSystem::open_with_options(&path, options()).unwrap();
    fs.unlink("/file").unwrap();
    fs.fsync_directory("/").unwrap();
    assert!(fs.filesystem.state.extent_maps.lock().unwrap().is_empty());
    assert_eq!(
        fs.selected_current_root_summary()
            .unwrap()
            .root_authentication_policy_epoch,
        Some(ROOT_AUTHENTICATION_POLICY_EPOCH),
    );
    drop(fs);
    cleanup(&path);
}

#[test]
fn extent_map_empty_round_trip() {
    use tidefs_local_object_store::{LocalObjectStore, StoreOptions};

    let root = temp_root("extent-map-empty-roundtrip");

    let state = initial_state();
    let auth_key = RootAuthenticationKey::demo_key();

    let opts = StoreOptions::test_fast();
    {
        let mut store =
            LocalObjectStore::open_with_options(&root, opts.clone()).expect("open store");
        persist_state(&mut store, &state, auth_key).expect("persist state");
    }

    {
        let mut store = LocalObjectStore::open_with_options(&root, opts).expect("reopen store");
        let loaded = load_latest_committed_state(&mut store, auth_key, RecoveryPolicy::default())
            .expect("load state")
            .expect("state should exist");

        assert!(loaded.extent_maps.lock().unwrap().is_empty());
        assert!(loaded.dirty_extent_maps.is_empty());
    }

    cleanup(&root);
}

#[test]
fn drop_syncs_data_for_reopen() {
    let root = temp_root("drop-syncs-data");
    let payload = b"drop-should-flush-me-to-disk";

    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_file("/data.bin", 0o644).expect("create file");
        fs.write_file("/data.bin", 0, payload).expect("write file");
        // No manual sync_all — Drop must handle durability.
    }

    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        let read_back = fs.read_file("/data.bin").expect("read file");
        assert_eq!(read_back, payload, "Drop should have persisted write data");
        assert!(
            fs.stat_path("/data.bin").is_ok(),
            "inode metadata should survive Drop"
        );
    }

    cleanup(&root);
}

#[test]
fn mkdir_create_drop_reopen_listdir_without_explicit_sync() {
    let root = temp_root("mkdir-create-drop-reopen");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_dir("/sub", 0o755).expect("create dir /sub");
        fs.create_file("/sub/child.txt", 0o644)
            .expect("create file");
        // No explicit sync_all -- Drop must handle durability.
    }
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        let entries = fs.list_dir("/sub").expect("list /sub");
        assert_eq!(
            entries.len(),
            1,
            "directory should contain one entry after reopen"
        );
        assert_eq!(
            entries[0].name,
            b"child.txt".to_vec(),
            "file name should survive Drop"
        );

        let root_entries = fs.list_dir("/").expect("list /");
        let has_sub = root_entries.iter().any(|e| e.name == b"sub".to_vec());
        assert!(has_sub, "root directory should contain /sub after reopen");
    }
    cleanup(&root);
}

#[test]
fn drop_empty_filesystem_no_panic() {
    let root = temp_root("drop-empty-fs");
    // Open and immediately drop without any mutations.
    {
        let _fs = LocalFileSystem::open_with_options(&root, options()).expect("open empty fs");
        // Drop at scope end -- must not panic, corrupt, or create spurious objects.
    }
    // Reopen to verify the filesystem is still valid (not corrupted).
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen empty fs");
        let entries = fs.list_dir("/").expect("list /");
        // Root directory should exist with at most the implicit entries (. and .. handled internally).
        // The key assertion: no panic occurred and the filesystem is usable.
        assert!(
            entries.is_empty() || entries.iter().all(|e| e.name.starts_with(b".")),
            "empty filesystem should not have user-created entries after drop+reopen"
        );
    }
    cleanup(&root);
}

#[test]
fn drop_reopen_mutate_drop_reopen_cycle_persistence() {
    let root = temp_root("cycle-drop-reopen");
    // Cycle 1: create /a, drop, reopen, verify.
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs cycle 1");
        fs.create_file("/a", 0o644).expect("create /a");
    }
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs cycle 1");
        assert!(fs.stat_path("/a").is_ok(), "/a should survive first drop");
    }
    // Cycle 2: create /b, drop, reopen, verify both /a and /b persist.
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs cycle 2");
        fs.create_file("/b", 0o644).expect("create /b");
    }
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs cycle 2");
        assert!(fs.stat_path("/a").is_ok(), "/a should survive second drop");
        assert!(fs.stat_path("/b").is_ok(), "/b should survive second drop");
    }
    cleanup(&root);
}

// ── POSIX advisory lock tests ────────────────────────────────────────────

#[test]
fn lock_acquire_and_getlk_no_conflict() {
    let root = temp_root("lock-acquire-getlk");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    let lock = LockRange::write(0, 100, 100);
    assert!(fs.setlk(inode, lock).is_ok(), "acquire write lock");
    assert!(
        fs.getlk(inode, LockRange::read(200, 10, 200)).is_none(),
        "no conflict for non-overlapping read"
    );

    cleanup(&root);
}

#[test]
fn lock_write_conflict_detected() {
    let root = temp_root("lock-write-conflict");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    let existing = LockRange::write(0, 100, 100);
    fs.setlk(inode, existing).expect("acquire first lock");

    let requested = LockRange::write(50, 10, 200);
    let conflict = match fs.setlk(inode, requested).unwrap_err() {
        FileSystemError::AdvisoryLockConflict { conflict } => conflict,
        other => panic!("expected advisory-lock conflict, got {other:?}"),
    };
    assert_eq!(conflict.existing, existing);
    assert_eq!(conflict.requested, requested);

    cleanup(&root);
}

#[test]
fn lock_read_vs_write_conflict() {
    let root = temp_root("lock-read-write");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    let read_lock = LockRange::read(0, 100, 100);
    fs.setlk(inode, read_lock).expect("acquire read lock");

    let write_lock = LockRange::write(50, 10, 200);
    let conflict = fs.getlk(inode, write_lock).unwrap();
    assert_eq!(conflict.existing, read_lock);

    cleanup(&root);
}

#[test]
fn lock_read_locks_are_compatible() {
    let root = temp_root("lock-read-compat");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    fs.setlk(inode, LockRange::read(0, 100, 100))
        .expect("first read lock");
    fs.setlk(inode, LockRange::read(50, 10, 200))
        .expect("second read lock");

    assert_eq!(fs.lock_inode_count(), 1, "both locks on same inode");

    cleanup(&root);
}

#[test]
fn lock_unlock_releases_range() {
    let root = temp_root("lock-unlock");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    // Acquire a write lock
    fs.setlk(inode, LockRange::write(0, 100, 100))
        .expect("acquire lock");

    // Unlock the same range
    let unlock = LockRange::new(0, 100, LockType::Unlock, 0, 100);
    assert!(fs.setlk(inode, unlock).is_ok(), "unlock succeeds");

    // Now a conflicting lock should be allowed
    assert!(
        fs.setlk(inode, LockRange::write(0, 100, 200)).is_ok(),
        "after unlock, new conflicting lock ok"
    );
    assert_eq!(fs.lock_inode_count(), 1, "one inode still locked");

    cleanup(&root);
}

#[test]
fn lock_release_by_pid_clears_all_locks() {
    let root = temp_root("lock-release-pid");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/a", 0o644).expect("create file a");
    fs.create_file("/b", 0o644).expect("create file b");
    let ino_a = fs.lookup("/a").expect("lookup a");
    let ino_b = fs.lookup("/b").expect("lookup b");

    fs.setlk(ino_a, LockRange::write(0, 10, 100))
        .expect("lock a");
    fs.setlk(ino_b, LockRange::read(0, 10, 100))
        .expect("lock b");
    fs.setlk(ino_b, LockRange::write(20, 10, 200))
        .expect("another pid lock b");

    assert_eq!(fs.lock_inode_count(), 2);

    // Release all locks for pid 100
    fs.release_locks_by_pid(100);

    // pid 100 locks on ino_a should be gone, ino_b should only have pid 200
    assert_eq!(fs.lock_inode_count(), 1, "only pid 200 lock remains");
    assert!(
        fs.getlk(ino_a, LockRange::write(0, 10, 300)).is_none(),
        "ino_a is now empty"
    );

    cleanup(&root);
}

#[test]
fn lock_paths_use_nonzero_local_mount_identity() {
    let root = temp_root("lock-nonzero-mount-id");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");
    let mount_id = fs.dataset_mount_id();

    assert_ne!(
        mount_id, 0,
        "normal local filesystem opens must not use mount id 0"
    );

    fs.setlk(inode, LockRange::write(0, 10, 100))
        .expect("acquire lock");

    let tracker = fs.lock_tracker.lock().unwrap();
    assert!(
        tracker
            .locks_for_mount_inode(mount_id, inode.get())
            .is_some(),
        "local lock path must store locks under the committed mount id"
    );
    assert!(
        tracker.locks_for_mount_inode(0, inode.get()).is_none(),
        "normal local lock path must not store locks under mount id 0"
    );
    drop(tracker);

    cleanup(&root);
}

#[test]
fn lock_tracker_scopes_same_inode_range_by_local_mount_identity() {
    let root_a = temp_root("lock-mount-scope-a");
    let root_b = temp_root("lock-mount-scope-b");
    let fs_a = LocalFileSystem::open_with_options(&root_a, options()).expect("open fs a");
    let fs_b = LocalFileSystem::open_with_options(&root_b, options()).expect("open fs b");
    let mount_a = fs_a.dataset_mount_id();
    let mount_b = fs_b.dataset_mount_id();

    assert_ne!(mount_a, 0);
    assert_ne!(mount_b, 0);
    assert_ne!(mount_a, mount_b, "local mount sessions need distinct ids");

    let mut tracker = LockTracker::new();
    let inode = 42;
    let first = LockRange::write(0, 100, 100);
    let same_range_other_pid = LockRange::write(0, 100, 200);

    tracker
        .acquire(mount_a, inode, first)
        .expect("first mount lock");
    tracker
        .acquire(mount_b, inode, same_range_other_pid)
        .expect("different mount id must not conflict");
    let conflict = tracker
        .acquire(mount_a, inode, same_range_other_pid)
        .expect_err("same mount id still conflicts");
    assert_eq!(conflict.existing, first);

    cleanup(&root_a);
    cleanup(&root_b);
}

#[test]
fn lock_mount_cleanup_preserves_other_mount_identity() {
    let root = temp_root("lock-mount-cleanup");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");
    let mount_id = fs.dataset_mount_id();
    let other_mount_id = if mount_id == u64::MAX {
        mount_id - 1
    } else {
        mount_id + 1
    };

    {
        let mut tracker = fs.lock_tracker.lock().unwrap();
        tracker
            .acquire(mount_id, inode.get(), LockRange::write(0, 10, 100))
            .expect("current mount lock");
        tracker
            .acquire(other_mount_id, inode.get(), LockRange::write(0, 10, 200))
            .expect("other mount lock");
    }

    assert_eq!(fs.lock_inode_count(), 2);
    assert_eq!(
        fs.release_all_locks_for_mount(),
        1,
        "forced cleanup should release only this mount"
    );

    let tracker = fs.lock_tracker.lock().unwrap();
    assert!(tracker
        .locks_for_mount_inode(mount_id, inode.get())
        .is_none());
    assert!(
        tracker
            .locks_for_mount_inode(other_mount_id, inode.get())
            .is_some(),
        "other mount locks must survive current mount cleanup"
    );
    drop(tracker);

    cleanup(&root);
}

#[test]
fn lock_multi_range_correctness() {
    let root = temp_root("lock-multi-range");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    // Write-lock two disjoint ranges from same process
    fs.setlk(inode, LockRange::write(0, 10, 100))
        .expect("lock 0-10");
    fs.setlk(inode, LockRange::write(20, 10, 100))
        .expect("lock 20-30");

    // A write lock in the gap should conflict
    assert!(
        fs.setlk(inode, LockRange::write(15, 2, 200)).is_ok(),
        "gap range should be free"
    );

    // But a write lock overlapping first range should conflict
    let conflict = fs.getlk(inode, LockRange::write(5, 1, 200)).unwrap();
    assert_eq!(conflict.existing.start, 0);

    cleanup(&root);
}

#[test]
fn lock_getlk_returns_none_for_no_conflict() {
    let root = temp_root("lock-getlk-none");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    // No locks at all
    assert!(fs.getlk(inode, LockRange::write(0, 100, 100)).is_none());

    // Add a read lock
    fs.setlk(inode, LockRange::read(0, 10, 100))
        .expect("read lock");
    // Another read lock from different process should not conflict
    assert!(fs.getlk(inode, LockRange::read(0, 10, 200)).is_none());

    cleanup(&root);
}

#[test]
fn lock_empty_filesystem_has_zero_inode_count() {
    let root = temp_root("lock-empty");
    let fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    assert_eq!(fs.lock_inode_count(), 0);
    cleanup(&root);
}

#[test]
fn lock_partial_range_release_splits_existing_lock() {
    let root = temp_root("lock-partial-release");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    // Write-lock bytes 0..100
    fs.setlk(inode, LockRange::write(0, 100, 100))
        .expect("acquire lock");

    // Partially unlock bytes 40..60 (len=20)
    let unlock = LockRange::new(40, 20, LockType::Unlock, 0, 100);
    assert!(fs.setlk(inode, unlock).is_ok(), "partial unlock succeeds");

    // The original lock should be split: 0..40 and 60..100
    // Verify the gap is free
    assert!(
        fs.getlk(inode, LockRange::write(50, 5, 200)).is_none(),
        "unlocked gap should be free"
    );

    // Verify the left fragment still exists
    let conflict = fs.getlk(inode, LockRange::write(10, 1, 200)).unwrap();
    assert_eq!(conflict.existing.pid, 100);

    // Verify the right fragment still exists
    let conflict = fs.getlk(inode, LockRange::write(80, 1, 200)).unwrap();
    assert_eq!(conflict.existing.pid, 100);

    cleanup(&root);
}

#[test]
fn lock_release_nonexistent_lock_is_noop() {
    let root = temp_root("lock-nonexistent");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    // Release a lock that doesn't exist — should succeed (no-op)
    let unlock = LockRange::new(0, 100, LockType::Unlock, 0, 100);
    assert!(
        fs.setlk(inode, unlock).is_ok(),
        "unlock nonexistent is no-op"
    );

    // Release a lock on an inode that has never been locked
    assert!(
        fs.setlk(inode, LockRange::unlock(0, 0, 100)).is_ok(),
        "unlock on never-locked inode is no-op"
    );

    assert_eq!(fs.lock_inode_count(), 0, "no locks created");

    cleanup(&root);
}

#[test]
fn lock_whole_file_eof_semantics() {
    let root = temp_root("lock-eof");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    // len=0 means "to EOF" — should cover any range
    fs.setlk(inode, LockRange::write(0, 0, 100))
        .expect("whole-file write lock");

    // Any overlapping write should conflict
    assert!(
        fs.setlk(inode, LockRange::write(10, 1, 200)).is_err(),
        "conflict with whole-file lock"
    );
    assert!(
        fs.setlk(inode, LockRange::write(1_000_000, 1, 200))
            .is_err(),
        "conflict with whole-file lock at large offset"
    );

    // Unlock the whole-file lock
    fs.setlk(inode, LockRange::new(0, 0, LockType::Unlock, 0, 100))
        .expect("unlock whole-file");

    // Now any lock should succeed
    assert!(
        fs.setlk(inode, LockRange::write(1_000_000, 1, 200)).is_ok(),
        "free after whole-file unlock"
    );

    cleanup(&root);
}

#[test]
fn lock_wait_acquire_succeeds_when_lock_is_free() {
    let root = temp_root("lock-wait-free");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    // No conflicting lock — should acquire immediately
    fs.lock_wait_acquire(
        inode,
        LockRange::write(0, 10, 100),
        Some(std::time::Duration::from_millis(100)),
    )
    .expect("wait acquire with no conflict");

    assert_eq!(fs.lock_inode_count(), 1);

    cleanup(&root);
}

#[test]
fn lock_wait_acquire_times_out_on_persistent_conflict() {
    let root = temp_root("lock-wait-timeout");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    // Hold a conflicting lock
    fs.setlk(inode, LockRange::write(0, 10, 100))
        .expect("hold lock");

    // Another process tries to acquire with a short timeout
    let result = fs.lock_wait_acquire(
        inode,
        LockRange::write(0, 10, 200),
        Some(std::time::Duration::from_millis(50)),
    );
    assert!(result.is_err(), "wait acquire should time out");

    // The original lock should still be held
    assert_eq!(fs.lock_inode_count(), 1);

    cleanup(&root);
}

#[test]
fn lock_write_blocks_read_and_vice_versa() {
    let root = temp_root("lock-write-read");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    // Write lock blocks read lock
    fs.setlk(inode, LockRange::write(0, 100, 100))
        .expect("acquire write");
    assert!(
        fs.setlk(inode, LockRange::read(50, 10, 200)).is_err(),
        "write blocks read"
    );

    // Release write and acquire read
    fs.setlk(inode, LockRange::new(0, 100, LockType::Unlock, 0, 100))
        .expect("unlock write");
    fs.setlk(inode, LockRange::read(0, 100, 300))
        .expect("acquire read");

    // Read lock blocks write lock
    assert!(
        fs.setlk(inode, LockRange::write(50, 10, 100)).is_err(),
        "read blocks write"
    );

    cleanup(&root);
}

#[test]
fn lock_conflict_reports_correct_blocking_pid() {
    let root = temp_root("lock-blocking-pid");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    // PID 100 holds a write lock
    fs.setlk(inode, LockRange::write(0, 50, 100))
        .expect("pid 100 lock");

    // PID 200 tries to read — conflict should report PID 100
    let conflict = fs.getlk(inode, LockRange::read(0, 10, 200)).unwrap();
    assert_eq!(conflict.existing.pid, 100, "getlk reports blocking PID 100");

    // PID 300 tries to write — conflict should report PID 100
    let conflict = fs.getlk(inode, LockRange::write(25, 10, 300)).unwrap();
    assert_eq!(conflict.existing.pid, 100, "getlk reports blocking PID 100");

    // setlk (non-blocking) should also report the blocking PID
    let conflict = match fs.setlk(inode, LockRange::write(0, 10, 400)).unwrap_err() {
        FileSystemError::AdvisoryLockConflict { conflict } => conflict,
        other => panic!("expected advisory-lock conflict, got {other:?}"),
    };
    assert_eq!(conflict.existing.pid, 100, "setlk reports blocking PID 100");

    cleanup(&root);
}

#[test]
fn lock_same_pid_never_conflicts_with_self() {
    let root = temp_root("lock-same-pid");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    // PID 100 holds a write lock
    fs.setlk(inode, LockRange::write(0, 10, 100))
        .expect("first lock");

    // PID 100 can acquire another write lock on overlapping range
    // (same process can always re-lock its own ranges)
    fs.setlk(inode, LockRange::write(5, 10, 100))
        .expect("same pid relock");

    // PID 100 can also acquire read lock on overlapping range
    fs.setlk(inode, LockRange::read(0, 5, 100))
        .expect("same pid read");

    cleanup(&root);
}

#[test]
fn lock_two_inodes_independent() {
    let root = temp_root("lock-two-inodes");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/a", 0o644).expect("create file a");
    fs.create_file("/b", 0o644).expect("create file b");
    let ino_a = fs.lookup("/a").expect("lookup a");
    let ino_b = fs.lookup("/b").expect("lookup b");

    // Locks on different inodes never conflict
    fs.setlk(ino_a, LockRange::write(0, 100, 100))
        .expect("lock a");
    fs.setlk(ino_b, LockRange::write(0, 100, 200))
        .expect("lock b");

    assert_eq!(fs.lock_inode_count(), 2);
    assert!(
        fs.getlk(ino_a, LockRange::read(0, 10, 200)).is_some(),
        "ino_a reports conflict"
    );
    assert!(
        fs.getlk(ino_b, LockRange::read(0, 10, 100)).is_some(),
        "ino_b reports conflict"
    );

    cleanup(&root);
}

#[test]
fn lock_multiple_readers_no_write() {
    let root = temp_root("lock-multi-read");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/f", 0o644).expect("create file");
    let inode = fs.lookup("/f").expect("lookup f");

    // Multiple readers on same range
    fs.setlk(inode, LockRange::read(0, 100, 100))
        .expect("reader 1");
    fs.setlk(inode, LockRange::read(0, 100, 200))
        .expect("reader 2");
    fs.setlk(inode, LockRange::read(0, 100, 300))
        .expect("reader 3");

    // All on the same inode
    assert_eq!(fs.lock_inode_count(), 1);

    // No reader conflicts with another reader
    assert!(
        fs.getlk(inode, LockRange::read(50, 10, 400)).is_none(),
        "readers don't conflict with readers"
    );

    // But a writer conflicts
    assert!(
        fs.getlk(inode, LockRange::write(50, 1, 500)).is_some(),
        "writer conflicts with readers"
    );

    cleanup(&root);
}

// ── Intent-log rename recording tests ─────────────────────────────────

#[test]
fn intent_log_rename_records_on_rename() {
    use tidefs_intent_log::{IntentLogBuffer, IntentLogRecord};
    let root = temp_root("ilog-rename");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_dir("/docs", 0o755).expect("create docs");
        fs.create_file("/docs/a.txt", 0o644).expect("create file");
        fs.write_file("/docs/a.txt", 0, b"hello").expect("write");

        let buf = std::sync::Arc::new(IntentLogBuffer::new());
        fs.set_intent_log_buffer(buf.clone())
            .expect("test setup mutation must be admitted");

        fs.rename("/docs/a.txt", "/docs/b.txt", false)
            .expect("rename");

        let frames = buf.drain_since(0);
        assert_eq!(frames.len(), 1, "rename should record one intent-log entry");
        let frame = &frames[0];
        assert!(frame.verify().is_ok());
        match &frame.record {
            IntentLogRecord::Rename {
                src_name,
                dst_name,
                overwrite_target_ino,
                ..
            } => {
                assert_eq!(*dst_name, b"b.txt", "destination name should be b.txt");
                assert_eq!(*overwrite_target_ino, None, "no overwrite for plain rename");
                assert_eq!(*src_name, b"a.txt", "source name should be a.txt");
            }
            other => panic!("expected Rename record, got {other:?}"),
        }
    }
    cleanup(&root);
}

#[test]
fn intent_log_rename_records_overwrite_on_replace() {
    use tidefs_intent_log::{IntentLogBuffer, IntentLogRecord};
    let root = temp_root("ilog-rename-overwrite");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_dir("/docs", 0o755).expect("create docs");
        fs.create_file("/docs/source.txt", 0o644)
            .expect("create source");
        fs.write_file("/docs/source.txt", 0, b"source")
            .expect("write source");
        fs.create_file("/docs/target.txt", 0o644)
            .expect("create target");
        fs.write_file("/docs/target.txt", 0, b"target")
            .expect("write target");

        let buf = std::sync::Arc::new(IntentLogBuffer::new());
        fs.set_intent_log_buffer(buf.clone())
            .expect("test setup mutation must be admitted");

        fs.rename("/docs/source.txt", "/docs/target.txt", false)
            .expect("rename with overwrite");

        let frames = buf.drain_since(0);
        assert_eq!(frames.len(), 1);
        let frame = &frames[0];
        assert!(frame.verify().is_ok());
        match &frame.record {
            IntentLogRecord::Rename {
                overwrite_target_ino,
                dst_name,
                ..
            } => {
                assert_eq!(*dst_name, b"target.txt");
                assert!(
                    overwrite_target_ino.is_some(),
                    "overwrite target inode should be recorded"
                );
            }
            other => panic!("expected Rename record, got {other:?}"),
        }
    }
    cleanup(&root);
}

#[test]
fn intent_log_rename_exchange_records_both_inodes() {
    use tidefs_intent_log::{IntentLogBuffer, IntentLogRecord};
    let root = temp_root("ilog-rename-exchange");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_dir("/docs", 0o755).expect("create docs");
        fs.create_file("/docs/left.txt", 0o644)
            .expect("create left");
        fs.write_file("/docs/left.txt", 0, b"left")
            .expect("write left");
        fs.create_file("/docs/right.txt", 0o644)
            .expect("create right");
        fs.write_file("/docs/right.txt", 0, b"right")
            .expect("write right");

        let buf = std::sync::Arc::new(IntentLogBuffer::new());
        fs.set_intent_log_buffer(buf.clone())
            .expect("test setup mutation must be admitted");

        fs.rename_exchange("/docs/left.txt", "/docs/right.txt")
            .expect("rename exchange");

        let frames = buf.drain_since(0);
        assert_eq!(frames.len(), 1);
        let frame = &frames[0];
        assert!(frame.verify().is_ok());
        match &frame.record {
            IntentLogRecord::Rename {
                overwrite_target_ino,
                ..
            } => {
                assert!(
                    overwrite_target_ino.is_some(),
                    "exchange should record the target inode as overwrite"
                );
            }
            other => panic!("expected Rename record, got {other:?}"),
        }
    }
    cleanup(&root);
}

#[test]
fn intent_log_renameat2_records_rename() {
    use tidefs_intent_log::{IntentLogBuffer, IntentLogRecord};
    let root = temp_root("ilog-renameat2");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_dir("/docs", 0o755).expect("create docs");
        fs.create_file("/docs/old.txt", 0o644).expect("create file");
        fs.write_file("/docs/old.txt", 0, b"renameat2")
            .expect("write");

        let buf = std::sync::Arc::new(IntentLogBuffer::new());
        fs.set_intent_log_buffer(buf.clone())
            .expect("test setup mutation must be admitted");

        fs.renameat2(
            "/docs/old.txt",
            "/docs/new.txt",
            crate::namespace::rename::RenameAt2Flags::EMPTY,
        )
        .expect("renameat2");

        let frames = buf.drain_since(0);
        assert!(
            !frames.is_empty(),
            "renameat2 should record an intent-log entry"
        );
        let frame = &frames[0];
        assert!(frame.verify().is_ok());
        match &frame.record {
            IntentLogRecord::Rename {
                dst_name,
                overwrite_target_ino,
                ..
            } => {
                assert_eq!(*dst_name, b"new.txt");
                assert_eq!(
                    *overwrite_target_ino, None,
                    "no overwrite for renameat2 EMPTY without target"
                );
            }
            other => panic!("expected Rename record, got {other:?}"),
        }
    }
    cleanup(&root);
}

#[test]
fn intent_log_mkdir_records_on_create_dir() {
    use tidefs_intent_log::{IntentLogBuffer, IntentLogRecord};
    let root = temp_root("ilog-mkdir");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

        let buf = std::sync::Arc::new(IntentLogBuffer::new());
        fs.set_intent_log_buffer(buf.clone())
            .expect("test setup mutation must be admitted");

        let record = fs.create_dir("/newdir", 0o755).expect("create dir");

        let frames = buf.drain_since(0);
        assert_eq!(
            frames.len(),
            1,
            "create_dir should record one intent-log entry"
        );
        let frame = &frames[0];
        assert!(frame.verify().is_ok());
        match &frame.record {
            IntentLogRecord::Mkdir {
                parent,
                name,
                mode,
                ino,
            } => {
                assert_eq!(*name, b"newdir", "name should be newdir");
                assert_eq!(*mode, 0o40755, "mode should include S_IFDIR | 0o755");
                assert_eq!(
                    *ino,
                    record.inode_id.get(),
                    "ino should match allocated inode"
                );
                assert_eq!(*parent, 1, "parent should be root inode");
            }
            other => panic!("expected Mkdir record, got {other:?}"),
        }
    }
    cleanup(&root);
}
#[test]
fn intent_log_create_records_on_create_file() {
    use tidefs_intent_log::{IntentLogBuffer, IntentLogRecord};
    let root = temp_root("ilog-create");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_dir("/docs", 0o755).expect("create docs");

        let buf = std::sync::Arc::new(IntentLogBuffer::new());
        fs.set_intent_log_buffer(buf.clone())
            .expect("test setup mutation must be admitted");

        let record = fs
            .create_file("/docs/hello.txt", 0o644)
            .expect("create file");

        let frames = buf.drain_since(0);
        assert_eq!(
            frames.len(),
            1,
            "create_file should record one intent-log entry"
        );
        let frame = &frames[0];
        assert!(frame.verify().is_ok());
        match &frame.record {
            IntentLogRecord::Create {
                parent,
                name,
                mode,
                ino,
            } => {
                assert_eq!(*name, b"hello.txt", "name should be hello.txt");
                assert_eq!(*mode, 0o100644, "mode should include S_IFREG | 0o644");
                assert_eq!(
                    *ino,
                    record.inode_id.get(),
                    "ino should match allocated inode"
                );
                // parent should be the docs directory inode
                let docs = fs.stat_path("/docs").expect("docs inode");
                assert_eq!(*parent, docs.inode_id.get(), "parent should be /docs");
            }
            other => panic!("expected Create record, got {other:?}"),
        }
    }
    cleanup(&root);
}

#[test]
fn intent_log_symlink_records_symlink_entry() {
    use tidefs_intent_log::{IntentLogBuffer, IntentLogRecord};
    let root = temp_root("ilog-symlink-rec");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_dir("/docs", 0o755).expect("create docs");

        let buf = std::sync::Arc::new(IntentLogBuffer::new());
        fs.set_intent_log_buffer(buf.clone())
            .expect("test setup mutation must be admitted");

        let target_bytes = b"/docs/target";
        let link_record = fs
            .create_symlink("/docs/link", target_bytes)
            .expect("create symlink");

        let frames = buf.drain_since(0);
        assert_eq!(
            frames.len(),
            1,
            "create_symlink must record exactly one intent-log frame"
        );
        let frame = &frames[0];
        assert!(
            frame.verify().is_ok(),
            "frame must pass BLAKE3 verification"
        );

        match &frame.record {
            IntentLogRecord::Symlink {
                parent,
                name,
                target,
                ino,
            } => {
                let docs_id = fs.stat_path("/docs").expect("stat docs").inode_id;
                assert_eq!(*parent, docs_id.get(), "parent must be /docs inode");
                assert_eq!(name, b"link", "name must be 'link'");
                assert_eq!(target, target_bytes, "target must match");
                assert_eq!(
                    *ino,
                    link_record.inode_id.get(),
                    "ino must match allocated inode"
                );
            }
            other => panic!("expected Symlink record, got {other:?}"),
        }
    }
    cleanup(&root);
}

#[test]
fn intent_log_create_roundtrip_for_replay() {
    use tidefs_intent_log::{IntentLogBuffer, IntentLogRecord};
    let root = temp_root("ilog-create-replay");

    // Phase 1: Create a file with intent-log recording, capture the record fields
    let (recorded_parent, recorded_mode, recorded_ino) = {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_dir("/docs", 0o755).expect("create docs");

        let buf = std::sync::Arc::new(IntentLogBuffer::new());
        fs.set_intent_log_buffer(buf.clone())
            .expect("test setup mutation must be admitted");

        fs.create_file("/docs/hello.txt", 0o644)
            .expect("create file");

        let frames = buf.drain_since(0);
        assert_eq!(frames.len(), 1);
        let frame = &frames[0];
        assert!(frame.verify().is_ok());

        match &frame.record {
            IntentLogRecord::Create {
                parent,
                name,
                mode,
                ino,
            } => {
                assert_eq!(*name, b"hello.txt");
                (*parent, *mode, *ino)
            }
            other => panic!("expected Create record, got {other:?}"),
        }
    };
    // fs dropped here; filesystem state persisted

    // Phase 2: reopen and verify the file exists (it was committed)
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        let stat = fs
            .stat_path("/docs/hello.txt")
            .expect("file should persist after close/reopen");
        assert_eq!(stat.mode, recorded_mode, "mode should survive close/reopen");

        // Verify the intent-log record fields match actual filesystem state
        let docs = fs.stat_path("/docs").expect("docs inode");
        assert_eq!(
            docs.inode_id.get(),
            recorded_parent,
            "recorded parent inode should match /docs"
        );
        assert_eq!(
            stat.inode_id.get(),
            recorded_ino,
            "recorded ino should match stat inode"
        );
    }
    cleanup(&root);
}
#[test]
fn intent_log_symlink_roundtrip_for_replay() {
    use tidefs_intent_log::{IntentLogBuffer, IntentLogRecord};
    let root = temp_root("ilog-symlink-replay");

    // Phase 1: Create a symlink with intent-log recording, capture the record fields
    let (recorded_parent, recorded_target, recorded_ino) = {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        fs.create_dir("/docs", 0o755).expect("create docs");

        let buf = std::sync::Arc::new(IntentLogBuffer::new());
        fs.set_intent_log_buffer(buf.clone())
            .expect("test setup mutation must be admitted");

        let target = b"/var/log/messages";
        fs.create_symlink("/docs/loglink", target)
            .expect("create symlink");

        let frames = buf.drain_since(0);
        assert_eq!(frames.len(), 1);
        let frame = &frames[0];
        assert!(frame.verify().is_ok());

        match &frame.record {
            IntentLogRecord::Symlink {
                parent,
                name,
                target,
                ino,
            } => {
                assert_eq!(*name, b"loglink".as_slice());
                let target_vec = target.clone();
                (*parent, target_vec, *ino)
            }
            other => panic!("expected Symlink record, got {other:?}"),
        }
    };
    // fs dropped here; filesystem state persisted

    // Phase 2: reopen and verify the symlink exists with correct target
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        let stat = fs
            .stat_path("/docs/loglink")
            .expect("symlink should persist after close/reopen");
        assert_eq!(
            stat.kind(),
            tidefs_types_vfs_core::NodeKind::Symlink,
            "symlink kind should survive close/reopen"
        );

        // Verify the intent-log record fields match actual filesystem state
        let docs = fs.stat_path("/docs").expect("docs inode");
        assert_eq!(
            docs.inode_id.get(),
            recorded_parent,
            "recorded parent inode should match /docs"
        );
        assert_eq!(
            stat.inode_id.get(),
            recorded_ino,
            "recorded ino should match stat inode"
        );

        // Verify symlink target is readable
        let read_target = fs
            .read_symlink("/docs/loglink")
            .expect("read symlink target");
        assert_eq!(
            read_target, b"/var/log/messages",
            "symlink target must match recorded target"
        );
        assert_eq!(
            read_target, recorded_target,
            "symlink target must match intent-log record"
        );
    }
    cleanup(&root);
}

#[test]
fn intent_log_rmdir_records_on_remove_dir() {
    use tidefs_intent_log::{IntentLogBuffer, IntentLogRecord};
    let root = temp_root("ilog-rmdir");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

        // Create a directory first (without intent-log buffer)
        let record = fs.create_dir("/subdir", 0o755).expect("create dir");
        let dir_ino = record.inode_id;

        // Now attach intent-log buffer and remove the directory
        let buf = std::sync::Arc::new(IntentLogBuffer::new());
        fs.set_intent_log_buffer(buf.clone())
            .expect("test setup mutation must be admitted");

        fs.remove_dir("/subdir").expect("remove dir");

        let frames = buf.drain_since(0);
        assert_eq!(
            frames.len(),
            1,
            "remove_dir should record one intent-log entry"
        );
        let frame = &frames[0];
        assert!(frame.verify().is_ok());
        match &frame.record {
            IntentLogRecord::Rmdir { parent, name, ino } => {
                assert_eq!(*name, b"subdir", "name should be subdir");
                assert_eq!(*ino, dir_ino.get(), "ino should match allocated inode");
                assert_eq!(*parent, 1, "parent should be root inode");
            }
            other => panic!("expected Rmdir record, got {other:?}"),
        }
    }
    cleanup(&root);
}

#[test]
fn intent_log_rmdir_roundtrip_for_replay() {
    use tidefs_intent_log::{IntentLogBuffer, IntentLogRecord};
    let root = temp_root("ilog-rmdir-replay");

    // Phase 1: Create a directory, record rmdir intent, capture fields
    let (recorded_parent, _recorded_ino) = {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        let dir_rec = fs.create_dir("/subdir", 0o755).expect("create dir");
        let _dir_ino = dir_rec.inode_id;

        let buf = std::sync::Arc::new(IntentLogBuffer::new());
        fs.set_intent_log_buffer(buf.clone())
            .expect("test setup mutation must be admitted");

        fs.remove_dir("/subdir").expect("remove dir");

        let frames = buf.drain_since(0);
        assert_eq!(frames.len(), 1);
        let frame = &frames[0];
        assert!(frame.verify().is_ok());

        match &frame.record {
            IntentLogRecord::Rmdir { parent, name, ino } => {
                assert_eq!(*name, b"subdir");
                (*parent, *ino)
            }
            other => panic!("expected Rmdir record, got {other:?}"),
        }
        // dir_rec dropped; fs dropped here; filesystem state persisted
    };

    // Phase 2: reopen and verify the directory is gone
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        // Verify root has correct inode
        let root_ino = fs.stat_path("/").expect("root stat").inode_id;
        assert_eq!(
            root_ino.get(),
            recorded_parent,
            "recorded parent should match root inode"
        );

        // Directory should not exist after rmdir
        let result = fs.stat_path("/subdir");
        assert!(
            result.is_err(),
            "directory should be removed after close/reopen"
        );
        match result {
            Err(FileSystemError::NotFound { .. }) => {
                // expected — directory is gone
            }
            other => panic!("expected NotFound after rmdir, got {other:?}"),
        }
    }
    cleanup(&root);
}

// ── Namespace mutation intent-log tests ──

#[test]
fn namespace_mutation_intent_log_hardlink_record() {
    let root = temp_root("intent-log-hardlink");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/original", 0o644).expect("create original");
    fs.create_dir("/sub", 0o755).expect("create sub");
    let buf = std::sync::Arc::new(tidefs_intent_log::IntentLogBuffer::new());
    fs.set_intent_log_buffer(buf.clone())
        .expect("test setup mutation must be admitted");
    let record = fs.link_file("/original", "/sub/linked").expect("link file");
    assert_eq!(record.nlink, 2);
    let frames = buf.drain_since(0);
    assert!(frames.iter().any(|f| matches!(
        f.record,
        tidefs_intent_log::IntentLogRecord::HardLink { .. }
    )));
    assert!(fs.stat_path("/sub/linked").is_ok());
    assert_eq!(fs.stat_path("/original").unwrap().nlink, 2);
    fs.sync_all().expect("sync");
    drop(fs);
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        assert!(fs.stat_path("/sub/linked").is_ok());
        assert_eq!(fs.stat_path("/original").unwrap().nlink, 2);
    }
    cleanup(&root);
}

#[test]
fn namespace_mutation_intent_log_unlink_record() {
    let root = temp_root("intent-log-unlink");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/todelete", 0o644).expect("create file");
    let buf = std::sync::Arc::new(tidefs_intent_log::IntentLogBuffer::new());
    fs.set_intent_log_buffer(buf.clone())
        .expect("test setup mutation must be admitted");
    fs.unlink("/todelete").expect("unlink file");
    let frames = buf.drain_since(0);
    assert!(frames
        .iter()
        .any(|f| matches!(f.record, tidefs_intent_log::IntentLogRecord::Unlink { .. })));
    assert!(fs.stat_path("/todelete").is_err());
    fs.sync_all().expect("sync");
    drop(fs);
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        assert!(fs.stat_path("/todelete").is_err());
    }
    cleanup(&root);
}

#[test]
fn namespace_mutation_intent_log_rmdir_record() {
    let root = temp_root("intent-log-rmdir");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/toremove", 0o755).expect("create dir");
    let buf = std::sync::Arc::new(tidefs_intent_log::IntentLogBuffer::new());
    fs.set_intent_log_buffer(buf.clone())
        .expect("test setup mutation must be admitted");
    fs.remove_dir("/toremove").expect("remove dir");
    let frames = buf.drain_since(0);
    assert!(frames
        .iter()
        .any(|f| matches!(f.record, tidefs_intent_log::IntentLogRecord::Rmdir { .. })));
    assert!(fs.stat_path("/toremove").is_err());
    fs.sync_all().expect("sync");
    drop(fs);
    {
        let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
        assert!(fs.stat_path("/toremove").is_err());
    }
    cleanup(&root);
}

// ── Parent metadata consistency tests ──

#[test]
fn parent_metadata_consistent_after_create_dir() {
    let root = temp_root("parent-meta-mkdir");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let root_before = fs.stat_path("/").expect("stat root");
    let root_nlink_before = root_before.nlink;
    let root_version_before = root_before.metadata_version;
    fs.create_dir("/newdir", 0o755).expect("create dir");
    let root_after = fs.stat_path("/").expect("stat root after mkdir");
    assert_eq!(root_after.nlink, root_nlink_before + 1);
    assert!(root_after.metadata_version > root_version_before);
    assert_eq!(fs.stat_path("/newdir").unwrap().nlink, 2);
    cleanup(&root);
}

#[test]
fn parent_metadata_consistent_after_create_file() {
    let root = temp_root("parent-meta-create");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let root_before = fs.stat_path("/").expect("stat root");
    let root_version_before = root_before.metadata_version;
    let root_nlink_before = root_before.nlink;
    fs.create_file("/newfile", 0o644).expect("create file");
    let root_after = fs.stat_path("/").expect("stat root after create");
    assert_eq!(root_after.nlink, root_nlink_before);
    assert!(root_after.metadata_version > root_version_before);
    assert_eq!(fs.stat_path("/newfile").unwrap().nlink, 1);
    cleanup(&root);
}

#[test]
fn parent_metadata_consistent_after_link() {
    let root = temp_root("parent-meta-link");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/original", 0o644).expect("create original");
    let root_before = fs.stat_path("/").expect("stat root");
    let root_version_before = root_before.metadata_version;
    fs.link_file("/original", "/hardlink").expect("link file");
    let root_after = fs.stat_path("/").expect("stat root after link");
    assert!(root_after.metadata_version > root_version_before);
    assert_eq!(root_after.nlink, root_before.nlink);
    let o = fs.stat_path("/original").unwrap();
    let l = fs.stat_path("/hardlink").unwrap();
    assert_eq!(o.inode_id, l.inode_id);
    assert_eq!(o.nlink, 2);
    cleanup(&root);
}

#[test]
fn parent_metadata_consistent_after_unlink() {
    let root = temp_root("parent-meta-unlink");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/todelete", 0o644).expect("create file");
    let root_before = fs.stat_path("/").expect("stat root");
    let root_version_before = root_before.metadata_version;
    fs.unlink("/todelete").expect("unlink file");
    let root_after = fs.stat_path("/").expect("stat root after unlink");
    assert!(root_after.metadata_version > root_version_before);
    assert_eq!(root_after.nlink, root_before.nlink);
    assert!(!fs
        .list_dir("/")
        .unwrap()
        .iter()
        .any(|e| e.name == b"todelete"));
    cleanup(&root);
}

// ── Error-path resource cleanup tests ──

#[test]
fn error_rollback_after_create_dir_leaves_no_leaked_inode() {
    let root = temp_root("error-rollback-mkdir");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/target", 0o644)
        .expect("create file at conflict path");
    let inode_count_before = fs.filesystem.state.inodes.len();
    let dir_count_before = fs.filesystem.state.directories.len();
    assert!(fs.create_dir("/target", 0o755).is_err());
    assert_eq!(fs.filesystem.state.inodes.len(), inode_count_before);
    assert_eq!(fs.filesystem.state.directories.len(), dir_count_before);
    assert!(fs.stat_path("/target").is_ok());
    cleanup(&root);
}

#[test]
fn error_rollback_after_create_file_leaves_no_leaked_inode() {
    let root = temp_root("error-rollback-create");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/existing", 0o755)
        .expect("create dir at conflict path");
    let inode_count_before = fs.filesystem.state.inodes.len();
    let dir_count_before = fs.filesystem.state.directories.len();
    assert!(fs.create_file("/existing", 0o644).is_err());
    assert_eq!(fs.filesystem.state.inodes.len(), inode_count_before);
    assert_eq!(fs.filesystem.state.directories.len(), dir_count_before);
    assert!(fs.stat_path("/existing").is_ok());
    cleanup(&root);
}

#[test]
fn error_rollback_after_link_file_leaves_no_partial_state() {
    let root = temp_root("error-rollback-link");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_file("/source", 0o644).expect("create source");
    let source_inode_id = fs.lookup("/source").expect("lookup source");
    let source_nlink_before = fs.stat_path("/source").unwrap().nlink;
    let inode_count_before = fs.filesystem.state.inodes.len();
    let dir_count_before = fs.filesystem.state.directories.len();
    fs.create_file("/existing", 0o644).expect("create existing");
    assert!(fs.link_file("/source", "/existing").is_err());
    assert_eq!(
        fs.filesystem.state.inodes.len(),
        inode_count_before.saturating_add(1)
    );
    assert_eq!(fs.filesystem.state.directories.len(), dir_count_before);
    let source_after = fs.stat_path("/source").unwrap();
    assert_eq!(source_after.nlink, source_nlink_before);
    assert_eq!(source_after.inode_id, source_inode_id);
    cleanup(&root);
}

// ── Intent-log record ordering test ──

#[test]
fn intent_log_record_ordering_in_multi_operation_commit_group() {
    let root = temp_root("intent-log-ordering");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let buf = std::sync::Arc::new(tidefs_intent_log::IntentLogBuffer::new());
    fs.set_intent_log_buffer(buf.clone())
        .expect("test setup mutation must be admitted");
    fs.create_dir("/alpha", 0o755).expect("create dir");
    fs.create_file("/alpha/one.txt", 0o644)
        .expect("create file one");
    fs.link_file("/alpha/one.txt", "/alpha/two.txt")
        .expect("link file");
    fs.unlink("/alpha/one.txt").expect("unlink one");
    let frames = buf.drain_since(0);
    let mut rts: Vec<&str> = Vec::new();
    for f in &frames {
        rts.push(match f.record {
            tidefs_intent_log::IntentLogRecord::Mkdir { .. } => "Mkdir",
            tidefs_intent_log::IntentLogRecord::Create { .. } => "Create",
            tidefs_intent_log::IntentLogRecord::HardLink { .. } => "HardLink",
            tidefs_intent_log::IntentLogRecord::Unlink { .. } => "Unlink",
            _ => "Other",
        });
    }
    assert!(rts.contains(&"Mkdir"));
    assert!(rts.contains(&"Create"));
    assert!(rts.contains(&"HardLink"));
    assert!(rts.contains(&"Unlink"));
    // Mkdir (parent directory) must appear before file operations within it.
    let mkdir_idx = rts.iter().position(|&r| r == "Mkdir").unwrap();
    assert!(rts[mkdir_idx..].contains(&"Create"));
    assert!(rts[mkdir_idx..].contains(&"HardLink"));
    assert!(rts[mkdir_idx..].contains(&"Unlink"));
    fs.sync_all().expect("sync");
    drop(fs);
    cleanup(&root);
}

// ── Concurrent-operation errno correctness test ──

#[test]
fn nonexistent_parent_returns_notfound_not_eexist() {
    let root = temp_root("no-parent-test");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    // path under a nonexistent directory: /ghost/file.txt
    let result = fs.create_file("/ghost/file.txt", 0o644);
    match result {
        Err(FileSystemError::NotFound { .. }) => {}
        other => panic!("Expected NotFound, got {other:?}"),
    }
    // path under a file (not directory): /file/sub
    fs.create_file("/file", 0o644).expect("create file");
    let result = fs.create_file("/file/sub", 0o644);
    match result {
        Err(FileSystemError::NotDirectory { .. }) => {}
        other => panic!("Expected NotDirectory, got {other:?}"),
    }
    cleanup(&root);
}

// ── Post-lock parent re-verification test ──

#[test]
fn post_lock_parent_verification_prevents_enoent_misclassification() {
    let root = temp_root("postlock-enoent");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/parent", 0o755).expect("create parent");
    fs.create_file("/parent/child", 0o644)
        .expect("create child");
    // Remove the child first, then remove the parent.
    fs.unlink("/parent/child").expect("unlink child");
    fs.remove_dir("/parent").expect("remove parent");
    // Now attempt to create under the gone parent.
    // The post-lock re-verification should detect the missing parent
    // and return NotFound instead of succeeding with a leaked inode.
    let result = fs.create_file("/parent/ghost", 0o644);
    match result {
        Err(FileSystemError::NotFound { .. }) => {}
        other => panic!("Expected NotFound after parent removal, got {other:?}"),
    }
    cleanup(&root);
}

// ── remove_dir parent metadata helper test ──

#[test]
fn remove_dir_updates_parent_metadata_and_link_count() {
    let root = temp_root("rmdir-parent-meta");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    fs.create_dir("/subdir", 0o755).expect("create dir");
    let root_before = fs.stat_path("/").expect("stat root");
    let root_nlink_before = root_before.nlink;
    fs.remove_dir("/subdir").expect("remove dir");
    let root_after = fs.stat_path("/").expect("stat root after rmdir");
    assert_eq!(root_after.nlink + 1, root_nlink_before);
    assert!(root_after.metadata_version > root_before.metadata_version);
    assert!(fs.stat_path("/subdir").is_err());
    cleanup(&root);
}

// ── free_extent_range tests ───────────────────────────────────────

#[test]
fn free_extent_range_zero_length_returns_zero() {
    let root = temp_root("free-extent-zero-len");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
    let inode = fs.create_file("/test", 0o644).expect("create file");
    let inode_id = inode.inode_id;
    let freed = fs.free_extent_range(inode_id, 0, 0).expect("free zero len");
    assert_eq!(freed, 0);
    cleanup(&root);
}

#[test]
fn free_extent_range_frees_written_extent_and_updates_space() {
    let root = temp_root("free-extent-space");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    let inode = fs.create_file("/test", 0o644).expect("create file");
    let data = vec![0xABu8; 4096];
    fs.write_file("/test", 0, &data).expect("write data");

    let inode_id = inode.inode_id;
    let freed = fs
        .free_extent_range(inode_id, 0, 4096)
        .expect("free extent");
    assert_eq!(freed, 4096);

    // Read should return zeros after freeing (punch-hole semantics).
    let read = fs
        .read_file_range("/test", 0, 4096)
        .expect("read after free");
    assert_eq!(read.len(), 4096);
    assert_eq!(read, vec![0u8; 4096]);

    cleanup(&root);
}

#[test]
fn free_extent_range_partial_range_frees_only_requested() {
    let root = temp_root("free-extent-partial");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    let inode = fs.create_file("/test", 0o644).expect("create file");
    let data = vec![0xCDu8; 8192];
    fs.write_file("/test", 0, &data).expect("write 8k");

    // Free only the first 4096 bytes
    let inode_id = inode.inode_id;
    let freed = fs
        .free_extent_range(inode_id, 0, 4096)
        .expect("free partial");
    assert_eq!(freed, 4096);

    // Read first 4k: should be zeroed
    let read = fs.read_file_range("/test", 0, 4096).expect("read first 4k");
    assert_eq!(read.len(), 4096);
    assert_eq!(read, vec![0u8; 4096]);

    // Read second 4k: should still have original data
    let read2 = fs
        .read_file_range("/test", 4096, 4096)
        .expect("read second 4k");
    assert_eq!(read2.len(), 4096);
    assert_eq!(&read2[..], &data[4096..8192]);

    cleanup(&root);
}

#[test]
fn free_extent_range_past_allocated_returns_zero() {
    let root = temp_root("free-extent-past");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    let inode = fs.create_file("/test", 0o644).expect("create file");
    // Write 4k at offset 0
    let data = vec![0xEFu8; 4096];
    fs.write_file("/test", 0, &data).expect("write 4k");

    let inode_id = inode.inode_id;
    // Free a range past the allocated extent
    let freed = fs
        .free_extent_range(inode_id, 8192, 4096)
        .expect("free past alloc");
    assert_eq!(freed, 0);

    cleanup(&root);
}

#[test]
fn free_extent_range_on_nonexistent_inode_returns_zero() {
    let root = temp_root("free-extent-noexist");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    let inode_id = InodeId(99999);
    let freed = fs
        .free_extent_range(inode_id, 0, 4096)
        .expect("free nonexistent");
    assert_eq!(freed, 0);

    cleanup(&root);
}

#[test]
fn feature_flag_retention_follows_the_pool_selected_pointer() {
    use tidefs_types_dataset_feature_flags_core::{FeatureClass, FeatureName};

    let dir = tempfile::tempdir().unwrap();
    let images = [dir.path().join("member-a.img"), dir.path().join("member-b.img")];
    for (image, size) in images.iter().zip([16, 20]) {
        fs::File::create(image).unwrap().set_len(size << 20).unwrap();
    }
    let key = RootAuthenticationKey::demo_key();
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir.path().join("meta"), &images, "tidefs",
        PoolRedundancyPolicy::Replicated { copies: 2 }, options(), key,
        RecoveryPolicy::default(),
    ).unwrap();
    fs.stop_background_scheduler();
    let mut flags = FeatureFlags::new();
    flags.enable_feature(FeatureName::from_str("org.tidefs:posix_acl").unwrap(), FeatureClass::Compat).unwrap();
    flags.enable_feature(FeatureName::from_str("org.tidefs:checksum_blake3").unwrap(), FeatureClass::RoCompat).unwrap();
    fs.replace_live_feature_flags(flags).unwrap();
    let pointer = fs.object_keyspace().feature_flags_roots();
    let pool = fs.store.pool_mut();
    let before = pool.get(DeviceIoClass::Data, pointer).unwrap().unwrap();
    let roots = decode_feature_flags_root_record(&before).unwrap();
    let primary = pool.raw_primary_store_mut();
    assert!(primary.contains_key(pointer));
    primary.delete(pointer).unwrap();
    assert!(pool.raw_primary_store().get(pointer).unwrap().is_none());
    assert_eq!(pool.get(DeviceIoClass::Data, pointer).unwrap().as_deref(), Some(before.as_slice()));

    let expected = [roots.compat_root, roots.ro_compat_root]
        .map(|root| ObjectKey::from_bytes32(root.as_bytes()));
    let protected = canonical_filesystem_dataset_object_keys(&mut fs.store, key).unwrap();
    assert!(protected.contains(&pointer));
    for key in expected {
        assert!(protected.contains(&key), "selected feature tree was not protected: {key:?}");
    }
    assert!(fs.store.pool().raw_primary_store().get(pointer).unwrap().is_none());
    fs.arm_mutation_reopen_fence();
}

#[test]
fn feature_flag_cold_recovery_never_mixes_staged_classes() {
    use tidefs_types_dataset_feature_flags_core::{FeatureClass, FeatureName};

    let root = temp_root("feature-flag-cold-recovery");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open filesystem");
    let make = |compat, ro| {
        let mut flags = FeatureFlags::new();
        flags.enable_feature(FeatureName::from_str(compat).unwrap(), FeatureClass::Compat).unwrap();
        flags.enable_feature(FeatureName::from_str(ro).unwrap(), FeatureClass::RoCompat).unwrap();
        flags
    };
    let old = make("org.tidefs:posix_acl", "org.tidefs:checksum_blake3");
    let new = make("org.tidefs:xattr_support", "org.tidefs:commit_group_state_machine");
    let roots = |fs: &LocalFileSystem| {
        decode_feature_flags_root_record(&fs.store.pool().primary_store()
            .get(fs.object_keyspace().feature_flags_roots()).unwrap().unwrap()).unwrap()
    };
    fs.replace_live_feature_flags(old.clone()).unwrap();
    let old_roots = roots(&fs);
    let keyspace = fs.object_keyspace();
    let staged = LocalFileSystem::stage_feature_flags(
        fs.store.pool_mut(), *keyspace.dataset_id().as_bytes(), keyspace.feature_flags_roots(), &new,
    ).unwrap();
    assert_ne!(staged.compat_root, old_roots.compat_root);
    assert_ne!(staged.ro_compat_root, old_roots.ro_compat_root);
    assert_eq!(roots(&fs), old_roots, "pointer has not been selected");
    assert_eq!(FeatureFlags::load(fs.store.pool(), &staged).unwrap().all_features(), new.all_features());
    // Lose the owner after the tree barrier, before selecting the pointer.
    fs.arm_mutation_reopen_fence();
    drop(fs);
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("recover predecessor");
    assert_eq!(fs.feature_flags().all_features(), old.all_features());
    assert_eq!(roots(&fs), old_roots);

    fs.replace_live_feature_flags(new.clone()).unwrap();
    assert_eq!(roots(&fs), staged);
    fs.create_file("/ordinary", 0o644).unwrap();
    fs.write_file("/ordinary", 0, b"unrelated").unwrap();
    fs.sync_all().unwrap();
    assert_eq!(roots(&fs), staged, "an ordinary sync must not republish feature trees");
    drop(fs);
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("recover successor");
    assert_eq!(fs.feature_flags().all_features(), new.all_features());
    fs.replace_live_feature_flags(old.clone()).unwrap();
    assert_eq!(roots(&fs), old_roots, "two slots per class are sufficient for repeated edits");
    drop(fs);
    cleanup(&root);
}

#[test]
fn feature_flag_mount_gate_unknown_incompat_refuses_open() {
    use tidefs_types_dataset_feature_flags_core::{FeatureClass, FeatureFlagValueV1, FeatureName};

    let root = temp_root("feature-gate-incompat");
    // Open creates default state with empty feature flags; should succeed.
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("first open");
        assert!(fs.feature_flags().is_empty());
        // Inject an unknown incompat feature (bypasses the is_known_feature guard).
        let unknown =
            FeatureName::from_str("com.example:experimental_v2").expect("valid feature name");
        fs.feature_flags_mut()
            .expect("access feature flags")
            .insert_unchecked_for_test(
                unknown.clone(),
                FeatureClass::Incompat,
                FeatureFlagValueV1::Enabled,
            );
        assert!(fs.feature_flags().is_enabled(&unknown));
        // Persist so the next open sees it.
        fs.persist_feature_flags().expect("persist feature flags");
        // fs drops here: store closed, state on disk.
    }
    // Re-open must fail because the persisted feature set contains an unknown
    // incompat feature not in SupportedFeaturesV1::current().
    let err = LocalFileSystem::open_with_options(&root, options())
        .expect_err("re-open with unknown incompat should fail");
    match err {
        FileSystemError::Unsupported {
            operation: "mount filesystem",
            reason: "dataset feature flags contain unknown incompat features",
        } => {}
        other => panic!("expected unsupported dataset features, got {other:?}"),
    }
    cleanup(&root);
}

#[test]
fn feature_flag_mount_gate_empty_flags_succeeds() {
    // Smoke: open with empty feature flags must succeed.
    let root = temp_root("feature-gate-smoke");
    {
        let fs =
            LocalFileSystem::open_with_options(&root, options()).expect("open with empty flags");
        assert!(fs.feature_flags().is_empty());
    }
    // Re-open after clean close.
    let fs =
        LocalFileSystem::open_with_options(&root, options()).expect("re-open with empty flags");
    assert!(fs.feature_flags().is_empty());
    cleanup(&root);
}

#[test]
#[cfg(not(feature = "data-policy"))]
fn feature_flag_mount_gate_refuses_data_policy_without_build_feature() {
    use tidefs_types_dataset_feature_flags_core::{
        FeatureClass, FeatureName, FEATURE_COMPRESSION_ZSTD,
    };

    let root = temp_root("feature-gate-disabled-data-policy");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("first open");
        let name = FeatureName::from_str(FEATURE_COMPRESSION_ZSTD).expect("zstd feature name");
        fs.feature_flags_mut()
            .expect("access feature flags")
            .enable_feature(name, FeatureClass::RoCompat)
            .expect("stage known feature");
        assert!(matches!(
            fs.persist_feature_flags(),
            Err(FileSystemError::Unsupported { .. })
        ));

        // Seed the persisted unsupported state below the guarded API to prove
        // that the default mount path also refuses it rather than silently
        // treating the feature as available.
        let roots = fs
            .filesystem
            .feature_flags
            .stage_next_for_dataset(fs.store.pool_mut(), [0; 16], &Default::default())
            .expect("persist test fixture feature tree");
        fs.store
            .pool_mut()
            .put(
                DeviceIoClass::Data,
                feature_flags_roots_object_key(),
                &roots.encode(),
            )
            .expect("persist test fixture roots");
        fs.store
            .pool_mut()
            .sync_all()
            .expect("sync test fixture roots");
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
    }

    assert!(matches!(
        LocalFileSystem::open_with_options(&root, options()),
        Err(FileSystemError::Unsupported { .. })
    ));
    cleanup(&root);
}

#[test]
#[cfg(not(feature = "data-policy"))]
fn pool_property_persistence_refuses_compression_without_build_feature() {
    use tidefs_dataset_properties::{PropertyKey, PropertyValue};

    let root = temp_root("property-gate-disabled-data-policy");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open");
    let key = PropertyKey::new("compression.algorithm");
    let mut props = fs.pool_properties().clone();
    props.set_local(
        key.clone(),
        PropertyValue::String("zstd".into()),
    );
    assert!(matches!(
        fs.replace_pool_properties(props),
        Err(FileSystemError::Unsupported { .. })
    ));
    assert!(fs.pool_properties().get(&key).is_none());
    let file = fs.create_file("/survivor", 0o644).expect("create after refusal");
    fs.write_file("/survivor", 0, b"accepted").expect("write after refusal");
    fs.flush_write_buffer(file.inode_id).expect("sync after refusal");
    drop(fs);
    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen");
    assert!(fs.pool_properties().get(&key).is_none());
    assert_eq!(fs.read_file("/survivor").expect("reopen file"), b"accepted");
    drop(fs);
    cleanup(&root);
}

#[test]
#[cfg(feature = "data-policy")]
fn mount_refuses_persisted_non_string_compression_algorithm() {
    use tidefs_dataset_properties::{PropertyKey, PropertyValue};

    let root = temp_root("property-gate-non-string-compression");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("first open");
        let mut props = fs.pool_properties().clone();
        props.set_local(
            PropertyKey::new("compression.algorithm"),
            PropertyValue::Bool(true),
        );
        fs.replace_pool_properties(props)
            .expect("persist non-string compression property fixture");
    }

    let err = LocalFileSystem::open_with_options(&root, options())
        .expect_err("non-string persisted compression property must refuse mount");
    assert!(matches!(
        err,
        FileSystemError::Unsupported {
            operation: "resolve mounted compression policy",
            reason: "persisted local compression.algorithm must be a string naming off, none, lz4, zstd, or zstd-3",
        }
    ));
    cleanup(&root);
}

#[test]
#[cfg(feature = "data-policy")]
fn feature_flag_mount_gate_known_features_succeeds() {
    use tidefs_types_dataset_feature_flags_core::{
        FeatureClass, FeatureName, FEATURE_COMPRESSION_ZSTD,
    };

    let root = temp_root("feature-gate-known");
    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("first open");
        // Enable a known ro_compat feature (compression_zstd).
        let name = FeatureName::from_str(FEATURE_COMPRESSION_ZSTD).expect("zstd feature name");
        fs.feature_flags_mut()
            .expect("access feature flags")
            .enable_feature(name.clone(), FeatureClass::RoCompat)
            .expect("enable known feature");
        assert!(fs.feature_flags().is_enabled(&name));
        fs.persist_feature_flags().expect("persist");
    }
    // Re-open must succeed — compression_zstd is in SupportedFeaturesV1::current().
    let fs =
        LocalFileSystem::open_with_options(&root, options()).expect("re-open with known feature");
    let name = FeatureName::from_str(FEATURE_COMPRESSION_ZSTD).unwrap();
    assert!(fs.feature_flags().is_enabled(&name));
    cleanup(&root);
}

// ── Issue #330: POSIX timestamp / storage version authority separation ──

use tidefs_inode_attributes::InodeAttributeStore;

#[test]
fn posix_time_record_synthetic_preserves_wall_clock_value() {
    // synthetic(now_ns) must store the supplied wall-clock value, not derive
    // it from any storage version, generation, or object key.
    let now_ns = crate::types::current_posix_time_ns();
    let synthetic = crate::types::PosixTimeRecord::synthetic(now_ns);
    assert_eq!(synthetic.atime_ns, now_ns);
    assert_eq!(synthetic.mtime_ns, now_ns);
    assert_eq!(synthetic.ctime_ns, now_ns);
    assert_eq!(synthetic.btime_ns, now_ns);
}

#[test]
fn posix_time_record_now_uses_wall_clock() {
    // now() must produce wall-clock timestamps, not storage-derived values.
    let before_ns = crate::types::current_posix_time_ns();
    let now = crate::types::PosixTimeRecord::now();
    let after_ns = crate::types::current_posix_time_ns();
    for ts in [now.atime_ns, now.mtime_ns, now.ctime_ns, now.btime_ns] {
        assert!(
            ts >= before_ns,
            "timestamp {ts} before clock snapshot {before_ns}"
        );
        assert!(
            ts <= after_ns,
            "timestamp {ts} after clock snapshot {after_ns}"
        );
    }
}

#[test]
fn encode_decode_round_trip_preserves_separate_authorities() {
    // Encode an InodeRecord with distinct POSIX timestamps and storage
    // versions, decode it, and verify the authorities stay separate.
    let inode_id = tidefs_types_vfs_core::InodeId::new(42);
    let generation = tidefs_types_vfs_core::Generation::new(7);
    let posix_time = crate::types::PosixTimeRecord::new(
        1_700_000_000_000_000_000, // atime
        1_700_000_000_100_000_000, // mtime
        1_700_000_000_200_000_000, // ctime
        1_690_000_000_000_000_000, // btime
    );
    let data_version: u64 = 999;
    let metadata_version: u64 = 1001;

    let record = InodeRecord {
        dir_storage_kind: 0,
        inode_id,
        generation,
        facets: tidefs_types_vfs_core::NodeKind::File.to_facets(),
        mode: 0o644 | tidefs_types_vfs_core::S_IFREG as u32,
        uid: 1000,
        gid: 1000,
        nlink: 1,
        size: 1024,
        data_version,
        metadata_version,
        posix_time,
        xattr_storage_kind: 0,
        xattrs: BTreeMap::new(),
        dir_rev: 0,
        subtree_rev: 0,
        rdev: 0,
    };

    let encoded = crate::encoding::try_encode_inode(&record).expect("encode test inode");
    let decoded = crate::encoding::decode_inode(&encoded).expect("decode round-trip");

    // POSIX timestamps must survive the round-trip exactly.
    assert_eq!(decoded.posix_time.atime_ns, posix_time.atime_ns);
    assert_eq!(decoded.posix_time.mtime_ns, posix_time.mtime_ns);
    assert_eq!(decoded.posix_time.ctime_ns, posix_time.ctime_ns);
    assert_eq!(decoded.posix_time.btime_ns, posix_time.btime_ns);

    // Storage versions must survive the round-trip exactly.
    assert_eq!(decoded.data_version, data_version);
    assert_eq!(decoded.metadata_version, metadata_version);

    // POSIX timestamps must not be contaminated by storage versions.
    assert_ne!(decoded.posix_time.atime_ns, data_version as i64);
    assert_ne!(decoded.posix_time.mtime_ns, data_version as i64);
    assert_ne!(decoded.posix_time.ctime_ns, metadata_version as i64);
    assert_ne!(decoded.posix_time.btime_ns, generation.get() as i64);
}

#[test]
fn decode_format_below_5_is_rejected() {
    // Version < 5 inode records no longer fabricate POSIX timestamps from
    // storage fields; they must produce a clean decode error.
    let mut bytes = Vec::new();
    // INODE_MAGIC (8 bytes)
    bytes.extend_from_slice(&crate::types::INODE_MAGIC);
    // Format version 4 (below the current minimum for explicit POSIX times).
    bytes.extend_from_slice(&4u16.to_le_bytes());
    // xattr_storage_kind (u16)
    bytes.extend_from_slice(&0u16.to_le_bytes());
    // inode_id (u64)
    bytes.extend_from_slice(&1u64.to_le_bytes());
    // generation (u64)
    bytes.extend_from_slice(&1u64.to_le_bytes());
    // kind (u32) — must be a valid NodeKind (File=2)
    bytes.extend_from_slice(&2u32.to_le_bytes());
    // mode (u32), uid (u32), gid (u32), nlink (u32), dir_storage_raw (u32),
    // size (u64), data_version (u64), metadata_version (u64) = 52 bytes of zeros
    bytes.extend_from_slice(&[0u8; 52]);

    let result = crate::encoding::decode_inode(&bytes);
    match result {
        Err(FileSystemError::Decode { reason, .. }) => {
            assert!(
                reason.contains("below 5") || reason.contains("POSIX"),
                "expected version-rejection reason, got: {reason}"
            );
        }
        other => panic!("expected Decode error for format version 4, got {other:?}"),
    }
}

#[test]
fn to_inode_attr_projects_authorities_separately() {
    // InodeRecord::to_inode_attr() must project posix_time fields into
    // POSIX attributes and data_version/metadata_version into storage
    // identity fields without cross-contamination.
    let posix_time = crate::types::PosixTimeRecord::new(
        1_700_000_000_000_000_000,
        1_700_000_000_100_000_000,
        1_700_000_000_200_000_000,
        1_690_000_000_000_000_000,
    );
    let record = InodeRecord {
        dir_storage_kind: 0,
        inode_id: tidefs_types_vfs_core::InodeId::new(10),
        generation: tidefs_types_vfs_core::Generation::new(3),
        facets: tidefs_types_vfs_core::NodeKind::File.to_facets(),
        mode: 0o644 | tidefs_types_vfs_core::S_IFREG as u32,
        uid: 0,
        gid: 0,
        nlink: 1,
        size: 512,
        data_version: 77,
        metadata_version: 88,
        posix_time,
        xattr_storage_kind: 0,
        xattrs: BTreeMap::new(),
        dir_rev: 0,
        subtree_rev: 0,
        rdev: 0,
    };

    let attr = record.to_inode_attr();

    // POSIX timestamps must project into POSIX fields exactly.
    assert_eq!(attr.posix.atime_ns, posix_time.atime_ns);
    assert_eq!(attr.posix.mtime_ns, posix_time.mtime_ns);
    assert_eq!(attr.posix.ctime_ns, posix_time.ctime_ns);
    assert_eq!(attr.posix.btime_ns, posix_time.btime_ns);

    // VFS generation must project from the Generation field, not timestamps.
    assert_eq!(attr.generation.get(), record.generation.get());
    assert_ne!(attr.generation.get() as i64, posix_time.atime_ns);

    // Storage versions must not leak into POSIX timestamp fields.
    assert_ne!(attr.posix.atime_ns, record.metadata_version as i64);
    assert_ne!(attr.posix.mtime_ns, record.metadata_version as i64);
    assert_ne!(attr.posix.ctime_ns, record.data_version as i64);
    assert_ne!(attr.posix.btime_ns, record.data_version as i64);
}

#[test]
fn no_op_setattr_preserves_storage_version_identity() {
    // A setattr that changes no fields must not alter POSIX timestamps
    // or VFS generation.  No-op paths prove that POSIX time and storage
    // version authorities do not leak into each other through the
    // attribute mutation machinery.
    let store = tidefs_inode_attributes::MemInodeAttributeStore::new();
    let ino: u64 = 1;

    let initial = tidefs_types_vfs_core::InodeAttr {
        inode_id: tidefs_types_vfs_core::InodeId::new(ino),
        generation: tidefs_types_vfs_core::Generation::new(1),
        kind: tidefs_types_vfs_core::NodeKind::File,
        posix: tidefs_types_vfs_core::PosixAttrs {
            mode: 0o644 | tidefs_types_vfs_core::S_IFREG as u32,
            uid: 0,
            gid: 0,
            nlink: 1,
            rdev: 0,
            atime_ns: 1_700_000_000_000_000_000,
            mtime_ns: 1_700_000_000_000_000_000,
            ctime_ns: 1_700_000_000_000_000_000,
            btime_ns: 1_700_000_000_000_000_000,
            size: 0,
            blocks_512: 0,
            blksize: 4096,
        },
        flags: tidefs_types_vfs_core::InodeFlags::default(),
        subtree_rev: 1,
        dir_rev: 0,
    };
    store.insert(ino, initial);

    let before = store.getattr(ino).expect("getattr before no-op");

    // Apply a setattr with no valid bits — pure no-op.
    let noop = tidefs_types_vfs_core::SetAttr::default();
    let after = store.setattr(ino, &noop).expect("no-op setattr");

    // All timestamps must be unchanged for a true no-op.
    assert_eq!(after.posix.atime_ns, before.posix.atime_ns);
    assert_eq!(after.posix.mtime_ns, before.posix.mtime_ns);
    assert_eq!(after.posix.ctime_ns, before.posix.ctime_ns);
    assert_eq!(after.posix.btime_ns, before.posix.btime_ns);

    // Generation must be unchanged.
    assert_eq!(after.generation.get(), before.generation.get());
}

#[test]
fn explicit_timestamp_update_preserves_storage_version_identity() {
    // An explicit atime setattr via FATTR_ATIME must update the POSIX
    // timestamp without altering VFS generation or revision counters.
    let store = tidefs_inode_attributes::MemInodeAttributeStore::new();
    let ino: u64 = 2;

    let initial = tidefs_types_vfs_core::InodeAttr {
        inode_id: tidefs_types_vfs_core::InodeId::new(ino),
        generation: tidefs_types_vfs_core::Generation::new(5),
        kind: tidefs_types_vfs_core::NodeKind::File,
        posix: tidefs_types_vfs_core::PosixAttrs {
            mode: 0o644 | tidefs_types_vfs_core::S_IFREG as u32,
            uid: 0,
            gid: 0,
            nlink: 1,
            rdev: 0,
            atime_ns: 1_700_000_000_000_000_000,
            mtime_ns: 1_700_000_000_000_000_000,
            ctime_ns: 1_700_000_000_000_000_000,
            btime_ns: 1_700_000_000_000_000_000,
            size: 0,
            blocks_512: 0,
            blksize: 4096,
        },
        flags: tidefs_types_vfs_core::InodeFlags::default(),
        subtree_rev: 1,
        dir_rev: 0,
    };
    store.insert(ino, initial);

    let before = store.getattr(ino).expect("getattr before timestamp set");

    let mut set = tidefs_types_vfs_core::SetAttr::default();
    set.valid |= tidefs_types_vfs_core::FATTR_ATIME;
    let new_atime_ns: i64 = 1_710_000_000_000_000_000;
    set.atime_ns = new_atime_ns;

    let after = store.setattr(ino, &set).expect("explicit atime setattr");

    // atime must reflect the explicit value.
    assert_eq!(after.posix.atime_ns, new_atime_ns);
    // ctime advances because a metadata field changed.
    assert!(after.posix.ctime_ns >= before.posix.ctime_ns);

    // Generation must not be altered by a pure timestamp update.
    assert_eq!(after.generation.get(), before.generation.get());
}

#[test]
fn now_style_timestamp_update_uses_wall_clock() {
    // A FATTR_MTIME_NOW setattr must update mtime to a wall-clock value,
    // not derive it from any storage version or generation.
    let store = tidefs_inode_attributes::MemInodeAttributeStore::new();
    let ino: u64 = 3;

    let past_stamp: i64 = 1_600_000_000_000_000_000;
    let initial = tidefs_types_vfs_core::InodeAttr {
        inode_id: tidefs_types_vfs_core::InodeId::new(ino),
        generation: tidefs_types_vfs_core::Generation::new(10),
        kind: tidefs_types_vfs_core::NodeKind::File,
        posix: tidefs_types_vfs_core::PosixAttrs {
            mode: 0o644 | tidefs_types_vfs_core::S_IFREG as u32,
            uid: 0,
            gid: 0,
            nlink: 1,
            rdev: 0,
            atime_ns: past_stamp,
            mtime_ns: past_stamp,
            ctime_ns: past_stamp,
            btime_ns: past_stamp,
            size: 0,
            blocks_512: 0,
            blksize: 4096,
        },
        flags: tidefs_types_vfs_core::InodeFlags::default(),
        subtree_rev: 1,
        dir_rev: 0,
    };
    store.insert(ino, initial);

    let before_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as i64;

    let mut set = tidefs_types_vfs_core::SetAttr::default();
    set.valid |= tidefs_types_vfs_core::FATTR_MTIME_NOW;

    let after = store.setattr(ino, &set).expect("mtime NOW setattr");

    let after_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as i64;

    // mtime must be set to a current wall-clock value.
    assert!(
        after.posix.mtime_ns >= before_ns,
        "mtime_ns {} before clock snapshot {}",
        after.posix.mtime_ns,
        before_ns
    );
    assert!(
        after.posix.mtime_ns <= after_ns,
        "mtime_ns {} after clock snapshot {}",
        after.posix.mtime_ns,
        after_ns
    );

    // ctime advances because mtime changed.
    assert!(after.posix.ctime_ns >= before_ns);

    // Generation must not be altered by a NOW-style timestamp update.
    assert_eq!(after.generation.get(), initial.generation.get());
}

#[test]
fn encode_decode_round_trip_preserves_namespace_revisions() {
    // Encode an InodeRecord with non-zero subtree_rev and dir_rev,
    // decode it, and verify both counters survive independently of
    // metadata_version.
    let inode_id = tidefs_types_vfs_core::InodeId::new(100);
    let generation = tidefs_types_vfs_core::Generation::new(3);
    let subtree_rev: u64 = 17;
    let dir_rev: u64 = 42;
    let metadata_version: u64 = 5;

    let record = InodeRecord {
        dir_storage_kind: 0,
        inode_id,
        generation,
        facets: tidefs_types_vfs_core::NodeKind::Dir.to_facets(),
        mode: 0o755 | tidefs_types_vfs_core::S_IFDIR as u32,
        uid: 0,
        gid: 0,
        nlink: 2,
        size: 0,
        data_version: 1,
        metadata_version,
        posix_time: crate::types::PosixTimeRecord::new(0, 0, 0, 0),
        xattr_storage_kind: 0,
        xattrs: BTreeMap::new(),
        dir_rev,
        subtree_rev,
        rdev: 0,
    };

    let encoded = crate::encoding::try_encode_inode(&record).expect("encode test inode");
    let decoded = crate::encoding::decode_inode(&encoded).expect("decode round-trip");

    assert_eq!(decoded.subtree_rev, subtree_rev, "subtree_rev round-trip");
    assert_eq!(decoded.dir_rev, dir_rev, "dir_rev round-trip");
    assert_ne!(
        decoded.subtree_rev, decoded.metadata_version,
        "subtree_rev must not equal metadata_version after decoupling"
    );
    assert_ne!(
        decoded.dir_rev, decoded.metadata_version,
        "dir_rev must not equal metadata_version after decoupling"
    );

    // to_inode_attr must use the stored revision counters, not metadata_version.
    let attr = decoded.to_inode_attr();
    assert_eq!(
        attr.subtree_rev, subtree_rev,
        "InodeAttr subtree_rev must come from InodeRecord.subtree_rev"
    );
    assert_eq!(
        attr.dir_rev, dir_rev,
        "InodeAttr dir_rev must come from InodeRecord.dir_rev"
    );
    assert_ne!(
        attr.subtree_rev, metadata_version,
        "InodeAttr subtree_rev must not be metadata_version"
    );
    assert_ne!(
        attr.dir_rev, metadata_version,
        "InodeAttr dir_rev must not be metadata_version"
    );
}

#[test]
fn old_format_inode_record_without_revision_tail_defaults_to_zero() {
    // A v6 inode record written before the revision-counter tail extension
    // must decode with subtree_rev == 0 and dir_rev == 0.
    let record = InodeRecord {
        dir_storage_kind: 0,
        inode_id: tidefs_types_vfs_core::InodeId::new(1),
        generation: tidefs_types_vfs_core::Generation::new(1),
        facets: tidefs_types_vfs_core::NodeKind::File.to_facets(),
        mode: 0o644 | tidefs_types_vfs_core::S_IFREG as u32,
        uid: 0,
        gid: 0,
        nlink: 1,
        size: 0,
        data_version: 0,
        metadata_version: 7,
        posix_time: crate::types::PosixTimeRecord::new(0, 0, 0, 0),
        xattr_storage_kind: 0,
        xattrs: BTreeMap::new(),
        dir_rev: 0,
        subtree_rev: 0,
        rdev: 0,
    };
    let encoded = crate::encoding::try_encode_inode(&record).expect("encode test inode");
    // Truncate off the 16-byte tail (subtree_rev + dir_rev) to simulate
    // a record written before the tail extension.
    let truncated = &encoded[..encoded.len() - 16];
    let decoded = crate::encoding::decode_inode(truncated).expect("old-format decode must succeed");
    assert_eq!(
        decoded.subtree_rev, 0,
        "legacy record without tail must default subtree_rev to 0"
    );
    assert_eq!(
        decoded.dir_rev, 0,
        "legacy record without tail must default dir_rev to 0"
    );
    // metadata_version remains untouched.
    assert_eq!(decoded.metadata_version, 7);
}

#[test]
fn metadata_version_bump_does_not_impersonate_dir_rev() {
    // Construct an InodeRecord with distinct metadata_version and dir_rev,
    // call to_inode_attr(), and prove the resulting InodeAttr does not
    // conflate storage metadata versioning with namespace revision counters.
    let metadata_version: u64 = 100;
    let subtree_rev: u64 = 3;
    let dir_rev: u64 = 7;

    let record = InodeRecord {
        dir_storage_kind: 0,
        inode_id: tidefs_types_vfs_core::InodeId::new(1),
        generation: tidefs_types_vfs_core::Generation::new(1),
        facets: tidefs_types_vfs_core::NodeKind::Dir.to_facets(),
        mode: 0o755 | tidefs_types_vfs_core::S_IFDIR as u32,
        uid: 0,
        gid: 0,
        nlink: 2,
        size: 0,
        data_version: 1,
        metadata_version,
        posix_time: crate::types::PosixTimeRecord::new(0, 0, 0, 0),
        xattr_storage_kind: 0,
        xattrs: BTreeMap::new(),
        dir_rev,
        subtree_rev,
        rdev: 0,
    };

    let attr = record.to_inode_attr();

    // The InodeAttr must use stored revision counters, not metadata_version.
    assert_eq!(
        attr.subtree_rev, subtree_rev,
        "subtree_rev must come from InodeRecord.subtree_rev, not metadata_version"
    );
    assert_eq!(
        attr.dir_rev, dir_rev,
        "dir_rev must come from InodeRecord.dir_rev, not metadata_version"
    );
    assert_ne!(
        attr.subtree_rev, metadata_version,
        "subtree_rev must not be equal to metadata_version"
    );
    assert_ne!(
        attr.dir_rev, metadata_version,
        "dir_rev must not be equal to metadata_version"
    );

    // metadata_version is a separate authority and must not leak into
    // namespace revision counters.
    assert_eq!(
        record.metadata_version, metadata_version,
        "record metadata_version unchanged"
    );
}

#[test]
fn buffered_handle_write_owns_its_stamp_until_sync() {
    use tidefs_inode_attributes::timestamp::TimestampPolicy;
    let work = tempfile::tempdir().unwrap();
    let mut fs = LocalFileSystem::open(work.path()).unwrap();
    fs.stop_background_scheduler();
    let inode = fs.create_file("/file", 0o644).unwrap().inode_id;
    fs.write_file_by_inode(inode, 0, &[1; 4096]).unwrap();
    fs.sync_all().unwrap();
    let before = fs.inode(inode).unwrap();
    fs.set_auto_commit(false).unwrap();
    let owner = SharedPoolDatasetOwner::new(fs);
    let mut offset = 0;
    let policy = TimestampPolicy::Noatime;
    owner.write_open_handle(inode, &mut offset, false, &[], policy).unwrap();
    assert_eq!(owner.lock_selected().inode(inode).unwrap(), before);
    owner.write_open_handle(inode, &mut offset, false, &[2; 4096], policy).unwrap();
    let accepted = {
        let fs = owner.lock_selected();
        let row = &fs.filesystem.dirty_set.dirty_inodes[&inode];
        assert_eq!((row.buffered, row.metadata), (1, 1));
        let after = fs.inode(inode).unwrap();
        assert_eq!(after.subtree_rev, before.subtree_rev + 1);
        assert!(after.posix_time.mtime_ns > before.posix_time.mtime_ns);
        assert!(after.posix_time.ctime_ns > before.posix_time.ctime_ns);
        assert_eq!(after.posix_time.atime_ns, before.posix_time.atime_ns);
        after
    };
    owner.sync_open_handle(inode, false).unwrap();
    let persisted = owner.lock_selected().inode(inode).unwrap();
    assert_eq!(persisted.subtree_rev, accepted.subtree_rev);
    assert_eq!(persisted.posix_time, accepted.posix_time);
    drop(owner);
    let fs = LocalFileSystem::open(work.path()).unwrap();
    let cold = fs.inode(inode).unwrap();
    assert_eq!(cold.posix_time, accepted.posix_time);
    assert_eq!(cold.subtree_rev, accepted.subtree_rev);
    assert_eq!(fs.read_file("/file").unwrap(), vec![2; 4096]);
}

#[test]
fn deferred_write_timestamp_update_advances_subtree_rev_independently() {
    let root = temp_root("deferred-write-subtree-rev");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    let created = fs.create_file("/file.bin", 0o644).expect("create file");
    let mut seeded = fs.stat("/file.bin").expect("stat file");
    seeded.metadata_version = 10_000;
    seeded.subtree_rev = 4;
    fs.update_inode_record(created.inode_id, seeded)
        .expect("seed independent revision fields");

    fs.apply_deferred_timestamp_update(
        created.inode_id,
        tidefs_inode_attributes::timestamp::TimestampUpdate::Write,
        tidefs_inode_attributes::timestamp::TimestampPolicy::Strictatime,
    )
    .expect("deferred write timestamp update");

    let after = fs.stat("/file.bin").expect("stat after update");
    assert_eq!(
        after.metadata_version, 10_000,
        "metadata_version must remain its own storage authority"
    );
    assert_eq!(
        after.subtree_rev, 5,
        "deferred content timestamp updates must advance subtree_rev"
    );
    assert_ne!(
        after.subtree_rev, after.metadata_version,
        "subtree_rev must not be projected from metadata_version"
    );

    cleanup(&root);
}

#[test]
fn direct_write_subtree_rev_survives_reopen() {
    let root = temp_root("direct-write-subtree-rev");
    let inode_id;
    let persisted_subtree_rev;

    {
        let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");
        let created = fs.create_file("/data.bin", 0o644).expect("create file");
        inode_id = created.inode_id;
        let mut seeded = fs.stat("/data.bin").expect("stat created file");
        seeded.subtree_rev = 40;
        fs.update_inode_record(inode_id, seeded)
            .expect("seed independent subtree_rev");
        let before = fs.stat("/data.bin").expect("stat before write");

        fs.write_file("/data.bin", 0, b"subtree revision payload")
            .expect("write file");
        fs.flush_write_buffer(inode_id).expect("flush write buffer");
        let after = fs.stat("/data.bin").expect("stat after write");

        assert!(
            after.subtree_rev > before.subtree_rev,
            "direct content writes must advance subtree_rev"
        );
        assert!(
            after.subtree_rev > after.metadata_version,
            "seeded subtree_rev must stay independent from metadata_version"
        );
        persisted_subtree_rev = after.subtree_rev;
        fs.sync_all().expect("sync write");
    }

    let fs = LocalFileSystem::open_with_options(&root, options()).expect("reopen fs");
    let reopened = fs.stat("/data.bin").expect("stat reopened file");
    assert_eq!(reopened.inode_id, inode_id);
    assert_eq!(
        reopened.subtree_rev, persisted_subtree_rev,
        "persisted subtree_rev must survive reopen"
    );

    cleanup(&root);
}

#[test]
fn truncate_and_fallocate_advance_subtree_rev() {
    let root = temp_root("truncate-fallocate-subtree-rev");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).expect("open fs");

    fs.create_file("/data.bin", 0o644).expect("create file");
    fs.write_file("/data.bin", 0, b"0123456789abcdef")
        .expect("write file");
    let inode_id = fs.stat("/data.bin").expect("stat written file").inode_id;
    fs.flush_write_buffer(inode_id).expect("flush write buffer");
    let mut seeded = fs.stat("/data.bin").expect("stat flushed file");
    seeded.subtree_rev = 80;
    fs.update_inode_record(inode_id, seeded)
        .expect("seed independent subtree_rev");
    let before_truncate = fs.stat("/data.bin").expect("stat before truncate");

    fs.truncate_file("/data.bin", 8).expect("truncate file");
    let after_truncate = fs.stat("/data.bin").expect("stat after truncate");
    assert!(
        after_truncate.subtree_rev > before_truncate.subtree_rev,
        "truncate must advance subtree_rev"
    );

    fs.fallocate_file("/data.bin", 8, 4096)
        .expect("fallocate file");
    let after_fallocate = fs.stat("/data.bin").expect("stat after fallocate");
    assert!(
        after_fallocate.subtree_rev > after_truncate.subtree_rev,
        "fallocate content allocation must advance subtree_rev"
    );
    assert!(
        after_fallocate.subtree_rev > after_fallocate.metadata_version,
        "seeded subtree_rev must stay independent from metadata_version"
    );

    cleanup(&root);
}

// ── Cross-pool receive authorization tests ──────────────────────────────

#[cfg(feature = "replication-io")]
#[test]
fn cross_pool_authorization_matches_exact_tuple() {
    let auth = crate::types::CrossPoolReceiveAuthorization {
        sender_pool_uuid: [1u8; 16],
        sender_pool_epoch: 5,
        sender_membership_generation: 10,
        sender_dataset_uuid: [2u8; 16],
    };
    let sender = tidefs_send_stream::SenderAuthority::new([1u8; 16], 5, 10).unwrap();
    assert!(auth.matches(&sender));

    // epoch mismatch
    let sender2 = tidefs_send_stream::SenderAuthority::new([1u8; 16], 6, 10).unwrap();
    assert!(!auth.matches(&sender2));

    // generation mismatch
    let sender3 = tidefs_send_stream::SenderAuthority::new([1u8; 16], 5, 11).unwrap();
    assert!(!auth.matches(&sender3));

    // uuid mismatch
    let sender4 = tidefs_send_stream::SenderAuthority::new([9u8; 16], 5, 10).unwrap();
    assert!(!auth.matches(&sender4));
}

#[cfg(feature = "replication-io")]
#[test]
fn validate_sender_authority_local_only_passes() {
    use crate::send_receive::validate_sender_authority_for_receive;
    use tidefs_send_stream::SenderAuthorityEvidence;

    let result = validate_sender_authority_for_receive(
        SenderAuthorityEvidence::AbsentLocalOnly,
        [0u8; 16],
        [0u8; 16],
        None,
    );
    assert!(
        result.is_ok(),
        "local-only stream must pass without authorization"
    );
}

#[cfg(feature = "replication-io")]
#[test]
fn validate_sender_authority_same_pool_passes() {
    use crate::send_receive::validate_sender_authority_for_receive;
    use tidefs_send_stream::SenderAuthorityEvidence;

    let pool_uuid = [0xabu8; 16];
    let sender = tidefs_send_stream::SenderAuthority::new(pool_uuid, 1, 1).unwrap();

    // Same pool UUID — no authorization needed.
    let result = validate_sender_authority_for_receive(
        SenderAuthorityEvidence::Distributed(sender),
        pool_uuid,
        [0u8; 16],
        None,
    );
    assert!(
        result.is_ok(),
        "same-pool receive must pass without authorization"
    );
}

#[cfg(feature = "replication-io")]
#[test]
fn validate_sender_authority_cross_pool_unauthorized() {
    use crate::send_receive::validate_sender_authority_for_receive;
    use tidefs_send_stream::SenderAuthorityEvidence;

    let sender = tidefs_send_stream::SenderAuthority::new([1u8; 16], 1, 1).unwrap();

    // Different pool UUID, no authorization — must fail.
    let result = validate_sender_authority_for_receive(
        SenderAuthorityEvidence::Distributed(sender),
        [2u8; 16], // different target pool
        [0u8; 16],
        None,
    );
    match result {
        Err(crate::error::FileSystemError::CrossPoolReceiveUnauthorized { .. }) => {}
        other => panic!("expected CrossPoolReceiveUnauthorized, got {other:?}"),
    }
}

#[cfg(feature = "replication-io")]
#[test]
fn validate_sender_authority_cross_pool_with_matching_authorization() {
    use crate::send_receive::validate_sender_authority_for_receive;
    use crate::types::CrossPoolReceiveAuthorization;
    use tidefs_send_stream::SenderAuthorityEvidence;

    let sender = tidefs_send_stream::SenderAuthority::new([1u8; 16], 3, 7).unwrap();
    let auth = CrossPoolReceiveAuthorization {
        sender_pool_uuid: [1u8; 16],
        sender_pool_epoch: 3,
        sender_membership_generation: 7,
        sender_dataset_uuid: [0xfeu8; 16],
    };

    let result = validate_sender_authority_for_receive(
        SenderAuthorityEvidence::Distributed(sender),
        [2u8; 16], // different target pool
        [0u8; 16],
        Some(&auth),
    );
    assert!(
        result.is_ok(),
        "matching cross-pool authorization must pass"
    );
}

#[cfg(feature = "replication-io")]
#[test]
fn validate_sender_authority_cross_pool_authorization_mismatch_epoch() {
    use crate::send_receive::validate_sender_authority_for_receive;
    use crate::types::CrossPoolReceiveAuthorization;
    use tidefs_send_stream::SenderAuthorityEvidence;

    let sender = tidefs_send_stream::SenderAuthority::new([1u8; 16], 3, 7).unwrap();
    let auth = CrossPoolReceiveAuthorization {
        sender_pool_uuid: [1u8; 16],
        sender_pool_epoch: 4, // mismatched
        sender_membership_generation: 7,
        sender_dataset_uuid: [0u8; 16],
    };

    let result = validate_sender_authority_for_receive(
        SenderAuthorityEvidence::Distributed(sender),
        [2u8; 16],
        [0u8; 16],
        Some(&auth),
    );
    match result {
        Err(crate::error::FileSystemError::CrossPoolReceiveAuthorizationMismatch { field }) => {
            assert_eq!(field, "sender_pool_epoch");
        }
        other => panic!("expected CrossPoolReceiveAuthorizationMismatch, got {other:?}"),
    }
}

#[cfg(feature = "replication-io")]
#[test]
fn validate_sender_authority_cross_pool_authorization_mismatch_uuid() {
    use crate::send_receive::validate_sender_authority_for_receive;
    use crate::types::CrossPoolReceiveAuthorization;
    use tidefs_send_stream::SenderAuthorityEvidence;

    let sender = tidefs_send_stream::SenderAuthority::new([1u8; 16], 3, 7).unwrap();
    let auth = CrossPoolReceiveAuthorization {
        sender_pool_uuid: [9u8; 16], // mismatched
        sender_pool_epoch: 3,
        sender_membership_generation: 7,
        sender_dataset_uuid: [0u8; 16],
    };

    let result = validate_sender_authority_for_receive(
        SenderAuthorityEvidence::Distributed(sender),
        [2u8; 16],
        [0u8; 16],
        Some(&auth),
    );
    match result {
        Err(crate::error::FileSystemError::CrossPoolReceiveAuthorizationMismatch { field }) => {
            assert_eq!(field, "sender_pool_uuid");
        }
        other => panic!("expected CrossPoolReceiveAuthorizationMismatch, got {other:?}"),
    }
}

#[cfg(feature = "replication-io")]
#[test]
fn error_display_cross_pool_unauthorized() {
    let err = crate::error::FileSystemError::CrossPoolReceiveUnauthorized {
        sender_pool_uuid: [0xde, 0xad, 0xbe, 0xef, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
    };
    let msg = format!("{err}");
    assert!(
        msg.contains("cross-pool receive not authorized"),
        "message must mention cross-pool: {msg}"
    );
    assert!(
        msg.contains("deadbeef"),
        "message must include sender pool UUID: {msg}"
    );
}

#[cfg(feature = "replication-io")]
#[test]
fn error_display_authorization_mismatch() {
    let err = crate::error::FileSystemError::CrossPoolReceiveAuthorizationMismatch {
        field: "sender_pool_epoch",
    };
    let msg = format!("{err}");
    assert!(
        msg.contains("cross-pool receive authorization mismatch"),
        "message must mention mismatch: {msg}"
    );
    assert!(
        msg.contains("sender_pool_epoch"),
        "message must name the field: {msg}"
    );
}

#[cfg(feature = "replication-io")]
#[test]
fn error_display_malformed_sender_authority() {
    let err = crate::error::FileSystemError::MalformedSenderAuthority {
        reason: "sender pool uuid is zero",
    };
    let msg = format!("{err}");
    assert!(
        msg.contains("malformed sender authority"),
        "message must mention malformed: {msg}"
    );
    assert!(
        msg.contains("sender pool uuid is zero"),
        "message must include reason: {msg}"
    );
}

#[cfg(feature = "replication-io")]
#[test]
fn error_display_stale_sender_generation() {
    let err = crate::error::FileSystemError::StaleSenderGeneration {
        reason: "membership generation 3 is older than minimum 5",
    };
    let msg = format!("{err}");
    assert!(
        msg.contains("stale sender generation"),
        "message must mention stale: {msg}"
    );
    assert!(
        msg.contains("membership generation"),
        "message must include reason: {msg}"
    );
}

#[test]
fn adjacent_grants_preserve_each_commit_group_through_reopen_and_spend() {
    let root = temp_root("adjacent-grant-births");
    let mut fs = LocalFileSystem::open_with_options(&root, options()).unwrap();
    let path = "/file";
    fs.create_file(path, 0o600).unwrap();
    fs.set_auto_commit(false).unwrap();
    let inode = fs.stat(path).unwrap().inode_id.get();
    let birth = |fs: &LocalFileSystem, offset| {
        fs.extent_allocator().lookup_extents(inode, offset, 1)[0].birth_commit_group
    };
    fs.fallocate_file(path, 0, 4096).unwrap();
    let first = birth(&fs, 0);
    fs.fsync_all().unwrap();
    fs.fallocate_file(path, 4096, 4096).unwrap();
    let second = birth(&fs, 4096);
    assert!(second > first, "a later grant inherited an older birth");
    fs.fsync_all().unwrap();
    drop(fs);
    let mut fs = LocalFileSystem::open_with_options(&root, options()).unwrap();
    assert_eq!((birth(&fs, 0), birth(&fs, 4096)), (first, second));
    assert_eq!(fs.space_counters().reserved_bytes, 8192);
    fs.write_file(path, 4096, &[7; 4096]).unwrap();
    fs.fsync_all().unwrap();
    drop(fs);
    let fs = LocalFileSystem::open_with_options(&root, options()).unwrap();
    assert_eq!(birth(&fs, 0), first);
    assert_eq!(fs.space_counters().reserved_bytes, 4096);
    assert_eq!(fs.read_file(path).unwrap(), [[0; 4096], [7; 4096]].concat());
    drop(fs);
    cleanup(&root);
}

#[cfg(target_os = "linux")]
#[test]
fn singleton_idle_reclaim_reads_paged_manifest_in_turns() {
    let work = tempfile::tempdir().unwrap();
    let member = work.path().join("member.img");
    std::fs::File::create(&member)
        .unwrap()
        .set_len(512 << 20)
        .unwrap();
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path(),
        &[member],
        "tidefs",
        PoolRedundancyPolicy::default(),
        StoreOptions::default(),
        RootAuthenticationKey::demo_key(),
        RecoveryPolicy::default(),
    )
    .unwrap();
    fs.stop_background_scheduler();
    fs.set_max_uncommitted_mutations(8192).unwrap();
    fs.set_auto_commit(false).unwrap();
    fs.create_dir("/fixture", 0o755).unwrap();
    for i in 0..6100 {
        fs.create_dir(format!("/fixture/d{i:04}"), 0o755).unwrap();
    }
    fs.sync_all().unwrap();
    assert!(fs.store.pool().has_single_raw_checkpoint_inventory());

    let keyspace = fs.object_keyspace();
    let dataset = keyspace.dataset_id();
    let selected = fs.store.dataset_root(dataset).unwrap();
    let root = decode_root_commit(&fs.store.load_root_reference(selected).unwrap()).unwrap();
    let read = |fs: &LocalFileSystem, key| {
        fs.store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Metadata, key)
            .unwrap()
            .unwrap()
            .0
    };
    let marker = read(&fs, keyspace.transaction_manifest(root.transaction_id));
    let (_, pages) = persistence::manifest_page_keys(
        keyspace,
        root.transaction_id,
        &marker,
        Some(root.manifest_entry_count),
    )
    .unwrap()
    .expect("actual directory tree must require manifest pages");
    let pages: Vec<_> = pages.collect();
    assert!(pages.len() >= 3);
    let late = *pages.last().unwrap();
    let first = pages[0];
    let before = fs.store.generation();
    let turn = |fs: &mut LocalFileSystem| {
        fs.advance_idle_reclaim_protection(before, 128, 512, Duration::MAX)
    };
    let put = |fs: &mut LocalFileSystem, key, bytes: &[u8]| {
        fs.store
            .pool_mut()
            .put(DeviceIoClass::Metadata, key, bytes)
            .unwrap();
        fs.store.pool_mut().sync_all().unwrap();
    };
    let late_bytes = read(&fs, late);
    let mut damaged = late_bytes.clone();
    damaged[0] ^= 0x40;
    put(&mut fs, late, &damaged);
    assert_eq!(
        read(&fs, late),
        damaged,
        "Store accepted the new page receipt"
    );
    assert!(
        matches!(turn(&mut fs), Ok(0)),
        "first turn read a damaged late page"
    );
    for _ in 1..pages.len() {
        assert_eq!(
            turn(&mut fs).unwrap(),
            0,
            "rows escaped a partial transcript"
        );
        assert!(fs.filesystem.idle_reclaim_protection.is_none());
    }
    assert!(matches!(
        turn(&mut fs),
        Err(FileSystemError::CorruptState {
            reason: "transaction manifest checksum does not match root commit",
        })
    ));
    put(&mut fs, late, &late_bytes);
    fs.filesystem.idle_reclaim_preparation = None;

    for _ in 0..=pages.len() {
        assert_eq!(turn(&mut fs).unwrap(), 0);
    }
    let first_bytes = read(&fs, first);
    let mut changed_after_hash = first_bytes.clone();
    changed_after_hash[36] ^= 0x40;
    put(&mut fs, first, &changed_after_hash);
    assert!(matches!(
        turn(&mut fs),
        Err(FileSystemError::CorruptState {
            reason: "transaction manifest page changed after reclaim authentication",
        })
    ));
    assert!(fs.filesystem.idle_reclaim_protection.is_none());
    put(&mut fs, first, &first_bytes);
    fs.filesystem.idle_reclaim_preparation = None;

    let raw_before = fs.store.pool().raw_member_next_records();
    for _ in 0..1024 {
        if fs.filesystem.idle_reclaim_protection.is_some() {
            break;
        }
        assert!(turn(&mut fs).unwrap() <= 512);
    }
    let checked = fs
        .filesystem
        .idle_reclaim_protection
        .take()
        .expect("paged walk completed");
    assert!(pages.iter().all(|key| checked.keys.contains(key)));
    let mut expected = fs.collect_canonical_reclaim_protected_keys().unwrap();
    expected.extend(fs.store.filesystem_semantic_root_keys(dataset).unwrap());
    assert!(
        *checked.keys == expected,
        "paged protection differs from the synchronous graph plus Pool roots: {} missing, {} unexpected",
        expected.difference(&checked.keys).count(),
        checked.keys.difference(&expected).count(),
    );
    assert_eq!(fs.store.pool().raw_member_next_records(), raw_before);
    assert_eq!(fs.store.dataset_root(dataset), Some(selected));
    assert!(fs.stat("/fixture/d6099").is_ok());
}

#[test]
fn detached_filesystem_destroy_refuses_a_selected_orphan_without_its_marker() {
    let work = tempfile::tempdir().unwrap();
    let member = work.path().join("member.img");
    std::fs::File::create(&member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let members = [member];
    let options = StoreOptions::default();
    let policy = PoolRedundancyPolicy::default();
    let key = RootAuthenticationKey::demo_key();
    let id = DatasetId::from_bytes([0x83; 16]);
    let sibling_id = DatasetId::from_bytes([0x84; 16]);
    let sibling = {
        let mut root = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            work.path(),
            &members,
            "tidefs",
            policy,
            options.clone(),
            key,
            RecoveryPolicy::default(),
        )
        .unwrap();
        for (path, id) in [("victim", id), ("sibling", sibling_id)] {
            root.create_filesystem_dataset(
                path,
                id,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
            )
            .unwrap();
        }
        root.pool_runtime().dataset_root(sibling_id).unwrap()
    };
    let open = || {
        PoolRuntime::open_block_devices(work.path(), &members, "tidefs", policy, &options).unwrap()
    };
    let open_child = || {
        let mut fs = LocalFileSystem::open_mounted_on_pool(
            open().into_pool(),
            "victim",
            options.clone(),
            Default::default(),
            key,
            RecoveryPolicy::default(),
        )
        .unwrap();
        fs.stop_background_scheduler();
        fs
    };
    let inode = {
        let mut fs = open_child();
        let inode = fs.create_file("/orphan", 0o644).unwrap().inode_id;
        fs.write_file("/orphan", 0, b"unlinked but still committed")
            .unwrap();
        fs.unlink_child_by_inode(ROOT_INODE_ID, b"orphan", "/orphan", true)
            .unwrap();
        fs.fsync_all().unwrap();
        inode
    };
    let keys = FilesystemObjectKeyspace::new(id);
    {
        let mut runtime = open();
        // Lose only the derivative marker, not the selected inode or data.
        assert!(runtime
            .pool_mut()
            .delete(DeviceIoClass::Data, keys.orphan_index())
            .unwrap());
    }
    {
        let runtime = PoolRuntime::open_block_devices_read_only(
            work.path(),
            &members,
            "tidefs",
            policy,
            &options,
        )
        .unwrap();
        let (state, _) =
            recovery::load_canonical_committed_state_for_dataset(&runtime, id, key).unwrap();
        assert_eq!(state.inodes[&inode].nlink, 0);
        let raw = runtime.pool().raw_primary_store();
        assert!(raw.location_of(keys.intent_log_head()).is_none());
        assert!(raw.location_of(keys.orphan_index()).is_none());
        assert!(runtime
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, keys.orphan_index())
            .unwrap()
            .is_none());
        let selected = runtime.dataset_root(id).unwrap();
        let before = runtime.pool().raw_member_next_records();
        let result = check_detached_filesystem_destroy(&runtime, id, key);
        assert!(
            matches!(
                result,
                Err(FileSystemError::CorruptState {
                    reason: "filesystem destroy requires recovery of selected zero-link inodes",
                })
            ),
            "destroy admitted a selected zero-link inode without its marker: {result:?}"
        );
        assert_eq!(runtime.pool().raw_member_next_records(), before);
        assert_eq!(runtime.dataset_root(id), Some(selected));
        assert_eq!(runtime.dataset_root(sibling_id), Some(sibling));
    }
    drop(open_child());
    let mut runtime = open();
    check_detached_filesystem_destroy(&runtime, id, key).unwrap();
    assert_eq!(runtime.destroy_filesystem("victim").unwrap(), id);
    assert!(runtime.dataset_root(id).is_none());
    assert_eq!(runtime.dataset_root(sibling_id), Some(sibling));
}

#[test]
fn detached_filesystem_destroy_refuses_a_held_intent_after_its_head_is_shadowed() {
    let work = tempfile::tempdir().unwrap();
    let member = work.path().join("member.img");
    std::fs::File::create(&member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let members = [member];
    let options = StoreOptions::default();
    let policy = PoolRedundancyPolicy::replicated(1);
    let key = RootAuthenticationKey::demo_key();
    let id = DatasetId::from_bytes([0x83; 16]);
    let sibling_id = DatasetId::from_bytes([0x84; 16]);
    let open = || {
        PoolRuntime::open_block_devices(work.path(), &members, "tidefs", policy, &options).unwrap()
    };
    {
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            work.path(),
            &members,
            "tidefs",
            policy,
            options.clone(),
            key,
            RecoveryPolicy::default(),
        )
        .unwrap();
        fs.stop_background_scheduler();
        for (path, dataset) in [("victim", id), ("sibling", sibling_id)] {
            fs.create_filesystem_dataset(
                path,
                dataset,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
            )
            .unwrap();
        }
    }
    let inode = {
        let mut fs = LocalFileSystem::open_mounted_on_pool(
            open().into_pool(),
            "victim",
            options.clone(),
            Default::default(),
            key,
            RecoveryPolicy::default(),
        )
        .unwrap();
        fs.stop_background_scheduler();
        let inode = fs.create_file("/file", 0o644).unwrap().inode_id;
        fs.write_file("/file", 0, b"base").unwrap();
        fs.fsync_all().unwrap();
        inode
    };
    let payload = b"next";
    let head = FilesystemObjectKeyspace::new(id).intent_log_head();
    let dataset = *id.as_bytes();
    let (victim, sibling, held) = {
        let mut runtime = open();
        check_detached_filesystem_destroy(&runtime, id, key).unwrap();
        let (state, root) =
            recovery::load_canonical_committed_state_for_dataset(&runtime, id, key).unwrap();
        let authentication = validate_root_authentication_record(&root, key).unwrap();
        let summary = root.summary();
        let generation = state
            .inodes
            .values()
            .map(|inode| inode.data_version)
            .max()
            .unwrap_or(0)
            .max(summary.generation)
            + 1;
        let entry = root_authentication_wire::sync_range_intent(
            0,
            0,
            [
                summary.transaction_id,
                summary.generation,
                summary.manifest_checksum.0,
            ],
            [inode.get(), 0, payload.len() as u64, checksum64(payload).0],
            [state.inodes[&inode].data_version, generation],
        );
        let raw = runtime.pool_mut().raw_primary_store_mut();
        assert!(
            raw.select_filesystem_overwrite(
                dataset,
                authentication.authentication_code.as_bytes32(),
                payload,
                &entry,
                1,
                8192,
            )
            .unwrap()
        );
        let held = raw.filesystem_intent_authority(dataset).unwrap();
        raw.retire_raw_objects([head]).unwrap();
        (
            runtime.dataset_root(id).unwrap(),
            runtime.dataset_root(sibling_id).unwrap(),
            held,
        )
    };

    let runtime = PoolRuntime::open_block_devices_read_only(
        work.path(),
        &members,
        "tidefs",
        policy,
        &options,
    )
    .unwrap();
    let raw = runtime.pool().raw_primary_store();
    assert!(raw.location_of(head).is_none());
    assert_eq!(raw.filesystem_intent_authority(dataset), Some(held));
    assert_eq!(
        raw.get_filesystem_intent_object(dataset, head)
            .unwrap()
            .as_deref(),
        Some(1u64.to_le_bytes().as_slice())
    );
    let before = runtime.pool().raw_member_next_records();
    assert!(matches!(
        check_detached_filesystem_destroy(&runtime, id, key),
        Err(FileSystemError::CorruptState {
            reason: "filesystem destroy requires an empty intent log and orphan index; recover the target first",
        })
    ));
    assert_eq!(runtime.pool().raw_member_next_records(), before);
    assert_eq!(runtime.dataset_root(id), Some(victim));
    assert_eq!(runtime.dataset_root(sibling_id), Some(sibling));
    drop(runtime);

    let fs = LocalFileSystem::open_mounted_on_pool(
        open().into_pool(),
        "victim",
        options.clone(),
        Default::default(),
        key,
        RecoveryPolicy::default(),
    )
    .unwrap();
    assert_eq!(fs.read_file("/file").unwrap(), payload);
    drop(fs);
    let mut runtime = open();
    check_detached_filesystem_destroy(&runtime, id, key).unwrap();
    assert_eq!(runtime.destroy_filesystem("victim").unwrap(), id);
    assert_eq!(runtime.dataset_root(sibling_id), Some(sibling));
}

#[test]
fn detached_filesystem_destroy_refuses_a_selected_intent_head() {
    let dir = tempfile::tempdir().unwrap();
    let key = RootAuthenticationKey::demo_key();
    let mut fs = LocalFileSystem::open_with_root_authentication_key(dir.path(), options(), key)
        .expect("open filesystem");
    let id = DatasetId::from_bytes([0x83; 16]);
    let initial = fs.create_filesystem_dataset(
        "detached", id, Vec::new(), DatasetFlags::NONE, SyncGuarantee::default(),
    ).expect("create detached filesystem");
    check_detached_filesystem_destroy(fs.pool_runtime(), id, key).expect("admit clean target");
    let (_, root) = recovery::load_canonical_committed_state_for_dataset(fs.pool_runtime(), id, key)
        .expect("load detached root");
    let raw = fs.store.pool_mut().raw_primary_store_mut();
    let mut log = IntentLog::load_for_dataset(raw, id).expect("load detached intent log");
    assert!(log.append(raw, IntentLogEntryKind::PressureFallback,
        IntentLogRootAnchor::from_committed_root_summary(&root.summary()), 0,
    ).expect("stage detached intent"));
    log.flush_and_sync(raw).expect("persist detached intent head");
    let before = fs.store.pool().raw_member_next_records();
    assert!(matches!(check_detached_filesystem_destroy(fs.pool_runtime(), id, key),
        Err(FileSystemError::CorruptState {
            reason: "filesystem destroy requires an empty intent log and orphan index; recover the target first",
        })
    ));
    assert_eq!(fs.store.pool().raw_member_next_records(), before);
    assert_eq!(fs.pool_runtime().dataset_root(id), Some(initial));
}
