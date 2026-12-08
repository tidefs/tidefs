// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::fs;
use std::path::{Path, PathBuf};

use tidefs_local_object_store::{
    DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass, DeviceKind, ObjectKey,
    Pool, PoolConfig, PoolProperties, PoolRedundancyPolicy, StoreError, StoreOptions,
};

fn config(root: &Path, paths: [PathBuf; 3]) -> PoolConfig {
    PoolConfig {
        name: "raw-create-identity".into(),
        root_path: root.join("metadata"),
        devices: paths
            .into_iter()
            .map(|path| DeviceConfig {
                media_class: Default::default(),
                path: path.clone(),
                backing: DeviceBacking::RegularFileDev,
                class: DeviceClass::Data,
                kind: DeviceKind::Block { path },
                encryption: None,
                compression: None,
            })
            .collect(),
    }
}

#[test]
fn raw_create_identity_refuses_alias_before_initializing_any_member() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let [a, b, c] = ["a.img", "b.img", "c.img"].map(|name| root.join(name));
    for path in [&a, &b, &c] {
        fs::File::create(path).unwrap().set_len(2 << 20).unwrap();
    }
    let link = root.join("hard-link.img");
    fs::hard_link(&a, &link).unwrap();
    let options = StoreOptions::test_fast();
    let properties = PoolProperties {
        redundancy_policy: PoolRedundancyPolicy::replicated(3),
        ..PoolProperties::default()
    };
    let snapshot = || [&a, &b].map(|path| blake3::hash(&fs::read(path).unwrap()));
    let blank = snapshot();
    for alias in [link, a.clone()] {
        let candidate = config(root, [a.clone(), b.clone(), alias]);
        let result = Pool::create(candidate.clone(), properties.clone(), &options);
        assert_eq!(snapshot(), blank, "aliased create changed raw member bytes");
        assert!(!candidate.root_path.exists());
        match result {
            Err(StoreError::InvalidOptions { reason }) => assert_eq!(
                reason,
                "raw Pool creation members must have distinct backing identities",
            ),
            Err(error) => panic!("expected backing-identity refusal, got {error}"),
            Ok(_) => panic!("aliased members created a Pool"),
        }
    }

    let independent = config(root, [a, b, c]);
    let key = ObjectKey::from_name(b"raw-create-identity");
    let bytes = b"distinct raw identities reopen the original bytes";
    let mut writer = Pool::create(independent.clone(), properties.clone(), &options).unwrap();
    writer.put(IoClass::Data, key, bytes).unwrap();
    writer.sync_all().unwrap();
    drop(writer);
    let reader = Pool::open_read_only_existing(independent, properties, &options).unwrap();
    assert_eq!(
        reader.get(IoClass::Data, key).unwrap().as_deref(),
        Some(bytes.as_slice()),
    );
}
