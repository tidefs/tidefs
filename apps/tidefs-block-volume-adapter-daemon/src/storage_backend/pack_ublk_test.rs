// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable acceptance probe. Only the serving backend may move its volume.
use super::*;
use crate::ublk_control_open::{
    run_standalone_ublk_device, NamedUblkError, PoolUblkDisk, PublishUblkDisk,
};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{fd::AsRawFd, unix::fs::{FileExt, FileTypeExt, OpenOptionsExt, PermissionsExt}},
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, mpsc},
    thread,
    time::Duration,
};
use tidefs_block_volume_adapter_ublk_control_runtime::{
    block_sysfs::UblkDiskIncarnation, control_slot_guard::PendingUblkSlot, ublk_block_device_path,
};
use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
use tidefs_local_object_store::{DeviceIoClass, ObjectKey, ObjectLocation, PoolRedundancyPolicy, StoreOptions};
use tidefs_pool_runtime::PoolRuntimeError;

const CHUNK: u64 = 1024 * 1024;
const SIZE: usize = 64 * 1024;
const VICTIMS: u64 = 64;
const LIMIT: u64 = 240;
const TIMEOUT: Duration = Duration::from_secs(30);
const DATASET: DatasetId = DatasetId::from_bytes([61; 16]);

pub(super) type Requests = mpsc::Receiver<(u64, mpsc::Sender<tidefs_pool_runtime::Result<bool>>)>;

pub(super) fn step(backend: &mut PoolVolumeBackend) {
    let Some((chunk, reply)) = backend.pack_test_requests.as_ref().and_then(|inbox| inbox.try_recv().ok()) else {
        return;
    };
    let PoolVolumeOwner::Standalone(runtime) = &backend.owner else { panic!("expected standalone owner") };
    assert!(backend.clustered_authority.is_none() && !backend.read_only);
    let mut runtime = runtime.lock().unwrap();
    let moved = backend.volume.as_mut().expect("serving export").move_named_pack(&mut runtime, chunk);
    let _ = reply.send(moved);
}

#[repr(align(4096))]
struct PageBuffer([u8; SIZE]);

