// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One unprivileged process per MAC, each with a private test Pool.
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;
use tidefs_card_peer::{
    link::Link,
    named::{Geometry, Target},
    Grant,
};
use tidefs_dataset_lifecycle::{DatasetFlags, SyncGuarantee};
use tidefs_dataset_properties::PropertySet;
use tidefs_local_filesystem::{create_filesystem_dataset_in_pool_runtime, RootAuthenticationKey};
use tidefs_local_object_store::{pool::AdmittedPoolOpen, StoreOptions};
use tidefs_pool_import::{
    create::{PoolCreateConfig, PoolCreator, RedundancyPolicy},
    pool_import_owned_for_fixed_roster, PoolImportOwner,
};
use tidefs_pool_runtime::PoolRuntime;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CAPACITY: u64 = 128 * 1024;

fn import_error(error: tidefs_pool_import::ImportError) -> io::Error {
    io::Error::other(error.to_string())
}

struct Pool {
    root: tempfile::TempDir,
    devices: [PathBuf; 1],
    guid: [u8; 16],
    dataset: [u8; 16],
}

impl Pool {
    fn create(
        name: &str,
        dataset: &str,
        init: impl FnOnce(&mut PoolRuntime) -> Result<()>,
    ) -> Result<Self> {
        let root = tempfile::tempdir()?;
        std::fs::create_dir(root.path().join("meta"))?;
        let devices = [root.path().join("member")];
        std::fs::File::create_new(&devices[0])?.set_len(128 << 20)?;
        let created = PoolCreator::create_pool(
            &devices,
            &PoolCreateConfig {
                pool_name: name.to_owned(),
                pool_guid: None,
                redundancy: RedundancyPolicy::replicated(1),
                encryption_key: None,
                clustered: false,
            },
        )?;
        let mut pool = Self {
            root,
            devices,
            guid: created.pool_guid,
            dataset: [0; 16],
        };
        let (owner, mut runtime) = pool.open()?;
        let result = init(&mut runtime).and_then(|()| {
            pool.dataset = *runtime
                .dataset_catalog()
                .lookup(dataset)
                .map_err(|e| io::Error::other(e.to_string()))?
                .as_bytes();
            Ok(())
        });
        drop(runtime);
        if result.is_err() {
            owner.release_for_recovery().map_err(import_error)?;
        } else {
            owner.export().map_err(import_error)?;
        }
        result?;
        Ok(pool)
    }

    fn open(&self) -> Result<(PoolImportOwner, PoolRuntime)> {
        let mut owner = pool_import_owned_for_fixed_roster(
            &self.devices,
            &self.root.path().join("locks"),
            self.guid,
        )
        .map_err(import_error)?;
        let opened = (|| -> Result<PoolRuntime> {
            let pool = owner
                .open_fixed_roster_pool(
                    &self.root.path().join("meta"),
                    &StoreOptions::default(),
                    AdmittedPoolOpen::Writable,
                )
                .map_err(import_error)?;
            owner.activate_admitted_labels().map_err(import_error)?;
            Ok(PoolRuntime::open(pool)?)
        })();
        match opened {
            Ok(runtime) => Ok((owner, runtime)),
            Err(e) => {
                owner.release_for_recovery().map_err(import_error)?;
                Err(e)
            }
        }
    }
}

