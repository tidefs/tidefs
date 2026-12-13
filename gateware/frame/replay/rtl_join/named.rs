// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Linux card test: two independent ordinary Pool imports, no host virtqueues.
use super::{attach, decode, file_peer, peer, send};
use peer::Volume;
use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;
use tidefs_dataset_lifecycle::{DatasetFlags, SyncGuarantee};
use tidefs_dataset_properties::PropertySet;
use tidefs_guest_volume::{volume_serial, StableIo};
use tidefs_local_filesystem::{create_filesystem_dataset_in_pool_runtime, RootAuthenticationKey};
use tidefs_local_member::DatasetId;
use tidefs_local_object_store::{pool::AdmittedPoolOpen, StoreOptions};
use tidefs_pool_import::{
    create::{PoolCreateConfig, PoolCreator, RedundancyPolicy},
    pool_import_owned_for_filesystem_mount, pool_import_owned_for_fixed_roster, PoolImportOwner,
};
use tidefs_pool_runtime::{PoolRuntime, PoolVolume};
use tidefs_posix_filesystem_adapter_daemon::{
    run_named_guest, MountAuthority, MountConfig, MountRuntimeOptions,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const BLOCK: usize = 4096;
const CAPACITY: u64 = 128 * 1024;

fn import_error(error: tidefs_pool_import::ImportError) -> io::Error {
    io::Error::other(error.to_string())
}

struct Pool {
    root: tempfile::TempDir,
    devices: [PathBuf; 1],
    guid: [u8; 16],
}

impl Pool {
    fn create(name: &str, init: impl FnOnce(&mut PoolRuntime) -> Result<()>) -> Result<Self> {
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
        let pool = Self {
            root,
            devices,
            guid: created.pool_guid,
        };
        let (owner, mut runtime) = pool.open()?;
        let result = init(&mut runtime);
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

    fn mount(&self, key: RootAuthenticationKey) -> Result<(MountConfig, u64)> {
        let mut owner = pool_import_owned_for_filesystem_mount(
            &self.devices,
            &self.root.path().join("locks"),
            false,
            Some(self.guid),
        )
        .map_err(import_error)?;
        let dir = self.root.path().join("meta");
        let probe = owner
            .open_mounted_pool(
                &dir,
                &StoreOptions::default(),
                AdmittedPoolOpen::MountAccessProbe,
            )
            .map_err(import_error)
            .and_then(|pool| PoolRuntime::open(pool).map_err(io::Error::other));
        let generation = match probe {
            Ok(runtime) => runtime.generation(),
            Err(e) => {
                owner.release_for_recovery().map_err(import_error)?;
                return Err(e.into());
            }
        };
        let cfg = &owner.imported().config;
        Ok((
            MountConfig {
                backing_dir: dir,
                mountpoint: PathBuf::new(),
                pool_name: Some(cfg.pool_name.clone()),
                pool_uuid: Some(self.guid),
                pool_redundancy_policy:
                    tidefs_local_object_store::PoolRedundancyPolicy::from_label_policy(
                        cfg.redundancy_policy,
                    ),
                foreground: true,
                debug: false,
                read_only: false,
                rebuild_only: false,
                writeback_cache: false,
                coherency_profile: Default::default(),
                block_devices: Some(self.devices.to_vec()),
                import_owner: Some(owner),
                dataset_path: Some("home".into()),
                encryption: None,
                snapshot_name: None,
                mount_authority: MountAuthority::standalone(),
                runtime: MountRuntimeOptions {
                    root_authentication_key: Some(key),
                    ..MountRuntimeOptions::default()
                },
            },
            generation,
        ))
    }
}

struct Disk {
    volume: PoolVolume,
    runtime: PoolRuntime,
    owner: PoolImportOwner,
}
impl Disk {
    fn open(pool: &Pool) -> Result<Self> {
        let (owner, runtime) = pool.open()?;
        let volume = match runtime.open_volume_export("disk") {
            Ok(volume) => volume,
            Err(error) => {
                drop(runtime);
                owner.release_for_recovery().map_err(import_error)?;
                return Err(error.into());
            }
        };
        let disk = Self {
            volume,
            runtime,
            owner,
        };
        if disk.volume.export_read_only()
            || disk.volume.geometry().block_size_bytes != BLOCK as u32
            || disk.capacity() != CAPACITY
        {
            disk.close(false)?;
            return Err("wrong volume grant".into());
        }
        Ok(disk)
    }
    fn serial(&self) -> [u8; 20] {
        volume_serial(
            self.owner.imported().config.pool_uuid,
            DatasetId(*self.volume.dataset_id().as_bytes()),
        )
    }
    fn close(self, clean: bool) -> Result<()> {
        drop(self.volume);
        drop(self.runtime);
        if clean {
            self.owner.export().map_err(import_error)?;
        } else {
            self.owner.release_for_recovery().map_err(import_error)?;
        }
        Ok(())
    }
}
impl Volume for Disk {
    fn capacity(&self) -> u64 {
        self.volume.geometry().capacity_bytes
    }
    fn generation(&self) -> u64 {
        self.runtime.generation()
    }
}
impl StableIo for Disk {
    fn read_at(&mut self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        let skip = at as usize % BLOCK;
        let mut bytes = self
            .volume
            .read_blocks(
                &self.runtime,
                at / BLOCK as u64,
                (skip + len).div_ceil(BLOCK) as u64,
            )
            .map_err(io::Error::other)?;
        if skip != 0 {
            bytes.copy_within(skip..skip + len, 0);
        }
        bytes.truncate(len);
        Ok(bytes)
    }
    fn write_at(&mut self, at: u64, data: &[u8]) -> io::Result<()> {
        let first = at / BLOCK as u64;
        let skip = at as usize % BLOCK;
        // stable_request has checked the whole sector range. The private
        // export pin excludes another writer between the read and publish.
        let mut window;
        let payload = if skip == 0 && data.len() % BLOCK == 0 {
            data
        } else {
            window = self
                .volume
                .read_blocks(
                    &self.runtime,
                    first,
                    (skip + data.len()).div_ceil(BLOCK) as u64,
                )
                .map_err(io::Error::other)?;
            window[skip..skip + data.len()].copy_from_slice(data);
            &window
        };
        self.volume
            .write_blocks(&self.runtime, first, payload)
            .map_err(io::Error::other)?;
        self.flush()
    }
    fn flush(&mut self) -> io::Result<()> {
        self.volume
            .flush(&mut self.runtime)
            .map_err(io::Error::other)
    }
}

// A driver can be replaced while the other function is still in use. The
// disk import lives across mounts, but never across its own replacement.
struct Card {
    disk: Option<Disk>,
    serial: [u8; 20],
    block: peer::Peer,
    file: file_peer::Peer,
    rebound: bool,
}

impl Card {
    fn serve(&mut self, blocks: &Pool, files: &Pool, key: RootAuthenticationKey) -> Result<()> {
        let mut output = io::stdout().lock();
        let mut lines = io::stdin().lock().lines();
        let initial = self.disk.as_ref().unwrap();
        self.block.bind(1, initial.generation());
        attach(
            &mut output,
            initial.capacity(),
            initial.generation(),
            self.serial,
        )?;
        if lines.next().transpose()?.as_deref() != Some("mount 1") {
            return Err("missing initial file attachment".into());
        }
        for session in 1..=2 {
            let (config, generation) = files.mount(key)?;
            run_named_guest(config, (0, 0), |dispatch| {
                self.file.bind(session, generation);
                writeln!(output, "mounted {generation:x}")?;
                for line in lines.by_ref() {
                    let line = line?;
                    if line == "mount 2" && session == 1 && self.file.finished() {
                        return Ok(());
                    }
                    if line == "drained"
                        && session == 2
                        && self.file.finished()
                        && self.rebound
                        && self.block.drained()
                    {
                        return Ok(());
                    }
                    if line == "bind 2" && !self.rebound && self.block.drained() {
                        self.rebind(blocks).map_err(as_io)?;
                        writeln!(output, "bound {:x}", self.block.generation())?;
                        continue;
                    }
                    let (kind, hex) = line
                        .split_once(" valid ")
                        .ok_or_else(|| io::Error::other("unexpected simulator message"))?;
                    let bytes = decode(hex).map_err(as_io)?;
                    match kind {
                        "file" => {
                            let reply = self
                                .file
                                .exchange(&bytes, "valid", |packet, forget, capacity| {
                                    Ok(dispatch(packet, forget, capacity)?)
                                })
                                .map_err(as_io)?;
                            send(&mut output, &reply)?;
                        }
                        "packet" => {
                            let reply = self
                                .block
                                .exchange(self.disk.as_mut().unwrap(), self.serial, &bytes)
                                .map_err(io::Error::other)?;
                            send(&mut output, reply)?;
                        }
                        _ => return Err(io::Error::other("unexpected MAC")),
                    }
                }
                Err(io::Error::other("card disconnected before handback"))
            })?;
        }
        Ok(())
    }

    fn rebind(&mut self, blocks: &Pool) -> Result<()> {
        self.disk.take().unwrap().close(true)?;
        let replacement = self.disk.insert(Disk::open(blocks)?);
        if replacement.serial() != self.serial || replacement.generation() < self.block.generation()
        {
            return Err("block identity changed or root regressed".into());
        }
        self.block.bind(2, replacement.generation());
        self.rebound = true;
        Ok(())
    }
}

pub(crate) fn run() -> Result<()> {
    let mut random = [0; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    let key = RootAuthenticationKey::from_bytes32(random);
    let files = Pool::create("cardfs", |runtime| {
        create_filesystem_dataset_in_pool_runtime(
            runtime,
            "home",
            runtime.next_named_dataset_id()?,
            PropertySet::new().to_key_value_blob(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
            key,
        )?;
        Ok(())
    })?;
    let blocks = Pool::create("cardblk", |runtime| {
        runtime.create_volume(
            "disk",
            runtime.next_named_dataset_id()?,
            CAPACITY,
            PropertySet::new().to_key_value_blob(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
        )?;
        Ok(())
    })?;
    let disk = Disk::open(&blocks)?;
    let mut card = Card {
        serial: disk.serial(),
        disk: Some(disk),
        block: peer::Peer::default(),
        file: file_peer::Peer::default(),
        rebound: false,
    };
    let served = card.serve(&blocks, &files, key);
    if let Some(active) = card.disk {
        active.close(served.is_ok())?;
    }
    served?;
    let file = card.file;
    eprintln!(
        "File writes {}, fsync {}, fsyncdir {}, syncfs {}, forget {}",
        file.committed, file.syncs, file.dir_syncs, file.syncfs, file.forgets
    );
    assert!(
        file.syncs > 0
            && file.dir_syncs > 0
            && file.syncfs > 0
            && file.forgets > 0
            && file.committed > 0
    );
    let calls = card.block.executed;
    assert!(
        card.rebound
            && calls
                .windows(3)
                .any(|ops| ops == [(1, 8, 4096), (2, 0, 0), (0, 8, 4096)])
            && calls.contains(&(1, 7, 1024))
            && calls.contains(&(1, CAPACITY / 512 - 1, 512)),
        "{calls:?}"
    );

    let mut reopened = Disk::open(&blocks)?;
    let mut expected = vec![0; CAPACITY as usize];
    for (i, b) in expected[4096..8192].iter_mut().enumerate() {
        *b = (i * 37 + 13) as u8;
    }
    expected[3584..4608].fill(0x5c);
    expected[CAPACITY as usize - 512..].fill(0x5c);
    let all = reopened.read_at(0, expected.len())?;
    reopened.close(true)?;
    assert!(all == expected, "wrong named volume contents after reopen");
    eprintln!("PASSED Linux named Pool filesystem and volume reopen");
    Ok(())
}

fn as_io(error: Box<dyn std::error::Error>) -> io::Error {
    io::Error::other(error.to_string())
}
