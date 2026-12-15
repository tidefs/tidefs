// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One admitted local dataset per private card attachment. The local
//! manager supplies identity, persona, session material and descriptors.
//! It must reserve the link before opening storage and positively confirm
//! drain. No control request or root selection is accepted over Ethernet.
use super::{block::EditNotAdmitted, io, link::Link, Block, Filesystem, Grant, Volume};
use std::path::{Path, PathBuf};
use tidefs_guest_volume::{volume_serial, StableIo};
use tidefs_local_filesystem::{
    MountedAccessReadonlyProbe, PoolDatasetOwner, RootAuthenticationKey, SharedPoolDatasetOwner,
};
use tidefs_local_member::{linux_block_sectors, DatasetId};
use tidefs_local_object_store::{pool::AdmittedPoolOpen, StoreOptions};
use tidefs_pool_import::{
    pool_import_owned_for_filesystem_mount, pool_import_owned_for_named_fixed_roster,
    PoolImportOwner,
};
use tidefs_pool_runtime::{PoolRuntime, PoolRuntimeError, PoolVolume};
use tidefs_posix_filesystem_adapter_daemon::{
    run_named_guest_with_owner, MountAuthority, MountConfig, MountRuntimeOptions,
};

const BLOCK: usize = 4096;

pub struct Target<'a> {
    pub devices: &'a [PathBuf],
    pub locks: &'a Path,
    pub metadata: &'a Path,
    pub pool: [u8; 16],
    pub pool_name: &'a str,
    pub name: &'a str,
    pub dataset: [u8; 16],
    pub minimum_generation: u64,
    pub confirm_root: Option<&'a dyn Fn([u8; 40]) -> io::Result<()>>,
}

/// Delivered to local management only after checking the actual pin.
#[derive(Copy, Clone, PartialEq, Eq)]
pub struct Geometry {
    pub read_only: bool,
    pub capacity: u64,
    pub serial: [u8; 20],
}

fn error(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

// Only map failure to reserve the edit, never an error from flush.
fn block_admission(error: PoolRuntimeError) -> io::Error {
    match error {
        PoolRuntimeError::PhysicalNoSpace { .. } => io::Error::other(EditNotAdmitted),
        other => io::Error::other(other),
    }
}

enum Runtime<'a> {
    Standalone(PoolRuntime),
    Mounted {
        owner: &'a SharedPoolDatasetOwner,
        wire_generation: u64,
    },
}

struct Disk<'a> {
    volume: PoolVolume,
    runtime: Runtime<'a>,
}

impl Disk<'_> {
    fn using<T>(
        &mut self,
        work: impl FnOnce(&mut PoolVolume, &PoolRuntime) -> io::Result<T>,
    ) -> io::Result<T> {
        match &self.runtime {
            Runtime::Standalone(runtime) => work(&mut self.volume, runtime),
            Runtime::Mounted { owner, .. } => work(&mut self.volume, owner.borrow().pool_runtime()),
        }
    }

    fn stage<T>(
        &mut self,
        work: impl FnOnce(&mut PoolVolume, &PoolRuntime) -> io::Result<T>,
    ) -> io::Result<T> {
        match &self.runtime {
            Runtime::Standalone(runtime) => work(&mut self.volume, runtime),
            Runtime::Mounted { owner, .. } => {
                let selected = owner.borrow();
                let runtime = selected.pool_volume_staging_runtime().map_err(error)?;
                work(&mut self.volume, runtime)
            }
        }
    }
}

