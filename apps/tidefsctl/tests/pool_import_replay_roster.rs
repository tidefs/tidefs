// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

// Keep direct import custody in a process with no parallel CLI subprocess
// launches. A child can inherit the lock until exec, even with CLOEXEC.
#[path = "support/replay_roster.rs"]
mod replay_roster;

use replay_roster::{digest, fixture, AMBIGUOUS};
use std::fs;
use tidefs_local_object_store::{pool::AdmittedPoolOpen, LocalObjectStore, StoreOptions};
use tidefs_pool_import::{
    pool_import_owned, pool_import_owned_for_carrier, pool_import_owned_for_filesystem_mount,
};

#[test]
fn writable_local_import_uses_one_to_one_replay_keys() {
    for colliding in [true, false] {
        let work = tempfile::tempdir().unwrap();
        let (members, guids, pool) = fixture(work.path(), colliding);
        let metadata = work.path().join("metadata");
        fs::create_dir(&metadata).unwrap();
        let locks = work.path().join("locks");
        let options = StoreOptions::default();
        for paths in [members.clone(), [members[1].clone(), members[0].clone()]] {
            let before = members.each_ref().map(|p| digest(p));
            let mut mount = pool_import_owned_for_filesystem_mount(&paths, &locks, false, None).unwrap();
            drop(
                mount
                    .open_mounted_pool(&metadata, &options, AdmittedPoolOpen::MountAccessProbe)
                    .unwrap(),
            );
            let result = mount.open_mounted_pool(&metadata, &options, AdmittedPoolOpen::Writable);
            if colliding {
                assert!(matches!(result, Err(error) if error.to_string().contains(AMBIGUOUS)));
                assert_eq!(members.each_ref().map(|p| digest(p)), before);
            } else {
                drop(result.unwrap());
            }
            mount.export().unwrap();

            let before = members.each_ref().map(|p| digest(p));
            let mut owner = pool_import_owned_for_carrier(&paths, &locks, pool.uuid, &pool.name, None).unwrap();
            drop(
                owner
                    .open_fixed_roster_pool(&metadata, &options, AdmittedPoolOpen::VolumeProbe)
                    .unwrap(),
            );
            let result =
                owner.open_fixed_roster_pool(&metadata, &options, AdmittedPoolOpen::Writable);
            if colliding {
                assert!(matches!(result, Err(error) if error.to_string().contains(AMBIGUOUS)));
                assert_eq!(members.each_ref().map(|p| digest(p)), before);
            } else {
                drop(result.unwrap());
                owner.activate_admitted_labels().unwrap();
            }
            owner.export().unwrap();
        }
        if colliding {
            let before = members.each_ref().map(|p| digest(p));
            pool_import_owned(&members, &locks, true, None)
                .unwrap()
                .export()
                .unwrap();
            let mut owner = pool_import_owned_for_filesystem_mount(&members, &locks, true, None).unwrap();
            drop(
                owner
                    .open_mounted_pool(&metadata, &options, AdmittedPoolOpen::ReadOnly)
                    .unwrap(),
            );
            owner.export().unwrap();
            for (index, member) in members.iter().enumerate() {
                LocalObjectStore::open_block_device_read_only_existing(
                    member,
                    options.clone(),
                    pool.uuid,
                    guids[index],
                )
                .unwrap();
                assert!(LocalObjectStore::open_block_device_read_only_existing(
                    member,
                    options.clone(),
                    pool.uuid,
                    guids[1 - index],
                )
                .is_err());
            }
            assert_eq!(members.each_ref().map(|p| digest(p)), before);
        }
    }
}
