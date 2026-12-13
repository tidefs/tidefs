// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Before the placement cutover, reject unbound text at the owner, not just the CLI.
//! See validation/local-dataset-identity for the separate installed CLI check.

use std::fs::File;
use std::path::PathBuf;
use std::process::ExitCode;
use tidefs_dataset_lifecycle::{CatalogError, DatasetFlags, DatasetId, SyncGuarantee};
use tidefs_dataset_properties::{access_readonly_property_key, PropertyKey, PropertyValue};
use tidefs_local_filesystem::{
    FileSystemError, LocalFileSystem, RecoveryPolicy, RootAuthenticationKey,
};
use tidefs_local_object_store::{
    DeviceIoClass, PlacementReceipt, PoolRedundancyPolicy, StoreOptions,
};
use tidefs_pool_runtime::{DatasetRootKind, PoolVolume};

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

fn root_receipt(
    fs: &LocalFileSystem,
    name: &str,
    id: DatasetId,
    volume: bool,
    copies: u8,
) -> Result<PlacementReceipt, Box<dyn std::error::Error>> {
    assert_eq!(fs.dataset_catalog().lookup(name), Ok(id));
    let owner = fs.pool_runtime();
    let root = owner.dataset_root(id).unwrap();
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
    assert_eq!(receipt.policy, PoolRedundancyPolicy::Replicated { copies });
    assert_eq!(receipt.targets.len(), usize::from(copies));
    Ok(receipt)
}

// Return the value to expect on reopen, even when the owner wrongly accepts it.
fn check_edit(
    fs: &mut LocalFileSystem,
    members: &[PathBuf],
    name: &str,
    value: &str,
) -> Result<Option<PropertyValue>, Box<dyn std::error::Error>> {
    let key = PropertyKey::new("layout.placement");
    let value = PropertyValue::String(value.to_owned());
    let mut props = fs.dataset_catalog().get_properties(name).unwrap();
    assert!(props.get(&key).is_none());
    props.set_local(key.clone(), value.clone());

    let committed = fs.pool_runtime().committed_dataset_catalog();
    let catalog = committed.snapshot().unwrap().encode();
    let generation = fs.pool_runtime().generation();
    let capacity = fs.pool_runtime().physical_capacity()?;
    let before = member_hashes(members)?;
    let staged = fs.dataset_catalog_mut()?.set_properties(name, &props);
    assert_eq!(committed.snapshot().unwrap().encode(), catalog, "{name}");
    assert_eq!(fs.pool_runtime().generation(), generation, "{name}");
    assert_eq!(member_hashes(members)?, before, "{name}");

    let refusal = match staged {
        Err(error) => error.to_string(),
        Ok(()) => match fs.persist_dataset_catalog() {
            Ok(()) => {
                assert!(fs.pool_runtime().generation() > generation, "{name}");
                let selected = committed.snapshot().unwrap();
                let props = selected.get_properties(name).unwrap();
                assert_eq!(props.get_local(&key), Some(&value), "{name}");
                return Ok(Some(value));
            }
            Err(error @ FileSystemError::Unsupported { .. }) => error.to_string(),
            Err(error) => return Err(error.into()),
        },
    };
    if !refusal.starts_with("unsupported ") || !refusal.contains("layout.placement") {
        return Err(format!("{name}: unexpected refusal: {refusal}").into());
    }
    // Do not discard the candidate here: a later publication must not inherit it.
    assert_eq!(fs.dataset_catalog().encode(), catalog, "{name}");
    assert_eq!(committed.snapshot().unwrap().encode(), catalog, "{name}");
    assert_eq!(member_hashes(members)?, before, "{name}");
    assert_eq!(fs.pool_runtime().generation(), generation, "{name}");
    assert_eq!(fs.pool_runtime().physical_capacity()?, capacity, "{name}");
    assert!(!fs.pool_runtime().publication_requires_reopen());
    Ok(None)
}