impl Volume for Disk<'_> {
    fn read_only(&self) -> bool {
        self.volume.export_read_only()
    }
    fn capacity(&self) -> u64 {
        self.volume.geometry().capacity_bytes
    }
    fn generation(&self) -> u64 {
        match &self.runtime {
            Runtime::Standalone(runtime) => runtime.generation(),
            Runtime::Mounted {
                wire_generation, ..
            } => *wire_generation,
        }
    }
    fn discard(&mut self, first: u64, blocks: u64) -> io::Result<()> {
        self.stage(|volume, runtime| {
            volume
                .plan_bounded_local_zero(first, blocks, false)
                .stage_under_owner(runtime)
                .map_err(block_admission)
        })?;
        self.flush()
    }
    fn write_zeroes(&mut self, at: u64, len: usize) -> io::Result<()> {
        let first = at / BLOCK as u64;
        let skip = (at % BLOCK as u64) as usize;
        self.stage(|volume, runtime| {
            if skip == 0 && len % BLOCK == 0 {
                volume
                    .plan_bounded_local_zero(first, (len / BLOCK) as u64, true)
                    .stage_under_owner(runtime)
                    .map_err(block_admission)?;
            } else {
                let mut window = volume
                    .read_blocks(runtime, first, (skip + len).div_ceil(BLOCK) as u64)
                    .map_err(io::Error::other)?;
                window[skip..skip + len].fill(0);
                volume
                    .write_blocks_preserving_zero_mappings(runtime, first, &window)
                    .map_err(block_admission)?;
            }
            Ok(())
        })?;
        self.flush()
    }
}
impl StableIo for Disk<'_> {
    fn read_at(&mut self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        let skip = at as usize % BLOCK;
        let mut bytes = self.using(|volume, runtime| {
            volume
                .read_blocks(
                    runtime,
                    at / BLOCK as u64,
                    (skip + len).div_ceil(BLOCK) as u64,
                )
                .map_err(io::Error::other)
        })?;
        if skip != 0 {
            bytes.copy_within(skip..skip + len, 0);
        }
        bytes.truncate(len);
        Ok(bytes)
    }
    fn write_at(&mut self, at: u64, data: &[u8]) -> io::Result<()> {
        let first = at / BLOCK as u64;
        let skip = at as usize % BLOCK;
        // The export pin protects an unaligned read-modify-write.
        self.stage(|volume, runtime| {
            let mut window;
            let payload = if skip == 0 && data.len() % BLOCK == 0 {
                data
            } else {
                window = volume
                    .read_blocks(runtime, first, (skip + data.len()).div_ceil(BLOCK) as u64)
                    .map_err(io::Error::other)?;
                window[skip..skip + data.len()].copy_from_slice(data);
                &window
            };
            volume.write_blocks(runtime, first, payload).map_err(block_admission)
        })?;
        self.flush()
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.read_only() {
            return Ok(());
        }
        match &mut self.runtime {
            Runtime::Standalone(runtime) => self.volume.flush(runtime).map_err(io::Error::other),
            Runtime::Mounted {
                owner,
                wire_generation,
            } => {
                owner
                    .flush_mounted_volume(&mut self.volume)
                    .map_err(error)?;
                // The sibling may publish between sectors. Only a stable
                // block barrier advances the block attachment's wire floor.
                *wire_generation = owner.borrow().pool_runtime().generation();
                Ok(())
            }
        }
    }
}