fn random() -> io::Result<[u8; 32]> {
    let mut random = [0; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    Ok(random)
}

// Only the test supervisor knows the allocation chosen in card.cpp.
// This pipe is private to one owner and its board manager. Never log it.
fn ready(session: u64, generation: u64, geometry: Option<Geometry>) -> io::Result<Grant> {
    let file = geometry.is_none();
    let key = random()?;
    let base = if file { 3 } else { 1 };
    let grant = Grant::new(
        [2, 0, 0, 0, 0, base],
        [2, 0, 0, 0, 0, base + 1],
        0x42 + u64::from(file),
        session,
        generation,
        key,
    )?;
    let mut bytes = [0; 68];
    bytes[..8].copy_from_slice(&generation.to_le_bytes());
    if let Some(geometry) = geometry {
        bytes[8..16].copy_from_slice(&(geometry.capacity / 512).to_le_bytes());
        bytes[16..36].copy_from_slice(&geometry.serial);
    }
    bytes[36..].copy_from_slice(&key);
    let mut output = io::stdout().lock();
    output.write_all(&bytes)?;
    output.flush()?;
    Ok(grant)
}

pub(crate) fn run(file: bool) -> Result<()> {
    use std::os::unix::fs::FileTypeExt;
    if !std::fs::metadata("/proc/self/fd/1")?
        .file_type()
        .is_socket()
    {
        return Err("expected a private management socket".into());
    }
    let key = RootAuthenticationKey::from_bytes32(random()?);
    let name = if file { "home" } else { "disk" };
    let pool = Pool::create(if file { "cardfs" } else { "cardblk" }, name, |runtime| {
        let id = runtime.next_named_dataset_id()?;
        let props = PropertySet::new().to_key_value_blob();
        let flags = DatasetFlags::default_create();
        if file {
            create_filesystem_dataset_in_pool_runtime(
                runtime,
                name,
                id,
                props,
                flags,
                SyncGuarantee::Local,
                key,
            )?;
        } else {
            runtime.create_volume(name, id, CAPACITY, props, flags, SyncGuarantee::Local)?;
        }
        Ok(())
    })?;
    let mut target = Target {
        devices: &pool.devices,
        locks: &pool.root.path().join("locks"),
        metadata: &pool.root.path().join("meta"),
        pool: pool.guid,
        name,
        dataset: pool.dataset,
        minimum_generation: 1,
    };
    // Save the clean export before writes. Exercise the same path, Pool
    // UUID and dataset ID, not refusal of a foreign or damaged member.
    let member = &pool.devices[0];
    let older = pool.root.path().join("older");
    if file {
        std::fs::copy(member, &older)?;
    }
    let (ethernet, manager) = (io::stdin(), io::stdout());
    let mut calls = Vec::new();
    let mut counts = [0usize; 5];
    for session in 1..=2 {
        let link = Link {
            ethernet: ethernet.as_fd(),
            manager: manager.as_fd(),
        };
        if file && session == 2 {
            let current = pool.root.path().join("current");
            std::fs::rename(member, &current)?;
            std::fs::rename(&older, member)?;
            let refused = target.serve_filesystem(
                Link {
                    ethernet: ethernet.as_fd(),
                    manager: manager.as_fd(),
                },
                key,
                (0, 0),
                |_| panic!("offered a grant on the pre-write filesystem"),
                |_, _, _| panic!("served a request on the pre-write filesystem"),
            );
            std::fs::rename(&current, member)?;
            assert_eq!(
                refused.unwrap_err().to_string(),
                "regressed Pool generation"
            );
            eprintln!("PASSED pre-write filesystem refused before grant");
        }
        target.minimum_generation = if file {
            target.serve_filesystem(
                link,
                key,
                (0, 0),
                |generation| ready(session, generation, None),
                |opcode, priority, success| {
                    for (n, expected) in [16, 20, 30, 50].iter().enumerate() {
                        counts[n] += usize::from(success && opcode == *expected);
                    }
                    counts[4] += usize::from(priority);
                },
            )?
        } else {
            target.serve_volume(
                link,
                |geometry, generation| {
                    if geometry.capacity != CAPACITY {
                        return Err(io::Error::other("wrong volume grant"));
                    }
                    ready(session, generation, Some(geometry))
                },
                |op, sector, len| calls.push((op, sector, len)),
            )?
        };
    }
    if file {
        let [writes, files, dirs, syncs, forgets] = counts;
        eprintln!("File writes {writes}, fsync {files}, fsyncdir {dirs}, syncfs {syncs}, forget {forgets}");
        assert!(writes == 1 && !counts.contains(&0));
        eprintln!("PASSED Linux named Pool filesystem reopen");
    } else {
        assert!(
            calls
                .windows(3)
                .any(|ops| ops == [(1, 8, 4096), (2, 0, 0), (0, 8, 4096)])
                && calls.iter().filter(|(op, _, _)| *op == 1).count() == 4
                && calls.contains(&(1, 32, 512))
                && calls.contains(&(1, 7, 1024))
                && calls.contains(&(1, CAPACITY / 512 - 1, 512)),
            "{calls:?}"
        );
        let (owner, runtime) = pool.open()?;
        let mut expected = vec![0; CAPACITY as usize];
        for (i, b) in expected[4096..8192].iter_mut().enumerate() {
            *b = (i * 37 + 13) as u8;
        }
        expected[3584..4608].fill(0x5c);
        expected[16384..16896].fill(0xa6);
        expected[CAPACITY as usize - 512..].fill(0x5c);
        let all = runtime
            .open_volume_export(name)?
            .read_blocks(&runtime, 0, CAPACITY / 4096)?;
        drop(runtime);
        owner.export().map_err(import_error)?;
        assert!(all == expected, "wrong named volume contents after reopen");
        eprintln!("PASSED Linux named Pool volume reopen");
    }
    Ok(())
}
