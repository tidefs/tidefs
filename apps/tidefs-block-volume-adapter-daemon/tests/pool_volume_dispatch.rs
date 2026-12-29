// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

use std::fs::OpenOptions;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tidefs_block_volume_adapter_daemon::storage_backend::{
    BackendError, BlockVolumeStorageBackend, PoolVolumeBackend, StandalonePoolRuntime,
};
use tidefs_block_volume_adapter_daemon::DataQueueWorker;
use tidefs_cluster::{ClusterLeaseGrant, ClusterLeaseSession, EpochId, PoolLeaseToken, WriteFence};
use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
use tidefs_local_filesystem::{PoolDatasetOwner, RootAuthenticationKey, SharedPoolDatasetOwner};
use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
use tidefs_pool_runtime::PoolRuntime;
use tidefs_ublk_abi::{UblkSrvIoDesc, UBLK_IO_OP_FLUSH, UBLK_IO_OP_READ, UBLK_IO_OP_WRITE};

fn runtime(dir: &tempfile::TempDir) -> (PoolRuntime, std::path::PathBuf) {
    let device = dir.path().join("device.img");
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&device)
        .expect("create device")
        .set_len(64 * 1024 * 1024)
        .expect("size device");
    let runtime = PoolRuntime::open_block_devices(
        dir.path(),
        std::slice::from_ref(&device),
        "tank",
        PoolRedundancyPolicy::default(),
        &StoreOptions::default(),
    )
    .expect("open Pool runtime");
    (runtime, device)
}

fn create_volume(runtime: &mut PoolRuntime, name: &str, identity_byte: u8) {
    runtime
        .create_volume(
            name,
            DatasetId::from_bytes([identity_byte; 16]),
            4 * 1024 * 1024,
            Vec::new(),
            DatasetFlags::NONE,
            SyncGuarantee::Local,
        )
        .expect("create Pool volume");
}

fn clustered_lease(runtime: &PoolRuntime, pool_guid: [u8; 16]) -> PoolLeaseToken {
    assert_eq!(runtime.pool().pool_guid(), pool_guid);
    PoolLeaseToken::new(
        7,
        pool_guid,
        EpochId(3),
        11,
        0,
        WriteFence::new(EpochId(3), 5),
        60_000,
    )
}

#[derive(Debug)]
struct MockLeaseSession {
    events: Arc<Mutex<Vec<&'static str>>>,
    fail_renewal: bool,
}

impl ClusterLeaseSession for MockLeaseSession {
    fn renew(&mut self, token: &PoolLeaseToken) -> Result<ClusterLeaseGrant, String> {
        self.events.lock().unwrap().push("renew");
        if self.fail_renewal {
            return Err("injected authority loss".to_string());
        }
        let mut renewed = token.clone();
        renewed.expiration_deadline_ms += 60_000;
        Ok(grant_for(renewed, Duration::from_secs(60)))
    }

    fn release(&mut self, _token: &PoolLeaseToken) -> Result<(), String> {
        self.events.lock().unwrap().push("release");
        Ok(())
    }
}

fn grant_for(token: PoolLeaseToken, lifetime: Duration) -> ClusterLeaseGrant {
    ClusterLeaseGrant {
        token,
        valid_until: Instant::now() + lifetime,
    }
}

fn descriptor(op: u8, start_sector: u64, sector_count: u32, address: u64) -> UblkSrvIoDesc {
    UblkSrvIoDesc {
        op_flags: u32::from(op),
        count_or_zones: sector_count,
        start_sector,
        addr: address,
    }
}

#[test]
fn pool_volume_backend_flushes_and_reopens_committed_data() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut runtime, device) = runtime(&dir);
    create_volume(&mut runtime, "vol", 1);

    let mut backend = PoolVolumeBackend::open_standalone(runtime, "vol", false)
        .expect("open Pool volume backend");
    backend
        .write_blocks(2, &[0x5a; 4096], 4096)
        .expect("write volume block");
    assert_eq!(backend.flush().expect("flush volume"), None);
    drop(backend);

    let runtime = PoolRuntime::open_block_devices(
        dir.path(),
        &[device],
        "tank",
        PoolRedundancyPolicy::default(),
        &StoreOptions::default(),
    )
    .expect("reopen Pool runtime");
    let backend = PoolVolumeBackend::open_standalone(runtime, "vol", false)
        .expect("reopen Pool volume backend");
    let read = backend
        .read_blocks(2, 1, 4096)
        .expect("read reopened volume block");
    assert_eq!(read.payload.as_deref(), Some(&[0x5a; 4096][..]));
}