struct Stop(Arc<AtomicBool>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[allow(unsafe_code)]
fn disk_sequence(fd: &File) -> u64 {
    let mut sequence = 0u64;
    // SAFETY: Linux BLKGETDISKSEQ writes one u64 to this aligned local.
    let ret = unsafe { libc::ioctl(fd.as_raw_fd(), libc::_IOR::<u64>(0x12, 128), &mut sequence) };
    assert_eq!(ret, 0, "BLKGETDISKSEQ: {}", io::Error::last_os_error());
    sequence
}

fn position(runtime: &PoolRuntime, chunk: u64) -> ObjectLocation {
    let store = runtime.pool().raw_primary_store();
    // The test writes unique byte patterns and never overwrites a raw data key.
    store.list_keys().into_iter().filter_map(|key| store.location_of(key))
        .filter(|extent| extent.payload_len == SIZE as u64)
        .filter(|extent| store.get(extent.key).unwrap().is_some_and(|bytes| bytes == [chunk as u8; SIZE]))
        .max_by_key(|extent| extent.sequence).expect("new raw payload location")
}

fn compare_read_view(reader: &tidefs_pool_runtime::PoolVolume, runtime: &PoolRuntime, last: u64) {
    assert_eq!(reader.read_blocks(runtime, 0, 1).unwrap(), [0xf9; 4096]);
    for chunk in 1..=last {
        assert_eq!(reader.read_blocks(runtime, chunk * (CHUNK / 4096), 16).unwrap(), [chunk as u8; SIZE]);
    }
}

fn compare_live(runtime: &PoolRuntime, last: u64) {
    compare_read_view(&runtime.open_volume("vol").unwrap(), runtime, last);
}

fn open(directory: &Path, member: &Path) -> PoolRuntime {
    PoolRuntime::open_block_devices(
        directory, &[member.to_path_buf()], "trial", PoolRedundancyPolicy::default(), &StoreOptions::default(),
    ).unwrap()
}

fn member(directory: &Path, variable: &str) -> PathBuf {
    std::env::var_os(variable).map(PathBuf::from).unwrap_or_else(|| directory.join("member.img"))
}

fn compare_snapshot(runtime: &mut PoolRuntime, last: u64, shared_birth: bool) {
    runtime.create_volume_clone("captured", "vol@first").unwrap();
    let snapshot = runtime.open_volume("captured").unwrap();
    assert_eq!(snapshot.read_blocks(runtime, 0, 1).unwrap(), [0xf9; 4096]);
    for chunk in 1..=last {
        let expected = u8::from(shared_birth && chunk == 1);
        assert_eq!(snapshot.read_blocks(runtime, chunk * (CHUNK / 4096), 16).unwrap(), [expected; SIZE], "snapshot chunk {chunk}");
    }
}

fn run(directory: &Path, member: &Path, control_limit: Option<u64>, cut: bool) -> u64 {
    let cut_mode = std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").unwrap_or_default();
    let shared_birth = matches!(cut_mode.as_str(), "snapshot" | "inventory");
    let packs = directory.join("packs");
    fs::create_dir(&packs).unwrap();
    fs::set_permissions(&packs, fs::Permissions::from_mode(0o700)).unwrap();
    if !member.exists() {
        File::create_new(member).unwrap().set_len(16 * 1024 * 1024).unwrap();
    } else {
        assert!(member.metadata().unwrap().file_type().is_block_device());
    }
    let mut runtime = open(directory, member);
    runtime.create_volume("vol", DATASET, CHUNK * 256, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
    let mut initial = runtime.open_volume("vol").unwrap();
    initial.write_blocks(&runtime, 0, &[0xf9; 4096]).unwrap();
    if shared_birth {
        initial.write_blocks(&runtime, CHUNK / 4096, &[1; SIZE]).unwrap();
    }
    initial.flush(&mut runtime).unwrap();
    drop(initial);
    runtime.create_volume_snapshot("vol@first").unwrap();
    if cut_mode != "pack-admission" {
        runtime.configure_named_pack_directory(&packs).unwrap();
    }
    if cut {
        // Make the fixture's directory entries durable before the workload.
        // After this point only the Pool and the device issue storage barriers.
        File::open(directory).unwrap().sync_all().unwrap();
        File::open(directory.parent().unwrap()).unwrap().sync_all().unwrap();
    }
    let runtime = Arc::new(StandalonePoolRuntime::new(runtime));
    let mut backend = PoolVolumeBackend::open_shared(runtime.clone(), "vol", false).unwrap();
    let (queue, inbox) = mpsc::sync_channel(1);
    backend.pack_test_requests = Some(inbox);
    let (stop_requests, stop_inbox) = mpsc::channel();
    let (ready, serving) = mpsc::sync_channel(1);
    let stop = Stop(Arc::new(AtomicBool::new(false)));
    let shutdown = stop.0.clone();
    let mut victims: Vec<ObjectLocation> = shared_birth.then(|| position(&runtime.lock().unwrap(), 1)).into_iter().collect();
    let snapshot_birth = victims.first().map(|old| old.key);
    let last = thread::scope(|scope| {
        let server = scope.spawn(move || {
            let mut incarnation = None;
            let mut removed = false;
            run_standalone_ublk_device(
                PoolUblkDisk::Publish(PublishUblkDisk {
                    slot: PendingUblkSlot::from_token((u64::from(std::process::id()) << 32) + 71).unwrap(),
                    publish: &mut |id| { incarnation = Some(id); Ok(()) },
                    unpublished_removed: &mut removed,
                }),
                &mut backend, shutdown, stop_inbox, Arc::new(AtomicBool::new(false)), None, 1, 8, 15,
                &mut |id| { let _ = ready.send(id); },
            ).map(|_| ()).map_err(|error| match error {
                NamedUblkError::StartupRefused(error) | NamedUblkError::Carrier(error) => error.to_string(),
            })?;
            Ok::<_, String>(incarnation.expect("published disk"))
        });
        // Declared inside the scope so a failing assertion signals the server
        // before scoped-thread join. The held block file is dropped first.
        let _shutdown_on_unwind = stop;
        let id = serving.recv_timeout(TIMEOUT).expect("START_DEV and serving callback");
        let dev = ublk_block_device_path(id);
        let deadline = Instant::now() + TIMEOUT;
        let fd = loop {
            match OpenOptions::new().read(true).write(true).custom_flags(libc::O_DIRECT | libc::O_NOFOLLOW).open(&dev) {
                Ok(fd) => break fd,
                Err(error) if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ENODEV | libc::ENXIO)) && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(error) => panic!("open {}: {error}", dev.display()),
            }
        };
        assert!(fd.metadata().unwrap().file_type().is_block_device());
        let sequence = disk_sequence(&fd);
        let mut data = Box::new(PageBuffer([0; SIZE]));
        let mut actual = Box::new(PageBuffer([0; SIZE]));
        if cut_mode == "pack-admission" && control_limit.is_some() {
            let unsupported = tempfile::tempdir_in("/no-verity").unwrap();
            fs::set_permissions(unsupported.path(), fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(fd.read_at(&mut actual.0[..4096], 0).unwrap(), 4096);
            assert_eq!(actual.0[..4096], [0xf9; 4096]);
            let mut owner = runtime.lock().unwrap();
            let generation = owner.generation();
            let root = *owner.dataset_root(DATASET).unwrap();
            let frontiers = owner.pool().raw_member_next_records();
            let result = owner.configure_named_pack_directory(unsupported.path());
            if result.is_ok() {
                assert!(owner.generation() > generation);
                assert!(matches!(owner.pool().prepare_named_pack(&[0x74; 4096]),
                    Err(tidefs_local_object_store::StoreError::Io { source, .. })
                    if source.raw_os_error() == Some(libc::EOPNOTSUPP)));
                assert!(owner.configure_named_pack_directory(&packs).is_err());
                panic!("NAMED-PACK-ADMISSION-BAD-ROOT: selected directory without verity");
            }
            assert!(matches!(result, Err(PoolRuntimeError::Store(tidefs_local_object_store::StoreError::Io { source, .. }))
                if source.raw_os_error() == Some(libc::EOPNOTSUPP)));
            assert_eq!(owner.generation(), generation);
            assert_eq!(*owner.dataset_root(DATASET).unwrap(), root);
            assert_eq!(owner.pool().raw_member_next_records(), frontiers);
            assert!(!owner.publication_requires_reopen());
            assert!(fs::read_dir(unsupported.path()).unwrap().next().is_none());
            assert!(fs::read_dir(&packs).unwrap().next().is_none());
            owner.configure_named_pack_directory(&packs).unwrap();
            assert!(owner.generation() > generation);
            assert!(fs::read_dir(&packs).unwrap().next().is_none());
            drop(owner);
            assert_eq!(fd.read_at(&mut actual.0[..4096], 0).unwrap(), 4096);
            assert_eq!(actual.0[..4096], [0xf9; 4096]);
            assert_eq!(disk_sequence(&fd), sequence);
            println!("NAMED-PACK-ADMISSION-REFUSED-AND-RETRIED diskseq={sequence}");
        }
        let mut evidence = None;
        let held_packs = directory.join("original-packs");
        let mut retirement_refused = false;
        let mut retire_replacement = None;
        let mut observation_deferred = false;
        let mut observation_refused = false;
        let mut withheld_pack = None;
        let mut bad_allocation = None;
        let mut detached = None;
        let mut detached_checkpoint_at = None;
        let mut detached_released = false;
        let mut last = u64::from(shared_birth);
        for chunk in last + 1..=LIMIT {
            if chunk == VICTIMS + 1 && cut_mode == "replaced" {
                let (root, frontiers) = {
                    let owner = runtime.lock().unwrap();
                    (*owner.dataset_root(DATASET).unwrap(), owner.pool().raw_member_next_records())
                };
                fs::rename(&packs, directory.join("original-packs")).unwrap();
                fs::create_dir(&packs).unwrap();
                fs::set_permissions(&packs, fs::Permissions::from_mode(0o700)).unwrap();
                let (reply, result) = mpsc::channel();
                queue.send((1, reply)).unwrap();
                let result = result.recv_timeout(TIMEOUT).unwrap();
                assert!(matches!(result, Err(PoolRuntimeError::Store(tidefs_local_object_store::StoreError::Io { .. }))), "move after directory replacement: {result:?}");
                let owner = runtime.lock().unwrap();
                assert_eq!(*owner.dataset_root(DATASET).unwrap(), root);
                assert_eq!(owner.pool().raw_member_next_records(), frontiers);
                assert!(owner.pool().get_with_current_receipt(DeviceIoClass::Data, victims[0].key).unwrap().is_some());
                break;
            }
            if chunk == VICTIMS + 1 && control_limit.is_some() {
                if cut_mode == "pack-no-space" {
                    let (root, frontiers) = {
                        let mut owner = runtime.lock().unwrap();
                        assert_eq!(owner.pool().properties().low_watermark_bytes, 0);
                        owner.pool_mut().set_low_watermark_bytes(u64::MAX);
                        (*owner.dataset_root(DATASET).unwrap(), owner.pool().raw_member_next_records())
                    };
                    assert!(fs::read_dir(&packs).unwrap().next().is_none());
                    let (reply, result) = mpsc::channel();
                    queue.send((1, reply)).unwrap();
                    let result = result.recv_timeout(TIMEOUT).unwrap();
                    assert!(matches!(result, Err(PoolRuntimeError::Store(tidefs_local_object_store::StoreError::NoSpace))),
                        "raw watermark failed to refuse pack publication: {result:?}");
                    let owner = runtime.lock().unwrap();
                    assert_eq!(*owner.dataset_root(DATASET).unwrap(), root);
                    assert_eq!(owner.pool().raw_member_next_records(), frontiers);
                    assert!(!owner.publication_requires_reopen());
                    let entries = fs::read_dir(&packs).unwrap().map(|entry| {
                        let entry = entry.unwrap();
                        let meta = entry.metadata().unwrap();
                        (entry.file_name(), meta.len())
                    }).collect::<Vec<_>>();
                    assert!(entries.is_empty(), "NAMED-PACK-REFUSAL-CHARGED {entries:?}");
                    drop(owner);
                    assert_eq!(fd.read_at(&mut actual.0, CHUNK).unwrap(), SIZE);
                    assert_eq!(actual.0, [1; SIZE]);
                    assert_eq!(disk_sequence(&fd), sequence);
                    runtime.lock().unwrap().pool_mut().set_low_watermark_bytes(0);
                    println!("NAMED-PACK-SPACE-REFUSED-UNCHANGED diskseq={sequence}");
                    // The ordinary move/reclamation loop below retries on this same backend.
                }
                if cut_mode == "detached" {
                    let owner = runtime.lock().unwrap();
                    let reader = owner.open_volume("vol").unwrap();
                    compare_read_view(&reader, &owner, VICTIMS);
                    detached = Some((reader, *owner.dataset_root(DATASET).unwrap()));
                }
                if cut_mode == "pack-publication" {
                    let (root, frontiers) = {
                        let owner = runtime.lock().unwrap();
                        (*owner.dataset_root(DATASET).unwrap(), owner.pool().raw_member_next_records())
                    };
                    let replacement = runtime.lock().unwrap().pool().prepare_named_pack(&[0x69; SIZE]).unwrap().key();
                    let (reply, result) = mpsc::channel();
                    queue.send((1, reply)).unwrap();
                    let marker = directory.join("publication-prepared");
                    let by = Instant::now() + TIMEOUT;
                    let prepared = loop {
                        if let Ok(name) = fs::read_to_string(&marker) {
                            if name.len() == 64 { break name; }
                        }
                        assert!(Instant::now() < by, "no sealed pack publication marker");
                        thread::sleep(Duration::from_millis(5));
                    };
                    assert_ne!(prepared, replacement.to_string());
                    let selected = packs.join(prepared);
                    let hidden = directory.join("original-publication-pack");
                    fs::rename(&selected, &hidden).unwrap();
                    fs::rename(packs.join(replacement.to_string()), &selected).unwrap();
                    File::open(&packs).unwrap().sync_all().unwrap();
                    File::create_new(directory.join("publication-resume")).unwrap();
                    let result = result.recv_timeout(TIMEOUT).unwrap();
                    if matches!(result, Ok(true)) {
                        let owner = runtime.lock().unwrap();
                        assert_ne!(*owner.dataset_root(DATASET).unwrap(), root);
                        assert!(owner.open_volume("vol").unwrap().read_blocks(&owner, CHUNK / 4096, 16).is_err());
                        panic!("NAMED-PACK-PUBLICATION-BAD-ROOT: selected replacement inode");
                    }
                    assert!(matches!(result, Err(PoolRuntimeError::Store(tidefs_local_object_store::StoreError::Io { source, .. }))
                        if source.to_string().contains("pack path no longer names the prepared inode")));
                    let owner = runtime.lock().unwrap();
                    assert_eq!(*owner.dataset_root(DATASET).unwrap(), root);
                    assert_eq!(owner.pool().raw_member_next_records(), frontiers);
                    assert!(owner.pool().get_with_current_receipt(DeviceIoClass::Data, victims[0].key).unwrap().is_some());
                    drop(owner);
                    assert_eq!(fd.read_at(&mut actual.0, CHUNK).unwrap(), SIZE);
                    assert_eq!(actual.0, [1; SIZE]);
                    assert_eq!(disk_sequence(&fd), sequence);
                    fs::remove_file(&selected).unwrap();
                    fs::rename(&hidden, &selected).unwrap();
                    File::open(&packs).unwrap().sync_all().unwrap();
                    println!("NAMED-PACK-PUBLICATION-REFUSED {last} diskseq={sequence}");
                }
                for victim in 1..=VICTIMS {
                    if victim == 1 && matches!(cut_mode.as_str(), "staged" | "uncertain" | "selector") {
                        let root = runtime.lock().unwrap().dataset_root(DATASET).unwrap().object_key;
                        println!("NAMED-PACK-BASE {VICTIMS}:{root}:{}", victims[0].key);
                    }
                    let (reply, result) = mpsc::channel();
                    queue.send((victim, reply)).unwrap();
                    let moved = result.recv_timeout(TIMEOUT).unwrap();
                    if cut_mode == "uncertain" {
                        assert!(matches!(moved, Err(PoolRuntimeError::PublicationOutcomeUncertain(_))), "{moved:?}");
                        let frontiers = {
                            let mut owner = runtime.lock().unwrap();
                            assert!(owner.publication_requires_reopen());
                            let frontiers = owner.pool().raw_member_next_records();
                            let _ = owner.checkpoint_standalone_raw_retirement();
                            assert_eq!(owner.pool().raw_member_next_records(), frontiers);
                            frontiers
                        };
                        let (reply, result) = mpsc::channel();
                        queue.send((victim, reply)).unwrap();
                        assert!(matches!(result.recv_timeout(TIMEOUT).unwrap(), Err(PoolRuntimeError::PublicationRequiresReopen)));
                        {
                            let owner = runtime.lock().unwrap();
                            assert_eq!(owner.pool().raw_member_next_records(), frontiers);
                            assert!(owner.pool().get_with_current_receipt(DeviceIoClass::Data, victims[0].key).unwrap().is_some());
                        }
                        assert_eq!(disk_sequence(&fd), sequence);
                        println!("NAMED-PACK-FENCED");
                        loop { thread::park(); }
                    }
                    assert!(moved.unwrap(), "victim {victim} not moved");
                }
                if matches!(cut_mode.as_str(), "observation" | "pack-bytes") {
                    let mut entries = fs::read_dir(packs.join(".selected")).unwrap().map(|entry| entry.unwrap().path()).collect::<Vec<_>>();
                    entries.sort();
                    let selected = entries.into_iter().find(|path| path.is_file()).expect("selected pack file");
                    let hidden = directory.join("withheld-selected-pack");
                    if cut_mode == "pack-bytes" {
                        let name = selected.file_name().unwrap().to_str().unwrap();
                        let key = ObjectKey::from_bytes32(std::array::from_fn(|i| {
                            u8::from_str_radix(&name[2*i..2*i+2], 16).unwrap()
                        }));
                        let bytes = fs::read(&selected).unwrap();
                        assert_eq!(bytes.len(), SIZE);
                        let mut wrong = bytes.clone();
                        wrong[SIZE - 1] ^= 0x80;
                        let owner = runtime.lock().unwrap();
                        let replacement = owner.pool().prepare_named_pack(&wrong).unwrap().key();
                        assert_ne!(replacement, key);
                        let first = (key, 0, 8, *blake3::hash(&bytes[..SIZE / 2]).as_bytes());
                        let second = (key, 8, 8, *blake3::hash(&bytes[SIZE / 2..]).as_bytes());
                        owner.pool().verify_named_pack_allocations(&[first, second]).unwrap();
                        fs::rename(&selected, &hidden).unwrap();
                        fs::rename(packs.join(replacement.to_string()), &selected).unwrap();
                        // A valid sealed inode at the right path, with an
                        // exact first range, cannot substitute for the second.
                        owner.pool().verify_named_pack_allocations(&[first]).unwrap();
                        let bad = owner.pool().verify_named_pack_allocations(&[first, second]);
                        assert!(matches!(bad, Err(tidefs_local_object_store::StoreError::Io { source, .. })
                            if source.to_string().contains("named pack allocation digest differs")));
                        bad_allocation = Some(selected.clone());
                        println!("NAMED-PACK-SECOND-RANGE-REFUSED {key} {replacement}");
                    } else {
                        fs::rename(&selected, &hidden).unwrap();
                    }
                    File::open(&packs).unwrap().sync_all().unwrap();
                    withheld_pack = Some((selected, hidden));
                }
                if cut_mode == "retire-custody" {
                    let selected = fs::read_dir(&packs).unwrap()
                        .map(|entry| entry.unwrap().path())
                        .find(|path| path.is_file() && fs::read(path).unwrap() == [1; SIZE])
                        .expect("pack holding victim 1");
                    let mut wrong = [1; SIZE];
                    wrong[SIZE - 1] ^= 0x80;
                    let owner = runtime.lock().unwrap();
                    let wrong = owner.pool().prepare_named_pack(&wrong).unwrap().key();
                    retire_replacement = Some((selected, packs.join(wrong.to_string())));
                }
                if cut_mode == "retirement" {
                    fs::rename(&packs, &held_packs).unwrap();
                    fs::create_dir(&packs).unwrap();
                    fs::set_permissions(&packs, fs::Permissions::from_mode(0o700)).unwrap();
                }
            }
            if let Some((reader, captured)) = detached.as_ref() {
                let mut owner = runtime.lock().unwrap();
                assert_ne!(owner.dataset_root(DATASET).unwrap(), captured);
                if detached_checkpoint_at.is_none() && owner.pool().has_raw_online_checkpoint_work() {
                    owner.checkpoint_standalone_raw_retirement().unwrap();
                    detached_checkpoint_at = Some(last);
                }
                if let Some(checkpoint_at) = detached_checkpoint_at {
                    if last == checkpoint_at || last == checkpoint_at + 8 {
                        for old in &victims {
                            assert!(owner.pool().get_with_current_receipt(DeviceIoClass::Data, old.key).unwrap().is_some());
                        }
                        compare_read_view(reader, &owner, VICTIMS);
                        assert_eq!(reader.read_blocks(&owner, (VICTIMS + 1) * (CHUNK / 4096), 16).unwrap(), [0; SIZE]);
                        assert_eq!(disk_sequence(&fd), sequence);
                        if last == checkpoint_at + 8 {
                            drop(detached.take().unwrap());
                            detached_released = true;
                            println!("NAMED-PACK-DETACHED-RELEASE checkpoint={checkpoint_at} last={last} diskseq={sequence}");
                        } else {
                            println!("NAMED-PACK-DETACHED-PROTECTED {last} diskseq={sequence}");
                        }
                    }
                }
            }
            if cut_mode == "inventory" && control_limit.is_some() && chunk > VICTIMS {
                let mut owner = runtime.lock().unwrap();
                if owner.pool().has_raw_online_checkpoint_work() {
                    let root = owner.dataset_root(DATASET).unwrap().object_key;
                    let keys: Vec<_> = victims.iter().map(|old| {
                        assert!(owner.pool().get_with_current_receipt(DeviceIoClass::Data, old.key).unwrap().is_some());
                        old.key.to_string()
                    }).collect();
                    assert_eq!(keys.len(), VICTIMS as usize);
                    assert_eq!(disk_sequence(&fd), sequence);
                    println!("NAMED-PACK-INVENTORY {last}:{root}:{}", keys.join(","));
                    File::create_new("/named-pack-inventory").unwrap();
                    owner.checkpoint_standalone_raw_retirement().unwrap();
                    fs::remove_file("/named-pack-inventory").unwrap();
                    // An attempted checkpoint need not find a usable successor.
                    // Do not mistake pressure alone for selector I/O.
                }
            }
            if matches!(cut_mode.as_str(), "observation" | "pack-bytes") && control_limit.is_some() && chunk > VICTIMS && !observation_refused {
                let mut owner = runtime.lock().unwrap();
                if owner.pool().has_raw_online_checkpoint_work() {
                    let before = owner.pool().raw_member_next_records();
                    let root = *owner.dataset_root(DATASET).unwrap();
                    let result = owner.checkpoint_standalone_raw_retirement();
                    assert_eq!(owner.pool().raw_member_next_records(), before);
                    assert_eq!(*owner.dataset_root(DATASET).unwrap(), root);
                    for old in &victims {
                        assert!(owner.pool().get_with_current_receipt(DeviceIoClass::Data, old.key).unwrap().is_some());
                    }
                    assert_eq!(disk_sequence(&fd), sequence);
                    match result {
                        Ok(()) if !observation_deferred => {
                            observation_deferred = true;
                            println!("NAMED-PACK-OBSERVATION-DEFERRED {last} diskseq={sequence}");
                        }
                        Ok(()) => {}
                        Err(PoolRuntimeError::Store(tidefs_local_object_store::StoreError::Io { source, .. }))
                            if observation_deferred && (match cut_mode.as_str() {
                                "pack-bytes" => source.to_string().contains("named pack allocation digest differs"),
                                _ => source.kind() == io::ErrorKind::NotFound,
                            }) =>
                        {
                            let (selected, hidden) = withheld_pack.take().unwrap();
                            if let Some(bad) = bad_allocation.take() {
                                assert_eq!(bad, selected);
                                fs::remove_file(bad).unwrap();
                            }
                            fs::rename(&hidden, &selected).unwrap();
                            File::open(&packs).unwrap().sync_all().unwrap();
                            observation_refused = true;
                            println!("NAMED-PACK-OBSERVATION-REFUSED {last} diskseq={sequence}");
                        }
                        other => panic!("pack observation checkpoint: {other:?}"),
                    }
                }
            }
            if let Some((selected, replacement)) = retire_replacement.as_ref() {
                let mut owner = runtime.lock().unwrap();
                if owner.pool().has_raw_online_checkpoint_work() {
                    let root = *owner.dataset_root(DATASET).unwrap();
                    let generation = owner.generation();
                    let arm = Path::new("/pack-retire-arm");
                    let observed = Path::new("/pack-retire-observed");
                    let resume = Path::new("/pack-retire-resume");
                    assert!(owner.pool().get_with_current_receipt(DeviceIoClass::Data, victims[0].key).unwrap().is_some());
                    fs::write(arm, victims[0].key.to_string()).unwrap();
                    let (result, attempted) = thread::scope(|scope| {
                        let (done, check_done) = mpsc::channel();
                        let retired = directory.join("retire-held-original");
                        let swap = scope.spawn(move || {
                            let deadline = Instant::now() + TIMEOUT;
                            while !observed.exists() {
                                if check_done.try_recv().is_ok() { return false; }
                                assert!(Instant::now() < deadline);
                                thread::sleep(Duration::from_millis(5));
                            }
                            fs::rename(selected, &retired).unwrap();
                            fs::rename(replacement, selected).unwrap();
                            // Discard the original staging name. Cold recovery
                            // must work with just the Pool's authoritative link.
                            fs::remove_file(retired).unwrap();
                            File::open(selected.parent().unwrap()).unwrap().sync_all().unwrap();
                            File::open(directory).unwrap().sync_all().unwrap();
                            File::create_new(resume).unwrap();
                            true
                        });
                        let result = owner.checkpoint_standalone_raw_retirement();
                        let _ = done.send(());
                        (result, swap.join().unwrap())
                    });
                    if attempted {
                        fs::remove_file(observed).unwrap();
                        result.unwrap();
                        assert_eq!(*owner.dataset_root(DATASET).unwrap(), root);
                        assert_eq!(owner.generation(), generation);
                        assert!(!owner.publication_requires_reopen());
                        assert!(owner.pool().get_with_current_receipt(DeviceIoClass::Data, victims[0].key).unwrap().is_none());
                        assert!(owner.pool().absent_data_has_no_raw_retirement(victims[0].key));
                        drop(owner);
                        assert_eq!(disk_sequence(&fd), sequence);
                        assert_eq!(fd.read_at(&mut actual.0, CHUNK).unwrap(), SIZE);
                        assert_eq!(actual.0, [1; SIZE]);
                        println!("NAMED-PACK-STAGING-SWAP-SURVIVED {last} diskseq={sequence}");
                        println!("NAMED-PACK-CUSTODY-CUT {last}:{}:{}", root.object_key, victims[0].key);
                        loop { thread::park(); }
                    } else {
                        fs::remove_file(arm).unwrap();
                        result.unwrap();
                    }
                }
            }
            if cut_mode == "retirement" && control_limit.is_some() && chunk > VICTIMS && !retirement_refused {
                let mut owner = runtime.lock().unwrap();
                if owner.pool().has_raw_online_checkpoint_work() {
                    // This is the same administrative turn used before ublk write
                    // admission, without hiding its specific error behind errno.
                    let before = owner.pool().raw_member_next_records();
                    let root = *owner.dataset_root(DATASET).unwrap();
                    let result = owner.checkpoint_standalone_raw_retirement();
                    assert!(matches!(&result, Err(PoolRuntimeError::Store(tidefs_local_object_store::StoreError::Io { source, .. }))
                        if source.to_string().contains("no longer names the locked pack directory")),
                        "retirement after directory replacement: {result:?}");
                    assert_eq!(owner.pool().raw_member_next_records(), before);
                    assert_eq!(*owner.dataset_root(DATASET).unwrap(), root);
                    for old in &victims {
                        assert!(owner.pool().get_with_current_receipt(DeviceIoClass::Data, old.key).unwrap().is_some());
                    }
                    assert_eq!(disk_sequence(&fd), sequence);
                    fs::remove_dir(&packs).unwrap();
                    fs::rename(&held_packs, &packs).unwrap();
                    File::open(directory).unwrap().sync_all().unwrap();
                    retirement_refused = true;
                    println!("NAMED-PACK-RETIREMENT-REFUSED {last} diskseq={sequence}");
                }
            }
            data.0.fill(chunk as u8);
            let write = fd.write_at(&data.0, chunk * CHUNK).and_then(|written| {
                assert_eq!(written, SIZE);
                fd.sync_data()
            });
            if let Err(error) = write {
                assert_eq!(error.raw_os_error(), Some(libc::ENOSPC), "chunk {chunk}: {error}");
                assert!(control_limit.is_none(), "pack arm filled before proving reuse at {chunk}");
                println!("retained arm: ENOSPC at chunk {chunk}, diskseq {sequence}");
                break;
            }
            last = chunk;
            let owner = runtime.lock().unwrap();
            if chunk <= VICTIMS {
                victims.push(position(&owner, chunk));
            } else if control_limit.is_some() && evidence.is_none() {
                let fresh = position(&owner, chunk);
                if let Some(old) = victims.iter().find(|old| {
                    old.payload_offset < fresh.payload_offset + fresh.payload_len
                        && fresh.payload_offset < old.payload_offset + old.payload_len
                        && owner.pool().absent_data_has_no_raw_retirement(old.key)
                }) {
                    assert!(owner.pool().get_with_current_receipt(DeviceIoClass::Data, old.key).unwrap().is_none());
                    evidence = Some((chunk, *old, fresh.payload_offset));
                }
            }
            if control_limit.is_some_and(|limit| chunk > limit) && evidence.is_some() {
                break;
            }
        }
        if cut_mode == "replaced" {
            assert_eq!(last, VICTIMS);
        } else if let Some(limit) = control_limit {
            assert!(!matches!(cut_mode.as_str(), "retirement" | "retire-custody") || retirement_refused);
            assert!(cut_mode != "detached" || detached_released);
            assert!(!matches!(cut_mode.as_str(), "observation" | "pack-bytes") || (observation_deferred && observation_refused));
            let (chunk, prior, fresh) = evidence.expect("new selected allocation overlaps a retired raw source");
            assert!(last > limit);
            println!("move arm: overlapped raw byte {} with {fresh} at chunk {chunk}; admitted through {last} (control {limit}), diskseq {sequence}", prior.payload_offset);
        } else {
            assert!((VICTIMS + 1..LIMIT).contains(&last), "control must reach real ENOSPC");
        }
        assert_eq!(fd.read_at(&mut actual.0[..4096], 0).unwrap(), 4096);
        assert_eq!(actual.0[..4096], [0xf9; 4096]);
        for chunk in 1..=last {
            assert_eq!(fd.read_at(&mut actual.0, chunk * CHUNK).unwrap(), SIZE);
            assert_eq!(actual.0, [chunk as u8; SIZE], "live device chunk {chunk}");
        }
        assert_eq!(disk_sequence(&fd), sequence, "the original block file still names the published disk");
        if let Some(key) = snapshot_birth {
            let owner = runtime.lock().unwrap();
            let retained = owner.pool().get_with_current_receipt(DeviceIoClass::Data, key).unwrap();
            assert!(retained.is_some_and(|(bytes, _)| bytes == [1; SIZE]), "NAMED-PACK-SNAPSHOT-RAW-LOST {key}");
        }
        if cut {
            let (_, prior, _) = evidence.unwrap();
            let root = runtime.lock().unwrap().dataset_root(DATASET).unwrap().object_key;
            if let Some(key) = snapshot_birth {
                assert_ne!(prior.key, key);
                println!("NAMED-PACK-CUT {last}:{root}:{}:{key}", prior.key);
            } else {
                println!("NAMED-PACK-CUT {last}:{root}:{}", prior.key);
            }
            loop { thread::park(); }
        }
        drop(fd);
        let (ack, result) = mpsc::channel();
        stop_requests.send(ack).unwrap();
        result.recv_timeout(TIMEOUT).expect("stop completion").unwrap();
        let incarnation: UblkDiskIncarnation = server.join().unwrap().expect("close standalone ublk");
        assert_eq!(incarnation.diskseq, sequence);
        assert!(incarnation.slot_retired().unwrap());
        last
    });
    drop(runtime);
    let mut reopened = open(directory, member);
    compare_live(&reopened, last);
    if control_limit.is_some() || cut_mode == "replaced" {
        compare_snapshot(&mut reopened, last, shared_birth);
    }
    last
}

#[test]
#[ignore = "requires isolated root Linux QA, ublk and fs-verity ext4"]
fn selected_local_pack_funds_a_new_write_on_original_named_ublk_fd() {
    assert_eq!(std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(), Ok("1"));
    // A prior aborted experiment can leave an unpublished character slot.
    // Never use or remove it: the normal startup allocates a fresh tagged slot.
    assert!(!fs::read_dir("/sys/block").unwrap().any(|entry| {
        entry.unwrap().file_name().to_string_lossy().starts_with("ublkb")
    }));
    let mount = std::env::var_os("TIDEFS_TEST_NAMED_PACK_MOUNT").expect("mounted fs-verity ext4");
    let mount = Path::new(&mount);
    let persist = mount.join("pack-cut");
    let staged = std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref() == Ok("staged");
    let uncertain = std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref() == Ok("uncertain");
    let selector = std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref() == Ok("selector");
    let retirement = matches!(std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref(), Ok("retirement" | "retire-custody"));
    let observation = matches!(std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref(), Ok("observation" | "pack-bytes" | "pack-publication" | "pack-admission" | "pack-no-space"));
    let detached = std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref() == Ok("detached");
    let inventory = std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref() == Ok("inventory");
    let shared_birth = inventory || std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref() == Ok("snapshot");
    if std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref() == Ok("replaced") {
        let directory = tempfile::tempdir_in(mount).unwrap();
        let member = member(directory.path(), "TIDEFS_TEST_NAMED_PACK_MEMBER");
        run(directory.path(), &member, Some(VICTIMS), false);
        println!("NAMED-PACK-DIRECTORY-REFUSED");
        return;
    }
    let cut = staged || uncertain || selector || retirement || observation || detached || shared_birth || std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref() == Ok("1");
    if let Ok(witness) = std::env::var("TIDEFS_TEST_NAMED_PACK_WITNESS") {
        if inventory {
            let (last, rest) = witness.split_once(':').unwrap();
            let last = last.parse().unwrap();
            let (root, keys) = rest.split_once(':').unwrap();
            let member = member(&persist, "TIDEFS_TEST_NAMED_PACK_MEMBER");
            let mut runtime = open(&persist, &member);
            assert_eq!(runtime.dataset_root(DATASET).unwrap().object_key.to_string(), root);
            assert!((VICTIMS..LIMIT).contains(&last));
            let mut missing = 0;
            assert_eq!(keys.split(',').count(), VICTIMS as usize);
            for (index, text) in keys.split(',').enumerate() {
                let chunk = index + 1;
                assert_eq!(text.len(), 64);
                let key = ObjectKey::from_bytes32(std::array::from_fn(|i| u8::from_str_radix(&text[2*i..2*i+2], 16).unwrap()));
                match runtime.pool().get_with_current_receipt(DeviceIoClass::Data, key).unwrap() {
                    Some((bytes, _)) => assert_eq!(bytes, [chunk as u8; SIZE]),
                    None => {
                        assert_ne!(chunk, 1, "selected snapshot still holds the first payload");
                        assert!(runtime.pool().absent_data_has_no_raw_retirement(key));
                        missing += 1;
                    }
                }
            }
            if std::env::var_os("TIDEFS_TEST_NAMED_PACK_EXPECT_PREDECESSOR").is_some() {
                assert_eq!(missing, 0);
            } else {
                assert!(missing > 0);
            }
            compare_live(&runtime, last);
            compare_snapshot(&mut runtime, last, true);
            println!("NAMED-PACK-INVENTORY-COLD {last}:{root} missing={missing}");
            return;
        }
        let fields: Vec<_> = witness.split(':').collect();
        assert_eq!(fields.len(), if shared_birth { 4 } else { 3 });
        let last = fields[0].parse().unwrap();
        assert!(last <= LIMIT);
        assert_eq!(fields[2].len(), 64);
        let victim = ObjectKey::from_bytes32(std::array::from_fn(|i| u8::from_str_radix(&fields[2][2*i..2*i+2], 16).unwrap()));
        let member = member(&persist, "TIDEFS_TEST_NAMED_PACK_MEMBER");
        let mut runtime = open(&persist, &member);
        assert_eq!(runtime.dataset_root(DATASET).unwrap().object_key.to_string(), fields[1]);
        if staged || uncertain || selector {
            let pack = std::env::var("TIDEFS_TEST_STAGED_PACK").unwrap();
            let key = ObjectKey::from_bytes32(std::array::from_fn(|i| u8::from_str_radix(&pack[2*i..2*i+2], 16).unwrap()));
            let (raw, receipt) = runtime.pool().get_with_current_receipt(DeviceIoClass::Data, victim).unwrap().unwrap();
            assert_eq!(raw, [1; SIZE]);
            let packs = persist.join("packs");
            let pack = if staged { packs.join(pack) } else { packs.join(".selected").join(pack) };
            if staged {
                assert_eq!(fs::read(&pack).unwrap(), raw);
            } else {
                assert_eq!(runtime.pool().read_named_pack_allocation(key, 0, 16, receipt.payload_digest).unwrap(), raw);
            }
            let withheld = pack.with_extension("withheld");
            fs::rename(&pack, &withheld).unwrap();
            if staged || (selector && std::env::var_os("TIDEFS_TEST_NAMED_PACK_EXPECT_PREDECESSOR").is_some()) {
                // The selected predecessor does not depend on the pack.
                compare_live(&runtime, last);
            } else {
                // The selected successor must not fall back to still-present raw bytes.
                assert!(runtime.open_volume("vol").unwrap().read_blocks(&runtime, CHUNK / 4096, 16).is_err());
            }
            fs::rename(&withheld, &pack).unwrap();
            compare_live(&runtime, last);
        } else {
            assert!(runtime.pool().get_with_current_receipt(DeviceIoClass::Data, victim).unwrap().is_none());
            assert!(runtime.pool().absent_data_has_no_raw_retirement(victim));
            compare_live(&runtime, last);
        }
        if shared_birth {
            assert_eq!(fields[3].len(), 64);
            let held = ObjectKey::from_bytes32(std::array::from_fn(|i| u8::from_str_radix(&fields[3][2*i..2*i+2], 16).unwrap()));
            assert_ne!(held, victim);
            assert_eq!(runtime.pool().get_with_current_receipt(DeviceIoClass::Data, held).unwrap().unwrap().0, [1; SIZE]);
        }
        compare_snapshot(&mut runtime, last, shared_birth);
        println!("NAMED-PACK-COLD {witness}");
    } else {
        let control_directory = tempfile::tempdir_in(mount).unwrap();
        let control_member = member(control_directory.path(), "TIDEFS_TEST_NAMED_PACK_CONTROL_MEMBER");
        let control = run(control_directory.path(), &control_member, None, false);
        if cut {
            fs::create_dir(&persist).unwrap();
            let pack_member = member(&persist, "TIDEFS_TEST_NAMED_PACK_MEMBER");
            run(&persist, &pack_member, Some(control), true);
        } else {
            let directory = tempfile::tempdir_in(mount).unwrap();
            let pack_member = member(directory.path(), "TIDEFS_TEST_NAMED_PACK_MEMBER");
            run(directory.path(), &pack_member, Some(control), false);
        }
    }
}

#[test]
#[ignore = "requires two disposable Linux block devices, native VFS and fs-verity ext4"]
fn native_owner_refuses_selected_named_pack_root() {
    use std::process::Command;

    let mount = std::env::var_os("TIDEFS_TEST_NAMED_PACK_MOUNT").expect("fs-verity mount");
    let cli = std::env::var_os("TIDEFS_TEST_NATIVE_PACK_CLI").expect("installed tidefsctl");
    let raw = member(Path::new("/dev/null"), "TIDEFS_TEST_NAMED_PACK_CONTROL_MEMBER");
    let packed = member(Path::new("/dev/null"), "TIDEFS_TEST_NAMED_PACK_MEMBER");
    assert_ne!(raw, packed);
    for (device, configure_pack) in [(&raw, false), (&packed, true)] {
        assert!(device.metadata().unwrap().file_type().is_block_device());
        // Use the ordinary creator's exported labels. The low-level Store
        // bootstrap does not write the geometry used by native import.
        let create = Command::new(&cli)
            .args(["pool", "create", "trial", "--no-mount", "--devices"])
            .arg(device)
            .output().unwrap();
        assert!(create.status.success(), "{create:?}");
        let metadata = tempfile::tempdir_in(&mount).unwrap();
        let packs = tempfile::tempdir_in(&mount).unwrap();
        fs::set_permissions(packs.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let old = [0x21; 4096];
        let live = [0x4e; 4096];
        {
            let mut owner = open(metadata.path(), device);
            owner.create_volume(
                "vol", DATASET, 8 * CHUNK, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local,
            ).unwrap();
            let mut writer = owner.open_volume("vol").unwrap();
            writer.write_blocks(&owner, 0, &old).unwrap();
            writer.flush(&mut owner).unwrap();
            drop(writer);
            owner.create_volume_snapshot("vol@first").unwrap();
            if configure_pack {
                owner.configure_named_pack_directory(packs.path()).unwrap();
            }
            let mut writer = owner.open_volume("vol").unwrap();
            writer.write_blocks(&owner, 0, &live).unwrap();
            writer.flush(&mut owner).unwrap();
            if configure_pack {
                assert!(writer.move_named_pack(&mut owner, 0).unwrap());
            }
        }
        let media_digest = || {
            let output = Command::new("/bin/busybox").arg("sha256sum").arg(device).output().unwrap();
            assert!(output.status.success(), "{:?}", output);
            output.stdout
        };
        let before = media_digest();
        let mut unexpected_accept = false;
        for mode in ["--read-only", "--range-writes"] {
            let result = Command::new(&cli)
                .args(["pool", "import", "trial", "--owner", "kernel", "--no-mount", mode, "--devices"])
                .arg(device).output().unwrap();
            if result.status.success() {
                let export = Command::new(&cli)
                    .args(["pool", "export", "trial", "--owner", "kernel"]).output().unwrap();
                assert!(export.status.success(), "{:?}", export);
                if configure_pack {
                    println!("NATIVE-PACK-SHOULD-REFUSE {mode}");
                    unexpected_accept = true;
                }
            } else {
                assert!(
                    configure_pack && String::from_utf8_lossy(&result.stderr).contains("Structure needs cleaning"),
                    "{mode}: {result:?}",
                );
                println!("NATIVE-PACK-REFUSED {mode}");
            }
        }
        assert_eq!(media_digest(), before, "headless import changed the member");
        assert!(!unexpected_accept, "native import accepted a pack-backed root");
        let mut reopened = open(metadata.path(), device);
        assert_eq!(reopened.open_volume("vol").unwrap().read_blocks(&reopened, 0, 1).unwrap(), live);
        reopened.create_volume_clone("captured", "vol@first").unwrap();
        assert_eq!(reopened.open_volume("captured").unwrap().read_blocks(&reopened, 0, 1).unwrap(), old);
    }
    println!("NATIVE-PACK-REFUSAL-PRESERVED-EXACT");
}
