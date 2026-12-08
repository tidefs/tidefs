// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::fs;

use tidefs_durability_layout::FailureDomainLevel;
use tidefs_local_object_store::{
    DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass, DeviceKind, ObjectKey,
    Pool, PoolConfig, PoolProperties, PoolRedundancyPolicy, StoreError, StoreOptions,
};

fn assert_invalid_options_reason_contains(result: Result<Pool, StoreError>, expected: &str) {
    match result {
        Err(StoreError::InvalidOptions { reason }) => assert_eq!(reason, expected),
        Err(error) => panic!("expected invalid options, got {error}"),
        Ok(_) => panic!("unsupported policy opened a write-capable Pool"),
    }
}

#[test]
fn local_domain_admission_refuses_without_mutating_members() {
    let root = tempfile::tempdir().unwrap();
    let config = PoolConfig {
        name: "local-domain-admission".into(),
        root_path: root.path().join("metadata"),
        devices: (0..2)
            .map(|index| {
                let path = root.path().join(format!("member{index}.img"));
                fs::File::create(&path).unwrap().set_len(2 << 20).unwrap();
                DeviceConfig {
                    media_class: Default::default(),
                    path: path.clone(),
                    backing: DeviceBacking::RegularFileDev,
                    class: DeviceClass::Data,
                    kind: DeviceKind::Block { path },
                    encryption: None,
                    compression: None,
                }
            })
            .collect(),
    };
    let options = StoreOptions::test_fast();
    let properties = PoolProperties {
        redundancy_policy: PoolRedundancyPolicy::replicated(2),
        ..PoolProperties::default()
    };
    let unsupported = [
        FailureDomainLevel::Node,
        FailureDomainLevel::Rack,
        FailureDomainLevel::Datacenter,
    ];
    let snapshot = || -> Vec<[u8; 32]> {
        config
            .devices
            .iter()
            .map(|member| *blake3::hash(&fs::read(&member.path).unwrap()).as_bytes())
            .collect()
    };
    let requested = |level| PoolProperties {
        failure_domain_level: level,
        ..properties.clone()
    };
    let reason = "local Pool placement supports only device failure domains";
    let empty = snapshot();
    for level in unsupported {
        assert_invalid_options_reason_contains(
            Pool::create(config.clone(), requested(level), &options),
            reason,
        );
    }
    assert!(!config.root_path.exists());
    assert_eq!(snapshot(), empty);

    let key = ObjectKey::from_name(b"local-domain-admission");
    let bytes = b"device-level placement keeps its original bytes";
    let mut writer = Pool::create(config.clone(), properties.clone(), &options).unwrap();
    writer.put(IoClass::Data, key, bytes).unwrap();
    writer.sync_all().unwrap();
    drop(writer);
    let populated = snapshot();
    for level in unsupported {
        assert_invalid_options_reason_contains(
            Pool::open(config.clone(), requested(level), &options),
            reason,
        );
        assert_invalid_options_reason_contains(
            Pool::open_missing_member_rebuild_existing(config.clone(), requested(level), &options),
            reason,
        );
        let reader = Pool::open_read_only_existing(config.clone(), requested(level), &options)
            .expect("a read-only view does not authorize placement");
        assert_eq!(
            reader.get(IoClass::Data, key).unwrap().as_deref(),
            Some(bytes.as_slice()),
        );
        assert_eq!(
            reader
                .placement_receipt_for_key(IoClass::Data, key)
                .unwrap()
                .unwrap()
                .failure_domain_level,
            FailureDomainLevel::Device,
        );
    }
    assert_eq!(snapshot(), populated);
}