#[cfg(target_os = "linux")]
#[test]
fn lost_completion_refuses_sibling_io_without_claiming_provider_or_lease_loss() {
    let dir = tempfile::tempdir().unwrap();
    let (mut owner, _) = runtime(&dir);
    create_volume(&mut owner, "sibling", 35);
    let pending = owner.import_dependencies();
    let runtime = Arc::new(StandalonePoolRuntime::new(owner));
    let mut disk = PoolVolumeBackend::open_shared(Arc::clone(&runtime), "sibling", false).unwrap();
    disk.write_blocks(0, &[0x35; 4096], 4096).unwrap();
    disk.flush().unwrap();
    let current = runtime.lock().unwrap();
    let generation = current.generation();
    pending.fence();
    assert!(current.publication_requires_reopen());
    disk.maintain_writer_authority().unwrap();
    assert!(disk.read_blocks(0, 1, 4096).is_err());
    assert!(disk.write_blocks(0, &[0x45; 4096], 4096).is_err());
    assert!(disk.write_zeroes(0, 1, 4096).is_err());
    assert!(disk.flush().is_err());
    drop(current);
    assert!(matches!(runtime.try_service_idle(), Some(Err((
        tidefs_pool_runtime::PoolRuntimeError::PublicationRequiresReopen, false)))));
    assert!(!runtime.control_failed());
    assert_eq!(runtime.try_lock().unwrap().generation(), generation);
    assert!(runtime.retire_host_io().is_err());
}

#[test]
fn standalone_checkpoint_turn_parks_new_reads_without_owning_the_pool() {
    let dir = tempfile::tempdir().unwrap();
    let (mut owner, _) = runtime(&dir);
    create_volume(&mut owner, "reader", 35);
    create_volume(&mut owner, "flusher", 36);
    let runtime = Arc::new(StandalonePoolRuntime::new(owner));
    let mut reader = PoolVolumeBackend::open_shared(Arc::clone(&runtime), "reader", false).unwrap();
    reader.write_blocks(0, &[0x35; 4096], 4096).unwrap();
    reader.flush().unwrap();
    let mut flusher = PoolVolumeBackend::open_shared(Arc::clone(&runtime), "flusher", false).unwrap();
    flusher.write_blocks(0, &[0x36; 4096], 4096).unwrap();
    let owner = runtime.lock().unwrap();
    let admission = owner.standalone_checkpoint_admission();
    let turn = admission.reserve().unwrap();
    assert!(admission.reserve().is_none());
    drop(owner);

    std::thread::scope(|scope| {
        let (entered, issuing) = std::sync::mpsc::channel();
        let (done, reply) = std::sync::mpsc::channel();
        scope.spawn(move || {
            entered.send(()).unwrap();
            done.send(reader.read_blocks(0, 1, 4096)).unwrap();
        });
        issuing.recv_timeout(Duration::from_secs(2)).unwrap();
        let early = reply.recv_timeout(Duration::from_millis(50));
        let (flushed, flush_reply) = std::sync::mpsc::channel();
        scope.spawn(move || flushed.send(flusher.flush()).unwrap());
        let flush = flush_reply.recv_timeout(Duration::from_secs(2));
        // Release before assertions, even when wait or flush is broken.
        drop(turn);
        assert!(matches!(early, Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
        flush.unwrap().unwrap();
        assert_eq!(reply.recv_timeout(Duration::from_secs(2)).unwrap().unwrap().payload.as_deref(),
                   Some(&[0x35; 4096][..]));
    });
}

#[test]
fn volume_export_backend_is_exclusive_and_drop_releases_pin() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut runtime, _device) = runtime(&dir);
    create_volume(&mut runtime, "vol", 16);
    let volume_id = runtime
        .dataset_catalog()
        .lookup("vol")
        .expect("volume identity");
    let runtime = Arc::new(StandalonePoolRuntime::new(runtime));

    let backend = PoolVolumeBackend::open_shared(Arc::clone(&runtime), "vol", false)
        .expect("open first Pool volume export");
    assert!(matches!(
        PoolVolumeBackend::open_shared(Arc::clone(&runtime), "vol", false),
        Err(BackendError::AlreadyExported)
    ));
    {
        let mut owner = runtime.lock().expect("lock shared Pool runtime");
        let root_before = owner.dataset_root(volume_id).expect("volume root");
        assert!(matches!(
            owner.resize_volume("vol", 8 * 1024 * 1024),
            Err(tidefs_pool_runtime::PoolRuntimeError::VolumeExportActive {
                dataset_id,
                ..
            }) if dataset_id == volume_id
        ));
        assert_eq!(
            owner
                .dataset_root(volume_id)
                .expect("unchanged volume root"),
            root_before
        );
    }

    drop(backend);
    runtime
        .lock()
        .expect("lock released Pool runtime")
        .resize_volume("vol", 8 * 1024 * 1024)
        .expect("resize after export drop");
    let reopened = PoolVolumeBackend::open_shared(Arc::clone(&runtime), "vol", false)
        .expect("open export after drop");
    drop(reopened);
}