// Even a byte-identical catalog candidate blocks a dirty volume flush.
// Probe before another publication can consume it. Keep each page for reopen.
fn flush_and_hold_next(
    fs: &mut LocalFileSystem,
    held: &mut PoolVolume,
    next: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let id = held.dataset_id();
    let root = *fs.pool_runtime().dataset_root(id).unwrap();
    fs.flush_pool_volume(held)?;
    assert_ne!(*fs.pool_runtime().dataset_root(id).unwrap(), root);
    let page = [u8::try_from(next)?; 4096];
    fs.write_pool_volume_blocks(held, u64::try_from(next)?, &page)?;
    Ok(())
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
            flush_and_hold_next(&mut fs, &mut held, outcomes.len())?;
        }
    }

    let mut edits = Vec::new();
    let mut accepted = 0;
    for (name, volume, value) in [
        ("edit-fs-single", false, "single"),
        ("edit-fs-mirror", false, "replicated=2"),
        ("edit-vol-single", true, "single"),
        ("edit-vol-mirror", true, "replicated=2"),
    ] {
        let id = DatasetId::from_bytes([0x61 + u8::try_from(edits.len())?; 16]);
        if volume {
            fs.create_volume_dataset(name, id, 1 << 20, vec![], flags, sync)?;
        } else {
            fs.create_filesystem_dataset(name, id, vec![], flags, sync)?;
        }
        let receipt = root_receipt(&fs, name, id, volume, copies)?;
        let root = *fs.pool_runtime().dataset_root(id).unwrap();
        let expected = check_edit(&mut fs, &members, name, value)?;
        if expected.is_some() {
            eprintln!("copies={copies} {name}: published unbound placement edit");
            accepted += 1;
        }
        edits.push((name, id, root, receipt, expected));
        flush_and_hold_next(&mut fs, &mut held, outcomes.len() + edits.len())?;
    }
    // A valid edit on another row must still publish, with no caller cleanup.
    let readonly = access_readonly_property_key();
    let mut props = fs.dataset_catalog().get_properties("fs-omitted").unwrap();
    assert!(props.get(&readonly).is_none());
    props.set_local(readonly.clone(), PropertyValue::Bool(true));
    fs.dataset_catalog_mut()?
        .set_properties("fs-omitted", &props)
        .unwrap();
    fs.persist_dataset_catalog()?;
    let committed = fs.pool_runtime().committed_dataset_catalog();
    let control = committed
        .snapshot()
        .unwrap()
        .get_properties("fs-omitted")
        .unwrap();
    assert_eq!(
        control.get_local(&readonly),
        Some(&PropertyValue::Bool(true))
    );
    fs.flush_pool_volume(&mut held)?;
    drop(held);
    fs.close_mounted()?;
    drop(fs);

    let mut fs = open()?;
    let pages = 1 + outcomes.len() + edits.len();
    for (name, id, volume, root) in outcomes {
        let owner = fs.pool_runtime();
        assert_eq!(owner.dataset_root(id), root.as_ref(), "{name}");
        if root.is_none() {
            assert_eq!(
                fs.dataset_catalog().lookup(&name),
                Err(CatalogError::NotFound)
            );
            continue;
        }
        root_receipt(&fs, &name, id, volume, copies)?;
    }
    let control = fs.dataset_catalog().get_properties("fs-omitted").unwrap();
    assert_eq!(
        control.get_local(&readonly),
        Some(&PropertyValue::Bool(true))
    );
    let key = PropertyKey::new("layout.placement");
    for (name, id, root, receipt, expected) in edits {
        assert_eq!(fs.dataset_catalog().lookup(name), Ok(id));
        let props = fs.dataset_catalog().get_properties(name).unwrap();
        assert_eq!(props.get_local(&key), expected.as_ref(), "{name}");
        let owner = fs.pool_runtime();
        assert_eq!(owner.dataset_root(id), Some(&root), "{name}");
        let actual = owner
            .pool()
            .placement_receipt_for_key(DeviceIoClass::Metadata, root.object_key)?;
        assert_eq!(actual, Some(receipt), "{name}");
    }
    let held = fs.open_pool_volume("held")?;
    let bytes = fs.read_pool_volume_blocks(&held, 0, 256)?;
    assert_eq!(bytes.len(), 1 << 20);
    assert_eq!(&bytes[..4096], &[0x5a; 4096]);
    for i in 1..pages {
        assert_eq!(&bytes[i * 4096..][..4096], &[u8::try_from(i)?; 4096]);
    }
    assert!(bytes[pages * 4096..].iter().all(|&b| b == 0));
    drop(held);
    fs.close_mounted()?;
    println!("copies={copies}: reopen verified, unexpected creates={failures}");
    println!("copies={copies}: reopen verified, unexpected edits={accepted}");
    Ok(failures + accepted)
}

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let failures = check(1)? + check(2)?;
    Ok(if failures == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
