// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tidefs_dataset_catalog::{DatasetFlags, DatasetId, SyncGuarantee};
use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
use tidefs_pool_log::Domain;
use tidefs_pool_runtime::PoolRuntime;

pub(super) fn owner(dir: &Path, file: &Path) -> PoolRuntime {
    open_member(dir, file, false).unwrap()
}

pub(super) fn open_member(dir: &Path, file: &Path, read_only: bool) -> std::io::Result<PoolRuntime> {
    let open = if read_only {
        PoolRuntime::open_block_devices_read_only
    } else {
        PoolRuntime::open_block_devices
    };
    open(
        dir,
        &[file.to_owned()],
        "tank",
        PoolRedundancyPolicy::default(),
        &StoreOptions::default(),
    )
    .map_err(std::io::Error::other)
}

// Keep unused space in the regular-file members sparse, as on a fresh device.
pub(super) fn copy_member(src: &Path, dst: &Path) {
    let mut input = fs::File::open(src).unwrap();
    let mut output = fs::File::create(dst).unwrap();
    let len = input.metadata().unwrap().len();
    output.set_len(len).unwrap();
    let mut chunk = [0; 65536];
    for at in (0..len).step_by(chunk.len()) {
        let n = (len - at).min(chunk.len() as u64) as usize;
        input.read_exact(&mut chunk[..n]).unwrap();
        if chunk[..n].iter().any(|&v| v != 0) {
            output.seek(SeekFrom::Start(at)).unwrap();
            output.write_all(&chunk[..n]).unwrap();
        }
    }
    output.sync_all().unwrap();
}

pub(super) fn seed(dir: &Path, dataset: [u8; 16]) -> (Domain, PathBuf) {
    let id = DatasetId::from_bytes(dataset);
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
    let (root, geometry) = pool.verified_cluster_seed("vol").unwrap();
    (
        Domain {
            pool: pool.pool().pool_guid(),
            dataset: *root.dataset_id.as_bytes(),
            root: root.digest,
            filesystem: false,
            volume_bytes: geometry.capacity_bytes,
            peer_cache_slots: None,
            peer_disk_slots: None,
            disk_surrender: false,
        },
        seed,
    )
}