#[test]
fn volume_export_failed_clustered_open_preserves_live_owner() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut runtime, _device) = runtime(&dir);
    create_volume(&mut runtime, "vol", 18);
    let lease = clustered_lease(&runtime, runtime.pool().pool_guid());
    let runtime = Arc::new(StandalonePoolRuntime::new(runtime));

    let backend = PoolVolumeBackend::open_clustered_shared(
        Arc::clone(&runtime),
        "vol",
        false,
        lease.clone(),
        Instant::now() + Duration::from_secs(60),
    )
    .expect("open live clustered export");
    assert!(matches!(
        PoolVolumeBackend::open_clustered_shared(
            Arc::clone(&runtime),
            "vol",
            false,
            lease,
            Instant::now() + Duration::from_millis(5),
        ),
        Err(BackendError::AlreadyExported)
    ));
    std::thread::sleep(Duration::from_millis(10));
    backend
        .read_blocks(0, 1, 4096)
        .expect("failed duplicate must not replace the live deadline");

    drop(backend);
    let reopened = PoolVolumeBackend::open_shared(Arc::clone(&runtime), "vol", false)
        .expect("failed duplicate must not leak an export pin");
    drop(reopened);
}

#[test]
fn volume_export_mounted_backend_uses_same_runtime_pin() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut owner = PoolDatasetOwner::open_with_root_authentication_key(
        dir.path(),
        StoreOptions::default(),
        RootAuthenticationKey::demo_key(),
    )
    .expect("open mounted Pool owner");
    let volume_id = DatasetId::from_bytes([17; 16]);
    owner
        .create_volume_dataset(
            "vol",
            volume_id,
            4 * 1024 * 1024,
            Vec::new(),
            DatasetFlags::NONE,
            SyncGuarantee::Local,
        )
        .expect("create mounted Pool volume");
    let shared_owner = SharedPoolDatasetOwner::new(owner);

    let backend = PoolVolumeBackend::open_mounted(shared_owner.clone(), "vol", false)
        .expect("open mounted Pool export");
    assert!(matches!(
        PoolVolumeBackend::open_mounted(shared_owner.clone(), "vol", false),
        Err(BackendError::AlreadyExported)
    ));
    assert!(matches!(
        shared_owner
            .borrow_mut()
            .pool_runtime_mut("resize exported mounted volume")
            .expect("mutable Pool runtime")
            .resize_volume("vol", 8 * 1024 * 1024),
        Err(tidefs_pool_runtime::PoolRuntimeError::VolumeExportActive {
            dataset_id,
            ..
        }) if dataset_id == volume_id
    ));

    drop(backend);
    shared_owner
        .borrow_mut()
        .pool_runtime_mut("resize released mounted volume")
        .expect("mutable Pool runtime")
        .resize_volume("vol", 8 * 1024 * 1024)
        .expect("resize after mounted export drop");
}