impl Target<'_> {
    fn check(&self, runtime: &PoolRuntime) -> io::Result<u64> {
        let generation = runtime.generation();
        let catalog = runtime.dataset_catalog();
        let id = if self.name.contains('@') {
            catalog.snapshot_lookup(self.name)
        } else {
            catalog.lookup(self.name)
        }
        .map_err(error)?;
        if id.as_bytes() != &self.dataset {
            return Err(error("wrong dataset identity"));
        }
        if generation == 0 || generation < self.minimum_generation {
            return Err(error("regressed Pool generation"));
        }
        Ok(generation)
    }

    fn confirm_recovery(&self, runtime: &PoolRuntime) -> io::Result<()> {
        let Some(confirm) = self.confirm_root else {
            return Ok(());
        };
        // This is the verified read-only admission view, on the same
        // retained member handles used for the subsequent serving open.
        let (root, _) = runtime
            .pool()
            .read_canonical_root_for_open()
            .map_err(error)?;
        let root = root.ok_or_else(|| error("missing recovery root"))?;
        let mut token = [0; 40];
        token[..8].copy_from_slice(&runtime.generation().to_le_bytes());
        token[8..].copy_from_slice(blake3::hash(&root).as_bytes());
        confirm(token)
    }

    fn volume(&self, runtime: &PoolRuntime) -> io::Result<PoolVolume> {
        self.check(runtime)?;
        let volume = if self.name.contains('@') {
            runtime.open_volume_snapshot_export(self.name)
        } else {
            runtime.open_volume_export(self.name)
        }
        .map_err(error)?;
        if volume.dataset_id().as_bytes() != &self.dataset
            || volume.geometry().block_size_bytes != BLOCK as u32
            || linux_block_sectors(volume.geometry().capacity_bytes).is_none()
        {
            return Err(error("expected a 4 KiB volume"));
        }
        Ok(volume)
    }

    fn disk(
        &self,
        owner: &mut PoolImportOwner,
        view: AdmittedPoolOpen,
    ) -> io::Result<Disk<'static>> {
        let pool = owner
            .open_fixed_roster_pool(self.metadata, &StoreOptions::default(), view)
            .map_err(error)?;
        let runtime = PoolRuntime::open(pool).map_err(error)?;
        let volume = self.volume(&runtime)?;
        Ok(Disk {
            volume,
            runtime: Runtime::Standalone(runtime),
        })
    }

    fn mount_config(
        &self,
        owner: PoolImportOwner,
        read_only: bool,
        key: RootAuthenticationKey,
    ) -> MountConfig {
        let snapshot = self.name.rsplit_once('@');
        let cfg = &owner.imported().config;
        MountConfig {
            backing_dir: self.metadata.to_owned(),
            mountpoint: PathBuf::new(),
            pool_name: Some(cfg.pool_name.clone()),
            pool_uuid: Some(self.pool),
            pool_redundancy_policy:
                tidefs_local_object_store::PoolRedundancyPolicy::from_label_policy(
                    cfg.redundancy_policy,
                ),
            foreground: true,
            debug: false,
            read_only,
            rebuild_only: false,
            writeback_cache: false,
            coherency_profile: Default::default(),
            block_devices: Some(self.devices.to_vec()),
            import_owner: Some(owner),
            dataset_path: Some(snapshot.map_or(self.name, |(path, _)| path).to_owned()),
            encryption: None,
            snapshot_name: snapshot.map(|(_, name)| name.to_owned()),
            mount_authority: MountAuthority::standalone(),
            runtime: MountRuntimeOptions {
                root_authentication_key: Some(key),
                ..MountRuntimeOptions::default()
            },
        }
    }

    /// First probe without performing writable recovery. Recheck the
    /// identity, mode and size against the serving view on the same roster.
    pub fn serve_volume(
        &self,
        link: Link<'_>,
        read_only: bool,
        ready: impl FnOnce(Geometry, u64) -> io::Result<Grant>,
        mut observe: impl FnMut(u8, u64, usize),
    ) -> io::Result<u64> {
        if self.name.contains('@') && !read_only {
            return Err(error("snapshot attachment requires read-only access"));
        }
        let mut owner = pool_import_owned_for_named_fixed_roster(
            self.devices,
            self.locks,
            self.pool,
            self.pool_name,
        )
        .map_err(error)?;
        let result = (|| {
            let probe = self.disk(&mut owner, AdmittedPoolOpen::VolumeProbe)?;
            if probe.read_only() != read_only {
                return Err(error("wrong volume access mode"));
            }
            let capacity = probe.capacity();
            let floor = probe.generation();
            let Runtime::Standalone(runtime) = &probe.runtime else {
                unreachable!()
            };
            self.confirm_recovery(runtime)?;
            drop(probe);
            let view = if read_only {
                AdmittedPoolOpen::ReadOnly
            } else {
                AdmittedPoolOpen::Writable
            };
            let mut disk = self.disk(&mut owner, view)?;
            if disk.read_only() != read_only
                || disk.capacity() != capacity
                || disk.generation() < floor
            {
                return Err(error("volume changed during open"));
            }
            if !read_only {
                owner.activate_admitted_labels().map_err(error)?;
            }
            let serial = volume_serial(self.pool, DatasetId(self.dataset));
            let grant = ready(
                Geometry {
                    read_only,
                    capacity,
                    serial,
                },
                disk.generation(),
            )?;
            if grant.generation != disk.generation() {
                return Err(error("wrong volume grant"));
            }
            let mut block = Block::new(grant, serial);
            link.serve(|bytes| {
                if let Some(reply) = block.exchange(&mut disk, bytes)? {
                    if let Some((kind, sector, len)) = reply.operation {
                        observe(kind, sector, len);
                    }
                    link.send(reply.bytes)?;
                }
                Ok(())
            })?;
            if !block.drained() {
                return Err(error("incomplete block handback"));
            }
            Ok(block.generation())
        })();
        // Both views and the exclusive pin are gone before release. Never
        // write clean labels on a failed barrier or an uncertain handoff.
        if result.is_ok() {
            owner.export().map_err(error)?;
        } else {
            owner.release_for_recovery().map_err(error)?;
        }
        result
    }

    pub fn serve_filesystem(
        &self,
        link: Link<'_>,
        key: RootAuthenticationKey,
        persona: (u32, u32),
        read_only: bool,
        ready: impl FnOnce(u64) -> io::Result<Grant>,
        mut observe: impl FnMut(u32, bool, bool),
    ) -> io::Result<u64> {
        let snapshot = self.name.rsplit_once('@');
        if snapshot.is_some() && !read_only {
            return Err(error("snapshot attachment requires read-only access"));
        }
        let mut owner = pool_import_owned_for_filesystem_mount(
            self.devices,
            self.locks,
            read_only,
            Some((self.pool, self.pool_name)),
        )
        .map_err(error)?;
        // An explicitly restricted claim can only open a read-only view.
        // Otherwise defer writer activation until the adapter has resolved
        // the dataset's effective (possibly inherited) access policy.
        let view = if read_only {
            AdmittedPoolOpen::ReadOnly
        } else {
            AdmittedPoolOpen::MountAccessProbe
        };
        let probe = owner
            .open_mounted_pool(self.metadata, &StoreOptions::default(), view)
            .map_err(error)
            .and_then(|pool| PoolRuntime::open(pool).map_err(error))
            .and_then(|runtime| {
                let generation = self.check(&runtime)?;
                self.confirm_recovery(&runtime)?;
                Ok(generation)
            });
        let floor = match probe {
            Ok(generation) => generation,
            Err(e) => {
                owner.release_for_recovery().map_err(error)?;
                return Err(e);
            }
        };
        let config = self.mount_config(owner, read_only, key);
        run_named_guest_with_owner(config, persona, false, |dataset, generation, _, dispatch| {
            if dataset != self.dataset || generation < floor {
                return Err(error("filesystem changed during open"));
            }
            let grant = ready(generation)?;
            if grant.generation != generation {
                return Err(error("wrong filesystem grant"));
            }
            let mut file = Filesystem::remountable(grant);
            link.serve(|bytes| {
                if let Some(reply) = file.exchange(bytes, |request, priority, capacity| {
                    let reply = dispatch(request, priority, capacity)?;
                    observe(
                        super::word(request, 4) as u32,
                        priority,
                        reply.len() >= 16 && reply[4..8] == [0; 4],
                    );
                    Ok(reply)
                })? {
                    link.send(reply.bytes)?;
                }
                Ok(())
            })?;
            if !file.ready_for_handback() {
                return Err(error("incomplete filesystem handback"));
            }
            Ok(())
        })
        .map_err(error)
    }

    /// Two live writable datasets, one import, and one common close.
    /// A recovery probe returns without activating the writer.
    pub fn serve_pair(
        &self,
        file_target: &Target<'_>,
        links: [Link<'_>; 2],
        key: RootAuthenticationKey,
        persona: (u32, u32),
        access: [bool; 2],
        probe_only: bool,
        ready: impl FnOnce(Geometry, u64) -> io::Result<(Grant, Grant)>,
    ) -> io::Result<u64> {
        let [block_read_only, file_read_only] = access;
        let file_path = file_target
            .name
            .rsplit_once('@')
            .map_or(file_target.name, |(base, _)| base);
        if self.pool != file_target.pool
            || self.pool_name != file_target.pool_name
            || self.devices != file_target.devices
            || self.metadata != file_target.metadata
            || self.locks != file_target.locks
            || self.dataset == file_target.dataset
            || (self.name.contains('@') && !block_read_only)
            || (file_target.name.contains('@') && !file_read_only)
            || self.confirm_root.is_some()
            || (probe_only && file_target.confirm_root.is_none())
        {
            return Err(error("invalid shared Pool roster, dataset or access mode"));
        }
        let pool_read_only = file_read_only && block_read_only;
        let mut owner = pool_import_owned_for_filesystem_mount(
            self.devices,
            self.locks,
            pool_read_only,
            Some((self.pool, self.pool_name)),
        )
        .map_err(error)?;
        let view = if pool_read_only {
            AdmittedPoolOpen::ReadOnly
        } else {
            AdmittedPoolOpen::MountAccessProbe
        };
        let checked = (|| {
            let probe = owner
                .open_mounted_pool(self.metadata, &StoreOptions::default(), view)
                .map_err(error)?;
            match PoolDatasetOwner::probe_mounted_access_on_pool(probe, file_path, Some(key))
                .map_err(error)?
            {
                MountedAccessReadonlyProbe::Resolved(read_only) if file_read_only || !read_only => {
                    ()
                }
                _ => return Err(error("wrong paired filesystem access mode")),
            }
            let probe = owner
                .open_mounted_pool(self.metadata, &StoreOptions::default(), view)
                .map_err(error)?;
            let runtime = PoolRuntime::open(probe).map_err(error)?;
            let floor = file_target.check(&runtime)?.max(self.check(&runtime)?);
            let volume = self.volume(&runtime)?;
            if volume.export_read_only() != block_read_only {
                return Err(error("wrong paired volume access mode"));
            }
            let capacity = volume.geometry().capacity_bytes;
            drop(volume);
            // Approval is checked while holding the same member custody as
            // dataset admission. A probe exits without activating labels.
            file_target.confirm_recovery(&runtime)?;
            Ok((floor, capacity))
        })();
        let (floor, capacity) = match checked {
            Ok(pin) => pin,
            Err(problem) => {
                owner.release_for_recovery().map_err(error)?;
                return Err(problem);
            }
        };
        if probe_only {
            owner.release_for_recovery().map_err(error)?;
            return Ok(floor);
        }
        let serial = volume_serial(self.pool, DatasetId(self.dataset));
        let config = file_target.mount_config(owner, file_read_only, key);
        run_named_guest_with_owner(
            config,
            persona,
            file_read_only && !block_read_only,
            |dataset, generation, owner, dispatch| {
                if dataset != file_target.dataset || generation < floor {
                    return Err(error("filesystem changed during paired open"));
                }
                let volume = {
                    let current = owner.borrow();
                    self.volume(current.pool_runtime())?
                };
                if volume.export_read_only() != block_read_only
                    || volume.geometry().capacity_bytes != capacity
                {
                    return Err(error("volume changed during paired open"));
                }
                let mut disk = Disk {
                    volume,
                    runtime: Runtime::Mounted {
                        owner,
                        wire_generation: generation,
                    },
                };
                let (block_grant, file_grant) = ready(
                    Geometry {
                        read_only: block_read_only,
                        capacity,
                        serial,
                    },
                    generation,
                )?;
                if block_grant.generation != generation || file_grant.generation != generation {
                    return Err(error("wrong paired grant generation"));
                }
                let mut block = Block::new(block_grant, serial);
                let mut file = Filesystem::remountable(file_grant);
                Link::serve_pair([&links[0], &links[1]], |index, bytes| {
                    match (index, bytes) {
                        (0, Some(bytes)) => {
                            if let Some(reply) = block.exchange(&mut disk, bytes)? {
                                links[0].send(reply.bytes)?;
                            }
                            Ok(())
                        }
                        (1, Some(bytes)) => {
                            if let Some(reply) = file.exchange(bytes, &mut *dispatch)? {
                                links[1].send(reply.bytes)?;
                            }
                            Ok(())
                        }
                        (0, None) if block.drained() => Ok(()),
                        (1, None) if file.ready_for_handback() => Ok(()),
                        _ => Err(error("incomplete paired handback")),
                    }
                })
            },
        )
        .map_err(error)
    }
}
