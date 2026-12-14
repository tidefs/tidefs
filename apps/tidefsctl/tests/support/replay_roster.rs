// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

use std::fs::File;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use tidefs_pool_import::create::{PoolCreateConfig, PoolCreator, RedundancyPolicy};
use tidefs_types_pool_label_core::{
    decode_device_layout_v1_bytes, decode_label, encode_label_with_all_extensions,
    seal_label_with_all_extensions, POOL_LABEL_SIZE, POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE,
    POOL_LABEL_TOPOLOGY_ROSTER_V1_MIN_WIRE_SIZE, POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET,
    POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE,
};

pub(super) const CAPACITY: u64 = 32 << 20;
pub(super) const AMBIGUOUS: &str = "pool topology contains ambiguous placement replay IDs";

pub(super) struct FixturePool {
    pub(super) name: String,
    pub(super) uuid: [u8; 16],
}

impl FixturePool {
    fn new() -> Self {
        // CLI claims use the UUID; name-only cleanup also needs a private name.
        let mut uuid = [0; 16];
        File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut uuid)
            .unwrap();
        Self {
            name: format!("replay-roster-{}", uuid_hex(&uuid)),
            uuid,
        }
    }
}

pub(super) fn uuid_hex(uuid: &[u8; 16]) -> String {
    uuid.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn digest(path: &Path) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    let mut file = File::open(path).unwrap();
    let mut buffer = [0; 65536];
    loop {
        let n = file.read(&mut buffer).unwrap();
        if n == 0 {
            return hash.finalize();
        }
        hash.update(&buffer[..n]);
    }
}

pub(super) fn fixture(dir: &Path, colliding: bool) -> ([PathBuf; 2], [[u8; 16]; 2], FixturePool) {
    let pool = FixturePool::new();
    let config = PoolCreateConfig {
        pool_name: pool.name.clone(),
        pool_guid: Some(pool.uuid),
        redundancy: RedundancyPolicy::replicated(1),
        encryption_key: None,
        clustered: false,
    };
    let members = [0, 1].map(|i| {
        let path = dir.join(format!("member-{i}"));
        File::create(&path).unwrap().set_len(CAPACITY).unwrap();
        path
    });
    let first = [38; 16];
    let mut second = first;
    second[if colliding { 15 } else { 0 }] ^= 1;
    let guids = [first, second];
    // Format each empty Store independently, then install one durable roster.
    // No production create path needs to admit two colliding GUIDs.
    for (index, path) in members.iter().enumerate() {
        let singleton = std::slice::from_ref(path);
        PoolCreator::create_pool(singleton, &config).unwrap();
        let mut raw = [0; POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE];
        File::open(path).unwrap().read_exact(&mut raw).unwrap();
        let layout = decode_device_layout_v1_bytes(&raw).unwrap().unwrap();
        let mut label = decode_label(&raw).unwrap();
        label.device_guid = guids[index];
        let label = seal_label_with_all_extensions(label, Some(&layout), None, None).unwrap();
        encode_label_with_all_extensions(&label, Some(&layout), None, None, &mut raw).unwrap();
        // A label-only creation cut can choose an exact test GUID without
        // changing an initialized Store header or fabricating its checksum.
        let file = File::create(path).unwrap();
        file.set_len(CAPACITY).unwrap();
        file.write_all_at(&raw, 0).unwrap();
        file.sync_all().unwrap();
        let created = PoolCreator::create_pool(singleton, &config).unwrap();
        assert_eq!(created.device_guids.as_slice(), &guids[index..=index]);

        let file = File::options().read(true).write(true).open(path).unwrap();
        let mut raw = [0; POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_MIN_WIRE_SIZE
            + POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE];
        file.read_exact_at(&mut raw, 0).unwrap();
        let layout = decode_device_layout_v1_bytes(&raw).unwrap().unwrap();
        let mut label = decode_label(&raw).unwrap();
        label.device_index = index as u32;
        label.device_count = guids.len() as u32;
        label.topology_generation = 1;
        let label =
            seal_label_with_all_extensions(label, Some(&layout), Some(&guids), None).unwrap();
        encode_label_with_all_extensions(&label, Some(&layout), Some(&guids), None, &mut raw)
            .unwrap();
        file.write_all_at(&raw, 0).unwrap();
        file.write_all_at(&raw, CAPACITY - POOL_LABEL_SIZE as u64)
            .unwrap();
        file.sync_all().unwrap();
    }
    (members, guids, pool)
}