#[test]
fn mounted_repeat_read_progresses_with_owner_held_and_rechecks_data() {
    let dir = tempfile::tempdir().unwrap();
    let images = [dir.path().join("member"), dir.path().join("peer")];
    for image in &images {
        OpenOptions::new().create_new(true).write(true).open(image).unwrap()
            .set_len(64 << 20).unwrap();
    }
    let mut owner = PoolDatasetOwner::open_with_block_devices_and_recovery_policy(
        dir.path(), &images, "tank", PoolRedundancyPolicy::Replicated { copies: 2 },
        StoreOptions::default(), RootAuthenticationKey::demo_key(), Default::default(),
    ).unwrap();
    owner.create_volume_dataset("vol", DatasetId::from_bytes([14; 16]), 8 << 20,
        Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
    let shared = SharedPoolDatasetOwner::new(owner);
    let mut disk = PoolVolumeBackend::open_mounted(shared.clone(), "vol", false).unwrap();
    let body = [[0x45; 4096], [0x93; 4096]].concat();
    disk.write_blocks(0, &body, 4096).unwrap();
    disk.flush().unwrap();
    assert_eq!(&*disk.read_blocks(1, 1, 4096).unwrap().payload.unwrap(), &body[4096..]);
    let guard = shared.borrow();
    let (ready, request) = std::sync::mpsc::sync_channel(0);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let reader = std::thread::spawn(move || {
        ready.send(()).unwrap();
        for _ in 0..2 {
            let bytes = disk.read_blocks(1, 1, 4096).unwrap().payload.unwrap();
            assert_eq!(&*bytes, &body[4096..]);
        }
        let _ = tx.send(());
        disk
    });
    request.recv_timeout(Duration::from_secs(5)).unwrap();
    let turn = guard.pool_runtime().offer_mounted_volume_read().expect("parked plan");
    let progress = rx.recv_timeout(Duration::from_secs(5));
    drop(turn);
    drop(guard);
    let mut disk = reader.join().unwrap();
    progress.expect("both repeated reads must complete before the file turn releases the owner");
    disk.write_blocks(1, &[0x67; 4096], 4096).unwrap();
    assert_eq!(&*disk.read_blocks(1, 1, 4096).unwrap().payload.unwrap(), &[0x67; 4096]);
    disk.flush().unwrap();
    assert_eq!(&*disk.read_blocks(1, 1, 4096).unwrap().payload.unwrap(), &[0x67; 4096]);
    drop(disk);
    assert!(shared.borrow().pool_runtime().offer_mounted_volume_read().is_none());
}

#[test]
fn mounted_pool_capacity_tracks_volume_and_preserves_mutation_fence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let device = dir.path().join("mounted-capacity.img");
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&device)
        .expect("create mounted capacity device")
        .set_len(72 * 1024 * 1024)
        .expect("size mounted capacity device");
    let mut owner = PoolDatasetOwner::open_with_block_devices(
        dir.path(),
        std::slice::from_ref(&device),
        StoreOptions::default(),
        RootAuthenticationKey::demo_key(),
    )
    .expect("open mounted Pool owner");
    owner
        .create_volume_dataset(
            "vol",
            DatasetId::from_bytes([14; 16]),
            32 * 1024 * 1024,
            Vec::new(),
            DatasetFlags::NONE,
            SyncGuarantee::Local,
        )
        .expect("create mounted Pool volume");
    let shared_owner = SharedPoolDatasetOwner::new(owner);
    let mut backend = PoolVolumeBackend::open_mounted(shared_owner.clone(), "vol", false)
        .expect("open mounted Pool volume backend");
    let statfs_before = shared_owner
        .borrow_mut()
        .statfs()
        .expect("statfs before volume write");

    let payload = vec![0x6d; 24 * 1024 * 1024];
    backend
        .write_blocks(0, &payload, 4096)
        .expect("write through mounted Pool owner");
    backend.flush().expect("flush through mounted Pool owner");
    {
        let mut owner = shared_owner.borrow_mut();
        let statfs_after = owner.statfs().expect("statfs after volume write");
        assert!(
            statfs_after.bfree < statfs_before.bfree,
            "committed volume bytes must reduce filesystem-visible physical free space"
        );
        assert!(statfs_after.bavail < statfs_before.bavail);
        let volume = owner
            .pool_runtime()
            .open_volume("vol")
            .expect("open volume through the same Pool runtime");
        assert_eq!(
            volume
                .read_blocks(owner.pool_runtime(), 2, 1)
                .expect("read committed mounted volume bytes"),
            vec![0x6d; 4096]
        );
    }

    shared_owner
        .borrow_mut()
        .fence_external_mutation_authority();
    let read = backend
        .read_blocks(2, 1, 4096)
        .expect("the mutation fence must not hide committed reads");
    assert_eq!(read.payload.as_deref(), Some(&[0x6d; 4096][..]));
    for error in [
        backend.write_blocks(3, &[0x7e; 4096], 4096).unwrap_err(),
        backend.write_zeroes(2, 1, 4096).unwrap_err(),
        backend.flush().unwrap_err(),
    ] {
        assert!(matches!(
            error,
            BackendError::Io(error)
                if error.raw_os_error().is_none() && error.to_string().contains("reopen")
        ));
    }
}

#[test]
fn mounted_pool_capacity_refusal_preserves_root_and_reservations() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut owner = PoolDatasetOwner::open_with_root_authentication_key(
        dir.path(),
        StoreOptions::default(),
        RootAuthenticationKey::demo_key(),
    )
    .expect("open mounted Pool owner");
    let volume_id = DatasetId::from_bytes([15; 16]);
    owner
        .create_volume_dataset(
            "vol",
            volume_id,
            4 * 1024 * 1024,
            Vec::new(),
            DatasetFlags::NONE,
            SyncGuarantee::Local,
        )
        .expect("create mounted Pool volume");
    let root_before = owner
        .pool_runtime()
        .dataset_root(volume_id)
        .expect("committed volume root");
    let capacity_before = owner
        .pool_runtime()
        .physical_capacity()
        .expect("physical capacity before refusal");
    owner
        .pool_runtime_mut("configure focused capacity refusal")
        .expect("mutable runtime")
        .pool_mut()
        .set_low_watermark_bytes(u64::MAX);
    let shared_owner = SharedPoolDatasetOwner::new(owner);
    let mut backend = PoolVolumeBackend::open_mounted(shared_owner.clone(), "vol", false)
        .expect("open mounted Pool volume backend");

    assert!(matches!(
        backend.write_blocks(0, &[0x7c; 4096], 4096),
        Err(BackendError::NoSpace)
    ));

    let owner = shared_owner.borrow();
    assert_eq!(
        owner
            .pool_runtime()
            .dataset_root(volume_id)
            .expect("volume root after refusal"),
        root_before
    );
    assert_eq!(
        owner
            .pool_runtime()
            .physical_capacity()
            .expect("capacity after refusal"),
        capacity_before
    );
    assert_eq!(owner.dataset_capacity().reserved_bytes(), 0);
    drop(owner);
    shared_owner
        .borrow_mut()
        .pool_runtime_mut("reset focused capacity refusal")
        .expect("mutable runtime")
        .pool_mut()
        .set_low_watermark_bytes(0);
}

