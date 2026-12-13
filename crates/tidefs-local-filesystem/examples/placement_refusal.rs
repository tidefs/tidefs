// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Before the placement cutover, reject unbound text at the owner, not just the CLI.
//! See validation/local-dataset-identity for the separate installed CLI check.

use std::fs::File;
use std::path::PathBuf;
use std::process::ExitCode;
use tidefs_dataset_lifecycle::{CatalogError, DatasetFlags, DatasetId, SyncGuarantee};
use tidefs_local_filesystem::{
    FileSystemError, LocalFileSystem, RecoveryPolicy, RootAuthenticationKey,
};
use tidefs_local_object_store::{DeviceIoClass, PoolRedundancyPolicy, StoreOptions};
use tidefs_pool_runtime::DatasetRootKind;

const INPUTS: [(&str, &str); 6] = [
    ("omitted", ""),
    ("single", "layout.placement=single\n"),
    ("mirror", "layout.placement=replicated=2\n"),
    (
        "duplicate",
        "layout.placement=replicated=2\nlayout.placement=single\n",
    ),
    ("bare", "layout.placement\n"),
    ("empty", "layout.placement=\n"),
];

fn member_hashes(paths: &[PathBuf]) -> std::io::Result<Vec<blake3::Hash>> {
    paths
        .iter()
        .map(|path| {
            let mut hasher = blake3::Hasher::new();
            hasher.update_reader(File::open(path)?)?;
            Ok(hasher.finalize())
        })
        .collect()
}

fn check(copies: u8) -> Result<usize, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let mut members = Vec::new();
    for i in 0..copies {
        let path = dir.path().join(format!("member-{i}"));
        File::create_new(&path)?.set_len(64 << 20)?;
        members.push(path);
    }
    let policy = PoolRedundancyPolicy::Replicated { copies };
    let open = || {
        LocalFileSystem::open_with_block_devices_and_recovery_policy(
            dir.path().join("meta"),
            &members,
            "tidefs",
            policy,
            StoreOptions::default(),
            RootAuthenticationKey::demo_key(),
            RecoveryPolicy::default(),
        )
    };
    let mut fs = open()?;
    let flags = DatasetFlags::NONE;
    let sync = SyncGuarantee::Local;
    // Keep an unrelated write outstanding. A rejection must not spend its grant.
    fs.create_volume_dataset(
        "held",
        DatasetId::from_bytes([0x33; 16]),
        1 << 20,
        vec![],
        flags,
        sync,
    )?;
    let mut held = fs.open_pool_volume("held")?;
    let free = fs.pool_runtime().physical_capacity()?.available_bytes;
    fs.write_pool_volume_blocks(&mut held, 0, &[0x5a; 4096])?;
    assert!(fs.pool_runtime().physical_capacity()?.available_bytes < free);

    let mut outcomes = Vec::new();
    let mut failures = 0;
    for (label, text) in INPUTS {
        for volume in [false, true] {
            let prefix = if volume { "vol" } else { "fs" };
            let name = format!("{prefix}-{label}");
            // Distinct even after a refusal, so every ID can be checked on reopen.
            let id = DatasetId::from_bytes([0x41 + u8::try_from(outcomes.len())?; 16]);
            let generation = fs.pool_runtime().generation();
            let capacity = fs.pool_runtime().physical_capacity()?;
            let before = member_hashes(&members)?;
            let props = text.as_bytes().to_vec();
            let result = if volume {
                fs.create_volume_dataset(&name, id, 1 << 20, props, flags, sync)
                    .map(|_| ())
            } else {
                fs.create_filesystem_dataset(&name, id, props, flags, sync)
                    .map(|_| ())
            };
            let owner = fs.pool_runtime();
            let root = owner.dataset_root(id).copied();
            match result {
                Ok(()) => {
                    assert_eq!(fs.dataset_catalog().lookup(&name), Ok(id));
                    assert!(owner.generation() > generation && root.is_some());
                    if !text.is_empty() {
                        eprintln!("copies={copies} {name}: accepted unbound placement");
                        failures += 1;
                    }
                }
                Err(error) => {
                    assert_eq!(member_hashes(&members)?, before, "{name}: {error}");
                    assert_eq!(owner.generation(), generation, "{name}: {error}");
                    assert_eq!(owner.physical_capacity()?, capacity, "{name}: {error}");
                    assert_eq!(
                        fs.dataset_catalog().lookup(&name),
                        Err(CatalogError::NotFound)
                    );
                    assert!(root.is_none() && !owner.publication_requires_reopen());
                    if text.is_empty()
                        || !matches!(error, FileSystemError::Unsupported { .. })
                        || !error.to_string().contains("layout.placement")
                    {
                        return Err(format!("{name}: unexpected refusal: {error}").into());
                    }
                }
            }
            outcomes.push((name, id, volume, root));
        }
    }
    fs.flush_pool_volume(&mut held)?;
    drop(held);
    fs.close_mounted()?;
    drop(fs);

    let mut fs = open()?;
    for (name, id, volume, root) in outcomes {
        let owner = fs.pool_runtime();
        assert_eq!(owner.dataset_root(id), root.as_ref(), "{name}");
        let Some(root) = root else {
            assert_eq!(
                fs.dataset_catalog().lookup(&name),
                Err(CatalogError::NotFound)
            );
            continue;
        };
        assert_eq!(fs.dataset_catalog().lookup(&name), Ok(id));
        assert_eq!(root.dataset_id, id);
        assert_eq!(
            root.kind,
            if volume {
                DatasetRootKind::Volume
            } else {
                DatasetRootKind::Filesystem
            }
        );
        let receipt = owner
            .pool()
            .placement_receipt_for_key(DeviceIoClass::Metadata, root.object_key)?
            .ok_or_else(|| format!("{name}: missing root receipt"))?;
        assert_eq!(receipt.object_key, root.object_key);
        assert_eq!(receipt.policy, policy);
        assert_eq!(receipt.targets.len(), usize::from(copies));
    }
    let held = fs.open_pool_volume("held")?;
    assert_eq!(fs.read_pool_volume_blocks(&held, 0, 1)?, [0x5a; 4096]);
    drop(held);
    fs.close_mounted()?;
    println!("copies={copies}: reopen verified, unexpected creates={failures}");
    Ok(failures)
}

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let failures = check(1)? + check(2)?;
    Ok(if failures == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