#[test]
fn leased_pool_queue_zeroout_honors_nounmap_after_reopen() {
    leased_zeroout_modes(false);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires root and a disposable Linux host with ublk"]
fn leased_pool_linux_zeroout_honors_nounmap_after_reopen() {
    leased_zeroout_modes(true);
}

fn leased_zeroout_modes(linux_disk: bool) {
    use tidefs_pool_runtime::PoolRuntimeError;
    use tidefs_ublk_abi::{UBLK_IO_F_NOUNMAP, UBLK_IO_OP_WRITE_ZEROES};

    const BLOCK: usize = 4096;
    const CAPACITY: u64 = 4 * 1024 * 1024;
    const TAIL: u64 = CAPACITY / BLOCK as u64 - 1;
    for nounmap in [true, false] {
        // BLKZEROOUT asks Linux for NOUNMAP. The flag-clear control is sent
        // directly through the queue worker rather than emulated with DISCARD.
        if linux_disk && !nounmap {
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        let (mut owner, device) = runtime(&dir);
        create_volume(&mut owner, "vol", 38);
        let lease = clustered_lease(&owner, owner.pool().pool_guid());
        let mut backend = PoolVolumeBackend::open_renewable_clustered(
            owner,
            "vol",
            false,
            grant_for(lease, Duration::from_secs(60)),
            Box::new(MockLeaseSession {
                events: Arc::default(),
                fail_renewal: false,
            }),
        )
        .unwrap();
        backend
            .write_blocks(TAIL as usize - 1, &[0x5a; 2 * BLOCK], BLOCK)
            .unwrap();
        backend.flush().unwrap();

        #[cfg(target_os = "linux")]
        if linux_disk {
            leased_linux_zeroout(&mut backend, TAIL * BLOCK as u64, BLOCK as u64);
        }
        if !linux_disk {
            let mut worker = DataQueueWorker::new(0, backend.geometry());
            let mut zero = descriptor(UBLK_IO_OP_WRITE_ZEROES, TAIL * 8, 8, 0);
            if nounmap {
                zero.op_flags |= UBLK_IO_F_NOUNMAP;
            }
            assert_eq!(
                worker
                    .process_one(&mut backend, 1, &zero)
                    .unwrap()
                    .io_cmd
                    .result,
                0
            );
            assert_eq!(
                worker
                    .process_one(&mut backend, 2, &descriptor(UBLK_IO_OP_FLUSH, 0, 0, 0))
                    .unwrap()
                    .io_cmd
                    .result,
                0
            );
        }
        drop(backend);

        let mut owner = PoolRuntime::open_block_devices(
            dir.path(),
            &[device],
            "tank",
            PoolRedundancyPolicy::default(),
            &StoreOptions::default(),
        )
        .unwrap();
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(
            volume.read_blocks(&owner, TAIL - 1, 1).unwrap(),
            [0x5a; BLOCK]
        );
        assert_eq!(volume.read_blocks(&owner, TAIL, 1).unwrap(), [0; BLOCK]);
        // Both modes read as zero. Only the deallocating mode permits shrink.
        let shrink = owner.resize_volume("vol", CAPACITY - BLOCK as u64);
        if nounmap {
            assert!(
                matches!(
                    shrink,
                    Err(PoolRuntimeError::InvalidVolume(
                        "shrink would remove mapped tail blocks; discard the tail first"
                    ))
                ),
                "NOUNMAP released the tail mapping: {shrink:?}"
            );
        } else {
            assert!(
                shrink.is_ok(),
                "ordinary zeroout kept the tail mapped: {shrink:?}"
            );
        }
    }
}

#[cfg(target_os = "linux")]
fn leased_linux_zeroout(backend: &mut PoolVolumeBackend, offset: u64, length: u64) {
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use tidefs_block_volume_adapter_daemon::ublk_control_open::{
        run_attached_ublk_device, NamedUblkError,
    };

    let shutdown = Arc::new(AtomicBool::new(false));
    let (_requests, stop) = mpsc::channel();
    let (ready, disk) = mpsc::channel();
    std::thread::scope(|scope| {
        let server = scope.spawn(|| {
            run_attached_ublk_device(
                backend,
                Arc::clone(&shutdown),
                stop,
                Arc::new(AtomicBool::new(false)),
                None,
                false,
                1,
                8,
                5,
                &mut |id| {
                    let _ = ready.send(id);
                },
            )
        });
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let id = disk.recv_timeout(Duration::from_secs(8))?;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(format!("/dev/ublkb{id}"))?;
            const BLKZEROOUT: libc::c_ulong = 0x127f;
            let range = [offset, length];
            // BLKZEROOUT reads two u64 byte quantities from this live array.
            if unsafe { libc::ioctl(file.as_raw_fd(), BLKZEROOUT, range.as_ptr()) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            file.sync_all()?;
            Ok(())
        })();
        shutdown.store(true, Ordering::Release);
        match server.join().unwrap() {
            Ok(_) => result.unwrap(),
            Err(NamedUblkError::Carrier(error) | NamedUblkError::StartupRefused(error)) => {
                panic!("real ublk service failed: {error}; ioctl result: {result:?}")
            }
        }
    });
}

#[test]
fn clustered_pool_volume_backend_fences_every_io_operation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut runtime, _device) = runtime(&dir);
    create_volume(&mut runtime, "vol", 8);
    let pool_guid = runtime.pool().pool_guid();
    let lease = clustered_lease(&runtime, pool_guid);
    let mut backend = PoolVolumeBackend::open_clustered(
        runtime,
        "vol",
        false,
        lease.clone(),
        Instant::now() + Duration::from_secs(60),
    )
    .expect("open clustered Pool volume backend");

    backend
        .write_blocks(0, &[0x58; 4096], 4096)
        .expect("stage predecessor write");
    backend
        .fence_clustered_authority()
        .expect("fence clustered authority");

    assert!(matches!(
        backend.read_blocks(0, 1, 4096),
        Err(BackendError::ClusterAuthorityExpired)
    ));
    assert!(matches!(
        backend.write_blocks(1, &[0x59; 4096], 4096),
        Err(BackendError::ClusterAuthorityExpired)
    ));
    assert!(matches!(
        backend.flush(),
        Err(BackendError::ClusterAuthorityExpired)
    ));
    assert!(matches!(
        backend.discard_blocks(0, 1, 4096),
        Err(BackendError::ClusterAuthorityExpired)
    ));
    assert!(matches!(
        backend.write_zeroes(0, 1, 4096),
        Err(BackendError::ClusterAuthorityExpired)
    ));
    assert!(matches!(
        backend.write_zeroes_no_unmap(0, 1, 4096),
        Err(BackendError::ClusterAuthorityExpired)
    ));
    let mut captured_renewal = lease;
    captured_renewal.expiration_deadline_ms += 60_000;
    assert!(matches!(
        backend
            .renew_clustered_authority(captured_renewal, Instant::now() + Duration::from_secs(60),),
        Err(BackendError::ClusterAuthorityExpired)
    ));
}

#[test]
fn clustered_pool_volume_backend_refuses_wrong_pool_lease() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut runtime, _device) = runtime(&dir);
    create_volume(&mut runtime, "vol", 9);
    let wrong_guid = [0x99; 16];
    let lease = PoolLeaseToken::new(
        7,
        wrong_guid,
        EpochId(3),
        11,
        0,
        WriteFence::new(EpochId(3), 5),
        60_000,
    );

    assert!(matches!(
        PoolVolumeBackend::open_clustered(
            runtime,
            "vol",
            false,
            lease,
            Instant::now() + Duration::from_secs(60),
        ),
        Err(BackendError::InvalidClusterAuthority(
            "lease Pool GUID does not match the opened Pool"
        ))
    ));
}

#[test]
fn clustered_pool_volume_backend_renews_only_the_same_extended_grant() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut runtime, _device) = runtime(&dir);
    create_volume(&mut runtime, "vol", 10);
    let pool_guid = runtime.pool().pool_guid();
    let lease = clustered_lease(&runtime, pool_guid);
    let initial_valid_until = Instant::now() + Duration::from_secs(60);
    let mut backend = PoolVolumeBackend::open_clustered(
        runtime,
        "vol",
        false,
        lease.clone(),
        initial_valid_until,
    )
    .expect("open clustered Pool volume backend");

    assert!(matches!(
        backend.renew_clustered_authority(
            lease.clone(),
            initial_valid_until + Duration::from_secs(60),
        ),
        Err(BackendError::InvalidClusterAuthority(
            "renewal does not extend the same writer lease and fence"
        ))
    ));

    let mut wrong_slot = lease.clone();
    wrong_slot.slot += 1;
    wrong_slot.expiration_deadline_ms += 60_000;
    assert!(matches!(
        backend
            .renew_clustered_authority(wrong_slot, initial_valid_until + Duration::from_secs(60),),
        Err(BackendError::InvalidClusterAuthority(
            "renewal does not extend the same writer lease and fence"
        ))
    ));

    let mut renewed = lease;
    renewed.expiration_deadline_ms += 60_000;
    backend
        .renew_clustered_authority(renewed, initial_valid_until + Duration::from_secs(60))
        .expect("renew the same committed owner lease");
    backend
        .read_blocks(0, 1, 4096)
        .expect("renewed authority keeps the backend live");
}

#[test]
fn clustered_pool_volume_live_carrier_renews_and_release_fences() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut runtime, _device) = runtime(&dir);
    create_volume(&mut runtime, "vol", 11);
    let pool_guid = runtime.pool().pool_guid();
    let lease = clustered_lease(&runtime, pool_guid);
    let events = Arc::new(Mutex::new(Vec::new()));
    let session = MockLeaseSession {
        events: Arc::clone(&events),
        fail_renewal: false,
    };
    let mut backend = PoolVolumeBackend::open_renewable_clustered(
        runtime,
        "vol",
        false,
        grant_for(lease, Duration::from_millis(300)),
        Box::new(session),
    )
    .expect("open renewable clustered backend");

    std::thread::sleep(Duration::from_millis(180));
    backend
        .maintain_writer_authority()
        .expect("renew live writer authority");
    backend
        .write_blocks(0, &[0x61; 4096], 4096)
        .expect("write after renewal");
    backend.flush().expect("flush after renewal");
    backend
        .release_clustered_authority()
        .expect("release after carrier stop");

    assert_eq!(*events.lock().unwrap(), vec!["renew", "release"]);
    assert!(matches!(
        backend.read_blocks(0, 1, 4096),
        Err(BackendError::ClusterAuthorityExpired)
    ));
}

#[test]
fn clustered_pool_volume_renewal_loss_fences_before_teardown_release() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut runtime, _device) = runtime(&dir);
    create_volume(&mut runtime, "vol", 12);
    let pool_guid = runtime.pool().pool_guid();
    let lease = clustered_lease(&runtime, pool_guid);
    let events = Arc::new(Mutex::new(Vec::new()));
    let session = MockLeaseSession {
        events: Arc::clone(&events),
        fail_renewal: true,
    };
    let mut backend = PoolVolumeBackend::open_renewable_clustered(
        runtime,
        "vol",
        false,
        grant_for(lease, Duration::from_millis(300)),
        Box::new(session),
    )
    .expect("open renewable clustered backend");

    std::thread::sleep(Duration::from_millis(180));
    let error = backend.maintain_writer_authority().unwrap_err();
    assert!(error.to_string().contains("injected authority loss"));
    assert!(matches!(
        backend.write_blocks(0, &[0x62; 4096], 4096),
        Err(BackendError::ClusterAuthorityExpired)
    ));
    backend
        .release_clustered_authority()
        .expect("release fenced predecessor lease during teardown");
    assert_eq!(*events.lock().unwrap(), vec!["renew", "release"]);
}

#[test]
fn higher_fence_successor_reopens_released_clustered_volume() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut runtime, device) = runtime(&dir);
    create_volume(&mut runtime, "vol", 13);
    let pool_guid = runtime.pool().pool_guid();
    let predecessor = clustered_lease(&runtime, pool_guid);
    // This case tests release and reopen, not renewal during the disk flush.
    let handoff_lifetime = Duration::from_secs(60);
    let predecessor_events = Arc::new(Mutex::new(Vec::new()));
    let mut backend = PoolVolumeBackend::open_renewable_clustered(
        runtime,
        "vol",
        false,
        grant_for(predecessor.clone(), handoff_lifetime),
        Box::new(MockLeaseSession {
            events: Arc::clone(&predecessor_events),
            fail_renewal: false,
        }),
    )
    .expect("open predecessor");
    backend
        .write_blocks(2, &[0x6a; 4096], 4096)
        .expect("write predecessor bytes");
    backend.flush().expect("commit predecessor bytes");
    backend
        .release_clustered_authority()
        .expect("release predecessor");
    assert!(matches!(
        backend.write_blocks(2, &[0x7b; 4096], 4096),
        Err(BackendError::ClusterAuthorityExpired)
    ));
    drop(backend);

    let runtime = PoolRuntime::open_block_devices(
        dir.path(),
        &[device],
        "tank",
        PoolRedundancyPolicy::default(),
        &StoreOptions::default(),
    )
    .expect("reopen Pool for successor");
    let mut successor = predecessor;
    successor.node_id = 8;
    successor.lease_id += 1;
    successor.write_fence = WriteFence::new(successor.epoch, 6);
    successor.expiration_deadline_ms += 60_000;
    let successor_events = Arc::new(Mutex::new(Vec::new()));
    let mut backend = PoolVolumeBackend::open_renewable_clustered(
        runtime,
        "vol",
        false,
        grant_for(successor, handoff_lifetime),
        Box::new(MockLeaseSession {
            events: Arc::clone(&successor_events),
            fail_renewal: false,
        }),
    )
    .expect("open higher-fence successor");
    let read = backend
        .read_blocks(2, 1, 4096)
        .expect("successor reads committed predecessor bytes");
    assert_eq!(read.payload.as_deref(), Some(&[0x6a; 4096][..]));
    backend
        .release_clustered_authority()
        .expect("release successor");
    assert_eq!(*predecessor_events.lock().unwrap(), vec!["release"]);
    assert_eq!(*successor_events.lock().unwrap(), vec!["release"]);
}

#[test]
fn worker_dispatches_io_through_named_pool_volume() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut runtime, _device) = runtime(&dir);
    create_volume(&mut runtime, "vol", 2);
    let mut backend = PoolVolumeBackend::open_standalone(runtime, "vol", false)
        .expect("open Pool volume backend");
    let mut worker = DataQueueWorker::new(0, backend.geometry());

    let payload = [0xa5; 4096];
    let write = descriptor(UBLK_IO_OP_WRITE, 8, 8, 0x1000);
    worker
        .process_one_with_buffers(&mut backend, 1, &write, None, Some(&payload))
        .expect("dispatch write");
    let flush = descriptor(UBLK_IO_OP_FLUSH, 0, 0, 0);
    worker
        .process_one(&mut backend, 2, &flush)
        .expect("dispatch flush");

    let mut read_buffer = [0; 4096];
    let read = descriptor(UBLK_IO_OP_READ, 8, 8, 0x2000);
    worker
        .process_one_with_buffers(&mut backend, 3, &read, Some(&mut read_buffer), None)
        .expect("dispatch read");
    assert_eq!(read_buffer, payload);
}

// A kernel may suppress FLUSH on a read-only device; exercise the backend
// directly so its authority check cannot be masked by queue policy.
#[test]
fn canonical_flush_borrows_a_writer_but_never_promotes_a_reader() {
    use tidefs_block_volume_adapter_daemon::storage_backend::CanonicalVolumeBackend;
    use tidefs_local_member::{LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let vol = tidefs_canonical_frame::DatasetId([4; 16]);
    let mut pool = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
    let pin = pool.create_volume(vol, 8192).unwrap();
    drop(pool);
    let expectation = tidefs_local_member::RootExpectation {
        minimum_generation: pin.generation.get(),
        expected_digest: Some(pin.digest),
    };
    let before = std::fs::read(&path).unwrap();
    let mut reader =
        CanonicalVolumeBackend::open_read_only(&path, id.pool, id.member, vol.0, expectation, None)
            .unwrap();
    assert!(matches!(reader.flush(), Err(BackendError::ReadOnly)));
    assert_eq!(
        reader.read_blocks(0, 1, 4096).unwrap().payload.as_deref(),
        Some(&[0; 4096][..])
    );
    drop(reader);
    assert!(std::fs::read(&path).unwrap() == before);
    let mut writer =
        CanonicalVolumeBackend::open(&path, id.pool, id.member, vol.0, expectation).unwrap();
    assert_eq!(writer.flush().unwrap(), Some(pin.generation.get() + 1));
}

#[test]
fn read_only_pool_volume_backend_refuses_every_mutation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut runtime, _device) = runtime(&dir);
    create_volume(&mut runtime, "vol", 5);
    let mut backend = PoolVolumeBackend::open_standalone(runtime, "vol", true)
        .expect("open read-only Pool volume backend");

    assert!(backend.is_read_only());
    assert!(matches!(
        backend.write_blocks(0, &[0x5a; 4096], 4096),
        Err(BackendError::ReadOnly)
    ));
    assert!(matches!(backend.flush(), Err(BackendError::ReadOnly)));
    assert!(matches!(
        backend.discard_blocks(0, 1, 4096),
        Err(BackendError::ReadOnly)
    ));
    assert!(matches!(
        backend.write_zeroes(0, 1, 4096),
        Err(BackendError::ReadOnly)
    ));

    let read = backend
        .read_blocks(0, 1, 4096)
        .expect("read-only backend must still read");
    assert_eq!(read.payload.as_deref(), Some(&[0; 4096][..]));
}

#[test]
fn named_pool_volumes_do_not_alias() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut runtime, _device) = runtime(&dir);
    create_volume(&mut runtime, "first", 3);
    create_volume(&mut runtime, "second", 4);

    let mut first = runtime.open_volume("first").expect("open first volume");
    let mut second = runtime.open_volume("second").expect("open second volume");
    first
        .write_blocks(&runtime, 0, &[0x11; 4096])
        .expect("write first volume");
    second
        .write_blocks(&runtime, 0, &[0x22; 4096])
        .expect("write second volume");
    first.flush(&mut runtime).expect("flush first volume");
    second.flush(&mut runtime).expect("flush second volume");

    assert_eq!(
        first.read_blocks(&runtime, 0, 1).expect("read first"),
        vec![0x11; 4096]
    );
    assert_eq!(
        second.read_blocks(&runtime, 0, 1).expect("read second"),
        vec![0x22; 4096]
    );
}
